//! Runtime test and experiment switches backed by a copy-on-write immutable map.
//!
//! Validation rules and semantics follow OpenWatch `internal/switches/switches.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`): all registered switches start unset (`""`),
//! unknown names and invalid values (non-UTF-8, control characters, or exceeding
//! [`MAX_SWITCH_VALUE_BYTES`] after trimming) are rejected without mutation, and
//! setting a switch to `""` (or whitespace only) clears it back to its default.
//!
//! # Concurrency design (`#![forbid(unsafe_code)]`, zero new dependencies)
//!
//! OpenWatch uses `sync.Mutex` for writers and `atomic.Pointer[map[string]string]`
//! for lock-free reads. Because this workspace enforces `#![forbid(unsafe_code)]`
//! and does not depend on `arc-swap`, [`SwitchSet`] uses a copy-on-write
//! `Arc<BTreeMap<String, String>>` snapshot behind a `RwLock`:
//! - Writers serialize on a dedicated `Mutex<()>`, clone and mutate the map
//!   outside the `RwLock`, then swap the `Arc` pointer under a brief write lock
//!   and bump a monotonic `AtomicU64` generation (`Ordering::Release`).
//! - Readers never hold a lock across inspection: [`SwitchSet::generation`] is
//!   strictly lock-free (`Ordering::Acquire`), and [`SwitchSet::snapshot`] /
//!   [`SwitchSet::lookup`] only take a shared read lock long enough to clone the
//!   immutable `Arc` handle.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::{Deserialize, Serialize};

/// Longest value a switch accepts, in UTF-8 bytes after trimming whitespace.
pub const MAX_SWITCH_VALUE_BYTES: usize = 4096;

/// Allowlisted metadata describing a registered runtime switch.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SwitchDescriptor {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_value: String,
}

impl SwitchDescriptor {
    /// Creates a descriptor with a name, description, and default value.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        default_value: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            default_value: default_value.into(),
        }
    }
}

/// Snapshot entry returned by [`SwitchSet::list`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SwitchEntry {
    pub name: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub default_value: String,
}

/// Error returned when a switch mutation is refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SwitchError {
    /// The switch name is not registered in this [`SwitchSet`].
    Unknown(String),
    /// The value exceeded [`MAX_SWITCH_VALUE_BYTES`], was not valid UTF-8, or
    /// contained a Unicode control character.
    InvalidValue { name: String, reason: String },
}

impl fmt::Display for SwitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "switches: no such switch: {name:?}"),
            Self::InvalidValue { name, reason } => {
                write!(f, "switches: the value of {name} is refused: {reason}")
            }
        }
    }
}

impl Error for SwitchError {}

/// Thread-safe allowlist of runtime test switches and their active values.
pub struct SwitchSet {
    descriptors: BTreeMap<String, SwitchDescriptor>,
    /// Serializes copy-on-write mutations so concurrent writers never drop updates.
    write_mu: Mutex<()>,
    /// Immutable value map swapped whole on every accepted mutation.
    values: RwLock<Arc<BTreeMap<String, String>>>,
    /// Monotonic counter incremented after each accepted mutation that changes state.
    generation: AtomicU64,
}

impl SwitchSet {
    /// Creates a switch set with the given allowlisted names, all initially unset.
    pub fn new(names: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let unique: BTreeSet<String> = names.into_iter().map(Into::into).collect();
        let descriptors = unique
            .into_iter()
            .map(|name| {
                let desc = SwitchDescriptor {
                    name: name.clone(),
                    description: String::new(),
                    default_value: String::new(),
                };
                (name, desc)
            })
            .collect();
        Self {
            descriptors,
            write_mu: Mutex::new(()),
            values: RwLock::new(Arc::new(BTreeMap::new())),
            generation: AtomicU64::new(0),
        }
    }

    /// Creates a switch set from allowlisted [`SwitchDescriptor`] definitions,
    /// all initially unset.
    pub fn with_descriptors(descriptors: impl IntoIterator<Item = SwitchDescriptor>) -> Self {
        let mut map = BTreeMap::new();
        for desc in descriptors {
            map.insert(desc.name.clone(), desc);
        }
        Self {
            descriptors: map,
            write_mu: Mutex::new(()),
            values: RwLock::new(Arc::new(BTreeMap::new())),
            generation: AtomicU64::new(0),
        }
    }

    /// Returns `true` if `name` is registered in this set's allowlist.
    pub fn is_registered(&self, name: &str) -> bool {
        self.descriptors.contains_key(name)
    }

    /// Returns the registered descriptor metadata for `name`, if allowlisted.
    pub fn descriptor(&self, name: &str) -> Option<&SwitchDescriptor> {
        self.descriptors.get(name)
    }

    /// Lock-free monotonic generation counter bumped on every effective write.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Returns a cheap `Arc` clone of the current immutable value snapshot.
    pub fn snapshot(&self) -> Arc<BTreeMap<String, String>> {
        Arc::clone(&self.values.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// Returns the value of `name`, or `""` if it is unset or unknown.
    pub fn lookup(&self, name: &str) -> String {
        let snap = self.snapshot();
        snap.get(name).cloned().unwrap_or_default()
    }

    /// Returns the active value of `name`, or `None` if it is unset or unknown.
    pub fn get(&self, name: &str) -> Option<String> {
        let snap = self.snapshot();
        snap.get(name).cloned()
    }

    /// Sets `name` to `value` after trimming whitespace. Passing `""` (or
    /// whitespace only) clears the switch back to its default.
    ///
    /// Unknown names, values exceeding [`MAX_SWITCH_VALUE_BYTES`] after trimming,
    /// and values containing control characters are rejected without mutating state.
    pub fn set(&self, name: &str, value: &str) -> Result<(), SwitchError> {
        self.set_bytes(name, value.as_bytes())
    }

    /// Validates raw bytes as UTF-8 and applies the same rules as [`SwitchSet::set`].
    pub fn set_bytes(&self, name: &str, raw: &[u8]) -> Result<(), SwitchError> {
        if !self.descriptors.contains_key(name) {
            return Err(SwitchError::Unknown(name.to_owned()));
        }
        let text = std::str::from_utf8(raw).map_err(|_| SwitchError::InvalidValue {
            name: name.to_owned(),
            reason: "value is not valid UTF-8".to_owned(),
        })?;
        let trimmed = text.trim();
        if trimmed.len() > MAX_SWITCH_VALUE_BYTES {
            return Err(SwitchError::InvalidValue {
                name: name.to_owned(),
                reason: format!(
                    "takes at most {MAX_SWITCH_VALUE_BYTES} bytes, not {}",
                    trimmed.len()
                ),
            });
        }
        if trimmed.chars().any(char::is_control) {
            return Err(SwitchError::InvalidValue {
                name: name.to_owned(),
                reason: "value holds a control character".to_owned(),
            });
        }

        let _writer = self.write_mu.lock().unwrap_or_else(|e| e.into_inner());
        let current = self.snapshot();
        let mut next = (*current).clone();
        let changed = if trimmed.is_empty() {
            next.remove(name).is_some()
        } else {
            next.insert(name.to_owned(), trimmed.to_owned()).as_deref() != Some(trimmed)
        };
        if !changed {
            return Ok(());
        }
        let new_snapshot = Arc::new(next);
        {
            let mut slot = self.values.write().unwrap_or_else(|e| e.into_inner());
            *slot = new_snapshot;
        }
        self.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Returns every registered switch with its current value (`""` when unset),
    /// sorted lexicographically by name.
    pub fn list(&self) -> Vec<SwitchEntry> {
        let values = self.snapshot();
        self.descriptors
            .values()
            .map(|desc| SwitchEntry {
                name: desc.name.clone(),
                value: values.get(&desc.name).cloned().unwrap_or_default(),
                description: desc.description.clone(),
                default_value: desc.default_value.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn rejects_unknown_name_without_mutation() {
        let set = SwitchSet::new(["alpha"]);
        set.set("alpha", "1").expect("set alpha");
        let gen_before = set.generation();

        let err = set.set("beta", "2").expect_err("unknown must fail");
        assert_eq!(err, SwitchError::Unknown("beta".to_owned()));
        assert_eq!(set.generation(), gen_before);
        assert_eq!(set.lookup("alpha"), "1");
        assert_eq!(set.lookup("beta"), "");
    }

    #[test]
    fn rejects_invalid_utf8_without_mutation() {
        let set = SwitchSet::new(["alpha"]);
        set.set("alpha", "kept").expect("set alpha");
        let gen_before = set.generation();

        let err = set
            .set_bytes("alpha", &[0xff, 0xfe, 0x80])
            .expect_err("invalid utf8 must fail");
        assert!(matches!(err, SwitchError::InvalidValue { .. }));
        assert_eq!(set.generation(), gen_before);
        assert_eq!(set.lookup("alpha"), "kept");
    }

    #[test]
    fn rejects_control_characters_without_mutation() {
        let set = SwitchSet::new(["alpha"]);
        set.set("alpha", "kept").expect("set alpha");
        let gen_before = set.generation();

        for bad in ["a\0b", "a\nb", "a\tb", "a\x1bb", "a\x7fb", "a\u{0085}b"] {
            let err = set.set("alpha", bad).expect_err("control char must fail");
            assert!(matches!(err, SwitchError::InvalidValue { .. }), "{bad:?}");
        }
        assert_eq!(set.generation(), gen_before);
        assert_eq!(set.lookup("alpha"), "kept");
    }

    #[test]
    fn enforces_max_value_bytes_after_trimming() {
        let set = SwitchSet::new(["alpha"]);
        let exact = "x".repeat(MAX_SWITCH_VALUE_BYTES);
        let padded = format!("  {exact}  ");
        set.set("alpha", &padded)
            .expect("exact max after trim succeeds");
        assert_eq!(set.lookup("alpha").len(), MAX_SWITCH_VALUE_BYTES);
        let gen_before = set.generation();

        let too_long = "x".repeat(MAX_SWITCH_VALUE_BYTES + 1);
        let err = set.set("alpha", &too_long).expect_err("4097 bytes fails");
        assert!(matches!(err, SwitchError::InvalidValue { .. }));
        assert_eq!(set.generation(), gen_before);
        assert_eq!(set.lookup("alpha").len(), MAX_SWITCH_VALUE_BYTES);
    }

    #[test]
    fn empty_or_whitespace_value_resets_to_default() {
        let set =
            SwitchSet::with_descriptors([SwitchDescriptor::new("mode", "test mode", "default")]);
        assert_eq!(set.lookup("mode"), "");
        assert_eq!(set.get("mode"), None);

        set.set("mode", "  custom  ").expect("set custom");
        assert_eq!(set.lookup("mode"), "custom");
        assert_eq!(set.get("mode").as_deref(), Some("custom"));
        let g1 = set.generation();

        // Idempotent set does not bump generation.
        set.set("mode", "custom").expect("noop set");
        assert_eq!(set.generation(), g1);

        // Whitespace-only clears back to default.
        set.set("mode", " \t\n ").expect("clear switch");
        assert_eq!(set.lookup("mode"), "");
        assert_eq!(set.get("mode"), None);
        assert_eq!(set.generation(), g1 + 1);
    }

    #[test]
    fn list_returns_sorted_registered_switches() {
        let set = SwitchSet::with_descriptors([
            SwitchDescriptor::new("zeta", "last", "0"),
            SwitchDescriptor::new("alpha", "first", "off"),
            SwitchDescriptor::new("middle", "mid", ""),
        ]);
        set.set("zeta", "on").expect("set zeta");
        let entries = set.list();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "middle", "zeta"]);
        assert_eq!(entries[0].value, "");
        assert_eq!(entries[0].description, "first");
        assert_eq!(entries[0].default_value, "off");
        assert_eq!(entries[1].value, "");
        assert_eq!(entries[2].value, "on");
    }

    #[test]
    fn concurrent_reads_see_atomic_whole_map_updates() {
        let set = Arc::new(SwitchSet::new(["k1", "k2"]));
        let writers = Arc::clone(&set);
        let writer = thread::spawn(move || {
            for i in 0..200_u32 {
                let v = i.to_string();
                writers.set("k1", &v).expect("set k1");
                writers.set("k2", &v).expect("set k2");
            }
        });

        let mut readers = Vec::new();
        for _ in 0..4 {
            let s = Arc::clone(&set);
            readers.push(thread::spawn(move || {
                let mut prev_gen = 0_u64;
                for _ in 0..400 {
                    let g = s.generation();
                    assert!(g >= prev_gen);
                    prev_gen = g;
                    let snap = s.snapshot();
                    if let Some(v1) = snap.get("k1") {
                        assert!(!v1.is_empty());
                    }
                    if let Some(v2) = snap.get("k2") {
                        assert!(!v2.is_empty());
                    }
                }
            }));
        }

        writer.join().expect("writer thread");
        for r in readers {
            r.join().expect("reader thread");
        }
        assert_eq!(set.lookup("k1"), "199");
        assert_eq!(set.lookup("k2"), "199");
    }
}
