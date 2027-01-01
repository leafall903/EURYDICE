use super::super::tests::{contract, reserve, ticket};
use super::*;

fn pair(social: &mut SocialHub, [one, two]: [u32; 2]) -> [u64; 2] {
    let pid = social.state.ensure_solo_party(one, true);
    social.state.ensure_solo_party(two, true);
    social.state.invite_player(one, two, 1).unwrap();
    assert_eq!(social.state.accept_invite(two, one, 1), Some(pid));
    social.state.parties.get_mut(&pid).unwrap().queue_key = Some(Fields::new());
    pid
}

#[test]
fn leaving_and_rejoining_during_open_cannot_reuse_the_original_ticket_or_pass() {
    let case = contract();
    let input = &case["input"]["opening"];
    let card = input["card"].as_u64().unwrap();
    let members @ [one, two]: [u32; 2] =
        serde_json::from_value(input["parties"][0].clone()).unwrap();
    for opened in [false, true] {
        let mut social = SocialHub::default();
        let pid = pair(&mut social, members);
        let id = reserve(&mut social, pid, card);
        let mut profile = orpheus_lobby::accounts::Profile::default();
        let state = social
            .state
            .parties
            .get_mut(&pid)
            .unwrap()
            .role_states
            .entry(two)
            .or_default();
        state.picked_roles = vec![ROLE_DAMAGE];
        let pool = Pool::Competitive;
        Pool::QuickPlay.change(&mut profile, 1).unwrap();
        assert!(!spend_pass(state, &mut profile, ROLE_DAMAGE, pool).unwrap());
        assert!(state.pass_role.is_none());
        pool.change(&mut profile, 2).unwrap();
        assert!(spend_pass(state, &mut profile, ROLE_DAMAGE, pool).unwrap());
        assert!(!spend_pass(state, &mut profile, ROLE_DAMAGE, pool).unwrap());
        assert_eq!(pool.count(&profile).unwrap(), 1);
        assert_eq!(Pool::QuickPlay.count(&profile).unwrap(), 1);
        assert!(
            publish(&mut social, card, id, Ok(ticket(id, pid, &members).players))
                .0
                .unwrap()
        );
        assert_eq!(social.state.promote_leader(one, two), Some(pid));
        let tickets = matching_tickets(&mut social, card);
        assert!(claim_roster(&mut social, card, &tickets, &[id]));
        let (left, exits) = change(&mut social, [pid], |state| state.leave_party(two));
        assert_eq!(left, Some(pid));
        assert_eq!(exits.len(), 1);
        assert_eq!(exits[0].card, Some(card));
        assert_eq!(
            serde_json::json!(exits[0].refunds),
            case["expected"]["departure_refunds"]
        );
        assert!(social.opening_tickets.is_empty());
        assert!(social.state.parties[&pid].queue_key.is_none());
        assert!(social.state.parties[&pid].role_states.is_empty());
        assert!(cancel(&mut social, pid).is_none());
        assert_eq!(pair(&mut social, members), pid);
        let next = reserve(&mut social, pid, card);
        assert!(
            publish(
                &mut social,
                card,
                next,
                Ok(ticket(next, pid, &members).players)
            )
            .0
            .unwrap()
        );
        assert!(!finish_roster(&mut social, &tickets, &[id], opened));
        let remaining = matching_tickets(&mut social, card);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].ticket_id, next);
    }
}

#[test]
fn joining_a_queued_party_cancels_both_reservations_only_on_acceptance() {
    let case = contract();
    let input = &case["input"]["opening"];
    let card = input["card"].as_u64().unwrap();
    let [[one, two], [other, _]]: [[u32; 2]; 2] =
        serde_json::from_value(input["parties"].clone()).unwrap();
    let mut social = SocialHub::default();
    let pid = pair(&mut social, [one, two]);
    let first = reserve(&mut social, pid, card);
    let solo = social.state.ensure_solo_party(other, true);
    social.state.parties.get_mut(&solo).unwrap().queue_key = Some(Fields::new());
    let second = reserve_ticket(&mut social, solo, card, &Fields::new(), 1, 1)
        .unwrap()
        .unwrap();
    let join = |social: &mut SocialHub| {
        change(social, [pid, solo], |state| {
            state.accept_invite(other, one, 1)
        })
    };
    let (joined, exits) = join(&mut social);
    assert!(joined.is_none() && exits.is_empty());
    assert_eq!(social.queue_tickets[&card].len(), 2);
    social.state.invite_player(one, other, 1).unwrap();
    let (joined, exits) = join(&mut social);
    assert_eq!(joined, Some(pid));
    let departed = exits
        .into_iter()
        .map(|exit| exit.members)
        .collect::<Vec<_>>();
    assert_eq!(
        serde_json::json!(departed),
        case["expected"]["join_cancellations"]
    );
    assert!(!social.state.parties.contains_key(&solo));
    assert!(social.state.parties[&pid].queue_key.is_none());
    assert!(social.queue_tickets[&card].is_empty());
    for (id, owner, accounts) in [(first, pid, vec![one, two]), (second, solo, vec![other])] {
        let (published, exit) = publish(
            &mut social,
            card,
            id,
            Ok(ticket(id, owner, &accounts).players),
        );
        assert!(!published.unwrap() && exit.is_none());
    }
}

#[test]
fn failed_account_lookup_clears_only_the_current_queue_request() {
    let case = contract();
    let input = &case["input"]["opening"];
    let card = input["card"].as_u64().unwrap();
    let members: [u32; 2] = serde_json::from_value(input["parties"][0].clone()).unwrap();
    for lookup in [Ok(Vec::new()), Err(io::Error::other("account read"))] {
        let mut social = SocialHub::default();
        let pid = pair(&mut social, members);
        let old = reserve(&mut social, pid, card);
        let current = reserve(&mut social, pid, card);
        let (stale, exit) = publish(&mut social, card, old, Ok(Vec::new()));
        assert!(!stale.unwrap() && exit.is_none());
        assert!(social.state.parties[&pid].queue_key.is_some());
        let error = lookup.is_err();
        let (result, exit) = publish(&mut social, card, current, lookup);
        assert_eq!(result.is_err(), error);
        assert!(!result.unwrap_or(false));
        assert_eq!(exit.unwrap().members, members);
        assert!(social.state.parties[&pid].queue_key.is_none());
        assert!(social.queue_tickets[&card].is_empty());
    }
}
