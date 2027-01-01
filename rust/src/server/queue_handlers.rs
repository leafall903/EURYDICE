//! Role-queue matchmaking, priority passes, role-check (`44103..44107`, `52903`),
//! queue cancel (`44102`), and multi-party VERSUS (`53001`/`53002`) dispatch.

use std::{
    collections::BTreeMap,
    io,
    time::{SystemTime, UNIX_EPOCH},
};

use orpheus_lobby::{
    lobby_matchmaker::{
        AssignedPlayer, MatchedRoster, QueueTicket, TicketPlayer, build_roster, versus_messages,
    },
    lobby_passes::{self, Pool},
    lobby_queue::{
        PICKING, ROLE_DAMAGE, SEARCHING, STARTING, parse_lobby_answer, parse_role_list,
        wait_times_56200,
    },
    lobby_ranked::MatchRank,
    lobby_social::{Party, PartyRoleState},
    lobby_transport::LobbyMessage,
    match_handoff::{
        Handoff, enter_game, game_found, general_channel, match_channel, queue_entered, queue_left,
    },
    queue_catalog::QueueMapCandidate,
};
use orpheus_macro::recv;
use orpheus_wire::jam_codec::Fields;

use super::{
    LobbyCtx,
    launcher::{self, MatchLaunchSpec},
    match_id,
    social::{SocialHub, broadcast_party_state, push_to_peer},
};
use crate::{
    game_content::GameMap, game_service::MatchPlayer, lobby_practice, match_scene::PlayerCard,
    server::router::Opcode,
};

mod delivery;
pub(super) mod membership;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn pass_pool_for_card(ctx: &LobbyCtx<'_, '_>, card: u64) -> Pool {
    if ctx.lobby.queues.card(card).is_some_and(|c| c.competitive) {
        Pool::Competitive
    } else {
        Pool::QuickPlay
    }
}

pub(super) fn handle_queue_request(
    ctx: &mut LobbyCtx<'_, '_>,
    m: &LobbyMessage,
) -> Result<(), io::Error> {
    let Some((card, key)) = lobby_practice::matchmake_queue(m) else {
        return Ok(());
    };
    if ctx.lobby.seat_is_active(ctx.lease)? {
        return Ok(());
    }
    let me_lo = ctx.login.identity.account_lo;
    let now = now_secs();

    let (party_members, pid, is_role_queue, reservation, replaced) = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        let replaced = membership::queued_card(&social, pid)
            .and_then(|_| membership::cancel(&mut social, pid));
        let has_roles = ctx
            .lobby
            .queues
            .card(card)
            .is_some_and(|c| !c.role_slots.is_empty());
        let members = social
            .state
            .parties
            .get(&pid)
            .map(|p| p.members.clone())
            .unwrap_or_else(|| vec![me_lo]);
        if has_roles {
            if let Some(party) = social.state.parties.get_mut(&pid) {
                party.queue_key = Some(key.clone());
                party.queue_state = u64::from(if members.len() > 1 {
                    PICKING
                } else {
                    SEARCHING
                });
                party.role_states.clear();
                party.role_states.insert(
                    me_lo,
                    PartyRoleState {
                        picked_roles: Vec::new(),
                        accepted: true,
                        ready: members.len() == 1,
                        pass_role: None,
                    },
                );
            }
        } else if let Some(party) = social.state.parties.get_mut(&pid) {
            party.queue_key = Some(key.clone());
            party.queue_state = 0;
            party.role_states.clear();
        }
        let reservation = reserve_ticket(&mut social, pid, card, &key, now, members.len())?;
        (members, pid, has_roles, reservation, replaced)
    };

    if let Err(error) = membership::notify(ctx, replaced) {
        orpheus_core::log_warn!("lobby", "could not settle replaced queue request: {error}");
    }
    let entered = queue_entered(key.clone());
    for &member_lo in &party_members {
        let _ = push_to_peer(ctx.lobby, member_lo, entered.clone());
    }

    if is_role_queue {
        let waits = wait_times_56200();
        for &member_lo in &party_members {
            let _ = push_to_peer(ctx.lobby, member_lo, waits.clone());
        }
        broadcast_party_state(ctx.lobby, pid, now);
    }

    if let Some(id) = reservation {
        let players = ticket_players(ctx, pid, &party_members);
        let (published, departure) = {
            let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
            membership::publish(&mut social, card, id, players)
        };
        if let Some(departure) = departure {
            membership::notify(ctx, [departure])?;
            broadcast_party_state(ctx.lobby, pid, now);
        }
        if !published? {
            return Ok(());
        }
        try_matchmake_card(ctx, card, now)?;
        if party_members.len() > 1 {
            return Ok(());
        }
        // A matched, cancelled or superseded ticket no longer belongs to
        // this request. Withdraw only our own pending ticket before solo play.
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let still_solo = social.state.parties.get(&pid).is_some_and(|party| {
            party.members == party_members && party.queue_key.as_ref() == Some(&key)
        });
        if !still_solo
            || !social
                .queue_tickets
                .get_mut(&card)
                .is_some_and(|tickets| claim_tickets(tickets, &[id]))
        {
            return Ok(());
        }
    }

    // Solo fallback: launch immediately via unified launcher so Practice / Solo QP works seamlessly.
    if ctx.lobby.seat_is_active(ctx.lease)? {
        return Ok(());
    }
    ctx.lobby
        .leave_custom_room_before_launch(ctx.lease, ctx.session)?;
    let ranked = ctx.lobby.queues.card(card).is_some_and(|c| c.competitive);
    let seat = launcher::launch_solo_match(
        ctx.lobby,
        ctx.login,
        MatchLaunchSpec::Queue {
            card,
            key,
            wall_time: ctx.wall_time,
            events: ctx.events,
        },
        ctx.session.local_ipv4(),
        ctx.session.peer_ipv4(),
        |message| ctx.session.send(message),
    )?;
    if let Some(seat) = seat {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        social.register_non_custom_lobby(me_lo, &ctx.lease.replaced, &seat.handoff, ranked, None);
        drop(social);
        ctx.lease.set_seat(Some(seat));
    }
    Ok(())
}

pub(super) fn handle_cancel_request(
    ctx: &LobbyCtx<'_, '_>,
    _m: &LobbyMessage,
) -> Result<(), io::Error> {
    let me_lo = ctx.login.identity.account_lo;
    let now = now_secs();
    let (pid, departure) = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        (pid, membership::cancel(&mut social, pid))
    };
    membership::notify(ctx, departure)?;
    broadcast_party_state(ctx.lobby, pid, now);
    Ok(())
}

#[recv(ReqSetRoles)]
fn handle_set_roles(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    let me_lo = ctx.login.identity.account_lo;
    let roles = parse_role_list(&m.2);
    let now = now_secs();
    let (pid, ready_card) = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        (pid, set_party_roles(&mut social, pid, me_lo, roles))
    };
    broadcast_party_state(ctx.lobby, pid, now);
    if let Some(card) = ready_card {
        try_matchmake_card(ctx, card, now)?;
    }
    Ok(())
}

fn set_party_roles(
    social: &mut SocialHub,
    pid: [u64; 2],
    account: u32,
    roles: Vec<u8>,
) -> Option<u64> {
    let party = social.state.parties.get_mut(&pid)?;
    party.queue_key.as_ref()?;
    if party.queue_state == 0 || !party.members.contains(&account) {
        return None;
    }
    let entry = party.role_states.entry(account).or_default();
    entry.picked_roles = roles;
    entry.accepted = true;
    entry.ready = !entry.picked_roles.is_empty();
    if !party
        .members
        .iter()
        .all(|member| party.role_states.get(member).is_some_and(|role| role.ready))
    {
        party.queue_state = u64::from(STARTING);
        return None;
    }
    party.queue_state = u64::from(SEARCHING);
    social.queue_tickets.iter().find_map(|(&card, tickets)| {
        tickets
            .iter()
            .any(|ticket| {
                ticket.party_id == pid
                    && !ticket.players.is_empty()
                    && ticket_matches_party(party, ticket)
            })
            .then_some(card)
    })
}

#[recv(ReqAcceptRoleCheck, ReqDeclineRoleCheck)]
fn handle_role_check_answer(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    let me_lo = ctx.login.identity.account_lo;
    let accept = m.1 == 44104;
    let now = now_secs();
    if !accept {
        return handle_cancel_request(ctx, m);
    }
    let pid_opt = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        if let Some(party) = social.state.parties.get_mut(&pid) {
            let entry = party.role_states.entry(me_lo).or_insert(PartyRoleState {
                picked_roles: Vec::new(),
                accepted: true,
                ready: false,
                pass_role: None,
            });
            entry.accepted = true;
        }
        Some(pid)
    };
    if let Some(pid) = pid_opt {
        broadcast_party_state(ctx.lobby, pid, now);
    }
    Ok(())
}

#[recv(ReqPassRole)]
fn handle_pass_role(ctx: &mut LobbyCtx<'_, '_>, m: &LobbyMessage) -> Result<(), io::Error> {
    let me_lo = ctx.login.identity.account_lo;
    let pass_roles = parse_role_list(&m.2);
    let pass_role = pass_roles.first().copied().filter(|&r| r == ROLE_DAMAGE);
    let now = now_secs();
    let (pid, spent) = {
        let mut profile = ctx.login.account.profile();
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        let card = membership::queued_card(&social, pid);
        let role_state = social
            .state
            .parties
            .get_mut(&pid)
            .and_then(|p| p.role_states.get_mut(&me_lo));
        let spent = match (card, pass_role, role_state) {
            (Some(card), Some(role), Some(state)) => {
                membership::spend_pass(state, &mut profile, role, pass_pool_for_card(ctx, card))?
            }
            _ => false,
        };
        (pid, spent)
    };
    if spent {
        let msg = lobby_passes::counts(&ctx.login.account.profile())?;
        ctx.login.account.save()?;
        ctx.session.send(&msg)?;
    }
    broadcast_party_state(ctx.lobby, pid, now);
    Ok(())
}

#[recv(ReqChangeRole)]
fn handle_change_role(ctx: &mut LobbyCtx<'_, '_>, _m: &LobbyMessage) -> Result<(), io::Error> {
    let me_lo = ctx.login.identity.account_lo;
    let now = now_secs();
    let pid_opt = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let pid = social.state.ensure_solo_party(me_lo, true);
        if let Some(party) = social
            .state
            .parties
            .get_mut(&pid)
            .filter(|party| party.queue_state != 0)
        {
            if let Some(entry) = party.role_states.get_mut(&me_lo) {
                entry.ready = false;
            }
            party.queue_state = u64::from(PICKING);
        }
        Some(pid)
    };
    if let Some(pid) = pid_opt {
        broadcast_party_state(ctx.lobby, pid, now);
    }
    Ok(())
}

#[recv(ReqMatchLobbyAnswer)]
fn handle_match_lobby_answer(
    ctx: &mut LobbyCtx<'_, '_>,
    m: &LobbyMessage,
) -> Result<(), io::Error> {
    let accepted = parse_lobby_answer(&m.2);
    if !accepted {
        return handle_cancel_request(ctx, m);
    }
    Ok(())
}

fn withdraw_party(social: &mut SocialHub, party_id: [u64; 2]) -> Option<u64> {
    let mut withdrawn = social
        .opening_tickets
        .remove(&party_id)
        .map(|(card, _)| card);
    for (&card, tickets) in &mut social.queue_tickets {
        let before = tickets.len();
        tickets.retain(|ticket| ticket.party_id != party_id);
        if tickets.len() != before {
            withdrawn = Some(card);
        }
    }
    withdrawn
}

// Reserve the request's generation before account I/O. An empty reservation
// is cancellable but never participates in allocation.
fn reserve_ticket(
    social: &mut SocialHub,
    party_id: [u64; 2],
    card_guid: u64,
    queue_key: &Fields,
    now_secs: u64,
    member_count: usize,
) -> io::Result<Option<u64>> {
    withdraw_party(social, party_id);
    if member_count == 1
        && social
            .queue_tickets
            .get(&card_guid)
            .is_none_or(Vec::is_empty)
    {
        return Ok(None);
    }
    let ticket_id = social.next_ticket_id;
    social.next_ticket_id = ticket_id
        .checked_add(1)
        .ok_or_else(|| io::Error::other("queue ticket IDs exhausted"))?;
    social
        .queue_tickets
        .entry(card_guid)
        .or_default()
        .push(QueueTicket {
            ticket_id,
            party_id,
            card_guid,
            queue_key: queue_key.clone(),
            players: Vec::new(),
            enqueued_at_ms: now_secs.saturating_mul(1000),
        });
    Ok(Some(ticket_id))
}

fn ticket_players(
    ctx: &LobbyCtx<'_, '_>,
    party_id: [u64; 2],
    members: &[u32],
) -> io::Result<Vec<TicketPlayer>> {
    let mut players = Vec::new();
    for &lo in members {
        if let Some(acc) = ctx.lobby.accounts.by_id(lo)? {
            let p = acc.profile().clone();
            let frame = ctx.lobby.collection.portrait_frame(&p);
            players.push(TicketPlayer {
                account_lo: lo,
                party_id,
                roles: Vec::new(),
                skill_rating: 2500,
                match_rank: MatchRank::default(),
                profile: p,
                identity: orpheus_lobby::lobby_login::Identity::for_account(lo),
                portrait_frame: frame,
            });
        } else {
            return Ok(Vec::new());
        }
    }
    Ok(players)
}

fn publish_ticket(
    social: &mut SocialHub,
    card: u64,
    id: u64,
    players: io::Result<Vec<TicketPlayer>>,
) -> io::Result<bool> {
    let list = social.queue_tickets.entry(card).or_default();
    let Some(index) = list
        .iter()
        .position(|t| t.ticket_id == id && t.players.is_empty())
    else {
        return players.map(|_| false);
    };
    let mut ticket = list.remove(index);
    ticket.players = players?;
    if ticket.players.is_empty()
        || !social
            .state
            .parties
            .get(&ticket.party_id)
            .is_some_and(|p| ticket_matches_party(p, &ticket))
    {
        return Ok(false);
    }
    list.insert(index, ticket);
    Ok(true)
}

fn select_queued_room<T>(
    candidates: &[QueueMapCandidate],
    tickets: &[QueueTicket],
    role_slots: &BTreeMap<u8, u8>,
    mut prepare: impl FnMut(&QueueMapCandidate) -> io::Result<Option<T>>,
) -> io::Result<Option<(MatchedRoster, T)>> {
    // Alternative maps can share a roster shape. Avoid repeating a failed
    // party allocation for each map in the same rotation.
    let mut unmatched = std::collections::BTreeSet::new();
    for candidate in candidates {
        let shape = (candidate.team_sizes, candidate.free_for_all);
        if unmatched.contains(&shape) {
            continue;
        }
        let Some(roster) = build_roster(
            tickets,
            &candidate.team_sizes,
            role_slots,
            candidate.free_for_all,
        ) else {
            unmatched.insert(shape);
            continue;
        };
        if let Some(scene) = prepare(candidate)? {
            return Ok(Some((roster, scene)));
        }
    }
    Ok(None)
}

fn claim_tickets(tickets: &mut Vec<QueueTicket>, selected: &[u64]) -> bool {
    if selected.is_empty()
        || !selected
            .iter()
            .all(|id| tickets.iter().any(|ticket| ticket.ticket_id == *id))
    {
        return false;
    }
    tickets.retain(|ticket| !selected.contains(&ticket.ticket_id));
    true
}

fn ticket_matches_party(party: &Party, ticket: &QueueTicket) -> bool {
    party.queue_key.as_ref() == Some(&ticket.queue_key)
        && party.members.len() == ticket.players.len()
        && party.members.iter().all(|member| {
            ticket
                .players
                .iter()
                .any(|p| p.account_lo == *member && p.party_id == party.party_id)
        })
}

fn ready_ticket(party: &Party, ticket: &QueueTicket) -> bool {
    !ticket.players.is_empty()
        && (party.queue_state == 0 || party.queue_state == u64::from(SEARCHING))
}

fn picked_roles(party: &Party, account: u32) -> &[u8] {
    party
        .role_states
        .get(&account)
        .map(|state| state.picked_roles.as_slice())
        .unwrap_or_default()
}

fn ticket_is_current(social: &SocialHub, ticket: &QueueTicket) -> bool {
    let parties = &social.state.parties;
    parties.get(&ticket.party_id).is_some_and(|party| {
        ticket_matches_party(party, ticket)
            && ready_ticket(party, ticket)
            && ticket
                .players
                .iter()
                .all(|player| player.roles == picked_roles(party, player.account_lo))
    })
}

fn matching_tickets(social: &mut SocialHub, card: u64) -> Vec<QueueTicket> {
    let parties = &social.state.parties;
    let Some(list) = social.queue_tickets.get_mut(&card) else {
        return Vec::new();
    };
    list.retain(|ticket| {
        ticket.players.is_empty()
            || parties
                .get(&ticket.party_id)
                .is_some_and(|p| ticket_matches_party(p, ticket))
    });
    let mut tickets = Vec::new();
    for ticket in list {
        let Some(party) = parties.get(&ticket.party_id) else {
            continue;
        };
        if ready_ticket(party, ticket) {
            // Role choices may arrive after queue entry. Sample them together
            // and validate the same choices again before claiming the roster.
            let mut snapshot = ticket.clone();
            for player in &mut snapshot.players {
                player.roles = picked_roles(party, player.account_lo).to_vec();
            }
            tickets.push(snapshot);
        }
    }
    tickets
}

fn owns_opening(social: &SocialHub, ticket: &QueueTicket) -> bool {
    social.opening_tickets.get(&ticket.party_id) == Some(&(ticket.card_guid, ticket.ticket_id))
}

// A party can cancel or enqueue an identical key during open_prepared. Only
// the original generation may consume or restore its ticket. Recheck all
// parties before publishing even one handoff.
fn finish_roster(
    social: &mut SocialHub,
    tickets: &[QueueTicket],
    selected: &[u64],
    opened: bool,
) -> bool {
    let claimed = tickets.iter().filter(|t| selected.contains(&t.ticket_id));
    let commit = opened
        && !selected.is_empty()
        && claimed.clone().count() == selected.len()
        && claimed
            .clone()
            .all(|t| owns_opening(social, t) && ticket_is_current(social, t));
    for ticket in claimed {
        if !owns_opening(social, ticket) {
            continue;
        }
        social.opening_tickets.remove(&ticket.party_id);
        let Some(party) = social.state.parties.get_mut(&ticket.party_id) else {
            continue;
        };
        if commit {
            party.queue_key = None;
            party.queue_state = 0;
            party.role_states.clear();
        } else if ticket_matches_party(party, ticket) {
            // Role changes are sampled again on the next attempt.
            social
                .queue_tickets
                .entry(ticket.card_guid)
                .or_default()
                .push(ticket.clone());
        }
    }
    commit
}

fn claim_roster(
    social: &mut SocialHub,
    card: u64,
    tickets: &[QueueTicket],
    selected: &[u64],
) -> bool {
    if !selected.iter().all(|id| {
        tickets.iter().any(|ticket| {
            ticket.ticket_id == *id
                && ticket.card_guid == card
                && !social.opening_tickets.contains_key(&ticket.party_id)
                && ticket_is_current(social, ticket)
        })
    }) || !social
        .queue_tickets
        .get_mut(&card)
        .is_some_and(|list| claim_tickets(list, selected))
    {
        return false;
    }
    for ticket in tickets.iter().filter(|t| selected.contains(&t.ticket_id)) {
        social
            .opening_tickets
            .insert(ticket.party_id, (card, ticket.ticket_id));
    }
    true
}

fn queue_participant(
    map: &GameMap,
    member: &AssignedPlayer,
    mut card: PlayerCard,
    tournament: bool,
    ranked: bool,
) -> io::Result<(MatchPlayer, PlayerCard, Option<i8>)> {
    // The FFA roster carries the wire team. The room holds its single
    // capacity in slot zero, as for solo and custom game admission.
    let team = match (map.free_for_all, member.team) {
        (true, orpheus_core::FREE_FOR_ALL_TEAM) => 0,
        (false, 0 | 1) => member.team,
        _ => return Err(io::Error::other("queue team disagrees with prepared map")),
    };
    if map
        .team_sizes
        .get(usize::from(team))
        .is_none_or(|&capacity| member.slot >= capacity)
    {
        return Err(io::Error::other(
            "queue seat exceeds prepared team capacity",
        ));
    }
    let slot =
        i8::try_from(member.slot).map_err(|_| io::Error::other("queue seat index out of range"))?;
    let role =
        i8::try_from(member.role).map_err(|_| io::Error::other("queue role out of range"))?;
    card.role = (role != 0).then_some(role);
    Ok((
        MatchPlayer {
            name: member.player.profile.player_name.clone(),
            team,
            tournament,
            ranked,
        },
        card,
        Some(slot),
    ))
}

fn queue_transfers(
    mid: [u64; 2],
    seats: usize,
    handoffs: &[Handoff],
    host: &str,
    port: u16,
) -> io::Result<Vec<[LobbyMessage; 3]>> {
    let mut connections = std::collections::BTreeSet::new();
    if handoffs.len() != seats
        || handoffs
            .iter()
            .any(|h| h.match_id != mid || !connections.insert(h.conn))
    {
        return Err(io::Error::other(
            "queue handoffs disagree with the prepared roster",
        ));
    }
    handoffs
        .iter()
        .map(|handoff| enter_game(general_channel(), match_channel(mid), handoff, host, port))
        .collect()
}

fn try_matchmake_card(ctx: &LobbyCtx<'_, '_>, card_guid: u64, wall_time: u64) -> io::Result<()> {
    let Some(card) = ctx.lobby.queues.card(card_guid) else {
        return Ok(());
    };
    let mut tickets = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        matching_tickets(&mut social, card_guid)
    };
    // Keep an offline party's ticket for reconnect, but do not let it block
    // another complete roster behind it.
    let online = super::social::online_account_ids(ctx.lobby);
    tickets.retain(|t| t.players.iter().all(|p| online.contains(&p.account_lo)));
    if tickets.is_empty() {
        return Ok(());
    }
    let candidates =
        launcher::queue_candidates(ctx.lobby, card_guid, ctx.wall_time, ctx.events, wall_time);
    let Some((roster, scene)) =
        select_queued_room(&candidates, &tickets, &card.role_slots, |candidate| {
            launcher::prepare_queue_candidate(ctx.lobby, candidate)
        })?
    else {
        return Ok(());
    };

    let mid = match_id()?;
    let mut participants = Vec::new();
    let mut assigned_flat = Vec::new();
    for team in &roster.teams {
        for member in team {
            let Some(acc) = ctx.lobby.accounts.by_id(member.player.account_lo)? else {
                return Ok(());
            };
            let login_stub = orpheus_lobby::lobby_session::PreparedLogin {
                account: acc,
                identity: member.player.identity,
                tournament: ctx.login.tournament,
            };
            let player_card =
                lobby_practice::player_card(&login_stub, &ctx.lobby.assets, &ctx.lobby.collection)?;
            let ticket = tickets
                .iter()
                .find(|ticket| ticket.party_id == member.player.party_id)
                .ok_or_else(|| io::Error::other("matched party has no ticket"))?;
            participants.push(queue_participant(
                scene.map(),
                member,
                player_card,
                ctx.login.tournament,
                card.competitive,
            )?);
            let Some(peer) = delivery::Peer::capture(ctx.lobby, member.player.account_lo) else {
                return Ok(());
            };
            assigned_flat.push((peer, ticket.queue_key.clone()));
        }
    }

    // Preparation can span a cancellation or a requeue. Recheck all tickets
    // together, without holding the social mutex across the worker request.
    {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        if !claim_roster(&mut social, card_guid, &tickets, &roster.ticket_ids) {
            return Ok(());
        }
    }
    let handoffs = match ctx.lobby.game.open_prepared(mid, scene, participants) {
        Ok(handoffs) => handoffs,
        Err(error) => {
            let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
            finish_roster(&mut social, &tickets, &roster.ticket_ids, false);
            return Err(error);
        }
    };
    let game_host = ctx
        .lobby
        .game_host_for(ctx.session.local_ipv4(), ctx.session.peer_ipv4());
    let game_port = ctx.lobby.game.local_addr().port();
    let transfers = queue_transfers(mid, assigned_flat.len(), &handoffs, &game_host, game_port);
    let ready = transfers.is_ok()
        && assigned_flat
            .iter()
            .all(|(peer, _)| peer.current(ctx.lobby));
    let committed = {
        let mut social = ctx.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        finish_roster(&mut social, &tickets, &roster.ticket_ids, ready)
    };
    if !committed {
        let mut errors =
            delivery::release_unclaimed(mid, &handoffs, |h| ctx.lobby.game.release_seat(h));
        if errors.is_empty() {
            return transfers.map(|_| ());
        }
        if let Err(error) = transfers {
            errors.push(error.to_string());
        }
        return Err(io::Error::other(errors.join(", ")));
    }

    let versus = versus_messages(mid, &roster, wall_time);
    let versus_pair = versus
        .first()
        .zip(versus.get(1))
        .map(|(a, b)| (a.2.clone(), b.2.clone()));
    let mut release_errors = Vec::new();
    for (((peer, queue_key), handoff), transfer) in
        assigned_flat.into_iter().zip(handoffs).zip(transfers?)
    {
        let stopped = queue_left(queue_key.clone(), 1);
        let banner = game_found(queue_key, mid, versus_pair.clone());
        if let Err(error) = peer.dispatch(
            &ctx.lobby.social,
            &handoff,
            card.competitive,
            std::iter::once(stopped).chain(banner).chain(transfer),
            |h| ctx.lobby.game.release_seat(h),
        ) {
            release_errors.push(error.to_string());
        }
    }
    if !release_errors.is_empty() {
        return Err(io::Error::other(release_errors.join(", ")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn contract() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../fixtures/behavior/queue-party-admission-v1.json"
        ))
        .unwrap()
    }

    pub(super) fn ticket(id: u64, party_id: [u64; 2], accounts: &[u32]) -> QueueTicket {
        QueueTicket {
            ticket_id: id,
            party_id,
            card_guid: 1,
            queue_key: Fields::new(),
            players: accounts
                .iter()
                .map(|&account_lo| TicketPlayer {
                    account_lo,
                    party_id,
                    roles: Vec::new(),
                    skill_rating: 2500,
                    match_rank: MatchRank::default(),
                    profile: Default::default(),
                    identity: orpheus_lobby::lobby_login::Identity::for_account(account_lo),
                    portrait_frame: 0,
                })
                .collect(),
            enqueued_at_ms: id,
        }
    }

    #[test]
    fn match_uses_available_map_capacity_and_claims_whole_parties_once() {
        let case = contract();
        let mut tickets = vec![ticket(1, [1, 0], &[1, 2]), ticket(2, [2, 0], &[3])];
        let candidates = case["input"]["maps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| QueueMapCandidate {
                card_guid: 1,
                card_name: String::new(),
                map_guid: row["id"].as_u64().unwrap(),
                ruleset_guid: row["preset"].as_u64(),
                mode_guid: 20,
                mode_name: String::new(),
                free_for_all: false,
                team_sizes: serde_json::from_value(row["seats"].clone()).unwrap(),
                competitive: false,
                junkenstein: None,
            })
            .collect::<Vec<_>>();
        let roles = BTreeMap::new();
        assert!(
            select_queued_room(&candidates, &tickets, &roles, |_| Ok(None::<u64>))
                .unwrap()
                .is_none()
        );
        let mut attempts = Vec::new();
        let (roster, preset) = select_queued_room(&candidates, &tickets, &roles, |candidate| {
            attempts.push(candidate.map_guid);
            Ok(if case["input"]["unavailable"] == candidate.map_guid {
                None
            } else {
                candidate.ruleset_guid
            })
        })
        .unwrap()
        .unwrap();
        assert_eq!(case["expected"]["attempts"], serde_json::json!(attempts));
        assert_eq!(case["expected"]["preset"], preset);
        let assigned = roster
            .teams
            .iter()
            .map(|team| {
                team.iter()
                    .map(|seat| seat.player.account_lo)
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        assert_eq!(case["expected"]["teams"], serde_json::json!(assigned));
        assert!(!claim_tickets(&mut tickets, &[1, 3]));
        assert!(claim_tickets(&mut tickets, &roster.ticket_ids));
        assert!(!claim_tickets(&mut tickets, &roster.ticket_ids));
        assert!(tickets.is_empty());
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the 104319 runtime in ORPHEUS_RUNTIME_DIR"]
    fn prepared_queue_retries_the_same_parties_after_missing_encounter_inputs() {
        use crate::{
            game_content::MapCatalog, queue_catalog::QueueCatalog, scene_assets::SceneAssets,
        };
        let runtime = std::path::PathBuf::from(std::env::var_os("ORPHEUS_RUNTIME_DIR").unwrap());
        let data = runtime.join("data");
        let queues = QueueCatalog::load(data.join("game_queues_174.json")).unwrap();
        let maps = MapCatalog::load(data.join("game_maps_174.json")).unwrap();
        let assets = SceneAssets::load(&runtime).unwrap();
        let card = 0x0630_0000_0000_003c;
        let roles = &queues.card(card).unwrap().role_slots;
        let candidates = queues.candidates(card, &[], 0);
        assert!(candidates.iter().all(|c| c.junkenstein.is_some()));
        let mut missing = candidates.clone();
        for row in &mut missing {
            row.junkenstein = None;
        }
        let case = contract();
        let groups: [[u32; 2]; 2] =
            serde_json::from_value(case["input"]["opening"]["parties"].clone()).unwrap();
        let mut social = SocialHub::default();
        let ids = groups.map(|members| {
            let pid = party(&mut social, &members);
            let id = reserve(&mut social, pid, card);
            assert!(
                publish_ticket(&mut social, card, id, Ok(ticket(id, pid, &members).players))
                    .unwrap()
            );
            id
        });
        let prepare = |candidate: &QueueMapCandidate| {
            launcher::prepare_queue_candidate_parts(&maps, &assets, candidate)
        };
        let first = matching_tickets(&mut social, card);
        assert!(
            select_queued_room(&missing, &first, roles, prepare)
                .unwrap()
                .is_none()
        );
        assert!(social.opening_tickets.is_empty());
        let retry = matching_tickets(&mut social, card);
        assert_eq!(retry.iter().map(|t| t.ticket_id).collect::<Vec<_>>(), ids);
        let (roster, scene) = select_queued_room(&candidates, &retry, roles, prepare)
            .unwrap()
            .unwrap();
        assert!(scene.encounter_snapshot().is_some());
        assert_eq!(roster.ticket_ids.len(), ids.len());
        assert!(claim_roster(&mut social, card, &retry, &roster.ticket_ids));
        assert!(finish_roster(&mut social, &retry, &roster.ticket_ids, true));
        assert!(matching_tickets(&mut social, card).is_empty());
    }

    #[test]
    fn failed_open_does_not_restore_cancelled_or_replaced_tickets() {
        let mut social = SocialHub::default();
        let party = social.state.ensure_solo_party(5, true);
        let prior = [ticket(1, party, &[5])];
        assert!(!finish_roster(&mut social, &prior, &[1], false));
        assert!(social.queue_tickets.is_empty());
        social.state.parties.get_mut(&party).unwrap().queue_key = Some(Fields::new());
        assert!(ticket_is_current(&social, &prior[0]));
        assert!(!ticket_is_current(&social, &ticket(1, party, &[5, 6])));
        social.queue_tickets.insert(1, prior.to_vec());
        assert!(claim_roster(&mut social, 1, &prior, &[1]));
        assert!(!finish_roster(&mut social, &prior, &[1], false));
        assert_eq!(social.queue_tickets[&1][0].ticket_id, 1);
        social.queue_tickets.insert(1, vec![ticket(2, party, &[5])]);
        assert!(!finish_roster(&mut social, &prior, &[1], false));
        assert_eq!(social.queue_tickets[&1].len(), 1);
        assert_eq!(social.queue_tickets[&1][0].ticket_id, 2);
    }

    fn party(social: &mut SocialHub, accounts: &[u32]) -> [u64; 2] {
        let pid = social.state.ensure_solo_party(accounts[0], true);
        let group = social.state.parties.get_mut(&pid).unwrap();
        group.members = accounts.to_vec();
        group.queue_key = Some(Fields::new());
        pid
    }

    pub(super) fn reserve(social: &mut SocialHub, pid: [u64; 2], card: u64) -> u64 {
        reserve_ticket(social, pid, card, &Fields::new(), 1, 2)
            .unwrap()
            .unwrap()
    }

    #[test]
    fn prepared_queue_seats_keep_roles_and_ffa_wire_team_on_player_create() {
        use crate::match_scene::{PlayerAppearance, player_create, team_bit};
        use crate::world::{ComponentValue, Operation};
        let case = contract();
        let input = &case["input"]["rotation"];
        let accounts: [u32; 2] = serde_json::from_value(input["party"].clone()).unwrap();
        let [damage, tank]: [u8; 2] = serde_json::from_value(input["roles"].clone()).unwrap();
        let mut tickets = [
            ticket(1, [1, 0], &accounts[..1]),
            ticket(2, [2, 0], &accounts[1..]),
        ];
        tickets[0].players[0].roles = vec![tank];
        tickets[1].players[0].roles = vec![damage];
        for (ffa, expected) in [(true, "ffa_seats"), (false, "role_seats")] {
            let mut map = GameMap::practice_range();
            map.team_sizes = serde_json::from_value(input["seats"].clone()).unwrap();
            map.free_for_all = ffa;
            let slots = BTreeMap::from([(damage, 1), (tank, 1)]);
            let roster = build_roster(&tickets, &map.team_sizes, &slots, ffa).unwrap();
            let mut rows = Vec::new();
            for member in &roster.teams[0] {
                let (player, card, slot) =
                    queue_participant(&map, member, PlayerCard::default(), false, true).unwrap();
                rows.push(serde_json::json!([player.team, slot, card.role]));
                let viewer = PlayerAppearance {
                    entity: member.player.account_lo,
                    slot: slot.unwrap(),
                    team: player.team,
                    card: &card,
                };
                let update = player_create(&map, &viewer, None, None).unwrap();
                let Some(Operation::Create(create)) = update.operation else {
                    panic!("missing player create")
                };
                let participant = create.components.iter().find(|c| c.index == 74).unwrap();
                assert_eq!(participant.fields[2], slot.map(ComponentValue::I8));
                assert_eq!(participant.fields[5], card.role.map(ComponentValue::I8));
                let filter = create.components.iter().find(|c| c.index == 26).unwrap();
                let Some(ComponentValue::Id(bits)) = filter.fields[0].as_ref() else {
                    panic!("missing player filter")
                };
                assert_ne!(*bits & team_bit(member.team).unwrap(), 0);
            }
            assert_eq!(serde_json::Value::Array(rows), case["expected"][expected]);
            let last = &roster.teams[0][1];
            map.team_sizes[0] = 1;
            assert!(queue_participant(&map, last, PlayerCard::default(), false, false).is_err());
            map.team_sizes[0] = 2;
            map.free_for_all = !ffa;
            assert!(queue_participant(&map, last, PlayerCard::default(), false, false).is_err());
        }
    }

    #[test]
    fn queue_transfers_require_one_distinct_seat_per_member_before_dispatch() {
        let case = contract();
        let input = &case["input"]["opening"];
        let [one, two]: [u32; 2] = serde_json::from_value(input["parties"][0].clone()).unwrap();
        let mid = [input["card"].as_u64().unwrap(), 1];
        let first = Handoff::new(one, mid).unwrap();
        let second = Handoff::new(two, mid).unwrap();
        let seats = [first.clone(), second.clone()];
        let prepare = |rows: &[Handoff]| queue_transfers(mid, 2, rows, "127.0.0.1", 1);
        assert_eq!(prepare(&seats).unwrap().len(), 2);
        assert!(prepare(&seats[..1]).is_err());
        assert!(prepare(&[first.clone(), first]).is_err());
        assert!(prepare(&[second, Handoff::new(one, [2, 1]).unwrap()]).is_err());
        assert!(queue_transfers(mid, 2, &seats, "⟦无效⟧", 1).is_err());
    }

    #[test]
    fn same_key_requeue_during_open_cannot_revive_a_claimed_ticket() {
        let case = contract();
        let input = &case["input"]["opening"];
        let card = input["card"].as_u64().unwrap();
        let members: [Vec<u32>; 2] = serde_json::from_value(input["parties"].clone()).unwrap();
        let cancelled = input["cancel_index"].as_u64().unwrap() as usize;
        let accounts = |tickets: &[QueueTicket]| {
            serde_json::json!(
                tickets
                    .iter()
                    .map(|t| t.players.iter().map(|p| p.account_lo).collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            )
        };
        for opened in [false, true] {
            let mut social = SocialHub::default();
            let parties = members.each_ref().map(|group| party(&mut social, group));
            let enqueue = |social: &mut SocialHub, index: usize| {
                let pid = parties[index];
                let id = reserve(social, pid, card);
                assert!(
                    publish_ticket(
                        social,
                        card,
                        id,
                        Ok(ticket(id, pid, &members[index]).players)
                    )
                    .unwrap()
                );
                id
            };
            let ids = [enqueue(&mut social, 0), enqueue(&mut social, 1)];
            let first = matching_tickets(&mut social, card);
            assert!(claim_roster(&mut social, card, &first, &ids));
            assert_eq!(withdraw_party(&mut social, parties[cancelled]), Some(card));
            let next = enqueue(&mut social, cancelled);
            let second = matching_tickets(&mut social, card);
            assert!(claim_roster(&mut social, card, &second, &[next]));
            assert!(!finish_roster(&mut social, &first, &ids, opened));
            assert_eq!(
                accounts(&matching_tickets(&mut social, card)),
                case["expected"]["restored_after_superseded_open"]
            );
            assert!(owns_opening(&social, &second[0]));
            assert!(!finish_roster(&mut social, &second, &[next], false));
            assert!(social.opening_tickets.is_empty());
            let retry = matching_tickets(&mut social, card);
            assert_eq!(
                accounts(&retry),
                case["expected"]["retry_after_open_failure"]
            );
            let retry_ids = retry.iter().map(|t| t.ticket_id).collect::<Vec<_>>();
            assert!(!retry_ids.contains(&ids[cancelled]));
            assert!(claim_roster(&mut social, card, &retry, &retry_ids));
            assert!(finish_roster(&mut social, &retry, &retry_ids, true));
            assert!(!finish_roster(&mut social, &retry, &retry_ids, true));
            assert!(social.opening_tickets.is_empty());
            assert!(matching_tickets(&mut social, card).is_empty());
            assert!(
                parties
                    .iter()
                    .all(|pid| social.state.parties[pid].queue_key.is_none())
            );
        }
    }

    #[test]
    fn switching_cards_and_stale_members_cannot_block_other_parties() {
        let case = contract();
        let input = &case["input"]["rotation"];
        let [first, second]: [u64; 2] = serde_json::from_value(input["cards"].clone()).unwrap();
        let seats: [u8; 2] = serde_json::from_value(input["seats"].clone()).unwrap();
        let members: Vec<u32> = serde_json::from_value(input["party"].clone()).unwrap();
        let other: Vec<u32> = serde_json::from_value(input["other"].clone()).unwrap();
        let mut social = SocialHub::default();
        let a = party(&mut social, &members);
        let b = party(&mut social, &other);
        let old = reserve(&mut social, a, first);
        assert!(matching_tickets(&mut social, first).is_empty());
        assert!(
            publish_ticket(
                &mut social,
                first,
                old,
                Ok(ticket(old, a, &members).players)
            )
            .unwrap()
        );
        let prior = matching_tickets(&mut social, first);
        let switched = reserve(&mut social, a, second);
        assert!(!claim_roster(&mut social, first, &prior, &[old]));
        assert!(!finish_roster(&mut social, &prior, &[old], false));
        assert!(social.queue_tickets[&first].is_empty());
        assert!(
            publish_ticket(
                &mut social,
                second,
                switched,
                Ok(ticket(switched, a, &members).players)
            )
            .unwrap()
        );
        let fresh = reserve(&mut social, b, first);
        assert!(
            publish_ticket(
                &mut social,
                first,
                fresh,
                Ok(ticket(fresh, b, &other).players)
            )
            .unwrap()
        );

        // A member leaving a different party must not leave the oldest
        // otherwise sufficient ticket ahead of a complete roster.
        let stale = party(&mut social, &[9, 10]);
        social
            .queue_tickets
            .get_mut(&first)
            .unwrap()
            .insert(0, ticket(0, stale, &[9, 10]));
        social
            .state
            .parties
            .get_mut(&stale)
            .unwrap()
            .members
            .truncate(1);
        let candidates = matching_tickets(&mut social, first);
        assert_eq!(candidates.len(), 1);
        let roster = build_roster(&candidates, &seats, &BTreeMap::new(), false).unwrap();
        let assigned = roster.teams[0]
            .iter()
            .map(|p| p.player.account_lo)
            .collect::<Vec<_>>();
        assert_eq!(
            serde_json::json!(assigned),
            case["expected"]["eligible_after_switch"]
        );
        assert!(claim_roster(
            &mut social,
            first,
            &candidates,
            &roster.ticket_ids
        ));
        assert!(social.queue_tickets[&first].is_empty());
        assert_eq!(matching_tickets(&mut social, second)[0].ticket_id, switched);
    }

    #[test]
    fn cancelled_lookup_and_late_roles_cannot_replace_the_current_request() {
        let case = contract();
        let input = &case["input"]["rotation"];
        let card = input["cards"][0].as_u64().unwrap();
        let [one, two]: [u32; 2] = serde_json::from_value(input["party"].clone()).unwrap();
        let [damage, tank]: [u8; 2] = serde_json::from_value(input["roles"].clone()).unwrap();
        let mut social = SocialHub::default();
        let pid = party(&mut social, &[one, two]);
        let players = |id| Ok(ticket(id, pid, &[one, two]).players);
        let cancelled = reserve(&mut social, pid, card);
        assert_eq!(withdraw_party(&mut social, pid), Some(card));
        let active = reserve(&mut social, pid, card);
        assert!(!publish_ticket(&mut social, card, cancelled, players(cancelled)).unwrap());
        assert!(publish_ticket(&mut social, card, active, players(active)).unwrap());
        social.state.parties.get_mut(&pid).unwrap().queue_state = u64::from(PICKING);
        assert!(matching_tickets(&mut social, card).is_empty());
        assert_eq!(set_party_roles(&mut social, pid, one, vec![damage]), None);
        assert!(matching_tickets(&mut social, card).is_empty());
        assert_eq!(
            set_party_roles(&mut social, pid, two, vec![tank]),
            Some(card)
        );
        let prior = matching_tickets(&mut social, card);
        assert_eq!(prior[0].ticket_id, active);
        assert_eq!(
            set_party_roles(&mut social, pid, one, vec![tank]),
            Some(card)
        );
        assert!(!claim_roster(&mut social, card, &prior, &[active]));
        let slots = BTreeMap::from([(damage, 1), (tank, 1)]);
        assert!(build_roster(&matching_tickets(&mut social, card), &[2], &slots, false).is_none());
        assert_eq!(
            set_party_roles(&mut social, pid, two, vec![damage]),
            Some(card)
        );
        let current = matching_tickets(&mut social, card);
        let roster = build_roster(&current, &[2], &slots, false).unwrap();
        let roles = roster.teams[0].iter().map(|p| p.role).collect::<Vec<_>>();
        assert_eq!(serde_json::json!(roles), case["expected"]["assigned_roles"]);
        assert!(claim_roster(
            &mut social,
            card,
            &current,
            &roster.ticket_ids
        ));
        assert_eq!(set_party_roles(&mut social, pid, two, vec![tank]), None);
        assert!(!finish_roster(
            &mut social,
            &current,
            &roster.ticket_ids,
            true
        ));
        let retry = matching_tickets(&mut social, card);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].ticket_id, active);
        assert!(build_roster(&retry, &[2], &slots, false).is_none());
        let failed = reserve(&mut social, pid, card);
        assert!(publish_ticket(&mut social, card, failed, Err(io::Error::other("read"))).is_err());
        assert!(social.queue_tickets[&card].is_empty());
        let changed = reserve(&mut social, pid, card);
        social
            .state
            .parties
            .get_mut(&pid)
            .unwrap()
            .members
            .truncate(1);
        assert!(!publish_ticket(&mut social, card, changed, players(changed)).unwrap());
        assert_eq!(
            reserve_ticket(&mut social, pid, card, &Fields::new(), 2, 1).unwrap(),
            None
        );
        assert!(matching_tickets(&mut social, card).is_empty());
    }

    #[test]
    fn priority_pass_fixture_verifies_debit_refund_and_failure_paths() {
        #[derive(serde::Deserialize)]
        struct Fixture {
            schema_version: u8,
            card: u64,
            party: [u32; 2],
            initial_quick_play: i64,
            initial_competitive: i64,
            expected_after_debit_quick_play: i64,
            expected_after_debit_competitive: i64,
        }
        let case: Fixture = serde_json::from_str(include_str!(
            "../../../fixtures/behavior/queue-pass-refund-v1.json"
        ))
        .expect("queue pass refund fixture");
        assert_eq!(case.schema_version, 1);
        let [lead, member] = case.party;

        let setup_pass = |social: &mut SocialHub, pid: [u64; 2], role: u8| {
            let mut profile = orpheus_lobby::accounts::Profile::default();
            Pool::QuickPlay
                .change(&mut profile, case.initial_quick_play)
                .unwrap();
            Pool::Competitive
                .change(&mut profile, case.initial_competitive)
                .unwrap();
            let state = social
                .state
                .parties
                .get_mut(&pid)
                .unwrap()
                .role_states
                .entry(member)
                .or_default();
            state.picked_roles = vec![role];
            // Unpicked role rejected.
            assert!(
                !membership::spend_pass(
                    state,
                    &mut profile,
                    role.wrapping_add(1),
                    Pool::Competitive
                )
                .unwrap()
            );
            // First valid spend debits only Competitive pool.
            assert!(membership::spend_pass(state, &mut profile, role, Pool::Competitive).unwrap());
            // Double spend on the same ticket rejected.
            assert!(!membership::spend_pass(state, &mut profile, role, Pool::Competitive).unwrap());
            assert_eq!(
                Pool::QuickPlay.count(&profile).unwrap(),
                case.expected_after_debit_quick_play
            );
            assert_eq!(
                Pool::Competitive.count(&profile).unwrap(),
                case.expected_after_debit_competitive
            );
        };

        // 1. Explicit cancel refunds once and clears role state.
        let mut social = SocialHub::default();
        let pid = party(&mut social, &[lead, member]);
        social.state.parties.get_mut(&pid).unwrap().queue_key = Some(Fields::new());
        let _ = reserve(&mut social, pid, case.card);
        setup_pass(&mut social, pid, ROLE_DAMAGE);
        let dep = membership::cancel(&mut social, pid).expect("cancel departure");
        assert_eq!(dep.card_for_test(), Some(case.card));
        assert_eq!(dep.refunds_for_test(), &[member]);
        assert!(membership::cancel(&mut social, pid).is_none());

        // 2. Failed ticket lookup/publish clears reservation and emits refund.
        let mut social = SocialHub::default();
        let pid = party(&mut social, &[lead, member]);
        social.state.parties.get_mut(&pid).unwrap().queue_key = Some(Fields::new());
        let id = reserve(&mut social, pid, case.card);
        setup_pass(&mut social, pid, ROLE_DAMAGE);
        let (res, dep) = membership::publish(
            &mut social,
            case.card,
            id,
            Err(io::Error::other("lookup failed")),
        );
        assert!(res.is_err());
        let dep = dep.expect("lookup failure departure");
        assert_eq!(dep.refunds_for_test(), &[member]);
        assert!(social.queue_tickets[&case.card].is_empty());

        // 3. Party departure emits refund with original card.
        let mut social = SocialHub::default();
        let pid = social.state.ensure_solo_party(lead, true);
        social.state.ensure_solo_party(member, true);
        social.state.invite_player(lead, member, 1).unwrap();
        assert_eq!(social.state.accept_invite(member, lead, 1), Some(pid));
        social.state.parties.get_mut(&pid).unwrap().queue_key = Some(Fields::new());
        let _ = reserve(&mut social, pid, case.card);
        setup_pass(&mut social, pid, ROLE_DAMAGE);
        let (_, exits) = membership::change(&mut social, [pid], |s| s.leave_party(member));
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].card_for_test(), Some(case.card));
        assert_eq!(exits[0].refunds_for_test(), &[member]);
    }
}
