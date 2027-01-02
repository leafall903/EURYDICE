//! Persistent local replay catalog and deterministic retention policy.
//!
//! # Provenance & Design Trade-offs
//!
//! Retention semantics (per-player recent match/training limits, pinned-entry
//! preservation, pin expiry, oldest-training-first byte-cap eviction, random
//! 128-bit hex `.prp` filenames, atomic index persistence, and deferred deletion
//! of evicted files) are adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`,
//! commit `45b5c2ce`):
//! - `internal/replays/store.go` (`Open`, `pruneLocked`, `Flush`, `Recent`, `ImportsOf`).
//!
//! Retained from EURYDICE:
//! - In-match replay ring buffer (`orpheus_sim::game_replay::HighlightRecorder`)
//!   and `game_service` career/room state remain completely independent of this
//!   disk catalog.
//! - Zero hardcoded mode/hero/map GUIDs: callers classify entries via generic
//!   [`ReplayCategory`] metadata instead of hardcoded mode constants.
//! - Single-owner value type (callers choose their own synchronization rather
//!   than baking Go-style `Arc<Mutex<...>>` into the store).
//!
//! Improvements over OpenWatch:
//! - Write-content-before-publish: replay bytes are written to a `.tmp` file,
//!   synced, SHA-256 verified, and renamed before the index is updated.
//! - Restart recovery quarantines corrupted `index.json` or corrupted/mismatched
//!   `.prp` entries under `quarantine/` with zero dangling index references,
//!   while removing incomplete `.tmp` / unindexed `.prp` artifacts so they never
//!   enter the catalog.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

/// On-disk schema version for `index.json`.
pub const INDEX_SCHEMA_VERSION: u32 = 1;
/// Default number of newest matches and newest training sessions retained per player.
pub const DEFAULT_PER_PLAYER: usize = 10;
/// Default disk usage ceiling in bytes (1 GiB).
pub const DEFAULT_MAX_BYTES: u64 = 1 << 30;
/// Default maximum number of pinned replays per account.
pub const DEFAULT_MAX_PINS_PER_ACCOUNT: usize = 5;
/// Default lifetime of an account pin in seconds (365 days).
pub const DEFAULT_PIN_LIFETIME_SECS: i64 = 365 * 24 * 60 * 60;
/// File extension for published replay reels.
pub const REPLAY_FILE_SUFFIX: &str = ".prp";
/// File extension for incomplete/uncommitted staging files.
pub const TEMP_FILE_SUFFIX: &str = ".tmp";
/// Name of the catalog index file inside the replay directory.
pub const INDEX_FILE_NAME: &str = "index.json";
/// Subdirectory holding quarantined corrupted index or replay artifacts.
pub const QUARANTINE_DIR_NAME: &str = "quarantine";
/// Length of the random filename token in bytes (128 bits -> 32 hex chars).
const TOKEN_BYTES: usize = 16;

/// Opaque 128-bit match identifier keying a stored replay.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MatchId(pub [u64; 2]);

/// Generic replay retention bucket supplied by the caller (no hardcoded mode GUIDs).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplayCategory {
    #[default]
    Match,
    Training,
}

/// Participant metadata stored alongside a cataloged replay.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReplayPlayer {
    pub account: u64,
    pub name: String,
    pub team: i32,
    #[serde(default)]
    pub hero: u64,
    #[serde(default)]
    pub bot: bool,
}

/// Metadata supplied when publishing a new replay into the catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct ReplayDraft {
    pub match_id: MatchId,
    pub category: ReplayCategory,
    pub map: u64,
    pub mode: u64,
    pub instance: i32,
    pub free_for_all: bool,
    pub start_unix_secs: i64,
    pub end_unix_secs: i64,
    pub duration_secs: f64,
    pub winner: i32,
    pub players: Vec<ReplayPlayer>,
    pub protected: bool,
}

/// Persisted metadata for one cataloged replay file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReplayEntry {
    #[serde(rename = "match")]
    pub match_id: MatchId,
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub category: ReplayCategory,
    pub map: u64,
    pub mode: u64,
    pub instance: i32,
    #[serde(default)]
    pub free_for_all: bool,
    pub start_unix_secs: i64,
    pub end_unix_secs: i64,
    pub duration_secs: f64,
    pub winner: i32,
    pub players: Vec<ReplayPlayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_by: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_at_unix_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pinned_by: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_by: Vec<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pin_expires: BTreeMap<u64, i64>,
    #[serde(default)]
    pub protected: bool,
}

impl ReplayEntry {
    /// Returns whether `account` participated as a non-bot player in this match.
    pub fn has_player(&self, account: u64) -> bool {
        account != 0 && self.players.iter().any(|p| !p.bot && p.account == account)
    }

    /// Returns whether this replay belongs to the training retention bucket.
    pub fn is_training(&self) -> bool {
        self.category == ReplayCategory::Training
    }

    /// Returns whether `account` currently pins this replay.
    pub fn is_pinned_by(&self, account: u64) -> bool {
        self.pinned_by.contains(&account)
    }

    /// Returns whether `account` imported this replay via link code.
    pub fn is_imported_by(&self, account: u64) -> bool {
        self.imported_by.contains(&account)
    }

    /// Returns whether this replay is protected from quota/per-player eviction.
    pub fn is_protected(&self) -> bool {
        self.protected || !self.pinned_by.is_empty()
    }
}

/// Configurable quota and pin-retention rules for [`ReplayCatalog`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetentionPolicy {
    pub per_player: usize,
    pub max_bytes: u64,
    pub max_pins_per_account: usize,
    pub pin_lifetime_secs: i64,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            per_player: DEFAULT_PER_PLAYER,
            max_bytes: DEFAULT_MAX_BYTES,
            max_pins_per_account: DEFAULT_MAX_PINS_PER_ACCOUNT,
            pin_lifetime_secs: DEFAULT_PIN_LIFETIME_SECS,
        }
    }
}

impl RetentionPolicy {
    fn normalized(self) -> Self {
        Self {
            per_player: self.per_player,
            max_bytes: if self.max_bytes == 0 {
                DEFAULT_MAX_BYTES
            } else {
                self.max_bytes
            },
            max_pins_per_account: self.max_pins_per_account,
            pin_lifetime_secs: if self.pin_lifetime_secs <= 0 {
                DEFAULT_PIN_LIFETIME_SECS
            } else {
                self.pin_lifetime_secs
            },
        }
    }
}

/// Reason a catalog or replay artifact was quarantined during recovery or audit.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineReason {
    CorruptIndex,
    InvalidFileName,
    MissingFile,
    SizeMismatch,
    ChecksumMismatch,
    DuplicateMatch,
}

/// Record describing one quarantined artifact with no remaining index reference.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct QuarantineRecord {
    pub match_id: Option<MatchId>,
    pub original_file: String,
    pub quarantined_file: Option<String>,
    pub reason: QuarantineReason,
}

/// Summary of consistency actions performed during [`ReplayCatalog::open`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecoveryReport {
    pub loaded: usize,
    pub removed_temp_files: Vec<String>,
    pub removed_orphan_files: Vec<String>,
    pub quarantined: Vec<QuarantineRecord>,
}

/// Errors returned by [`ReplayCatalog`] operations.
#[derive(Debug, Error)]
pub enum ReplayIndexError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("random filename generation failed: {0}")]
    Random(String),
    #[error("match {0:?} already has a stored replay")]
    DuplicateMatch(MatchId),
    #[error("no stored replay for match {0:?}")]
    NotFound(MatchId),
    #[error("account {0} does not own or import this replay")]
    NotAuthorized(u64),
    #[error("pin limit reached for account {0}")]
    PinLimit(u64),
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedIndex {
    schema_version: u32,
    #[serde(default)]
    replays: Vec<ReplayEntry>,
}

/// Persistent, quota-managed local catalog of finished replay reels.
pub struct ReplayCatalog {
    dir: PathBuf,
    policy: RetentionPolicy,
    entries: BTreeMap<MatchId, ReplayEntry>,
    codes: BTreeMap<String, MatchId>,
    pending_remove: Vec<String>,
    dirty: bool,
    last_recovery: RecoveryReport,
}

impl ReplayCatalog {
    /// Opens or initializes a replay catalog in `dir`.
    ///
    /// Corrupted `index.json` files and corrupted/mismatched `.prp` entries are
    /// quarantined under `dir/quarantine/` with no dangling index references.
    /// Incomplete `.tmp` and unindexed `.prp` files are removed so they never
    /// enter the catalog.
    pub fn open(
        dir: impl Into<PathBuf>,
        policy: RetentionPolicy,
        now_unix_secs: i64,
    ) -> Result<Self, ReplayIndexError> {
        let dir = dir.into();
        let policy = policy.normalized();
        fs::create_dir_all(&dir)?;

        let mut catalog = Self {
            dir,
            policy,
            entries: BTreeMap::new(),
            codes: BTreeMap::new(),
            pending_remove: Vec::new(),
            dirty: false,
            last_recovery: RecoveryReport::default(),
        };

        let index_path = catalog.dir.join(INDEX_FILE_NAME);
        let parsed = match fs::read(&index_path) {
            Ok(raw) => match serde_json::from_slice::<PersistedIndex>(&raw) {
                Ok(ix) if ix.schema_version == INDEX_SCHEMA_VERSION => Some(ix),
                Ok(_) | Err(_) => {
                    let quarantined_file = quarantine_existing_file(&catalog.dir, INDEX_FILE_NAME)?;
                    catalog.last_recovery.quarantined.push(QuarantineRecord {
                        match_id: None,
                        original_file: INDEX_FILE_NAME.to_owned(),
                        quarantined_file,
                        reason: QuarantineReason::CorruptIndex,
                    });
                    catalog.dirty = true;
                    None
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(ReplayIndexError::Io(err)),
        };

        if let Some(ix) = parsed {
            for mut entry in ix.replays {
                if !is_valid_replay_filename(&entry.file) {
                    catalog.last_recovery.quarantined.push(QuarantineRecord {
                        match_id: Some(entry.match_id),
                        original_file: entry.file,
                        quarantined_file: None,
                        reason: QuarantineReason::InvalidFileName,
                    });
                    catalog.dirty = true;
                    continue;
                }
                if catalog.entries.contains_key(&entry.match_id) {
                    let quarantined_file = quarantine_existing_file(&catalog.dir, &entry.file)?;
                    catalog.last_recovery.quarantined.push(QuarantineRecord {
                        match_id: Some(entry.match_id),
                        original_file: entry.file,
                        quarantined_file,
                        reason: QuarantineReason::DuplicateMatch,
                    });
                    catalog.dirty = true;
                    continue;
                }
                if let Some(reason) = verify_entry_file(&catalog.dir, &entry)? {
                    let quarantined_file = if reason == QuarantineReason::MissingFile {
                        None
                    } else {
                        quarantine_existing_file(&catalog.dir, &entry.file)?
                    };
                    catalog.last_recovery.quarantined.push(QuarantineRecord {
                        match_id: Some(entry.match_id),
                        original_file: entry.file,
                        quarantined_file,
                        reason,
                    });
                    catalog.dirty = true;
                    continue;
                }

                // Backfill pin expiry for entries migrated without an explicit deadline.
                let mut backfilled = false;
                for &account in &entry.pinned_by {
                    if let std::collections::btree_map::Entry::Vacant(slot) =
                        entry.pin_expires.entry(account)
                    {
                        let base = entry
                            .end_unix_secs
                            .saturating_add(catalog.policy.pin_lifetime_secs);
                        let expiry = if base < now_unix_secs {
                            now_unix_secs.saturating_add(catalog.policy.pin_lifetime_secs)
                        } else {
                            base
                        };
                        slot.insert(expiry);
                        backfilled = true;
                    }
                }
                if backfilled {
                    catalog.dirty = true;
                }

                if let Some(ref code) = entry.code {
                    catalog.codes.insert(code_key(code), entry.match_id);
                }
                catalog.entries.insert(entry.match_id, entry);
            }
        }

        // Remove uncommitted `.tmp` and unindexed `.prp` files so they never enter the catalog.
        let keep_files: BTreeSet<String> =
            catalog.entries.values().map(|e| e.file.clone()).collect();
        for dir_entry in fs::read_dir(&catalog.dir)? {
            let dir_entry = dir_entry?;
            let file_type = dir_entry.file_type()?;
            if file_type.is_dir() {
                continue;
            }
            let name = dir_entry.file_name().to_string_lossy().into_owned();
            if keep_files.contains(&name) {
                continue;
            }
            if name.ends_with(TEMP_FILE_SUFFIX) {
                remove_if_exists(&catalog.dir.join(&name))?;
                catalog.last_recovery.removed_temp_files.push(name);
            } else if name.ends_with(REPLAY_FILE_SUFFIX) {
                remove_if_exists(&catalog.dir.join(&name))?;
                catalog.last_recovery.removed_orphan_files.push(name);
            }
        }

        catalog.last_recovery.removed_temp_files.sort();
        catalog.last_recovery.removed_orphan_files.sort();

        if catalog.expire_pins_locked(now_unix_secs) {
            catalog.dirty = true;
        }
        let dropped = catalog.prune_locked();
        if !dropped.is_empty() {
            catalog.dirty = true;
        }
        catalog.last_recovery.loaded = catalog.entries.len();
        catalog.flush()?;
        Ok(catalog)
    }

    /// Returns the recovery report generated by [`Self::open`].
    pub fn last_recovery(&self) -> &RecoveryReport {
        &self.last_recovery
    }

    /// Returns the catalog root directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Returns the full path to a cataloged entry's replay file.
    pub fn entry_path(&self, entry: &ReplayEntry) -> PathBuf {
        self.dir.join(&entry.file)
    }

    /// Publishes replay bytes using write-content-before-publish semantics:
    /// writes `<name>.tmp`, syncs to disk, computes SHA-256, renames to `<name>`,
    /// applies retention rules, and atomically flushes `index.json`.
    pub fn publish_bytes(
        &mut self,
        draft: ReplayDraft,
        payload: &[u8],
        now_unix_secs: i64,
    ) -> Result<(ReplayEntry, Vec<ReplayEntry>), ReplayIndexError> {
        if self.entries.contains_key(&draft.match_id) {
            return Err(ReplayIndexError::DuplicateMatch(draft.match_id));
        }
        let file = generate_replay_filename()?;
        let tmp_path = self.dir.join(format!("{file}{TEMP_FILE_SUFFIX}"));
        let dst_path = self.dir.join(&file);

        let sha256 = sha256_hex(payload);
        let write_result = (|| -> io::Result<()> {
            let mut out = File::create(&tmp_path)?;
            out.write_all(payload)?;
            out.sync_all()?;
            drop(out);
            fs::rename(&tmp_path, &dst_path)
        })();
        if let Err(err) = write_result {
            remove_if_exists_best_effort(&tmp_path);
            return Err(ReplayIndexError::Io(err));
        }

        let bytes = payload.len() as u64;
        self.commit_published(draft, file, bytes, sha256, now_unix_secs)
    }

    /// Publishes an existing replay file using write-content-before-publish
    /// semantics. Copies into `<name>.tmp`, syncs, computes SHA-256, renames to
    /// `<name>`, flushes `index.json`, and then removes `src`.
    pub fn publish_file(
        &mut self,
        draft: ReplayDraft,
        src: &Path,
        now_unix_secs: i64,
    ) -> Result<(ReplayEntry, Vec<ReplayEntry>), ReplayIndexError> {
        if self.entries.contains_key(&draft.match_id) {
            return Err(ReplayIndexError::DuplicateMatch(draft.match_id));
        }
        let file = generate_replay_filename()?;
        let tmp_path = self.dir.join(format!("{file}{TEMP_FILE_SUFFIX}"));
        let dst_path = self.dir.join(&file);

        let copy_result = copy_and_hash_to_file(src, &tmp_path).and_then(|(bytes, sha256)| {
            fs::rename(&tmp_path, &dst_path)?;
            Ok((bytes, sha256))
        });
        let (bytes, sha256) = match copy_result {
            Ok(pair) => pair,
            Err(err) => {
                remove_if_exists_best_effort(&tmp_path);
                return Err(ReplayIndexError::Io(err));
            }
        };

        let result = self.commit_published(draft, file, bytes, sha256, now_unix_secs)?;
        remove_if_exists(src)?;
        Ok(result)
    }

    fn commit_published(
        &mut self,
        draft: ReplayDraft,
        file: String,
        bytes: u64,
        sha256: String,
        now_unix_secs: i64,
    ) -> Result<(ReplayEntry, Vec<ReplayEntry>), ReplayIndexError> {
        let entry = ReplayEntry {
            match_id: draft.match_id,
            file,
            bytes,
            sha256,
            category: draft.category,
            map: draft.map,
            mode: draft.mode,
            instance: draft.instance,
            free_for_all: draft.free_for_all,
            start_unix_secs: draft.start_unix_secs,
            end_unix_secs: draft.end_unix_secs,
            duration_secs: draft.duration_secs,
            winner: draft.winner,
            players: draft.players,
            code: None,
            code_by: None,
            code_at_unix_secs: None,
            pinned_by: Vec::new(),
            imported_by: Vec::new(),
            pin_expires: BTreeMap::new(),
            protected: draft.protected,
        };
        let returned = entry.clone();
        self.entries.insert(entry.match_id, entry);
        self.expire_pins_locked(now_unix_secs);
        let dropped = self.prune_locked();
        self.dirty = true;
        self.flush()?;
        Ok((returned, dropped))
    }

    /// Re-verifies every cataloged file's existence, size, and SHA-256 digest.
    /// Corrupted items are moved to `quarantine/` and removed from the catalog
    /// with no dangling index references.
    pub fn verify_and_quarantine(&mut self) -> Result<Vec<QuarantineRecord>, ReplayIndexError> {
        let ids: Vec<MatchId> = self.entries.keys().copied().collect();
        let mut quarantined = Vec::new();

        for id in ids {
            let Some(entry) = self.entries.get(&id).cloned() else {
                continue;
            };
            let Some(reason) = verify_entry_file(&self.dir, &entry)? else {
                continue;
            };
            let quarantined_file = if reason == QuarantineReason::MissingFile {
                None
            } else {
                quarantine_existing_file(&self.dir, &entry.file)?
            };
            self.entries.remove(&id);
            if let Some(ref code) = entry.code {
                self.codes.remove(&code_key(code));
            }
            quarantined.push(QuarantineRecord {
                match_id: Some(id),
                original_file: entry.file,
                quarantined_file,
                reason,
            });
            self.dirty = true;
        }

        if !quarantined.is_empty() {
            self.flush()?;
        }
        Ok(quarantined)
    }

    /// Atomically writes `index.json` when dirty, then deletes evicted files.
    pub fn flush(&mut self) -> Result<(), ReplayIndexError> {
        if !self.dirty {
            return Ok(());
        }
        let persisted = PersistedIndex {
            schema_version: INDEX_SCHEMA_VERSION,
            replays: self.sorted_entries(),
        };
        let raw = serde_json::to_vec_pretty(&persisted)?;
        let index_path = self.dir.join(INDEX_FILE_NAME);
        let tmp_path = self
            .dir
            .join(format!("{INDEX_FILE_NAME}{TEMP_FILE_SUFFIX}"));

        let write_result = (|| -> io::Result<()> {
            let mut out = File::create(&tmp_path)?;
            out.write_all(&raw)?;
            out.sync_all()?;
            drop(out);
            fs::rename(&tmp_path, &index_path)
        })();
        if let Err(err) = write_result {
            remove_if_exists_best_effort(&tmp_path);
            return Err(ReplayIndexError::Io(err));
        }

        self.dirty = false;
        let to_remove = std::mem::take(&mut self.pending_remove);
        for name in to_remove {
            remove_if_exists(&self.dir.join(&name))?;
        }
        Ok(())
    }

    /// Returns an account's newest `per_player` non-training matches and all
    /// replays pinned by that account, newest first.
    pub fn recent(&mut self, account: u64, now_unix_secs: i64) -> Vec<ReplayEntry> {
        if self.expire_pins_locked(now_unix_secs) {
            self.prune_locked();
            self.dirty = true;
        }
        let mut out = Vec::new();
        let mut non_training_count = 0usize;
        for entry in self.sorted_entries() {
            let played = !entry.is_training() && entry.has_player(account);
            if (played && non_training_count < self.policy.per_player)
                || entry.is_pinned_by(account)
            {
                out.push(entry);
            }
            if played {
                non_training_count += 1;
            }
        }
        out
    }

    /// Returns replays imported by `account` via link code, newest code first.
    pub fn imports_of(&self, account: u64) -> Vec<ReplayEntry> {
        let mut out: Vec<ReplayEntry> = self
            .entries
            .values()
            .filter(|e| e.code.is_some() && e.is_imported_by(account))
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            b.code_at_unix_secs
                .unwrap_or(0)
                .cmp(&a.code_at_unix_secs.unwrap_or(0))
                .then_with(|| a.file.cmp(&b.file))
        });
        out
    }

    /// Records that `account` imported `match_id` via link code.
    pub fn record_import(
        &mut self,
        match_id: MatchId,
        account: u64,
    ) -> Result<ReplayEntry, ReplayIndexError> {
        let entry = self
            .entries
            .get_mut(&match_id)
            .ok_or(ReplayIndexError::NotFound(match_id))?;
        if !entry.has_player(account) && !entry.is_imported_by(account) {
            entry.imported_by.push(account);
            self.dirty = true;
        }
        Ok(entry.clone())
    }

    /// Pins `match_id` for `account`, respecting per-account pin count and half
    /// the byte cap for pinned entries.
    pub fn pin(
        &mut self,
        match_id: MatchId,
        account: u64,
        now_unix_secs: i64,
    ) -> Result<ReplayEntry, ReplayIndexError> {
        if self.expire_pins_locked(now_unix_secs) {
            self.prune_locked();
            self.dirty = true;
        }
        let Some(target) = self.entries.get(&match_id) else {
            return Err(ReplayIndexError::NotFound(match_id));
        };
        if target.is_pinned_by(account) {
            return Ok(target.clone());
        }
        if !target.has_player(account) && !target.is_imported_by(account) {
            return Err(ReplayIndexError::NotAuthorized(account));
        }

        let mut account_pins = 0usize;
        let mut pinned_bytes = 0u64;
        for other in self.entries.values() {
            if other.is_pinned_by(account) {
                account_pins += 1;
            }
            if !other.pinned_by.is_empty() {
                pinned_bytes = pinned_bytes.saturating_add(other.bytes);
            }
        }
        let adds_pinned_bytes = target.pinned_by.is_empty();
        if account_pins >= self.policy.max_pins_per_account
            || (adds_pinned_bytes
                && pinned_bytes.saturating_add(target.bytes) > self.policy.max_bytes / 2)
        {
            return Err(ReplayIndexError::PinLimit(account));
        }

        let entry = self
            .entries
            .get_mut(&match_id)
            .ok_or(ReplayIndexError::NotFound(match_id))?;
        entry.pinned_by.push(account);
        entry.pin_expires.insert(
            account,
            now_unix_secs.saturating_add(self.policy.pin_lifetime_secs),
        );
        self.dirty = true;
        Ok(entry.clone())
    }

    /// Removes `account`'s pin from `match_id` and re-evaluates retention rules.
    pub fn unpin(&mut self, match_id: MatchId, account: u64) -> Result<(), ReplayIndexError> {
        let entry = self
            .entries
            .get_mut(&match_id)
            .ok_or(ReplayIndexError::NotFound(match_id))?;
        if !entry.is_pinned_by(account) {
            return Ok(());
        }
        entry.pinned_by.retain(|&a| a != account);
        entry.pin_expires.remove(&account);
        self.prune_locked();
        self.dirty = true;
        Ok(())
    }

    /// Sets the explicit `protected` flag on `match_id` and re-evaluates retention rules.
    pub fn set_protected(
        &mut self,
        match_id: MatchId,
        protected: bool,
    ) -> Result<ReplayEntry, ReplayIndexError> {
        let entry = self
            .entries
            .get_mut(&match_id)
            .ok_or(ReplayIndexError::NotFound(match_id))?;
        if entry.protected != protected {
            entry.protected = protected;
            self.dirty = true;
            if !protected {
                self.prune_locked();
            }
        }
        self.entries
            .get(&match_id)
            .cloned()
            .ok_or(ReplayIndexError::NotFound(match_id))
    }

    /// Returns all cataloged entries sorted newest first.
    pub fn all(&self) -> Vec<ReplayEntry> {
        self.sorted_entries()
    }

    /// Looks up a single cataloged entry by match ID.
    pub fn get(&self, match_id: MatchId) -> Option<ReplayEntry> {
        self.entries.get(&match_id).cloned()
    }

    /// Returns `(entry_count, total_bytes)` currently retained in the catalog.
    pub fn usage(&self) -> (usize, u64) {
        let mut total = 0u64;
        for entry in self.entries.values() {
            total = total.saturating_add(entry.bytes);
        }
        (self.entries.len(), total)
    }

    /// Deterministic retention pass mirroring OpenWatch `pruneLocked`:
    /// - Protected and pinned entries survive both per-player count and byte-cap limits.
    /// - Each non-bot account keeps its newest `per_player` matches and training sessions.
    /// - Over `max_bytes`, oldest unprotected training sessions are evicted before
    ///   oldest unprotected matches.
    fn prune_locked(&mut self) -> Vec<ReplayEntry> {
        let sorted = self.sorted_entries();
        let mut keep = BTreeSet::new();
        let mut match_counts: BTreeMap<u64, usize> = BTreeMap::new();
        let mut training_counts: BTreeMap<u64, usize> = BTreeMap::new();

        for entry in &sorted {
            if entry.is_protected() {
                keep.insert(entry.match_id);
            }
            let counts = if entry.is_training() {
                &mut training_counts
            } else {
                &mut match_counts
            };
            for player in &entry.players {
                if player.bot || player.account == 0 {
                    continue;
                }
                let count = counts.entry(player.account).or_insert(0);
                if *count < self.policy.per_player {
                    keep.insert(entry.match_id);
                }
                *count += 1;
            }
        }

        let mut total_bytes = 0u64;
        for entry in &sorted {
            if keep.contains(&entry.match_id) {
                total_bytes = total_bytes.saturating_add(entry.bytes);
            }
        }

        for evict_training in [true, false] {
            for entry in sorted.iter().rev() {
                if total_bytes <= self.policy.max_bytes {
                    break;
                }
                if entry.is_training() == evict_training
                    && keep.contains(&entry.match_id)
                    && !entry.is_protected()
                {
                    keep.remove(&entry.match_id);
                    total_bytes = total_bytes.saturating_sub(entry.bytes);
                }
            }
        }

        let mut dropped = Vec::new();
        for entry in sorted {
            if keep.contains(&entry.match_id) {
                continue;
            }
            self.entries.remove(&entry.match_id);
            if let Some(ref code) = entry.code {
                self.codes.remove(&code_key(code));
            }
            self.pending_remove.push(entry.file.clone());
            dropped.push(entry);
        }
        dropped
    }

    fn expire_pins_locked(&mut self, now_unix_secs: i64) -> bool {
        let mut changed = false;
        for entry in self.entries.values_mut() {
            let expired: Vec<u64> = entry
                .pinned_by
                .iter()
                .copied()
                .filter(|account| {
                    entry
                        .pin_expires
                        .get(account)
                        .is_some_and(|&deadline| deadline < now_unix_secs)
                })
                .collect();
            for account in expired {
                entry.pinned_by.retain(|&a| a != account);
                entry.pin_expires.remove(&account);
                changed = true;
            }
        }
        changed
    }

    fn sorted_entries(&self) -> Vec<ReplayEntry> {
        let mut all: Vec<ReplayEntry> = self.entries.values().cloned().collect();
        all.sort_by(|a, b| {
            b.end_unix_secs
                .cmp(&a.end_unix_secs)
                .then_with(|| a.file.cmp(&b.file))
        });
        all
    }
}

fn code_key(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

fn generate_replay_filename() -> Result<String, ReplayIndexError> {
    let mut token = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut token).map_err(|err| ReplayIndexError::Random(err.to_string()))?;
    let mut name = String::with_capacity(TOKEN_BYTES * 2 + REPLAY_FILE_SUFFIX.len());
    for byte in token {
        name.push(nibble_to_hex(byte >> 4));
        name.push(nibble_to_hex(byte & 0x0f));
    }
    name.push_str(REPLAY_FILE_SUFFIX);
    Ok(name)
}

fn is_valid_replay_filename(name: &str) -> bool {
    let Some(token) = name.strip_suffix(REPLAY_FILE_SUFFIX) else {
        return false;
    };
    token.len() == TOKEN_BYTES * 2 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

fn nibble_to_hex(n: u8) -> char {
    match n {
        0..=9 => (b'0' + n) as char,
        10..=15 => (b'a' + (n - 10)) as char,
        _ => '0',
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    bytes_to_hex(&digest)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(nibble_to_hex(b >> 4));
        out.push(nibble_to_hex(b & 0x0f));
    }
    out
}

fn copy_and_hash_to_file(src: &Path, dst: &Path) -> io::Result<(u64, String)> {
    let mut input = File::open(src)?;
    let mut output = File::create(dst)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total = 0u64;
    loop {
        let read = input.read(&mut buf)?;
        if read == 0 {
            break;
        }
        let chunk = &buf[..read];
        output.write_all(chunk)?;
        hasher.update(chunk);
        total = total.saturating_add(read as u64);
    }
    output.sync_all()?;
    Ok((total, bytes_to_hex(&hasher.finalize())))
}

fn verify_entry_file(dir: &Path, entry: &ReplayEntry) -> io::Result<Option<QuarantineReason>> {
    let path = dir.join(&entry.file);
    let metadata = match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(Some(QuarantineReason::MissingFile)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(Some(QuarantineReason::MissingFile));
        }
        Err(err) => return Err(err),
    };
    if metadata.len() != entry.bytes {
        return Ok(Some(QuarantineReason::SizeMismatch));
    }
    let mut file = File::open(&path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    let actual_hex = bytes_to_hex(&hasher.finalize());
    if !actual_hex.eq_ignore_ascii_case(&entry.sha256) {
        return Ok(Some(QuarantineReason::ChecksumMismatch));
    }
    Ok(None)
}

fn quarantine_existing_file(dir: &Path, file_name: &str) -> io::Result<Option<String>> {
    let src = dir.join(file_name);
    if !src.exists() {
        return Ok(None);
    }
    let qdir = dir.join(QUARANTINE_DIR_NAME);
    fs::create_dir_all(&qdir)?;
    let mut candidate_name = file_name.to_owned();
    let mut dst = qdir.join(&candidate_name);
    let mut suffix = 1u32;
    while dst.exists() {
        candidate_name = format!("{file_name}.{suffix}");
        dst = qdir.join(&candidate_name);
        suffix += 1;
    }
    match fs::rename(&src, &dst) {
        Ok(()) => Ok(Some(candidate_name)),
        Err(_) => {
            fs::copy(&src, &dst)?;
            fs::remove_file(&src)?;
            Ok(Some(candidate_name))
        }
    }
}

fn remove_if_exists(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_if_exists_best_effort(path: &Path) {
    if let Err(err) = remove_if_exists(path) {
        orpheus_core::log_warn!(
            "replay_index",
            "cleanup failed for {}: {err}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_draft(
        id: u64,
        end_unix_secs: i64,
        category: ReplayCategory,
        account: u64,
    ) -> ReplayDraft {
        ReplayDraft {
            match_id: MatchId([0, id]),
            category,
            map: 100,
            mode: 200,
            instance: 1,
            free_for_all: false,
            start_unix_secs: end_unix_secs - 600,
            end_unix_secs,
            duration_secs: 600.0,
            winner: 1,
            players: vec![ReplayPlayer {
                account,
                name: format!("player-{account}"),
                team: 1,
                hero: 1,
                bot: false,
            }],
            protected: false,
        }
    }

    #[test]
    fn restart_recovery_ignores_incomplete_and_unindexed_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut catalog = ReplayCatalog::open(dir, RetentionPolicy::default(), 1_000).unwrap();
        let (stored, dropped) = catalog
            .publish_bytes(
                sample_draft(1, 1_000, ReplayCategory::Match, 42),
                b"prp-valid-payload-1",
                1_000,
            )
            .unwrap();
        assert!(dropped.is_empty());

        // Simulate an uncommitted temp file and an unindexed orphan .prp file.
        let tmp_artifact = dir.join("00000000000000000000000000000001.prp.tmp");
        let orphan_artifact = dir.join("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.prp");
        fs::write(&tmp_artifact, b"partial-write").unwrap();
        fs::write(&orphan_artifact, b"uncommitted-reel").unwrap();
        drop(catalog);

        let reopened = ReplayCatalog::open(dir, RetentionPolicy::default(), 1_010).unwrap();
        let report = reopened.last_recovery();
        assert_eq!(report.loaded, 1);
        assert_eq!(report.removed_temp_files.len(), 1);
        assert_eq!(report.removed_orphan_files.len(), 1);
        assert!(report.quarantined.is_empty());
        assert!(!tmp_artifact.exists());
        assert!(!orphan_artifact.exists());
        assert_eq!(reopened.all().len(), 1);
        assert_eq!(reopened.get(stored.match_id).unwrap().sha256, stored.sha256);
    }

    #[test]
    fn deterministic_pruning_preserves_pinned_and_protected_entries() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = RetentionPolicy {
            per_player: 10,
            max_bytes: 30,
            max_pins_per_account: 5,
            pin_lifetime_secs: 3_600,
        };
        let mut catalog = ReplayCatalog::open(tmp.path(), policy, 1_000).unwrap();

        // 10-byte entries: oldest training (id=1), pinned match (id=2),
        // protected match (id=3), newest match (id=4), newest match (id=5).
        let (e1, _) = catalog
            .publish_bytes(
                sample_draft(1, 100, ReplayCategory::Training, 7),
                b"0123456789",
                1_000,
            )
            .unwrap();
        let (e2, _) = catalog
            .publish_bytes(
                sample_draft(2, 200, ReplayCategory::Match, 7),
                b"0123456789",
                1_000,
            )
            .unwrap();
        catalog.pin(e2.match_id, 7, 1_000).unwrap();

        let mut d3 = sample_draft(3, 300, ReplayCategory::Match, 7);
        d3.protected = true;
        let (e3, _) = catalog.publish_bytes(d3, b"0123456789", 1_000).unwrap();

        // Adding 4th entry (40 bytes total > 30) evicts oldest unprotected training (e1).
        let (e4, dropped_after_4) = catalog
            .publish_bytes(
                sample_draft(4, 400, ReplayCategory::Match, 7),
                b"0123456789",
                1_000,
            )
            .unwrap();
        assert_eq!(dropped_after_4.len(), 1);
        assert_eq!(dropped_after_4[0].match_id, e1.match_id);
        assert!(!catalog.entry_path(&e1).exists());

        // Adding 5th entry (40 bytes total > 30) skips pinned (e2) and protected (e3),
        // evicting the oldest unprotected match (e4).
        let (e5, dropped_after_5) = catalog
            .publish_bytes(
                sample_draft(5, 500, ReplayCategory::Match, 7),
                b"0123456789",
                1_000,
            )
            .unwrap();
        assert_eq!(dropped_after_5.len(), 1);
        assert_eq!(dropped_after_5[0].match_id, e4.match_id);

        let retained_ids: Vec<MatchId> = catalog.all().into_iter().map(|e| e.match_id).collect();
        assert_eq!(retained_ids, vec![e5.match_id, e3.match_id, e2.match_id]);
        assert_eq!(catalog.usage(), (3, 30));
    }

    #[test]
    fn corrupted_entries_are_quarantined_with_no_dangling_index() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();

        let mut catalog = ReplayCatalog::open(dir, RetentionPolicy::default(), 1_000).unwrap();
        let (good, _) = catalog
            .publish_bytes(
                sample_draft(1, 100, ReplayCategory::Match, 9),
                b"good-replay-bytes",
                1_000,
            )
            .unwrap();
        let (bad_crc, _) = catalog
            .publish_bytes(
                sample_draft(2, 200, ReplayCategory::Match, 9),
                b"bad-replay-bytes!",
                1_000,
            )
            .unwrap();
        let (bad_size, _) = catalog
            .publish_bytes(
                sample_draft(3, 300, ReplayCategory::Match, 9),
                b"size-replay-bytes",
                1_000,
            )
            .unwrap();
        drop(catalog);

        // Flip one byte in bad_crc (same size, wrong SHA-256) and truncate bad_size.
        fs::write(dir.join(&bad_crc.file), b"Xad-replay-bytes!").unwrap();
        fs::write(dir.join(&bad_size.file), b"short").unwrap();

        let reopened = ReplayCatalog::open(dir, RetentionPolicy::default(), 1_100).unwrap();
        let report = reopened.last_recovery();
        assert_eq!(report.loaded, 1);
        assert_eq!(report.quarantined.len(), 2);

        let reasons: BTreeSet<String> = report
            .quarantined
            .iter()
            .map(|q| format!("{:?}", q.reason))
            .collect();
        assert!(reasons.contains("ChecksumMismatch"));
        assert!(reasons.contains("SizeMismatch"));

        // Neither corrupted item remains in the index or original folder.
        assert!(reopened.get(good.match_id).is_some());
        assert!(reopened.get(bad_crc.match_id).is_none());
        assert!(reopened.get(bad_size.match_id).is_none());
        assert!(!dir.join(&bad_crc.file).exists());
        assert!(!dir.join(&bad_size.file).exists());

        // Both corrupted files are preserved inside quarantine/.
        for record in &report.quarantined {
            let qname = record.quarantined_file.as_ref().unwrap();
            assert!(dir.join(QUARANTINE_DIR_NAME).join(qname).exists());
        }

        // Re-reading index.json confirms zero dangling entries on disk.
        let raw_index = fs::read(dir.join(INDEX_FILE_NAME)).unwrap();
        let persisted: PersistedIndex = serde_json::from_slice(&raw_index).unwrap();
        assert_eq!(persisted.replays.len(), 1);
        assert_eq!(persisted.replays[0].match_id, good.match_id);
    }

    #[test]
    fn corrupt_index_is_quarantined_and_catalog_recovers_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::write(dir.join(INDEX_FILE_NAME), b"{not valid json").unwrap();

        let catalog = ReplayCatalog::open(dir, RetentionPolicy::default(), 1_000).unwrap();
        let report = catalog.last_recovery();
        assert_eq!(report.loaded, 0);
        assert_eq!(report.quarantined.len(), 1);
        assert_eq!(report.quarantined[0].reason, QuarantineReason::CorruptIndex);
        let qname = report.quarantined[0].quarantined_file.as_ref().unwrap();
        assert!(dir.join(QUARANTINE_DIR_NAME).join(qname).exists());
        assert!(dir.join(INDEX_FILE_NAME).exists());
    }

    #[test]
    fn recent_and_imports_of_follow_retention_contract() {
        let tmp = tempfile::tempdir().unwrap();
        let policy = RetentionPolicy {
            per_player: 1,
            max_bytes: 1_024,
            max_pins_per_account: 2,
            pin_lifetime_secs: 600,
        };
        let mut catalog = ReplayCatalog::open(tmp.path(), policy, 1_000).unwrap();
        let (older, _) = catalog
            .publish_bytes(
                sample_draft(1, 100, ReplayCategory::Match, 11),
                b"older",
                1_000,
            )
            .unwrap();
        let (newer, _) = catalog
            .publish_bytes(
                sample_draft(2, 200, ReplayCategory::Match, 11),
                b"newer",
                1_000,
            )
            .unwrap();
        assert!(catalog.get(older.match_id).is_none());
        assert!(catalog.get(newer.match_id).is_some());

        let recent = catalog.recent(11, 1_000);
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].match_id, newer.match_id);

        // No code assigned => imports_of stays empty even if recorded.
        catalog.record_import(newer.match_id, 99).unwrap();
        assert!(catalog.imports_of(99).is_empty());
    }
}
