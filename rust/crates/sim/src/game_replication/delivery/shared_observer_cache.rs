//! Per-tick observer delta reuse cache adapted from OpenWatch
//! `internal/game/observers/frames.go` (`sharedFrame`, `snapShared.frameFor`;
//! LicenseRef-OpenWatch-Snapshot-1.0).
//!
//! Multiple observers watching the same entity snapshot from the same acknowledged
//! base, unacknowledged touched-key set, effect plays, and target chunk index
//! share one immutable encoded payload byte-for-byte. Viewer-specific deltas
//! (retired/gone instances, owed states, viewer-private identity remaps) must not
//! be inserted into the cache.

use std::sync::Arc;

use crate::script_stream::ChangeKey;

/// Cache key matching OpenWatch's `(base, touched, plays, next)` tuple.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SharedDeltaKey<P> {
    pub base_revision: u32,
    /// Canonical sorted, deduplicated set of keys carried in unacknowledged chunks.
    pub touched: Vec<ChangeKey>,
    pub plays: Vec<P>,
    /// Target chunk index that `plays` reference; ignored when `plays` is empty.
    pub next_chunk: u32,
}

impl<P: PartialEq> SharedDeltaKey<P> {
    pub fn matches(
        &self,
        base_revision: u32,
        touched: &[ChangeKey],
        plays: &[P],
        next: u32,
    ) -> bool {
        if self.base_revision != base_revision || self.touched.len() != touched.len() {
            return false;
        }
        if !self.plays.is_empty() && self.next_chunk != next {
            return false;
        }
        if self.plays != plays {
            return false;
        }
        self.touched == touched
    }
}

/// Immutable encoded delta payload shared by eligible observers within one tick.
#[derive(Clone, Debug, PartialEq)]
pub struct SharedObserverFrame<P> {
    pub key: SharedDeltaKey<P>,
    pub payload: Arc<Vec<u8>>,
    pub emitted_keys: Vec<ChangeKey>,
}

/// Canonicalize a slice of touched keys into a sorted, deduplicated vector so
/// cache hits are independent of hash/iteration order across observers.
pub fn canonical_touched(keys: &[ChangeKey]) -> Vec<ChangeKey> {
    let mut sorted = keys.to_vec();
    sorted.sort();
    sorted.dedup();
    sorted
}

/// Per-tick observer delta cache. Call [`Self::begin_tick`] at the start of
/// each server tick to drop entries from the previous tick.
#[derive(Debug)]
pub struct SharedObserverCache<P> {
    tick: Option<u32>,
    frames: Vec<SharedObserverFrame<P>>,
    hits: usize,
    misses: usize,
}

impl<P> Default for SharedObserverCache<P> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P> SharedObserverCache<P> {
    pub fn new() -> Self {
        Self {
            tick: None,
            frames: Vec::new(),
            hits: 0,
            misses: 0,
        }
    }

    /// Prepare the cache for `tick`, discarding entries when the tick advances.
    pub fn begin_tick(&mut self, tick: u32) {
        if self.tick != Some(tick) {
            self.frames.clear();
            self.tick = Some(tick);
        }
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn hits(&self) -> usize {
        self.hits
    }

    pub fn misses(&self) -> usize {
        self.misses
    }

    /// Look up a reusable delta frame built earlier in the current tick.
    pub fn frame_for(
        &mut self,
        base_revision: u32,
        touched: &[ChangeKey],
        plays: &[P],
        next_chunk: u32,
    ) -> Option<&SharedObserverFrame<P>>
    where
        P: PartialEq,
    {
        let canonical = canonical_touched(touched);
        let found = self.frames.iter().position(|entry| {
            entry
                .key
                .matches(base_revision, &canonical, plays, next_chunk)
        });
        match found {
            Some(index) => {
                self.hits = self.hits.saturating_add(1);
                Some(&self.frames[index])
            }
            None => {
                self.misses = self.misses.saturating_add(1);
                None
            }
        }
    }

    /// Insert a newly encoded delta if it is eligible for sharing across observers.
    ///
    /// Returns `None` when `shareable` is `false` (e.g. retired/gone instances,
    /// owed states, or viewer-private identity remaps).
    #[allow(clippy::too_many_arguments)]
    pub fn insert_if_shareable(
        &mut self,
        shareable: bool,
        base_revision: u32,
        touched: &[ChangeKey],
        plays: Vec<P>,
        next_chunk: u32,
        payload: Arc<Vec<u8>>,
        emitted_keys: Vec<ChangeKey>,
    ) -> Option<&SharedObserverFrame<P>> {
        if !shareable {
            return None;
        }
        let key = SharedDeltaKey {
            base_revision,
            touched: canonical_touched(touched),
            plays,
            next_chunk,
        };
        self.frames.push(SharedObserverFrame {
            key,
            payload,
            emitted_keys,
        });
        self.frames.last()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_a() -> ChangeKey {
        ChangeKey::Variable(1, 10)
    }

    fn key_b() -> ChangeKey {
        ChangeKey::Variable(1, 20)
    }

    #[test]
    fn shared_frame_reuses_byte_identical_payload_across_observers() {
        let mut cache = SharedObserverCache::<u32>::new();
        cache.begin_tick(42);

        let payload = Arc::new(vec![0xDE, 0xAD, 0xBE, 0xEF, 0x01]);
        assert!(cache.frame_for(7, &[key_a(), key_b()], &[99], 3).is_none());
        let inserted = cache.insert_if_shareable(
            true,
            7,
            &[key_a(), key_b()],
            vec![99],
            3,
            Arc::clone(&payload),
            vec![key_a()],
        );
        assert!(inserted.is_some());

        // Different order and duplicate touched key must still hit the same entry.
        let hit = cache.frame_for(7, &[key_b(), key_a(), key_a()], &[99], 3);
        let hit = hit.expect("observer with equivalent state should hit cache");
        assert_eq!(hit.payload.as_slice(), payload.as_slice());
        assert!(Arc::ptr_eq(&hit.payload, &payload));
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.misses(), 1);
    }

    #[test]
    fn empty_plays_match_any_next_chunk_while_nonempty_plays_require_same_chunk() {
        let mut cache = SharedObserverCache::<u32>::new();
        cache.begin_tick(10);

        let p_empty = Arc::new(vec![1, 2, 3]);
        assert!(
            cache
                .insert_if_shareable(true, 1, &[], vec![], 5, p_empty, vec![])
                .is_some()
        );
        assert!(cache.frame_for(1, &[], &[], 99).is_some());

        let p_play = Arc::new(vec![4, 5, 6]);
        assert!(
            cache
                .insert_if_shareable(true, 1, &[], vec![11], 5, p_play, vec![])
                .is_some()
        );
        assert!(cache.frame_for(1, &[], &[11], 5).is_some());
        assert!(cache.frame_for(1, &[], &[11], 6).is_none());
    }

    #[test]
    fn unshareable_delta_is_not_cached_and_new_tick_clears_cache() {
        let mut cache = SharedObserverCache::<u32>::new();
        cache.begin_tick(1);
        assert!(
            cache
                .insert_if_shareable(
                    false,
                    1,
                    &[key_a()],
                    vec![],
                    2,
                    Arc::new(vec![9]),
                    vec![key_a()],
                )
                .is_none()
        );
        assert!(cache.is_empty());

        assert!(
            cache
                .insert_if_shareable(
                    true,
                    1,
                    &[key_a()],
                    vec![],
                    2,
                    Arc::new(vec![9]),
                    vec![key_a()],
                )
                .is_some()
        );
        assert_eq!(cache.len(), 1);

        // Same tick retains cached frames; new tick clears them.
        cache.begin_tick(1);
        assert_eq!(cache.len(), 1);
        cache.begin_tick(2);
        assert!(cache.is_empty());
    }
}
