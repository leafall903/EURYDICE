//! Unified hero-select filter stack (`STUStatescriptStateHeroSelect`) and
//! role-lock-aware permission checks shared by client option emission and
//! server commit validation.
//!
//! Provenance:
//! - OpenWatch `internal/game/heroselect/filter.go` (`Filter`, `Filters`,
//!   `KeepRepeated`, `Decide`) — Apache-style/Snapshot-1.0 reference for the
//!   ordered 4-list filter stack and swap-remove min-occurrence filtering.
//! - OpenWatch `internal/game/match/controllergraph.go` (`CanUse`,
//!   `CanPlayCopy`, `canUse`, `SetHeroFilter`, `UsableHeroes`) — precedence
//!   chain placing `Filters.Decide` ahead of custom/mode/rule rosters and
//!   bypassing the queued role lock for hero-copy abilities.
//!
//! Design delta (EURYDICE):
//! - Uses strongly typed `orpheus_core::HeroGuid` keys for all hero identity
//!   instead of raw `uint64`, and never inspects localized display names.
//! - Stores per-player stacks on `RoomServicesResource` (Layer 1) rather than
//!   inside `RoomWorkshopState` (Layer 2) so StateScript filters remain
//!   independent from Workshop rules.

use bevy_ecs::component::Component;
use orpheus_core::HeroGuid;

use crate::game_heroes::{Hero, HeroCatalog};

/// STU class name for a StateScript hero-select filter state.
pub const FILTER_CLASS: &str = "STUStatescriptStateHeroSelect";

/// Config field names on [`FILTER_CLASS`] (in state list order).
pub const FIELD_ALLOW: &str = "m_heroAllowlist";
pub const FIELD_ALLOW_COUNT: &str = "m_heroAllowlistMinOccurrences";
pub const FIELD_BLOCK: &str = "m_heroDenylist";
pub const FIELD_BLOCK_COUNT: &str = "m_heroDenylistMinOccurrences";
pub const FIELD_ONLY: &str = "m_heroExactList";
pub const FIELD_ONLY_COUNT: &str = "m_heroExactListMinOccurrences";
pub const FIELD_BLOCK_CATEGORIES: &str = "m_categoryDenylist";
pub const FIELD_BLOCK_CAT_COUNT: &str = "m_categoryDenylistMinOccurrences";

/// Stable identifier for one active [`FILTER_CLASS`] state instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HeroFilterKey(pub u64);

/// Keeps only entries occurring at least `min_occurrences` times, preserving
/// every qualifying duplicate copy.
///
/// Matches OpenWatch `heroselect.KeepRepeated`: when `min_occurrences <= 1` the
/// slice is left unchanged; otherwise non-qualifying items are removed in place
/// via swap-remove so the swapped-in tail element is re-examined.
pub fn keep_repeated<T: Copy + PartialEq>(ids: &mut Vec<T>, min_occurrences: usize) {
    if min_occurrences <= 1 {
        return;
    }
    let mut i = 0;
    while i < ids.len() {
        let candidate = ids[i];
        let count = ids.iter().filter(|&&id| id == candidate).count();
        if count >= min_occurrences {
            i += 1;
        } else {
            ids.swap_remove(i);
        }
    }
}

/// One [`FILTER_CLASS`] state's four hero/category lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HeroSelectFilter {
    /// Heroes explicitly allowed when not blocked or excluded by `only`.
    pub allow: Vec<HeroGuid>,
    /// Heroes explicitly denied (overrides `only` and `allow`).
    pub block: Vec<HeroGuid>,
    /// When non-empty, only heroes in this list are allowed (unless blocked).
    pub only: Vec<HeroGuid>,
    /// Role/category IDs denied (e.g., `STUHero` `0x01C` role asset ID or role number).
    pub block_categories: Vec<u64>,
}

impl HeroSelectFilter {
    /// Builds a filter from raw StateScript lists, applying [`keep_repeated`]
    /// with each list's authored minimum-occurrence threshold.
    #[allow(clippy::too_many_arguments)]
    pub fn from_raw_lists(
        mut allow: Vec<HeroGuid>,
        allow_min_occurrences: usize,
        mut block: Vec<HeroGuid>,
        block_min_occurrences: usize,
        mut only: Vec<HeroGuid>,
        only_min_occurrences: usize,
        mut block_categories: Vec<u64>,
        block_categories_min_occurrences: usize,
    ) -> Self {
        keep_repeated(&mut allow, allow_min_occurrences);
        keep_repeated(&mut block, block_min_occurrences);
        keep_repeated(&mut only, only_min_occurrences);
        keep_repeated(&mut block_categories, block_categories_min_occurrences);
        Self {
            allow,
            block,
            only,
            block_categories,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.allow.is_empty()
            && self.block.is_empty()
            && self.only.is_empty()
            && self.block_categories.is_empty()
    }

    /// Evaluates this filter with strict precedence:
    /// `block_categories` / `block` > `only` > `allow`.
    ///
    /// Returns `None` when this filter expresses no opinion on `(hero, category)`.
    pub fn decide(&self, hero: HeroGuid, category: u64) -> Option<bool> {
        if self.block_categories.contains(&category) || self.block.contains(&hero) {
            return Some(false);
        }
        if !self.only.is_empty() {
            return Some(self.only.contains(&hero));
        }
        if self.allow.contains(&hero) {
            return Some(true);
        }
        None
    }
}

/// Ordered stack of active [`HeroSelectFilter`] states for one player.
///
/// Matches the component 74 filter list in OpenWatch `heroselect.Filters`:
/// active states are queried in insertion order, and removal swap-removes
/// the entry to mirror client teardown semantics.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct HeroSelectFilters {
    entries: Vec<(HeroFilterKey, HeroSelectFilter)>,
}

impl HeroSelectFilters {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or updates the filter for `key`, or swap-removes it when `filter` is `None`.
    pub fn set(&mut self, key: HeroFilterKey, filter: Option<HeroSelectFilter>) {
        let pos = self.entries.iter().position(|(k, _)| *k == key);
        match (filter, pos) {
            (None, Some(i)) => {
                self.entries.swap_remove(i);
            }
            (None, None) => {}
            (Some(f), Some(i)) => {
                self.entries[i].1 = f;
            }
            (Some(f), None) => {
                self.entries.push((key, f));
            }
        }
    }

    pub fn remove(&mut self, key: HeroFilterKey) -> bool {
        if let Some(i) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries.swap_remove(i);
            true
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Asks active filters in order; the first deciding filter wins.
    pub fn decide(&self, hero: HeroGuid, category: u64) -> Option<bool> {
        for (_, filter) in &self.entries {
            if let Some(allowed) = filter.decide(hero, category) {
                return Some(allowed);
            }
        }
        None
    }
}

/// Converts a participant card role (`Option<i8>`) to a normalized role lock.
///
/// `None` and `Some(0)` represent an unlocked queue slot; negative values map
/// to `Some(u8::MAX)` so they continue to reject picks just like the previous
/// `u8::try_from(role).ok()` comparison.
pub fn role_lock_from_i8(role: Option<i8>) -> Option<u8> {
    match role {
        None | Some(0) => None,
        Some(value) => u8::try_from(value).ok().or(Some(u8::MAX)),
    }
}

/// Context inputs for unified hero-permission evaluation.
#[derive(Clone, Copy, Debug)]
pub struct HeroPermissionContext<'a> {
    /// Queued role lock (`None` or `Some(0)` means unrestricted).
    pub queued_role: Option<u8>,
    /// True if another player already claimed this hero in a unique-hero mode.
    pub story_taken: bool,
    /// Active StateScript filter stack for the player.
    pub filters: Option<&'a HeroSelectFilters>,
    /// Result of custom-game / Workshop hero roster (`allowed_heroes`).
    pub custom_roster_allows: bool,
    /// Result of the mode team's `m_availableHeroes` list.
    pub mode_team_allows: bool,
    /// Result of the queue ruleset team's `m_availableHeroes` list.
    pub team_rule_allows: bool,
}

impl Default for HeroPermissionContext<'_> {
    fn default() -> Self {
        Self {
            queued_role: None,
            story_taken: false,
            filters: None,
            custom_roster_allows: true,
            mode_team_allows: true,
            team_rule_allows: true,
        }
    }
}

/// Unified hero-permission check following OpenWatch `controllerFacts.canUse`:
///
/// 1. Role queue lock (skipped when `check_role == false`, e.g., [`can_play_copy`]).
/// 2. Story/unique-hero claim (`story_taken`).
/// 3. StateScript [`HeroSelectFilters::decide`] (when decided, overrides roster lists).
/// 4. Custom-game / Workshop roster (`custom_roster_allows`).
/// 5. Mode team hero list (`mode_team_allows`).
/// 6. Queue ruleset team hero list (`team_rule_allows`).
pub fn can_use_hero(
    hero: &Hero,
    category: u64,
    ctx: HeroPermissionContext<'_>,
    check_role: bool,
) -> bool {
    if check_role
        && ctx
            .queued_role
            .is_some_and(|role| role != 0 && hero.role_number() != Some(role))
    {
        return false;
    }
    if ctx.story_taken {
        return false;
    }
    if let Some(allowed) = ctx
        .filters
        .and_then(|filters| filters.decide(hero.hero_guid(), category))
    {
        return allowed;
    }
    ctx.custom_roster_allows && ctx.mode_team_allows && ctx.team_rule_allows
}

/// Role-lock-bypassing hero permission check for hero-copy abilities
/// (OpenWatch `controllerFacts.CanPlayCopy`).
///
/// Skips only the player's queued role lock; StateScript filters, story
/// uniqueness, custom rosters, and mode/team restrictions still apply.
pub fn can_play_copy(hero: &Hero, category: u64, ctx: HeroPermissionContext<'_>) -> bool {
    can_use_hero(hero, category, ctx, false)
}

/// Emits usable hero GUIDs in catalog order using the same [`can_use_hero`]
/// predicate enforced during server commit validation.
pub fn usable_heroes(
    catalog: &HeroCatalog,
    queued_role: Option<u8>,
    filters: Option<&HeroSelectFilters>,
    category_of: impl Fn(&Hero) -> u64,
    custom_roster_allows: impl Fn(HeroGuid) -> bool,
) -> Vec<HeroGuid> {
    catalog
        .heroes()
        .filter(|hero| {
            let guid = hero.hero_guid();
            let ctx = HeroPermissionContext {
                queued_role,
                filters,
                custom_roster_allows: custom_roster_allows(guid),
                ..HeroPermissionContext::default()
            };
            can_use_hero(hero, category_of(hero), ctx, true)
        })
        .map(Hero::hero_guid)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_combat::RoomSimulation;

    const H_A: HeroGuid = HeroGuid(0x02E0_0000_0000_0001);
    const H_B: HeroGuid = HeroGuid(0x02E0_0000_0000_0002);
    const H_C: HeroGuid = HeroGuid(0x02E0_0000_0000_0003);
    const H_D: HeroGuid = HeroGuid(0x02E0_0000_0000_0004);
    const CAT_TANK: u64 = 0x01C0_0000_0000_0002;
    const CAT_DMG: u64 = 0x01C0_0000_0000_0001;

    fn test_hero(guid: HeroGuid, name: &str, role: &str) -> Hero {
        Hero {
            guid: guid.raw(),
            name: name.to_string(),
            en_name: Some(name.to_string()),
            role: role.to_string(),
            body: 0x0400_0000_0000_0001,
        }
    }

    fn test_catalog() -> HeroCatalog {
        let json = r#"{
            "0x02E0000000000001": { "name": "Alpha", "en_name": "Alpha", "class": "Damage", "body": "0x0400000000000001" },
            "0x02E0000000000002": { "name": "Beta",  "en_name": "Beta",  "class": "Tank",   "body": "0x0400000000000002" },
            "0x02E0000000000003": { "name": "Gamma", "en_name": "Gamma", "class": "Support","body": "0x0400000000000003" }
        }"#;
        HeroCatalog::from_json(json).expect("valid test catalog")
    }

    #[test]
    fn keep_repeated_leaves_list_unchanged_for_n_le_1() {
        let mut ids = vec![H_A, H_B, H_A];
        keep_repeated(&mut ids, 0);
        assert_eq!(ids, vec![H_A, H_B, H_A]);
        keep_repeated(&mut ids, 1);
        assert_eq!(ids, vec![H_A, H_B, H_A]);
    }

    #[test]
    fn keep_repeated_preserves_every_copy_of_qualifying_ids() {
        let mut ids = vec![H_B, H_A, H_C, H_A, H_D, H_B, H_A];
        keep_repeated(&mut ids, 2);
        assert_eq!(ids.len(), 5);
        assert_eq!(ids.iter().filter(|&&h| h == H_A).count(), 3);
        assert_eq!(ids.iter().filter(|&&h| h == H_B).count(), 2);
        assert!(!ids.contains(&H_C));
        assert!(!ids.contains(&H_D));

        keep_repeated(&mut ids, 3);
        assert_eq!(ids, vec![H_A, H_A, H_A]);

        keep_repeated(&mut ids, 4);
        assert!(ids.is_empty());
    }

    #[test]
    fn keep_repeated_empty_input_is_safe() {
        let mut ids: Vec<HeroGuid> = Vec::new();
        keep_repeated(&mut ids, 3);
        assert!(ids.is_empty());
    }

    #[test]
    fn filter_decide_enforces_block_over_only_over_allow() {
        let filter = HeroSelectFilter {
            allow: vec![H_A, H_B, H_C],
            block: vec![H_B],
            only: vec![H_A, H_B],
            block_categories: vec![CAT_TANK],
        };
        // Blocked category wins even though hero is in only & allow.
        assert_eq!(filter.decide(H_A, CAT_TANK), Some(false));
        // Blocked hero wins even though hero is in only & allow.
        assert_eq!(filter.decide(H_B, CAT_DMG), Some(false));
        // Only includes H_A.
        assert_eq!(filter.decide(H_A, CAT_DMG), Some(true));
        // Non-empty Only rejects H_C even though it is in Allow.
        assert_eq!(filter.decide(H_C, CAT_DMG), Some(false));

        // With empty Only, Allow decides H_A and leaves H_D undecided.
        let allow_only = HeroSelectFilter {
            allow: vec![H_A],
            ..HeroSelectFilter::default()
        };
        assert_eq!(allow_only.decide(H_A, CAT_DMG), Some(true));
        assert_eq!(allow_only.decide(H_D, CAT_DMG), None);
    }

    #[test]
    fn filter_from_raw_lists_applies_min_occurrences() {
        let filter = HeroSelectFilter::from_raw_lists(
            vec![H_A, H_B, H_A],
            2,
            vec![H_C, H_D, H_C],
            2,
            vec![],
            1,
            vec![CAT_TANK, CAT_DMG, CAT_TANK],
            2,
        );
        assert_eq!(filter.allow, vec![H_A, H_A]);
        assert_eq!(filter.block, vec![H_C, H_C]);
        assert_eq!(filter.block_categories, vec![CAT_TANK, CAT_TANK]);
        assert_eq!(filter.decide(H_A, CAT_DMG), Some(true));
        assert_eq!(filter.decide(H_B, CAT_DMG), None);
        assert_eq!(filter.decide(H_C, CAT_DMG), Some(false));
        assert_eq!(filter.decide(H_D, CAT_DMG), None);
        assert_eq!(filter.decide(H_A, CAT_TANK), Some(false));
    }

    #[test]
    fn filters_stack_first_deciding_wins_update_and_swap_remove() {
        let mut stack = HeroSelectFilters::new();
        assert!(stack.is_empty());
        assert_eq!(stack.decide(H_A, CAT_DMG), None);

        let k1 = HeroFilterKey(1);
        let k2 = HeroFilterKey(2);
        let k3 = HeroFilterKey(3);
        stack.set(
            k1,
            Some(HeroSelectFilter {
                block: vec![H_A],
                ..HeroSelectFilter::default()
            }),
        );
        stack.set(
            k2,
            Some(HeroSelectFilter {
                allow: vec![H_A, H_B],
                ..HeroSelectFilter::default()
            }),
        );
        stack.set(
            k3,
            Some(HeroSelectFilter {
                block: vec![H_B],
                ..HeroSelectFilter::default()
            }),
        );
        assert_eq!(stack.len(), 3);
        // k1 blocks H_A before k2 allows it.
        assert_eq!(stack.decide(H_A, CAT_DMG), Some(false));
        // k1 is undecided on H_B; k2 allows it before k3 blocks it.
        assert_eq!(stack.decide(H_B, CAT_DMG), Some(true));

        // Removing k1 swaps k3 into slot 0, so k3 now beats k2 for H_B.
        stack.set(k1, None);
        assert_eq!(stack.len(), 2);
        assert_eq!(stack.decide(H_B, CAT_DMG), Some(false));
        assert_eq!(stack.decide(H_A, CAT_DMG), Some(true));

        // Updating k3 in place clears its block on H_B.
        stack.set(k3, Some(HeroSelectFilter::default()));
        assert_eq!(stack.decide(H_B, CAT_DMG), Some(true));

        // Removing a missing key is a no-op.
        assert!(!stack.remove(HeroFilterKey(99)));
    }

    #[test]
    fn can_play_copy_bypasses_role_lock_but_honors_filters_and_rosters() {
        let tank = test_hero(H_B, "Beta", "Tank");
        let dmg_role = Some(1); // Damage queue lock.

        // Standard pick is rejected by role lock.
        let base_ctx = HeroPermissionContext {
            queued_role: dmg_role,
            ..HeroPermissionContext::default()
        };
        assert!(!can_use_hero(&tank, CAT_TANK, base_ctx, true));
        // CanPlayCopy bypasses role lock when nothing else blocks it.
        assert!(can_play_copy(&tank, CAT_TANK, base_ctx));

        // Story uniqueness still blocks CanPlayCopy.
        let story_ctx = HeroPermissionContext {
            story_taken: true,
            ..base_ctx
        };
        assert!(!can_play_copy(&tank, CAT_TANK, story_ctx));

        // StateScript filter block still blocks CanPlayCopy.
        let mut stack = HeroSelectFilters::new();
        stack.set(
            HeroFilterKey(1),
            Some(HeroSelectFilter {
                block_categories: vec![CAT_TANK],
                ..HeroSelectFilter::default()
            }),
        );
        let filter_block_ctx = HeroPermissionContext {
            filters: Some(&stack),
            ..base_ctx
        };
        assert!(!can_play_copy(&tank, CAT_TANK, filter_block_ctx));

        // Custom/mode/team rosters still block CanPlayCopy when filter is undecided.
        assert!(!can_play_copy(
            &tank,
            CAT_TANK,
            HeroPermissionContext {
                custom_roster_allows: false,
                ..base_ctx
            }
        ));
        assert!(!can_play_copy(
            &tank,
            CAT_TANK,
            HeroPermissionContext {
                mode_team_allows: false,
                ..base_ctx
            }
        ));
        assert!(!can_play_copy(
            &tank,
            CAT_TANK,
            HeroPermissionContext {
                team_rule_allows: false,
                ..base_ctx
            }
        ));
    }

    #[test]
    fn filter_allow_overrides_custom_roster_denial_and_locale_names_do_not_matter() {
        let mut stack = HeroSelectFilters::new();
        stack.set(
            HeroFilterKey(7),
            Some(HeroSelectFilter {
                allow: vec![H_A],
                ..HeroSelectFilter::default()
            }),
        );
        let hero_zh = test_hero(H_A, "测试英雄", "Damage");
        let hero_pseudo = test_hero(H_A, "[!!_ALPHA_!!]", "Damage");
        let ctx = HeroPermissionContext {
            filters: Some(&stack),
            custom_roster_allows: false,
            mode_team_allows: false,
            team_rule_allows: false,
            ..HeroPermissionContext::default()
        };
        assert!(can_use_hero(&hero_zh, CAT_DMG, ctx, true));
        assert!(can_use_hero(&hero_pseudo, CAT_DMG, ctx, true));
    }

    #[test]
    fn room_simulation_shares_filter_stack_between_usable_heroes_and_commit_check() {
        let catalog = test_catalog();
        let mut room = RoomSimulation::new(Vec::new()).expect("valid room");
        let owner = 0x1001;

        // With Damage role lock (1), only H_A is usable; H_B is copyable.
        let alpha = catalog.by_hero_guid(H_A).expect("H_A");
        let beta = catalog.by_hero_guid(H_B).expect("H_B");
        assert_eq!(
            room.usable_heroes(owner, &catalog, Some(1), |_| CAT_DMG),
            vec![H_A]
        );
        assert!(room.can_use_hero(owner, alpha, Some(1), CAT_DMG));
        assert!(!room.can_use_hero(owner, beta, Some(1), CAT_TANK));
        assert!(room.can_play_copy(owner, beta, CAT_TANK));

        // Blocking H_A removes it from usable_heroes and commit validation.
        room.set_hero_filter(
            owner,
            HeroFilterKey(1),
            Some(HeroSelectFilter {
                block: vec![H_A],
                ..HeroSelectFilter::default()
            }),
        );
        assert!(
            room.usable_heroes(owner, &catalog, Some(1), |_| CAT_DMG)
                .is_empty()
        );
        assert!(!room.can_use_hero(owner, alpha, Some(1), CAT_DMG));

        // Clearing the filter restores H_A and cleans up the empty map entry.
        room.set_hero_filter(owner, HeroFilterKey(1), None);
        assert!(room.hero_filters(owner).is_none());
        assert_eq!(
            room.usable_heroes(owner, &catalog, Some(1), |_| CAT_DMG),
            vec![H_A]
        );
    }

    #[test]
    fn role_lock_from_i8_handles_none_zero_valid_and_negative() {
        assert_eq!(role_lock_from_i8(None), None);
        assert_eq!(role_lock_from_i8(Some(0)), None);
        assert_eq!(role_lock_from_i8(Some(1)), Some(1));
        assert_eq!(role_lock_from_i8(Some(2)), Some(2));
        assert_eq!(role_lock_from_i8(Some(-1)), Some(u8::MAX));
    }
}
