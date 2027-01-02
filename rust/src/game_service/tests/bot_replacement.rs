use super::*;
use crate::{
    game_bots::BOT_RESPAWN_TIME,
    game_heroes::HeroCatalog,
    world::{Create, Operation, health},
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    schema_version: u32,
    input: Input,
    expected: Expected,
}

#[derive(Deserialize)]
struct Input {
    bot_ids: [u32; 5],
    replacement_interval_ms: u64,
    notice_grace_ms: u64,
    room_weapon_hit: f64,
}

#[derive(Deserialize)]
struct Expected {
    independent_transition: [(u32, u8); 2],
    coalesced_transition: [(u32, u8); 2],
    first_transition: [(u32, u8); 2],
    second_transition: [(u32, u8); 2],
}

fn contract() -> Fixture {
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/training-bot-respawn-delivery-v1.json"
    ))
    .unwrap();
    assert_eq!(fixture.schema_version, 1);
    assert_eq!(
        BOT_RESPAWN_TIME,
        Duration::from_millis(fixture.input.replacement_interval_ms)
    );
    assert_eq!(
        SILENCE_TIME,
        Duration::from_millis(fixture.input.notice_grace_ms)
    );
    fixture
}

fn create_bot(entity: u32) -> EntityUpdate {
    EntityUpdate {
        entity,
        operation: Some(Operation::Create(Box::new(Create::new(1, Vec::new())))),
        ..EntityUpdate::default()
    }
}

fn enqueue(peer: &mut Peer, retired: u32, created: u32, now: Duration) {
    peer.queue_bot_replacement(
        BotReplacement {
            retired,
            created: create_bot(created),
            waits_for_presentation: false,
        },
        now + SILENCE_TIME,
    );
}

fn send_packet(peer: &mut Peer, sequence: &mut u32) -> (u32, Packet) {
    *sequence += 1;
    let mut packet = Packet::default();
    let sent = peer
        .world
        .send_frame(
            FIRST_TICK,
            Vec::new(),
            false,
            None,
            &mut peer.egress,
            |payload| {
                packet.payload = payload;
                Ok::<_, io::Error>(*sequence)
            },
        )
        .unwrap();
    (sent.sequence, packet)
}

fn send_records(peer: &mut Peer, schemas: &Schemas, sequence: &mut u32) -> (u32, Vec<(u32, u8)>) {
    let (sent, packet) = send_packet(peer, sequence);
    let records = world_records(schemas, &packet)
        .into_iter()
        .filter_map(|record| record.operation.map(|op| (record.entity, op)))
        .collect();
    (sent, records)
}

fn acknowledge(peer: &mut Peer, sent_sequence: u32, now: Duration) {
    let report = peer.egress.acknowledge(sent_sequence + 1, 1);
    peer.world.acknowledge(report, now);
}

fn started_peer(schemas: &Schemas, bots: &[u32], slot: i8) -> (Peer, u32) {
    let scene = PreparedScene::fixture_for_owner_admission(HeroCatalog::default());
    started_peer_in(schemas, &scene, bots, slot)
}

fn started_peer_in(
    schemas: &Schemas,
    scene: &PreparedScene,
    bots: &[u32],
    slot: i8,
) -> (Peer, u32) {
    let owner = player_entity(slot as usize);
    let card = PlayerCard::default();
    let viewer = PlayerAppearance {
        entity: owner,
        slot,
        team: 0,
        card: &card,
    };
    let mut peer = Peer::new(owner);
    peer.world.start(scene, &viewer, FIRST_TICK).unwrap();
    for &bot in bots {
        peer.world.create_bot(create_bot(bot));
    }
    let mut sequence = 0;
    while !peer.world.ready().is_empty() {
        assert!(sequence < 8, "fixture world did not finish loading");
        let (sent_sequence, _) = send_records(&mut peer, schemas, &mut sequence);
        acknowledge(&mut peer, sent_sequence, Duration::ZERO);
    }
    for &bot in bots {
        assert!(peer.world.identity_ready(bot));
    }
    (peer, sequence)
}

fn fire_at_bot(scene: &mut PreparedScene, shooter: &Peer, target: u32, amount: f64) -> BotHit {
    fire_at_bot_at(scene, shooter, target, amount, FIRST_TICK, Duration::ZERO)
}

fn fire_at_bot_at(
    scene: &mut PreparedScene,
    shooter: &Peer,
    target: u32,
    amount: f64,
    tick: u32,
    now: Duration,
) -> BotHit {
    use crate::{
        commands::Command,
        game_combat::{PosedHitscan, ShotContext},
        game_hitscan::{DamageTags, HitDefinition},
        game_instance::RETAIL_QUANTA,
    };

    let (room, queries) = scene.bot_simulation();
    room.hitscan(
        &queries,
        PosedHitscan {
            ray_category: None,
            source: shooter.world.owner() | 1,
            origin: [0.0, 0.8, 0.0],
            direction: [1.0, 0.0, 0.0],
            command: Command {
                frame: tick,
                ..Command::default()
            },
            shot_frame: tick,
            reach: 8.0,
            hit: HitDefinition {
                tags: DamageTags::EMPTY,
                amount,
                loadout: None,
                critical: 1.0,
                falloff: None,
            },
            knockback: None,
        },
        ShotContext {
            team: 0,
            quanta: RETAIL_QUANTA,
            tick,
            now,
        },
        |entity| entity == target && shooter.world.actor_contact_ready(entity),
    )
    .unwrap()
    .unwrap()
}

fn late_target_contract() -> serde_json::Value {
    let data: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/late-target-health-v1.json"
    ))
    .unwrap();
    assert_eq!(data["schema_version"], 1);
    assert_eq!(data["target_build"], 104319);
    assert_eq!(data["case_id"], "late-target-health-v1");
    data
}

fn send_health(peer: &mut Peer, schemas: &Schemas, seq: &mut u32, tick: u32) -> (u32, u32, f32) {
    *seq += 1;
    let mut packet = Packet::default();
    let sent = peer
        .world
        .send_frame(tick, vec![], false, None, &mut peer.egress, |payload| {
            packet.payload = payload;
            Ok::<_, io::Error>(*seq)
        })
        .unwrap();
    let records = world_records(schemas, &packet);
    let [record] = records.as_slice() else {
        panic!("expected only the cumulative health revision: {records:?}")
    };
    assert_eq!(record.operation, Some(2));
    (sent.sequence, record.entity, record.base_health.unwrap())
}

#[test]
fn delayed_target_creation_replays_the_latest_hit_after_ack_and_loss() {
    use crate::{
        game_bots::{BOT_RECORD_DELAY, Bot},
        game_clock::TICK_PERIOD,
        game_pools::HealthPools,
    };
    let case = late_target_contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let a = input["initial_body"].as_u64().unwrap() as u32;
    let hp = input["hit_points"].as_f64().unwrap();
    let viewer_hero = input["viewer_hero"].as_u64().unwrap();
    let catalog = HeroCatalog::from_json(
        &serde_json::json!({
            format!("{viewer_hero:#018x}"): {
                "name":"Test", "class":"Damage", "body":"0x0400000000000001"
            }
        })
        .to_string(),
    )
    .unwrap();
    let position = [4.0, 0.0, 0.0];
    let template = Bot::fixture_walker(position);
    let hero = template.spawn.hero;
    let body = template.spawn.body;
    let pools = HealthPools {
        health: hp,
        armour: 0.0,
        shields: 0.0,
    };
    let target = Bot::practice_target(
        a,
        hero,
        body,
        "Target".into(),
        hp,
        position,
        0.0,
        Default::default(),
        0,
    );
    let mut scene = PreparedScene::fixture_for_owner_admission_with_bots(catalog, vec![target]);
    scene.simulation_mut().set_practice_target_bot(
        a,
        position,
        0.0,
        vec![(hero, body, "Target".into(), pools)],
    );
    let schemas = fixture();
    let (mut fast, mut seq) = started_peer_in(&schemas, &scene, &[], 0);
    let (mut slow, mut delayed) = started_peer_in(&schemas, &scene, &[], 1);
    let kill = fire_at_bot(
        &mut scene,
        &fast,
        a,
        input["finish_damage"].as_f64().unwrap(),
    );
    assert_eq!(kill.damage.amount, hp);
    let terminal = scene.simulation_mut().take_scripted_health();
    for peer in [&mut fast, &mut slow] {
        peer.queue_replacements_and_health(&[], &terminal, Duration::ZERO);
    }
    let (sent, ops) = send_records(&mut fast, &schemas, &mut seq);
    assert_eq!(ops, [(a, 2)]);
    acknowledge(&mut fast, sent, Duration::ZERO);
    let (held, ops) = send_records(&mut slow, &schemas, &mut delayed);
    assert_eq!(ops, [(a, 2)]);
    let due = Duration::from_millis(input["respawn_ms"].as_u64().unwrap());
    assert_eq!(due, BOT_RESPAWN_TIME);
    let tick =
        FIRST_TICK + u32::try_from(due.as_millis().div_ceil(TICK_PERIOD.as_millis())).unwrap();
    let (sim, queries) = scene.bot_simulation();
    let changes = sim.finish_tick(&queries, tick, due).unwrap();
    assert_eq!(changes.len(), 1);
    let b = changes[0].created.entity;
    for peer in [&mut fast, &mut slow] {
        peer.queue_replacements_and_health(&changes, &[], due);
        peer.flush_combat(&schemas, due, Some(sim)).unwrap();
    }
    let (sent, ops) = send_records(&mut fast, &schemas, &mut seq);
    assert_eq!(serde_json::json!(ops), expected["transition"]);
    acknowledge(&mut fast, sent, due);
    assert!(fast.world.actor_contact_ready(b));
    assert!(!slow.world.actor_contact_ready(b));
    let tick = tick + BOT_RECORD_DELAY;
    let now = due + TICK_PERIOD * BOT_RECORD_DELAY;
    assert!(sim.finish_tick(&queries, tick, now).unwrap().is_empty());
    let [first, second]: [f64; 2] =
        serde_json::from_value(input["subsequent_hits"].clone()).unwrap();
    let current = expected["current_health"].as_f64().unwrap() as f32;
    let intermediate = expected["intermediate_health"].as_f64().unwrap() as f32;
    for (amount, value) in [(first, intermediate), (second, current)] {
        let hit = fire_at_bot_at(&mut scene, &fast, b, amount, tick, now);
        assert_eq!(hit.damage.amount, amount);
        let health = scene.simulation_mut().take_scripted_health();
        for peer in [&mut fast, &mut slow] {
            peer.queue_replacements_and_health(&[], &health, now);
            peer.flush_combat(&schemas, now, Some(scene.simulation()))
                .unwrap();
        }
        let (sent, entity, hp) = send_health(&mut fast, &schemas, &mut seq, tick);
        assert_eq!((entity, hp), (b, value));
        acknowledge(&mut fast, sent, now);
        assert!(slow.world.ready().is_empty());
    }
    assert_eq!(
        scene.simulation().body_healths().unwrap()[&b],
        f64::from(current)
    );
    let mut late = Peer::new(player_entity(2));
    let viewer = PlayerAppearance {
        entity: late.world.owner(),
        slot: 2,
        team: 0,
        card: &PlayerCard::default(),
    };
    late.world.start(&scene, &viewer, tick).unwrap();
    let mut late_seq = 0;
    let mut snapshots = Vec::new();
    while !late.world.ready().is_empty() {
        assert!(late_seq < 8);
        let (sent, packet) = send_packet(&mut late, &mut late_seq);
        for record in world_records(&schemas, &packet) {
            assert_ne!(record.entity, a);
            if record.entity == b {
                snapshots.push((record.operation, record.create_base_health));
            }
        }
        acknowledge(&mut late, sent, now);
    }
    assert_eq!(snapshots, [(Some(1), Some(current))]);
    assert!(late.world.identity_ready(b));
    assert!(!late.world.identity_ready(a));

    // The other viewer can still select and possess a body while A is in flight.
    let viewer = PlayerAppearance {
        entity: fast.world.owner(),
        slot: 0,
        team: 0,
        card: &PlayerCard::default(),
    };
    fast.world.present(&scene, FIRST_TICK).unwrap();
    let live = super::death_notice::pick_body(&mut fast, &mut scene, &viewer, viewer_hero);
    for _ in 0..8 {
        if fast.world.owner_body_ready(live) {
            break;
        }
        super::death_notice::acknowledge_world_frame(&mut fast, &mut seq);
    }
    assert!(fast.world.owner_body_ready(live));
    fast.world.queue_commands(
        tick,
        &[crate::commands::Command {
            frame: tick,
            ..Default::default()
        }],
    );
    let (used, leave) = fast
        .world
        .advance_input(&mut scene, &viewer, RETAIL_QUANTA, 512)
        .unwrap();
    assert!(used > 0 && !leave);
    assert!(!fast.world.has_input_work());
    assert_eq!(fast.world.command_ack(tick + 1), tick);
    assert!(slow.world.health_pending(a));
    acknowledge(&mut slow, held, now);
    slow.flush_combat(&schemas, now, Some(scene.simulation()))
        .unwrap();
    let (create, ops) = send_records(&mut slow, &schemas, &mut delayed);
    assert_eq!(serde_json::json!(ops), expected["transition"]);
    assert!(slow.world.ready().is_empty());
    let (gap, ops) = send_records(&mut slow, &schemas, &mut delayed);
    assert!(ops.is_empty());
    acknowledge(&mut slow, gap, now);
    acknowledge(&mut slow, create, now); // stale ACK cannot release the pending HP
    assert!(!slow.world.identity_ready(b));
    let (resent, ops) = send_records(&mut slow, &schemas, &mut delayed);
    assert_eq!(serde_json::json!(ops), expected["transition"]);
    assert!(slow.world.ready().is_empty());
    acknowledge(&mut slow, resent, now);
    let (lost, entity, hp) = send_health(&mut slow, &schemas, &mut delayed, tick);
    assert_eq!((entity, hp), (b, current));
    let (later, empty) = send_records(&mut slow, &schemas, &mut delayed);
    assert!(empty.is_empty());
    assert_eq!(later, lost + 1);
    acknowledge(&mut slow, later, now);
    let (retry, entity, hp) = send_health(&mut slow, &schemas, &mut delayed, tick + 1);
    assert_eq!((entity, hp), (b, current));
    acknowledge(&mut slow, retry, now);
    assert!(slow.world.ready().is_empty());
    assert!(!slow.world.health_pending(b));
}

#[test]
fn retiring_an_unseen_successor_preserves_only_the_predecessors_delivery() {
    let case = late_target_contract();
    let a = case["input"]["initial_body"].as_u64().unwrap() as u32;
    let b = a + 1;
    let current = case["expected"]["current_health"].as_f64().unwrap() as f32;
    let schemas = fixture();
    let (mut peer, mut seq) = started_peer(&schemas, &[a], 0);
    let now = Duration::ZERO;
    let hp = |entity, value| EntityUpdate {
        entity,
        operation: Some(Operation::Update(vec![health(value, 100.0, 0.0, 0.0)])),
        ..Default::default()
    };
    enqueue(&mut peer, a, b, now);
    peer.queue_replacements_and_health(&[], &[hp(a, 0.0), hp(b, current)], now);
    peer.queue_combat_notice(CombatNotice::Hit {
        target: b,
        dealt: 20.0,
        critical: false,
        killed: false,
        shot_frame: FIRST_TICK,
    });
    peer.flush_combat(&schemas, now, None).unwrap();
    let (held, ops) = send_records(&mut peer, &schemas, &mut seq);
    assert_eq!(ops, [(a, 2)]);
    peer.retire_enemy(b);
    peer.retire_enemy(b);
    peer.flush_combat(&schemas, now, None).unwrap();
    assert_eq!(peer.pending_combat_notices().count(), 0);
    assert!(peer.world.ready().is_empty());
    assert!(peer.world.health_pending(a));
    acknowledge(&mut peer, held, now);
    peer.flush_combat(&schemas, now, None).unwrap();
    let (destroy, ops) = send_records(&mut peer, &schemas, &mut seq);
    assert_eq!(
        serde_json::json!(ops),
        case["expected"]["retired_before_create"]
    );
    acknowledge(&mut peer, destroy, now);
    peer.flush_combat(&schemas, SILENCE_TIME, None).unwrap();
    for entity in [a, b] {
        assert!(!peer.world.tracks_current_bot(entity));
        assert!(!peer.world.identity_ready(entity));
        assert!(!peer.world.health_pending(entity));
    }
    assert!(peer.world.ready().is_empty());
}

#[test]
fn clearing_a_waiting_viewer_leaves_the_next_admission_independent() {
    let case = late_target_contract();
    let a = case["input"]["initial_body"].as_u64().unwrap() as u32;
    let b = a + 1;
    let schemas = fixture();
    let (mut leaving, mut seq) = started_peer(&schemas, &[a], 0);
    enqueue(&mut leaving, a, b, Duration::ZERO);
    leaving
        .flush_combat(&schemas, Duration::ZERO, None)
        .unwrap();
    let (old_create, ops) = send_records(&mut leaving, &schemas, &mut seq);
    assert_eq!(serde_json::json!(ops), case["expected"]["transition"]);
    enqueue(&mut leaving, b, b + 1, Duration::ZERO);
    leaving.queue_replacements_and_health(
        &[],
        &[EntityUpdate {
            entity: b + 1,
            operation: Some(Operation::Update(vec![health(45.0, 100.0, 0.0, 0.0)])),
            ..Default::default()
        }],
        Duration::ZERO,
    );
    leaving.clear_world();
    let (mut fresh, mut next_seq) = started_peer(&schemas, &[a], 0);
    acknowledge(&mut leaving, old_create, SILENCE_TIME);
    leaving.flush_combat(&schemas, SILENCE_TIME, None).unwrap();
    assert!(!leaving.world.world_started());
    assert!(leaving.world.ready().is_empty());
    enqueue(&mut fresh, a, b, SILENCE_TIME);
    fresh.flush_combat(&schemas, SILENCE_TIME, None).unwrap();
    let (new_create, ops) = send_records(&mut fresh, &schemas, &mut next_seq);
    assert_eq!(serde_json::json!(ops), case["expected"]["transition"]);
    assert!(!fresh.world.identity_ready(b));
    acknowledge(&mut fresh, new_create, SILENCE_TIME);
    fresh.flush_combat(&schemas, SILENCE_TIME, None).unwrap();
    assert!(fresh.world.identity_ready(b));
    assert!(!fresh.world.tracks_current_bot(b + 1));
    assert!(fresh.world.ready().is_empty());
}

#[test]
fn unseen_generation_drops_its_notices_and_health_before_coalescing() {
    let case = late_target_contract();
    let input = &case["input"];
    let expected = &case["expected"];
    let a = input["initial_body"].as_u64().unwrap() as u32;
    let (b, c) = (a + 1, a + 2);
    let schemas = fixture();
    let (mut peer, mut seq) = started_peer(&schemas, &[a], 0);
    let change = |retired, created| BotReplacement {
        retired,
        created: create_bot(created),
        waits_for_presentation: false,
    };
    let hp = |entity, value| EntityUpdate {
        entity,
        operation: Some(Operation::Update(vec![health(value, 100.0, 0.0, 0.0)])),
        ..Default::default()
    };
    peer.queue_replacements_and_health(
        &[change(a, b)],
        &[
            hp(a, 0.0),
            hp(b, expected["intermediate_health"].as_f64().unwrap() as f32),
        ],
        Duration::ZERO,
    );
    peer.queue_combat_notice(CombatNotice::Hit {
        target: b,
        dealt: 20.0,
        critical: false,
        killed: false,
        shot_frame: FIRST_TICK,
    });
    peer.flush_combat(&schemas, Duration::ZERO, None).unwrap();
    let (held, ops) = send_records(&mut peer, &schemas, &mut seq);
    assert_eq!(ops, [(a, 2)]);
    assert_eq!(peer.pending_combat_notices().count(), 1);
    let now = Duration::from_millis(input["respawn_ms"].as_u64().unwrap());
    let current = expected["current_health"].as_f64().unwrap() as f32;
    peer.queue_replacements_and_health(&[change(b, c)], &[hp(b, 0.0), hp(c, current)], now);
    assert_eq!(peer.pending_combat_notices().count(), 0);
    acknowledge(&mut peer, held, now);
    peer.flush_combat(&schemas, now, None).unwrap();
    let (created, ops) = send_records(&mut peer, &schemas, &mut seq);
    assert_eq!(serde_json::json!(ops), expected["coalesced_transition"]);
    assert!(!peer.world.tracks_current_bot(b));
    assert!(!peer.world.health_pending(b));
    assert!(peer.world.ready().is_empty());
    acknowledge(&mut peer, created, now);
    let (sent, entity, hp) = send_health(&mut peer, &schemas, &mut seq, FIRST_TICK + 1);
    assert_eq!((entity, hp), (c, current));
    acknowledge(&mut peer, sent, now);
    assert!(peer.world.ready().is_empty());
}

#[test]
fn settled_bot_weapon_damage_reaches_shooter_and_observer_delivery() {
    let input = contract().input;
    let target = input.bot_ids[0];
    let mut bot = crate::game_bots::Bot::fixture_walker([4.0, 0.0, 0.0]);
    bot.entity = target;
    bot.position = [4.0, 0.0, 0.0];
    let maximum = bot.spawn.health;
    let mut scene = PreparedScene::fixture_for_bots(vec![bot]);
    let schemas = fixture();
    let (mut shooter, mut shooter_sequence) = started_peer(&schemas, &[target], 0);
    let (mut observer, mut observer_sequence) = started_peer(&schemas, &[target], 1);
    let hit = fire_at_bot(&mut scene, &shooter, target, input.room_weapon_hit);
    shooter.bot_hit(hit);
    let room = scene.simulation_mut();
    assert_eq!(
        room.body_healths().unwrap()[&target],
        maximum - input.room_weapon_hit
    );
    let [update]: [EntityUpdate; 1] = room.take_scripted_health().try_into().unwrap();
    for (peer, sequence) in [
        (&mut shooter, &mut shooter_sequence),
        (&mut observer, &mut observer_sequence),
    ] {
        assert!(!peer.world.health_pending(target));
        peer.world.queue_health(update.clone());
        let (_, records) = send_records(peer, &schemas, sequence);
        assert_eq!(records, [(target, 2)]);
    }
}

#[test]
fn weapon_kill_and_target_reselection_share_each_viewers_acknowledged_chain() {
    use crate::{game_bots::Bot, game_pools::HealthPools};

    #[derive(Deserialize)]
    struct Selection {
        schema_version: u32,
        input: Target,
        expected: Transitions,
    }
    #[derive(Deserialize)]
    struct Target {
        initial_body: u32,
        hit_points: f64,
        shot_damage: f64,
        respawn_ms: u64,
    }
    #[derive(Deserialize)]
    struct Transitions {
        respawn: [(u32, u8); 2],
        after_respawn: [(u32, u8); 2],
        delayed: [(u32, u8); 2],
        live_body: u32,
    }
    let Selection {
        schema_version,
        input,
        expected,
    } = serde_json::from_str(include_str!(
        "../../../../fixtures/behavior/selectable-target-reselection-v1.json"
    ))
    .unwrap();
    assert_eq!(schema_version, 1);
    let due = Duration::from_millis(input.respawn_ms);
    assert_eq!(due, BOT_RESPAWN_TIME);
    let a = input.initial_body;
    let position = [4.0, 0.0, 0.0];
    let template = Bot::fixture_walker(position);
    let hero = template.spawn.hero;
    let body = template.spawn.body;
    let pools = HealthPools {
        health: input.hit_points,
        armour: 0.0,
        shields: 0.0,
    };
    let target = Bot::practice_target(
        a,
        hero,
        body,
        "First".into(),
        pools.total(),
        position,
        0.0,
        Default::default(),
        0,
    );
    let mut scene =
        PreparedScene::fixture_for_owner_admission_with_bots(HeroCatalog::default(), vec![target]);
    scene.simulation_mut().set_practice_target_bot(
        a,
        position,
        0.0,
        vec![
            (hero, body, "First".into(), pools),
            (hero + 1, body, "Second".into(), pools),
        ],
    );
    let schemas = fixture();
    let (mut shooter, mut seq) = started_peer_in(&schemas, &scene, &[], 0);
    let (mut observer, mut obs_seq) = started_peer_in(&schemas, &scene, &[], 1);
    let hit = fire_at_bot(&mut scene, &shooter, a, input.shot_damage);
    assert_eq!(hit.damage.amount, input.hit_points);
    assert!(
        matches!(hit.notices[0], Some(CombatNotice::Hit { target, killed: true, .. }) if target == a)
    );
    let (room, queries) = scene.bot_simulation();
    assert_eq!(room.body_healths().unwrap()[&a], 0.0);
    let [terminal]: [EntityUpdate; 1] = room.take_scripted_health().try_into().unwrap();
    shooter.world.queue_health(terminal.clone());
    observer.world.queue_health(terminal);
    let (held, hp) = send_records(&mut shooter, &schemas, &mut seq);
    assert_eq!(hp, [(a, 2)]);
    let (sent, hp) = send_records(&mut observer, &schemas, &mut obs_seq);
    assert_eq!(hp, [(a, 2)]);
    acknowledge(&mut observer, sent, Duration::ZERO);

    let tick = FIRST_TICK + 1;
    assert!(
        room.finish_tick(&queries, tick, due - Duration::from_millis(1))
            .unwrap()
            .is_empty()
    );
    let changes = room.finish_tick(&queries, tick + 1, due).unwrap();
    let [respawn] = changes.as_slice() else {
        panic!("expected exactly one respawn")
    };
    let b = respawn.created.entity;
    assert_eq!(room.body_healths().unwrap()[&b], input.hit_points);
    for peer in [&mut shooter, &mut observer] {
        peer.queue_bot_replacement(respawn.clone(), due + SILENCE_TIME);
        peer.flush_combat(&schemas, due, Some(room)).unwrap();
    }
    assert!(shooter.world.ready().is_empty());
    let (sent, ops) = send_records(&mut observer, &schemas, &mut obs_seq);
    assert_eq!(ops, expected.respawn);
    acknowledge(&mut observer, sent, due);
    assert!(observer.world.identity_ready(b));

    // Both selections commit before publication. One peer saw B, the other still sees A.
    let now = due + Duration::from_millis(16);
    assert!(room.set_practice_target_hero(hero + 1, tick + 2));
    assert!(room.set_practice_target_hero(hero, tick + 2));
    let swaps = room.finish_tick(&queries, tick + 2, now).unwrap();
    assert_eq!(swaps.len(), 2);
    let c = swaps[0].created.entity;
    let d = expected.live_body;
    assert_eq!(swaps[0].retired, b);
    assert_eq!(swaps[1].retired, c);
    assert_eq!(swaps[1].created.entity, d);
    assert!(room.take_retired_enemies().is_empty());
    assert!(room.take_created().is_empty());
    assert!(
        room.finish_tick(&queries, tick + 3, now + Duration::from_millis(16))
            .unwrap()
            .is_empty()
    );
    let (mut late, _) = started_peer_in(&schemas, &scene, &[], 2);
    assert!(late.world.identity_ready(d));
    for peer in [&mut shooter, &mut observer, &mut late] {
        for swap in &swaps {
            peer.queue_bot_replacement(swap.clone(), now + SILENCE_TIME);
        }
        peer.flush_combat(&schemas, now, Some(scene.simulation()))
            .unwrap();
    }
    assert!(late.world.ready().is_empty());
    assert!(shooter.world.ready().is_empty());
    let (sent, ops) = send_records(&mut observer, &schemas, &mut obs_seq);
    assert_eq!(ops, expected.after_respawn);
    acknowledge(&mut observer, sent, now);
    acknowledge(&mut shooter, held, now);
    shooter
        .flush_combat(&schemas, now, Some(scene.simulation()))
        .unwrap();
    let (sent, ops) = send_records(&mut shooter, &schemas, &mut seq);
    assert_eq!(ops, expected.delayed);
    acknowledge(&mut shooter, sent, now);
    for peer in [&mut shooter, &mut observer, &mut late] {
        peer.flush_combat(&schemas, now + SILENCE_TIME, Some(scene.simulation()))
            .unwrap();
        assert!(peer.world.ready().is_empty());
        assert!(peer.world.identity_ready(d));
        for stale in [a, b, c] {
            assert!(!peer.world.tracks_current_bot(stale));
            assert!(!peer.world.identity_ready(stale));
        }
    }
}

#[test]
fn pending_respawn_chain_preserves_notice_gate_and_independent_bot_delivery() {
    let Fixture {
        input: Input { bot_ids, .. },
        expected,
        ..
    } = contract();
    let [a, b, c, d, e] = bot_ids;
    let schemas = fixture();
    let (mut peer, mut sequence) = started_peer(&schemas, &[a, d], 0);
    let first = BOT_RESPAWN_TIME;
    let second = first + BOT_RESPAWN_TIME;

    // Leave A's last HP update in flight while both respawns occur in the room.
    peer.world.queue_health(EntityUpdate {
        entity: a,
        operation: Some(Operation::Update(vec![health(0.0, 200.0, 0.0, 0.0)])),
        ..EntityUpdate::default()
    });
    let (_, old_health) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(old_health, [(a, 2)]);
    enqueue(&mut peer, a, b, first);
    peer.flush_combat(&schemas, first, None).unwrap();
    assert!(peer.world.ready().is_empty());

    enqueue(&mut peer, b, c, second);
    enqueue(&mut peer, d, e, second);
    peer.flush_combat(&schemas, second, None).unwrap();
    let (unrelated, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, expected.independent_transition);
    acknowledge(&mut peer, unrelated, second);
    assert!(peer.world.identity_ready(e));
    assert!(peer.world.health_pending(a));

    // The later receipt reports A's update missing. Retry it before A can retire.
    let (retry, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, [(a, 2)]);
    acknowledge(&mut peer, retry, second);
    peer.flush_combat(&schemas, second, None).unwrap();
    let (coalesced, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, expected.coalesced_transition);
    acknowledge(&mut peer, coalesced, second);
    assert!(!peer.world.identity_ready(b));
    assert!(peer.world.identity_ready(c));
}

#[test]
fn next_respawn_waits_for_the_preceding_create_acknowledgement() {
    let Fixture {
        input: Input { bot_ids, .. },
        expected,
        ..
    } = contract();
    let [a, b, c, ..] = bot_ids;
    let schemas = fixture();
    let (mut peer, mut sequence) = started_peer(&schemas, &[a], 0);
    let first = BOT_RESPAWN_TIME;
    let second = first + BOT_RESPAWN_TIME;

    enqueue(&mut peer, a, b, first);
    peer.flush_combat(&schemas, first, None).unwrap();
    let (first_packet, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, expected.first_transition);
    assert!(!peer.world.identity_ready(b));

    enqueue(&mut peer, b, c, second);
    peer.flush_combat(&schemas, second, None).unwrap();
    assert!(peer.world.ready().is_empty());
    let after_notice_expiry = second + SILENCE_TIME;
    peer.flush_combat(&schemas, after_notice_expiry, None)
        .unwrap();
    assert!(peer.world.ready().is_empty());

    acknowledge(&mut peer, first_packet, after_notice_expiry);
    assert!(peer.world.identity_ready(b));
    peer.flush_combat(&schemas, after_notice_expiry, None)
        .unwrap();
    let (second_packet, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, expected.second_transition);
    acknowledge(&mut peer, second_packet, after_notice_expiry);
    assert!(peer.world.identity_ready(c));
}

#[test]
fn stale_respawn_from_before_peer_start_does_not_block_next_generation() {
    let Fixture {
        input: Input { bot_ids, .. },
        expected,
        ..
    } = contract();
    let [a, b, c, ..] = bot_ids;
    let schemas = fixture();
    let (mut peer, mut sequence) = started_peer(&schemas, &[b], 0);
    let first = BOT_RESPAWN_TIME;
    let second = first + BOT_RESPAWN_TIME;

    enqueue(&mut peer, a, b, first);
    enqueue(&mut peer, b, c, second);
    peer.flush_combat(&schemas, second, None).unwrap();
    let (current, records) = send_records(&mut peer, &schemas, &mut sequence);
    assert_eq!(records, expected.second_transition);
    acknowledge(&mut peer, current, second);
    assert!(peer.world.identity_ready(c));
}
