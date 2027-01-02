use crate::{WorkshopPlayerState, WorkshopVm, WorkshopWorldSnapshot, parse_workshop};

fn player(entity: u32, slot: usize, bot: bool) -> WorkshopPlayerState {
    WorkshopPlayerState {
        entity,
        slot: slot.try_into().unwrap(),
        is_dummy_bot: bot,
        ..Default::default()
    }
}
fn run(vm: &mut WorkshopVm, tick: u32) {
    let world = WorkshopWorldSnapshot {
        tick,
        players: vec![player(9, 0, true), player(7, 1, false)],
        ..Default::default()
    };
    vm.step_tick(&world);
}
fn vm(actions: &str, extra: &str) -> WorkshopVm {
    let source =
        format!("rule(\"r\") {{ event {{ Ongoing - Global; }} actions {{ {actions} }} }} {extra}");
    WorkshopVm::new(parse_workshop(&source).unwrap())
}
/// Sets A to 1 at once and to 2 after a second.
const LATER: &str = "Wait(1, Ignore Condition); Set Global Variable(A, 2);";
fn both(create: &str) -> [Vec<crate::WorkshopHudView>; 2] {
    let mut vm = vm(&format!("Set Global Variable(A, 1); {create} {LATER}"), "");
    run(&mut vm, 6);
    let first = vm.hud_views().to_vec();
    for tick in 7..=90 {
        run(&mut vm, tick);
    }
    [first, vm.hud_views().to_vec()]
}

#[test]
fn text_and_visibility_follow_variables() {
    let [first, second] = both(
        "Create HUD Text(If-Then-Else(Compare(Global.A, ==, 1), Local Player, Empty Array), Null, Null, Custom String(\"open\"), Left, 0, Null, Null, Color(White), Visible To and String, Default Visibility); \
         Create HUD Text(Local Player, Null, Null, Custom String(\"n {0}\", Global.A), Left, 1, Null, Null, Color(Red), Visible To and String, Default Visibility);",
    );
    let texts = |v: &[crate::WorkshopHudView]| v.iter().map(|t| t.text.clone()).collect::<Vec<_>>();
    assert_eq!(texts(&first), ["open", "n 1"]);
    assert_eq!(texts(&second), ["n 2"]);
    assert_eq!(second[0].header, "", "Null is empty, not the word Null");
    assert_eq!(second[0].text_color, [230, 30, 30, 255]);
}
#[test]
fn frozen_parts_keep_their_first_value() {
    for (mode, text, color) in [
        ("None", "1", [0, 0, 1, 255]),
        ("Visible To", "1", [0, 0, 1, 255]),
        ("Visible To and String", "2", [0, 0, 1, 255]),
        ("Visible To String and Color", "2", [0, 0, 2, 255]),
    ] {
        let [_, second] = both(&format!(
            "Create HUD Text(Local Player, Null, Null, Global.A, Top, 0, Null, Null, Custom Color(0, 0, Global.A, 255), {mode}, Default Visibility);"
        ));
        assert_eq!(
            (second[0].text.as_str(), second[0].text_color),
            (text, color),
            "{mode}"
        );
    }
}
#[test]
fn evaluate_once_inside_a_live_text_is_fixed() {
    let [_, second] = both(
        "Create HUD Text(Local Player, Custom String(\"{0} {1}\", Evaluate Once(Global.A), Global.A), Null, Null, Top, 0, Null, Null, Null, Visible To and String, Default Visibility);",
    );
    assert_eq!(second[0].header, "1 2");
}
#[test]
fn audience_order_and_destroy() {
    let mut vm = vm(
        "Create HUD Text(All Players(All Teams), Null, Null, Custom String(\"b\"), Left, 5, Null, Null, Null, Visible To and String, Default Visibility); \
         Create HUD Text(All Players(All Teams), Null, Null, Custom String(\"a\"), Left, -5, Null, Null, Null, Visible To and String, Default Visibility); \
         Create HUD Text(Null, Null, Null, Custom String(\"nobody\"), Left, 0, Null, Null, Null, Visible To and String, Default Visibility); \
         Create HUD Text(Empty Array, Null, Null, Custom String(\"nobody\"), Left, 0, Null, Null, Null, Visible To and String, Default Visibility); \
         Wait(1, Ignore Condition); Destroy HUD Text(1); Wait(1, Ignore Condition); Destroy All HUD Text;",
        "",
    );
    let mut seen = Vec::new();
    for tick in 6..=180 {
        run(&mut vm, tick);
        let texts: String = vm.hud_views().iter().map(|t| t.text.as_str()).collect();
        if seen.last() != Some(&texts) {
            seen.push(texts);
        }
    }
    assert_eq!(seen, ["ab", "a", ""]);
}
#[test]
fn interact_uses_the_bit_the_client_sends_and_shows_its_key() {
    assert_eq!(crate::workshop_button_mask("Interact"), 0x04);
    let [first, _] = both(
        "Create HUD Text(Local Player, Null, Null, Custom String(\"Press {0}\", Input Binding String(Button(Interact))), Left, 0, Null, Null, Null, Visible To and String, Default Visibility);",
    );
    assert_eq!(first[0].text, "Press F");
}
#[test]
fn throttle_of_a_person_is_their_movement_keys() {
    let source = "rule(\"r\") { event { Ongoing - Global; } actions { Create HUD Text(Local Player, Null, Null, If-Then-Else(Compare(Throttle Of(Local Player), ==, Backward), Custom String(\"down\"), Custom String(\"still\")), Left, 0, Null, Null, Null, Visible To and String, Default Visibility); } }";
    let mut vm = WorkshopVm::new(parse_workshop(source).unwrap());
    let mut seen = Vec::new();
    for (tick, throttle) in [(6, [0.0; 3]), (12, [-0.0, 0.0, -1.0])] {
        let mut me = player(7, 0, false);
        me.throttle = throttle;
        let world = WorkshopWorldSnapshot {
            tick,
            players: vec![me],
            ..Default::default()
        };
        vm.step_tick(&world);
        seen.push(vm.hud_views()[0].text.clone());
    }
    assert_eq!(seen, ["still", "down"]);
}

#[test]
fn translated_texts_keep_their_letters_and_values() {
    let [first, _] = both(
        "Create HUD Text(Local Player, Null, Null, Custom String(\"击杀：{0}\", Global.A), Left, 0, Null, Null, Color(White), Visible To and String, Default Visibility);",
    );
    assert_eq!(first[0].text, "击杀：1");
}

#[test]
fn viewer_local_fixture_separates_host_event_player_and_viewer() {
    use crate::{WorkshopExpr, WorkshopValue};

    let raw = include_str!("../../../../fixtures/behavior/workshop-viewer-v1.json");
    let start = raw
        .find("\"script\": [")
        .map(|i| i + "\"script\": [".len())
        .expect("script array");
    let end = raw[start..].find("\n  ]").expect("script end") + start;
    let source = raw[start..end]
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let trimmed = line.trim_end_matches(',').trim();
            trimmed
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .expect("quoted line")
                .replace("\\\"", "\"")
        })
        .collect::<Vec<_>>()
        .join("\n");

    let program = parse_workshop(&source).expect("parse viewer fixture");
    assert_eq!(program.unknown_summary_line(), None);
    let mut vm = WorkshopVm::new(program);
    let world = WorkshopWorldSnapshot {
        tick: 1,
        players: vec![
            WorkshopPlayerState {
                entity: 30,
                slot: 0,
                is_dummy_bot: true,
                alive: true,
                ..Default::default()
            },
            WorkshopPlayerState {
                entity: 10,
                slot: 0,
                is_dummy_bot: false,
                alive: true,
                ..Default::default()
            },
            WorkshopPlayerState {
                entity: 20,
                slot: 1,
                is_dummy_bot: false,
                alive: true,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    vm.step_tick(&world);

    // Shared action runs once per tick, not once per viewer.
    assert_eq!(
        vm.global_var("ExecCount"),
        Some(&WorkshopValue::Number(1.0))
    );
    assert_eq!(vm.global_var("Host"), Some(&WorkshopValue::Entity(10)));

    let host_expr = WorkshopExpr::Ident("Host Player".to_owned());
    let local_expr = WorkshopExpr::Ident("Local Player".to_owned());
    let event_expr = WorkshopExpr::EventPlayer;

    // Host resolves to lowest-slot human (10) for both viewers (ignoring dummy bot 30).
    assert_eq!(
        vm.eval_for_viewer(&host_expr, &world, Some(20), 10),
        WorkshopValue::Entity(10)
    );
    assert_eq!(
        vm.eval_for_viewer(&host_expr, &world, Some(10), 20),
        WorkshopValue::Entity(10)
    );
    // Local Player follows viewer independently of Event Player and Host Player.
    assert_eq!(
        vm.eval_for_viewer(&local_expr, &world, Some(20), 10),
        WorkshopValue::Entity(10)
    );
    assert_eq!(
        vm.eval_for_viewer(&local_expr, &world, Some(10), 20),
        WorkshopValue::Entity(20)
    );
    // Event Player stays bound to the rule's owning player.
    assert_eq!(
        vm.eval_for_viewer(&event_expr, &world, Some(10), 20),
        WorkshopValue::Entity(10)
    );
}

#[test]
fn create_hud_text_preserves_multi_player_null_and_single_player_audience() {
    use crate::WorkshopEffect;

    let mut t1_a = player(10, 0, false);
    t1_a.team = 0;
    let mut t1_b = player(11, 1, false);
    t1_b.team = 0;
    let mut t2_a = player(20, 0, false);
    t2_a.team = 1;
    let mut t2_b = player(21, 1, false);
    t2_b.team = 1;

    let source = r#"
        rule("team1") { event { Ongoing - Global; } actions {
            Create HUD Text(All Players(Team 1), Null, Null, Custom String("team1"), Left, 0, Null, Null, Color(White), Visible To and String, Default Visibility);
            Create HUD Text(Null, Null, Null, Custom String("hidden-null"), Left, 1, Null, Null, Color(White), Visible To and String, Default Visibility);
            Create HUD Text(Empty Array, Null, Null, Custom String("hidden-empty"), Left, 2, Null, Null, Color(White), Visible To and String, Default Visibility);
        } }
        rule("self") { event { Ongoing - Each Player; } conditions { Compare(Event Player, ==, Value In Array(All Players(Team 2), 0)); } actions {
            Create HUD Text(Event Player, Null, Null, Custom String("only-self"), Left, 3, Null, Null, Color(White), Visible To and String, Default Visibility);
        } }
    "#;
    let mut vm = WorkshopVm::new(parse_workshop(source).expect("parse audience test"));
    let world = WorkshopWorldSnapshot {
        tick: 6,
        players: vec![t1_a, t1_b, t2_a, t2_b],
        ..Default::default()
    };
    let effects = vm.step_tick(&world);

    let created_by_text = |label: &str| {
        effects
            .iter()
            .find_map(|effect| match effect {
                WorkshopEffect::CreateHudText { hud } if hud.text == label => Some(hud),
                _ => None,
            })
            .expect("created hud effect")
    };

    // Multi-player Visible To keeps every Team 1 entity and excludes all Team 2 entities.
    let team1_hud = created_by_text("team1");
    assert_eq!(team1_hud.audience, vec![10, 11]);
    assert_eq!(
        vm.hud_texts().get(&team1_hud.id).map(|h| &h.audience),
        Some(&vec![10, 11])
    );
    assert_eq!(
        vm.hud_views()
            .iter()
            .find(|v| v.text == "team1")
            .map(|v| &v.audience),
        Some(&vec![10, 11])
    );

    // Null and Empty Array stay empty and hidden from all players.
    let null_hud = created_by_text("hidden-null");
    assert!(null_hud.audience.is_empty());
    assert!(
        vm.hud_texts()
            .get(&null_hud.id)
            .is_some_and(|h| h.audience.is_empty())
    );
    assert!(!vm.hud_views().iter().any(|v| v.text == "hidden-null"));

    let empty_hud = created_by_text("hidden-empty");
    assert!(empty_hud.audience.is_empty());
    assert!(
        vm.hud_texts()
            .get(&empty_hud.id)
            .is_some_and(|h| h.audience.is_empty())
    );
    assert!(!vm.hud_views().iter().any(|v| v.text == "hidden-empty"));

    // Single-player Visible To(Event Player) delivers only to that player.
    let self_hud = created_by_text("only-self");
    assert_eq!(self_hud.audience, vec![20]);
    assert_eq!(
        vm.hud_texts().get(&self_hud.id).map(|h| &h.audience),
        Some(&vec![20])
    );
    assert_eq!(
        vm.hud_views()
            .iter()
            .find(|v| v.text == "only-self")
            .map(|v| &v.audience),
        Some(&vec![20])
    );
}
