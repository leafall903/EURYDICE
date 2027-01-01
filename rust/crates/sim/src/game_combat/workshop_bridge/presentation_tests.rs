use std::{collections::BTreeMap, sync::Arc};

use orpheus_workshop::{ScriptName, ScriptNameUse, ScriptNames, WorkshopValue, parse_workshop};

use crate::{
    contact_world::ContactWorld,
    game_combat::{PlayerBodyState, RoomSimulation},
    game_replication::BodyId,
    mover::Mover,
    mover_settings::MoverSettings,
};

fn add_player(room: &mut RoomSimulation, owner: u32, slot: u8, generation: u32) {
    let mover = Mover::new(
        MoverSettings::default(),
        Arc::new(ContactWorld::new(Vec::new()).expect("contact world")),
        [f64::from(slot), 0.0, 0.0],
        0,
        8,
    )
    .expect("player mover");
    let id = BodyId {
        entity: 0xa000_0100 + 16 * generation + owner,
        generation: u64::from(generation),
    };
    let state = PlayerBodyState::new(id, owner, slot, 0, 1, mover, None, 1, None);
    room.spawn_player_body(state).expect("player");
}

fn room_with_script(script: &str) -> RoomSimulation {
    let program = parse_workshop(script).expect("parse fixture");
    assert_eq!(program.unknown_summary_line(), None);
    let mut room = RoomSimulation::new(Vec::new()).expect("room");
    room.attach_workshop_program(program);
    add_player(&mut room, 71, 0, 1);
    add_player(&mut room, 72, 1, 1);
    room
}

// Exercise the normal localized input route with a small synthetic script dictionary.
fn localized(script: &str, extra: &[(&str, &str, ScriptNameUse)]) -> String {
    use ScriptNameUse::{Block, Call, Plain};
    let mut zh = script.to_owned();
    let mut names = Vec::new();
    for &(word, english, usage) in [
        ("规则", "rule", Block),
        ("动作", "actions", Block),
        ("事件", "event", Block),
        ("持续 - 每名玩家", "Ongoing - Each Player", Plain),
        ("事件玩家", "Event Player", Plain),
        ("最后创建的实体", "Last Created Entity", Plain),
        ("上一个文本ID", "Last Text ID", Plain),
        ("创建效果", "Create Effect", Call),
        ("消除效果", "Destroy Effect", Call),
        ("创建HUD文本", "Create HUD Text", Call),
        ("消除HUD文本", "Destroy HUD Text", Call),
        ("等待", "Wait", Call),
        ("无视条件", "Ignore Condition", Plain),
        ("设置玩家变量", "Set Player Variable", Call),
    ]
    .iter()
    .chain(extra)
    {
        zh = zh.replace(english, word);
        names.push(ScriptName {
            name: word.into(),
            english: english.into(),
            r#use: usage,
        });
    }
    assert_ne!(zh, script);
    ScriptNames::new(BTreeMap::from([("zhCN".into(), names)]))
        .to_english(&zh)
        .into_owned()
}

#[test]
fn waiting_players_destroy_their_own_objects_without_overwriting_global_handles() {
    #[derive(serde::Deserialize)]
    struct Case {
        schema: u8,
        script: Vec<String>,
        created_tick: u32,
        resumed_tick: u32,
        global: [u32; 2],
        first: [u32; 2],
        second: [u32; 2],
        remaining_marks: Vec<u32>,
        remaining_texts: Vec<u32>,
    }
    let case: Case = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-player-handles-v1.json"
    ))
    .expect("handles contract");
    assert_eq!(case.schema, 1);
    let en = case.script.join("\n");
    for script in [&en, &localized(&en, &[])] {
        let mut room = room_with_script(script);
        room.step_workshop_tick(case.created_tick);
        let vm = room.workshop_vm().expect("script");
        assert_eq!(vm.mark_views().len(), 3);
        assert_eq!(vm.hud_views().len(), 3);
        assert_eq!(vm.status().pending_waits, 3);
        assert_eq!(vm.player_var(71, "E"), None);
        room.step_workshop_tick(case.resumed_tick);
        let vm = room.workshop_vm().expect("resumed");
        for (player, [entity, text]) in [(71, case.first), (72, case.second)] {
            assert_eq!(vm.player_var(player, "Before"), Some(&WorkshopValue::Null));
            assert_eq!(
                vm.player_var(player, "Prior"),
                Some(&WorkshopValue::Number(0.0))
            );
            assert_eq!(
                vm.player_var(player, "E"),
                Some(&WorkshopValue::Entity(entity))
            );
            assert_eq!(
                vm.player_var(player, "T"),
                Some(&WorkshopValue::Number(f64::from(text)))
            );
        }
        assert_eq!(
            vm.global_var("E"),
            Some(&WorkshopValue::Entity(case.global[0]))
        );
        assert_eq!(
            vm.global_var("T"),
            Some(&WorkshopValue::Number(f64::from(case.global[1])))
        );
        assert_eq!(
            vm.mark_views().iter().map(|m| m.id).collect::<Vec<_>>(),
            case.remaining_marks
        );
        assert_eq!(
            vm.hud_views().iter().map(|m| m.id).collect::<Vec<_>>(),
            case.remaining_texts
        );
    }
}

#[test]
fn a_reoccupied_owner_leaves_once_before_the_new_player_joins() {
    let mut room = room_with_script(
        r#"
        rule("join") { event { Player Joined Match; } actions {
            Set Player Variable(Event Player, Before, Last Text ID);
            Create HUD Text(Event Player, Null, Null, "seat");
            Wait(0.016, Ignore Condition); Destroy HUD Text(Last Text ID);
        } }
        rule("leave") { event { Player Left Match; } actions {
            Global.Left += 1; Global.Old = Last Text ID;
        } }
    "#,
    );
    room.step_workshop_tick(6);
    assert!(room.retire_player_owner(71).is_some());
    assert!(room.retire_player_owner(71).is_none());
    add_player(&mut room, 71, 0, 2);
    room.step_workshop_tick(7);
    let vm = room.workshop_vm().expect("replacement");
    assert_eq!(vm.global_var("Left"), Some(&WorkshopValue::Number(1.0)));
    assert_eq!(vm.global_var("Old"), Some(&WorkshopValue::Number(1.0)));
    assert_eq!(
        vm.player_var(71, "Before"),
        Some(&WorkshopValue::Number(0.0))
    );
    assert_eq!(vm.hud_texts().keys().copied().collect::<Vec<_>>(), [3]);
    room.step_workshop_tick(8);
    assert!(
        room.workshop_vm()
            .expect("after wait")
            .hud_texts()
            .is_empty()
    );
    room.attach_workshop_program(
        parse_workshop(
            "rule(\"new\") { event { Ongoing - Global; } actions { Global.X = Last Text ID; } }",
        )
        .expect("new script"),
    );
    room.step_workshop_tick(9);
    assert_eq!(
        room.workshop_vm().expect("new").global_var("X"),
        Some(&WorkshopValue::Number(0.0))
    );
}

#[test]
fn beams_refresh_both_endpoints_and_filter_each_room_viewer() {
    #[derive(serde::Deserialize)]
    struct Case {
        schema: u8,
        script: Vec<String>,
        initial: [[f64; 3]; 2],
        moved: [[f64; 3]; 2],
        colors: [[u8; 4]; 2],
    }
    let case: Case = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-beam-view-v1.json"
    ))
    .expect("beam contract");
    assert_eq!(case.schema, 1);
    let mut room = room_with_script(&case.script.join("\n"));
    room.player_body_by_owner_mut(72).expect("B").team = 1;
    room.step_workshop_tick(1);
    let a = room.workshop_hud();
    assert_eq!(a, room.workshop_hud_for(71));
    assert_eq!(a.marks.len(), 2);
    for mark in &a.marks {
        assert_eq!([mark.position, mark.end.expect("end")], case.initial);
        assert_eq!(mark.color, case.colors[0]);
    }
    assert!(room.workshop_hud_for(72).marks.is_empty());
    assert!(room.workshop_hud_for(73).marks.is_empty());
    room.player_body_by_owner_mut(71).expect("A").team = 1;
    room.player_body_by_owner_mut(72).expect("B").team = 0;
    add_player(&mut room, 73, 2, 1);
    room.step_workshop_tick(2);
    let a = room.workshop_hud_for(71);
    assert_eq!(a.marks.len(), 1);
    assert_eq!(a.marks[0].effect, "grapple beam");
    assert_eq!(
        [a.marks[0].position, a.marks[0].end.expect("fixed end")],
        case.initial
    );
    assert_eq!(a.marks[0].color, case.colors[0]);
    for owner in [72, 73] {
        let view = room.workshop_hud_for(owner);
        assert_eq!(view.marks.len(), 1);
        let beam = &view.marks[0];
        assert_eq!(beam.effect, "good beam");
        assert_eq!([beam.position, beam.end.expect("moving end")], case.moved);
        assert_eq!(beam.color, case.colors[1]);
        let encoded = serde_json::to_value(&view).expect("observer output");
        assert_eq!(encoded["marks"][0]["end"], serde_json::json!(case.moved[1]));
        assert!(encoded["marks"][0].get("audience").is_none());
    }
    room.step_workshop_tick(3);
    assert!(room.workshop_hud_for(72).marks.is_empty());
    assert_eq!(room.workshop_hud_for(71).marks.len(), 1);
    room.step_workshop_tick(4);
    assert!(
        room.workshop_vm()
            .expect("after cleanup")
            .mark_views()
            .is_empty()
    );
}

#[test]
fn a_departed_beam_target_does_not_reappear_at_the_origin_or_on_a_reused_seat() {
    let mut room = room_with_script(
        r#"
        rule("follow") { event { Ongoing - Global; } actions {
            Create Beam Effect(All Players(All Teams), Bad Beam, Players In Slot(0, Team 1),
                Players In Slot(1, Team 1), Color(Blue), Visible To and Position);
        } }
    "#,
    );
    room.step_workshop_tick(1);
    assert_eq!(room.workshop_hud().marks[0].end, Some([1.0, 0.0, 0.0]));
    assert!(room.retire_player_owner(72).is_some());
    add_player(&mut room, 72, 1, 2);
    room.step_workshop_tick(2);
    assert!(room.workshop_hud().marks.is_empty());
    room.step_workshop_tick(6);
    assert!(room.workshop_hud().marks.is_empty());
}

#[test]
fn icons_follow_the_target_but_only_reach_current_viewers_and_delete_by_class() {
    #[derive(serde::Deserialize)]
    struct Case {
        schema: u8,
        script: Vec<String>,
        point: [f64; 3],
        moved: [f64; 3],
        kind: String,
        color: [u8; 4],
    }
    let case: Case = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-icon-view-v1.json"
    ))
    .expect("icon contract");
    assert_eq!(case.schema, 1);
    let en = case.script.join("\n");
    use ScriptNameUse::{Call, Plain};
    let zh = localized(
        &en,
        &[
            ("创建图标", "Create Icon", Call),
            ("消除图标", "Destroy Icon", Call),
            ("消除所有图标", "Destroy All Icons", Plain),
            ("箭头：向下", "Arrow: Down", Plain),
            ("剧毒2", "Poison 2", Plain),
        ],
    );
    for script in [en, zh] {
        let mut room = room_with_script(&script);
        room.step_workshop_tick(6);
        let initial = room.workshop_hud();
        assert_eq!(initial.marks.len(), 4);
        let arrow = &initial.marks[2];
        assert_eq!(arrow.position, [1.0, 0.0, 0.0]);
        assert_eq!(arrow.icon.as_deref(), Some(case.kind.as_str()));
        assert!(arrow.offscreen);
        assert_eq!(arrow.color, case.color);
        let static_icon = &initial.marks[3];
        assert_eq!(static_icon.icon.as_deref(), Some("poison 2"));
        assert_eq!(static_icon.position, case.point);
        assert!(!static_icon.offscreen);

        room.player_body_by_owner_mut(71).expect("viewer").team = 1;
        room.player_body_by_owner_mut(72).expect("target").mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).expect("contact world")),
            case.moved,
            0,
            8,
        )
        .expect("moved");
        room.step_workshop_tick(7);
        let hidden = room.workshop_hud_for(71);
        assert!(hidden.marks.iter().all(|v| v.icon.is_none()));
        let target = room.workshop_hud_for(72);
        assert_eq!(target.marks[2].position, case.moved);
        assert_eq!(target.marks[3].position, case.point);
        room.step_workshop_tick(8);
        let after = room.workshop_hud_for(72);
        assert_eq!(after.marks.len(), 3);
        assert_eq!(after.marks[2].id, static_icon.id);
        room.step_workshop_tick(9);
        let remaining = room.workshop_hud_for(72);
        assert_eq!(remaining.marks.len(), 2);
        assert_eq!(remaining.marks[0].effect, "sphere");
        assert_eq!(remaining.marks[1].text, "near");
    }
}

#[test]
fn an_unknown_icon_is_diagnosed_and_a_reused_seat_cannot_take_over_an_attachment() {
    let program = parse_workshop(r#"
        rule("bad") { event { Ongoing - Global; } actions {
            Create Icon(Local Player, Local Player, Not A Symbol, None, Color(Red), True);
        } }
        rule("ok") { event { Ongoing - Global; } actions {
            Create Icon(Local Player, Players In Slot(1, Team 1), Flag, Visible To and Position, Color(Blue), True);
            Create Effect(Local Player, Sphere, Color(White), Vector(0,1,2), 1, None);
            Create HUD Text(Local Player, Null, Null, "kept");
        } }
    "#).expect("invalid enum stays local to the rule");
    assert_eq!(program.unknown_names.get("icon: not a symbol"), Some(&1));
    let mut room = RoomSimulation::new(Vec::new()).expect("room");
    room.attach_workshop_program(program);
    add_player(&mut room, 71, 0, 1);
    add_player(&mut room, 72, 1, 1);
    room.step_workshop_tick(6);
    assert_eq!(room.workshop_hud().marks.len(), 2);
    assert!(room.retire_player_owner(72).is_some());
    add_player(&mut room, 72, 1, 2);
    for tick in 7..=12 {
        room.step_workshop_tick(tick);
        let overlay = room.workshop_hud();
        assert_eq!(overlay.marks.len(), 1);
        assert_eq!(overlay.marks[0].effect, "sphere");
        assert_eq!(overlay.texts[0].text, "kept");
    }
}

#[derive(serde::Deserialize)]
struct ProgressCase {
    schema: u8,
    unit: String,
    script: Vec<String>,
    initial: [f64; 2],
    updated: [f64; 2],
    colors: [[u8; 4]; 2],
    limits: Vec<(String, f64)>,
}

fn progress_case() -> ProgressCase {
    let case: ProgressCase = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-progress-view-v1.json"
    ))
    .expect("progress contract");
    assert_eq!(case.schema, 1);
    assert_eq!(case.unit, "percent");
    case
}

#[test]
fn progress_views_use_scoped_text_ids_and_delete_by_class_in_both_languages() {
    use ScriptNameUse::{Call, Plain};
    let case = progress_case();
    let en = case.script.join("\n");
    let zh = localized(
        &en,
        &[
            ("创建进度条HUD文本", "Create Progress Bar HUD Text", Call),
            (
                "创建进度条地图文本",
                "Create Progress Bar In-World Text",
                Call,
            ),
            ("消除进度条HUD文本", "Destroy Progress Bar HUD Text", Call),
            (
                "消除进度条地图文本",
                "Destroy Progress Bar In-World Text",
                Call,
            ),
            (
                "消除所有进度条HUD文本",
                "Destroy All Progress Bar HUD Text",
                Plain,
            ),
            (
                "消除所有进度条地图文本",
                "Destroy All Progress Bar In-World Text",
                Plain,
            ),
            ("可见，值和颜色", "Visible To, Values, and Color", Plain),
        ],
    );
    for script in [en, zh] {
        let mut room = room_with_script(&script);
        for tick in [6, 7] {
            room.step_workshop_tick(tick);
            for (slot, owner) in [71, 72].into_iter().enumerate() {
                let overlay = room.workshop_hud_for(owner);
                assert_eq!(overlay.texts.len(), 2);
                assert_eq!(overlay.marks.len(), 2);
                let hud = overlay
                    .texts
                    .iter()
                    .find(|t| t.progress.is_some())
                    .expect("HUD progress");
                let world = overlay
                    .marks
                    .iter()
                    .find(|m| m.progress.is_some())
                    .expect("world progress");
                let vm = room.workshop_vm().expect("script");
                assert_eq!(
                    vm.player_var(owner, "Hud"),
                    Some(&WorkshopValue::Number(f64::from(hud.id)))
                );
                assert_eq!(
                    vm.player_var(owner, "World"),
                    Some(&WorkshopValue::Number(f64::from(world.id)))
                );
                assert_ne!(hud.id, world.id);
                let value = if tick == 6 {
                    case.initial[slot]
                } else {
                    case.updated[slot]
                };
                assert_eq!(hud.progress, Some(value));
                assert_eq!(hud.text, format!("live {value}"));
                assert_eq!(hud.bar_color, Some(case.colors[(tick - 6) as usize]));
                assert_eq!(world.progress, Some(case.initial[slot]));
                assert_eq!(world.bar_color, Some(case.colors[0]));
                assert_eq!(world.scale, 2.0);
                assert_eq!(world.text, "fixed");
            }
        }
        room.step_workshop_tick(8);
        for owner in [71, 72] {
            let overlay = room.workshop_hud_for(owner);
            assert_eq!(overlay.texts.len(), 1);
            assert_eq!(overlay.texts[0].text, "ordinary");
            assert_eq!(overlay.marks.len(), 2);
        }
        room.step_workshop_tick(9);
        let last = room.workshop_hud();
        assert_eq!(last.texts.len(), 1);
        assert_eq!(last.marks.len(), 1);
        assert_eq!(last.marks[0].text, "near");
        room.attach_workshop_program(parse_workshop("rule(\"new\") { event { Ongoing - Global; } actions { Global.X = Last Text ID; } }").expect("new script"));
        room.step_workshop_tick(10);
        let new = room.workshop_hud();
        assert!(new.texts.is_empty() && new.marks.is_empty());
    }
}

#[test]
fn progress_clamps_only_the_view_and_single_deletion_keeps_ordinary_text() {
    for (input, expected) in progress_case().limits {
        let mut room = room_with_script(&format!(
            r#"
            rule("limits") {{ event {{ Ongoing - Global; }} actions {{
                Global.P = {input};
                Create Progress Bar HUD Text(Local Player, Global.P, Null, Left, 0, Color(Red), Color(White), Values);
                Global.H = Last Text ID;
                Create Progress Bar In-World Text(Local Player, Global.P, Null, Vector(1,2,3), 1, Do Not Clip, Color(Red), Color(White), Values);
                Global.W = Last Text ID;
                Destroy All HUD Text; Destroy All In-World Text;
                Wait(0.016, Ignore Condition);
                Create HUD Text(Local Player, Null, Null, "kept");
                Destroy Progress Bar HUD Text(Global.H); Destroy Progress Bar In-World Text(Global.W);
            }} }}
        "#
        ));
        room.step_workshop_tick(5);
        let view = room.workshop_hud();
        assert_eq!(view.texts[0].progress, Some(expected));
        assert_eq!(view.marks[0].progress, Some(expected));
        let raw = input
            .parse::<f64>()
            .map_or(WorkshopValue::Null, WorkshopValue::Number);
        assert_eq!(
            room.workshop_vm().expect("script").global_var("P"),
            Some(&raw)
        );
        room.step_workshop_tick(6);
        let after = room.workshop_hud();
        assert_eq!(after.texts.len(), 1);
        assert_eq!(after.texts[0].text, "kept");
        assert!(after.marks.is_empty());
    }
}

#[test]
fn departing_players_lose_cached_eyes_frozen_audiences_and_attached_marks_immediately() {
    #[derive(serde::Deserialize)]
    struct Case {
        departure: Vec<String>,
    }
    let case: Case = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-player-handles-v1.json"
    ))
    .expect("departure contract");
    let mut room = room_with_script(&case.departure.join("\n"));
    room.step_workshop_tick(6);
    let initial = room.workshop_hud();
    assert_eq!(initial.marks.len(), 2);
    assert_eq!(initial.texts.len(), 2);
    assert!(initial.eye.is_some());
    let other_eye = room.workshop_hud_for(72).eye;
    assert_ne!(other_eye, initial.eye);

    assert!(room.retire_player_owner(71).is_some());
    assert_eq!(room.workshop_hud_for(71), Default::default());
    let other = room.workshop_hud();
    assert_eq!(other.eye, other_eye);
    assert!(other.marks.is_empty());
    assert_eq!(other.texts.len(), 1);
    assert_eq!(other.texts[0].text, "original roster");
    add_player(&mut room, 71, 0, 2);
    assert_eq!(room.workshop_hud_for(71), Default::default());
    assert_eq!(room.workshop_hud(), other);
    for tick in 7..=12 {
        room.step_workshop_tick(tick);
        let replacement = room.workshop_hud_for(71);
        assert!(replacement.eye.is_some());
        assert!(replacement.texts.is_empty() && replacement.marks.is_empty());
        assert_eq!(room.workshop_hud_for(72), other);
    }
}

#[test]
fn dual_endpoint_beam_lifecycle_fixture_preserves_ids_and_retires_cleanly() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        schema_version: u8,
        script: Vec<String>,
    }
    let case: Fixture = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-beam-v1.json"
    ))
    .expect("dual-endpoint beam fixture");
    assert_eq!(case.schema_version, 1);
    let mut room = room_with_script(&case.script.join("\n"));
    add_player(&mut room, 73, 2, 1);
    room.player_body_by_owner_mut(73).unwrap().team = 1;

    // Tick 1: both beams created with distinct stable IDs.
    room.step_workshop_tick(1);
    let dyn_id = match room.workshop_vm().unwrap().global_var("DynamicId") {
        Some(WorkshopValue::Entity(id)) => *id,
        other => panic!("expected entity id for DynamicId, got {other:?}"),
    };
    let frz_id = match room.workshop_vm().unwrap().global_var("FrozenId") {
        Some(WorkshopValue::Entity(id)) => *id,
        other => panic!("expected entity id for FrozenId, got {other:?}"),
    };
    assert_ne!(dyn_id, frz_id);
    assert_eq!(room.workshop_hud_for(71).marks.len(), 2);
    assert_eq!(room.workshop_hud_for(72).marks.len(), 2);
    // Player 73 is on Team 2, so only sees the All Players frozen beam.
    assert_eq!(room.workshop_hud_for(73).marks.len(), 1);
    assert_eq!(room.workshop_hud_for(73).marks[0].id, frz_id);

    // Move both endpoints on tick 2: dynamic beam updates both ends, frozen beam stays fixed.
    let initial_dyn = room.workshop_hud_for(71).marks[0].position;
    let initial_end = room.workshop_hud_for(71).marks[0].end.unwrap();
    let move_to = |room: &mut RoomSimulation, owner: u32, pos: [f64; 3]| {
        room.player_body_by_owner_mut(owner).unwrap().mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).expect("contact world")),
            pos,
            0,
            8,
        )
        .expect("moved");
    };
    move_to(&mut room, 71, [4.0, 1.0, 0.0]);
    move_to(&mut room, 72, [8.0, 2.0, 0.0]);
    room.step_workshop_tick(2);
    let dyn_mark = room
        .workshop_hud_for(71)
        .marks
        .into_iter()
        .find(|m| m.id == dyn_id)
        .expect("dynamic beam keeps its ID");
    assert_eq!(dyn_mark.position, [4.0, 1.0, 0.0]);
    assert_eq!(dyn_mark.end, Some([8.0, 2.0, 0.0]));
    let frz_mark = room
        .workshop_hud_for(73)
        .marks
        .into_iter()
        .find(|m| m.id == frz_id)
        .expect("frozen beam keeps its ID");
    assert_eq!(frz_mark.position, initial_dyn);
    assert_eq!(frz_mark.end, Some(initial_end));

    // Tick 4 executes explicit Destroy Effect(FrozenId), leaving DynamicId alive.
    for tick in 3..=5 {
        room.step_workshop_tick(tick);
    }
    assert!(
        room.workshop_hud_for(73).marks.is_empty(),
        "explicit destroy must tear down frozen beam"
    );
    assert!(
        room.workshop_hud_for(71)
            .marks
            .iter()
            .any(|m| m.id == dyn_id),
        "dynamic beam must survive frozen beam teardown"
    );

    // Departing endpoint 72 retires the dynamic beam cleanly without snapping to origin.
    assert!(room.retire_player_owner(72).is_some());
    room.step_workshop_tick(6);
    assert!(
        room.workshop_hud_for(71).marks.is_empty(),
        "departed target must retire dual-endpoint beam"
    );
}

#[test]
fn workshop_icons_fixture_covers_audience_swap_movement_and_teardown() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        schema_version: u8,
        script: Vec<String>,
        static_point: [f64; 3],
        moved_target: [f64; 3],
        dynamic_kind: String,
        static_kind: String,
        dynamic_color: [u8; 4],
        static_color: [u8; 4],
        preserved_text: String,
    }
    let case: Fixture = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-icons-v1.json"
    ))
    .expect("workshop icons fixture");
    assert_eq!(case.schema_version, 1);

    let en = case.script.join("\n");
    use ScriptNameUse::{Call, Plain};
    let zh = localized(
        &en,
        &[
            ("创建图标", "Create Icon", Call),
            ("消除图标", "Destroy Icon", Call),
            ("消除所有图标", "Destroy All Icons", Plain),
            ("箭头：向下", "Arrow: Down", Plain),
            ("剧毒2", "Poison 2", Plain),
        ],
    );
    let pseudo_label = "[äñçhøř-ŧëxŧ]";
    let pseudo = en.replace(&case.preserved_text, pseudo_label);

    for (label, script, expected_text) in [
        ("en", en.as_str(), case.preserved_text.as_str()),
        ("zhCN", zh.as_str(), case.preserved_text.as_str()),
        ("pseudo", pseudo.as_str(), pseudo_label),
    ] {
        let mut room = room_with_script(script);
        // Tick 6: sphere, world text, dynamic icon, static icon created; cross-class destroys are no-ops.
        room.step_workshop_tick(6);
        let initial = room.workshop_hud_for(71);
        assert_eq!(
            initial.marks.len(),
            4,
            "{label}: expected 4 marks initially"
        );
        let sphere_id = match room.workshop_vm().unwrap().global_var("SphereId") {
            Some(WorkshopValue::Entity(id)) => *id,
            other => panic!("{label}: expected SphereId entity, got {other:?}"),
        };
        let dyn_id = match room.workshop_vm().unwrap().global_var("DynIconId") {
            Some(WorkshopValue::Entity(id)) => *id,
            other => panic!("{label}: expected DynIconId entity, got {other:?}"),
        };
        let static_id = match room.workshop_vm().unwrap().global_var("StaticIconId") {
            Some(WorkshopValue::Entity(id)) => *id,
            other => panic!("{label}: expected StaticIconId entity, got {other:?}"),
        };
        assert_ne!(sphere_id, dyn_id);
        assert_ne!(dyn_id, static_id);

        let dyn_icon = initial
            .marks
            .iter()
            .find(|m| m.id == dyn_id)
            .expect("dynamic icon");
        assert_eq!(dyn_icon.icon.as_deref(), Some(case.dynamic_kind.as_str()));
        assert_eq!(dyn_icon.position, [1.0, 0.0, 0.0]);
        assert_eq!(dyn_icon.color, case.dynamic_color);
        assert!(dyn_icon.offscreen);

        let static_icon = initial
            .marks
            .iter()
            .find(|m| m.id == static_id)
            .expect("static icon");
        assert_eq!(static_icon.icon.as_deref(), Some(case.static_kind.as_str()));
        assert_eq!(static_icon.position, case.static_point);
        assert_eq!(static_icon.color, case.static_color);
        assert!(!static_icon.offscreen);

        // Swap player 71 to Team 2 (loses Team 1 icon audience) and move player 72.
        room.player_body_by_owner_mut(71).unwrap().team = 1;
        room.player_body_by_owner_mut(72).unwrap().mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).expect("contact world")),
            case.moved_target,
            0,
            8,
        )
        .expect("moved target");
        // Late-join viewer 73 on Team 1 sees both icons after the tick update.
        add_player(&mut room, 73, 2, 1);

        room.step_workshop_tick(7);
        let viewer_hidden = room.workshop_hud_for(71);
        assert!(
            viewer_hidden.marks.iter().all(|m| m.icon.is_none()),
            "{label}: swapped audience player 71 must not see Team 1 icons"
        );
        for owner in [72, 73] {
            let view = room.workshop_hud_for(owner);
            let moved_dyn = view
                .marks
                .iter()
                .find(|m| m.id == dyn_id)
                .expect("dynamic icon visible to eligible viewer");
            assert_eq!(moved_dyn.position, case.moved_target, "{label}");
            let kept_static = view
                .marks
                .iter()
                .find(|m| m.id == static_id)
                .expect("static icon visible to eligible viewer");
            assert_eq!(kept_static.position, case.static_point, "{label}");
        }

        // Tick 8: Destroy Icon(DynIconId) removes only the dynamic icon.
        room.step_workshop_tick(8);
        let after_single = room.workshop_hud_for(72);
        assert!(after_single.marks.iter().all(|m| m.id != dyn_id));
        assert!(after_single.marks.iter().any(|m| m.id == static_id));
        assert!(after_single.marks.iter().any(|m| m.id == sphere_id));

        // Tick 9: Destroy All Icons removes static icon while preserving sphere and world text.
        room.step_workshop_tick(9);
        let after_all = room.workshop_hud_for(72);
        assert_eq!(after_all.marks.len(), 2, "{label}: sphere + text kept");
        assert!(after_all.marks.iter().all(|m| m.icon.is_none()));
        assert!(after_all.marks.iter().any(|m| m.effect == "sphere"));
        assert!(after_all.marks.iter().any(|m| m.text == expected_text));

        // Retire and reuse seat 72; no stale icons reappear.
        assert!(room.retire_player_owner(72).is_some());
        add_player(&mut room, 72, 1, 2);
        room.step_workshop_tick(10);
        assert!(
            room.workshop_hud_for(72)
                .marks
                .iter()
                .all(|m| m.icon.is_none())
        );

        // Program restart clears all marks and texts cleanly.
        room.attach_workshop_program(
            parse_workshop("rule(\"empty\") { event { Ongoing - Global; } actions { } }")
                .expect("empty program"),
        );
        room.step_workshop_tick(11);
        let restarted = room.workshop_hud_for(73);
        assert!(restarted.marks.is_empty() && restarted.texts.is_empty());
    }
}

#[test]
fn workshop_progress_fixture_keeps_independent_identities_and_clamps_views() {
    #[derive(serde::Deserialize)]
    struct Fixture {
        schema_version: u8,
        unit: String,
        script: Vec<String>,
        initial: [f64; 2],
        updated: [f64; 2],
        colors: [[u8; 4]; 2],
        plain_hud: String,
        plain_world: String,
        world_bar_label: String,
        limits: Vec<(String, f64)>,
    }
    let case: Fixture = serde_json::from_str(include_str!(
        "../../../../../../fixtures/behavior/workshop-progress-v1.json"
    ))
    .expect("workshop progress fixture");
    assert_eq!(case.schema_version, 1);
    assert_eq!(case.unit, "percent");

    let en = case.script.join("\n");
    use ScriptNameUse::{Call, Plain};
    let zh = localized(
        &en,
        &[
            ("创建进度条HUD文本", "Create Progress Bar HUD Text", Call),
            (
                "创建进度条地图文本",
                "Create Progress Bar In-World Text",
                Call,
            ),
            ("消除进度条HUD文本", "Destroy Progress Bar HUD Text", Call),
            (
                "消除进度条地图文本",
                "Destroy Progress Bar In-World Text",
                Call,
            ),
            (
                "消除所有进度条HUD文本",
                "Destroy All Progress Bar HUD Text",
                Plain,
            ),
            (
                "消除所有进度条地图文本",
                "Destroy All Progress Bar In-World Text",
                Plain,
            ),
            ("可见，值和颜色", "Visible To, Values, and Color", Plain),
        ],
    );
    let pseudo_world = "[ŵøřŀđ-ƀäř]";
    let pseudo = en.replace(&case.world_bar_label, pseudo_world);

    for (label, script, expected_world_bar) in [
        ("en", en.as_str(), case.world_bar_label.as_str()),
        ("zhCN", zh.as_str(), case.world_bar_label.as_str()),
        ("pseudo", pseudo.as_str(), pseudo_world),
    ] {
        let mut room = room_with_script(script);
        for tick in [6, 7] {
            room.step_workshop_tick(tick);
            let vm = room.workshop_vm().expect("script vm");
            let effect_id = match vm.global_var("EffectId") {
                Some(WorkshopValue::Entity(id)) => *id,
                other => panic!("{label}: expected EffectId entity, got {other:?}"),
            };
            let plain_hud_id = match vm.global_var("PlainHudId") {
                Some(WorkshopValue::Number(n)) => *n as u32,
                other => panic!("{label}: expected PlainHudId number, got {other:?}"),
            };
            let plain_world_id = match vm.global_var("PlainWorldId") {
                Some(WorkshopValue::Number(n)) => *n as u32,
                other => panic!("{label}: expected PlainWorldId number, got {other:?}"),
            };
            assert_ne!(plain_hud_id, plain_world_id);
            assert_ne!(plain_hud_id, effect_id);

            for (slot, owner) in [71, 72].into_iter().enumerate() {
                let view = room.workshop_hud_for(owner);
                let hud_bar = view
                    .texts
                    .iter()
                    .find(|t| t.progress.is_some())
                    .expect("HUD progress bar");
                let world_bar = view
                    .marks
                    .iter()
                    .find(|m| m.progress.is_some())
                    .expect("world progress bar");
                let hud_bar_id = match vm.player_var(owner, "HudBarId") {
                    Some(WorkshopValue::Number(n)) => *n as u32,
                    other => panic!("{label}: expected HudBarId, got {other:?}"),
                };
                let world_bar_id = match vm.player_var(owner, "WorldBarId") {
                    Some(WorkshopValue::Number(n)) => *n as u32,
                    other => panic!("{label}: expected WorldBarId, got {other:?}"),
                };
                assert_eq!(hud_bar.id, hud_bar_id, "{label}");
                assert_eq!(world_bar.id, world_bar_id, "{label}");
                assert_ne!(hud_bar.id, world_bar.id, "{label}");
                assert_ne!(hud_bar.id, plain_hud_id, "{label}");
                assert_ne!(world_bar.id, plain_world_id, "{label}");

                let expected_val = if tick == 6 {
                    case.initial[slot]
                } else {
                    case.updated[slot]
                };
                assert_eq!(hud_bar.progress, Some(expected_val), "{label}");
                assert_eq!(hud_bar.text, format!("hud {expected_val}"), "{label}");
                assert_eq!(
                    hud_bar.bar_color,
                    Some(case.colors[(tick - 6) as usize]),
                    "{label}"
                );
                assert_eq!(world_bar.progress, Some(case.initial[slot]), "{label}");
                assert_eq!(world_bar.bar_color, Some(case.colors[0]), "{label}");
                assert_eq!(world_bar.text, expected_world_bar, "{label}");
                assert!(view.texts.iter().any(|t| t.text == case.plain_hud));
                assert!(view.marks.iter().any(|m| m.text == case.plain_world));
            }
        }

        // Tick 8: Destroy All Progress Bar HUD Text preserves world bars and plain text.
        room.step_workshop_tick(8);
        for owner in [71, 72] {
            let view = room.workshop_hud_for(owner);
            assert!(view.texts.iter().all(|t| t.progress.is_none()), "{label}");
            assert!(view.texts.iter().any(|t| t.text == case.plain_hud));
            assert!(view.marks.iter().any(|m| m.progress.is_some()), "{label}");
        }

        // Tick 9: Destroy All Progress Bar In-World Text preserves plain world text and effect.
        room.step_workshop_tick(9);
        let after_all = room.workshop_hud_for(71);
        assert!(after_all.marks.iter().all(|m| m.progress.is_none()));
        assert!(after_all.marks.iter().any(|m| m.text == case.plain_world));
        assert!(after_all.marks.iter().any(|m| m.effect == "sphere"));

        // Late-join viewer 73 triggers Ongoing - Each Player and receives only their own fresh bars (slot 2 -> 90%).
        add_player(&mut room, 73, 2, 1);
        room.step_workshop_tick(10);
        let late = room.workshop_hud_for(73);
        let late_hud = late
            .texts
            .iter()
            .find(|t| t.progress.is_some())
            .expect("late-joiner receives fresh HUD progress bar");
        assert_eq!(late_hud.progress, Some(90.0), "{label}");
        assert_eq!(late_hud.text, "hud 90", "{label}");
        let late_world = late
            .marks
            .iter()
            .find(|m| m.progress.is_some())
            .expect("late-joiner receives fresh world progress bar");
        assert_eq!(late_world.progress, Some(90.0), "{label}");
        assert_eq!(late_world.text, expected_world_bar, "{label}");
        for owner in [71, 72] {
            let existing = room.workshop_hud_for(owner);
            assert!(
                existing.texts.iter().all(|t| t.progress.is_none()),
                "{label}"
            );
            assert!(
                existing.marks.iter().all(|m| m.progress.is_none()),
                "{label}"
            );
        }

        // Restart leaves zero stale bars or texts.
        room.attach_workshop_program(
            parse_workshop("rule(\"empty\") { event { Ongoing - Global; } actions { } }")
                .expect("empty program"),
        );
        room.step_workshop_tick(11);
        let restarted = room.workshop_hud_for(71);
        assert!(restarted.texts.is_empty() && restarted.marks.is_empty());
    }

    // Numeric boundaries clamp only the rendered views while preserving raw VM variable values.
    for (input, expected) in case.limits {
        let mut room = room_with_script(&format!(
            r#"
            rule("bounds") {{ event {{ Ongoing - Global; }} actions {{
                Global.P = {input};
                Create Progress Bar HUD Text(Local Player, Global.P, Null, Left, 0, Color(Red), Color(White), Values);
                Global.H = Last Text ID;
                Create Progress Bar In-World Text(Local Player, Global.P, Null, Vector(1,2,3), 1, Do Not Clip, Color(Red), Color(White), Values);
                Global.W = Last Text ID;
            }} }}
        "#
        ));
        room.step_workshop_tick(5);
        let view = room.workshop_hud();
        assert_eq!(view.texts[0].progress, Some(expected));
        assert_eq!(view.marks[0].progress, Some(expected));
        let raw = input
            .parse::<f64>()
            .map_or(WorkshopValue::Null, WorkshopValue::Number);
        assert_eq!(
            room.workshop_vm().expect("script").global_var("P"),
            Some(&raw)
        );
    }
}
