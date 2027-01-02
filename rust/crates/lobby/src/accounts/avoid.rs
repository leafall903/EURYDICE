//! Avoid-as-Teammate list (`22208`/`22209`/`20821`/`20822`), recent-met tracking,
//! and avoider threshold emission for the `avoid` letter (`0EB` index `0x6`).
//!
//! Design reference: OpenWatch Team (2026), `internal/accounts/avoid.go`,
//! `internal/content/avoid.go`, and `internal/lobby/handlers/avoid.go`
//! (commit `45b5c2ce`), LicenseRef-OpenWatch-Snapshot-1.0.

use orpheus_wire::jam_codec::{
    Fields,
    Value::{Array, Struct, Unsigned},
    id16,
};
use serde::{Deserialize, Serialize};

use super::account_id_for;
use crate::{
    lobby_social::{LOBBY, account_id_from_lo},
    lobby_transport::LobbyMessage,
};

/// Maximum simultaneous players one account may avoid (`20803` error `114`).
pub const MAX_AVOIDS: usize = 3;
/// Duration an avoid holds (and window for unique avoiders / recently met): 7 days.
pub const AVOID_DURATION_SECS: i64 = 7 * 24 * 60 * 60;
/// Unique avoiders within `AVOID_DURATION_SECS` that emit one `avoid` letter (`0EB` index `0x6`).
pub const AVOID_LETTER_COUNT: usize = 5;
/// Maximum recently met players retained per profile (oldest evicted first).
pub const MAX_MET: usize = 64;
/// Debounce window for refreshing a met timestamp (1 hour).
const MET_REFRESH_SECS: i64 = 60 * 60;

/// Client requests on `SOCIAL_OUT` (`0x75d3_2ae2`).
pub const REQ_AVOID_PLAYER: u32 = 22208;
pub const REQ_UNAVOID_PLAYER: u32 = 22209;
/// Server pushes on `LOBBY` (`0x1a98_79a4`).
pub const MSG_AVOIDED_LIST: u32 = 20821;
pub const MSG_AVOID_DONE: u32 = 20822;

/// `20803` (`partyError`) refusal codes for Avoid as Teammate.
pub const AVOID_ERR_FRIEND: u64 = 113;
pub const AVOID_ERR_FULL: u64 = 114;
pub const AVOID_ERR_CANNOT: u64 = 115;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AvoidEntry {
    pub name: String,
    pub until: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct AvoidState {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoids: Vec<AvoidEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub avoided_by: Vec<AvoidEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub met: Vec<AvoidEntry>,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub avoid_letter_at: i64,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddAvoidResult {
    Added,
    AlreadyAvoided,
    Full,
}

impl AvoidState {
    pub fn is_empty(&self) -> bool {
        self.avoids.is_empty()
            && self.avoided_by.is_empty()
            && self.met.is_empty()
            && self.avoid_letter_at == 0
    }

    pub fn active_avoids(&self, now_unix: i64) -> Vec<AvoidEntry> {
        self.avoids
            .iter()
            .filter(|a| a.until > now_unix)
            .cloned()
            .collect()
    }

    pub fn is_avoiding(&self, account_lo: u32, now_unix: i64) -> bool {
        self.avoids
            .iter()
            .any(|a| a.until > now_unix && account_id_for(&a.name) == account_lo)
    }

    pub fn add_avoid(&mut self, name: &str, now_unix: i64) -> AddAvoidResult {
        self.avoids.retain(|a| a.until > now_unix);
        if self
            .avoids
            .iter()
            .any(|a| a.name.eq_ignore_ascii_case(name))
        {
            return AddAvoidResult::AlreadyAvoided;
        }
        if self.avoids.len() >= MAX_AVOIDS {
            return AddAvoidResult::Full;
        }
        self.avoids.push(AvoidEntry {
            name: name.to_owned(),
            until: now_unix.saturating_add(AVOID_DURATION_SECS),
        });
        AddAvoidResult::Added
    }

    pub fn remove_avoid(&mut self, name: &str) -> bool {
        let before = self.avoids.len();
        self.avoids.retain(|a| !a.name.eq_ignore_ascii_case(name));
        self.avoids.len() < before
    }

    pub fn drop_ended_avoids(&mut self, now_unix: i64) -> bool {
        let before = self.avoids.len();
        self.avoids.retain(|a| a.until > now_unix);
        self.avoids.len() < before
    }

    pub fn avoiders(&self, now_unix: i64) -> Vec<AvoidEntry> {
        self.avoided_by
            .iter()
            .filter(|a| a.until > now_unix)
            .cloned()
            .collect()
    }

    /// Record that `name` avoided this account at `now_unix`.
    /// Returns `true` when this triggers the `avoid` letter: `name` is a new unique avoider
    /// within the 7-day window, at least `AVOID_LETTER_COUNT` (5) unique avoiders exist in
    /// the window, and no avoid letter was already emitted within the last 7 days.
    pub fn note_avoided_by(&mut self, name: &str, now_unix: i64) -> bool {
        self.avoided_by.retain(|a| a.until > now_unix);
        let until = now_unix.saturating_add(AVOID_DURATION_SECS);
        if let Some(existing) = self
            .avoided_by
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case(name))
        {
            existing.until = until;
            return false;
        }
        self.avoided_by.push(AvoidEntry {
            name: name.to_owned(),
            until,
        });
        if self.avoided_by.len() < AVOID_LETTER_COUNT
            || (self.avoid_letter_at != 0
                && now_unix < self.avoid_letter_at.saturating_add(AVOID_DURATION_SECS))
        {
            return false;
        }
        self.avoid_letter_at = now_unix;
        true
    }

    /// Record that this account met `name` in a match at `now_unix`.
    /// Returns `true` if the profile changed (debounced by 1 hour).
    pub fn note_met(&mut self, name: &str, now_unix: i64) -> bool {
        let until = now_unix.saturating_add(AVOID_DURATION_SECS);
        if let Some(existing) = self.met.iter().find(|a| a.name.eq_ignore_ascii_case(name)) {
            if existing.until > until.saturating_sub(MET_REFRESH_SECS) {
                return false;
            }
        }
        self.met
            .retain(|a| a.until > now_unix && !a.name.eq_ignore_ascii_case(name));
        self.met.push(AvoidEntry {
            name: name.to_owned(),
            until,
        });
        let excess = self.met.len().saturating_sub(MAX_MET);
        if excess > 0 {
            self.met.drain(..excess);
        }
        true
    }

    pub fn has_met(&self, name: &str, now_unix: i64) -> bool {
        self.met
            .iter()
            .any(|a| a.until > now_unix && a.name.eq_ignore_ascii_case(name))
    }

    /// Build `20821` containing the player's currently avoided teammates.
    pub fn avoided_list_20821(&self, now_unix: i64) -> LobbyMessage {
        let entries = self
            .active_avoids(now_unix)
            .into_iter()
            .map(|entry| {
                let id = account_id_from_lo(account_id_for(&entry.name));
                Struct(Fields::from([
                    (0x0, Struct(id16(id[0], id[1]))),
                    (0x10, Struct(id16(id[0], id[1]))),
                    (0x20, Unsigned(0)),
                ]))
            })
            .collect();
        (
            LOBBY,
            MSG_AVOIDED_LIST,
            Fields::from([(0x78, Array(entries))]),
        )
    }
}

/// Build `20822` confirming that `target_lo` has been avoided for 7 days.
pub fn avoid_done_20822(target_lo: u32) -> LobbyMessage {
    let id = account_id_from_lo(target_lo);
    (
        LOBBY,
        MSG_AVOID_DONE,
        Fields::from([(0x78, Struct(id16(id[0], id[1])))]),
    )
}

/// Parse the target account low ID from a `22208` or `22209` request.
pub fn parse_avoid_target(msg: &LobbyMessage) -> Option<u32> {
    let Struct(entry) = msg.2.get(&0x78)? else {
        return None;
    };
    let read_lo = |key: u32| -> Option<u32> {
        let Struct(id) = entry.get(&key)? else {
            return None;
        };
        let Unsigned(lo) = id.get(&0x0)? else {
            return None;
        };
        (*lo != 0).then_some(*lo as u32)
    };
    read_lo(0x10).or_else(|| read_lo(0x0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifth_unique_avoider_in_7_days_emits_one_letter() {
        let mut target = AvoidState::default();
        let now = 1_700_000_000i64;
        assert!(!target.note_avoided_by("A1", now));
        assert!(!target.note_avoided_by("A2", now + 10));
        assert!(!target.note_avoided_by("A3", now + 20));
        // Repeat from same avoider does not count twice.
        assert!(!target.note_avoided_by("a1", now + 30));
        assert!(!target.note_avoided_by("A4", now + 40));
        // 5th unique avoider triggers the letter.
        assert!(target.note_avoided_by("A5", now + 50));
        // 6th unique avoider within 7 days does not emit a second letter.
        assert!(!target.note_avoided_by("A6", now + 60));
        // After 7 days, 5 fresh unique avoiders may trigger again.
        let later = now + AVOID_DURATION_SECS + 100;
        for i in 1..=4 {
            assert!(!target.note_avoided_by(&format!("B{i}"), later + i));
        }
        assert!(target.note_avoided_by("B5", later + 5));
    }

    #[test]
    fn max_avoids_is_three_and_expiry_frees_slot() {
        let mut s = AvoidState::default();
        let now = 1_700_000_000i64;
        assert_eq!(s.add_avoid("P1", now), AddAvoidResult::Added);
        assert_eq!(s.add_avoid("p1", now + 1), AddAvoidResult::AlreadyAvoided);
        assert_eq!(s.add_avoid("P2", now + 2), AddAvoidResult::Added);
        assert_eq!(s.add_avoid("P3", now + 3), AddAvoidResult::Added);
        assert_eq!(s.add_avoid("P4", now + 4), AddAvoidResult::Full);
        assert!(s.is_avoiding(account_id_for("P2"), now + 5));

        assert!(s.drop_ended_avoids(now + AVOID_DURATION_SECS + 1));
        assert_eq!(
            s.add_avoid("P4", now + AVOID_DURATION_SECS + 1),
            AddAvoidResult::Added
        );
    }

    #[test]
    fn met_tracking_and_avoid_wire_round_trip() {
        let mut s = AvoidState::default();
        let now = 1_700_000_000i64;
        assert!(s.note_met("RecentPlayer", now));
        assert!(!s.note_met("RecentPlayer", now + 60));
        assert!(s.has_met("recentplayer", now + 100));
        assert!(!s.has_met("recentplayer", now + AVOID_DURATION_SECS));

        assert_eq!(s.add_avoid("RecentPlayer", now), AddAvoidResult::Added);
        let list = s.avoided_list_20821(now);
        assert_eq!((list.0, list.1), (LOBBY, MSG_AVOIDED_LIST));
        let Some(Array(items)) = list.2.get(&0x78) else {
            panic!("expected entries");
        };
        assert_eq!(items.len(), 1);

        let target_lo = account_id_for("RecentPlayer");
        let done = avoid_done_20822(target_lo);
        assert_eq!((done.0, done.1), (LOBBY, MSG_AVOID_DONE));
        assert_eq!(
            parse_avoid_target(&(
                0x75d3_2ae2,
                REQ_AVOID_PLAYER,
                Fields::from([(0x78, items[0].clone())])
            )),
            Some(target_lo)
        );
    }
}
