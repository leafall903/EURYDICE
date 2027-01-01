use super::*;
use crate::{
    contact_world::ContactWorld,
    game_clock::FIRST_TICK,
    game_combat::{status_scripts::StatusScriptOp, tests::fixture_bots},
    mover::VelocityChange,
    mover_settings::MoverSettings,
    script_init::{PlayScript, Site, VelocityAxis},
};

fn contract() -> Json {
    let data: Json = serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/recipient-velocity-v1.json"
    ))
    .unwrap();
    assert_eq!(data["case_id"], "recipient-velocity-v1");
    data
}

fn recipient(input: &Json, rows: &Json) -> (RoomSimulation, u32, Site, PlayScript) {
    let root = input["root"].as_u64().unwrap() as u32;
    let child = input["child"].as_u64().unwrap() as u32;
    let header = json!({
        "m_nodesBitCount":4, "m_statesBitCount":4,
        "m_remoteSyncNodesBitCount":4, "m_syncVarsBitCount":4
    });
    let bundle = json!({
        "version":1,"bodies":{},"missing":[],
        "entities":{"0x02":{"name":"Fixture","weapons":[],"graphs":[{"graph":root,"m_75408640":0}]}},
        "graphs":[
            {"index":root,"items":0,"nodes":[],"entries":[],"states":[],"remote":[],
             "sync_vars":[],"containers":{},"unknown_nodes":[],"fields":{},"header":header},
            {"index":child,"items":3,"entries":[0],"states":[],"remote":[],
             "sync_vars":[],"containers":{},"unknown_nodes":[],"fields":{},"header":header,
             "nodes":[
                {"pos":0,"uid":0,"rid":0,"remote":-1,"state":null,"client_only":false,
                 "server_only":false,"class":"STU_BB4AC733","fields":{
                    "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[1,"m_inPlug"]]}}},
                {"pos":1,"uid":1,"rid":1,"remote":-1,"state":null,"client_only":false,
                 "server_only":false,"class":"STU_FF3471E9","fields":{
                    "m_ADEB6E05":1, "m_BC5E91CF":rows,
                    "m_outPlug":{"$":"STUStatescriptOutputPlug","links":[[2,"m_inPlug"]]}}},
                {"pos":2,"uid":2,"rid":2,"remote":-1,"state":null,"client_only":false,
                 "server_only":false,"class":"STUStatescriptActionSetVar","fields":{
                    "m_ADEB6E05":1, "m_value":true,
                    "m_out_Var":{"$":"STUConfigVarDynamic","m_identifier":901,"m_60DB8F99":1}}}
             ]}
        ]
    });
    let graphs = Arc::new(GraphStore::from_json(&serde_json::to_vec(&bundle).unwrap()).unwrap());
    let codecs = Arc::new(CodecTable::from_json(r#"{"classes":{}}"#).unwrap());
    let bots = fixture_bots();
    let wire = bots[0].entity;
    let caller = Site {
        entity: bots[1].entity,
        instance: 1,
        graph: root,
        node: None,
    };
    let request = PlayScript {
        graph: child,
        source: caller.entity,
        policy: 0,
        overrides: Vec::new(),
        parameters: Vec::new(),
        auto_retire: false,
    };
    let mut room = RoomSimulation::new(bots).unwrap();
    room.enable_stock_bot_scripts(graphs, codecs, 0);
    (room, wire, caller, request)
}

#[test]
fn played_vertical_impulse_replaces_falling_speed_before_bot_integration() {
    let fixture = contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let (mut room, wire, caller, request) = recipient(input, &input["reset_and_add"]);
    let play = StatusScriptOp::Play {
        caller,
        request: &request,
    };
    assert!(room.run_status_script(wire, play).is_none());
    let state = room.state_mut(wire).unwrap().unwrap();
    let script = state.stock_script.as_ref().unwrap();
    assert_eq!(
        script.component.snapshot().unwrap().variables.get(&901),
        Some(&Value::Bool(true))
    );
    let bot = &mut state.bot;
    let settings = MoverSettings::default();
    let mut floor = |_, _, top: f64, bottom: f64| (bottom <= 0.0 && top >= 0.0).then_some(0.0);
    let world = Arc::new(ContactWorld::new(Vec::new()).unwrap());
    bot.attach_collision(&settings, Arc::clone(&world), 0x08, floor);
    bot.velocity = serde_json::from_value(input["initial_velocity"].clone()).unwrap();
    let due = FIRST_TICK + expected["scheduled_offset"].as_u64().unwrap() as u32;
    let mut reference = fixture_bots().remove(0);
    reference.attach_collision(&settings, world, 0x08, floor);
    let before_gravity = serde_json::from_value(expected["before_gravity"].clone()).unwrap();
    reference
        .queue_status_velocity_changes(vec![(due, VelocityChange::SetVelocity(before_gravity))]);
    bot.clear_script_velocity_changes();
    assert!(bot.has_combat_motion());
    assert!(
        !bot.step_combat_motion(FIRST_TICK, &settings, &mut floor)
            .unwrap()
    );
    for tick in due..=due + 1 {
        assert!(
            reference
                .step_combat_motion(tick, &settings, &mut floor)
                .unwrap()
        );
        assert!(bot.step_combat_motion(tick, &settings, &mut floor).unwrap());
        assert!(bot.position[1] > 0.0);
        assert_eq!(bot.position, reference.position);
        assert_eq!(bot.velocity, reference.velocity);
    }
}

#[test]
fn rejected_play_does_not_publish_velocity_or_follow_the_action() {
    let fixture = contract();
    let input = &fixture["input"];
    let (mut room, wire, caller, request) = recipient(input, &input["reset_and_add"]);
    let state = room.state_mut(wire).unwrap().unwrap();
    let script = state.stock_script.as_mut().unwrap();
    // As in the interval between settlement and the death callback, vitals
    // have already recorded a death even if the script has not seen it yet.
    let death = Death {
        time: 1.0,
        frame: FIRST_TICK,
        killer: caller.entity,
    };
    let damage = state.vitals.damage(200.0, death);
    assert!(damage.killed);
    script.on_damage(
        &state.vitals,
        damage.dealt,
        death,
        &script_init::HitTags::EMPTY,
    );
    assert_eq!(script.vitals().death(), Some(death));
    assert!(!script.subject_comp().dead);
    let result = script.status_script(StatusScriptOp::Play {
        caller,
        request: &request,
    });
    let reason = fixture["expected"]["dead_rejection"].as_str().unwrap();
    assert!(result.unwrap_err().contains(reason));
    assert!(script.take_velocity_changes().is_empty());
    assert!(
        !script
            .component
            .snapshot()
            .unwrap()
            .variables
            .contains_key(&901)
    );
}

#[test]
fn played_speed_resets_reach_the_recipient_in_authored_order() {
    let fixture = contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let cleared: [f64; 3] = serde_json::from_value(expected["cleared_velocity"].clone()).unwrap();
    let due = FIRST_TICK + expected["scheduled_offset"].as_u64().unwrap() as u32;
    for (name, axes) in [
        ("clear_all", &[VelocityAxis::All][..]),
        (
            "clear_split",
            &[VelocityAxis::Vertical, VelocityAxis::Horizontal][..],
        ),
    ] {
        let (mut room, wire, caller, request) = recipient(input, &input[name]);
        let state = room.state_mut(wire).unwrap().unwrap();
        let script = state.stock_script.as_mut().unwrap();
        let play = StatusScriptOp::Play {
            caller,
            request: &request,
        };
        assert_eq!(script.status_script(play).unwrap(), None);
        let changes = script.take_velocity_changes();
        let mut velocity = serde_json::from_value(input["initial_velocity"].clone()).unwrap();
        assert_eq!(changes.len(), axes.len());
        for ((frame, change), &axis) in changes.into_iter().zip(axes) {
            assert_eq!(frame, due);
            assert_eq!(change, VelocityChange::SetAxisSpeed { axis, value: 0.0 });
            assert!(!change.apply_with_jump(&mut velocity, MoverSettings::default().jump_speed));
        }
        assert_eq!(velocity, cleared);
        assert_eq!(
            script.component.snapshot().unwrap().variables.get(&901),
            Some(&Value::Bool(true))
        );
    }
}

#[test]
fn played_speed_reset_rejects_a_partial_batch_then_retries() {
    let fixture = contract();
    let input = &fixture["input"];
    let (mut room, wire, caller, request) = recipient(input, &input["clear_split"]);
    let state = room.state_mut(wire).unwrap().unwrap();
    let script = state.stock_script.as_mut().unwrap();
    let play = StatusScriptOp::Play {
        caller,
        request: &request,
    };
    let old = (FIRST_TICK, VelocityChange::HorizontalCap(4.0), false);
    script
        .ecs
        .get_mut::<ScriptMotionOutboxComponent>(script.subject)
        .unwrap()
        .velocity_changes
        .resize(MAX_INIT_WORK - 1, old);
    let reason = fixture["expected"]["batch_rejection"].as_str().unwrap();
    assert!(script.status_script(play).unwrap_err().contains(reason));
    assert!(
        !script
            .component
            .snapshot()
            .unwrap()
            .variables
            .contains_key(&901)
    );
    let prior = script.take_velocity_changes();
    assert_eq!(prior.len(), MAX_INIT_WORK - 1);
    assert!(prior.iter().all(|&entry| entry == (old.0, old.1)));
    assert_eq!(script.status_script(play).unwrap(), None);
    assert_eq!(script.take_velocity_changes().len(), 2);
    assert_eq!(
        script.component.snapshot().unwrap().variables.get(&901),
        Some(&Value::Bool(true))
    );
}

#[test]
fn vertical_clamp_keeps_signed_bounds_through_the_motion_outbox() {
    let fixture = contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let (mut room, wire, caller, request) = recipient(input, &input["signed_vertical_clamp"]);
    let state = room.state_mut(wire).unwrap().unwrap();
    let script = state.stock_script.as_mut().unwrap();
    let play = StatusScriptOp::Play {
        caller,
        request: &request,
    };
    assert_eq!(script.status_script(play).unwrap(), None);
    let due = FIRST_TICK + expected["scheduled_offset"].as_u64().unwrap() as u32;
    let changes = script.take_velocity_changes();
    assert_eq!(
        changes,
        [(
            due,
            VelocityChange::ClampAxisSpeed {
                axis: VelocityAxis::Vertical,
                min: -100.0,
                max: -4.0,
            }
        )]
    );
    let samples: [[f64; 2]; 3] =
        serde_json::from_value(expected["vertical_samples"].clone()).unwrap();
    for [before, after] in samples {
        let mut velocity = [3.0, before, -4.0];
        assert!(
            !changes[0]
                .1
                .apply_with_jump(&mut velocity, MoverSettings::default().jump_speed)
        );
        assert_eq!(velocity, [3.0, after, -4.0]);
    }
    assert_eq!(
        script.component.snapshot().unwrap().variables.get(&901),
        Some(&Value::Bool(true))
    );
}

#[test]
fn invalid_velocity_row_blocks_the_whole_play() {
    let fixture = contract();
    let input = &fixture["input"];
    for invalid in input["invalid_rows"].as_array().unwrap() {
        let mut rows = input["clear_split"].clone();
        rows[1] = invalid.clone();
        let (mut room, wire, caller, request) = recipient(input, &rows);
        let state = room.state_mut(wire).unwrap().unwrap();
        let script = state.stock_script.as_mut().unwrap();
        let play = StatusScriptOp::Play {
            caller,
            request: &request,
        };
        let reason = fixture["expected"]["batch_rejection"].as_str().unwrap();
        assert!(
            script.status_script(play).unwrap_err().contains(reason),
            "{rows}"
        );
        assert!(script.take_velocity_changes().is_empty());
        assert!(
            !script
                .component
                .snapshot()
                .unwrap()
                .variables
                .contains_key(&901)
        );
    }
}
