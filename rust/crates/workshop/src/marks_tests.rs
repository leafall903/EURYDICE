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
