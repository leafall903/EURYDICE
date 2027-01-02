//! Recoverable two-phase reward-code redemption ledger.
//!
//! Reference provenance:
//! - OpenWatch Snapshot License 1.0 (`LicenseRef-OpenWatch-Snapshot-1.0`), commit `45b5c2ce`,
//!   `internal/rewards/rewards.go` and `internal/app/rewards.go` (non-commercial reward code
//!   validation, normalized uppercase codes, per-account and global limits, and grant shape).
//! - Improvement in EURYDICE: OpenWatch uses `Redeem` followed by `changeProfile` and a
//!   best-effort `RollbackRedeem`, which can lose state or double-grant across a crash or a
//!   failed rollback. This ledger persists an explicit `Prepared -> Committed | Aborted`
//!   journal via atomic temp-file-and-rename writes so pending redemptions remain recoverable
//!   and never double-grant.

use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

/// Maximum total loot boxes allowed in a single redemption grant.
pub const MAX_BOXES_PER_GRANT: u32 = 1_000;
/// Current serialized ledger schema version.
pub const LEDGER_SCHEMA_VERSION: u32 = 1;

/// Non-commercial in-game grants associated with a redemption transaction.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RedemptionGrants {
    #[serde(default)]
    pub credits: u64,
    #[serde(default)]
    pub comp_points: u64,
    #[serde(default)]
    pub league_tokens: u64,
    #[serde(default)]
    pub loot_boxes: BTreeMap<u32, u32>,
    #[serde(default)]
    pub items: Vec<u64>,
}

impl RedemptionGrants {
    pub fn is_empty(&self) -> bool {
        self.credits == 0
            && self.comp_points == 0
            && self.league_tokens == 0
            && self.items.is_empty()
            && self.loot_boxes.values().all(|&n| n == 0)
    }

    pub fn validate(&self) -> Result<(), LedgerError> {
        let mut total_boxes: u32 = 0;
        for (&box_type, &count) in &self.loot_boxes {
            if count == 0 || count > MAX_BOXES_PER_GRANT {
                return Err(LedgerError::InvalidGrants(format!(
                    "box type {box_type} count {count} must be in 1..={MAX_BOXES_PER_GRANT}"
                )));
            }
            total_boxes = total_boxes.saturating_add(count);
            if total_boxes > MAX_BOXES_PER_GRANT {
                return Err(LedgerError::InvalidGrants(format!(
                    "total boxes per grant cannot exceed {MAX_BOXES_PER_GRANT}"
                )));
            }
        }
        if self.items.contains(&0) {
            return Err(LedgerError::InvalidGrants(
                "item GUID cannot be 0".to_string(),
            ));
        }
        if self.is_empty() {
            return Err(LedgerError::InvalidGrants(
                "at least one currency, box, or item grant is required".to_string(),
            ));
        }
        Ok(())
    }
}

/// Phase of a two-phase redemption transaction.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RedemptionPhase {
    /// Quota reserved and journaled; profile grant has not yet been confirmed committed.
    Prepared,
    /// Profile save succeeded and redemption is permanently finalized.
    Committed { committed_at_unix: i64 },
    /// Profile save failed or recovery cancelled the transaction; quota is released.
    Aborted {
        aborted_at_unix: i64,
        reason: String,
    },
}

/// A single durable redemption ledger record.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub tx_id: String,
    pub account: String,
    pub code: String,
    pub grants: RedemptionGrants,
    pub created_at_unix: i64,
    pub phase: RedemptionPhase,
}

impl LedgerEntry {
    pub fn is_prepared(&self) -> bool {
        matches!(self.phase, RedemptionPhase::Prepared)
    }

    pub fn is_committed(&self) -> bool {
        matches!(self.phase, RedemptionPhase::Committed { .. })
    }

    pub fn is_aborted(&self) -> bool {
        matches!(self.phase, RedemptionPhase::Aborted { .. })
    }

    /// Returns whether this entry currently consumes code quota (`Prepared` or `Committed`).
    pub fn holds_quota(&self) -> bool {
        !self.is_aborted()
    }
}

/// Quota constraints enforced when preparing a new redemption.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RedemptionLimits {
    /// Maximum total active (`Prepared` + `Committed`) uses across all accounts; `0` = unlimited.
    pub max_uses: usize,
    /// Maximum active (`Prepared` + `Committed`) uses per account; must be >= 1.
    pub per_account_limit: usize,
}

impl Default for RedemptionLimits {
    fn default() -> Self {
        Self {
            max_uses: 0,
            per_account_limit: 1,
        }
    }
}

/// Recovery decision for a `Prepared` ledger entry discovered on restart or retry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryDecision {
    /// The profile already persisted this transaction's grant; finalize without re-granting.
    CommitAlreadyApplied,
    /// The profile did not persist the grant; release the reservation so the user can retry.
    Abort { reason: String },
    /// Leave the entry in `Prepared` state for a later recovery pass.
    LeavePending,
}

/// Summary returned by [`RedemptionLedger::recover`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecoveryReport {
    pub committed: usize,
    pub aborted: usize,
    pub still_pending: usize,
}

#[derive(Debug)]
pub enum LedgerError {
    InvalidAccount,
    InvalidCode,
    InvalidTransactionId,
    InvalidGrants(String),
    DuplicateTransaction(String),
    QuotaExceeded(String),
    PerAccountLimitExceeded { account: String, code: String },
    TransactionNotFound(String),
    InvalidTransition { tx_id: String, from: String },
    Io(io::Error),
    Serialization(serde_json::Error),
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAccount => write!(f, "account name must not be empty"),
            Self::InvalidCode => write!(f, "reward code format is invalid"),
            Self::InvalidTransactionId => write!(f, "transaction id must not be empty"),
            Self::InvalidGrants(msg) => write!(f, "invalid grants: {msg}"),
            Self::DuplicateTransaction(tx) => write!(f, "duplicate transaction id: {tx}"),
            Self::QuotaExceeded(code) => write!(f, "reward code quota exceeded: {code}"),
            Self::PerAccountLimitExceeded { account, code } => {
                write!(f, "per-account limit exceeded for {account} on {code}")
            }
            Self::TransactionNotFound(tx) => write!(f, "transaction not found: {tx}"),
            Self::InvalidTransition { tx_id, from } => {
                write!(f, "cannot transition transaction {tx_id} from {from}")
            }
            Self::Io(err) => write!(f, "ledger I/O error: {err}"),
            Self::Serialization(err) => write!(f, "ledger serialization error: {err}"),
        }
    }
}

impl std::error::Error for LedgerError {}

impl From<io::Error> for LedgerError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for LedgerError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialization(value)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LedgerFile {
    version: u32,
    entries: BTreeMap<String, LedgerEntry>,
}

/// Persistent two-phase redemption ledger with atomic write-and-rename commits.
#[derive(Debug)]
pub struct RedemptionLedger {
    path: Option<PathBuf>,
    entries: BTreeMap<String, LedgerEntry>,
}

impl RedemptionLedger {
    /// Create an in-memory-only ledger (useful for unit tests).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            entries: BTreeMap::new(),
        }
    }

    /// Open a ledger from `path`. A missing file initializes an empty ledger.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, LedgerError> {
        let path = path.as_ref().to_path_buf();
        if !path.exists() {
            return Ok(Self {
                path: Some(path),
                entries: BTreeMap::new(),
            });
        }
        let raw = fs::read(&path)?;
        if raw.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self {
                path: Some(path),
                entries: BTreeMap::new(),
            });
        }
        let file: LedgerFile = serde_json::from_slice(&raw)?;
        Ok(Self {
            path: Some(path),
            entries: file.entries,
        })
    }

    /// Normalize an account identifier for case-insensitive accounting.
    pub fn normalize_account(raw: &str) -> String {
        raw.trim().to_ascii_lowercase()
    }

    /// Normalize a reward code to trimmed ASCII uppercase.
    pub fn normalize_code(raw: &str) -> String {
        raw.trim().to_ascii_uppercase()
    }

    /// Validate reward code syntax (`3..=64` ASCII alphanumeric or `-`, starting alnum).
    pub fn is_valid_code(code: &str) -> bool {
        let bytes = code.as_bytes();
        if !(3..=64).contains(&bytes.len()) {
            return false;
        }
        bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    }

    /// Phase 1: validate limits, reserve quota, and atomically journal a `Prepared` entry.
    pub fn prepare(
        &mut self,
        tx_id: impl Into<String>,
        account: &str,
        code: &str,
        grants: RedemptionGrants,
        limits: RedemptionLimits,
        now_unix: i64,
    ) -> Result<LedgerEntry, LedgerError> {
        let tx_id = tx_id.into().trim().to_string();
        if tx_id.is_empty() {
            return Err(LedgerError::InvalidTransactionId);
        }
        let acct = Self::normalize_account(account);
        if acct.is_empty() {
            return Err(LedgerError::InvalidAccount);
        }
        let norm_code = Self::normalize_code(code);
        if !Self::is_valid_code(&norm_code) {
            return Err(LedgerError::InvalidCode);
        }
        grants.validate()?;

        if self.entries.contains_key(&tx_id) {
            return Err(LedgerError::DuplicateTransaction(tx_id));
        }

        let per_account_limit = limits.per_account_limit.max(1);
        let mut total_active = 0usize;
        let mut account_active = 0usize;
        for entry in self.entries.values() {
            if entry.code == norm_code && entry.holds_quota() {
                total_active += 1;
                if entry.account == acct {
                    account_active += 1;
                }
            }
        }
        if limits.max_uses > 0 && total_active >= limits.max_uses {
            return Err(LedgerError::QuotaExceeded(norm_code));
        }
        if account_active >= per_account_limit {
            return Err(LedgerError::PerAccountLimitExceeded {
                account: acct,
                code: norm_code,
            });
        }

        let entry = LedgerEntry {
            tx_id: tx_id.clone(),
            account: acct,
            code: norm_code,
            grants,
            created_at_unix: now_unix,
            phase: RedemptionPhase::Prepared,
        };
        self.entries.insert(tx_id.clone(), entry.clone());
        if let Err(err) = self.persist() {
            self.entries.remove(&tx_id);
            return Err(err);
        }
        Ok(entry)
    }

    /// Phase 2a: commit a `Prepared` transaction after the profile save succeeds.
    ///
    /// Committing an already-`Committed` transaction is idempotent and returns `Ok(entry)`.
    pub fn commit(&mut self, tx_id: &str, now_unix: i64) -> Result<LedgerEntry, LedgerError> {
        let Some(entry) = self.entries.get(tx_id) else {
            return Err(LedgerError::TransactionNotFound(tx_id.to_string()));
        };
        match &entry.phase {
            RedemptionPhase::Committed { .. } => return Ok(entry.clone()),
            RedemptionPhase::Aborted { .. } => {
                return Err(LedgerError::InvalidTransition {
                    tx_id: tx_id.to_string(),
                    from: "aborted".to_string(),
                });
            }
            RedemptionPhase::Prepared => {}
        }

        let previous = entry.phase.clone();
        if let Some(slot) = self.entries.get_mut(tx_id) {
            slot.phase = RedemptionPhase::Committed {
                committed_at_unix: now_unix,
            };
        }
        if let Err(err) = self.persist() {
            if let Some(slot) = self.entries.get_mut(tx_id) {
                slot.phase = previous;
            }
            return Err(err);
        }
        Ok(self.entries[tx_id].clone())
    }

    /// Phase 2b: abort a `Prepared` transaction after a profile save failure, releasing quota.
    ///
    /// Aborting an already-`Aborted` transaction is idempotent and returns `Ok(entry)`.
    pub fn abort(
        &mut self,
        tx_id: &str,
        reason: impl Into<String>,
        now_unix: i64,
    ) -> Result<LedgerEntry, LedgerError> {
        let Some(entry) = self.entries.get(tx_id) else {
            return Err(LedgerError::TransactionNotFound(tx_id.to_string()));
        };
        match &entry.phase {
            RedemptionPhase::Aborted { .. } => return Ok(entry.clone()),
            RedemptionPhase::Committed { .. } => {
                return Err(LedgerError::InvalidTransition {
                    tx_id: tx_id.to_string(),
                    from: "committed".to_string(),
                });
            }
            RedemptionPhase::Prepared => {}
        }

        let previous = entry.phase.clone();
        if let Some(slot) = self.entries.get_mut(tx_id) {
            slot.phase = RedemptionPhase::Aborted {
                aborted_at_unix: now_unix,
                reason: reason.into(),
            };
        }
        if let Err(err) = self.persist() {
            if let Some(slot) = self.entries.get_mut(tx_id) {
                slot.phase = previous;
            }
            return Err(err);
        }
        Ok(self.entries[tx_id].clone())
    }

    /// Execute a full two-phase redemption against a caller-supplied profile save closure.
    ///
    /// If `apply_and_save` fails, the transaction is aborted when possible; if aborting also
    /// fails, the transaction remains `Prepared` on disk so [`Self::recover`] can reconcile it
    /// without double-granting.
    #[allow(clippy::too_many_arguments, clippy::result_large_err)]
    pub fn execute_two_phase<E, F>(
        &mut self,
        tx_id: impl Into<String>,
        account: &str,
        code: &str,
        grants: RedemptionGrants,
        limits: RedemptionLimits,
        now_unix: i64,
        apply_and_save: F,
    ) -> Result<LedgerEntry, (Option<LedgerEntry>, TwoPhaseError<E>)>
    where
        F: FnOnce(&LedgerEntry) -> Result<(), E>,
    {
        let entry = self
            .prepare(tx_id, account, code, grants, limits, now_unix)
            .map_err(|err| (None, TwoPhaseError::Ledger(err)))?;
        match apply_and_save(&entry) {
            Ok(()) => self
                .commit(&entry.tx_id, now_unix)
                .map_err(|err| (Some(entry), TwoPhaseError::Ledger(err))),
            Err(apply_err) => {
                let abort_err = self
                    .abort(&entry.tx_id, "profile save failed", now_unix)
                    .err();
                let current = self.get(&entry.tx_id).cloned();
                Err((
                    current,
                    TwoPhaseError::ProfileSaveFailed {
                        apply_err,
                        abort_err,
                    },
                ))
            }
        }
    }

    /// Reconcile all `Prepared` entries using an authoritative profile check.
    pub fn recover<F>(
        &mut self,
        now_unix: i64,
        mut inspect: F,
    ) -> Result<RecoveryReport, LedgerError>
    where
        F: FnMut(&LedgerEntry) -> RecoveryDecision,
    {
        let pending_ids: Vec<String> = self
            .entries
            .values()
            .filter(|e| e.is_prepared())
            .map(|e| e.tx_id.clone())
            .collect();

        let mut report = RecoveryReport::default();
        for tx_id in pending_ids {
            let entry = self.entries[&tx_id].clone();
            match inspect(&entry) {
                RecoveryDecision::CommitAlreadyApplied => {
                    let _committed = self.commit(&tx_id, now_unix)?;
                    report.committed += 1;
                }
                RecoveryDecision::Abort { reason } => {
                    let _aborted = self.abort(&tx_id, reason, now_unix)?;
                    report.aborted += 1;
                }
                RecoveryDecision::LeavePending => {
                    report.still_pending += 1;
                }
            }
        }
        Ok(report)
    }

    pub fn get(&self, tx_id: &str) -> Option<&LedgerEntry> {
        self.entries.get(tx_id)
    }

    pub fn pending_entries(&self) -> Vec<&LedgerEntry> {
        self.entries.values().filter(|e| e.is_prepared()).collect()
    }

    pub fn committed_count(&self, code: &str) -> usize {
        let norm = Self::normalize_code(code);
        self.entries
            .values()
            .filter(|e| e.code == norm && e.is_committed())
            .count()
    }

    pub fn active_count(&self, code: &str) -> usize {
        let norm = Self::normalize_code(code);
        self.entries
            .values()
            .filter(|e| e.code == norm && e.holds_quota())
            .count()
    }

    fn persist(&self) -> Result<(), LedgerError> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let payload = serde_json::to_vec_pretty(&LedgerFile {
            version: LEDGER_SCHEMA_VERSION,
            entries: self.entries.clone(),
        })?;
        let mut temp = NamedTempFile::new_in(parent)?;
        let file: &mut File = temp.as_file_mut();
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.flush()?;
        file.sync_all()?;
        temp.persist(path)
            .map_err(|err| LedgerError::Io(err.error))?;
        Ok(())
    }
}

/// Error returned by [`RedemptionLedger::execute_two_phase`].
#[derive(Debug)]
pub enum TwoPhaseError<E> {
    Ledger(LedgerError),
    ProfileSaveFailed {
        apply_err: E,
        abort_err: Option<LedgerError>,
    },
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use tempfile::TempDir;

    use super::*;

    fn sample_grants() -> RedemptionGrants {
        RedemptionGrants {
            credits: 500,
            comp_points: 100,
            league_tokens: 25,
            loot_boxes: BTreeMap::from([(0, 2)]),
            items: vec![0x0250_0000_0000_03cc],
        }
    }

    #[test]
    fn two_phase_commit_persists_atomically_across_reopen() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("redemptions.json");
        let mut ledger = RedemptionLedger::open(&path).expect("open");

        let entry = ledger
            .execute_two_phase(
                "tx-001",
                "Alice",
                " winter-2026 ",
                sample_grants(),
                RedemptionLimits {
                    max_uses: 2,
                    per_account_limit: 1,
                },
                1_700_000_000,
                |e| {
                    assert!(e.is_prepared());
                    assert_eq!(e.account, "alice");
                    assert_eq!(e.code, "WINTER-2026");
                    Ok::<(), &str>(())
                },
            )
            .expect("two-phase commit succeeds");
        assert!(entry.is_committed());

        let reloaded = RedemptionLedger::open(&path).expect("reopen");
        let loaded = reloaded.get("tx-001").expect("entry persisted");
        assert!(loaded.is_committed());
        assert_eq!(reloaded.committed_count("winter-2026"), 1);
        assert!(reloaded.pending_entries().is_empty());
    }

    #[test]
    fn failed_profile_save_leaves_ledger_recoverable_without_double_grant() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("redemptions.json");
        let mut ledger = RedemptionLedger::open(&path).expect("open");

        // Simulate crash after Phase 1 (Prepared) where profile actually persisted the grant.
        let prepared = ledger
            .prepare(
                "tx-crash-applied",
                "Alice",
                "LAUNCH-GIFT",
                sample_grants(),
                RedemptionLimits::default(),
                1_700_000_010,
            )
            .expect("prepare");
        assert!(prepared.is_prepared());

        // While Prepared, a duplicate attempt by Alice is blocked (prevents double-grant).
        let dup = ledger.prepare(
            "tx-crash-applied-retry",
            "ALICE",
            "launch-gift",
            sample_grants(),
            RedemptionLimits::default(),
            1_700_000_011,
        );
        assert!(matches!(
            dup,
            Err(LedgerError::PerAccountLimitExceeded { .. })
        ));

        // Reopen from disk and simulate authoritative profile having already recorded tx-crash-applied.
        let mut recovered_ledger = RedemptionLedger::open(&path).expect("reopen");
        assert_eq!(recovered_ledger.pending_entries().len(), 1);
        let applied_txs: HashSet<&str> = HashSet::from(["tx-crash-applied"]);
        let report = recovered_ledger
            .recover(1_700_000_020, |entry| {
                if applied_txs.contains(entry.tx_id.as_str()) {
                    RecoveryDecision::CommitAlreadyApplied
                } else {
                    RecoveryDecision::Abort {
                        reason: "not applied".to_string(),
                    }
                }
            })
            .expect("recover");
        assert_eq!(
            report,
            RecoveryReport {
                committed: 1,
                aborted: 0,
                still_pending: 0,
            }
        );
        assert!(
            recovered_ledger
                .get("tx-crash-applied")
                .expect("present")
                .is_committed()
        );
        assert_eq!(recovered_ledger.committed_count("LAUNCH-GIFT"), 1);

        // Now test explicit profile save failure via execute_two_phase: aborts and releases quota.
        let err = recovered_ledger
            .execute_two_phase(
                "tx-save-fail",
                "Bob",
                "LAUNCH-GIFT",
                sample_grants(),
                RedemptionLimits::default(),
                1_700_000_030,
                |_entry| Err::<(), &str>("disk full"),
            )
            .expect_err("save failure should return Err");
        assert!(matches!(err.1, TwoPhaseError::ProfileSaveFailed { .. }));
        assert!(err.0.as_ref().expect("entry returned").is_aborted());

        // Bob can now cleanly retry with a new transaction id and succeed once.
        let retried = recovered_ledger
            .execute_two_phase(
                "tx-save-retry",
                "Bob",
                "LAUNCH-GIFT",
                sample_grants(),
                RedemptionLimits::default(),
                1_700_000_040,
                |_entry| Ok::<(), &str>(()),
            )
            .expect("retry succeeds");
        assert!(retried.is_committed());
        assert_eq!(recovered_ledger.committed_count("LAUNCH-GIFT"), 2);
    }

    #[test]
    fn validation_and_idempotent_transitions_are_enforced() {
        let mut ledger = RedemptionLedger::in_memory();
        assert!(matches!(
            ledger.prepare(
                "tx-bad-code",
                "Alice",
                "!!",
                sample_grants(),
                RedemptionLimits::default(),
                0
            ),
            Err(LedgerError::InvalidCode)
        ));
        assert!(matches!(
            ledger.prepare(
                "tx-empty",
                "Alice",
                "VALID-1",
                RedemptionGrants::default(),
                RedemptionLimits::default(),
                0
            ),
            Err(LedgerError::InvalidGrants(_))
        ));

        let _entry = ledger
            .prepare(
                "tx-ok",
                "Alice",
                "VALID-1",
                sample_grants(),
                RedemptionLimits::default(),
                10,
            )
            .expect("prepare");
        let first_commit = ledger.commit("tx-ok", 11).expect("commit");
        let second_commit = ledger.commit("tx-ok", 99).expect("idempotent commit");
        assert_eq!(first_commit, second_commit);
        assert!(matches!(
            ledger.abort("tx-ok", "too late", 100),
            Err(LedgerError::InvalidTransition { .. })
        ));
    }

    #[test]
    fn pending_recovery_can_abort_unapplied_transactions() {
        let mut ledger = RedemptionLedger::in_memory();
        let _entry = ledger
            .prepare(
                "tx-unapplied",
                "Carol",
                "SPRING-1",
                sample_grants(),
                RedemptionLimits {
                    max_uses: 1,
                    per_account_limit: 1,
                },
                10,
            )
            .expect("prepare");
        assert_eq!(ledger.active_count("SPRING-1"), 1);

        let report = ledger
            .recover(20, |_entry| RecoveryDecision::Abort {
                reason: "profile untouched".to_string(),
            })
            .expect("recover");
        assert_eq!(report.aborted, 1);
        assert_eq!(ledger.active_count("SPRING-1"), 0);
        assert_eq!(ledger.committed_count("SPRING-1"), 0);
    }
}
