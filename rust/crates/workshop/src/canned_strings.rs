//! Deterministic index lookup for built-in Workshop canned strings (`0x162`).
//!
//! Provenance: index lookup mirrors OpenWatch `Catalogue.Canned`
//! (`internal/game/workshop/catalogue.go`, `docs/WORKSHOP.md` §3n) and client
//! Custom String slot formatting (`internal/game/workshop/clienttext.go`,
//! `docs/WORKSHOP.md` §3j, `LicenseRef-OpenWatch-Snapshot-1.0`). Placeholder
//! substitution retains EURYDICE's UTF-8-safe [`MAX_STRING_BYTES`] truncation
//! via [`cut_to_bytes`].
//!
//! Zero canned strings are hardcoded here; callers load the derived table
//! (`data/workshop_canned_strings_162.json`) produced by `orpheus-assets`.

use serde::{Deserialize, Serialize};

use crate::values::{MAX_STRING_BYTES, cut_to_bytes};

/// Errors produced when resolving a built-in canned string index.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CannedStringError {
    /// The requested index is outside `0..len` (or does not fit in `usize`).
    #[error("canned string index {index} out of range (table length {len})")]
    OutOfRange { index: u64, len: usize },
}

/// Ordered table of built-in Workshop canned strings derived from `STU_A21A7043`
/// (`m_cannedStrings`, field `0x7169_E470`).
#[derive(Clone, Debug, Default, Deserialize, Serialize, Eq, PartialEq)]
pub struct CannedStrings {
    pub locale: String,
    pub strings: Vec<String>,
}

impl CannedStrings {
    /// Construct a canned string table from a locale tag and ordered entries.
    pub fn new(locale: impl Into<String>, strings: Vec<String>) -> Self {
        Self {
            locale: locale.into(),
            strings,
        }
    }

    /// Number of indexed slots in the table (including empty/missing slots).
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// Whether the table contains no entries.
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }

    /// Deterministically look up a canned string by `usize` index.
    ///
    /// Returns [`CannedStringError::OutOfRange`] instead of panicking or
    /// silently substituting a fallback when `index >= self.len()`.
    pub fn get(&self, index: usize) -> Result<&str, CannedStringError> {
        self.strings
            .get(index)
            .map(String::as_str)
            .ok_or(CannedStringError::OutOfRange {
                index: index as u64,
                len: self.strings.len(),
            })
    }

    /// Deterministically look up a canned string by `u64` index (as stored in
    /// the compact Workshop rule tree stream for value `0x519B`).
    pub fn get_u64(&self, index: u64) -> Result<&str, CannedStringError> {
        let idx = usize::try_from(index).map_err(|_| CannedStringError::OutOfRange {
            index,
            len: self.strings.len(),
        })?;
        self.get(idx)
    }

    /// Format the canned string at `index` with up to 3 Custom String inputs
    /// (`{0}`, `{1}`, `{2}`), applying EURYDICE's UTF-8-safe
    /// [`MAX_STRING_BYTES`] truncation after each step.
    pub fn format(&self, index: usize, args: &[&str]) -> Result<String, CannedStringError> {
        let mut out = self.get(index)?.to_owned();
        cut_to_bytes(&mut out, MAX_STRING_BYTES);
        for (arg_idx, value) in args.iter().take(3).enumerate() {
            let placeholder = format!("{{{arg_idx}}}");
            if out.contains(&placeholder) {
                out = out.replace(&placeholder, value);
                cut_to_bytes(&mut out, MAX_STRING_BYTES);
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canned_strings_lookup_returns_exact_index_and_preserves_empty_slots() {
        let table = CannedStrings::new(
            "enUS",
            vec!["FIRST".to_owned(), String::new(), "THIRD".to_owned()],
        );
        assert_eq!(table.len(), 3);
        assert!(!table.is_empty());
        assert_eq!(table.get(0), Ok("FIRST"));
        assert_eq!(table.get(1), Ok(""));
        assert_eq!(table.get_u64(2), Ok("THIRD"));
    }

    #[test]
    fn canned_strings_lookup_rejects_out_of_range_and_u64_overflow() {
        let table = CannedStrings::new("enUS", vec!["ONLY".to_owned()]);
        assert_eq!(
            table.get(1),
            Err(CannedStringError::OutOfRange { index: 1, len: 1 })
        );
        assert_eq!(
            table.get_u64(u64::MAX),
            Err(CannedStringError::OutOfRange {
                index: u64::MAX,
                len: 1
            })
        );
    }

    #[test]
    fn canned_strings_empty_table_rejects_zero_index() {
        let table = CannedStrings::default();
        assert!(table.is_empty());
        assert_eq!(
            table.get(0),
            Err(CannedStringError::OutOfRange { index: 0, len: 0 })
        );
    }

    #[test]
    fn canned_strings_format_substitutes_placeholders_and_truncates_utf8_safely() {
        let table = CannedStrings::new("enUS", vec!["{0} / {1} / {2} {3}".to_owned()]);
        let big = "é".repeat(MAX_STRING_BYTES);
        let formatted = table
            .format(0, &[big.as_str(), "B", "C", "IGNORED"])
            .expect("index 0 exists");
        assert!(formatted.len() <= MAX_STRING_BYTES);
        assert!(formatted.is_char_boundary(formatted.len()));
        assert!(formatted.starts_with('é'));

        let normal = table
            .format(0, &["ONE", "TWO", "THREE", "FOUR"])
            .expect("index 0 exists");
        assert_eq!(normal, "ONE / TWO / THREE {3}");
    }
}
