//! Resumable form of the same bounded grid search used by find_path.
use super::*;

#[derive(Debug, PartialEq)]
pub enum GridProgress {
    /// The caller can continue next tick without revisiting the start.
    Paused,
    /// Delivered once. The search releases its frontier before returning.
    Complete(PathQuery),
    /// Cancelled, geometry replaced or already consumed.
    Closed,
}

/// Retains no references to room data. The caller must advance the geometry
/// generation whenever the collision scene or applicable contacts change.
#[derive(Debug)]
pub struct GridSearch {
    agent: NavAgent,
    start: Vec3,
    goal: Vec3,
    options: PathOptions,
    generation: u64,
    frontier: BinaryHeap<Reverse<QueueEntry>>,
    visits: HashMap<Address, Visit>,
    visited_count: usize,
    peak_frontier: usize,
    closed: bool,
}

impl GridSearch {
    pub fn new(
        agent: NavAgent,
        start: Vec3,
        goal: Vec3,
        options: PathOptions,
        generation: u64,
    ) -> Self {
        Self {
            agent,
            start,
            goal,
            options,
            generation,
            frontier: BinaryHeap::new(),
            visits: HashMap::new(),
            visited_count: 0,
            peak_frontier: 0,
            closed: false,
        }
    }

    /// Number of distinct nodes expanded across all slices.
    pub fn expanded(&self) -> usize {
        self.visited_count
    }

    pub fn peak_frontier(&self) -> usize {
        self.peak_frontier
    }

    pub fn cancel(&mut self) {
        self.closed = true;
        self.frontier = BinaryHeap::new();
        self.visits = HashMap::new();
    }

    /// Charge only newly settled nodes. A zero quota defers even the initial
    /// endpoint probes. Cancellation takes precedence over that deferral.
    pub fn advance(
        &mut self,
        scene: &CollisionScene,
        contacts: Option<&ContactWorld>,
        generation: u64,
        quota: usize,
    ) -> GridProgress {
        if self.closed || generation != self.generation {
            self.cancel();
            return GridProgress::Closed;
        }
        if quota == 0 {
            return GridProgress::Paused;
        }
        let result = if self.frontier.is_empty() {
            self.initialize(scene, contacts)
        } else {
            None
        };
        match result.or_else(|| self.expand(scene, contacts, quota)) {
            Some(outcome) => {
                self.cancel();
                GridProgress::Complete(outcome)
            }
            None => GridProgress::Paused,
        }
    }

    fn initialize(
        &mut self,
        scene: &CollisionScene,
        contacts: Option<&ContactWorld>,
    ) -> Option<PathQuery> {
        let (start, goal) = (self.start, self.goal);
        let (agent, options) = (&self.agent, &self.options);
        if !agent.is_valid()
            || !options.is_valid()
            || !start.into_iter().chain(goal).all(f64::is_finite)
        {
            return Some(PathQuery::Unknown);
        }
        let start_point = match snap_endpoint(scene, agent, start) {
            GroundQuery::Walkable(hit) => [start[0], hit.y, start[2]],
            GroundQuery::Unwalkable(_) | GroundQuery::NoSurface => return Some(PathQuery::NoPath),
            GroundQuery::Unknown => return Some(PathQuery::Unknown),
            GroundQuery::Error(err) => return Some(PathQuery::Error(err)),
        };
        let goal_point = match snap_endpoint(scene, agent, goal) {
            GroundQuery::Walkable(hit) => [goal[0], hit.y, goal[2]],
            GroundQuery::Unwalkable(_) | GroundQuery::NoSurface => return Some(PathQuery::NoPath),
            GroundQuery::Unknown => return Some(PathQuery::Unknown),
            GroundQuery::Error(err) => return Some(PathQuery::Error(err)),
        };
        match capsule_clearance(scene, contacts, agent, start_point, start_point) {
            ClearanceQuery::Clear => {}
            ClearanceQuery::Blocked => return Some(PathQuery::NoPath),
            ClearanceQuery::Unknown => return Some(PathQuery::Unknown),
            ClearanceQuery::Error(err) => return Some(PathQuery::Error(err)),
        }
        match capsule_clearance(scene, contacts, agent, goal_point, goal_point) {
            ClearanceQuery::Clear => {}
            ClearanceQuery::Blocked => return Some(PathQuery::NoPath),
            ClearanceQuery::Unknown => return Some(PathQuery::Unknown),
            ClearanceQuery::Error(err) => return Some(PathQuery::Error(err)),
        }
        let vertical_limit = agent.step_up + agent.step_down + 0.25;
        let vertical_bucket = agent.edge_step();
        if planar_distance(start_point, goal_point) <= options.goal_tolerance
            && (start_point[1] - goal_point[1]).abs() <= vertical_limit
        {
            return Some(PathQuery::Found(vec![start_point]));
        }
        let direct_limit = options.grid_step * 16.0;
        if planar_distance(start_point, goal_point) <= direct_limit {
            match walk_edge(
                scene,
                contacts,
                agent,
                start_point,
                goal_point[0],
                goal_point[2],
            ) {
                EdgeQuery::Walkable(landed) => {
                    if (landed[1] - goal_point[1]).abs() <= vertical_limit {
                        return Some(PathQuery::Found(vec![start_point, landed]));
                    }
                }
                EdgeQuery::Blocked => {}
                EdgeQuery::Unknown => return Some(PathQuery::Unknown),
                EdgeQuery::Error(err) => return Some(PathQuery::Error(err)),
            }
        }

        let origin = address(0, 0, start_point[1], vertical_bucket);
        self.frontier = BinaryHeap::from([Reverse(QueueEntry {
            score: distance_3d(start_point, goal_point),
            cost: 0.0,
            address: origin,
        })]);
        self.visits = HashMap::from([(
            origin,
            Visit {
                point: start_point,
                cost: 0.0,
                parent: None,
                visited: false,
            },
        )]);
        self.peak_frontier = 1;

        self.start = start_point;
        self.goal = goal_point;
        None
    }

    fn expand(
        &mut self,
        scene: &CollisionScene,
        contacts: Option<&ContactWorld>,
        quota: usize,
    ) -> Option<PathQuery> {
        let (start_point, goal_point) = (self.start, self.goal);
        let (agent, options) = (&self.agent, &self.options);
        let vertical_limit = agent.step_up + agent.step_down + 0.25;
        let vertical_bucket = agent.edge_step();
        let stop = self.visited_count.saturating_add(quota);
        let (frontier, visits) = (&mut self.frontier, &mut self.visits);
        while let Some(Reverse(entry)) = frontier.pop() {
            let point = {
                let visit = visits
                    .get_mut(&entry.address)
                    .expect("queued navigation address");
                if visit.visited || visit.cost != entry.cost {
                    continue;
                }
                visit.visited = true;
                visit.point
            };
            self.visited_count += 1;

            let planar_left = planar_distance(point, goal_point);
            if planar_left <= options.goal_tolerance.max(options.grid_step * 1.5)
                && (point[1] - goal_point[1]).abs() <= vertical_limit * 2.0
            {
                if planar_left <= 1e-4 && (point[1] - goal_point[1]).abs() <= vertical_limit {
                    let raw = reconstruct_path(visits, entry.address, None);
                    return Some(PathQuery::Found(smooth_path(
                        scene, contacts, agent, options, &raw,
                    )));
                }
                if let EdgeQuery::Walkable(landed) =
                    walk_edge(scene, contacts, agent, point, goal_point[0], goal_point[2])
                {
                    if (landed[1] - goal_point[1]).abs() <= vertical_limit {
                        let tail = (planar_distance(point, landed) > 1e-3).then_some(landed);
                        let raw = reconstruct_path(visits, entry.address, tail);
                        return Some(PathQuery::Found(smooth_path(
                            scene, contacts, agent, options, &raw,
                        )));
                    }
                }
                if planar_left <= options.goal_tolerance
                    && (point[1] - goal_point[1]).abs() <= vertical_limit
                {
                    let raw = reconstruct_path(visits, entry.address, None);
                    return Some(PathQuery::Found(smooth_path(
                        scene, contacts, agent, options, &raw,
                    )));
                }
            }

            for (dx, dz) in DIRECTIONS {
                let (nx, nz) = (entry.address.0 + dx, entry.address.1 + dz);
                if nx.abs() > options.max_grid_radius || nz.abs() > options.max_grid_radius {
                    continue;
                }
                let est_bucket = address(nx, nz, point[1], vertical_bucket).2;
                if (-1..=1).any(|db| {
                    visits
                        .get(&(nx, nz, est_bucket + db))
                        .is_some_and(|old| old.visited)
                }) {
                    continue;
                }
                let target_x = start_point[0] + f64::from(nx) * options.grid_step;
                let target_z = start_point[2] + f64::from(nz) * options.grid_step;
                let EdgeQuery::Walkable(neighbor) =
                    walk_edge(scene, contacts, agent, point, target_x, target_z)
                else {
                    continue;
                };
                let step_cost = distance_3d(point, neighbor);
                if step_cost <= 1e-6 {
                    continue;
                }
                let cost = entry.cost + step_cost;
                let next = address(nx, nz, neighbor[1], vertical_bucket);
                if visits
                    .get(&next)
                    .is_some_and(|old| old.visited || cost >= old.cost)
                {
                    continue;
                }
                visits.insert(
                    next,
                    Visit {
                        point: neighbor,
                        cost,
                        parent: Some(entry.address),
                        visited: false,
                    },
                );
                frontier.push(Reverse(QueueEntry {
                    score: cost + distance_3d(neighbor, goal_point),
                    cost,
                    address: next,
                }));
            }
            self.peak_frontier = self.peak_frontier.max(frontier.len());
            // Finish expanding the charged node before classifying the boundary.
            // The heap may contain stale costs. Each address is settled once.
            if self.visited_count == visits.len() {
                return Some(PathQuery::NoPath);
            }
            if self.visited_count >= options.max_visited {
                return Some(PathQuery::BudgetExhausted);
            }
            if self.visited_count == stop {
                return None;
            }
        }

        Some(PathQuery::NoPath)
    }
}
