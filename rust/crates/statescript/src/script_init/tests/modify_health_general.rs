use super::*;

struct ModifyHealthWorld {
    changes: Vec<(Option<u32>, u32, f64)>,
}

impl World for ModifyHealthWorld {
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
}

impl WorldCombat for ModifyHealthWorld {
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
        self.changes.push((instigator, target, delta));
        true
    }
    fn set_combat_mod(&mut self, _: Site, _: Option<CombatModEntry>) -> bool {
        false
    }
    fn set_deflect_state(&mut self, _: Site, _: Option<DeflectState>) -> bool {
        false
    }
    fn set_target_status(&mut self, _: Site, _: u64, _: &[u32], _: Variables) -> bool {
        false
    }
    fn set_target_aura(
        &mut self,
        _: Site,
        _: &[u32],
        _: u64,
        _: Option<f64>,
        _: &Variables,
        _: u64,
    ) -> bool {
        false
    }
    fn break_breakables_in_sphere(&mut self, _: Site, _: [f64; 3], _: f64) -> bool {
        false
    }
    fn queue_health_change(&mut self, _: Site, _: u32, _: f64) -> bool {
        false
    }
    fn cooldown_rate_modifier(&self, _: Site) -> Option<f64> {
        None
    }
    fn can_break_breakables(&self, _: Site) -> bool {
        false
    }
    fn emit_contact_effect(&mut self, _: Site, _: u32, _: u64, _: &[u32]) -> bool {
        false
    }
    fn self_damage(&mut self, _: Site, _: f64) -> bool {
        false
    }
    fn queue_health_changes(&mut self, _: Site, _: &[(u32, f64)]) -> bool {
        false
    }
    fn queue_contact_damage(
        &mut self,
        _: Site,
        _: u32,
        _: f64,
        _: &[(u32, Option<[f64; 3]>)],
    ) -> bool {
        false
    }
    fn summoner_beam_damage(&mut self, _: Site, _: u32, _: f64) -> bool {
        false
    }
    fn recharge_shields(&mut self, _: Site, _: f64) -> bool {
        false
    }
    fn explosion_damage(&mut self, _: Site, _: u32, _: f64) -> bool {
        false
    }
    fn set_same_team_contact_suppressed(&mut self, _: Site, _: bool) -> bool {
        false
    }
    fn set_outgoing_damage_filter(&mut self, _: Site, _: Option<f64>) -> bool {
        false
    }
    fn modify_health(&mut self, _: Site, _: u64) -> bool {
        false
    }
}

fn start_with_targets(
    authored: Json,
    source: u32,
    targets: Vec<u32>,
    amount: Option<Value>,
) -> (Component, ModifyHealthWorld) {
    let mut root = Root::new(1, 0x5501);
    root.variables.insert(
        468,
        Value::Array(targets.into_iter().map(Value::Entity).collect()),
    );
    if let Some(value) = amount {
        root.variables.insert(500, value);
    }
    let mut world = ModifyHealthWorld {
        changes: Vec::new(),
    };
    let component = Component::start(
        Arc::new(store(vec![authored])),
        source,
        Variables::new(),
        vec![root],
        0,
        &mut world,
        MAX_INIT_WORK,
    )
    .expect("component start");
    (component, world)
}

#[test]
fn one_shot_modify_health_applies_to_all_targets_in_list_and_finishes() {
    let authored = graph(
        0x5501,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug": plug(&[(1, "m_beginPlug")], &[])}),
            ),
            node(
                1,
                "STUStatescriptStateModifyHealth",
                Some(0),
                json!({
                    "m_7B2B3F5C": 0,
                    "m_8B707686": 1,
                    "m_FA3ECC43": var(468, false),
                    "m_modifyHealth": {
                        "$": "STUStatescriptModifyHealth",
                        "m_93CDFD2F": 1,
                        "m_amount": {"$": "STUConfigVarFloat", "m_value": 25.0}
                    },
                    "m_onFinishedPlug": plug(&[(2, "m_inPlug")], &[])
                }),
            ),
            node(
                2,
                "STUStatescriptActionSetVar",
                None,
                json!({"m_out_Var": var(77, true), "m_value": true}),
            ),
        ],
        json!([1]),
        json!([0]),
    );
    let (_component, world) = start_with_targets(authored, 10, vec![21, 22], None);
    assert_eq!(world.changes.len(), 2);
    assert_eq!(world.changes[0], (None, 21, -25.0));
    assert_eq!(world.changes[1], (None, 22, -25.0));
    let snapshot = _component.snapshot().expect("snapshot");
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(snapshot.variables.get(&77), Some(&Value::Bool(true)));
}

#[test]
fn lasting_modify_health_heals_and_damages_multi_target_lists_over_time() {
    for (behavior, expected_sign) in [(0, 1.0), (1, -1.0)] {
        let authored = graph(
            0x5501,
            vec![
                node(
                    0,
                    "STUStatescriptEntry",
                    None,
                    json!({"m_outPlug": plug(&[(1, "m_beginPlug")], &[])}),
                ),
                node(
                    1,
                    "STUStatescriptStateModifyHealth",
                    Some(0),
                    json!({
                        "m_7B2B3F5C": 1,
                        "m_8B707686": 0,
                        "m_FA3ECC43": var(468, false),
                        "m_95F1FB0B": {"$": "STUConfigVarFloat", "m_value": 1.0},
                        "m_modifyHealth": {
                            "$": "STUStatescriptModifyHealth",
                            "m_93CDFD2F": behavior,
                            "m_amount": {"$": "STUConfigVarFloat", "m_value": 50.0}
                        }
                    }),
                ),
            ],
            json!([1]),
            json!([0]),
        );
        let (mut component, mut world) = start_with_targets(authored, 10, vec![31, 32], None);
        let start = component.now_ms();
        component
            .advance_clock(start + 100, &mut world)
            .expect("advance clock");
        assert_eq!(world.changes.len(), 2);
        for (index, &target) in [31u32, 32u32].iter().enumerate() {
            assert_eq!(world.changes[index].1, target);
            assert!(
                (world.changes[index].2 - expected_sign * 5.0).abs() < 0.01,
                "behavior={behavior} delta={}",
                world.changes[index].2
            );
        }
        let snapshot = component.snapshot().expect("snapshot");
        assert!(
            snapshot.diagnostics.is_empty(),
            "{:?}",
            snapshot.diagnostics
        );
    }
}

#[test]
fn spread_once_distributes_total_across_multiple_targets_and_finishes() {
    let authored = graph(
        0x5501,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug": plug(&[(1, "m_beginPlug")], &[])}),
            ),
            node(
                1,
                "STUStatescriptStateModifyHealth",
                Some(0),
                json!({
                    "m_7B2B3F5C": 0,
                    "m_8B707686": 1,
                    "m_FA3ECC43": var(468, false),
                    "m_95F1FB0B": {"$": "STUConfigVarFloat", "m_value": 0.5},
                    "m_modifyHealth": {
                        "$": "STUStatescriptModifyHealth",
                        "m_93CDFD2F": 0,
                        "m_amount": {"$": "STUConfigVarFloat", "m_value": 60.0}
                    },
                    "m_onFinishedPlug": plug(&[(2, "m_inPlug")], &[])
                }),
            ),
            node(
                2,
                "STUStatescriptActionSetVar",
                None,
                json!({"m_out_Var": var(78, true), "m_value": true}),
            ),
        ],
        json!([1]),
        json!([0]),
    );
    let (mut component, mut world) = start_with_targets(authored, 10, vec![41, 42], None);
    for frame in 1..=40u32 {
        component.advance_frame(frame, &mut world).expect("advance");
    }
    let total_41: f64 = world
        .changes
        .iter()
        .filter(|c| c.1 == 41)
        .map(|c| c.2)
        .sum();
    let total_42: f64 = world
        .changes
        .iter()
        .filter(|c| c.1 == 42)
        .map(|c| c.2)
        .sum();
    assert!((total_41 - 60.0).abs() < 0.05, "total_41={total_41}");
    assert!((total_42 - 60.0).abs() < 0.05, "total_42={total_42}");
    let snapshot = component.snapshot().expect("snapshot");
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(snapshot.variables.get(&78), Some(&Value::Bool(true)));
}

#[test]
fn non_finite_modify_health_amount_reports_diagnostic_instead_of_zero_heal() {
    let authored = graph(
        0x5501,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug": plug(&[(1, "m_beginPlug")], &[])}),
            ),
            node(
                1,
                "STUStatescriptStateModifyHealth",
                Some(0),
                json!({
                    "m_7B2B3F5C": 0,
                    "m_8B707686": 1,
                    "m_FA3ECC43": var(468, false),
                    "m_modifyHealth": {
                        "$": "STUStatescriptModifyHealth",
                        "m_93CDFD2F": 0,
                        "m_amount": var(500, false)
                    }
                }),
            ),
        ],
        json!([1]),
        json!([0]),
    );
    let (component, world) =
        start_with_targets(authored, 10, vec![51], Some(Value::Float(f64::NAN)));
    assert!(world.changes.is_empty());
    let snapshot = component.snapshot().expect("snapshot");
    assert!(
        snapshot
            .diagnostics
            .iter()
            .any(|entry| entry.issue == Issue::UnsupportedField("modify health amount")),
        "expected amount diagnostic, got {:?}",
        snapshot.diagnostics
    );
}
