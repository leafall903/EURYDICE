// SPDX-FileCopyrightText: Copyright (C) 2026 OpenWatch Team
// SPDX-License-Identifier: LicenseRef-OpenWatch-Snapshot-1.0

//! Retail client component dependency table for STU entity definitions.
//!
//! Ported from OpenWatch `internal/game/clientcomp/{clientcomp.go,tables_gen.go}`
//! (snapshot license `LicenseRef-OpenWatch-Snapshot-1.0`), preserving transitive
//! `[u64; 4]` bitmask semantics and implicit server-create component additions.

/// Movement state component index (28), required whenever an `OP_CREATE` record
/// carries a movement block (otherwise the retail client fails with `0x40135`).
pub const MOVEMENT: u8 = 28;

/// Character mover component index (31, `STUCharacterMoverComponent`).
pub const CHARACTER_MOVER: u8 = 31;

/// Health component index (51, `STUHealthComponent`).
pub const HEALTH: u8 = 51;

/// Filter word component index (26, `STUTargetTagComponent` / filter word).
pub const FILTER_WORD: u8 = 26;

/// Filter-gate component index (97) required on candidates tested by masked
/// filters (unless kinds match all `0x3FFFFFFF`).
pub const FILTER_GATE: u8 = 97;

/// Base component index (22) implicitly added by the retail client's create
/// reader to every server-created entity alongside its definition components.
/// Its dependency set adds components `25`, `26` (filter word), and `97`
/// (filter gate).
pub const CREATE_ADDS: u8 = 22;

/// Number of wire component indices covered by [`COMPONENT_DEPS`].
pub const COMPONENT_COUNT: usize = 143;

/// Sorted mapping from STU entity definition component class name to its wire
/// component index. Classes absent from this table do not instantiate a runtime
/// component.
pub const CLASS_COMPONENT: &[(&str, u8)] = &[
    ("STUAIBehaviorComponent", 87),
    ("STUAIBot", 92),
    ("STUAICombatAssetComponent", 93),
    ("STUAIEncounterComponent", 130),
    ("STUAIHintVolumeComponent", 101),
    ("STUAIInfluenceComponent", 113),
    ("STUAILevelPlacedMetaDataComponent", 112),
    ("STUAIMovementComponent", 86),
    ("STUAIPointFinderComponent", 89),
    ("STUAISmartObjectComponent", 129),
    ("STUAISmartObjectPropComponent", 131),
    ("STUAISmartObjectSpawnLocationComponent", 132),
    ("STUAISpawnerComponent", 110),
    ("STUAITargetingComponent", 70),
    ("STUAnimViewing1PQueryableComponent", 40),
    ("STUAudioOverrideComponent", 15),
    ("STUAutomationWaypointComponent", 11),
    ("STUBreakableComponent", 57),
    ("STUCameraComponent", 7),
    ("STUCaptureAreaComponent", 37),
    ("STUCharacterBodyComponent", 123),
    ("STUCharacterBreakableExploderComponent", 140),
    ("STUCharacterMoverComponent", 31),
    ("STUCollisionPlaneComponent", 128),
    ("STUCommandSourceComponent", 99),
    ("STUCommandTargetComponent", 100),
    ("STUConstrainedTeleportSurfaceComponent", 127),
    ("STUDamageAreaComponent", 19),
    ("STUDampeningAreaComponent", 20),
    ("STUDataFlowComponent", 3),
    ("STUDerpBotEntityComponent", 67),
    ("STUDynamicObstacleComponent", 108),
    ("STUECAISpawnFountain", 139),
    ("STUEffectComponent", 9),
    ("STUEscortComponent", 107),
    ("STUFallingDamageComponent", 80),
    ("STUFirstPersonComponent", 46),
    ("STUGameModeComponent", 114),
    ("STUGameValueComponent", 142),
    ("STUGravityAreaComponent", 21),
    ("STUHealthComponent", 51),
    ("STUHeroFullBodyEffectsComponent", 95),
    ("STUHintPointComponent", 111),
    ("STUIdlePathdataInvalidateComponent", 54),
    ("STUImpactEffectOverrideComponent", 82),
    ("STUInferredPathdataInvalidateComponent", 52),
    ("STUKillVolumeResidentComponent", 115),
    ("STULocalAnimComponent", 41),
    ("STULocalIdleAnimComponent", 42),
    ("STUMirroredAnimComponent", 39),
    ("STUMirroredBreakableComponent", 118),
    ("STUMirroredIdleAnimComponent", 27),
    ("STUModelComponent", 4),
    ("STUMovementStateComponent", 28),
    ("STUMovingPathdataInvalidateComponent", 53),
    ("STUMovingPlatform", 77),
    ("STUParametricMovementComponent", 34),
    ("STUPayloadComponent", 36),
    ("STUPetComponent", 72),
    ("STUPetMasterComponent", 73),
    ("STUPlanarReflectionComponent", 16),
    ("STUPlayerControllerComponent", 29),
    ("STUPossessableComponent", 43),
    ("STUProjectileComponent", 50),
    ("STUProjectileModifierComponent", 117),
    ("STUProjectileVisualComponent", 50),
    ("STUPvESpawnComponent", 126),
    ("STURayCastGameplayFilterComponent", 141),
    ("STURequiredMirroredPlaceableComponent", 94),
    ("STURigidBodyMoverComponent", 33),
    ("STUSceneComponent", 1),
    ("STUScriptAnimatedMoverComponent", 121),
    ("STUScriptedFlyingMovementComponent", 120),
    ("STUScriptedPathdataInvalidateComponent", 55),
    ("STUSeenByComponent", 81),
    ("STUSimpleMovementComponent", 32),
    ("STUSoundComponent", 17),
    ("STUSpawnComponent", 58),
    ("STUSpecialRenderModesComponent", 83),
    ("STUStatescriptComponent", 47),
    ("STUStatescriptNotifyComponent", 125),
    ("STUTargetCapsuleOverrideComponent", 116),
    ("STUTargetTagComponent", 76),
    ("STUUnsynchronizedMoverComponent", 98),
    ("STUVehicleSpawnerObjectComponent", 138),
    ("STUVoiceConversationComponent", 79),
    ("STUVoiceSetComponent", 78),
    ("STUWaypointComponent", 38),
    ("STUWeaponComponent", 49),
];

/// Full transitive dependency list for each wire component index `0..=142`.
pub const COMPONENT_DEPS: [&[u8]; COMPONENT_COUNT] = [
    &[0],
    &[1],
    &[2],
    &[1, 3],
    &[1, 3, 4],
    &[1, 5],
    &[1, 6],
    &[1, 7],
    &[1, 8],
    &[1, 3, 9],
    &[10],
    &[1, 11],
    &[1, 12],
    &[1, 13],
    &[1, 14],
    &[15],
    &[16],
    &[1, 3, 17],
    &[1, 3, 18],
    &[19],
    &[20],
    &[21],
    &[22, 25, 26, 97],
    &[23],
    &[24],
    &[25, 97],
    &[25, 26, 97],
    &[1, 3, 4, 24, 27],
    &[1, 24, 28],
    &[25, 29, 30, 44, 45, 84, 85, 97, 137],
    &[30],
    &[1, 24, 28, 31, 35, 127],
    &[1, 24, 28, 32, 115],
    &[1, 24, 28, 33],
    &[1, 24, 28, 34],
    &[35],
    &[36],
    &[1, 37],
    &[1, 38],
    &[1, 3, 4, 24, 28, 39],
    &[1, 3, 4, 40],
    &[1, 3, 4, 41],
    &[1, 3, 4, 42],
    &[1, 3, 43, 119],
    &[25, 44, 45, 97],
    &[45],
    &[46],
    &[47, 48, 90],
    &[48],
    &[49],
    &[1, 3, 50, 97],
    &[25, 51, 56, 62, 68, 97, 115],
    &[52],
    &[1, 24, 28, 52, 53],
    &[52, 54],
    &[52, 55],
    &[56],
    &[25, 57, 62, 97],
    &[1, 58, 94],
    &[59, 63, 119],
    &[60],
    &[61],
    &[62],
    &[63],
    &[64],
    &[65],
    &[66],
    &[25, 44, 45, 64, 65, 66, 67, 74, 75, 97, 106],
    &[68],
    &[69],
    &[25, 44, 45, 70, 97],
    &[1, 3, 71],
    &[25, 72, 96, 97],
    &[73, 96],
    &[25, 44, 45, 64, 65, 66, 74, 75, 97, 106],
    &[75],
    &[76],
    &[1, 77],
    &[1, 3, 78, 106],
    &[79],
    &[80],
    &[81],
    &[82],
    &[83],
    &[84],
    &[85],
    &[1, 3, 24, 28, 43, 69, 86, 119, 122],
    &[69, 87, 88],
    &[88],
    &[89],
    &[90],
    &[91],
    &[25, 44, 45, 73, 75, 92, 96, 97],
    &[1, 93],
    &[94],
    &[95],
    &[96],
    &[97],
    &[1, 22, 24, 25, 26, 97, 98],
    &[99],
    &[100],
    &[1, 101],
    &[102],
    &[103],
    &[104],
    &[105],
    &[106],
    &[83, 107],
    &[108, 122],
    &[109],
    &[1, 110],
    &[1, 111],
    &[1, 112],
    &[113],
    &[114, 134],
    &[115],
    &[116],
    &[117],
    &[118],
    &[119],
    &[120],
    &[1, 24, 28, 121],
    &[122],
    &[83, 123, 142],
    &[124],
    &[125],
    &[126],
    &[127],
    &[128],
    &[1, 129],
    &[130],
    &[1, 131],
    &[1, 132],
    &[133],
    &[134],
    &[135],
    &[136],
    &[137],
    &[1, 138],
    &[139],
    &[140],
    &[141],
    &[142],
];

const fn set_bit(mut bits: [u64; 4], index: u8) -> [u64; 4] {
    bits[(index / 64) as usize] |= 1u64 << (index % 64);
    bits
}

/// Returns whether bit `index` is set in a `[u64; 4]` component bitmask.
pub const fn mask_contains(bits: [u64; 4], index: u8) -> bool {
    bits[(index / 64) as usize] & (1u64 << (index % 64)) != 0
}

/// Transitive `[u64; 4]` dependency bitmask for a wire component index,
/// including `index` itself when it falls within `0..COMPONENT_COUNT`.
pub const fn deps_mask(index: u8) -> [u64; 4] {
    let idx = index as usize;
    if idx >= COMPONENT_COUNT {
        return [0; 4];
    }
    let mut bits = set_bit([0; 4], index);
    let deps = COMPONENT_DEPS[idx];
    let mut i = 0;
    while i < deps.len() {
        bits = set_bit(bits, deps[i]);
        i += 1;
    }
    bits
}

/// Implicit `[u64; 4]` bitmask added by the client's create reader (`CREATE_ADDS`).
pub const CREATE_ADDS_MASK: [u64; 4] = deps_mask(CREATE_ADDS);

/// Looks up the wire component index for an STU entity definition component class.
pub fn class_component(class: &str) -> Option<u8> {
    CLASS_COMPONENT
        .binary_search_by_key(&class, |&(name, _)| name)
        .ok()
        .map(|pos| CLASS_COMPONENT[pos].1)
}

/// Returns the transitive `[u64; 4]` component bitmask built by `class`.
pub fn class_mask(class: &str) -> Option<[u64; 4]> {
    class_component(class).map(deps_mask)
}

/// Reports whether an entity with a component of `class` gets wire component
/// `want` (either directly or via transitive dependencies).
pub fn builds(class: &str, want: u8) -> bool {
    class_mask(class).is_some_and(|bits| mask_contains(bits, want))
}

/// Reports whether the client builds an entity of a definition with `classes`
/// carrying component `index`.
///
/// An empty component list (e.g. a body definition without an authored map)
/// returns `true`, matching retail client / OpenWatch `clientcomp.Has`.
pub fn has<I, S>(classes: I, index: u8) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut any = false;
    for class in classes {
        any = true;
        if builds(class.as_ref(), index) {
            return true;
        }
    }
    !any
}

/// Reports whether the client builds an entity with component `28`
/// (`MOVEMENT`), which is required whenever an `OP_CREATE` carries a movement
/// block.
pub fn has_movement<I, S>(classes: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    has(classes, MOVEMENT)
}

/// Reports whether a server-created entity with `classes` carries component
/// `index`, either directly via [`has`] or implicitly via [`CREATE_ADDS`]
/// (index `22`, which transitively adds `25`, `26`, and `97`).
pub fn created<I, S>(classes: I, index: u8) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    mask_contains(CREATE_ADDS_MASK, index) || has(classes, index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_component_table_is_strictly_sorted() {
        for pair in CLASS_COMPONENT.windows(2) {
            assert!(
                pair[0].0 < pair[1].0,
                "CLASS_COMPONENT out of order: {:?} >= {:?}",
                pair[0].0,
                pair[1].0
            );
        }
    }

    #[test]
    fn mover_classes_build_movement_component_28() {
        let movers = [
            "STUMovementStateComponent",
            "STUCharacterMoverComponent",
            "STUSimpleMovementComponent",
            "STURigidBodyMoverComponent",
            "STUParametricMovementComponent",
            "STUMirroredAnimComponent",
            "STUMovingPathdataInvalidateComponent",
            "STUAIMovementComponent",
            "STUScriptAnimatedMoverComponent",
        ];
        for class in movers {
            assert!(builds(class, MOVEMENT), "{class} must build component 28");
            assert!(
                has_movement([class]),
                "has_movement([{class}]) must be true"
            );
        }
    }

    #[test]
    fn non_mover_props_and_pets_do_not_build_movement_component_28() {
        let prop = ["STUModelComponent", "STUStatescriptComponent"];
        assert!(!has_movement(prop));

        let pet = [
            "STUSceneComponent",
            "STUStatescriptComponent",
            "STUPetComponent",
            "STUVoiceSetComponent",
        ];
        assert!(!has_movement(pet));
        assert!(!has(pet, MOVEMENT));
        assert!(!has(["STUUnknownComponent"], MOVEMENT));
    }

    #[test]
    fn empty_component_list_has_all_components_including_movement() {
        let empty: [&str; 0] = [];
        assert!(has_movement(empty));
        assert!(has(empty, HEALTH));
        assert!(created(empty, FILTER_WORD));
        assert!(created(empty, FILTER_GATE));
    }

    #[test]
    fn created_includes_implicit_create_adds_dependencies() {
        let pet = [
            "STUSceneComponent",
            "STUStatescriptComponent",
            "STUPetComponent",
            "STUVoiceSetComponent",
        ];
        assert!(created(pet, CREATE_ADDS));
        assert!(created(pet, 25));
        assert!(created(pet, FILTER_WORD));
        assert!(created(pet, FILTER_GATE));

        // Direct definition query does not include implicit CREATE_ADDS.
        assert!(!has(pet, CREATE_ADDS));
        assert!(!has(pet, FILTER_WORD));
        assert!(has(pet, FILTER_GATE)); // STUPetComponent (72) directly depends on 97.

        let model_only = ["STUModelComponent"];
        assert!(!has(model_only, FILTER_WORD));
        assert!(!has(model_only, FILTER_GATE));
        assert!(created(model_only, FILTER_WORD));
        assert!(created(model_only, FILTER_GATE));
        assert!(!created(model_only, MOVEMENT));
    }

    #[test]
    fn boundary_component_indices_and_unknown_classes() {
        assert_eq!(class_component("STUNonExistentComponent"), None);
        assert_eq!(class_mask("STUNonExistentComponent"), None);
        assert!(!builds("STUNonExistentComponent", 0));
        assert_eq!(deps_mask(COMPONENT_COUNT as u8), [0; 4]);
        assert_eq!(deps_mask(u8::MAX), [0; 4]);
        assert!(!created(["STUModelComponent"], u8::MAX));
    }

    #[test]
    fn projectile_components_share_index_and_filter_gate() {
        assert_eq!(class_component("STUProjectileComponent"), Some(50));
        assert_eq!(class_component("STUProjectileVisualComponent"), Some(50));
        assert!(builds("STUProjectileComponent", FILTER_GATE));
        assert!(!builds("STUProjectileComponent", MOVEMENT));
    }
}
