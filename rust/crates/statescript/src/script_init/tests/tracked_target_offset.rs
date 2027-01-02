use std::collections::BTreeMap;

use super::*;
use crate::schema::fields;

const GRAPH_ID: u32 = 0xef90;
const ENTITY_ID: u32 = 42;
const INSTANCE_ID: u16 = 1;
const ORIGIN_VAR: u32 = 10;
const OFFSET_VAR: u32 = 11;
const OUTPUT_VAR: u32 = 20;

#[derive(Default)]
struct OffsetWorld {
    positions: BTreeMap<u32, [f64; 3]>,
    vars: BTreeMap<(u32, u32), Value>,
    queries: Vec<(u32, [f64; 3], f64)>,
}

impl World for OffsetWorld {
    fn entity_variable(&mut self, entity: u32, id: u32) -> Option<Value> {
        self.vars.get(&(entity, id)).cloned()
    }

    fn position(&mut self, entity: u32) -> Option<[f64; 3]> {
        self.positions.get(&entity).copied()
    }

    fn spatial(&self) -> Option<&dyn WorldSpatial> {
        Some(self)
    }

    fn spatial_mut(&mut self) -> Option<&mut dyn WorldSpatial> {
        Some(self)
    }
}

impl WorldSpatial for OffsetWorld {
    fn tracked_targets(
        &mut self,
        _site: Site,
        origin: u32,
        offset: [f64; 3],
        radius: f64,
        _filter: &Json,
    ) -> Option<Vec<u32>> {
        self.queries.push((origin, offset, radius));
        Some(Vec::new())
    }
}

fn run_tracked_targets(
    world: &mut OffsetWorld,
    with_origin_field: bool,
    offset_cfg: Json,
) -> Snapshot {
    let mut tracker_fields = json!({
        fields::GRAPH_FIELD_08285CD6: 1,
        fields::ENEMY_RANGE_OVERRIDE: offset_cfg,
        "m_radius": 5.0,
        fields::TRACK_TARGETS_DETONATE_VAR: var(OUTPUT_VAR, false),
    });
    if with_origin_field {
        tracker_fields[fields::GRAPH_FIELD_8DCA77B6] = var(ORIGIN_VAR, true);
    }
    let graphs = store(vec![graph(
        GRAPH_ID,
        vec![
            node(
                0,
                "STUStatescriptEntry",
                None,
                json!({"m_outPlug": plug(&[(1, "m_beginPlug")], &[])}),
            ),
            node(
                1,
                "STUStatescriptStateTrackTargets",
                Some(0),
                tracker_fields,
            ),
        ],
        json!([1]),
        json!([0]),
    )]);
    let mut initial_vars = Variables::new();
    for (&(entity, id), value) in &world.vars {
        if entity == ENTITY_ID {
            initial_vars.insert(id, value.clone());
        }
    }
    initialize(
        &graphs,
        ENTITY_ID,
        initial_vars,
        vec![Root::new(INSTANCE_ID, GRAPH_ID)],
        world,
        MAX_INIT_WORK,
    )
    .expect("initialize tracked targets graph")
}

#[test]
fn nonzero_origin_accepts_same_entity_offset_as_zero() {
    let mut world = OffsetWorld::default();
    world.positions.insert(ENTITY_ID, [10.0, 2.0, -3.0]);
    world
        .vars
        .insert((ENTITY_ID, ORIGIN_VAR), Value::Entity(ENTITY_ID));
    world
        .vars
        .insert((ENTITY_ID, OFFSET_VAR), Value::Entity(ENTITY_ID));

    let snapshot = run_tracked_targets(&mut world, true, var(OFFSET_VAR, true));
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(world.queries, vec![(ENTITY_ID, [0.0, 0.0, 0.0], 5.0)]);
}

#[test]
fn nonzero_origin_computes_relative_offset_for_other_entity() {
    let other_entity = 99;
    let mut world = OffsetWorld::default();
    world.positions.insert(ENTITY_ID, [10.0, 2.0, -3.0]);
    world.positions.insert(other_entity, [13.0, 4.0, 1.0]);
    world
        .vars
        .insert((ENTITY_ID, ORIGIN_VAR), Value::Entity(ENTITY_ID));
    world
        .vars
        .insert((ENTITY_ID, OFFSET_VAR), Value::Entity(other_entity));

    let snapshot = run_tracked_targets(&mut world, true, var(OFFSET_VAR, true));
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(world.queries, vec![(ENTITY_ID, [3.0, 2.0, 4.0], 5.0)]);
}

#[test]
fn nonzero_origin_treats_null_offset_as_zero() {
    let mut world = OffsetWorld::default();
    world.positions.insert(ENTITY_ID, [10.0, 2.0, -3.0]);
    world
        .vars
        .insert((ENTITY_ID, ORIGIN_VAR), Value::Entity(ENTITY_ID));
    world.vars.insert((ENTITY_ID, OFFSET_VAR), Value::Null);

    let snapshot = run_tracked_targets(&mut world, true, var(OFFSET_VAR, true));
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(world.queries, vec![(ENTITY_ID, [0.0, 0.0, 0.0], 5.0)]);
}

#[test]
fn nonzero_origin_accepts_finite_vector_offset() {
    let mut world = OffsetWorld::default();
    world.positions.insert(ENTITY_ID, [10.0, 2.0, -3.0]);
    world
        .vars
        .insert((ENTITY_ID, ORIGIN_VAR), Value::Entity(ENTITY_ID));
    world
        .vars
        .insert((ENTITY_ID, OFFSET_VAR), Value::Vector([1.5, -0.5, 2.0]));

    let snapshot = run_tracked_targets(&mut world, true, var(OFFSET_VAR, true));
    assert!(
        snapshot.diagnostics.is_empty(),
        "{:?}",
        snapshot.diagnostics
    );
    assert_eq!(world.queries, vec![(ENTITY_ID, [1.5, -0.5, 2.0], 5.0)]);
}

#[test]
fn invalid_and_non_finite_offsets_report_unsupported_field() {
    let cases = [
        (true, Value::Vector([f64::NAN, 0.0, 0.0]), "NaN vector"),
        (
            true,
            Value::Vector([0.0, f64::INFINITY, 0.0]),
            "infinite vector",
        ),
        (true, Value::Integer(7), "non-vector scalar"),
        (false, Value::Null, "null offset without origin"),
        (
            true,
            Value::Entity(999),
            "unknown entity offset with nonzero origin",
        ),
    ];
    for (with_origin_field, offset_value, label) in cases {
        let mut world = OffsetWorld::default();
        world.positions.insert(ENTITY_ID, [10.0, 2.0, -3.0]);
        if with_origin_field {
            world
                .vars
                .insert((ENTITY_ID, ORIGIN_VAR), Value::Entity(ENTITY_ID));
        }
        world.vars.insert((ENTITY_ID, OFFSET_VAR), offset_value);

        let snapshot = run_tracked_targets(&mut world, with_origin_field, var(OFFSET_VAR, true));
        assert!(
            world.queries.is_empty(),
            "{label}: unexpected query {:?}",
            world.queries
        );
        assert!(
            snapshot
                .diagnostics
                .iter()
                .any(|diag| diag.issue == Issue::UnsupportedField("tracked target offset")),
            "{label}: expected tracked target offset diagnostic, got {:?}",
            snapshot.diagnostics
        );
    }
}
