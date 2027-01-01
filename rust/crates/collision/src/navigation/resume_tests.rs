use super::tests::{route_scene, test_agent};
use super::*;

#[derive(serde::Deserialize)]
struct Contract {
    input: Input,
    expected: Expected,
}

#[derive(serde::Deserialize)]
struct Input {
    start: Vec3,
    geometry_generation: u64,
    slices: Vec<Vec<usize>>,
    total_limit: usize,
    boundary_radius: i32,
    ramp: Vec3,
    symmetric: Vec3,
    island: Vec3,
    outside: Vec3,
}

#[derive(serde::Deserialize)]
struct Expected {
    minimum_detour_points: usize,
    first_expansion: usize,
    early_expansions: Vec<usize>,
    cancelled_expansions: usize,
}

fn contract() -> Contract {
    serde_json::from_str(include_str!(
        "../../../../../fixtures/behavior/resumable-grid-path-v1.json"
    ))
    .unwrap()
}

#[test]
fn grid_slices_keep_the_same_detour_cost_ties_and_expansion_history() {
    let Contract { input, expected } = contract();
    let (scene, world) = route_scene();
    let agent = test_agent();
    let options = PathOptions::default();
    let generation = input.geometry_generation;
    for goal in [input.ramp, input.symmetric, input.island, input.outside] {
        let sync = find_path(&scene, Some(&world), &agent, input.start, goal, &options);
        if goal == input.island {
            assert_eq!(sync, PathQuery::NoPath);
        } else if goal == input.outside {
            assert_eq!(sync, PathQuery::Unknown);
        } else {
            let PathQuery::Found(path) = &sync else {
                panic!("no detour to {goal:?}")
            };
            assert!(path.len() >= expected.minimum_detour_points);
            assert_eq!(path.first(), Some(&input.start));
            assert!(distance_3d(*path.last().unwrap(), goal) <= options.goal_tolerance);
        }
        let mut baseline = GridSearch::new(agent, input.start, goal, options, generation);
        assert_eq!(
            baseline.advance(&scene, Some(&world), generation, options.max_visited),
            GridProgress::Complete(sync.clone())
        );
        for slices in &input.slices {
            let mut query = GridSearch::new(agent, input.start, goal, options, generation);
            let mut charges = Vec::new();
            for &quota in slices
                .iter()
                .cycle()
                .take((options.max_visited + 1) * slices.len())
            {
                let before = query.expanded();
                let result = query.advance(&scene, Some(&world), generation, quota);
                let delta = query.expanded() - before;
                charges.push(delta);
                assert!(delta <= quota);
                if result == GridProgress::Paused {
                    assert_eq!(delta, quota);
                    continue;
                }
                assert_eq!(result, GridProgress::Complete(sync.clone()), "{charges:?}");
                break;
            }
            assert_eq!(query.expanded(), baseline.expanded(), "{charges:?}");
            assert_eq!(query.peak_frontier(), baseline.peak_frontier());
            assert_eq!(
                query.advance(&scene, Some(&world), generation, 1),
                GridProgress::Closed
            );
        }
    }
}

#[test]
fn grid_total_limit_is_terminal_but_a_zero_slice_is_not() {
    let Contract { input, expected } = contract();
    let (scene, world) = route_scene();
    let generation = input.geometry_generation;
    let options = PathOptions {
        max_visited: input.total_limit,
        ..PathOptions::default()
    };
    let mut query = GridSearch::new(test_agent(), input.start, input.ramp, options, generation);
    let mut history = Vec::new();
    for quota in [0, 1, 0, 1] {
        assert_eq!(
            query.advance(&scene, Some(&world), generation, quota),
            GridProgress::Paused
        );
        history.push(query.expanded());
    }
    assert_eq!(
        query.advance(&scene, Some(&world), generation, usize::MAX),
        GridProgress::Complete(PathQuery::BudgetExhausted)
    );
    history.push(query.expanded());
    assert_eq!(history, expected.early_expansions);
    assert_eq!(
        query.advance(&scene, Some(&world), generation, 1),
        GridProgress::Closed
    );
    assert_eq!(
        find_path(
            &scene,
            Some(&world),
            &test_agent(),
            input.start,
            input.ramp,
            &PathOptions {
                max_visited: 0,
                ..options
            }
        ),
        PathQuery::Unknown
    );
}

#[test]
fn last_grid_expansion_distinguishes_unvisited_neighbors_from_an_exhausted_component() {
    let Contract { input, expected } = contract();
    let (scene, world) = route_scene();
    let agent = test_agent();
    let generation = input.geometry_generation;
    let options = PathOptions {
        max_grid_radius: input.boundary_radius,
        ..PathOptions::default()
    };
    // The ramp lies outside this grid. The first point still has neighbors.
    let mut full = GridSearch::new(agent, input.start, input.ramp, options, generation);
    assert_eq!(
        full.advance(&scene, Some(&world), generation, options.max_visited),
        GridProgress::Complete(PathQuery::NoPath)
    );
    assert!(full.expanded() > expected.first_expansion);
    for (limit, result) in [
        (expected.first_expansion, PathQuery::BudgetExhausted),
        (full.expanded() - 1, PathQuery::BudgetExhausted),
        (full.expanded(), PathQuery::NoPath),
    ] {
        let bounded = PathOptions {
            max_visited: limit,
            ..options
        };
        assert_eq!(
            find_path(
                &scene,
                Some(&world),
                &agent,
                input.start,
                input.ramp,
                &bounded
            ),
            result
        );
        let mut sliced = GridSearch::new(agent, input.start, input.ramp, bounded, generation);
        for _ in 1..limit {
            assert_eq!(
                sliced.advance(&scene, Some(&world), generation, 1),
                GridProgress::Paused
            );
        }
        assert_eq!(
            sliced.advance(&scene, Some(&world), generation, 1),
            GridProgress::Complete(result)
        );
        assert_eq!(sliced.expanded(), limit);
    }
}

#[test]
fn cancelled_and_stale_grid_frontiers_cannot_publish_a_route() {
    let Contract { input, expected } = contract();
    let (scene, world) = route_scene();
    let generation = input.geometry_generation;
    for cancel in [true, false] {
        let mut query = GridSearch::new(
            test_agent(),
            input.start,
            input.ramp,
            PathOptions::default(),
            generation,
        );
        assert_eq!(
            query.advance(&scene, Some(&world), generation, 1),
            GridProgress::Paused
        );
        if cancel {
            query.cancel();
        } else {
            assert_eq!(
                query.advance(&scene, Some(&world), generation + 1, 0),
                GridProgress::Closed
            );
        }
        assert_eq!(
            query.advance(&scene, Some(&world), generation, usize::MAX),
            GridProgress::Closed
        );
        assert_eq!(query.expanded(), expected.cancelled_expansions);
    }
}
