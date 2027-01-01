use super::*;

struct TimedWorld {
    source: u32,
    source_alive: bool,
    frame_start_ms: u64,
    changes: Vec<(u64, Option<u32>, u32, f64)>,
}

impl World for TimedWorld {
    fn entity_variable(&mut self, _: u32, _: u32) -> Option<Value> {
        None
    }
    fn position(&mut self, _: u32) -> Option<[f64; 3]> {
        None
    }
    fn combat(&self) -> Option<&dyn WorldCombat> {
        Some(self)
    }
    fn combat_mut(&mut self) -> Option<&mut dyn WorldCombat> {
        Some(self)
    }
    fn entities(&self) -> Option<&dyn WorldEntities> {
        Some(self)
    }
    fn entities_mut(&mut self) -> Option<&mut dyn WorldEntities> {
        Some(self)
    }
}
impl WorldCombat for TimedWorld {
    fn queue_modify_health_with_instigator(
        &mut self,
        _: Site,
        instigator: Option<u32>,
        target: u32,
        delta: f64,
        _: Option<[f64; 3]>,
        _: Option<u64>,
        _: HitTags,
    ) -> bool {
        self.changes
            .push((self.frame_start_ms, instigator, target, delta));
        true
    }
    fn set_combat_mod(&mut self, _site: Site, _entry: Option<CombatModEntry>) -> bool {
        false
    }
    fn set_deflect_state(&mut self, _site: Site, _state: Option<DeflectState>) -> bool {
        false
    }
    fn set_target_status(
        &mut self,
        _site: Site,
        _effect: u64,
        _targets: &[u32],
        _params: Variables,
    ) -> bool {
        false
    }
    fn set_target_aura(
        &mut self,
        _site: Site,
        _targets: &[u32],
        _effect: u64,
        _param: Option<f64>,
        _parameters: &Variables,
        _elapsed_ms: u64,
    ) -> bool {
        false
    }
    fn break_breakables_in_sphere(&mut self, _site: Site, _center: [f64; 3], _radius: f64) -> bool {
        false
    }
    fn queue_health_change(&mut self, _site: Site, _target: u32, _delta: f64) -> bool {
        false
    }
    fn cooldown_rate_modifier(&self, _site: Site) -> Option<f64> {
        None
    }

    fn can_break_breakables(&self, _site: Site) -> bool {
        false
    }
    fn emit_contact_effect(
        &mut self,
        _site: Site,
        _source: u32,
        _resource: u64,
        _targets: &[u32],
    ) -> bool {
        false
    }
    fn self_damage(&mut self, _site: Site, _amount: f64) -> bool {
        false
    }
    fn queue_health_changes(&mut self, _site: Site, _changes: &[(u32, f64)]) -> bool {
        false
    }
    fn queue_contact_damage(
        &mut self,
        _site: Site,
        _source_frame: u32,
        _damage: f64,
        _changes: &[(u32, Option<[f64; 3]>)],
    ) -> bool {
        false
    }
    fn summoner_beam_damage(&mut self, _site: Site, _target: u32, _amount: f64) -> bool {
        false
    }
    fn recharge_shields(&mut self, _site: Site, _amount: f64) -> bool {
        false
    }
    fn explosion_damage(&mut self, _site: Site, _target: u32, _amount: f64) -> bool {
        false
    }
    fn set_same_team_contact_suppressed(&mut self, _site: Site, _suppressed: bool) -> bool {
        false
    }
    fn set_outgoing_damage_filter(&mut self, _site: Site, _adjustment: Option<f64>) -> bool {
        false
    }
    fn modify_health(&mut self, _site: Site, _elapsed_ms: u64) -> bool {
        false
    }
}
impl WorldEntities for TimedWorld {
    fn entity_exists(&self, entity: u32) -> Option<bool> {
        Some(entity != self.source || self.source_alive)
    }
    fn assign_team(&mut self, _site: Site, _entity: u32, _team: i8) -> bool {
        false
    }
    fn write_foreign_entity_variable(
        &mut self,
        _site: Site,
        _target: u32,
        _variable: u32,
        _value: Value,
    ) -> bool {
        false
    }
}

#[test]
fn rejected_health_period_restores_target_array_before_the_next_tick() {
    let fixture: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/continuous-health-target-scope-v1.json"
    )))
    .unwrap();
    let input = &fixture["input"];
    let source = input["source"].as_u64().unwrap() as u32;
    let targets: [u32; 2] = serde_json::from_value(input["targets"].clone()).unwrap();
    let periods: [i64; 3] = serde_json::from_value(input["periods"].clone()).unwrap();
    let tick = fixture["expected"]["tick_ms"].as_u64().unwrap();
    let delta = fixture["expected"]["valid_delta"].as_f64().unwrap();
    let recipients = Value::Array(targets.map(Value::Entity).to_vec());
    let selection = crate::script_expr::Variable {
        scope: crate::script_expr::Scope::Instance,
        id: 411,
    };
    let authored = graph(
        41,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({
                    "m_outPlug":plug(&[(1, "m_beginPlug")], &[])
                }),
            ),
            node(
                1,
                "STUStatescriptStateModifyHealth",
                Some(0),
                json!({
                    "m_DD792FF0":3, "m_8B707686":0, "m_7B2B3F5C":1,
                    "m_FA3ECC43":var(selection.id, false), "m_95F1FB0B":var(412, false),
                    "m_modifyHealth":{
                        "$":"STUStatescriptModifyHealth", "m_93CDFD2F":0,
                        "m_amount":{"$":"STUConfigVarInt", "m_value":input["amount"]},
                        "m_loadout":{"$":"STUConfigVarLoadout", "m_loadout":"0x0B90000000000001"}
                    }
                }),
            ),
        ],
        json!([1]),
        json!([0]),
    );
    let mut root = Root::new(1, 41);
    root.variables.insert(selection.id, recipients.clone());
    root.variables.insert(412, Value::Integer(periods[0]));
    let mut world = TimedWorld {
        source,
        source_alive: true,
        frame_start_ms: 0,
        changes: Vec::new(),
    };
    let mut component = Component::start(
        Arc::new(store(vec![authored])),
        source,
        Variables::new(),
        vec![root],
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .unwrap();
    let start = component.now_ms();
    for (index, period) in periods.into_iter().enumerate() {
        component
            .set_instance_variable(1, 412, Value::Integer(period), &mut world)
            .unwrap();
        world.frame_start_ms = (index as u64 + 1) * tick;
        component
            .advance_clock(start + world.frame_start_ms, &mut world)
            .unwrap();
        assert_eq!(
            component.resolved_variable(1, selection),
            Some(recipients.clone())
        );
        if period <= 0 {
            assert!(world.changes.is_empty());
            assert!(
                component
                    .snapshot()
                    .unwrap()
                    .diagnostics
                    .iter()
                    .any(|entry| {
                        entry.issue == Issue::UnsupportedField("modify health period")
                    })
            );
        }
    }
    assert_eq!(
        world.changes,
        targets.map(|target| (3 * tick, None, target, delta))
    );
}

fn direct_self_heal_contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/continuous-self-heal-v1.json"
    )))
    .unwrap()
}

fn nested_heal_graph(input: &Json, own: Json) -> Json {
    let mut selected = input["self_fields"].clone();
    selected["m_FA3ECC43"] = var(701, false);
    selected["m_modifyHealth"]["m_amount"] =
        json!({"$":"STUConfigVarInt","m_value":input["selected_rate"]});
    selected["m_subgraphPlug"] = plug(&[(2, "m_beginPlug")], &[1]);
    graph(
        42,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1,"m_beginPlug")], &[])}),
            ),
            node(1, "STUStatescriptStateModifyHealth", Some(0), selected),
            node(2, "STUStatescriptStateModifyHealth", Some(1), own),
        ],
        json!([1, 2]),
        json!([0]),
    )
}

#[test]
fn nested_direct_self_heal_keeps_its_own_credit_and_live_rate_until_parent_exit() {
    let fixture = direct_self_heal_contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let owner = input["owner"].as_u64().unwrap() as u32;
    let other = input["other"].as_u64().unwrap() as u32;
    let tick = expected["tick_ms"].as_u64().unwrap();
    for dynamic in [false, true] {
        let mut own = input["self_fields"].clone();
        if dynamic {
            own["m_modifyHealth"]["m_amount"] = var(702, false);
        }
        let authored = nested_heal_graph(input, own);
        let (mut component, mut world) = recipient_vm(authored, owner, other);
        let id = component
            .attach_status_script(42, other, Variables::new(), &mut world)
            .unwrap();
        component
            .set_instance_variable(id, 701, Value::Entity(other), &mut world)
            .unwrap();
        let start = component.now_ms();
        for i in 1..=2 {
            let rate = if i == 1 {
                input["selected_rate"].as_i64().unwrap()
            } else {
                input["replacement_rate"].as_i64().unwrap()
            };
            component
                .set_instance_variable(id, 702, Value::Integer(rate), &mut world)
                .unwrap();
            world.frame_start_ms = i * tick;
            component
                .advance_clock(start + i * tick, &mut world)
                .unwrap();
            let changes = std::mem::take(&mut world.changes);
            assert_eq!(changes.len(), 2);
            let amount = match (dynamic, i) {
                (false, _) => "self_delta",
                (true, 1) => "selected_delta",
                (true, _) => "replacement_delta",
            };
            assert!(changes.contains(&(
                i * tick,
                Some(owner),
                owner,
                expected[amount].as_f64().unwrap()
            )));
            assert!(changes.contains(&(
                i * tick,
                Some(owner),
                other,
                expected["selected_delta"].as_f64().unwrap()
            )));
        }
        component.end_state(id, 0, &mut world).unwrap();
        component
            .advance_clock(start + 3 * tick, &mut world)
            .unwrap();
        assert!(world.changes.is_empty());
        assert!(component.snapshot().unwrap().diagnostics.is_empty());
    }
}

#[test]
fn nested_direct_self_heal_rejects_mixed_sources_damage_and_invalid_periods() {
    let fixture = direct_self_heal_contract();
    let input = &fixture["input"];
    let owner = input["owner"].as_u64().unwrap() as u32;
    let other = input["other"].as_u64().unwrap() as u32;
    for (path, value) in [
        ("/m_modifyHealth/m_724CBA57", var(701, false)),
        ("/m_modifyHealth/m_instigator", var(701, false)),
        ("/m_modifyHealth/m_93CDFD2F", json!(1)),
        ("/m_modifyHealth/m_loadout", Json::Null),
        ("/m_95F1FB0B/m_value", json!(0)),
        ("/m_7B2B3F5C", json!(0)),
    ] {
        let mut own = input["self_fields"].clone();
        *own.pointer_mut(path).unwrap() = value;
        let (mut component, mut world) = recipient_vm(nested_heal_graph(input, own), owner, other);
        let result = component.attach_status_script(42, other, Variables::new(), &mut world);
        assert!(
            matches!(&result,Err(InitFault::StatusScript{diagnostic,..})
            if diagnostic.site.node==Some(2) && matches!(diagnostic.issue, Issue::UnsupportedState(_))),
            "{path}: {result:?}"
        );
        component.advance_clock(144, &mut world).unwrap();
        assert!(world.changes.is_empty());
        assert!(component.snapshot().unwrap().instances.is_empty());
    }
}

fn recipient_heal_contract() -> Json {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-recipient-heal-v1.json"
    )))
    .unwrap()
}

fn recipient_vm(graph: Json, recipient: u32, source: u32) -> (Component, TimedWorld) {
    let mut world = TimedWorld {
        source,
        source_alive: true,
        frame_start_ms: 0,
        changes: Vec::new(),
    };
    let component = Component::start(
        Arc::new(store(vec![graph])),
        recipient,
        Variables::new(),
        Vec::new(),
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .unwrap();
    (component, world)
}

#[test]
fn shared_recipient_heal_scales_by_period_and_stops_on_detach() {
    let fixture = recipient_heal_contract();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let recipient = input["recipient"].as_u64().unwrap() as u32;
    let source = input["source"].as_u64().unwrap() as u32;
    let tick = expected["tick_ms"].as_u64().unwrap();
    for (actor, period, amount) in [
        (source, 1, "heal_per_tick"),
        (recipient, 2, "heal_with_two_second_period"),
    ] {
        let mut graph = input["bundle"]["graphs"][0].clone();
        let index = graph["index"].as_u64().unwrap() as u32;
        graph["nodes"][1]["fields"]["m_95F1FB0B"]["m_value"] = json!(period);
        let (mut component, mut world) = recipient_vm(graph, recipient, actor);
        let id = component
            .attach_status_script(index, actor, Variables::new(), &mut world)
            .unwrap();
        let start = component.now_ms();
        component
            .advance_clock(start + tick - 1, &mut world)
            .unwrap();
        assert!(world.changes.is_empty());
        for i in 1..=2 {
            world.frame_start_ms = i * tick;
            component
                .advance_clock(start + i * tick, &mut world)
                .unwrap();
        }
        let delta = expected[amount].as_f64().unwrap();
        assert_eq!(
            world.changes,
            [
                (tick, Some(actor), recipient, delta),
                (2 * tick, Some(actor), recipient, delta)
            ]
        );
        component
            .detach_status_script(id, index, &mut world)
            .unwrap();
        component
            .advance_clock(start + 4 * tick, &mut world)
            .unwrap();
        assert_eq!(world.changes.len(), 2);
        assert!(component.snapshot().unwrap().diagnostics.is_empty());
    }
}

#[test]
fn shared_recipient_heal_rejects_unproven_sources_periods_and_damage() {
    let fixture = recipient_heal_contract();
    let input = &fixture["input"];
    let recipient = input["recipient"].as_u64().unwrap() as u32;
    let source = input["source"].as_u64().unwrap() as u32;
    for (path, value, actor) in [
        (
            "/m_modifyHealth/m_instigator/m_identifier",
            json!(74),
            source,
        ),
        (
            "/m_modifyHealth/m_instigator/m_60DB8F99",
            json!(true),
            source,
        ),
        ("/m_modifyHealth/m_93CDFD2F", json!(1), source),
        ("/m_modifyHealth/m_loadout", Json::Null, source),
        ("/m_95F1FB0B/m_value", json!(0), source),
        ("/m_7B2B3F5C", json!(0), source),
        ("/m_7B2B3F5C", json!(1), 0),
    ] {
        let mut graph = input["bundle"]["graphs"][0].clone();
        let index = graph["index"].as_u64().unwrap() as u32;
        *graph["nodes"][1]["fields"].pointer_mut(path).unwrap() = value;
        let (mut component, mut world) = recipient_vm(graph, recipient, actor);
        let result = component.attach_status_script(index, actor, Variables::new(), &mut world);
        assert!(
            matches!(
                &result,
                Err(InitFault::StatusScript { diagnostic, .. })
                    if matches!(diagnostic.issue, Issue::UnsupportedState(_))
            ),
            "{path} actor={actor}: {result:?}"
        );
        component.advance_clock(128, &mut world).unwrap();
        assert!(component.snapshot().unwrap().instances.is_empty());
        assert!(world.changes.is_empty());
    }
}

#[test]
fn nested_status_refuses_an_unresolved_compound_source_without_committing_the_child() {
    let fixture: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-status-source-admission-v1.json"
    )))
    .unwrap();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let recipient = input["recipient"].as_u64().unwrap() as u32;
    let sender = input["sender"].as_u64().unwrap() as u32;
    let root = graph(
        42,
        vec![
            node(
                0,
                "STUStatescriptEntryGameMessage",
                None,
                json!({
                    "m_gameMessage":{"m_gameMessage":"0x024000000000000F"},
                    "m_B60ABDA4":var(301,false),
                    "m_params":[{"m_B5051BCE":input["optional_parameter"],"m_out_Var":var(302,false)}],
                    "m_outPlug":plug(&[(1,"m_inPlug")], &[])
                }),
            ),
            node(
                1,
                "STUStatescriptActionPlayScript",
                None,
                json!({
                    "m_script":{"$":"STU_105E1BCC","m_graph":"0x058000000000002B"},
                    "m_targets":{"$":"STU_B5A0CAF0"},
                    "m_params":[
                        {"m_B5051BCE":input["sender_parameter"],"m_value":var(301,false)},
                        {"m_B5051BCE":input["optional_parameter"],"m_value":var(302,false)}
                    ]
                }),
            ),
        ],
        json!([]),
        json!([0]),
    );
    // Both descriptors see the same application message with no extra inputs.
    // A direct entity scope is supported. A compound source still needs
    // evidence for its second operand and must not silently bind the recipient.
    for kind in ["direct_source", "compound_source"] {
        let child = graph(
            43,
            vec![
                node(
                    0,
                    "STU_BB4AC733",
                    None,
                    json!({
                        "m_params":[
                            {"m_B5051BCE":input["sender_parameter"],"m_out_Var":var(303,false)},
                            {"m_B5051BCE":input["optional_parameter"],"m_out_Var":var(304,false)}
                        ],
                        "m_outPlug":plug(&[(1,"m_beginPlug")], &[])
                    }),
                ),
                node(
                    1,
                    "STU_85124386",
                    Some(0),
                    json!({
                        "m_source":input[kind], "m_B049E822":var(305,false),
                        "m_onBeginPlug":plug(&[(2,"m_inPlug")], &[])
                    }),
                ),
                node(
                    2,
                    "STUStatescriptActionSetVar",
                    None,
                    json!({
                        "m_value":var(305,false), "m_out_Var":var(306,true)
                    }),
                ),
            ],
            json!([1]),
            json!([0]),
        );
        let mut world = TimedWorld {
            source: sender,
            source_alive: true,
            frame_start_ms: 0,
            changes: Vec::new(),
        };
        let mut component = Component::start(
            Arc::new(store(vec![root.clone(), child])),
            recipient,
            Variables::new(),
            Vec::new(),
            0,
            &mut world,
            MAX_INIT_WORK,
        )
        .unwrap();
        let result = component.attach_status_script(42, sender, Variables::new(), &mut world);
        let snapshot = component.snapshot().unwrap();
        if kind == "direct_source" {
            result.unwrap();
            assert_eq!(
                snapshot.variables[&306],
                Value::Entity(expected["direct_source_entity"].as_u64().unwrap() as u32)
            );
            assert!(snapshot.diagnostics.is_empty());
        } else {
            let Err(InitFault::StatusScript { graph, diagnostic }) = result else {
                panic!("expected a transactional status refusal, got {result:?}");
            };
            assert_eq!(graph, 42);
            assert_eq!(diagnostic.site.graph, 43);
            assert_eq!(diagnostic.site.node, Some(1));
            assert_eq!(
                diagnostic.issue,
                Issue::Expression(crate::script_expr::EvalError::UnsupportedConfig(
                    expected["unresolved_descriptor"].as_str().unwrap().into()
                ))
            );
            assert_eq!(
                snapshot.instances.len() as u64,
                expected["retained_instances_after_refusal"]
                    .as_u64()
                    .unwrap()
            );
            assert!(!snapshot.variables.contains_key(&306));
            assert!(world.changes.is_empty());
        }
    }
}

#[test]
fn timed_health_keeps_its_instigator_and_duration_after_the_source_retires() {
    let fixture: Json = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/behavior/script-timed-health-instigator-v1.json"
    )))
    .unwrap();
    let input = &fixture["input"];
    let expected = &fixture["expected"];
    let recipient = input["recipient"].as_u64().unwrap() as u32;
    let instigator = input["instigator"].as_u64().unwrap() as u32;
    let source = input["source"].as_u64().unwrap() as u32;
    let retire_at = input["source_retirement_frame"].as_u64().unwrap() as u32;
    let authored = graph(
        0x4401,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug":plug(&[(1, "m_beginPlug")], &[])}),
            ),
            node(
                1,
                "STU_85124386",
                Some(0),
                json!({
                    "m_source":{"$":"STU_111DA905", "m_81A364DE":var(40, false)},
                    "m_B049E822":var(18779, false),
                    "m_subgraphPlug":plug(&[(2, "m_beginPlug")], &[1])
                }),
            ),
            node(
                2,
                "STUStatescriptStateModifyHealth",
                Some(1),
                json!({
                    "m_DD792FF0":3, "m_8B707686":1, "m_7B2B3F5C":0,
                    "m_95F1FB0B":{"$":"STUConfigVarFloat", "m_value":input["period_seconds"]},
                    "m_modifyHealth":{
                        "$":"STUStatescriptModifyHealth", "m_93CDFD2F":1,
                        "m_amount":{"$":"STUConfigVarFloat", "m_value":input["amount"]},
                        "m_instigator":var(8049, false)
                    },
                    "m_onFinishedPlug":plug(&[(3, "m_inPlug")], &[])
                }),
            ),
            node(
                3,
                "STUStatescriptActionSetVar",
                None,
                json!({"m_out_Var":var(77, true), "m_value":true}),
            ),
        ],
        json!([1, 2]),
        json!([0]),
    );
    let mut root = Root::new(1, 0x4401);
    root.variables.insert(40, Value::Entity(source));
    root.variables.insert(8049, Value::Entity(instigator));
    let mut world = TimedWorld {
        source,
        source_alive: true,
        frame_start_ms: 0,
        changes: Vec::new(),
    };
    let mut component = Component::start(
        Arc::new(store(vec![authored])),
        recipient,
        Variables::new(),
        vec![root],
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .unwrap();
    let mut first_callback_frame = None;
    let mut last_callback_frame = None;
    for frame in 1..=input["observe_frames"].as_u64().unwrap() as u32 {
        world.frame_start_ms = u64::from(frame) * crate::script_runtime::FRAME_MS;
        world.source_alive = frame < retire_at;
        let previous = world.changes.len();
        component.advance_frame(frame, &mut world).unwrap();
        if world.changes.len() > previous {
            // advance_frame processes the whole frame, including events after
            // its start. The host callback has no separate clock argument.
            let window = (world.frame_start_ms, component.now_ms());
            first_callback_frame.get_or_insert(window);
            last_callback_frame = Some(window);
        }
    }
    assert!(!world.changes.is_empty());
    assert!(world.changes.iter().all(|&(_, credit, target, delta)| {
        credit == Some(instigator) && target == recipient && delta < 0.0
    }));
    let total: f64 = world.changes.iter().map(|change| -change.3).sum();
    assert!(
        (total - expected["total_damage"].as_f64().unwrap()).abs() < 0.001,
        "{total}"
    );
    eprintln!(
        "timed health total={total}, first callback frame={first_callback_frame:?}, last callback frame={last_callback_frame:?}"
    );
    let last = last_callback_frame.unwrap();
    assert_eq!(
        last.0,
        expected["last_callback_frame_start_ms"].as_u64().unwrap()
    );
    assert_eq!(
        last.1,
        expected["last_callback_frame_end_ms"].as_u64().unwrap()
    );
    assert!(
        (last.0..=last.1).contains(&expected["duration_ms"].as_u64().unwrap()),
        "last callback frame {last:?} must contain the authored expiry"
    );
    assert!(
        world
            .changes
            .iter()
            .any(|change| change.0 > u64::from(retire_at) * 16)
    );
    let snapshot = component.snapshot().unwrap();
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(
        snapshot.instances[&1].variables.get(&18779),
        Some(&Value::Entity(source))
    );
    assert_eq!(snapshot.variables.get(&77), Some(&Value::Bool(true)));
    assert!(!snapshot.instances[&1].states[&1].active);
}
