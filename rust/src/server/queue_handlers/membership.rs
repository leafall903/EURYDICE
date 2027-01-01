//! Queue ownership ends at the membership change, even if everyone rejoins
//! before account lookup or room startup returns.

use super::*;
use std::collections::BTreeSet;

#[cfg(test)]
mod tests;

pub(in crate::server) struct Departure {
    key: Fields,
    members: Vec<u32>,
    refunds: Vec<u32>,
    card: Option<u64>,
}

#[cfg(test)]
impl Departure {
    pub(super) fn card_for_test(&self) -> Option<u64> {
        self.card
    }

    pub(super) fn refunds_for_test(&self) -> &[u32] {
        &self.refunds
    }
}

pub(super) fn queued_card(social: &SocialHub, pid: [u64; 2]) -> Option<u64> {
    social
        .opening_tickets
        .get(&pid)
        .map(|&(card, _)| card)
        .or_else(|| {
            social.queue_tickets.iter().find_map(|(&card, tickets)| {
                tickets
                    .iter()
                    .any(|ticket| ticket.party_id == pid)
                    .then_some(card)
            })
        })
}

fn snapshot(social: &SocialHub, pid: [u64; 2]) -> Option<Departure> {
    let party = social.state.parties.get(&pid)?;
    Some(Departure {
        key: party.queue_key.clone()?,
        members: party.members.clone(),
        refunds: party
            .role_states
            .iter()
            .filter_map(|(&id, state)| state.pass_role.map(|_| id))
            .collect(),
        card: queued_card(social, pid),
    })
}

fn remove(social: &mut SocialHub, pid: [u64; 2], prior: Departure) -> Departure {
    withdraw_party(social, pid);
    if let Some(party) = social.state.parties.get_mut(&pid) {
        party.queue_key = None;
        party.queue_state = 0;
        party.role_states.clear();
    }
    prior
}

pub(super) fn cancel(social: &mut SocialHub, pid: [u64; 2]) -> Option<Departure> {
    let prior = snapshot(social, pid)?;
    Some(remove(social, pid, prior))
}

/// A failed lookup may clear only the reservation that started it.
pub(super) fn publish(
    social: &mut SocialHub,
    card: u64,
    id: u64,
    players: io::Result<Vec<TicketPlayer>>,
) -> (io::Result<bool>, Option<Departure>) {
    let owner = social.queue_tickets.get(&card).and_then(|list| {
        list.iter()
            .find(|t| t.ticket_id == id && t.players.is_empty())
            .map(|t| t.party_id)
    });
    let result = publish_ticket(social, card, id, players);
    let departure = owner
        .filter(|_| !matches!(&result, Ok(true)))
        .and_then(|pid| {
            let mut prior = snapshot(social, pid)?;
            prior.card = Some(card);
            Some(remove(social, pid, prior))
        });
    (result, departure)
}

/// Hold the existing social lock across the mutation and all affected
/// withdrawals. Use the original roster for notifications, including members
/// that left the party or whose old party no longer exists.
pub(in crate::server) fn change<T>(
    social: &mut SocialHub,
    affected: impl IntoIterator<Item = [u64; 2]>,
    update: impl FnOnce(&mut orpheus_lobby::lobby_social::SocialState) -> T,
) -> (T, Vec<Departure>) {
    let prior: Vec<_> = affected
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|pid| {
            snapshot(social, pid)
                .filter(|p| p.card.is_some())
                .map(|p| (pid, p))
        })
        .collect();
    let result = update(&mut social.state);
    let mut exits = Vec::new();
    for (pid, party) in prior {
        let unchanged = social.state.parties.get(&pid).is_some_and(|current| {
            current.members.len() == party.members.len()
                && current.members.iter().all(|id| party.members.contains(id))
        });
        if !unchanged {
            exits.push(remove(social, pid, party));
        }
    }
    (result, exits)
}

pub(in crate::server) fn notify(
    ctx: &LobbyCtx<'_, '_>,
    departures: impl IntoIterator<Item = Departure>,
) -> io::Result<()> {
    let mut errors = Vec::new();
    for departure in departures {
        let cancel = queue_left(departure.key, 0);
        for member in departure.members {
            if !push_to_peer(ctx.lobby, member, cancel.clone()) {
                orpheus_core::log_warn!("lobby", "could not deliver queue cancellation");
            }
        }
        for member in departure.refunds {
            let Some(card) = departure.card else {
                errors.push("queue pass has no associated card".to_owned());
                continue;
            };
            if let Err(error) = refund(ctx, member, card) {
                errors.push(error.to_string());
            }
        }
    }
    if !errors.is_empty() {
        return Err(io::Error::other(errors.join(", ")));
    }
    Ok(())
}

pub(super) fn spend_pass(
    state: &mut PartyRoleState,
    profile: &mut orpheus_lobby::accounts::Profile,
    role: u8,
    pool: Pool,
) -> io::Result<bool> {
    if !state.picked_roles.contains(&role) || state.pass_role.is_some() || pool.count(profile)? <= 0
    {
        return Ok(false);
    }
    pool.change(profile, -1)?;
    state.pass_role = Some(role);
    Ok(true)
}

fn refund(ctx: &LobbyCtx<'_, '_>, member: u32, card: u64) -> io::Result<()> {
    let account = ctx
        .lobby
        .accounts
        .by_id(member)?
        .ok_or_else(|| io::Error::other("missing queue pass account"))?;
    let msg = {
        let mut profile = account.profile();
        pass_pool_for_card(ctx, card).change(&mut profile, 1)?;
        lobby_passes::counts(&profile)?
    };
    account.save()?;
    if !push_to_peer(ctx.lobby, member, msg) {
        orpheus_core::log_warn!("lobby", "could not deliver queue pass counts");
    }
    Ok(())
}
