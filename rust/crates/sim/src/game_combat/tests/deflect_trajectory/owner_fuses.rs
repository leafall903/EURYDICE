use super::*;
use crate::{
    game_projectiles::{ImpactSpawn, ProjectileToken},
    script_graph::GraphStore,
    script_wire::Value,
};

const DEF: u64 = 0x0400_0000_0000_7130;

fn contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/projectile-owner-fuse-contact-v1.json"
    ))
    .unwrap()
}

fn setup_fuses(case: &Json, data: &Json) -> (RoomSimulation, [BodyId; 3]) {
    let (mut room, ids) = setup(case);
    let graphs = GraphStore::from_json(data["bundle"].to_string().as_bytes()).unwrap();
    room.set_script_graphs(Arc::new(graphs), 1);
    (room, ids)
}

fn flight(room: &mut RoomSimulation, owner: BodyId, seq: u64, x: f64) -> u32 {
    let point = [x, 1.0, -8.0];
    let token = ProjectileToken::server_only(seq);
    let tick = FIXTURE_CONTEXT.tick;
    let actor = room
        .spawn_scripted_projectile_actor(
            owner.entity,
            1,
            DEF,
            point,
            [1.0, 0.0, 0.0],
            0,
            tick,
            token,
            None,
        )
        .unwrap();
    let mut flight = ProjectileFlight::new(
        ProjectileBallistics {
            speed: 1.0,
            lifetime: 1.0,
            max_distance: None,
            radius: 0.0,
            terrain_radius: 0.0,
            sticks_on_impact: false,
            terrain_rebound: None,
            definition: Some(DEF),
            direct: None,
            blast: None,
        },
        point,
        [1.0, 0.0, 0.0],
        Some(tick),
    )
    .unwrap();
    flight.script_entity = Some(actor);
    room.spawn_admitted_launches(
        7,
        owner,
        vec![AdmittedFlight {
            expiry_volley: None,
            stun: None,
            hit_effect: None,
            token,
            launch_frame: tick,
            flight,
            impact_spawn: None,
            mine: None,
            presentation: None,
        }],
    );
    actor
}

fn fire(room: &mut RoomSimulation, case: &Json, owner: BodyId, blocked: bool, tag: u64) {
    let movers = fixture_movers();
    let scene = wall(case, blocked);
    let queries = BotQueries::new(false, &movers, &scene, None);
    let mut ray = encounter_ray(case);
    assert!(ray.hit.tags.push(tag));
    let tick = FIXTURE_CONTEXT.tick;
    room.hitscan(
        &queries,
        PosedHitscan {
            ray_category: None,
            source: owner.entity,
            origin: ray.origin,
            direction: ray.direction,
            command: Command {
                frame: tick,
                ..Default::default()
            },
            shot_frame: tick,
            reach: ray.reach,
            hit: ray.hit,
            knockback: None,
        },
        ShotContext {
            team: 1,
            ..FIXTURE_CONTEXT
        },
        |_| true,
    )
    .unwrap();
}

fn value(room: &RoomSimulation, actor: u32, key: &Json) -> Option<Value> {
    let snapshot = room
        .deployable(actor)
        .unwrap()
        .component
        .as_ref()
        .unwrap()
        .snapshot()
        .unwrap();
    snapshot
        .instances
        .values()
        .find(|instance| instance.graph == 1)
        .unwrap()
        .variables
        .get(&(key.as_u64().unwrap() as u32))
        .cloned()
}

#[test]
fn nearest_owner_fuse_keeps_its_alias_and_delivers_source_and_tags_once() {
    let data = contract();
    let input = &data["input"];
    let expected = &data["expected"];
    let tag = crate::script_graph::asset_guid(&input["tag"]).unwrap();
    for landed in [true, false] {
        let mut case = hitscan_case();
        case["input"]["width"] = json!(0);
        let (mut room, ids) = setup_fuses(&case, &data);
        let owner = ids[0];
        let tick = FIXTURE_CONTEXT.tick;
        let far = flight(&mut room, owner, 1, input["far_x"].as_f64().unwrap());
        let near = flight(&mut room, owner, 2, input["near_x"].as_f64().unwrap());
        let other = flight(&mut room, ids[2], 3, input["foreign_x"].as_f64().unwrap());
        let mut spawn = |definition, x| {
            room.spawn_impact_deployable(
                owner.entity,
                1,
                ImpactSpawn {
                    definition,
                    on_spawn_graph: None,
                },
                [x, 0.75, -8.0],
                0,
                tick,
            );
            room.iter_deployables()
                .find(|(_, d)| d.definition == definition && d.native_projectile_token.is_none())
                .unwrap()
                .0
        };
        let plain = spawn(DEF + 1, -7.0);
        let chosen = if landed {
            spawn(DEF, input["landed_x"].as_f64().unwrap())
        } else {
            near
        };
        fire(&mut room, &case, owner, false, tag);
        assert!(room.deployable(plain).is_some());
        assert_eq!(
            room.world
                .query::<&AdmittedFlight>()
                .iter(&room.world)
                .count(),
            3
        );
        assert_eq!(
            room.settled_scripted_projectile_positions().count(),
            usize::from(!landed)
        );
        for actor in [near, far, other] {
            assert_eq!(
                room.deployable(actor)
                    .unwrap()
                    .projectile_controller_stopped,
                actor == chosen
            );
        }
        let ray = encounter_ray(&case);
        let next = room
            .owner_fuse_hit(owner.entity, ray.origin, ray.direction, ray.reach, tick)
            .unwrap();
        let delta = if landed {
            input["near_x"].as_f64().unwrap()
        } else {
            input["far_x"].as_f64().unwrap()
        };
        assert!((next.distance - (delta - ray.origin[0] - 0.55)).abs() < 1e-5);
        assert_eq!(value(&room, chosen, &expected["source_variable"]), None);
        room.advance_deployables(tick + 1);
        assert_eq!(
            value(&room, chosen, &expected["source_variable"]),
            Some(Value::Entity(owner.entity))
        );
        assert_eq!(
            value(&room, chosen, &expected["tags_variable"]),
            Some(Value::Array(vec![Value::Asset(tag)]))
        );
        assert_eq!(value(&room, far, &expected["source_variable"]), None);
        for offset in 2..=expected["retirement_ticks"].as_u64().unwrap() as u32 {
            room.advance_deployables(tick + offset);
        }
        assert!(room.deployable(chosen).is_none());
    }
}

#[test]
fn wall_matrix_and_closer_actor_prevent_owner_fuse_admission() {
    let data = contract();
    let tag = crate::script_graph::asset_guid(&data["input"]["tag"]).unwrap();
    for obstacle in ["wall", "matrix", "player", "stale"] {
        let mut case = hitscan_case();
        if obstacle != "matrix" {
            case["input"]["width"] = json!(0);
        }
        if obstacle == "player" {
            case["input"]["aimed_target"][0] = json!(-1);
        }
        let (mut room, ids) = setup_fuses(&case, &data);
        room.player_body_mut(ids[2]).unwrap().team = 0;
        let mut original = ids[0];
        if obstacle == "stale" {
            original.generation += 1;
        }
        let wire = flight(
            &mut room,
            original,
            1,
            data["input"]["far_x"].as_f64().unwrap(),
        );
        let before = health(&room, ids[2]);
        fire(&mut room, &case, ids[0], obstacle == "wall", tag);
        assert_eq!(
            health(&room, ids[2]) < before,
            matches!(obstacle, "player" | "stale"),
            "{obstacle}"
        );
        assert!(
            !room.deployable(wire).unwrap().projectile_controller_stopped,
            "{obstacle}"
        );
        room.advance_deployables(FIXTURE_CONTEXT.tick + 1);
        assert_eq!(
            value(&room, wire, &data["expected"]["source_variable"]),
            None,
            "{obstacle}"
        );
    }
}
