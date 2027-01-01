use super::{ActiveAuraStatusComponent, Control, Entity, RoomSimulation};
use crate::{
    contact_world::ContactWorld,
    game_bots::BOT_RESPAWN_TIME,
    game_clock::FIRST_TICK,
    game_combat::{PlayerBodyState, tests::fixture_bots},
    game_pools::HealthPools,
    game_replication::BodyId,
    mover::Mover,
    mover_settings::MoverSettings,
    script_codecs::CodecTable,
    script_graph::GraphStore,
    script_init::Site,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

struct Case {
    graph: u32,
    summon_definition: u64,
    duration: u32,
    player: u32,
    owner: u32,
    expected: Value,
}

fn setup() -> (RoomSimulation, Case, u32, u32) {
    let contract: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/recipient-body-retirement-v1.json"
    ))
    .unwrap();
    assert_eq!(contract["case_id"], "recipient-body-retirement-v1");
    let input = &contract["input"];
    let graph = input["graph"].as_u64().unwrap() as u32;
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{"0x02":{"name":"Recipient","weapons":[],"graphs":[]}},
        "graphs":[{"index":graph,"items":2,"entries":[0],"states":[1],"remote":[],"sync_vars":[],
            "containers":{},"fields":{},"unknown_nodes":[],
            "header":{"m_nodesBitCount":2,"m_statesBitCount":2,"m_remoteSyncNodesBitCount":2,"m_syncVarsBitCount":2},
            "nodes":[
                {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,"server_only":false,
                    "class":"STUStatescriptEntry","fields":{
                        "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_beginPlug"]]}}},
                {"pos":1,"uid":1,"rid":1,"remote":-1,"state":0,"client_only":false,"server_only":false,
                    "class":"STUStatescriptStateWait","fields":{
                        "m_2BBEEAB8":true,
                        "m_timeout":{"$":"STUConfigVarFloat","m_value":60.0}}}
            ]
        }]
    });
    let case = Case {
        graph,
        summon_definition: orpheus_core::parse_guid(input["summon_definition"].as_str().unwrap())
            .unwrap(),
        duration: input["duration_ticks"].as_u64().unwrap() as u32,
        player: input["source_wire"].as_u64().unwrap() as u32,
        owner: input["owner"].as_u64().unwrap() as u32,
        expected: contract["expected"].clone(),
    };
    let bots = fixture_bots();
    let (a, b) = (bots[0].entity, bots[1].entity);
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_stock_bot_scripts(
        Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap()),
        Arc::new(CodecTable::from_json(r#"{"classes":{}}"#).unwrap()),
        0,
    );
    (room, case, a, b)
}

impl Case {
    fn effect(&self) -> u64 {
        0x0580_0000_0000_0000 | u64::from(self.graph)
    }

    fn attach(&self, room: &mut RoomSimulation, source: u32, target: u32) -> Entity {
        let site = Site {
            entity: source,
            instance: 1,
            graph: self.graph,
            node: Some(1),
        };
        assert!(
            room.attach_aura_status_script(source, site, target, self.effect())
                .is_empty()
        );
        room.find_aura_status_entity((source, site, target, self.graph))
            .unwrap()
    }

    fn active(&self, room: &mut RoomSimulation, target: u32) -> Vec<u16> {
        let state = room.state_mut(target).unwrap().unwrap();
        let snapshot = state
            .stock_script
            .as_ref()
            .unwrap()
            .projection()
            .unwrap()
            .snapshot;
        assert!(snapshot.diagnostics.is_empty());
        snapshot
            .instances
            .iter()
            .filter_map(|(&id, instance)| {
                (instance.graph == self.graph && instance.states[&0].active).then_some(id)
            })
            .collect()
    }

    fn player_body(&self, generation: u64) -> PlayerBodyState {
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            [3.0, 0.0, 0.0],
            0,
            0x18,
        )
        .unwrap();
        PlayerBodyState::new(
            BodyId {
                entity: self.player,
                generation,
            },
            self.owner,
            0,
            0,
            0,
            mover,
            None,
            FIRST_TICK,
            None,
        )
    }
}

#[test]
fn bot_respawn_withdraws_only_the_continuous_instance_on_a_surviving_recipient() {
    let (mut room, case, source, target) = setup();
    let row = case.attach(&mut room, source, target);
    let continuous = room
        .world
        .get::<ActiveAuraStatusComponent>(row)
        .unwrap()
        .instance;
    assert!(room.attach_timed_recipient_effect(
        source,
        target,
        case.effect(),
        FIRST_TICK,
        case.duration
    ));
    let active = case.active(&mut room, target);
    assert_eq!(case.expected["initial_instances"], active.len());
    assert!(active.contains(&continuous));
    let timed = active.into_iter().find(|&id| id != continuous).unwrap();

    room.kill_bot_for_test(source, FIRST_TICK + 1, Duration::ZERO);
    let changes = room
        .respawn_due(FIRST_TICK + 189, BOT_RESPAWN_TIME)
        .unwrap();
    assert_eq!(changes.len(), 1);
    assert!(room.status_body(source).is_none());
    assert!(room.world.get::<ActiveAuraStatusComponent>(row).is_none());
    let active = case.active(&mut room, target);
    assert_eq!(case.expected["after_source_retirement"], active.len());
    assert_eq!(active, [timed]);
    let deadline = FIRST_TICK + case.duration;
    room.settle_control_scripts(deadline - 1);
    assert_eq!(case.active(&mut room, target), [timed]);
    room.settle_control_scripts(deadline);
    assert_eq!(
        case.expected["at_deadline"],
        case.active(&mut room, target).len()
    );
}

#[test]
fn retiring_summons_withdraws_continuous_effects_before_the_next_tick() {
    for projectile in [false, true] {
        let (mut room, case, owner, target) = setup();
        let source = if projectile {
            room.spawn_scripted_projectile_actor(
                owner,
                0,
                case.summon_definition,
                [0.0; 3],
                [0.0; 3],
                0,
                FIRST_TICK,
                crate::game_projectiles::ProjectileToken::server_only(1),
                None,
            )
            .unwrap()
        } else {
            let wire = crate::game_combat::deployables::next_pet_wire_id();
            room.spawn_room_pet(
                owner,
                0,
                wire,
                case.summon_definition,
                None,
                [0.0; 3],
                0,
                None,
                None,
                FIRST_TICK,
            );
            wire
        };
        let row = case.attach(&mut room, source, target);
        assert_eq!(case.attach(&mut room, source, target), row);
        let continuous = room
            .world
            .get::<ActiveAuraStatusComponent>(row)
            .unwrap()
            .instance;
        assert!(room.attach_timed_recipient_effect(
            source,
            target,
            case.effect(),
            FIRST_TICK,
            case.duration
        ));
        let active = case.active(&mut room, target);
        assert_eq!(case.expected["initial_instances"], active.len());
        let timed = active.into_iter().find(|&id| id != continuous).unwrap();
        room.retire_owner_pets_and_deployables(owner);
        assert!(room.status_body(source).is_none());
        assert!(room.world.get::<ActiveAuraStatusComponent>(row).is_none());
        assert_eq!(case.active(&mut room, target), [timed]);
        room.settle_control_scripts(FIRST_TICK + case.duration);
        assert_eq!(
            case.expected["at_deadline"],
            case.active(&mut room, target).len()
        );
    }
}

#[test]
fn swapping_a_player_on_the_same_wire_isolates_the_new_attachment_from_stale_cleanup() {
    let (mut room, case, _, target) = setup();
    let source = case.player;
    room.spawn_player_body(case.player_body(1)).unwrap();
    let old = room.status_body(source).unwrap();
    let old_row = case.attach(&mut room, source, target);
    assert!(room.swap_player_body(case.player_body(1)).is_err());
    assert_eq!(case.active(&mut room, target).len(), 1);
    room.swap_player_body(case.player_body(2)).unwrap();
    assert!(
        room.world
            .get::<ActiveAuraStatusComponent>(old_row)
            .is_none()
    );
    assert!(case.active(&mut room, target).is_empty());
    let new = room.status_body(source).unwrap();
    assert_ne!(old, new);
    let new_row = case.attach(&mut room, source, target);
    room.retire_body_status_scripts(old);
    assert_eq!(
        room.world
            .get::<ActiveAuraStatusComponent>(new_row)
            .unwrap()
            .source_body,
        new
    );
    assert_eq!(case.active(&mut room, target).len(), 1);
    assert!(room.retire_player_body(BodyId {
        entity: source,
        generation: 2
    }));
    assert!(case.active(&mut room, target).is_empty());
}

#[test]
fn failed_withdrawal_survives_source_retirement_until_the_target_is_replaced() {
    let (mut room, case, _, target) = setup();
    let player = case.player_body(1);
    let id = player.id;
    room.spawn_player_body(player).unwrap();
    let row = case.attach(&mut room, id.entity, target);
    // Model an earlier rolled-back exit. Do not retry it as the source leaves.
    room.world
        .get_mut::<ActiveAuraStatusComponent>(row)
        .unwrap()
        .retirement_failed = true;
    assert!(room.retire_player_body(id));
    room.settle_control_scripts(FIRST_TICK + 1);
    assert!(
        room.world
            .get::<ActiveAuraStatusComponent>(row)
            .unwrap()
            .retirement_failed
    );
    assert_eq!(case.active(&mut room, target).len(), 1);

    let self_row = case.attach(&mut room, target, target);
    room.attach_control_script(
        target,
        Some(case.graph),
        target,
        Control::Stun,
        FIRST_TICK,
        case.duration,
    );
    assert!(room.has_active_status_script(target, case.graph));
    let pools = HealthPools {
        health: 100.0,
        armour: 0.0,
        shields: 0.0,
    };
    room.set_practice_target_bot(
        target,
        [2.0, 0.0, 0.0],
        0.0,
        vec![(1, 2, "Target".into(), pools)],
    );
    assert!(!room.swap_practice_target_index(1, FIRST_TICK + 2));
    assert_eq!(case.active(&mut room, target).len(), 3);
    assert!(room.set_practice_target_hero(1, FIRST_TICK + 2));
    assert!(room.status_body(target).is_none());
    for entity in [row, self_row] {
        assert!(
            room.world
                .get::<ActiveAuraStatusComponent>(entity)
                .is_none()
        );
    }
    assert!(!room.has_active_status_script(target, case.graph));
}
