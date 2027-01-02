//! An account-bound report cannot be redirected by a display name.
use crate::{
    accounts::{Account, Accounts, CareerSettlement},
    game_progression::{CareerEventKey, CareerMatchRecord},
    game_service::CareerRecorder,
    lobby_login::Identity,
};
use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
};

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

struct PendingReport {
    name: String,
    record: CareerMatchRecord,
    error: Option<io::ErrorKind>,
}

// Only redeliveries of the same event wait for its current write. Clearing the
// slot on success also tells already waiting callers that the edit committed.
type Delivery = Arc<Mutex<Option<PendingReport>>>;

pub(super) struct Reports {
    accounts: Arc<Accounts>,
    pending: Mutex<HashMap<CareerEventKey, Delivery>>,
}

impl Reports {
    pub(super) fn new(accounts: Arc<Accounts>) -> Arc<Self> {
        Arc::new(Self {
            accounts,
            pending: Mutex::default(),
        })
    }

    pub(super) fn recorder(self: &Arc<Self>) -> CareerRecorder {
        let reports = Arc::clone(self);
        Arc::new(move |name, record| {
            if let Err(error) = reports.submit(name, record) {
                orpheus_core::log_warn!("career", "career report not saved ({:?})", error.kind());
            }
        })
    }

    fn submit(&self, name: &str, record: &CareerMatchRecord) -> io::Result<CareerSettlement> {
        let key = record
            .event_key()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unbound room report"))?;
        let delivery = {
            let mut pending = self.pending.lock().expect("career registry lock poisoned");
            Arc::clone(pending.entry(key).or_insert_with(|| {
                Arc::new(Mutex::new(Some(PendingReport {
                    name: name.to_owned(),
                    record: record.clone(),
                    error: None,
                })))
            }))
        };
        self.attempt(key, &delivery)
    }

    fn retry(&self, key: CareerEventKey) -> io::Result<CareerSettlement> {
        let delivery = self
            .pending
            .lock()
            .expect("career registry lock poisoned")
            .get(&key)
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no pending career report"))?;
        self.attempt(key, &delivery)
    }

    fn failures(&self) -> Vec<(CareerEventKey, io::ErrorKind)> {
        let snapshot = self
            .pending
            .lock()
            .expect("career registry lock poisoned")
            .clone();
        snapshot
            .into_iter()
            .filter_map(|(key, delivery)| {
                let slot = delivery.lock().expect("career delivery lock poisoned");
                Some((key, slot.as_ref()?.error?))
            })
            .collect()
    }

    fn attempt(&self, key: CareerEventKey, delivery: &Delivery) -> io::Result<CareerSettlement> {
        let mut slot = delivery.lock().expect("career delivery lock poisoned");
        let Some(report) = slot.as_mut() else {
            return Ok(CareerSettlement::Duplicate);
        };
        let result = recipient(&self.accounts, &report.name, &report.record)
            .and_then(|account| account.settle_career_match(&report.record));
        match &result {
            Ok(_) => {
                *slot = None;
                self.pending
                    .lock()
                    .expect("career registry lock poisoned")
                    .remove(&key);
            }
            Err(error) => report.error = Some(error.kind()),
        }
        result
    }
}

impl super::Server {
    /// Failed deliveries retained in memory for this server's lifetime.
    pub fn pending_career_reports(&self) -> Vec<(CareerEventKey, io::ErrorKind)> {
        self.career_reports.failures()
    }

    /// Retry the original report after resolving its account or storage failure.
    pub fn retry_career_report(&self, key: CareerEventKey) -> io::Result<CareerSettlement> {
        self.career_reports.retry(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_progression::CareerParticipant;

    #[derive(serde::Deserialize)]
    struct Input {
        match_id: [u64; 2],
        instances: [u64; 2],
        owner: u32,
        leave_interval: u64,
        finish_interval: u64,
        leave_damage: u64,
        finish_damage: u64,
        finish_xp: u64,
    }

    impl Input {
        fn finish(&self, account: &Account) -> CareerMatchRecord {
            CareerMatchRecord {
                participant: Some(CareerParticipant {
                    match_id: self.match_id,
                    instance: self.instances[0],
                    owner: self.owner,
                    account: Some(Identity::for_account(account.account_lo).account_id()),
                }),
                interval: self.finish_interval,
                completed: true,
                won: true,
                hero_damage: self.finish_damage,
                mode_name: "Synthetic".into(),
                xp: crate::game_progression::MatchXpBreakdown {
                    total_xp: self.finish_xp,
                    ..Default::default()
                },
                ..Default::default()
            }
        }
    }

    fn contract() -> (Input, serde_json::Value) {
        let case: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/fixtures/behavior/career-repeat-v1.json"
        )))
        .unwrap();
        assert_eq!(case["case_id"], "career-repeat");
        assert_eq!(case["schema_version"], 1);
        assert_eq!(case["target_build"], 104319);
        (
            serde_json::from_value(case["input"].clone()).unwrap(),
            case["expected"].clone(),
        )
    }

    #[test]
    fn interval_order_duplicates_and_restart_preserve_counts_and_awards() {
        let (input, expected) = contract();
        for finish_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let registry = || {
                Arc::new(
                    Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap(),
                )
            };
            let accounts = registry();
            let account = accounts.get("Synthetic one").unwrap();
            let other = accounts.get("Synthetic two").unwrap();
            let original_other = other.profile().clone();
            let before = account.profile().clone();
            let path = account.path.as_ref().unwrap();
            let bytes = || std::fs::read(path).unwrap();
            // The initially saved profile predates any report history.
            assert!(
                serde_json::from_slice::<serde_json::Value>(&bytes())
                    .unwrap()
                    .get("career_reports")
                    .is_none()
            );
            let finish = input.finish(&account);
            assert_eq!(
                other.settle_career_match(&finish).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                account
                    .settle_career_match(&CareerMatchRecord::default())
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            let leave = CareerMatchRecord {
                participant: finish.participant,
                interval: input.leave_interval,
                mode_name: finish.mode_name.clone(),
                hero_damage: input.leave_damage,
                ..Default::default()
            };
            let pair = if finish_first {
                [&finish, &leave]
            } else {
                [&leave, &finish]
            };
            let reports = Reports::new(accounts);
            for record in pair {
                assert_eq!(
                    reports.submit(&other.name, record).unwrap(),
                    CareerSettlement::Applied {
                        levels_gained: u32::from(record.completed),
                        persisted: true
                    }
                );
                let saved = bytes();
                let snapshot = account.profile().clone();
                let mut repeat = (*record).clone();
                repeat.hero_damage += 1;
                assert_eq!(
                    reports.submit("Renamed", &repeat).unwrap(),
                    CareerSettlement::Duplicate
                );
                assert_eq!(bytes(), saved);
                assert_eq!(*account.profile(), snapshot);
            }
            assert_eq!(
                account.profile().stats["hero_damage"],
                expected["damage_after_both_intervals"]
            );
            assert_eq!(*other.profile(), original_other);
            let saved = bytes();
            drop(reports);
            let reopened = registry();
            let loaded = reopened.get(&account.name).unwrap();
            let reports = Reports::new(reopened);
            for record in pair {
                assert_eq!(
                    reports.submit("New session", record).unwrap(),
                    CareerSettlement::Duplicate
                );
            }
            assert_eq!(bytes(), saved);
            assert_eq!(*loaded.profile(), *account.profile());
            let mut next = finish.clone();
            next.participant.as_mut().unwrap().instance = input.instances[1];
            assert_eq!(
                reports.submit(&account.name, &next).unwrap(),
                CareerSettlement::Applied {
                    levels_gained: 1,
                    persisted: true
                }
            );
            let profile = loaded.profile();
            let verify = |damage: u64| profile.stats["hero_damage"] == damage;
            let damage = expected["damage_after_other_match"].as_u64().unwrap();
            assert!(!verify(damage + input.finish_damage));
            assert!(verify(damage));
            assert_eq!(profile.stats["total_xp"], expected["xp_after_other_match"]);
            assert_eq!(profile.matches["Synthetic"], 2);
            assert_eq!(profile.wins["Synthetic"], 2);
            assert_eq!(
                expected["levels_after_other_match"],
                profile.level - before.level
            );
            assert_eq!(
                expected["levels_after_other_match"],
                profile.loot_boxes.len() - before.loot_boxes.len()
            );
            assert_eq!(
                expected["reports_after_other_match"],
                profile.career_reports.len()
            );
        }
    }

    #[test]
    fn failed_lookup_and_atomic_replacement_keep_original_reports_for_explicit_retry() {
        let (input, _) = contract();
        let dir = tempfile::tempdir().unwrap();
        let accounts =
            Arc::new(Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap());
        let reports = Reports::new(Arc::clone(&accounts));
        let send = reports.recorder();
        let mut missing = input.finish(&accounts.bot);
        let name = "Synthetic unavailable";
        missing.participant.as_mut().unwrap().account =
            Some(Identity::for_account(crate::accounts::account_id_for(name)).account_id());
        let key = missing.event_key().unwrap();
        send("Wrong account", &missing);
        assert_eq!(reports.failures(), [(key, io::ErrorKind::NotFound)]);
        let mut changed = missing.clone();
        changed.hero_damage += 1;
        send("Changed name", &changed);
        assert_eq!(reports.failures(), [(key, io::ErrorKind::NotFound)]);
        assert_eq!(
            reports.retry(key).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        assert!(accounts.all_saved().unwrap().is_empty());
        let account = accounts.get(name).unwrap();
        // A concurrent retry selected the same slot before this retry commits.
        let waiting = Arc::clone(&reports.pending.lock().unwrap()[&key]);
        assert_eq!(
            reports.retry(key).unwrap(),
            CareerSettlement::Applied {
                levels_gained: 1,
                persisted: true
            }
        );
        assert!(reports.failures().is_empty());
        assert_eq!(
            reports.attempt(key, &waiting).unwrap(),
            CareerSettlement::Duplicate
        );
        assert_eq!(account.profile().stats["hero_damage"], input.finish_damage);
        assert_eq!(
            reports.retry(key).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let snapshot = account.profile().clone();
        let path = account.path.as_ref().unwrap();
        let saved = std::fs::read(path).unwrap();
        let backup = dir.path().join("original");
        std::fs::rename(path, &backup).unwrap();
        std::fs::create_dir(path).unwrap();
        // A duplicate must not attempt a disk replacement, even when it would fail.
        assert_eq!(
            reports.submit(name, &missing).unwrap(),
            CareerSettlement::Duplicate
        );
        let mut next = missing.clone();
        next.participant.as_mut().unwrap().instance = input.instances[1];
        let key = next.event_key().unwrap();
        send(&account.name, &next);
        assert_eq!(reports.failures().len(), 1);
        assert_eq!(reports.failures()[0].0, key);
        assert!(reports.retry(key).is_err());
        assert_eq!(*account.profile(), snapshot);
        assert_eq!(std::fs::read(&backup).unwrap(), saved);
        std::fs::remove_dir(path).unwrap();
        std::fs::rename(&backup, path).unwrap();
        assert_eq!(
            reports.retry(key).unwrap(),
            CareerSettlement::Applied {
                levels_gained: 1,
                persisted: true
            }
        );
        assert!(reports.failures().is_empty());
        assert_eq!(
            account.profile().stats["hero_damage"],
            input.finish_damage * 2
        );
        let saved = std::fs::read(path).unwrap();
        send("Another name", &next);
        assert_eq!(std::fs::read(path).unwrap(), saved);
        drop(send);
        drop(reports);
        drop(accounts);
        let fresh =
            Arc::new(Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap());
        let reload = fresh.get(name).unwrap();
        let fresh = Reports::new(fresh);
        assert_eq!(
            fresh.submit(name, &next).unwrap(),
            CareerSettlement::Duplicate
        );
        assert_eq!(
            fresh.submit(name, &missing).unwrap(),
            CareerSettlement::Duplicate
        );
        assert_eq!(std::fs::read(path).unwrap(), saved);
        assert_eq!(*reload.profile(), *account.profile());
    }

    #[test]
    fn old_profiles_load_without_history_and_templates_do_not_share_receipts() {
        let (input, _) = contract();
        let dir = tempfile::tempdir().unwrap();
        let profiles = dir.path().join("profiles");
        let seed = dir.path().join("seed");
        std::fs::create_dir(&profiles).unwrap();
        std::fs::write(
            profiles.join("Legacy.json"),
            br#"{"level":8,"unlocks_reset_v2":true}"#,
        )
        .unwrap();
        let accounts = Accounts::new(&profiles, &seed).unwrap();
        let legacy = accounts.get("Legacy").unwrap();
        assert_eq!(legacy.profile().level, 8);
        assert!(legacy.profile().career_reports.is_empty());
        let mut guest = input.finish(&legacy);
        guest.participant.as_mut().unwrap().account = None;
        assert_eq!(legacy.record_career_match(&guest).unwrap(), 1);
        assert_eq!(legacy.record_career_match(&guest).unwrap(), 0);
        std::fs::copy(legacy.path.as_ref().unwrap(), &seed).unwrap();
        let created = accounts.get("New").unwrap();
        assert_eq!(created.profile().level, 9);
        assert!(created.profile().career_reports.is_empty());
        assert_eq!(created.record_career_match(&guest).unwrap(), 1);
        assert_eq!(legacy.profile().level, 9);
        assert_eq!(created.profile().level, 10);
    }

    #[test]
    fn report_window_tracks_successful_keys_in_commit_order_even_in_memory() {
        let (input, expected) = contract();
        let dir = tempfile::tempdir().unwrap();
        let accounts = Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap();
        let bot = &accounts.bot;
        let mut record = input.finish(bot);
        let first = record.clone();
        let retained = expected["retained"].as_u64().unwrap();
        for interval in 0..retained {
            record.interval = input.finish_interval + interval;
            assert_eq!(
                bot.settle_career_match(&record).unwrap(),
                CareerSettlement::Applied {
                    levels_gained: 1,
                    persisted: false
                }
            );
        }
        assert_eq!(
            bot.settle_career_match(&first).unwrap(),
            CareerSettlement::Duplicate
        );
        let last = record.clone();
        record.interval += 1;
        bot.settle_career_match(&record).unwrap();
        assert_eq!(bot.profile().career_reports.len() as u64, retained);
        assert_eq!(
            bot.settle_career_match(&last).unwrap(),
            CareerSettlement::Duplicate
        );
        assert!(matches!(
            bot.settle_career_match(&first).unwrap(),
            CareerSettlement::Applied {
                persisted: false,
                ..
            }
        ));
        assert_eq!(
            bot.profile().stats["hero_damage"],
            (retained + 2) * input.finish_damage
        );
    }

    #[test]
    fn bound_report_checks_the_full_identity_without_creating_a_named_profile() {
        let dir = tempfile::tempdir().unwrap();
        let accounts =
            Arc::new(Accounts::new(dir.path().join("profiles"), dir.path().join("seed")).unwrap());
        let target = accounts.get("Synthetic one").unwrap();
        let other = accounts.get("Synthetic two").unwrap();
        let id = Identity::for_account(target.account_lo).account_id();
        let deliver = Reports::new(Arc::clone(&accounts)).recorder();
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
