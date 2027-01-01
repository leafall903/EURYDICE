use super::*;
use crate::{
    contact_world::ContactWorld,
    debug_http::WorkshopViewer,
    game_combat::PlayerBodyState,
    game_replication::BodyId,
    game_service::{Request, RoomWorld, player_entity},
    match_scene::PlayerCard,
    mover::Mover,
    mover_settings::MoverSettings,
    scene_assets::PreparedScene,
};

fn query(session: &mut Session, viewer: WorkshopViewer) -> Option<Value> {
    let (reply, result) = mpsc::sync_channel(1);
    session
        .router
        .handle_request(
            Request::WorkshopHud {
                viewer: Some(viewer),
                reply,
            },
            Duration::ZERO,
        )
        .unwrap();
    if viewer.room == MATCH {
        session.consume();
    }
    assert!(matches!(
        session.commands.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    match result.try_recv() {
        Ok(body) => Some(serde_json::from_slice(&body).unwrap()),
        Err(mpsc::TryRecvError::Disconnected) => None,
        Err(mpsc::TryRecvError::Empty) => panic!("a different room retained the reply"),
    }
}

#[test]
fn targeted_overlay_routes_only_to_the_live_room_and_player() {
    let case: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/workshop-inspector-view-v1.json"
    )))
    .unwrap();
    let beam: Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/fixtures/behavior/workshop-beam-view-v1.json"
    )))
    .unwrap();
    let owners: [u32; 2] = serde_json::from_value(case["input"]["owners"].clone()).unwrap();
    let mut source: Vec<String> = serde_json::from_value(beam["script"].clone()).unwrap();
    source.extend(
        serde_json::from_value::<Vec<String>>(case["input"]["other_team_script"].clone()).unwrap(),
    );
    let mut session = Session::new(2);
    let mut scene = PreparedScene::fixture_for_bots(vec![]);
    let sim = scene.simulation_mut();
    let program = orpheus_workshop::parse_workshop(&source.join("\n")).unwrap();
    assert_eq!(program.unknown_summary_line(), None);
    sim.attach_workshop_program(program);
    for (slot, &owner) in owners.iter().enumerate() {
        assert_eq!(owner, player_entity(slot));
        let mover = Mover::new(
            MoverSettings::default(),
            Arc::new(ContactWorld::new(Vec::new()).unwrap()),
            [slot as f64, 0.0, 0.0],
            0,
            8,
        )
        .unwrap();
        sim.spawn_player_body(PlayerBodyState::new(
            BodyId {
                entity: owner + 1,
                generation: 1,
            },
            owner,
            slot as u8,
            slot as u8,
            1,
            mover,
            None,
            1,
            None,
        ))
        .unwrap();
    }
    sim.step_workshop_tick(1);
    session.actor.room.world = Some(RoomWorld {
        scene: Box::new(scene),
        cards: vec![PlayerCard::default(); 2],
        patrol: PatrolScript::load().unwrap(),
        patrol_generation: 0,
    });
    let viewer = |owner| WorkshopViewer { room: MATCH, owner };
    let other = WorkshopViewer {
        room: [5, 10],
        owner: owners[0],
    };
    assert_eq!(query(&mut session, other), None);
    let (tx, neighbor) = mpsc::channel();
    session
        .router
        .attach_test_room(other.room, ResidentRoomHandle { tx, handle: None });
    assert_eq!(query(&mut session, viewer(player_entity(2))), None);
    for (slot, owner) in owners.into_iter().enumerate() {
        let body = query(&mut session, viewer(owner)).unwrap();
        assert_eq!(body["room"], case["input"]["room"]);
        let marks = body["marks"].as_array().unwrap();
        let texts = body["texts"].as_array().unwrap();
        let beams = marks.iter().filter(|mark| mark.get("end").is_some());
        assert_eq!(
            case["expected"]["visible_beams"][slot],
            beams.clone().count()
        );
        for mark in beams {
            let end: [f64; 3] = serde_json::from_value(beam["initial"][1].clone()).unwrap();
            assert_eq!(mark["end"], serde_json::json!(end));
        }
        assert!(
            marks
                .iter()
                .chain(texts)
                .all(|view| view.get("audience").is_none())
        );
        assert_eq!(marks.len(), 2);
        if slot == 0 {
            assert!(texts.is_empty());
        } else {
            let expected = &case["expected"]["second_team"];
            let icon = marks.iter().find(|m| m.get("icon").is_some()).unwrap();
            assert_eq!(icon["icon"], expected["icon"]);
            assert_eq!(icon["offscreen"], expected["offscreen"]);
            let bar = marks.iter().find(|m| m.get("progress").is_some()).unwrap();
            assert_eq!(bar["progress"].as_f64(), expected["world"].as_f64());
            assert_eq!(texts.len(), 1);
            assert_eq!(texts[0]["progress"].as_f64(), expected["hud"].as_f64());
        }
    }
    let room = session
        .actor
        .room
        .world
        .as_mut()
        .unwrap()
        .scene
        .simulation_mut();
    assert!(room.retire_player_owner(owners[0]).is_some());
    assert_eq!(query(&mut session, viewer(owners[0])), None);
    assert!(matches!(
        neighbor.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
}
