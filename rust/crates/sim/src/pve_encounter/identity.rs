//! Authored PvE/Junkenstein NPC identity, nameplate settings (`054:004`),
//! spawn entrance/moan hooks, and VFX team/ownership visibility filtering.
//!
//! All NPC names and hero identities are derived generically from authored
//! `GraphStore` body/controller records (`m_externalName`, `hero`, and
//! `component92_present`). Zero English NPC display names or unit GUID tables
//! are hardcoded here.
//!
//! Retains EURYDICE's `CorpseLifecycleComponent` (`pve_encounter::host`) and
//! `NpcCatalog` schema validation (`npc_catalog`).
//!
//! OpenWatch provenance (`LicenseRef-OpenWatch-Snapshot-1.0`):
//! - `internal/game/match/entities.go` (`aiControllerCreate`: Comp 26/75/92 on
//!   AI controller create, Comp 44 deferred to possessor update)
//! - `internal/game/match/names.go` (`heroName` from body record `m_externalName`)
//! - `internal/game/match/botfire.go` & `botplate_test.go` (`054:004` nameplate
//!   range `15 m` and hit-bar hold `5 s`)
//! - `internal/game/match/spawnflow.go` (engine `"spawned"` message `0x0240...0013`)
//! - `internal/game/match/junkenstein_units_test.go` (controller moan stimulus
//!   `0x0EE0...06B4`, voice lines resolved from the body's voice set)
//! - `internal/game/match/unit_possession_order_test.go` (Comp 44 update after
//!   body's first StateScript frame so `OverrideAIName` binds cleanly)

use std::io;

use orpheus_core::parse_guid;

use crate::{
    match_scene::{npc_controller_create, npc_controller_possession},
    pve_encounter::voice::VoiceRequest,
    script_graph::GraphStore,
    script_init::{Component as ScriptComponent, InitFault},
    script_wire::Variables,
    world::EntityUpdate,
};

/// Engine `"spawned"` game message (`0013.024`) dispatched to an NPC body
/// script at creation so authored entrance clips (e.g., rising animations)
/// play without hardcoding graph/state IDs.
pub const SPAWN_ENTRANCE_MESSAGE: u64 = 0x0240_0000_0000_0013;

/// Periodic NPC moan voice stimulus (`criterion 0x21DA`). Requested of the
/// unit's controller while the spoken voice lines live in the body's voice set.
pub const NPC_MOAN_STIMULUS: u64 = 0x0ee0_0000_0000_06b4;

/// Generic settings record `054:004` (`STUGenericSettings_Nameplates`).
pub const NAMEPLATES_SETTINGS_GUID: u64 = 0x0540_0000_0000_0004;

/// Default nameplate visibility range (meters) from `054:004`.
pub const DEFAULT_NAMEPLATE_REACH: f64 = 15.0;

/// Default damaged health-bar hold duration (seconds) from `054:004`.
pub const DEFAULT_NAMEPLATE_HOLD: f64 = 5.0;

/// Nameplate visibility parameters sourced from `STUGenericSettings_Nameplates`
/// (`054:004`), falling back to the authored defaults only when values are
/// absent or invalid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NameplateSettings {
    pub reach: f64,
    pub hold: f64,
}

impl Default for NameplateSettings {
    fn default() -> Self {
        Self {
            reach: DEFAULT_NAMEPLATE_REACH,
            hold: DEFAULT_NAMEPLATE_HOLD,
        }
    }
}

impl NameplateSettings {
    /// Build validated settings from optional record fields, keeping authored
    /// positive finite values and falling back to `054:004` defaults otherwise.
    pub fn from_record_values(reach: Option<f64>, hold: Option<f64>) -> Self {
        let valid = |value: Option<f64>, fallback: f64| {
            value
                .filter(|v| v.is_finite() && *v > 0.0)
                .unwrap_or(fallback)
        };
        Self {
            reach: valid(reach, DEFAULT_NAMEPLATE_REACH),
            hold: valid(hold, DEFAULT_NAMEPLATE_HOLD),
        }
    }
}

/// Authored hero identity resolved from an NPC body definition without any
/// hardcoded display-name tables.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NpcHeroIdentity {
    pub hero: u64,
    pub external_name: String,
    pub component92_present: Option<bool>,
}

/// Resolve an NPC body's hero GUID and localized/authored `m_externalName`
/// from `GraphStore` (`enemy_body` first, falling back to `bodies`).
pub fn resolve_body_hero_identity(
    graphs: &GraphStore,
    body_definition: u64,
) -> Option<NpcHeroIdentity> {
    let body = graphs
        .enemy_body(body_definition)
        .or_else(|| graphs.bodies().get(&body_definition))?;
    let hero = parse_guid(body.hero.as_deref()?).filter(|guid| *guid != 0)?;
    Some(NpcHeroIdentity {
        hero,
        external_name: body.name.clone(),
        component92_present: body.component92_present,
    })
}

/// Build the `(controller_create, deferred_possession_update)` pair for an
/// authored NPC controller whose definition declares `STUAIBot` (Comp 92).
///
/// Returns `Ok(None)` when the controller definition does not report
/// `component92_present == Some(true)`, leaving non-AI controllers unchanged.
pub fn build_npc_controller_updates(
    graphs: &GraphStore,
    controller: u32,
    body: u32,
    body_definition: u64,
    controller_definition: u64,
    team: u8,
) -> io::Result<Option<(EntityUpdate, EntityUpdate)>> {
    let Some(ctrl_body) = graphs.enemy_body(controller_definition) else {
        return Ok(None);
    };
    if ctrl_body.component92_present != Some(true) {
        return Ok(None);
    }
    if body == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "NPC possession update requires a non-zero body entity",
        ));
    }
    let identity = resolve_body_hero_identity(graphs, body_definition).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "NPC body definition is missing an authored hero GUID",
        )
    })?;
    let create = npc_controller_create(controller, controller_definition, team, identity.hero)?;
    let possession = npc_controller_possession(controller, body);
    Ok(Some((create, possession)))
}

/// Dispatch the engine `"spawned"` message (`0x0240...0013`) to an NPC body
/// script so its authored entrance clip graph activates on spawn.
pub fn queue_spawn_entrance(
    body_script: &mut ScriptComponent,
    body_entity: u32,
    frame: u32,
) -> Result<usize, InitFault> {
    body_script.queue_frame_message_from(
        frame,
        body_entity,
        SPAWN_ENTRANCE_MESSAGE,
        Variables::new(),
    )
}

/// Build a periodic moan `VoiceRequest` anchored on the unit's AI controller
/// and spoken from its body voice set (`0x141`).
pub fn build_npc_moan_request(
    body_entity: u32,
    controller_entity: u32,
    line: u64,
) -> Option<VoiceRequest> {
    if body_entity == 0 || controller_entity == 0 || line == 0 {
        return None;
    }
    Some(VoiceRequest {
        anchor: controller_entity,
        speaker: body_entity,
        stimulus: NPC_MOAN_STIMULUS,
        line,
    })
}

/// Audience selector for enemy/NPC VFX replication and presentation filtering.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VfxTeamFilter {
    /// Visible to all viewers on valid teams.
    All,
    /// Visible only to the viewer that owns/instigated the source entity.
    OwnerOnly,
    /// Visible to viewers on the same team as the source entity.
    FriendlyOnly,
    /// Visible only to viewers on the opposing team from the source entity.
    HostileOnly,
}

/// Determine whether an enemy/NPC VFX event should be shown to a viewer based
/// on team membership and explicit ownership (never leaking hostile-only or
/// owner-only cues across teams).
pub fn enemy_vfx_visible(
    owner_team: u8,
    viewer_team: u8,
    viewer_owns_source: bool,
    filter: VfxTeamFilter,
) -> bool {
    if owner_team > 1 || viewer_team > 1 {
        return false;
    }
    match filter {
        VfxTeamFilter::All => true,
        VfxTeamFilter::OwnerOnly => viewer_owns_source,
        VfxTeamFilter::FriendlyOnly => owner_team == viewer_team,
        VfxTeamFilter::HostileOnly => owner_team != viewer_team,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        script_init::{Component as ScriptComponent, MAX_INIT_WORK},
        world::{ComponentValue, Operation, WITH_PARTICIPANT, WITH_SCALE, WITH_TRANSFORM},
    };
    use serde_json::json;
    use std::sync::Arc;

    fn test_graphs(
        body_def: u64,
        ctrl_def: u64,
        hero_guid: Option<&str>,
        external_name: &str,
        ctrl_has_92: Option<bool>,
    ) -> Arc<GraphStore> {
        let mut ctrl = json!({
            "hero": null,
            "name": "",
            "manager": null,
            "weapons": [],
            "graphs": [{"graph": 1, "m_75408640": 0}],
        });
        if let Some(has_92) = ctrl_has_92 {
            ctrl["component92_present"] = json!(has_92);
        }
        let body = json!({
            "hero": hero_guid,
            "name": external_name,
            "manager": null,
            "weapons": [],
            "graphs": [{"graph": 1, "m_75408640": 0}],
        });
        let pairs = if hero_guid.is_some() {
            json!({
                "0x02E0000000000175": {
                    "body": format!("0x{body_def:016X}"),
                    "controller": format!("0x{ctrl_def:016X}")
                }
            })
        } else {
            json!({})
        };
        let bundle = json!({
            "version": 1,
            "graphs": [{
                "index": 1,
                "header": {
                    "m_nodesBitCount": 1,
                    "m_statesBitCount": 1,
                    "m_remoteSyncNodesBitCount": 1,
                    "m_syncVarsBitCount": 1
                },
                "fields": {},
                "items": 0,
                "nodes": [],
                "states": [],
                "entries": [],
                "remote": [],
                "sync_vars": [],
                "containers": {},
                "unknown_nodes": []
            }],
            "bodies": {},
            "missing": [],
            "junkenstein": {
                "pairs": pairs,
                "entities": {
                    format!("0x{body_def:016X}"): body,
                    format!("0x{ctrl_def:016X}"): ctrl
                }
            }
        });
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap())
    }

    #[test]
    fn npc_controller_create_carries_components_26_75_92_and_omits_29_44_74() {
        let hero = 0x02e0_0000_0000_0175;
        let ctrl_def = 0x0400_0000_0000_184b;
        let update = npc_controller_create(0x8000_0002, ctrl_def, 1, hero).unwrap();
        assert_eq!(update.entity, 0x8000_0002);
        let Some(Operation::Create(create)) = update.operation else {
            panic!("expected Create operation");
        };
        assert_eq!(create.definition, ctrl_def);
        assert_eq!(create.flags, WITH_TRANSFORM | WITH_SCALE);
        assert_eq!(create.flags & WITH_PARTICIPANT, 0);

        let indices: Vec<u8> = create.components.iter().map(|c| c.index).collect();
        assert_eq!(indices, vec![26, 75, 92]);

        let comp75 = create.components.iter().find(|c| c.index == 75).unwrap();
        assert_eq!(comp75.fields[0], Some(ComponentValue::Id(hero)));
        assert_eq!(comp75.fields[3], Some(ComponentValue::Id(hero)));

        let comp92 = create.components.iter().find(|c| c.index == 92).unwrap();
        assert_eq!(comp92.fields, vec![Some(ComponentValue::Id(hero))]);
    }

    #[test]
    fn npc_controller_create_rejects_zero_definition_hero_or_invalid_team() {
        assert!(npc_controller_create(0, 0x0400_0000_0000_184b, 1, 0x02e0_0000_0000_0175).is_err());
        assert!(npc_controller_create(1, 0, 1, 0x02e0_0000_0000_0175).is_err());
        assert!(npc_controller_create(1, 0x0400_0000_0000_184b, 1, 0).is_err());
        assert!(
            npc_controller_create(
                1,
                0x0400_0000_0000_184b,
                crate::game_instance::FREE_FOR_ALL_TEAM + 1,
                0x02e0_0000_0000_0175
            )
            .is_err()
        );
    }

    #[test]
    fn npc_controller_possession_update_binds_all_three_slots_to_body() {
        let update = npc_controller_possession(0x8000_0002, 0x8000_0001);
        assert_eq!(update.entity, 0x8000_0002);
        let Some(Operation::Update(components)) = update.operation else {
            panic!("expected Update operation");
        };
        assert_eq!(components.len(), 1);
        assert_eq!(components[0].index, 44);
        assert_eq!(
            components[0].fields,
            vec![Some(ComponentValue::Entity(0x8000_0001)); 3]
        );
    }

    #[test]
    fn resolve_body_hero_identity_uses_authored_external_name_without_hardcoding() {
        let body_def = 0x0400_0000_0000_16be;
        let ctrl_def = 0x0400_0000_0000_184b;
        let graphs = test_graphs(
            body_def,
            ctrl_def,
            Some("0x02E0000000000175"),
            "PSEUDO_LOC_UNIT",
            Some(true),
        );
        let identity = resolve_body_hero_identity(&graphs, body_def).unwrap();
        assert_eq!(identity.hero, 0x02e0_0000_0000_0175);
        assert_eq!(identity.external_name, "PSEUDO_LOC_UNIT");

        let missing_hero = test_graphs(body_def, ctrl_def, None, "PSEUDO_LOC_UNIT", Some(true));
        assert!(resolve_body_hero_identity(&missing_hero, body_def).is_none());
    }

    #[test]
    fn build_npc_controller_updates_requires_component92_on_controller_def() {
        let body_def = 0x0400_0000_0000_16be;
        let ctrl_def = 0x0400_0000_0000_184b;

        let ok_graphs = test_graphs(
            body_def,
            ctrl_def,
            Some("0x02E0000000000175"),
            "LOC_NAME",
            Some(true),
        );
        let (create, possession) = build_npc_controller_updates(
            &ok_graphs,
            0x8000_0002,
            0x8000_0001,
            body_def,
            ctrl_def,
            1,
        )
        .unwrap()
        .unwrap();
        assert_eq!(create.entity, 0x8000_0002);
        assert_eq!(possession.entity, 0x8000_0002);
        assert!(matches!(create.operation, Some(Operation::Create(_))));
        assert!(matches!(possession.operation, Some(Operation::Update(_))));

        let no_92 = test_graphs(
            body_def,
            ctrl_def,
            Some("0x02E0000000000175"),
            "LOC_NAME",
            Some(false),
        );
        assert!(
            build_npc_controller_updates(&no_92, 0x8000_0002, 0x8000_0001, body_def, ctrl_def, 1)
                .unwrap()
                .is_none()
        );

        let missing_hero = test_graphs(body_def, ctrl_def, None, "LOC_NAME", Some(true));
        assert!(
            build_npc_controller_updates(
                &missing_hero,
                0x8000_0002,
                0x8000_0001,
                body_def,
                ctrl_def,
                1
            )
            .is_err()
        );
        assert!(
            build_npc_controller_updates(&ok_graphs, 0x8000_0002, 0, body_def, ctrl_def, 1)
                .is_err()
        );
    }

    #[test]
    fn nameplate_settings_uses_054_004_defaults_and_validates_authored_overrides() {
        assert_eq!(NAMEPLATES_SETTINGS_GUID, 0x0540_0000_0000_0004);
        assert_eq!(
            NameplateSettings::default(),
            NameplateSettings {
                reach: 15.0,
                hold: 5.0
            }
        );
        assert_eq!(
            NameplateSettings::from_record_values(Some(22.5), Some(7.0)),
            NameplateSettings {
                reach: 22.5,
                hold: 7.0
            }
        );
        assert_eq!(
            NameplateSettings::from_record_values(Some(0.0), Some(-1.0)),
            NameplateSettings::default()
        );
        assert_eq!(
            NameplateSettings::from_record_values(Some(f64::NAN), Some(f64::INFINITY)),
            NameplateSettings::default()
        );
    }

    #[test]
    fn queue_spawn_entrance_dispatches_spawned_message_to_body_script() {
        let graphs = Arc::new(
            GraphStore::from_json(
                br#"{
                    "version": 1,
                    "missing": [],
                    "bodies": {},
                    "graphs": [{
                        "index": 900,
                        "header": {
                            "m_nodesBitCount": 1,
                            "m_statesBitCount": 1,
                            "m_remoteSyncNodesBitCount": 1,
                            "m_syncVarsBitCount": 1
                        },
                        "fields": {},
                        "items": 1,
                        "nodes": [{
                            "pos": 0,
                            "uid": 0,
                            "rid": 0,
                            "remote": -1,
                            "server_only": true,
                            "client_only": false,
                            "class": "STUStatescriptEntryGameMessage",
                            "state": null,
                            "fields": {
                                "m_gameMessage": {"m_gameMessage": "0x0240000000000013"}
                            }
                        }],
                        "states": [],
                        "entries": [0],
                        "remote": [],
                        "sync_vars": [],
                        "containers": {},
                        "unknown_nodes": []
                    }]
                }"#,
            )
            .unwrap(),
        );
        struct NullHost;
        impl crate::script_init::World for NullHost {
            fn entity_variable(
                &mut self,
                _entity: u32,
                _id: u32,
            ) -> Option<crate::script_wire::Value> {
                None
            }
            fn position(&mut self, _entity: u32) -> Option<[f64; 3]> {
                None
            }
        }
        let mut comp = ScriptComponent::start(
            graphs,
            0x8000_0001,
            Variables::new(),
            vec![crate::script_init::Root::new(1, 900)],
            10,
            &mut NullHost,
            MAX_INIT_WORK,
        )
        .unwrap();
        let queued = queue_spawn_entrance(&mut comp, 0x8000_0001, 10).unwrap();
        assert_eq!(queued, 1);
    }

    #[test]
    fn npc_moan_request_anchors_controller_and_speaks_from_body() {
        let req = build_npc_moan_request(0x8000_0001, 0x8000_0002, 0x05f0_0000_0000_1234).unwrap();
        assert_eq!(req.anchor, 0x8000_0002);
        assert_eq!(req.speaker, 0x8000_0001);
        assert_eq!(req.stimulus, NPC_MOAN_STIMULUS);
        assert_eq!(req.line, 0x05f0_0000_0000_1234);

        assert!(build_npc_moan_request(0, 0x8000_0002, 1).is_none());
        assert!(build_npc_moan_request(0x8000_0001, 0, 1).is_none());
        assert!(build_npc_moan_request(0x8000_0001, 0x8000_0002, 0).is_none());
    }

    #[test]
    fn enemy_vfx_team_ownership_filter_handles_all_relations_and_boundaries() {
        assert!(enemy_vfx_visible(1, 0, false, VfxTeamFilter::All));
        assert!(enemy_vfx_visible(1, 1, false, VfxTeamFilter::All));

        assert!(enemy_vfx_visible(1, 1, true, VfxTeamFilter::OwnerOnly));
        assert!(!enemy_vfx_visible(1, 1, false, VfxTeamFilter::OwnerOnly));
        assert!(!enemy_vfx_visible(1, 0, false, VfxTeamFilter::OwnerOnly));

        assert!(enemy_vfx_visible(1, 1, false, VfxTeamFilter::FriendlyOnly));
        assert!(!enemy_vfx_visible(1, 0, false, VfxTeamFilter::FriendlyOnly));

        assert!(enemy_vfx_visible(1, 0, false, VfxTeamFilter::HostileOnly));
        assert!(!enemy_vfx_visible(1, 1, true, VfxTeamFilter::HostileOnly));

        // Invalid/spectator team indices are rejected.
        assert!(!enemy_vfx_visible(2, 0, true, VfxTeamFilter::All));
        assert!(!enemy_vfx_visible(1, 2, true, VfxTeamFilter::All));
    }
}
