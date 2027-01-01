//! Cross-session push hub, party chat routing, seat lifecycle dispatch, and friend/party timers.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use orpheus_lobby::{
    accounts::{Account, Accounts, Profile, account_id_for},
    lobby_leaving::{match_connected, match_disconnected, ranked_empty_roster},
    lobby_login::Identity,
    lobby_matchmaker::QueueTicket,
    lobby_menu::MenuHero,
    lobby_party::{self, Membership, PartyExtras, PartyMember},
    lobby_player_messages,
    lobby_presence::{STATUS_OFFLINE, View},
    lobby_queue::{queue_entry, role_choice},
    lobby_ranked::LeaderboardPlaces,
    lobby_social::{OFFLINE_REFRESH_SECONDS, SocialState, effective_status, presence_update_27113},
    lobby_transport::LobbyMessage,
    match_handoff::{Handoff, party_channel},
};
use orpheus_wire::jam_codec::Fields;

use super::Lobby;
use crate::game_service::{SeatLifecycleEvent, SeatLifecycleKind};

pub(super) struct ActiveNonCustomLobby {
    pub account_lo: u32,
    pub owner: Arc<AtomicBool>,
    pub handoff: Handoff,
    pub ranked: bool,
    pub pending: Option<Vec<LobbyMessage>>,
    pub leaving: bool,
}

pub(super) struct SocialHub {
    pub state: SocialState,
    pub match_lobbies: HashMap<u32, ActiveNonCustomLobby>,
    pub pending_lifecycle: VecDeque<SeatLifecycleEvent>,
    pub queue_tickets: BTreeMap<u64, Vec<QueueTicket>>,
    /// Party -> (card, ticket generation) across the unlocked game service call.
    pub opening_tickets: HashMap<[u64; 2], (u64, u64)>,
    pub next_ticket_id: u64,
    pub next_offline_refresh: Instant,
}

impl Default for SocialHub {
    fn default() -> Self {
        Self {
            state: SocialState::default(),
            match_lobbies: HashMap::new(),
            pending_lifecycle: VecDeque::new(),
            queue_tickets: BTreeMap::new(),
            opening_tickets: HashMap::new(),
            next_ticket_id: 1,
            next_offline_refresh: Instant::now() + Duration::from_secs(OFFLINE_REFRESH_SECONDS),
        }
    }
}

impl SocialHub {
    pub fn record_lifecycle(&mut self, event: SeatLifecycleEvent) {
        self.pending_lifecycle.push_back(event);
    }

    pub fn register_non_custom_lobby(
        &mut self,
        account_lo: u32,
        owner: &Arc<AtomicBool>,
        handoff: &Handoff,
        ranked: bool,
        pending: Option<Vec<LobbyMessage>>,
    ) {
        self.match_lobbies.insert(
            handoff.conn,
            ActiveNonCustomLobby {
                account_lo,
                owner: Arc::clone(owner),
                handoff: handoff.clone(),
                ranked,
                pending,
                leaving: false,
            },
        );
    }

    pub fn owned_connection(&self, owner: &Arc<AtomicBool>) -> Option<u32> {
        self.match_lobbies
            .iter()
            .find_map(|(&conn, info)| Arc::ptr_eq(&info.owner, owner).then_some(conn))
    }

    fn remove_owned_seat(
        &mut self,
        owner: &Arc<AtomicBool>,
        handoff: &Handoff,
    ) -> Option<ActiveNonCustomLobby> {
        if self.match_lobbies.get(&handoff.conn).is_some_and(|info| {
            Arc::ptr_eq(&info.owner, owner) && info.handoff.match_id == handoff.match_id
        }) {
            return self.match_lobbies.remove(&handoff.conn);
        }
        None
    }

    pub fn forget_seat(&mut self, owner: &Arc<AtomicBool>, handoff: &Handoff) -> bool {
        self.remove_owned_seat(owner, handoff).is_some()
    }

    /// A room-wide fault revokes the routes without invoking each seat's
    /// callback. Whichever observer finds the loss first owns the notices.
    pub fn take_disconnect_messages(
        &mut self,
        owner: &Arc<AtomicBool>,
        handoff: &Handoff,
    ) -> Vec<LobbyMessage> {
        let Some(info) = self.remove_owned_seat(owner, handoff) else {
            return Vec::new();
        };
        let mut messages = vec![match_disconnected(info.handoff.match_id)];
        if info.ranked {
            messages.push(ranked_empty_roster());
        }
        messages
    }

    pub fn close_session(&mut self, owner: &Arc<AtomicBool>) -> Option<Handoff> {
        owner.store(true, Ordering::Release);
        let conn = self.owned_connection(owner)?;
        self.match_lobbies.remove(&conn).map(|info| info.handoff)
    }

    pub fn request_leave(
        &mut self,
        owner: &Arc<AtomicBool>,
        requested: [u64; 2],
        group: bool,
    ) -> bool {
        let Some(conn) = self.owned_connection(owner) else {
            return false;
        };
        let own = &self.match_lobbies[&conn];
        let mid = own.handoff.match_id;
        if owner.load(Ordering::Acquire) || (requested != [0, 0] && requested != mid) {
            return true;
        }
        let party = self.state.party_for(own.account_lo);
        for (&other, info) in &mut self.match_lobbies {
            if other == conn
                || (group
                    && info.handoff.match_id == mid
                    && !info.owner.load(Ordering::Acquire)
                    && party.is_some_and(|p| p.members.contains(&info.account_lo)))
            {
                info.leaving = true;
            }
        }
        true
    }
}

pub(super) fn push_to_peer(lobby: &Lobby, account_lo: u32, message: LobbyMessage) -> bool {
    let sender = {
        let active = lobby.active.lock().unwrap_or_else(|e| e.into_inner());
        active
            .get(&account_lo)
            .map(|peer| peer.social_outgoing.clone())
    };
    sender.is_some_and(|tx| tx.try_send(message).is_ok())
}

pub(super) fn online_account_ids(lobby: &Lobby) -> HashSet<u32> {
    let active = lobby.active.lock().unwrap_or_else(|e| e.into_inner());
    active.keys().copied().collect()
}

pub(super) fn notify_friends_of_account(
    lobby: &Lobby,
    account_lo: u32,
    online: bool,
    wall_time: u64,
) {
    let Ok(Some(account)) = lobby.accounts.by_id(account_lo) else {
        return;
    };
    let profile = account.profile();
    let status = effective_status(account.status(), online);
    let identity = Identity::for_account(account_lo);
    let _ = identity;
    let Ok(records) = lobby.presence.records(
        &profile,
        account_lo,
        status,
        profile.last_online,
        wall_time,
        View::Friend,
    ) else {
        return;
    };
    let msg: LobbyMessage = presence_update_27113(records);
    let friend_names = profile.friends.clone();
    drop(profile);

    for fname in friend_names {
        if let Some(friend_lo) = resolve_account_lo_by_name(&lobby.accounts, &fname) {
            let _ = push_to_peer(lobby, friend_lo, msg.clone());
        }
    }
}

pub(super) fn route_party_chat(
    lobby: &Lobby,
    sender_lo: u32,
    channel: &Fields,
    message: LobbyMessage,
) -> bool {
    let targets: Vec<u32> = {
        let social = lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        let Some(party) = social.state.party_for(sender_lo) else {
            return false;
        };
        if &party_channel(party.party_id) != channel {
            return false;
        }
        party.members.clone()
    };
    for member_lo in targets {
        let _ = push_to_peer(lobby, member_lo, message.clone());
    }
    true
}

pub(super) fn broadcast_party_state(lobby: &Lobby, party_id: [u64; 2], wall_time: u64) {
    let members = {
        let social = lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        social
            .state
            .parties
            .get(&party_id)
            .map(|p| p.members.clone())
            .unwrap_or_default()
    };
    if let Some(fields) = build_party_state_fields_inner(lobby, party_id, wall_time) {
        let msg = (
            orpheus_lobby::lobby_party::PARTY,
            20700,
            Fields::from([(0x78, orpheus_wire::jam_codec::Value::Struct(fields))]),
        );
        for member_lo in members {
            let _ = push_to_peer(lobby, member_lo, msg.clone());
        }
    }
}

pub(super) fn build_party_state_fields(
    lobby: &Lobby,
    party_id: [u64; 2],
    wall_time: u64,
) -> Option<Fields> {
    build_party_state_fields_inner(lobby, party_id, wall_time)
}

pub(super) fn build_player_record(
    lobby: &Lobby,
    account_lo: u32,
    wall_time: u64,
) -> Option<Fields> {
    let acc = lobby.accounts.by_id(account_lo).ok().flatten()?;
    let profile = acc.profile();
    let frame = lobby.collection.portrait_frame(&profile);
    Some(lobby_player_messages::record(
        &profile,
        Identity::for_account(account_lo),
        frame,
        wall_time,
    ))
}

fn build_party_state_fields_inner(
    lobby: &Lobby,
    party_id: [u64; 2],
    wall_time: u64,
) -> Option<Fields> {
    let party = {
        let social = lobby.social.lock().unwrap_or_else(|e| e.into_inner());
        social.state.parties.get(&party_id).cloned()
    }?;

    struct LoadedMember {
        profile: Profile,
        identity: Identity,
        menu_hero: u64,
        ratings: Vec<orpheus_wire::jam_codec::Value>,
        membership: Membership,
        lfg_slots: Option<Vec<u8>>,
        role_choice: Option<Fields>,
    }

    let mut loaded = Vec::new();
    let empty_places = LeaderboardPlaces::new();
    for (idx, &member_lo) in party.members.iter().enumerate() {
        let Ok(Some(acc)) = lobby.accounts.by_id(member_lo) else {
            continue;
        };
        let profile = acc.profile();
        let identity = Identity::for_account(member_lo);
        let menu = MenuHero::default()
            .select(
                &profile,
                lobby.collection.heroes(),
                lobby.collection.items(),
            )
            .map(|m| m.party_hero)
            .unwrap_or(0);
        let ratings = lobby
            .ranked
            .party_ratings(&profile, &empty_places)
            .unwrap_or_default();
        let membership = if idx == 0 {
            Membership::Leader
        } else {
            Membership::Member
        };
        let lfg_slots = party.lfg_slots.get(&member_lo).cloned();
        let role_state = party
            .role_states
            .get(&member_lo)
            .map(|rs| role_choice(&rs.picked_roles, rs.accepted, rs.ready, 0, rs.pass_role));
        loaded.push(LoadedMember {
            profile: profile.clone(),
            identity,
            menu_hero: menu,
            ratings,
            membership,
            lfg_slots,
            role_choice: role_state,
        });
    }

    let members: Vec<PartyMember<'_>> = loaded
        .iter()
        .map(|m| PartyMember {
            profile: &m.profile,
            identity: m.identity,
            menu_hero: m.menu_hero,
            ratings: &m.ratings,
            membership: m.membership,
            lfg_slots: m.lfg_slots.as_deref().map(<[u8]>::to_vec),
            role_choice: m.role_choice.clone(),
        })
        .collect();

    let extras = PartyExtras {
        queue_entry: party
            .queue_key
            .as_ref()
            .filter(|_| party.queue_state != 0)
            .map(|key| queue_entry(key.clone(), party.queue_state as u8)),
        listing: party.listing.clone(),
        searching: party.searching,
    };

    lobby_party::party_state_fields(
        &lobby.collection,
        party.party_id,
        party.entity,
        &members,
        party.members_may_invite,
        &extras,
        wall_time,
    )
    .ok()
}

pub(super) fn poll_social_tick(
    lobby: &Lobby,
    account_lo: u32,
    owner: &Arc<AtomicBool>,
    social_incoming: &mpsc::Receiver<LobbyMessage>,
    transport: &mut orpheus_lobby::lobby_transport::LobbyTransport,
    now: Instant,
    wall_time: u64,
) -> std::io::Result<()> {
    let schemas = &lobby.schemas;
    while let Ok(msg) = social_incoming.try_recv() {
        transport.send_message(schemas, &msg)?;
    }

    let (lifecycle_pushes, expired_parties, offline_refresh) = {
        let mut social = lobby.social.lock().unwrap_or_else(|e| e.into_inner());

        let mut lifecycle_pushes = Vec::new();
        while let Some(ev) = social.pending_lifecycle.pop_front() {
            if !social
                .match_lobbies
                .get(&ev.connection)
                .is_some_and(|info| {
                    info.handoff.match_id == ev.match_id
                        && !info.leaving
                        && !info.owner.load(Ordering::Acquire)
                })
            {
                continue;
            }
            match ev.kind {
                SeatLifecycleKind::Connected => {
                    if let Some(info) = social.match_lobbies.get(&ev.connection) {
                        lifecycle_pushes.push((
                            info.account_lo,
                            Arc::clone(&info.owner),
                            match_connected(info.handoff.match_id),
                        ));
                    }
                }
                SeatLifecycleKind::Disconnected => {
                    if let Some(info) = social.match_lobbies.remove(&ev.connection) {
                        lifecycle_pushes.push((
                            info.account_lo,
                            Arc::clone(&info.owner),
                            match_disconnected(info.handoff.match_id),
                        ));
                        if info.ranked {
                            lifecycle_pushes.push((
                                info.account_lo,
                                info.owner,
                                ranked_empty_roster(),
                            ));
                        }
                    }
                }
            }
        }

        let expired_parties = social.state.expire_invites(wall_time);

        let offline_refresh = if now >= social.next_offline_refresh {
            social.next_offline_refresh = now + Duration::from_secs(OFFLINE_REFRESH_SECONDS);
            true
        } else {
            false
        };

        (lifecycle_pushes, expired_parties, offline_refresh)
    };

    for (target_lo, target, msg) in lifecycle_pushes {
        if target.load(Ordering::Acquire) {
            continue;
        }
        if Arc::ptr_eq(owner, &target) {
            transport.send_message(schemas, &msg)?;
        } else {
            let active = lobby.active.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(peer) = active
                .get(&target_lo)
                .filter(|peer| Arc::ptr_eq(&target, &peer.replaced))
            {
                if peer.social_outgoing.try_send(msg).is_err() {
                    orpheus_core::log_warn!("lobby", "could not deliver seat lifecycle event");
                }
            }
        }
    }
    for pid in expired_parties {
        broadcast_party_state(lobby, pid, wall_time);
    }
    if offline_refresh {
        let online = online_account_ids(lobby);
        let friend_names: Vec<String> = lobby
            .accounts
            .by_id(account_lo)
            .ok()
            .flatten()
            .map(|acc| acc.profile().friends.clone())
            .unwrap_or_default();
        for fname in friend_names {
            let Some(friend_lo) = resolve_account_lo_by_name(&lobby.accounts, &fname) else {
                continue;
            };
            if online.contains(&friend_lo) {
                continue;
            }
            if let Ok(Some(acc)) = lobby.accounts.by_id(friend_lo) {
                let profile = acc.profile();
                if let Ok(records) = lobby.presence.records(
                    &profile,
                    friend_lo,
                    STATUS_OFFLINE,
                    profile.last_online,
                    wall_time,
                    View::Friend,
                ) {
                    transport.send_message(schemas, &presence_update_27113(records))?;
                }
            }
        }
    }

    Ok(())
}

pub(super) fn resolve_account_by_tag_or_name(
    accounts: &Accounts,
    query: &str,
) -> Option<Arc<Account>> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return None;
    }
    let names = accounts.all_saved().ok()?;
    if trimmed.contains('#') {
        for saved in names {
            let id = account_id_for(&saved);
            if let Ok(Some(acc)) = accounts.by_id(id) {
                if acc.battle_tag().eq_ignore_ascii_case(trimmed) {
                    return Some(acc);
                }
            }
        }
        return None;
    }
    for saved in names {
        if saved.eq_ignore_ascii_case(trimmed) {
            let id = account_id_for(&saved);
            if let Ok(Some(acc)) = accounts.by_id(id) {
                return Some(acc);
            }
        }
    }
    None
}

pub(super) fn resolve_account_lo_by_name(accounts: &Accounts, name: &str) -> Option<u32> {
    resolve_account_by_tag_or_name(accounts, name).map(|acc| acc.account_lo)
}
