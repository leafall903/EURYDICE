//! An account-bound report cannot be redirected by a display name.
use crate::{
    accounts::{Account, Accounts},
    game_progression::CareerMatchRecord,
    game_service::CareerRecorder,
    lobby_login::Identity,
};
use std::{io, sync::Arc};

fn recipient(
    accounts: &Accounts,
    name: &str,
    record: &CareerMatchRecord,
) -> io::Result<Arc<Account>> {
    let Some(id) = record.event_key().and_then(|key| key.participant.account) else {
        // Preserve the existing lookup for guest cards without an account ID.
        return accounts.get(name);
    };
    let lo = u32::try_from(id[0]).map_err(io::Error::other)?;
    if Identity::for_account(lo).account_id() != id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid career account tag",
        ));
    }
    accounts
        .by_id(lo)?
        .filter(|account| account.account_lo == lo)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "career account unavailable"))
}

pub(super) fn recorder(accounts: Arc<Accounts>) -> CareerRecorder {
    Arc::new(move |name, record| {
        let result = recipient(&accounts, name, record)
            .and_then(|account| account.record_career_match(record));
        if let Err(error) = result {
            orpheus_core::log_warn!("career", "career report not saved ({:?})", error.kind());
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_progression::CareerParticipant;

    #[test]
    fn bound_report_checks_the_full_identity_without_creating_a_named_profile() {
        let dir = tempfile::tempdir().unwrap();
        let accounts =
            Arc::new(Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap());
        let target = accounts.get("Synthetic one").unwrap();
        let other = accounts.get("Synthetic two").unwrap();
        let id = Identity::for_account(target.account_lo).account_id();
        let deliver = recorder(Arc::clone(&accounts));
        let report = |account| CareerMatchRecord {
            participant: Some(CareerParticipant {
                match_id: [1, 2],
                instance: 3,
                owner: 4,
                account,
            }),
            hero_damage: 19,
            ..CareerMatchRecord::default()
        };
        let damage = |account: &Account| {
            account
                .profile()
                .stats
                .get("hero_damage")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0)
        };
        let original = accounts.all_saved().unwrap();
        let occupied = [target.account_lo, other.account_lo, accounts.bot.account_lo];
        let absent = (0_u32..=3).find(|lo| !occupied.contains(lo)).unwrap();
        for bad in [
            [id[0], id[1] ^ 1],
            [id[0] + (1_u64 << 32), id[1]],
            Identity::for_account(absent).account_id(),
        ] {
            let record = report(Some(bad));
            assert!(recipient(&accounts, "No such player", &record).is_err());
            deliver("No such player", &record);
        }
        assert_eq!(damage(&target), 0);
        assert_eq!(damage(&other), 0);
        assert_eq!(accounts.all_saved().unwrap(), original);
        deliver(&other.name, &report(Some(id)));
        assert_eq!(damage(&target), 19);
        assert_eq!(damage(&other), 0);
        deliver(&other.name, &report(None));
        assert_eq!(damage(&other), 19);
        assert_eq!(damage(&target), 19);
    }
}
