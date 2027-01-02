//! Party-atomic queue matchmaker and VERSUS (`53001` / `53002`) builders.

use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::{
    accounts::Profile,
    jam_codec::{
        Fields,
        Value::{Array, Struct, Unsigned},
        id16,
    },
    lobby_login::Identity,
    lobby_player_messages,
    lobby_queue::{ANY_ROLE_ORDER, ROLE_DAMAGE, ROLE_SUPPORT, ROLE_TANK},
    lobby_ranked::MatchRank,
    lobby_transport::LobbyMessage,
    match_handoff::MATCH_LOBBY,
};

pub const VERSUS_MATCH_FOUND: u32 = 53001;
pub const VERSUS_TEAM_LIST: u32 = 53002;
const SEARCH_STEP_LIMIT: usize = 20_000;

#[derive(Clone, Debug)]
pub struct TicketPlayer {
    pub account_lo: u32,
    pub party_id: [u64; 2],
    pub roles: Vec<u8>,
    pub skill_rating: u16,
    pub match_rank: MatchRank,
    pub profile: Profile,
    pub identity: Identity,
    pub portrait_frame: u64,
}

#[derive(Clone, Debug)]
pub struct QueueTicket {
    pub ticket_id: u64,
    pub party_id: [u64; 2],
    pub card_guid: u64,
    pub queue_key: Fields,
    pub players: Vec<TicketPlayer>,
    pub enqueued_at_ms: u64,
}

#[derive(Clone, Debug)]
pub struct AssignedPlayer {
    pub player: TicketPlayer,
    pub team: u8,
    pub slot: u8,
    pub role: u8,
}

#[derive(Clone, Debug)]
pub struct MatchedRoster {
    pub ticket_ids: Vec<u64>,
    pub card_guid: u64,
    pub teams: Vec<Vec<AssignedPlayer>>,
}

/// Build a matched roster respecting party atomicity, team sizes, role slots, and avoid lists.
pub fn build_roster(
    tickets: &[QueueTicket],
    team_sizes: &[u8],
    role_slots: &BTreeMap<u8, u8>,
    free_for_all: bool,
) -> Option<MatchedRoster> {
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    build_roster_at(tickets, team_sizes, role_slots, free_for_all, now_unix)
}

/// Build a matched roster at an explicit Unix timestamp (seconds) so avoid expirations
/// can be evaluated deterministically.
pub fn build_roster_at(
    tickets: &[QueueTicket],
    team_sizes: &[u8],
    role_slots: &BTreeMap<u8, u8>,
    free_for_all: bool,
    now_unix: i64,
) -> Option<MatchedRoster> {
    let mut ordered = tickets.to_vec();
    ordered.sort_by_key(|t| (t.enqueued_at_ms, t.ticket_id));

    if free_for_all {
        let needed = usize::from(*team_sizes.first().unwrap_or(&0));
        if needed == 0 {
            return None;
        }
        let mut chosen_ids = Vec::new();
        let mut players = Vec::new();
        for ticket in ordered {
            if ticket.players.len() != 1 {
                continue;
            }
            chosen_ids.push(ticket.ticket_id);
            let slot = players.len() as u8;
            players.push(AssignedPlayer {
                player: ticket.players[0].clone(),
                team: crate::FREE_FOR_ALL_TEAM,
                slot,
                role: 0,
            });
            if players.len() == needed {
                return Some(MatchedRoster {
                    ticket_ids: chosen_ids,
                    card_guid: ticket.card_guid,
                    teams: vec![players],
                });
            }
        }
        return None;
    }

    let targets: Vec<usize> = team_sizes
        .iter()
        .copied()
        .filter(|&n| n > 0)
        .map(usize::from)
        .collect();
    if targets.is_empty() {
        return None;
    }

    let mut team_buckets: Vec<Vec<&QueueTicket>> = vec![Vec::new(); targets.len()];
    let mut team_counts = vec![0usize; targets.len()];
    let mut steps = 0usize;
    let card_guid = ordered.first()?.card_guid;

    if !assign_teams(
        &ordered,
        0,
        &targets,
        role_slots,
        now_unix,
        &mut team_buckets,
        &mut team_counts,
        &mut steps,
    ) {
        return None;
    }

    let mut ticket_ids = Vec::new();
    let mut teams = Vec::with_capacity(targets.len());
    for (team_idx, bucket) in team_buckets.into_iter().enumerate() {
        let mut team_players = Vec::new();
        for ticket in &bucket {
            ticket_ids.push(ticket.ticket_id);
            team_players.extend(ticket.players.iter().cloned());
        }
        let assigned_roles = assign_team_roles(&team_players, role_slots)?;
        let mut assigned = Vec::with_capacity(team_players.len());
        for (slot_idx, (player, role)) in team_players.into_iter().zip(assigned_roles).enumerate() {
            assigned.push(AssignedPlayer {
                player,
                team: team_idx as u8,
                slot: slot_idx as u8,
                role,
            });
        }
        teams.push(assigned);
    }

    Some(MatchedRoster {
        ticket_ids,
        card_guid,
        teams,
    })
}

fn team_has_avoid_conflict(
    bucket: &[&QueueTicket],
    candidate: &QueueTicket,
    now_unix: i64,
) -> bool {
    for existing_ticket in bucket {
        for existing in &existing_ticket.players {
            for incoming in &candidate.players {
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

#[allow(clippy::too_many_arguments)]
fn assign_teams<'a>(
    tickets: &'a [QueueTicket],
    index: usize,
    targets: &[usize],
    role_slots: &BTreeMap<u8, u8>,
    now_unix: i64,
    buckets: &mut [Vec<&'a QueueTicket>],
    counts: &mut [usize],
    steps: &mut usize,
) -> bool {
    if counts.iter().zip(targets.iter()).all(|(c, t)| c == t) {
        return buckets.iter().enumerate().all(|(idx, bucket)| {
            let players: Vec<_> = bucket
                .iter()
                .flat_map(|t| t.players.iter().cloned())
                .collect();
            players.len() == targets[idx] && assign_team_roles(&players, role_slots).is_some()
        });
    }
    if index >= tickets.len() || *steps >= SEARCH_STEP_LIMIT {
        return false;
    }
    *steps += 1;

    let ticket = &tickets[index];
    let size = ticket.players.len();
    for team_idx in 0..targets.len() {
        if counts[team_idx] + size > targets[team_idx] {
            continue;
        }
        // Symmetry break for identical empty teams.
        if team_idx > 0
            && counts[team_idx] == 0
            && counts[team_idx - 1] == 0
            && targets[team_idx] == targets[team_idx - 1]
        {
            continue;
        }
        if team_has_avoid_conflict(&buckets[team_idx], ticket, now_unix) {
            continue;
        }
        buckets[team_idx].push(ticket);
        counts[team_idx] += size;
        if assign_teams(
            tickets,
            index + 1,
            targets,
            role_slots,
            now_unix,
            buckets,
            counts,
            steps,
        ) {
            return true;
        }
        counts[team_idx] -= size;
        buckets[team_idx].pop();
    }

    // Also allow skipping this ticket if later tickets can fill remaining slots.
    assign_teams(
        tickets,
        index + 1,
        targets,
        role_slots,
        now_unix,
        buckets,
        counts,
        steps,
    )
}

/// Assign one role per player in a team respecting `role_slots` (or returning `0` for open queues).
pub fn assign_team_roles(
    players: &[TicketPlayer],
    role_slots: &BTreeMap<u8, u8>,
) -> Option<Vec<u8>> {
    if role_slots.is_empty() {
        return Some(vec![0; players.len()]);
    }
    let mut remaining = role_slots.clone();
    let mut chosen = vec![0u8; players.len()];
    if match_roles_dfs(players, 0, &mut remaining, &mut chosen) {
        Some(chosen)
    } else {
        None
    }
}

fn match_roles_dfs(
    players: &[TicketPlayer],
    index: usize,
    remaining: &mut BTreeMap<u8, u8>,
    chosen: &mut [u8],
) -> bool {
    if index == players.len() {
        return true;
    }
    let candidates: Vec<u8> = if players[index].roles.is_empty() {
        ANY_ROLE_ORDER.to_vec()
    } else {
        players[index]
            .roles
            .iter()
            .copied()
            .filter(|r| matches!(*r, ROLE_DAMAGE | ROLE_TANK | ROLE_SUPPORT))
            .collect()
    };
    for role in candidates {
        let Some(left) = remaining.get_mut(&role) else {
            continue;
        };
        if *left == 0 {
            continue;
        }
        *left -= 1;
        chosen[index] = role;
        if match_roles_dfs(players, index + 1, remaining, chosen) {
            return true;
        }
        if let Some(left) = remaining.get_mut(&role) {
            *left += 1;
        }
    }
    false
}

/// Build `VERSUS` (`53001`, `53002`) messages on `MATCH_LOBBY` for all players in the match.
pub fn versus_messages(
    match_id: [u64; 2],
    roster: &MatchedRoster,
    wall_time: u64,
) -> Vec<LobbyMessage> {
    let found = (
        MATCH_LOBBY,
        VERSUS_MATCH_FOUND,
        Fields::from([(
            0x78,
            Struct(Fields::from([
                (0x278, Struct(id16(match_id[0], match_id[1]))),
                (0x2a4, Unsigned(9)),
            ])),
        )]),
    );

    let mut entries = Vec::new();
    for team in &roster.teams {
        for member in team {
            let record = lobby_player_messages::record(
                &member.player.profile,
                member.player.identity,
                member.player.portrait_frame,
                wall_time,
            );
            let mut rating = Fields::new();
            if member.player.match_rank.skill_rating > 0 {
                rating.insert(
                    0x00,
                    Unsigned(u64::from(member.player.match_rank.skill_rating)),
                );
                rating.insert(
                    0x02,
                    Unsigned(u64::from(member.player.match_rank.top_500_place)),
                );
                rating.insert(0x04, Unsigned(u64::from(member.player.match_rank.tier)));
            }
            entries.push(Struct(Fields::from([
                (0x00, Struct(record)),
                (0x68, Struct(rating)),
                (
                    0x90,
                    Struct(id16(member.player.party_id[0], member.player.party_id[1])),
                ),
                (0xa8, Unsigned(u64::from(member.team))),
                (0xaf, Unsigned(u64::from(member.slot))),
                (0xb1, Unsigned(u64::from(member.role))),
            ])));
        }
    }

    let roster_msg = (
        MATCH_LOBBY,
        VERSUS_TEAM_LIST,
        Fields::from([(0x78, Array(entries))]),
    );
    vec![found, roster_msg]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lobby_queue::{ROLE_DAMAGE, ROLE_SUPPORT, ROLE_TANK};

    fn test_player(account_lo: u32, party_id: [u64; 2], roles: Vec<u8>) -> TicketPlayer {
        let profile = Profile {
            player_name: format!("P{account_lo}"),
            ..Profile::default()
        };
        TicketPlayer {
            account_lo,
            party_id,
            roles,
            skill_rating: 2500,
            match_rank: MatchRank::default(),
            profile,
            identity: Identity::for_account(account_lo),
            portrait_frame: 0,
        }
    }

    #[test]
    fn builds_role_locked_roster_preserving_parties_and_emits_versus() {
        let roles = BTreeMap::from([(ROLE_TANK, 1), (ROLE_DAMAGE, 1), (ROLE_SUPPORT, 1)]);
        let tickets = vec![
            QueueTicket {
                ticket_id: 1,
                party_id: [1, 1],
                card_guid: 0x0630_0000_0000_00ed,
                queue_key: Fields::new(),
                players: vec![
                    test_player(1, [1, 1], vec![ROLE_TANK]),
                    test_player(2, [1, 1], vec![ROLE_DAMAGE, ROLE_SUPPORT]),
                ],
                enqueued_at_ms: 10,
            },
            QueueTicket {
                ticket_id: 2,
                party_id: [2, 2],
                card_guid: 0x0630_0000_0000_00ed,
                queue_key: Fields::new(),
                players: vec![test_player(3, [2, 2], vec![ROLE_SUPPORT])],
                enqueued_at_ms: 20,
            },
            QueueTicket {
                ticket_id: 3,
                party_id: [3, 3],
                card_guid: 0x0630_0000_0000_00ed,
                queue_key: Fields::new(),
                players: vec![
                    test_player(4, [3, 3], vec![ROLE_TANK]),
                    test_player(5, [3, 3], vec![ROLE_DAMAGE]),
                    test_player(6, [3, 3], vec![ROLE_SUPPORT]),
                ],
                enqueued_at_ms: 30,
            },
        ];

        let roster = build_roster(&tickets, &[3, 3], &roles, false).expect("roster should match");
        assert_eq!(roster.teams.len(), 2);
        assert_eq!(roster.teams[0].len(), 3);
        assert_eq!(roster.teams[1].len(), 3);
        let msgs = versus_messages([9, 10], &roster, 1_800_000_000);
        assert_eq!(msgs[0].1, VERSUS_MATCH_FOUND);
        assert_eq!(msgs[1].1, VERSUS_TEAM_LIST);
    }

    #[test]
    fn matchmaker_never_places_avoided_player_on_avoiders_team() {
        use crate::accounts::account_id_for;
        let now = 1_700_000_000i64;
        let name_a = "AvoiderA";
        let name_b = "AvoidedB";
        let name_c = "NeutralC";
        let name_d = "NeutralD";
        let id_a = account_id_for(name_a);
        let id_b = account_id_for(name_b);
        let id_c = account_id_for(name_c);
        let id_d = account_id_for(name_d);

        let mut p_a = test_player(id_a, [1, 1], Vec::new());
        p_a.profile.player_name = name_a.into();
        p_a.profile.avoid_state.add_avoid(name_b, now);

        let mut p_b = test_player(id_b, [2, 2], Vec::new());
        p_b.profile.player_name = name_b.into();

        let mut p_c = test_player(id_c, [3, 3], Vec::new());
        p_c.profile.player_name = name_c.into();

        let mut p_d = test_player(id_d, [4, 4], Vec::new());
        p_d.profile.player_name = name_d.into();

        let mk = |ticket_id, p: TicketPlayer| QueueTicket {
            ticket_id,
            party_id: p.party_id,
            card_guid: 0x0630_0000_0000_00ed,
            queue_key: Fields::new(),
            players: vec![p],
            enqueued_at_ms: ticket_id,
        };
        let tickets = vec![mk(1, p_a), mk(2, p_b), mk(3, p_c), mk(4, p_d)];
        let roster =
            build_roster_at(&tickets, &[2, 2], &BTreeMap::new(), false, now).expect("roster");
        for team in &roster.teams {
            let ids: Vec<u32> = team.iter().map(|m| m.player.account_lo).collect();
            assert!(
                !(ids.contains(&id_a) && ids.contains(&id_b)),
                "avoided player must never share avoider's team: {ids:?}"
            );
        }

        // Single-team roster with only A and B cannot match while avoid is active.
        assert!(build_roster_at(&tickets[..2], &[2], &BTreeMap::new(), false, now).is_none());
        // After 7 days, avoid expires and A and B can share a team again.
        let after_expiry = now + crate::accounts::avoid::AVOID_DURATION_SECS + 1;
        assert!(
            build_roster_at(&tickets[..2], &[2], &BTreeMap::new(), false, after_expiry).is_some()
        );
    }
}
