//! Stage one complete queue transfer for the exact login that entered opening.
//! Its login thread owns the wire, active seat and final cleanup.
use super::*;
use crate::server::{Lobby, LobbySeat, LobbyTransport, LoginLease};
use orpheus_lobby::match_handoff::{HANDOFF, join_chat_channel, leave_chat_channel};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub(super) struct Peer {
    account: u32,
    replaced: Arc<AtomicBool>,
}

impl Peer {
    pub(super) fn capture(lobby: &Lobby, account: u32) -> Option<Self> {
        let active = lobby.active.lock().unwrap_or_else(|e| e.into_inner());
        let peer = active.get(&account)?;
        (peer.channel == general_channel()).then(|| Self {
            account,
            replaced: Arc::clone(&peer.replaced),
        })
    }

    pub(super) fn current(&self, lobby: &Lobby) -> bool {
        let current = lobby
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&self.account)
            .is_some_and(|peer| {
                Arc::ptr_eq(&peer.replaced, &self.replaced) && peer.channel == general_channel()
            });
        current
            && !self.replaced.load(Ordering::Acquire)
            && lobby
                .social
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .owned_connection(&self.replaced)
                .is_none()
    }

    pub(super) fn dispatch(
        self,
        social: &Mutex<SocialHub>,
        handoff: &Handoff,
        ranked: bool,
        messages: impl IntoIterator<Item = LobbyMessage>,
        release: impl FnOnce(&Handoff) -> io::Result<bool>,
    ) -> io::Result<()> {
        let mut hub = social.lock().unwrap_or_else(|e| e.into_inner());
        if self.replaced.load(Ordering::Acquire)
            || hub.owned_connection(&self.replaced).is_some()
            || hub.match_lobbies.contains_key(&handoff.conn)
        {
            drop(hub);
            orpheus_core::log_warn!("lobby", "matched session no longer available");
            release(handoff)?;
            return Ok(());
        }
        hub.register_non_custom_lobby(
            self.account,
            &self.replaced,
            handoff,
            ranked,
            Some(messages.into_iter().collect()),
        );
        Ok(())
    }
}

fn send_transfer(
    messages: &[LobbyMessage],
    mut send: impl FnMut(&LobbyMessage) -> io::Result<bool>,
) -> io::Result<()> {
    for msg in messages {
        if !send(msg)? && msg.0 == HANDOFF {
            return Err(io::Error::other("client did not accept queue handoff"));
        }
    }
    Ok(())
}

impl LoginLease<'_> {
    pub(in crate::server) fn close_queue_session(&self) {
        let old = {
            let mut hub = self.lobby.social.lock().unwrap_or_else(|e| e.into_inner());
            // Serialize final removal with dispatch, including a login that
            // disconnects before its first poll of the staged handoff.
            hub.close_session(&self.replaced)
        };
        if let Some(old) = old {
            if !self.owns_queue_seat(&old) {
                if let Err(error) = self.lobby.game.release_seat(&old) {
                    orpheus_core::log_warn!(
                        "lobby",
                        "failed to release pending queue seat: {error}"
                    );
                }
            }
        }
    }

    fn owns_queue_seat(&self, handoff: &Handoff) -> bool {
        self.seat.as_ref().is_some_and(|seat| {
            seat.handoff.conn == handoff.conn && seat.handoff.match_id == handoff.match_id
        })
    }

    pub(in crate::server) fn poll_queue_transfer(
        &mut self,
        transport: &mut LobbyTransport,
    ) -> io::Result<()> {
        let lobby = self.lobby;
        let (handoff, messages) = {
            let mut hub = lobby.social.lock().unwrap_or_else(|e| e.into_inner());
            let Some(conn) = hub.owned_connection(&self.replaced) else {
                return Ok(());
            };
            let Some(info) = hub.match_lobbies.get_mut(&conn) else {
                return Ok(());
            };
            if info.leaving {
                (info.handoff.clone(), None)
            } else if let Some(messages) = info.pending.take() {
                (info.handoff.clone(), Some(messages))
            } else {
                return Ok(());
            }
        };
        // A registered transfer can outlive the worker before its first poll.
        // Never send an expired handoff or strand its owner in a dead lobby.
        let messages = match messages {
            Some(packets) if lobby.game.seat_exists(&handoff)? => Some(packets),
            Some(_) => None,
            None => {
                lobby.game.release_seat(&handoff)?;
                None
            }
        };
        let Some(messages) = messages else {
            let notices = lobby
                .social
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take_disconnect_messages(&self.replaced, &handoff);
            if self.owns_queue_seat(&handoff) {
                let old = self.channel();
                self.set_seat(None);
                transport.send_message(&lobby.schemas, &leave_chat_channel(old))?;
                transport.send_message(&lobby.schemas, &join_chat_channel(general_channel()))?;
            }
            for message in notices {
                transport.send_message(&lobby.schemas, &message)?;
            }
            return Ok(());
        };

        // Until set_seat succeeds the social registration owns cleanup.
        // On any I/O failure LoginLease::drop releases this exact handoff.
        if self.seat.is_some() || !self.current() || transport.wire_for(HANDOFF).is_none() {
            lobby.game.release_seat(&handoff)?;
            lobby
                .social
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .forget_seat(&self.replaced, &handoff);
            orpheus_core::log_warn!("lobby", "rejected inactive or unavailable queue transfer");
            return Ok(());
        }
        send_transfer(&messages, |message| {
            if !self.current() {
                return Err(io::Error::other("queue session replaced during transfer"));
            }
            transport.send_message(&lobby.schemas, message)
        })?;
        self.set_seat(Some(LobbySeat {
            account_lo: self.account.account_lo,
            lobby_session: self.room_session,
            handoff,
        }));
        Ok(())
    }
}

pub(super) fn release_unclaimed(
    mid: [u64; 2],
    handoffs: &[Handoff],
    mut release: impl FnMut(&Handoff) -> io::Result<bool>,
) -> Vec<String> {
    let mut connections = std::collections::BTreeSet::new();
    let mut errors = Vec::new();
    for handoff in handoffs {
        if handoff.match_id == mid && connections.insert(handoff.conn) {
            if let Err(error) = release(handoff) {
                errors.push(format!("could not release unclaimed queue seat: {error}"));
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::super::tests::contract;
    use super::*;

    #[test]
    fn queue_delivery_releases_failed_seat_once_and_keeps_delivered_peers() {
        let case = contract();
        let input = &case["input"]["opening"];
        let mid = [input["card"].as_u64().unwrap(), 1];
        let [one, two]: [u32; 2] = serde_json::from_value(input["parties"][0].clone()).unwrap();
        let handoffs = [
            Handoff::new(one, mid).unwrap(),
            Handoff::new(two, mid).unwrap(),
        ];
        let transfers = queue_transfers(mid, 2, &handoffs, "127.0.0.1", 1).unwrap();
        let social = Mutex::new(SocialHub::default());
        let mut released = Vec::new();
        for ((account, handoff), packets) in [one, two].into_iter().zip(&handoffs).zip(transfers) {
            let peer = Peer {
                account,
                replaced: Arc::new(AtomicBool::new(account == one)),
            };
            let result = peer.dispatch(&social, handoff, true, packets, |seat| {
                assert!(
                    !social
                        .try_lock()
                        .unwrap()
                        .match_lobbies
                        .contains_key(&seat.conn)
                );
                released.push(seat.conn);
                Err(io::Error::other("release failed"))
            });
            assert_eq!(result.is_err(), account == one);
        }
        assert_eq!(
            serde_json::json!(released),
            case["expected"]["delivery_releases"]
        );
        let hub = social.lock().unwrap();
        assert_eq!(hub.match_lobbies.len(), 1);
        assert_eq!(hub.match_lobbies[&handoffs[1].conn].account_lo, two);
        assert_eq!(
            hub.match_lobbies[&handoffs[1].conn]
                .pending
                .as_ref()
                .unwrap()
                .len(),
            3
        );
        drop(hub);
        let [first, second] = handoffs;
        released.clear();
        let errors = release_unclaimed(
            mid,
            &[
                first.clone(),
                first,
                Handoff::new(two, [2, 1]).unwrap(),
                second,
            ],
            |seat| {
                released.push(seat.conn);
                if seat.conn == one {
                    Err(io::Error::other("first seat"))
                } else {
                    Ok(true)
                }
            },
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(serde_json::json!(released), input["parties"][0]);
    }

    #[test]
    fn pending_queue_handoff_survives_only_its_own_lobby_session() {
        let case = contract();
        let input = &case["input"]["opening"];
        let mid = [input["card"].as_u64().unwrap(), 1];
        let [one, two]: [u32; 2] = serde_json::from_value(input["parties"][0].clone()).unwrap();
        let first = Handoff::new(one, mid).unwrap();
        let next = Handoff::new(two, [mid[0], 2]).unwrap();
        let messages = enter_game(
            general_channel(),
            match_channel(mid),
            &first,
            "127.0.0.1",
            1,
        )
        .unwrap();
        for failure in ["dropped", "missing_wire", "write_error", "delivered"] {
            let mut hub = SocialHub::default();
            let owner = Arc::new(AtomicBool::new(false));
            let replacement = Arc::new(AtomicBool::new(false));
            hub.register_non_custom_lobby(one, &owner, &first, true, Some(messages.to_vec()));
            hub.register_non_custom_lobby(one, &replacement, &next, true, None);
            assert!(!hub.forget_seat(&replacement, &first));
            if failure != "dropped" {
                let packets = hub
                    .match_lobbies
                    .get_mut(&first.conn)
                    .unwrap()
                    .pending
                    .take()
                    .unwrap();
                let mut sent = 0;
                let result = send_transfer(&packets, |msg| {
                    sent += 1;
                    if failure == "write_error" && sent == 2 {
                        return Err(io::Error::other("transport closed"));
                    }
                    Ok(failure != "missing_wire" || msg.0 != HANDOFF)
                });
                assert_eq!(result.is_ok(), failure == "delivered");
                assert_eq!(sent, if failure == "write_error" { 2 } else { 3 });
            }
            assert_eq!(hub.close_session(&owner).unwrap().conn, first.conn);
            assert!(hub.close_session(&owner).is_none());
            assert_eq!(hub.owned_connection(&replacement), Some(next.conn));
            assert!(!replacement.load(Ordering::Acquire));
        }
    }

    #[test]
    fn a_missing_worker_clears_only_the_matching_queue_seat_once() {
        let case = contract();
        let input = &case["input"]["opening"];
        let mid = [input["card"].as_u64().unwrap(), 1];
        let [one, two]: [u32; 2] = serde_json::from_value(input["parties"][0].clone()).unwrap();
        let owner = Arc::new(AtomicBool::new(false));
        let other = Arc::new(AtomicBool::new(false));
        let first = Handoff::new(one, mid).unwrap();
        let stale = Handoff::new(one, [mid[0], 2]).unwrap();
        let next = Handoff::new(two, mid).unwrap();
        let mut hub = SocialHub::default();
        hub.register_non_custom_lobby(two, &other, &next, false, None);
        for pending in [true, false] {
            let transfer = pending.then(|| {
                enter_game(
                    general_channel(),
                    match_channel(mid),
                    &first,
                    "127.0.0.1",
                    1,
                )
                .unwrap()
                .to_vec()
            });
            hub.register_non_custom_lobby(one, &owner, &first, true, transfer);
            assert!(hub.take_disconnect_messages(&other, &first).is_empty());
            assert!(hub.take_disconnect_messages(&owner, &stale).is_empty());
            let ids: Vec<_> = hub
                .take_disconnect_messages(&owner, &first)
                .into_iter()
                .map(|message| message.1)
                .collect();
            assert_eq!(
                case["expected"]["missing_ranked_seat"],
                serde_json::json!(ids)
            );
            assert!(hub.take_disconnect_messages(&owner, &first).is_empty());
            assert_eq!(hub.owned_connection(&owner), None);
            assert_eq!(hub.owned_connection(&other), Some(two));
        }
        let notices = hub.take_disconnect_messages(&other, &next);
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].1, 53003);
    }

    #[test]
    fn group_leave_is_limited_to_the_senders_current_match_and_party() {
        let case = contract();
        let input = &case["input"]["opening"];
        let mid = [input["card"].as_u64().unwrap(), 1];
        let other_mid = [mid[0], 2];
        let [[a, b], [c, d]]: [[u32; 2]; 2] =
            serde_json::from_value(input["parties"].clone()).unwrap();
        let mut hub = SocialHub::default();
        let pid = hub.state.ensure_solo_party(a, true);
        for member in [b, c] {
            hub.state.invite_player(a, member, 1).unwrap();
            assert_eq!(hub.state.accept_invite(member, a, 1), Some(pid));
        }
        let [one, two, three, four] = [a, b, c, d].map(|account| {
            let owner = Arc::new(AtomicBool::new(false));
            let handoff =
                Handoff::new(account, if account == c { other_mid } else { mid }).unwrap();
            hub.register_non_custom_lobby(account, &owner, &handoff, true, None);
            owner
        });
        assert!(hub.request_leave(&one, other_mid, true));
        assert!(hub.match_lobbies.values().all(|slot| !slot.leaving));
        assert!(hub.request_leave(&one, mid, true));
        let leaving = [one, two, three, four]
            .map(|owner| hub.match_lobbies[&hub.owned_connection(&owner).unwrap()].leaving);
        assert_eq!(serde_json::json!(leaving), case["expected"]["group_leave"]);
    }
}
