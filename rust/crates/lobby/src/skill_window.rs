//! Expanding skill-window matchmaking fairness layer.
//!
//! Reference provenance:
//! - OpenWatch Snapshot License 1.0 (`LicenseRef-OpenWatch-Snapshot-1.0`), commit `45b5c2ce`,
//!   `internal/skill/skill.go` and `internal/lobby/matchmaker/skillmatch.go`.
//! - Retained from EURYDICE (`lobby_matchmaker.rs`): party-preserving team assignment
//!   (`build_roster_at`), DFS role-slot matching (`assign_team_roles`), and the `F-B27`
//!   avoid predicate (`AvoidState::is_avoiding`).
//! - Adopted from OpenWatch: expanding rating window (`WINDOW_BASE`, `WINDOW_GROWTH`,
//!   `WINDOW_MAX_WAIT`), Elo expected win probability, decaying `FAIR_FLOOR`, multi-anchor
//!   FIFO search (`MAX_ANCHORS`), and whole-party team balancing (`BALANCE_STEP_LIMIT`).

use std::collections::{BTreeMap, BTreeSet};

use crate::lobby_matchmaker::{
    AssignedPlayer, MatchedRoster, QueueTicket, TicketPlayer, assign_team_roles, build_roster_at,
};

/// Base half-width of the hidden-rating window at zero wait time.
pub const WINDOW_BASE: f64 = 250.0;
/// Linear expansion of the rating window per second waited.
pub const WINDOW_GROWTH: f64 = 10.0;
/// Wait duration (seconds) after which ratings no longer restrict matching.
pub const WINDOW_MAX_WAIT: f64 = 120.0;
/// Minimum predicted win probability allowed for either team at zero wait time.
pub const FAIR_FLOOR: f64 = 0.40;
/// Default starting hidden rating for a player with no prior games.
pub const START_RATING: f64 = 2350.0;
/// Default uncertainty (sigma) for a brand-new player.
pub const NEW_SIGMA: f64 = 400.0;
/// Lower bound uncertainty (sigma) for a settled player.
pub const SETTLED_SIGMA: f64 = 80.0;
/// Elo rating difference at which the stronger team has a 10:1 expected win ratio.
pub const ELO_SPREAD: f64 = 400.0;
/// Maximum number of FIFO anchor tickets evaluated per matchmaking pass.
pub const MAX_ANCHORS: usize = 3;
/// Step budget for whole-party team balancing search.
pub const BALANCE_STEP_LIMIT: usize = 20_000;

/// Hidden rating and uncertainty for a single player in a queue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkillProfile {
    pub mu: f64,
    pub sigma: f64,
}

impl SkillProfile {
    pub const fn new(mu: f64, sigma: f64) -> Self {
        Self { mu, sigma }
    }

    pub const fn settled(mu: f64) -> Self {
        Self {
            mu,
            sigma: SETTLED_SIGMA,
        }
    }

    pub const fn new_player() -> Self {
        Self {
            mu: START_RATING,
            sigma: NEW_SIGMA,
        }
    }
}

/// Result of evaluating a matchmaking queue under the expanding skill window.
#[derive(Clone, Debug)]
pub struct SkillPlan {
    pub roster: Option<MatchedRoster>,
    pub anchor_ticket_id: Option<u64>,
    pub wait_secs: f64,
    pub window: f64,
    pub in_range_players: usize,
    pub waiting_players: usize,
    pub team_averages: Vec<Option<f64>>,
    pub fair: bool,
}

/// Compute the maximum allowed hidden-rating distance after `wait_secs`.
///
/// Expands linearly from `WINDOW_BASE` by `WINDOW_GROWTH` per second, plus any
/// uncertainty above `SETTLED_SIGMA`. Once `wait_secs >= WINDOW_MAX_WAIT`,
/// returns `f64::INFINITY` so small populations can always form a match.
pub fn skill_window(wait_secs: f64, sigma: f64) -> f64 {
    let waited = wait_secs.max(0.0);
    if waited >= WINDOW_MAX_WAIT {
        return f64::INFINITY;
    }
    WINDOW_BASE + WINDOW_GROWTH * waited + (sigma - SETTLED_SIGMA).max(0.0)
}

/// Compute Elo expected win probability for a team rated `mine` vs `theirs`.
pub fn expected_win_prob(mine: f64, theirs: f64) -> f64 {
    1.0 / (1.0 + 10.0_f64.powf((theirs - mine) / ELO_SPREAD))
}

/// Compute the decaying fairness floor after `wait_secs`.
///
/// Starts at `FAIR_FLOOR` (0.40) at `wait_secs = 0` and decays linearly to `0.0`
/// at `WINDOW_MAX_WAIT`.
pub fn fair_floor(wait_secs: f64) -> f64 {
    let waited = wait_secs.max(0.0);
    FAIR_FLOOR * (1.0 - waited / WINDOW_MAX_WAIT).max(0.0)
}

/// Return whether neither team falls below the decaying `FAIR_FLOOR`.
pub fn is_fair_match(team_a: f64, team_b: f64, wait_secs: f64) -> bool {
    let floor = fair_floor(wait_secs);
    let prob = expected_win_prob(team_a, team_b);
    prob >= floor && (1.0 - prob) >= floor
}

/// Select a party-preserving roster using the expanding skill window and decaying fair floor.
///
/// Delegates roster construction to EURYDICE's `build_roster_at` so DFS role-slot matching,
/// party atomicity, and `F-B27` avoid enforcement stay in one authoritative owner.
pub fn pick_roster_by_skill(
    tickets: &[QueueTicket],
    ratings: &BTreeMap<u32, SkillProfile>,
    team_sizes: &[u8],
    role_slots: &BTreeMap<u8, u8>,
    free_for_all: bool,
    now_ms: u64,
    now_unix: i64,
) -> SkillPlan {
    let mut ordered = tickets.to_vec();
    ordered.sort_by_key(|t| (t.enqueued_at_ms, t.ticket_id));
    let waiting_players = count_players(&ordered);

    if ratings.is_empty() {
        let roster = build_roster_at(&ordered, team_sizes, role_slots, free_for_all, now_unix);
        return SkillPlan {
            roster,
            anchor_ticket_id: None,
            wait_secs: 0.0,
            window: f64::INFINITY,
            in_range_players: waiting_players,
            waiting_players,
            team_averages: Vec::new(),
            fair: true,
        };
    }

    let mut first_plan: Option<SkillPlan> = None;
    let anchor_count = ordered.len().min(MAX_ANCHORS);

    for anchor in &ordered[..anchor_count] {
        let (kept, window, wait_secs) = tickets_in_window(anchor, &ordered, ratings, now_ms);
        let in_range_players = count_players(&kept);
        let mut plan = SkillPlan {
            roster: None,
            anchor_ticket_id: Some(anchor.ticket_id),
            wait_secs,
            window,
            in_range_players,
            waiting_players,
            team_averages: Vec::new(),
            fair: false,
        };

        let Some(mut roster) =
            build_roster_at(&kept, team_sizes, role_slots, free_for_all, now_unix)
        else {
            if first_plan.is_none() {
                first_plan = Some(plan);
            }
            continue;
        };

        // When the window excluded tickets, the chosen match must seat the anchor party.
        if kept.len() < ordered.len() && !roster.ticket_ids.contains(&anchor.ticket_id) {
            if first_plan.is_none() {
                first_plan = Some(plan);
            }
            continue;
        }

        if !free_for_all {
            let targets: Vec<usize> = team_sizes
                .iter()
                .copied()
                .filter(|&n| n > 0)
                .map(usize::from)
                .collect();
            roster = balance_roster(roster, &ordered, ratings, &targets, role_slots, now_unix);
        }

        let team_averages = compute_team_averages(&roster, ratings);
        plan.fair = free_for_all || teams_are_fair(&team_averages, wait_secs);
        plan.team_averages = team_averages;
        plan.roster = Some(roster);
        return plan;
    }

    first_plan.unwrap_or(SkillPlan {
        roster: None,
        anchor_ticket_id: None,
        wait_secs: 0.0,
        window: WINDOW_BASE,
        in_range_players: 0,
        waiting_players,
        team_averages: Vec::new(),
        fair: false,
    })
}

fn count_players(tickets: &[QueueTicket]) -> usize {
    tickets.iter().map(|t| t.players.len()).sum()
}

fn wait_seconds(enqueued_at_ms: u64, now_ms: u64) -> f64 {
    now_ms.saturating_sub(enqueued_at_ms) as f64 / 1000.0
}

fn party_skill(ticket: &QueueTicket, ratings: &BTreeMap<u32, SkillProfile>) -> Option<(f64, f64)> {
    let mut sum = 0.0;
    let mut max_sigma = 0.0_f64;
    let mut count = 0usize;
    for player in &ticket.players {
        if let Some(profile) = ratings.get(&player.account_lo) {
            sum += profile.mu;
            max_sigma = max_sigma.max(profile.sigma);
            count += 1;
        }
    }
    if count == 0 {
        None
    } else {
        Some((sum / count as f64, max_sigma))
    }
}

fn tickets_in_window(
    anchor: &QueueTicket,
    ordered: &[QueueTicket],
    ratings: &BTreeMap<u32, SkillProfile>,
    now_ms: u64,
) -> (Vec<QueueTicket>, f64, f64) {
    let anchor_wait = wait_seconds(anchor.enqueued_at_ms, now_ms);
    let Some((anchor_mu, anchor_sigma)) = party_skill(anchor, ratings) else {
        return (ordered.to_vec(), f64::INFINITY, anchor_wait);
    };
    let anchor_window = skill_window(anchor_wait, anchor_sigma);
    let mut kept = Vec::new();
    for ticket in ordered {
        if ticket.ticket_id == anchor.ticket_id {
            kept.push(ticket.clone());
            continue;
        }
        let Some((other_mu, other_sigma)) = party_skill(ticket, ratings) else {
            // Unrated parties may join any skill window.
            kept.push(ticket.clone());
            continue;
        };
        let pair_wait = anchor_wait.max(wait_seconds(ticket.enqueued_at_ms, now_ms));
        let pair_sigma = anchor_sigma.max(other_sigma);
        if (other_mu - anchor_mu).abs() <= skill_window(pair_wait, pair_sigma) {
            kept.push(ticket.clone());
        }
    }
    (kept, anchor_window, anchor_wait)
}

fn compute_team_averages(
    roster: &MatchedRoster,
    ratings: &BTreeMap<u32, SkillProfile>,
) -> Vec<Option<f64>> {
    roster
        .teams
        .iter()
        .map(|team| {
            let mut sum = 0.0;
            let mut count = 0usize;
            for seat in team {
                if let Some(profile) = ratings.get(&seat.player.account_lo) {
                    sum += profile.mu;
                    count += 1;
                }
            }
            if count == 0 {
                None
            } else {
                Some(sum / count as f64)
            }
        })
        .collect()
}

fn spread(averages: &[Option<f64>]) -> f64 {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for avg in averages.iter().flatten() {
        lo = lo.min(*avg);
        hi = hi.max(*avg);
    }
    if hi < lo { 0.0 } else { hi - lo }
}

fn teams_are_fair(averages: &[Option<f64>], wait_secs: f64) -> bool {
    let rated: Vec<f64> = averages.iter().copied().flatten().collect();
    if rated.len() != 2 {
        return true;
    }
    is_fair_match(rated[0], rated[1], wait_secs)
}

struct PartyGroup<'a> {
    ticket_id: u64,
    players: &'a [TicketPlayer],
    home_team: usize,
}

fn team_has_avoid_conflict(
    assigned: &[&PartyGroup<'_>],
    candidate: &PartyGroup<'_>,
    now_unix: i64,
) -> bool {
    for group in assigned {
        for existing in group.players {
            for incoming in candidate.players {
                if existing
                    .profile
                    .avoid_state
                    .is_avoiding(incoming.account_lo, now_unix)
                    || incoming
                        .profile
                        .avoid_state
                        .is_avoiding(existing.account_lo, now_unix)
                {
                    return true;
                }
            }
        }
    }
    false
}

fn balance_roster(
    initial: MatchedRoster,
    all_tickets: &[QueueTicket],
    ratings: &BTreeMap<u32, SkillProfile>,
    targets: &[usize],
    role_slots: &BTreeMap<u8, u8>,
    now_unix: i64,
) -> MatchedRoster {
    if targets.len() < 2 {
        return initial;
    }
    let ticket_map: BTreeMap<u64, &QueueTicket> =
        all_tickets.iter().map(|t| (t.ticket_id, t)).collect();
    let mut account_to_ticket: BTreeMap<u32, u64> = BTreeMap::new();
    for tid in &initial.ticket_ids {
        if let Some(ticket) = ticket_map.get(tid) {
            for p in &ticket.players {
                account_to_ticket.insert(p.account_lo, *tid);
            }
        }
    }

    let mut groups: Vec<PartyGroup<'_>> = Vec::new();
    let mut seen_tickets = BTreeSet::new();
    for (team_idx, team) in initial.teams.iter().enumerate() {
        for seat in team {
            let Some(&tid) = account_to_ticket.get(&seat.player.account_lo) else {
                continue;
            };
            if !seen_tickets.insert(tid) {
                continue;
            }
            if let Some(ticket) = ticket_map.get(&tid) {
                groups.push(PartyGroup {
                    ticket_id: tid,
                    players: &ticket.players,
                    home_team: team_idx,
                });
            }
        }
    }

    let initial_spread = spread(&compute_team_averages(&initial, ratings));
    if groups.len() < 2 || initial_spread == 0.0 {
        return initial;
    }

    let mut state = BalanceState {
        groups: &groups,
        targets,
        role_slots,
        ratings,
        now_unix,
        card_guid: initial.card_guid,
        buckets: vec![Vec::new(); targets.len()],
        counts: vec![0; targets.len()],
        steps: 0,
        best_spread: initial_spread,
        best_roster: Some(initial),
    };
    state.search(0);
    state.best_roster.unwrap_or(MatchedRoster {
        ticket_ids: Vec::new(),
        card_guid: 0,
        teams: Vec::new(),
    })
}

struct BalanceState<'a> {
    groups: &'a [PartyGroup<'a>],
    targets: &'a [usize],
    role_slots: &'a BTreeMap<u8, u8>,
    ratings: &'a BTreeMap<u32, SkillProfile>,
    now_unix: i64,
    card_guid: u64,
    buckets: Vec<Vec<&'a PartyGroup<'a>>>,
    counts: Vec<usize>,
    steps: usize,
    best_spread: f64,
    best_roster: Option<MatchedRoster>,
}

impl<'a> BalanceState<'a> {
    fn search(&mut self, index: usize) {
        self.steps += 1;
        if self.steps > BALANCE_STEP_LIMIT || self.best_spread == 0.0 {
            return;
        }
        if index == self.groups.len() {
            if let Some(candidate) = self.build_candidate() {
                let candidate_spread = spread(&compute_team_averages(&candidate, self.ratings));
                if candidate_spread < self.best_spread - 1e-9 {
                    self.best_spread = candidate_spread;
                    self.best_roster = Some(candidate);
                }
            }
            return;
        }

        let group = &self.groups[index];
        let size = group.players.len();
        let mut order = Vec::with_capacity(self.targets.len());
        order.push(group.home_team);
        for team_idx in 0..self.targets.len() {
            if team_idx != group.home_team {
                order.push(team_idx);
            }
        }

        for team_idx in order {
            if self.counts[team_idx] + size > self.targets[team_idx] {
                continue;
            }
            if team_has_avoid_conflict(&self.buckets[team_idx], group, self.now_unix) {
                continue;
            }
            self.buckets[team_idx].push(group);
            self.counts[team_idx] += size;
            self.search(index + 1);
            self.counts[team_idx] -= size;
            self.buckets[team_idx].pop();
        }
    }

    fn build_candidate(&self) -> Option<MatchedRoster> {
        let mut ticket_ids = Vec::with_capacity(self.groups.len());
        let mut teams = Vec::with_capacity(self.targets.len());
        for (team_idx, bucket) in self.buckets.iter().enumerate() {
            let mut team_players = Vec::with_capacity(self.targets[team_idx]);
            for group in bucket {
                ticket_ids.push(group.ticket_id);
                team_players.extend(group.players.iter().cloned());
            }
            if team_players.len() != self.targets[team_idx] {
                return None;
            }
            let roles = assign_team_roles(&team_players, self.role_slots)?;
            let assigned = team_players
                .into_iter()
                .zip(roles)
                .enumerate()
                .map(|(slot, (player, role))| AssignedPlayer {
                    player,
                    team: team_idx as u8,
                    slot: slot as u8,
                    role,
                })
                .collect();
            teams.push(assigned);
        }
        Some(MatchedRoster {
            ticket_ids,
            card_guid: self.card_guid,
            teams,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        accounts::{Profile, account_id_for},
        jam_codec::Fields,
        lobby_login::Identity,
        lobby_queue::{ROLE_DAMAGE, ROLE_SUPPORT, ROLE_TANK},
        lobby_ranked::MatchRank,
    };

    fn test_player(account_lo: u32, party_id: [u64; 2], roles: Vec<u8>) -> TicketPlayer {
        TicketPlayer {
            account_lo,
            party_id,
            roles,
            skill_rating: 2500,
            match_rank: MatchRank::default(),
            profile: Profile {
                player_name: format!("P{account_lo}"),
                ..Profile::default()
            },
            identity: Identity::for_account(account_lo),
            portrait_frame: 0,
        }
    }

    fn solo(id: u32, enqueued_at_ms: u64, roles: Vec<u8>) -> QueueTicket {
        QueueTicket {
            ticket_id: u64::from(id),
            party_id: [u64::from(id), u64::from(id)],
            card_guid: 0x0630_0000_0000_00ed,
            queue_key: Fields::new(),
            players: vec![test_player(id, [u64::from(id), u64::from(id)], roles)],
            enqueued_at_ms,
        }
    }

    fn seat_team(roster: &MatchedRoster, account_lo: u32) -> Option<usize> {
        roster.teams.iter().enumerate().find_map(|(idx, team)| {
            team.iter()
                .any(|s| s.player.account_lo == account_lo)
                .then_some(idx)
        })
    }

    #[test]
    fn skill_window_expands_linearly_to_max_wait() {
        assert_eq!(WINDOW_BASE, 250.0);
        assert_eq!(WINDOW_GROWTH, 10.0);
        assert_eq!(WINDOW_MAX_WAIT, 120.0);
        assert_eq!(FAIR_FLOOR, 0.40);

        assert!((skill_window(0.0, SETTLED_SIGMA) - 250.0).abs() < 1e-9);
        assert!((skill_window(10.0, SETTLED_SIGMA) - 350.0).abs() < 1e-9);
        assert!((skill_window(45.0, SETTLED_SIGMA) - 700.0).abs() < 1e-9);
        assert!((skill_window(119.0, SETTLED_SIGMA) - 1440.0).abs() < 1e-9);
        assert!(skill_window(120.0, SETTLED_SIGMA).is_infinite());
        assert!(skill_window(500.0, SETTLED_SIGMA).is_infinite());

        // Uncertainty above SETTLED_SIGMA widens the window immediately.
        assert!((skill_window(0.0, 180.0) - 350.0).abs() < 1e-9);
        // Negative wait clamps to 0.
        assert!((skill_window(-5.0, SETTLED_SIGMA) - 250.0).abs() < 1e-9);
    }

    #[test]
    fn skill_window_keeps_far_ratings_apart_until_wait_expands() {
        let waiting = vec![
            solo(1, 0, Vec::new()),
            solo(2, 0, Vec::new()),
            solo(3, 0, Vec::new()),
            solo(4, 0, Vec::new()),
        ];
        let ratings = BTreeMap::from([
            (1, SkillProfile::settled(2000.0)),
            (2, SkillProfile::settled(2050.0)),
            (3, SkillProfile::settled(2650.0)),
            (4, SkillProfile::settled(2700.0)),
        ]);

        let at_zero = pick_roster_by_skill(
            &waiting,
            &ratings,
            &[2, 2],
            &BTreeMap::new(),
            false,
            0,
            1_700_000_000,
        );
        assert!(at_zero.roster.is_none());
        assert_eq!(at_zero.in_range_players, 2);
        assert_eq!(at_zero.waiting_players, 4);
        assert!((at_zero.window - WINDOW_BASE).abs() < 1e-9);

        let at_30s = pick_roster_by_skill(
            &waiting,
            &ratings,
            &[2, 2],
            &BTreeMap::new(),
            false,
            30_000,
            1_700_000_000,
        );
        assert!(at_30s.roster.is_none());

        let at_45s = pick_roster_by_skill(
            &waiting,
            &ratings,
            &[2, 2],
            &BTreeMap::new(),
            false,
            45_000,
            1_700_000_000,
        );
        let roster = at_45s.roster.expect("match should form at 45s");
        assert!(at_45s.fair);
        assert_eq!(at_45s.in_range_players, 4);
        assert!(roster.ticket_ids.contains(&1));
        assert!(spread(&at_45s.team_averages) < 1e-9);
    }

    #[test]
    fn fair_floor_holds_uneven_teams_until_decayed() {
        let waiting = vec![
            solo(1, 0, Vec::new()),
            solo(2, 0, Vec::new()),
            solo(3, 0, Vec::new()),
            solo(4, 0, Vec::new()),
        ];
        let ratings = BTreeMap::from([
            (1, SkillProfile::settled(2000.0)),
            (2, SkillProfile::settled(2000.0)),
            (3, SkillProfile::settled(2000.0)),
            (4, SkillProfile::settled(2400.0)),
        ]);

        let at_20s = pick_roster_by_skill(
            &waiting,
            &ratings,
            &[2, 2],
            &BTreeMap::new(),
            false,
            20_000,
            1_700_000_000,
        );
        assert!(at_20s.roster.is_some());
        assert!(!at_20s.fair);

        let at_max = pick_roster_by_skill(
            &waiting,
            &ratings,
            &[2, 2],
            &BTreeMap::new(),
            false,
            120_000,
            1_700_000_000,
        );
        assert!(at_max.roster.is_some());
        assert!(at_max.fair);
        assert!(at_max.window.is_infinite());
    }

    #[test]
    fn balance_preserves_parties_roles_and_avoid_predicate() {
        let now = 1_700_000_000i64;
        let roles = BTreeMap::from([(ROLE_DAMAGE, 1), (ROLE_TANK, 1), (ROLE_SUPPORT, 1)]);

        let id_1 = account_id_for("StrongDmg");
        let id_2 = account_id_for("StrongTank");
        let id_3 = account_id_for("WeakSupp");
        let id_4 = account_id_for("MidDmg");
        let id_5 = account_id_for("MidTank");
        let id_6 = account_id_for("StrongSupp");

        let mut p2 = test_player(id_2, [10, 10], vec![ROLE_TANK]);
        p2.profile.player_name = "StrongTank".into();
        let mut p3 = test_player(id_3, [20, 20], vec![ROLE_SUPPORT]);
        p3.profile.player_name = "WeakSupp".into();

        let mk_tickets = |avoid_weak: bool| {
            let mut p2_local = p2.clone();
            if avoid_weak {
                p2_local.profile.avoid_state.add_avoid("WeakSupp", now);
            }
            vec![
                QueueTicket {
                    ticket_id: 10,
                    party_id: [10, 10],
                    card_guid: 0x0630_0000_0000_00ed,
                    queue_key: Fields::new(),
                    players: vec![test_player(id_1, [10, 10], vec![ROLE_DAMAGE]), p2_local],
                    enqueued_at_ms: 0,
                },
                QueueTicket {
                    ticket_id: 20,
                    party_id: [20, 20],
                    card_guid: 0x0630_0000_0000_00ed,
                    queue_key: Fields::new(),
                    players: vec![p3.clone()],
                    enqueued_at_ms: 1,
                },
                QueueTicket {
                    ticket_id: 30,
                    party_id: [30, 30],
                    card_guid: 0x0630_0000_0000_00ed,
                    queue_key: Fields::new(),
                    players: vec![
                        test_player(id_4, [30, 30], vec![ROLE_DAMAGE]),
                        test_player(id_5, [30, 30], vec![ROLE_TANK]),
                    ],
                    enqueued_at_ms: 2,
                },
                QueueTicket {
                    ticket_id: 40,
                    party_id: [40, 40],
                    card_guid: 0x0630_0000_0000_00ed,
                    queue_key: Fields::new(),
                    players: vec![test_player(id_6, [40, 40], vec![ROLE_SUPPORT])],
                    enqueued_at_ms: 3,
                },
            ]
        };

        let ratings = BTreeMap::from([
            (id_1, SkillProfile::settled(3000.0)),
            (id_2, SkillProfile::settled(3000.0)),
            (id_3, SkillProfile::settled(1500.0)),
            (id_4, SkillProfile::settled(2000.0)),
            (id_5, SkillProfile::settled(2000.0)),
            (id_6, SkillProfile::settled(2500.0)),
        ]);

        // Without avoid: strong pair joins weak support (2500 vs 2167, spread ~333).
        let plan = pick_roster_by_skill(
            &mk_tickets(false),
            &ratings,
            &[3, 3],
            &roles,
            false,
            120_000,
            now,
        );
        let roster = plan.roster.expect("roster should form");
        assert!(plan.fair);
        assert!((spread(&plan.team_averages) - 1000.0 / 3.0).abs() < 1.0);
        assert_eq!(seat_team(&roster, id_1), seat_team(&roster, id_2));
        assert_eq!(seat_team(&roster, id_1), seat_team(&roster, id_3));
        assert_eq!(seat_team(&roster, id_4), seat_team(&roster, id_5));
        assert_eq!(seat_team(&roster, id_4), seat_team(&roster, id_6));

        // With avoid: strong pair must NOT share a team with WeakSupp.
        let avoided_plan = pick_roster_by_skill(
            &mk_tickets(true),
            &ratings,
            &[3, 3],
            &roles,
            false,
            120_000,
            now,
        );
        let avoided_roster = avoided_plan.roster.expect("roster should form with avoid");
        assert_eq!(
            seat_team(&avoided_roster, id_1),
            seat_team(&avoided_roster, id_2)
        );
        assert_ne!(
            seat_team(&avoided_roster, id_2),
            seat_team(&avoided_roster, id_3)
        );
        for team in &avoided_roster.teams {
            let mut role_counts = BTreeMap::new();
            for seat in team {
                *role_counts.entry(seat.role).or_insert(0usize) += 1;
            }
            assert_eq!(role_counts.get(&ROLE_DAMAGE), Some(&1));
            assert_eq!(role_counts.get(&ROLE_TANK), Some(&1));
            assert_eq!(role_counts.get(&ROLE_SUPPORT), Some(&1));
        }
    }
}
