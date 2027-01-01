use crate::{WorkshopPlayerState, WorkshopVm, WorkshopWorldSnapshot, parse_workshop};

fn step(vm: &mut WorkshopVm, tick: u32) {
    let human = WorkshopPlayerState {
        entity: 7,
        alive: true,
        eye_position: [1.0, 1.6, 2.0],
        ..Default::default()
    };
    vm.step_tick(&WorkshopWorldSnapshot {
        tick,
        players: vec![human],
        ..Default::default()
    });
}

#[test]
fn effects_and_world_texts_reach_their_audience_until_destroyed() {
    let source = "rule(\"r\") { event { Ongoing - Global; } actions { \
        Set Global Variable(A, 1); \
        Create Effect(All Players(All Teams), Sphere, Color(Red), Vector(1, 2, 3), Global.A, Visible To Position and Radius); \
        Create Effect(All Players(All Teams), Light Shaft, Color(Red), Vector(1, 2, 3), 1, None); \
        Create In-World Text(All Players(All Teams), Custom String(\"{0}%\", Global.A), Vector(4, 5, 6), 1, Do Not Clip, Visible To Position and String, Color(White), Default Visibility); \
        Wait(1, Ignore Condition); \
        Set Global Variable(A, 2); \
        Wait(1, Ignore Condition); \
        Destroy All Effects; Destroy All In-World Text; } }";
    let mut vm = WorkshopVm::new(parse_workshop(source).unwrap());
    let mut seen = Vec::new();
    for tick in 1..=200 {
        step(&mut vm, tick);
        if [12, 90, 198].contains(&tick) {
            seen.push(vm.overlay());
        }
    }
    let marks = |i: usize| {
        seen[i]
            .marks
            .iter()
            .map(|m| {
                (
                    m.effect.as_str(),
                    m.position,
                    m.radius,
                    m.text.as_str(),
                    m.color,
                )
            })
            .collect::<Vec<_>>()
    };
    let red = [230, 30, 30, 255];
    let white = [255, 255, 255, 255];
    assert_eq!(
        marks(0),
        [
            ("sphere", [1.0, 2.0, 3.0], 1.0, "", red),
            ("light shaft", [1.0, 2.0, 3.0], 1.0, "", red),
            ("", [4.0, 5.0, 6.0], 0.0, "1%", white)
        ]
    );
    assert_eq!(marks(1)[0].2, 2.0);
    assert_eq!(marks(1)[1].2, 1.0); // `None` keeps the first radius
    assert_eq!(marks(1)[2].3, "2%");
    assert!(seen[0].marks.iter().all(|m| m.audience == [7]));
    assert!(seen[2].marks.is_empty());
    assert_eq!(seen[0].eye.unwrap().position, [1.0, 1.6, 2.0]);
}

#[test]
fn in_world_texts_are_destroyed_by_their_own_actions() {
    let text = |label: &str| {
        format!(
            "Create In-World Text(All Players(All Teams), Custom String(\"{label}\"), \
             Vector(0, 0, 0), 1, Do Not Clip, Visible To, Color(White), Default Visibility); "
        )
    };
    let source = format!(
        "rule(\"r\") {{ event {{ Ongoing - Global; }} actions {{ {} \
         Global.A = Last Text ID; {} \
         Create Effect(All Players(All Teams), Sphere, Color(Red), Vector(0, 0, 0), 1, None); \
         Wait(1, Ignore Condition); Destroy In-World Text(Global.A); \
         Wait(1, Ignore Condition); Destroy All In-World Text; }} }}",
        text("first"),
        text("second"),
    );
    let mut vm = WorkshopVm::new(parse_workshop(&source).unwrap());
    let mut left = Vec::new();
    for tick in 1..=200 {
        step(&mut vm, tick);
        if [12, 90, 198].contains(&tick) {
            let marks = vm.mark_views().iter();
            left.push(marks.map(|m| m.text.clone()).collect::<Vec<_>>());
        }
    }
    assert_eq!(
        left,
        [vec!["first", "second", ""], vec!["second", ""], vec![""]]
    );
}

#[test]
fn failed_creation_and_wrong_destroy_class_preserve_live_handles() {
    let source = format!(
        r#"
        rule("room") {{ event {{ Ongoing - Global; }} actions {{
            Create In-World Text(Local Player, "note", Vector(0,0,0), 1, Do Not Clip, None, Color(White), Default Visibility);
            Destroy Effect(Last Text ID);
            {}
            Destroy In-World Text(Last Created Entity);
        }} }}
        rule("full") {{ event {{ Ongoing - Each Player; }} actions {{
            Create Effect(Event Player, Sphere, Color(Red), Vector(0,0,0), 1, None);
            Set Player Variable(Event Player, Result, Last Created Entity);
        }} }}
    "#,
        "Create Effect(Local Player, Sphere, Color(Red), Vector(0,0,0), 1, None);".repeat(127)
    );
    let mut vm = WorkshopVm::new(parse_workshop(&source).expect("capacity case"));
    assert_eq!(vm.program().unknown_summary_line(), None);
    step(&mut vm, 6);
    assert_eq!(vm.created_entities.len(), 128);
    assert_eq!(vm.last_text_id(), 1);
    assert_eq!(vm.last_created(None).entity, 128);
    assert_eq!(
        vm.player_var(7, "Result"),
        Some(&crate::WorkshopValue::Null)
    );
    assert_eq!(vm.mark_views()[0].text, "note");
}

#[test]
fn rebinding_the_same_bot_preserves_its_waiting_creator_scope() {
    let mut vm = WorkshopVm::new(
        parse_workshop(
            r#"
        rule("wait") { event { Ongoing - Each Player; } actions {
            Create HUD Text(Event Player, Null, Null, "private");
            Wait(0.016, Ignore Condition);
            Destroy HUD Text(Last Text ID);
        } }
    "#,
        )
        .expect("bot scope"),
    );
    step(&mut vm, 6);
    vm.rebind_entity(7, 9);
    assert_eq!(vm.last_created(Some(7)).text, 0);
    assert_eq!(vm.last_created(Some(9)).text, 1);
    vm.step_tick(&WorkshopWorldSnapshot {
        tick: 7,
        players: vec![WorkshopPlayerState {
            entity: 9,
            ..Default::default()
        }],
        ..Default::default()
    });
    assert!(vm.hud_texts().is_empty());
    assert_eq!(vm.last_created(Some(9)).text, 0);
}

#[test]
fn last_created_owner_fixture_isolates_waits_destroys_and_departure_reuse() {
    use crate::{WorkshopEvent, WorkshopEventKind, WorkshopValue};

    let raw = include_str!("../../../../fixtures/behavior/workshop-last-owner-v1.json");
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

    let program = parse_workshop(&source).expect("parse last-owner fixture");
    assert_eq!(program.unknown_summary_line(), None);
    let mut vm = WorkshopVm::new(program);

    let player_a = WorkshopPlayerState {
        entity: 1,
        slot: 0,
        alive: true,
        ..Default::default()
    };
    let player_b = WorkshopPlayerState {
        entity: 2,
        slot: 1,
        alive: true,
        ..Default::default()
    };
    let both = WorkshopWorldSnapshot {
        tick: 6,
        players: vec![player_a.clone(), player_b.clone()],
        ..Default::default()
    };
    vm.step_tick(&both);
    // Tick 7 resumes all suspended waits in the same tick.
    vm.step_tick(&WorkshopWorldSnapshot {
        tick: 7,
        players: vec![player_a.clone(), player_b.clone()],
        ..Default::default()
    });

    // Global handles are isolated from both event players.
    assert_eq!(vm.global_var("GE"), Some(&WorkshopValue::Entity(1)));
    assert_eq!(vm.global_var("GT"), Some(&WorkshopValue::Number(2.0)));

    // Before creating anything, each player sees empty owner handles.
    assert_eq!(vm.player_var(1, "BeforeE"), Some(&WorkshopValue::Null));
    assert_eq!(
        vm.player_var(1, "BeforeT"),
        Some(&WorkshopValue::Number(0.0))
    );
    assert_eq!(vm.player_var(2, "BeforeE"), Some(&WorkshopValue::Null));
    assert_eq!(
        vm.player_var(2, "BeforeT"),
        Some(&WorkshopValue::Number(0.0))
    );

    // After wait resume, each player reads only its own created handles.
    assert_eq!(vm.player_var(1, "E"), Some(&WorkshopValue::Entity(3)));
    assert_eq!(vm.player_var(1, "T"), Some(&WorkshopValue::Number(5.0)));
    assert_eq!(vm.player_var(2, "E"), Some(&WorkshopValue::Entity(6)));
    assert_eq!(vm.player_var(2, "T"), Some(&WorkshopValue::Number(8.0)));

    // Wrong-class destroys leave Player A's handles untouched.
    assert_eq!(
        vm.player_var(1, "WrongClassKeptE"),
        Some(&WorkshopValue::Entity(3))
    );
    assert_eq!(
        vm.player_var(1, "WrongClassKeptT"),
        Some(&WorkshopValue::Number(5.0))
    );

    // Valid + repeated destroys clear only Player A's effect & HUD text.
    assert_eq!(vm.player_var(1, "AfterE"), Some(&WorkshopValue::Null));
    assert_eq!(
        vm.player_var(1, "AfterT"),
        Some(&WorkshopValue::Number(0.0))
    );
    assert_eq!(vm.last_created(None).entity, 1);
    assert_eq!(vm.last_created(None).text, 2);
    assert_eq!(vm.last_created(Some(2)).entity, 6);
    assert_eq!(vm.last_created(Some(2)).text, 8);

    // Multilingual display strings stay intact.
    assert_eq!(
        vm.hud_texts().get(&2).map(|h| h.text.as_str()),
        Some("Global EN / 中文 / [!!_Pséudo_!!]")
    );
    assert!(
        vm.mark_views()
            .iter()
            .any(|m| m.id == 4 && m.text == "World EN / 中文 / [!!_Téxt_!!]")
    );

    // Viewer decoupling: when Player A leaves, Global's entity survives with only Player B viewing.
    let only_b = WorkshopWorldSnapshot {
        tick: 8,
        players: vec![player_b.clone()],
        ..Default::default()
    };
    vm.dispatch_event(
        &only_b,
        WorkshopEvent {
            kind: WorkshopEventKind::PlayerLeftMatch,
            event_player: Some(1),
            attacker: None,
            victim: None,
            healer: None,
            damage: 0.0,
            critical: false,
        },
    );
    vm.step_tick(&only_b);
    let global_mark = vm
        .mark_views()
        .iter()
        .find(|m| m.id == 1)
        .expect("global mark survives player A departure");
    assert_eq!(global_mark.audience, vec![2]);
    assert!(vm.created_entities.contains_key(&6));
    assert!(!vm.created_entities.contains_key(&4));

    // When Player B leaves, Player B's owned objects and latest handles are retired.
    let empty = WorkshopWorldSnapshot {
        tick: 9,
        players: vec![],
        ..Default::default()
    };
    vm.dispatch_event(
        &empty,
        WorkshopEvent {
            kind: WorkshopEventKind::PlayerLeftMatch,
            event_player: Some(2),
            attacker: None,
            victim: None,
            healer: None,
            damage: 0.0,
            critical: false,
        },
    );
    assert!(!vm.created_entities.contains_key(&6));
    assert!(!vm.created_entities.contains_key(&7));
    assert!(!vm.hud_texts().contains_key(&8));
    assert_eq!(vm.last_created(Some(2)).entity, 0);
    assert_eq!(vm.last_created(Some(2)).text, 0);
    assert!(vm.created_entities.contains_key(&1));
    assert!(vm.hud_texts().contains_key(&2));

    // New player reusing entity 2 & slot 1 must not inherit or be affected by stale handles.
    let rejoined = WorkshopWorldSnapshot {
        tick: 10,
        players: vec![player_b],
        ..Default::default()
    };
    vm.dispatch_event(
        &rejoined,
        WorkshopEvent {
            kind: WorkshopEventKind::PlayerJoinedMatch,
            event_player: Some(2),
            attacker: None,
            victim: None,
            healer: None,
            damage: 0.0,
            critical: false,
        },
    );
    assert_eq!(
        vm.player_var(2, "RejoinBeforeE"),
        Some(&WorkshopValue::Null)
    );
    assert_eq!(
        vm.player_var(2, "RejoinBeforeT"),
        Some(&WorkshopValue::Number(0.0))
    );
    assert_eq!(
        vm.player_var(2, "RejoinAfterE"),
        Some(&WorkshopValue::Entity(9))
    );
    assert_eq!(
        vm.player_var(2, "RejoinAfterT"),
        Some(&WorkshopValue::Number(10.0))
    );
    assert!(vm.created_entities.contains_key(&9));
    assert!(vm.hud_texts().contains_key(&10));
}
