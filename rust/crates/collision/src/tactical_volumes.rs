//! CASC `0x12` AI tactical volume navigation graph (`data/navigation/<XXXX>.json.gz`).

use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
    io,
};

use serde::Deserialize;

use crate::static_ray::Vec3;

#[derive(Clone, Debug, Deserialize)]
struct RawTacticalFile {
    map: String,
    #[serde(default)]
    path_data_crc: u64,
    #[serde(default)]
    main_island_ids: Vec<i32>,
    volumes: Vec<TacticalVolume>,
}

/// A directed visibility edge between tactical volumes from supplemental `0x0B5` path data.
///
/// Mirrors OpenWatch Team (2026), `internal/game/nav/tactical.go`, `Seen`
/// (`LicenseRef-OpenWatch-Snapshot-1.0`).
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct VisibilityEdge {
    pub index: usize,
    pub factor: f32,
}

impl VisibilityEdge {
    pub const fn new(index: usize, factor: f32) -> Self {
        Self { index, factor }
    }
}

/// Supplemental `0x0B5` tactical visibility payload joined by `src_path_data_crc`.
///
/// Each entry in `volumes` corresponds by index to a volume in the map's `0x12`
/// tactical volume block. Raw STU class/field hashes remain in `orpheus-assets`.
#[derive(Clone, Debug, PartialEq)]
pub struct TacticalVisibilityData {
    pub src_path_data_crc: u64,
    pub volumes: Vec<Vec<VisibilityEdge>>,
}

/// Parameters for scoring a candidate position against joined tactical visibility.
///
/// Mirrors OpenWatch Team (2026), `internal/game/script/nodes/tacticalvis.go`,
/// `tacticalGoal` (`LicenseRef-OpenWatch-Snapshot-1.0`).
#[derive(Clone, Debug, PartialEq)]
pub struct TacticalVisibilityGoal {
    pub sources: Vec<usize>,
    pub min_visibility: f64,
    pub adjust_per_volume: f64,
    pub min_preference: f64,
    pub max_preference: f64,
    pub prefer_visible: bool,
    pub fail_non_main_island: bool,
    pub reject_unpreferred: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TacticalVolume {
    pub origin: [i32; 3],
    pub size: [i32; 3],
    pub floor: [f64; 3],
    pub neighbours: Vec<usize>,
    pub walkable: [u32; 4],
    #[serde(default)]
    pub island: i32,
}

impl TacticalVolume {
    fn contains_xz(&self, x: f64, z: f64) -> bool {
        let ox = f64::from(self.origin[0]);
        let oz = f64::from(self.origin[2]);
        let sx = f64::from(self.size[0].max(0));
        let sz = f64::from(self.size[2].max(0));
        x >= ox && x <= ox + sx && z >= oz && z <= oz + sz
    }

    fn contains_point(&self, [x, y, z]: Vec3) -> bool {
        let oy = f64::from(self.origin[1]);
        let sy = f64::from(self.size[1].max(0));
        self.contains_xz(x, z) && y >= oy - 0.5 && y <= oy + sy + 1.5
    }

    fn is_walkable(&self) -> bool {
        self.walkable.iter().any(|&word| word != 0)
    }
}

/// Directed/undirected navigation graph loaded from CASC map chunk `0x12` document 1,
/// optionally enriched with `0x0B5` supplemental visibility edges and `m_mainIslandIDs`.
#[derive(Clone, Debug)]
pub struct TacticalVolumeGraph {
    pub map: String,
    path_data_crc: u64,
    main_island_ids: Vec<i32>,
    volumes: Vec<TacticalVolume>,
    visibility: Option<Vec<Vec<VisibilityEdge>>>,
}

impl TacticalVolumeGraph {
    pub fn from_json_bytes(bytes: &[u8]) -> io::Result<Self> {
        let raw: RawTacticalFile = serde_json::from_slice(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(Self {
            map: raw.map,
            path_data_crc: raw.path_data_crc,
            main_island_ids: raw.main_island_ids,
            volumes: raw.volumes,
            visibility: None,
        })
    }

    pub fn volumes(&self) -> &[TacticalVolume] {
        &self.volumes
    }

    pub fn path_data_crc(&self) -> u64 {
        self.path_data_crc
    }

    pub fn main_island_ids(&self) -> &[i32] {
        &self.main_island_ids
    }

    /// Reports whether `island` is listed in the map's authored main islands (`m_mainIslandIDs`).
    pub fn is_main_island(&self, island: i32) -> bool {
        self.main_island_ids.contains(&island)
    }

    /// Reports whether `volume_id` belongs to one of the map's authored main islands.
    pub fn is_main_island_volume(&self, volume_id: usize) -> bool {
        self.volumes
            .get(volume_id)
            .is_some_and(|volume| self.is_main_island(volume.island))
    }

    /// Reports whether `point` resolves to a walkable tactical volume on an authored main island.
    pub fn is_on_main_island(&self, point: Vec3) -> bool {
        self.volume_at(point)
            .is_some_and(|id| self.is_main_island_volume(id))
    }

    /// Reports whether supplemental `0x0B5` visibility edges have been joined to this graph.
    pub fn has_visibility(&self) -> bool {
        self.visibility.is_some()
    }

    /// Join supplemental `0x0B5` tactical visibility edges when `src_path_data_crc` matches
    /// the map's non-zero path data CRC and the entry count matches `self.volumes.len()`.
    ///
    /// Adapted from OpenWatch Team (2026), `internal/game/nav/tactical.go`, `JoinVisibility`
    /// (`LicenseRef-OpenWatch-Snapshot-1.0`).
    pub fn join_visibility(&mut self, supplemental: &TacticalVisibilityData) -> bool {
        if self.path_data_crc == 0
            || supplemental.src_path_data_crc != self.path_data_crc
            || supplemental.volumes.len() != self.volumes.len()
        {
            return false;
        }
        let volume_count = self.volumes.len();
        let joined = supplemental
            .volumes
            .iter()
            .map(|edges| {
                let mut sorted: Vec<VisibilityEdge> = edges
                    .iter()
                    .copied()
                    .filter(|edge| edge.index < volume_count && edge.factor.is_finite())
                    .collect();
                sorted.sort_by_key(|edge| edge.index);
                sorted
            })
            .collect();
        self.visibility = Some(joined);
        true
    }

    /// Visibility factor from volume `from` to volume `to`, or `None` when not listed or unjoined.
    pub fn visibility(&self, from: usize, to: usize) -> Option<f32> {
        let edges = self.visibility.as_ref()?.get(from)?;
        let idx = edges.binary_search_by_key(&to, |edge| edge.index).ok()?;
        Some(edges[idx].factor)
    }

    /// Score a candidate world position against joined `0x0B5` tactical visibility and
    /// optional `m_mainIslandIDs` filtering. Returns `None` when unjoined, refused, or rejected.
    ///
    /// Adapted from OpenWatch Team (2026), `internal/game/script/nodes/tacticalvis.go`,
    /// `tacticalGoal.score` (`LicenseRef-OpenWatch-Snapshot-1.0`).
    pub fn score_visibility_goal(&self, point: Vec3, goal: &TacticalVisibilityGoal) -> Option<f64> {
        if !point.into_iter().all(f64::is_finite) || !self.has_visibility() {
            return None;
        }
        let volume = self.volume_at(point);
        if goal.fail_non_main_island && !volume.is_some_and(|id| self.is_main_island_volume(id)) {
            return None;
        }
        let mut seen = 0usize;
        if let Some(target_id) = volume {
            for &source in &goal.sources {
                let factor = if source == target_id {
                    Some(1.0_f32)
                } else {
                    self.visibility(source, target_id)
                };
                if factor.is_some_and(|f| f64::from(f) >= goal.min_visibility) {
                    seen += 1;
                }
            }
        }
        let (start, end) = if goal.prefer_visible {
            (goal.min_preference, goal.max_preference)
        } else {
            (goal.max_preference, goal.min_preference)
        };
        let preference = if end < start {
            (start - goal.adjust_per_volume * seen as f64).max(end)
        } else {
            (start + goal.adjust_per_volume * seen as f64).min(end)
        };
        if goal.reject_unpreferred && preference <= goal.min_preference.min(goal.max_preference) {
            return None;
        }
        Some(preference)
    }

    /// Locate the best walkable tactical volume containing `point`, or the nearest
    /// walkable volume floor within horizontal and vertical tolerance.
    pub fn volume_at(&self, point: Vec3) -> Option<usize> {
        if !point.into_iter().all(f64::is_finite) {
            return None;
        }
        let containing = self
            .volumes
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_walkable() && v.contains_point(point))
            .min_by(|(_, a), (_, b)| dist_sq(a.floor, point).total_cmp(&dist_sq(b.floor, point)))
            .map(|(idx, _)| idx);
        if containing.is_some() {
            return containing;
        }
        self.volumes
            .iter()
            .enumerate()
            .filter(|(_, v)| v.is_walkable())
            .min_by(|(_, a), (_, b)| dist_sq(a.floor, point).total_cmp(&dist_sq(b.floor, point)))
            .filter(|(_, v)| dist_sq(v.floor, point) <= 16.0 * 16.0)
            .map(|(idx, _)| idx)
    }

    /// Plan a bounded A* path over the CASC `0x12` tactical volume graph.
    pub fn find_path(&self, start: Vec3, goal: Vec3, max_visited: usize) -> Option<Vec<Vec3>> {
        self.find_path_filtered(start, goal, max_visited, false)
    }

    /// Plan a bounded A* path over tactical volumes, optionally restricting traversal
    /// to volumes whose island appears in `m_mainIslandIDs`.
    pub fn find_path_filtered(
        &self,
        start: Vec3,
        goal: Vec3,
        max_visited: usize,
        require_main_island: bool,
    ) -> Option<Vec<Vec3>> {
        if max_visited == 0
            || !start.into_iter().all(f64::is_finite)
            || !goal.into_iter().all(f64::is_finite)
        {
            return None;
        }
        let start_idx = self.volume_at(start)?;
        let goal_idx = self.volume_at(goal)?;
        if require_main_island
            && (!self.is_main_island_volume(start_idx) || !self.is_main_island_volume(goal_idx))
        {
            return None;
        }
        if start_idx == goal_idx {
            return Some(vec![start, goal]);
        }

        let mut open = BinaryHeap::new();
        let mut g_score: HashMap<usize, f64> = HashMap::new();
        let mut came_from: HashMap<usize, usize> = HashMap::new();
        g_score.insert(start_idx, 0.0);
        open.push(OpenNode {
            index: start_idx,
            score: dist(self.volumes[start_idx].floor, self.volumes[goal_idx].floor),
            cost: 0.0,
        });

        let mut visited = 0usize;
        while let Some(current) = open.pop() {
            if current.index == goal_idx {
                let mut chain = vec![goal];
                let mut cursor = goal_idx;
                while let Some(&prev) = came_from.get(&cursor) {
                    if prev == start_idx {
                        break;
                    }
                    chain.push(self.volumes[prev].floor);
                    cursor = prev;
                }
                chain.push(start);
                chain.reverse();
                return Some(chain);
            }
            if g_score
                .get(&current.index)
                .is_some_and(|&best| current.cost > best + 1.0e-9)
            {
                continue;
            }
            visited += 1;
            if visited >= max_visited {
                return None;
            }
            let curr_floor = self.volumes[current.index].floor;
            for &next in &self.volumes[current.index].neighbours {
                if next >= self.volumes.len()
                    || !self.volumes[next].is_walkable()
                    || (require_main_island && !self.is_main_island_volume(next))
                {
                    continue;
                }
                let next_floor = self.volumes[next].floor;
                let tentative = current.cost + dist(curr_floor, next_floor);
                if g_score
                    .get(&next)
                    .is_some_and(|&best| tentative >= best - 1.0e-9)
                {
                    continue;
                }
                g_score.insert(next, tentative);
                came_from.insert(next, current.index);
                open.push(OpenNode {
                    index: next,
                    cost: tentative,
                    score: tentative + dist(next_floor, self.volumes[goal_idx].floor),
                });
            }
        }
        None
    }
}

fn dist_sq(a: Vec3, b: Vec3) -> f64 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

fn dist(a: Vec3, b: Vec3) -> f64 {
    dist_sq(a, b).sqrt()
}

#[derive(PartialEq)]
struct OpenNode {
    index: usize,
    score: f64,
    cost: f64,
}

impl Eq for OpenNode {}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| other.cost.total_cmp(&self.cost))
            .then_with(|| other.index.cmp(&self.index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_shortest_path_across_tactical_volume_neighbours() {
        let json = r#"{
            "map": "0x080000000000005B",
            "chunk": "0x0BC000120000005B",
            "volumes": [
                {"origin": [0, 0, 0], "size": [4, 2, 4], "floor": [2.0, 0.0, 2.0], "neighbours": [1], "walkable": [1, 0, 0, 0]},
                {"origin": [4, 0, 0], "size": [4, 2, 4], "floor": [6.0, 0.0, 2.0], "neighbours": [0, 2], "walkable": [1, 0, 0, 0]},
                {"origin": [8, 0, 0], "size": [4, 2, 4], "floor": [10.0, 0.0, 2.0], "neighbours": [1], "walkable": [1, 0, 0, 0]}
            ]
        }"#;
        let graph = TacticalVolumeGraph::from_json_bytes(json.as_bytes()).unwrap();
        let path = graph
            .find_path([1.0, 0.0, 2.0], [11.0, 0.0, 2.0], 64)
            .unwrap();
        assert_eq!(path.len(), 3);
        assert_eq!(path[0], [1.0, 0.0, 2.0]);
        assert_eq!(path[1], [6.0, 0.0, 2.0]);
        assert_eq!(path[2], [11.0, 0.0, 2.0]);
    }

    fn island_fixture_graph() -> TacticalVolumeGraph {
        let json = r#"{
            "map": "0x080000000000079F",
            "chunk": "0x0BC000120000079F",
            "path_data_crc": 305419896,
            "main_island_ids": [0],
            "volumes": [
                {"origin": [0, 0, 0], "size": [4, 2, 4], "floor": [2.0, 0.0, 2.0], "neighbours": [1, 2], "walkable": [1, 0, 0, 0], "island": 0},
                {"origin": [4, 0, 0], "size": [4, 2, 4], "floor": [6.0, 0.0, 2.0], "neighbours": [0, 3], "walkable": [1, 0, 0, 0], "island": 2},
                {"origin": [4, 0, 8], "size": [4, 2, 4], "floor": [6.0, 0.0, 10.0], "neighbours": [0, 3], "walkable": [1, 0, 0, 0], "island": 0},
                {"origin": [8, 0, 0], "size": [4, 2, 4], "floor": [10.0, 0.0, 2.0], "neighbours": [1, 2], "walkable": [1, 0, 0, 0], "island": 0}
            ]
        }"#;
        TacticalVolumeGraph::from_json_bytes(json.as_bytes()).unwrap()
    }

    #[test]
    fn join_visibility_validates_crc_and_volume_count_and_sorts_edges() {
        let mut graph = island_fixture_graph();
        assert!(!graph.has_visibility());
        assert_eq!(graph.visibility(0, 3), None);

        // Wrong CRC is rejected.
        let bad_crc = TacticalVisibilityData {
            src_path_data_crc: 999,
            volumes: vec![vec![], vec![], vec![], vec![]],
        };
        assert!(!graph.join_visibility(&bad_crc));
        assert!(!graph.has_visibility());

        // Mismatched volume count is rejected.
        let bad_len = TacticalVisibilityData {
            src_path_data_crc: 305419896,
            volumes: vec![vec![], vec![]],
        };
        assert!(!graph.join_visibility(&bad_len));
        assert!(!graph.has_visibility());

        // Unsorted edges with an out-of-bounds index and NaN factor are sanitized and sorted.
        let valid = TacticalVisibilityData {
            src_path_data_crc: 305419896,
            volumes: vec![
                vec![
                    VisibilityEdge::new(3, 0.8),
                    VisibilityEdge::new(99, 1.0),
                    VisibilityEdge::new(2, f32::NAN),
                    VisibilityEdge::new(1, 0.4),
                ],
                vec![VisibilityEdge::new(0, 0.5)],
                vec![],
                vec![VisibilityEdge::new(0, 0.9)],
            ],
        };
        assert!(graph.join_visibility(&valid));
        assert!(graph.has_visibility());
        assert_eq!(graph.visibility(0, 1), Some(0.4));
        assert_eq!(graph.visibility(0, 2), None);
        assert_eq!(graph.visibility(0, 3), Some(0.8));
        assert_eq!(graph.visibility(0, 99), None);
        assert_eq!(graph.visibility(3, 0), Some(0.9));
        assert_eq!(graph.visibility(2, 0), None);
    }

    #[test]
    fn main_island_filter_reroutes_and_rejects_off_island_endpoints() {
        let graph = island_fixture_graph();
        assert!(graph.is_on_main_island([2.0, 0.0, 2.0]));
        assert!(!graph.is_on_main_island([6.0, 0.0, 2.0]));
        assert!(graph.is_on_main_island([6.0, 0.0, 10.0]));

        // Unfiltered path takes the shorter off-island bridge (volume 1).
        let unfiltered = graph
            .find_path_filtered([2.0, 0.0, 2.0], [10.0, 0.0, 2.0], 64, false)
            .unwrap();
        assert_eq!(unfiltered[1], [6.0, 0.0, 2.0]);

        // Main-island filtered path detours through volume 2 (island 0).
        let filtered = graph
            .find_path_filtered([2.0, 0.0, 2.0], [10.0, 0.0, 2.0], 64, true)
            .unwrap();
        assert_eq!(filtered[1], [6.0, 0.0, 10.0]);

        // Endpoints off the main island are rejected when filtering is enabled.
        assert!(
            graph
                .find_path_filtered([2.0, 0.0, 2.0], [6.0, 0.0, 2.0], 64, true)
                .is_none()
        );
        assert!(
            graph
                .find_path_filtered([6.0, 0.0, 2.0], [10.0, 0.0, 2.0], 64, true)
                .is_none()
        );
    }

    #[test]
    fn score_visibility_goal_respects_main_island_self_visibility_and_rejection() {
        let mut graph = island_fixture_graph();
        let goal = TacticalVisibilityGoal {
            sources: vec![0],
            min_visibility: 0.5,
            adjust_per_volume: 2.0,
            min_preference: 0.0,
            max_preference: 10.0,
            prefer_visible: true,
            fail_non_main_island: true,
            reject_unpreferred: true,
        };

        // Unjoined visibility returns None.
        assert_eq!(graph.score_visibility_goal([10.0, 0.0, 2.0], &goal), None);

        let vis = TacticalVisibilityData {
            src_path_data_crc: 305419896,
            volumes: vec![
                vec![
                    VisibilityEdge::new(1, 0.9),
                    VisibilityEdge::new(2, 0.2),
                    VisibilityEdge::new(3, 0.8),
                ],
                vec![],
                vec![],
                vec![],
            ],
        };
        assert!(graph.join_visibility(&vis));

        // Volume 3 is on main island and sees source 0 above min_visibility (0.8 >= 0.5).
        assert_eq!(
            graph.score_visibility_goal([10.0, 0.0, 2.0], &goal),
            Some(2.0)
        );
        // Volume 0 is the source itself (self-visibility factor 1.0 >= 0.5).
        assert_eq!(
            graph.score_visibility_goal([2.0, 0.0, 2.0], &goal),
            Some(2.0)
        );
        // Volume 1 is off main island despite high visibility (0.9).
        assert_eq!(graph.score_visibility_goal([6.0, 0.0, 2.0], &goal), None);
        // Volume 2 is on main island but below min_visibility (0.2 < 0.5) -> rejected at min pref 0.0.
        assert_eq!(graph.score_visibility_goal([6.0, 0.0, 10.0], &goal), None);
    }
}
