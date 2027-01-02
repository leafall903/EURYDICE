//! Data-driven PvE encounter director runtime (`STUECAIEncounterInstanceData`).
//!
//! Adapted in design from OpenWatch snapshot `internal/game/match/encounter.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`), rewritten as pure-Rust data/state
//! machines with zero hardcoded GUIDs, wave tables, or display-name branches.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value as Json;

/// STU class names recognized by the encounter director runtime.
pub const AI_ENCOUNTER_CLASS: &str = "STUStatescriptStateAIEncounter";
pub const AI_REQUEST_FIGHT_CLASS: &str = "STUStatescriptStateAIRequestAndStartFight";
pub const AI_FIGHT_CLASS: &str = "STUStatescriptStateAIFight";
pub const AI_SMART_OBJECT_LOCS_CLASS: &str = "STUStatescriptStateAISpawnSmartObjectLocs";
pub const ENCOUNTER_INSTANCE_CLASS: &str = "STUECAIEncounterInstanceData";

pub const BLACK_DOORS_CONSTRAINT: &str = "STUAIFightConstraint_BlackDoors";
pub const GAME_RULE_SET_CONSTRAINT: &str = "STUAIFightConstraint_GameRuleSet";
pub const DIFFICULTY_CONSTRAINT: &str = "STUAIFightConstraint_Difficulty";
pub const SMART_OBJECTS_CONSTRAINT: &str = "STUAIFightConstraint_SmartObjects";
pub const BONUS_OBJECTS_CONSTRAINT: &str = "STUAIFightConstraint_BonusSmartObjects";

/// Encounter script instance variable indices consumed by authored fight graphs.
pub const FIGHT_UNITS_VAR: u32 = 12970;
pub const ENCOUNTER_UNITS_VAR: u32 = 12969;

/// Ordered PvE difficulty band derived from authored difficulty identifier GUIDs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum DifficultyBand {
    #[default]
    Normal = 0,
    Hard = 1,
    Expert = 2,
    Legendary = 3,
}

impl DifficultyBand {
    /// Resolve a difficulty identifier GUID against an authored 4-element table
    /// `[Normal, Hard, Expert, Legendary]`.
    pub fn from_identifier(identifier: u64, identifiers: &[u64; 4]) -> Option<Self> {
        let index = identifiers.iter().position(|&id| id == identifier)?;
        match index {
            0 => Some(Self::Normal),
            1 => Some(Self::Hard),
            2 => Some(Self::Expert),
            3 => Some(Self::Legendary),
            _ => None,
        }
    }

    pub const fn as_index(self) -> usize {
        self as usize
    }

    pub const fn ai_skill(self) -> u8 {
        match self {
            Self::Normal => 1,
            Self::Hard => 2,
            Self::Expert | Self::Legendary => 3,
        }
    }
}

/// Unique key for a single activation of a StateScript state node.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct DirectorActivation {
    pub instance: u16,
    pub state: u16,
    pub counter: u32,
}

/// Axis-aligned bounding box used for encounter trigger and fight areas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TriggerBox {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl TriggerBox {
    pub const fn from_center_extents(center: [f64; 3], half_extents: [f64; 3]) -> Self {
        Self {
            min: [
                center[0] - half_extents[0],
                center[1] - half_extents[1],
                center[2] - half_extents[2],
            ],
            max: [
                center[0] + half_extents[0],
                center[1] + half_extents[1],
                center[2] + half_extents[2],
            ],
        }
    }

    pub fn contains(&self, point: [f64; 3]) -> bool {
        (point[0] >= self.min[0] && point[0] <= self.max[0])
            && (point[1] >= self.min[1] && point[1] <= self.max[1])
            && (point[2] >= self.min[2] && point[2] <= self.max[2])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequiredBlackDoor {
    pub performance_id: u64,
    pub count: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SmartObjectRequirement {
    pub tag: u64,
    pub count: usize,
    pub script_array_var: u32,
    pub furthest_instead_of_random: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BonusSmartObjectRequirement {
    pub tag: u64,
    pub count: usize,
    pub script_array_var: u32,
    pub min_players: usize,
    pub max_players: usize,
    pub chance: f64,
    pub min_difficulty: Option<DifficultyBand>,
    pub max_difficulty: Option<DifficultyBand>,
    pub required_ruleset_ids: Vec<u64>,
}

/// Authored fight constraint from `STUAIEncounterFight.m_constraints`.
#[derive(Clone, Debug, PartialEq)]
pub enum FightConstraint {
    BlackDoors {
        subset_refs: Vec<String>,
        required_doors: Vec<RequiredBlackDoor>,
        default_activate_entire_subset: bool,
        suppressed: bool,
    },
    GameRuleSet {
        required_ruleset_ids: Vec<u64>,
        suppressed: bool,
    },
    Difficulty {
        min_difficulty: Option<DifficultyBand>,
        max_difficulty: Option<DifficultyBand>,
        suppressed: bool,
    },
    SmartObjects {
        required: Vec<SmartObjectRequirement>,
        suppressed: bool,
    },
    BonusSmartObjects {
        bonus: Vec<BonusSmartObjectRequirement>,
        suppressed: bool,
    },
    Unsupported(String),
}

impl FightConstraint {
    pub const fn is_supported(&self) -> bool {
        !matches!(self, Self::Unsupported(_))
    }
}

/// Authored fight definition from `STUECAIEncounterInstanceData.m_fights`.
#[derive(Clone, Debug, PartialEq)]
pub struct EncounterFightSpec {
    pub id: u64,
    pub fight_type_id: u64,
    pub weight: f64,
    pub use_only_once: bool,
    pub debug_suppress: bool,
    pub script_graph: Option<u32>,
    pub constraints: Vec<FightConstraint>,
}

/// Authored director definition parsed from a map placeable's instance data.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectorSpec {
    pub index: usize,
    pub entity: u32,
    pub debug_suppress: bool,
    pub trigger_area: Vec<TriggerBox>,
    pub encounter_area: Vec<TriggerBox>,
    pub fights: Vec<EncounterFightSpec>,
}

/// Runtime context evaluated when selecting an encounter fight.
#[derive(Clone, Copy, Debug)]
pub struct DirectorEvalContext<'a> {
    pub difficulty: DifficultyBand,
    pub active_rulesets: &'a [u64],
    pub player_count: usize,
    pub living_player_positions: &'a [[f64; 3]],
}

/// A fight currently active under a director request state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActiveFight {
    pub request_key: DirectorActivation,
    pub fight_index: usize,
    pub fight_id: u64,
    pub script_graph: Option<u32>,
    pub fought: bool,
    pub finished: bool,
    pub units: Vec<u32>,
    pub black_door_jobs: Vec<u64>,
    pub black_door_subset_refs: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FightSelection {
    Started(ActiveFight),
    NoFightFound,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FightOutcome {
    Finished,
    AbortedByRequest,
}

/// Stateful encounter director runtime (`directorGraph` equivalent).
#[derive(Clone, Debug)]
pub struct DirectorGraph {
    spec: DirectorSpec,
    trigger_hit: BTreeSet<DirectorActivation>,
    used_fights: BTreeSet<usize>,
    active_fights: BTreeMap<DirectorActivation, ActiveFight>,
    done: bool,
}

impl DirectorGraph {
    /// Accept a director only if it is not debug-suppressed and every fight
    /// constraint class is supported by the runtime (matching OpenWatch `directorTaken`).
    pub fn from_spec(spec: DirectorSpec) -> Option<Self> {
        if spec.debug_suppress {
            return None;
        }
        let all_supported = spec
            .fights
            .iter()
            .flat_map(|fight| fight.constraints.iter())
            .all(FightConstraint::is_supported);
        if !all_supported {
            return None;
        }
        Some(Self {
            spec,
            trigger_hit: BTreeSet::new(),
            used_fights: BTreeSet::new(),
            active_fights: BTreeMap::new(),
            done: false,
        })
    }

    /// Parse a `STUECAIEncounterInstanceData` JSON object into a `DirectorGraph`
    /// using the caller's authored difficulty identifier table and resolved boxes.
    pub fn from_instance_data(
        index: usize,
        entity: u32,
        instance: &Json,
        trigger_area: Vec<TriggerBox>,
        encounter_area: Vec<TriggerBox>,
        difficulty_identifiers: &[u64; 4],
    ) -> Option<Self> {
        let debug_suppress = json_bool(instance.get("m_debugSuppress"));
        let fights = instance
            .get("m_fights")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .map(|raw| parse_fight_spec(raw, difficulty_identifiers))
            .collect();
        Self::from_spec(DirectorSpec {
            index,
            entity,
            debug_suppress,
            trigger_area,
            encounter_area,
            fights,
        })
    }

    pub const fn index(&self) -> usize {
        self.spec.index
    }

    pub const fn entity(&self) -> u32 {
        self.spec.entity
    }

    pub const fn is_done(&self) -> bool {
        self.done
    }

    pub fn used_fights(&self) -> &BTreeSet<usize> {
        &self.used_fights
    }

    pub fn active_fights(&self) -> &BTreeMap<DirectorActivation, ActiveFight> {
        &self.active_fights
    }

    pub fn active_fight_count(&self) -> usize {
        self.active_fights.len()
    }

    pub fn encounter_area(&self) -> &[TriggerBox] {
        &self.spec.encounter_area
    }

    /// Returns `true` once per activation when any living player enters `trigger_area`.
    pub fn check_trigger(
        &mut self,
        activation: DirectorActivation,
        living_players: &[[f64; 3]],
    ) -> bool {
        if self.trigger_hit.contains(&activation) || self.spec.trigger_area.is_empty() {
            return false;
        }
        let inside = living_players
            .iter()
            .any(|&pos| self.spec.trigger_area.iter().any(|b| b.contains(pos)));
        if inside {
            self.trigger_hit.insert(activation);
            true
        } else {
            false
        }
    }

    /// Mark an encounter state activation as ended; if it previously saw a player
    /// in the trigger area, the director is marked `done`.
    pub fn finish_encounter_activation(&mut self, activation: DirectorActivation) {
        if self.trigger_hit.remove(&activation) {
            self.done = true;
        }
    }

    /// Filter eligible fights of `fight_type_id`, draw one by `m_fightWeight`
    /// using `roll_0_1` in `[0.0, 1.0)`, and mark `m_useOnlyOnce` fights as spent.
    pub fn select_and_start_fight(
        &mut self,
        request_key: DirectorActivation,
        fight_type_id: u64,
        ctx: &DirectorEvalContext<'_>,
        roll_0_1: f64,
    ) -> FightSelection {
        let mut choices: Vec<(usize, f64)> = Vec::new();
        let mut total_weight = 0.0;
        for (idx, fight) in self.spec.fights.iter().enumerate() {
            if fight.fight_type_id != fight_type_id
                || fight.debug_suppress
                || self.used_fights.contains(&idx)
                || fight.weight <= 0.0
                || !fight.weight.is_finite()
            {
                continue;
            }
            if !fight_meets_constraints(fight, ctx) {
                continue;
            }
            choices.push((idx, fight.weight));
            total_weight += fight.weight;
        }
        if choices.is_empty() || total_weight <= 0.0 {
            return FightSelection::NoFightFound;
        }
        let clamped_roll = roll_0_1.clamp(0.0, 0.999_999_999_999);
        let mut draw = clamped_roll * total_weight;
        let mut picked_idx = choices[choices.len() - 1].0;
        for (idx, weight) in choices {
            draw -= weight;
            if draw < 0.0 {
                picked_idx = idx;
                break;
            }
        }
        let fight = &self.spec.fights[picked_idx];
        if fight.use_only_once {
            self.used_fights.insert(picked_idx);
        }
        let mut black_door_subset_refs = Vec::new();
        for constraint in &fight.constraints {
            if let FightConstraint::BlackDoors {
                subset_refs,
                default_activate_entire_subset: true,
                suppressed: false,
                ..
            } = constraint
            {
                black_door_subset_refs.extend(subset_refs.iter().cloned());
            }
        }
        let active = ActiveFight {
            request_key,
            fight_index: picked_idx,
            fight_id: fight.id,
            script_graph: fight.script_graph,
            fought: false,
            finished: false,
            units: Vec::new(),
            black_door_jobs: Vec::new(),
            black_door_subset_refs,
        };
        self.active_fights.insert(request_key, active.clone());
        FightSelection::Started(active)
    }

    /// Advance a fight request lifecycle matching OpenWatch `stepFight`.
    pub fn step_fight(
        &mut self,
        request_key: DirectorActivation,
        request_active: bool,
        ai_fight_state_active: bool,
        inst_stopped: bool,
    ) -> Option<FightOutcome> {
        let outcome = {
            let fight = self.active_fights.get_mut(&request_key)?;
            if fight.finished {
                if !request_active {
                    Some(FightOutcome::Finished)
                } else {
                    None
                }
            } else {
                fight.fought = fight.fought || ai_fight_state_active;
                if !request_active {
                    fight.finished = true;
                    Some(FightOutcome::AbortedByRequest)
                } else if (fight.fought && !ai_fight_state_active) || inst_stopped {
                    fight.finished = true;
                    Some(FightOutcome::Finished)
                } else {
                    None
                }
            }
        };
        if outcome.is_some() && !request_active {
            self.active_fights.remove(&request_key);
        }
        outcome
    }

    pub fn register_fight_units(&mut self, request_key: DirectorActivation, units: &[u32]) {
        if let Some(fight) = self.active_fights.get_mut(&request_key) {
            fight.units.extend_from_slice(units);
        }
    }

    pub fn prune_dead_units(&mut self, is_alive: impl Fn(u32) -> bool) {
        for fight in self.active_fights.values_mut() {
            fight.units.retain(|&unit| is_alive(unit));
        }
    }

    pub fn living_unit_count(&self) -> usize {
        self.active_fights.values().map(|f| f.units.len()).sum()
    }
}

fn fight_meets_constraints(fight: &EncounterFightSpec, ctx: &DirectorEvalContext<'_>) -> bool {
    for constraint in &fight.constraints {
        match constraint {
            FightConstraint::GameRuleSet {
                required_ruleset_ids,
                suppressed: false,
            } => {
                if !rulesets_satisfied(required_ruleset_ids, ctx.active_rulesets) {
                    return false;
                }
            }
            FightConstraint::Difficulty {
                min_difficulty,
                max_difficulty,
                suppressed: false,
            } => {
                if !difficulty_satisfied(*min_difficulty, *max_difficulty, ctx.difficulty) {
                    return false;
                }
            }
            FightConstraint::BlackDoors { .. }
            | FightConstraint::SmartObjects { .. }
            | FightConstraint::BonusSmartObjects { .. }
            | FightConstraint::GameRuleSet {
                suppressed: true, ..
            }
            | FightConstraint::Difficulty {
                suppressed: true, ..
            } => {}
            FightConstraint::Unsupported(_) => return false,
        }
    }
    true
}

pub(crate) fn rulesets_satisfied(required: &[u64], active: &[u64]) -> bool {
    required.iter().all(|id| active.contains(id))
}

pub(crate) fn difficulty_satisfied(
    min_difficulty: Option<DifficultyBand>,
    max_difficulty: Option<DifficultyBand>,
    actual: DifficultyBand,
) -> bool {
    if let Some(min_d) = min_difficulty {
        if actual < min_d {
            return false;
        }
    }
    if let Some(max_d) = max_difficulty {
        if actual > max_d {
            return false;
        }
    }
    true
}

fn parse_fight_spec(raw: &Json, difficulty_identifiers: &[u64; 4]) -> EncounterFightSpec {
    let id = json_guid(raw.get("m_fightID")).unwrap_or(0);
    let fight_type_id = json_guid(raw.get("m_fightTypeID")).unwrap_or(0);
    let weight = raw
        .get("m_fightWeight")
        .and_then(Json::as_f64)
        .unwrap_or(0.0);
    let use_only_once = json_bool(raw.get("m_useOnlyOnce"));
    let debug_suppress = json_bool(raw.get("m_debugSuppressThisFight"));
    let script_graph = raw
        .get("m_fightScript")
        .and_then(|s| s.get("m_graph"))
        .and_then(|v| json_guid(Some(v)))
        .map(|g| (g & 0xffff) as u32);
    let constraints = raw
        .get("m_constraints")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .map(|c| parse_constraint(c, difficulty_identifiers))
        .collect();
    EncounterFightSpec {
        id,
        fight_type_id,
        weight,
        use_only_once,
        debug_suppress,
        script_graph,
        constraints,
    }
}

fn parse_constraint(raw: &Json, difficulty_identifiers: &[u64; 4]) -> FightConstraint {
    let class = raw.get("$").and_then(Json::as_str).unwrap_or_default();
    let suppressed = json_bool(raw.get("m_debugSuppressThisConstraint"));
    match class {
        BLACK_DOORS_CONSTRAINT => {
            let subset_refs = raw
                .get("m_blackDoorSubset")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.get("Value").and_then(Json::as_str).map(str::to_owned))
                .collect();
            let required_doors = raw
                .get("m_requiredBlackDoors")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(|req| RequiredBlackDoor {
                    performance_id: json_guid(req.get("m_performance")).unwrap_or(0),
                    count: req.get("m_num").and_then(Json::as_u64).unwrap_or(0) as usize,
                })
                .collect();
            FightConstraint::BlackDoors {
                subset_refs,
                required_doors,
                default_activate_entire_subset: json_bool(raw.get("m_defaultActivateEntireSubset")),
                suppressed,
            }
        }
        GAME_RULE_SET_CONSTRAINT => {
            let inner = raw.get("m_gameRuleSetConstraint").unwrap_or(&Json::Null);
            FightConstraint::GameRuleSet {
                required_ruleset_ids: json_guid_list(inner.get("m_requiredRulesetIdentifiers")),
                suppressed,
            }
        }
        DIFFICULTY_CONSTRAINT => {
            let inner = raw.get("m_difficultyConstraint").unwrap_or(&Json::Null);
            let min_difficulty = json_guid(inner.get("m_atLeastDifficulty"))
                .and_then(|id| DifficultyBand::from_identifier(id, difficulty_identifiers));
            let max_difficulty = json_guid(inner.get("m_atMostDifficulty"))
                .and_then(|id| DifficultyBand::from_identifier(id, difficulty_identifiers));
            FightConstraint::Difficulty {
                min_difficulty,
                max_difficulty,
                suppressed,
            }
        }
        SMART_OBJECTS_CONSTRAINT => {
            let required = raw
                .get("m_requiredObjects")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(|req| SmartObjectRequirement {
                    tag: json_guid(req.get("m_tag")).unwrap_or(0),
                    count: req.get("m_num").and_then(Json::as_u64).unwrap_or(0) as usize,
                    script_array_var: json_guid(req.get("m_scriptArray"))
                        .map_or(0, |g| (g & 0xffff) as u32),
                    furthest_instead_of_random: json_bool(
                        req.get("m_furthestMatchInsteadOfRandom"),
                    ),
                })
                .collect();
            FightConstraint::SmartObjects {
                required,
                suppressed,
            }
        }
        BONUS_OBJECTS_CONSTRAINT => {
            let bonus = raw
                .get("m_bonusObjects")
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
                .map(|req| BonusSmartObjectRequirement {
                    tag: json_guid(req.get("m_tag")).unwrap_or(0),
                    count: req.get("m_num").and_then(Json::as_u64).unwrap_or(0) as usize,
                    script_array_var: json_guid(req.get("m_scriptArray"))
                        .map_or(0, |g| (g & 0xffff) as u32),
                    min_players: req
                        .get("m_minValidFightCardinality")
                        .and_then(Json::as_u64)
                        .unwrap_or(0) as usize,
                    max_players: req
                        .get("m_maxValidFightCardinality")
                        .and_then(Json::as_u64)
                        .unwrap_or(usize::MAX as u64) as usize,
                    chance: req
                        .get("m_chanceToAddBonus")
                        .and_then(Json::as_f64)
                        .unwrap_or(0.0),
                    min_difficulty: json_guid(req.get("m_atLeastDifficulty"))
                        .and_then(|id| DifficultyBand::from_identifier(id, difficulty_identifiers)),
                    max_difficulty: json_guid(req.get("m_atMostDifficulty"))
                        .and_then(|id| DifficultyBand::from_identifier(id, difficulty_identifiers)),
                    required_ruleset_ids: json_guid_list(req.get("m_requiredRulesetIdentifiers")),
                })
                .collect();
            FightConstraint::BonusSmartObjects { bonus, suppressed }
        }
        other => FightConstraint::Unsupported(other.to_owned()),
    }
}

fn json_bool(value: Option<&Json>) -> bool {
    match value {
        Some(Json::Bool(b)) => *b,
        Some(Json::Number(n)) => n.as_i64().is_some_and(|i| i != 0),
        _ => false,
    }
}

fn json_guid(value: Option<&Json>) -> Option<u64> {
    match value? {
        Json::Number(n) => n.as_u64(),
        Json::String(s) => orpheus_core::parse_guid(s),
        _ => None,
    }
}

fn json_guid_list(value: Option<&Json>) -> Vec<u64> {
    value
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| json_guid(Some(v)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DIFF_IDS: [u64; 4] = [0x101, 0x102, 0x103, 0x104];
    const RULE_STORY: u64 = 0x2001;
    const RULE_ALL_HEROES: u64 = 0x2002;
    const FIGHT_TYPE_MAIN: u64 = 0x3001;

    fn sample_director() -> DirectorGraph {
        let spec = DirectorSpec {
            index: 7,
            entity: 0x8000_0007,
            debug_suppress: false,
            trigger_area: vec![TriggerBox::from_center_extents(
                [10.0, 0.0, 0.0],
                [5.0, 3.0, 5.0],
            )],
            encounter_area: vec![TriggerBox::from_center_extents(
                [10.0, 0.0, 0.0],
                [20.0, 10.0, 20.0],
            )],
            fights: vec![
                EncounterFightSpec {
                    id: 100,
                    fight_type_id: FIGHT_TYPE_MAIN,
                    weight: 1.0,
                    use_only_once: true,
                    debug_suppress: false,
                    script_graph: Some(0x128a),
                    constraints: vec![FightConstraint::GameRuleSet {
                        required_ruleset_ids: vec![RULE_STORY],
                        suppressed: false,
                    }],
                },
                EncounterFightSpec {
                    id: 200,
                    fight_type_id: FIGHT_TYPE_MAIN,
                    weight: 3.0,
                    use_only_once: false,
                    debug_suppress: false,
                    script_graph: Some(0x128a),
                    constraints: vec![FightConstraint::Difficulty {
                        min_difficulty: Some(DifficultyBand::Expert),
                        max_difficulty: Some(DifficultyBand::Legendary),
                        suppressed: false,
                    }],
                },
            ],
        };
        DirectorGraph::from_spec(spec).unwrap()
    }

    #[test]
    fn director_rejects_suppressed_or_unsupported_constraints() {
        let suppressed = DirectorSpec {
            index: 1,
            entity: 10,
            debug_suppress: true,
            trigger_area: vec![],
            encounter_area: vec![],
            fights: vec![],
        };
        assert!(DirectorGraph::from_spec(suppressed).is_none());

        let unsupported = DirectorSpec {
            index: 2,
            entity: 11,
            debug_suppress: false,
            trigger_area: vec![],
            encounter_area: vec![],
            fights: vec![EncounterFightSpec {
                id: 1,
                fight_type_id: 1,
                weight: 1.0,
                use_only_once: false,
                debug_suppress: false,
                script_graph: None,
                constraints: vec![FightConstraint::Unsupported(
                    "STUAIFightConstraint_Unknown".into(),
                )],
            }],
        };
        assert!(DirectorGraph::from_spec(unsupported).is_none());
    }

    #[test]
    fn director_enforces_use_only_once_weights_and_difficulty_rulesets() {
        let mut dir = sample_director();
        let req1 = DirectorActivation {
            instance: 1,
            state: 10,
            counter: 1,
        };
        let req2 = DirectorActivation {
            instance: 1,
            state: 10,
            counter: 2,
        };

        // Story + Normal: only fight 100 qualifies.
        let story_normal = DirectorEvalContext {
            difficulty: DifficultyBand::Normal,
            active_rulesets: &[RULE_STORY],
            player_count: 4,
            living_player_positions: &[[10.0, 0.0, 0.0]],
        };
        let first = dir.select_and_start_fight(req1, FIGHT_TYPE_MAIN, &story_normal, 0.5);
        assert!(matches!(first, FightSelection::Started(ref f) if f.fight_id == 100));
        // use_only_once spent fight 100; Normal cannot pick fight 200 -> NoFightFound.
        assert_eq!(
            dir.select_and_start_fight(req2, FIGHT_TYPE_MAIN, &story_normal, 0.5),
            FightSelection::NoFightFound
        );

        // Expert + All Heroes: fight 200 qualifies repeatedly.
        let all_expert = DirectorEvalContext {
            difficulty: DifficultyBand::Expert,
            active_rulesets: &[RULE_ALL_HEROES],
            player_count: 4,
            living_player_positions: &[[10.0, 0.0, 0.0]],
        };
        let third = dir.select_and_start_fight(req2, FIGHT_TYPE_MAIN, &all_expert, 0.2);
        assert!(matches!(third, FightSelection::Started(ref f) if f.fight_id == 200));
    }

    #[test]
    fn director_weighted_selection_follows_fight_weight() {
        let mut dir = sample_director();
        let ctx = DirectorEvalContext {
            difficulty: DifficultyBand::Legendary,
            active_rulesets: &[RULE_STORY],
            player_count: 4,
            living_player_positions: &[],
        };
        // Weight 1.0 (fight 100) vs 3.0 (fight 200) -> total 4.0.
        // Roll 0.1 -> draw 0.4 -> fight 100.
        let low = dir.select_and_start_fight(
            DirectorActivation {
                instance: 1,
                state: 1,
                counter: 1,
            },
            FIGHT_TYPE_MAIN,
            &ctx,
            0.1,
        );
        assert!(matches!(low, FightSelection::Started(ref f) if f.fight_id == 100));

        // Reset via fresh director and roll 0.5 -> draw 2.0 -> fight 200.
        let mut dir2 = sample_director();
        let high = dir2.select_and_start_fight(
            DirectorActivation {
                instance: 1,
                state: 1,
                counter: 1,
            },
            FIGHT_TYPE_MAIN,
            &ctx,
            0.5,
        );
        assert!(matches!(high, FightSelection::Started(ref f) if f.fight_id == 200));
    }

    #[test]
    fn director_trigger_and_fight_lifecycle() {
        let mut dir = sample_director();
        let act = DirectorActivation {
            instance: 2,
            state: 3,
            counter: 1,
        };
        assert!(!dir.check_trigger(act, &[[100.0, 0.0, 0.0]]));
        assert!(dir.check_trigger(act, &[[12.0, 0.0, 0.0]]));
        // Fires only once per activation.
        assert!(!dir.check_trigger(act, &[[12.0, 0.0, 0.0]]));
        dir.finish_encounter_activation(act);
        assert!(dir.is_done());

        let req = DirectorActivation {
            instance: 2,
            state: 9,
            counter: 1,
        };
        let ctx = DirectorEvalContext {
            difficulty: DifficultyBand::Expert,
            active_rulesets: &[RULE_ALL_HEROES],
            player_count: 4,
            living_player_positions: &[],
        };
        assert!(matches!(
            dir.select_and_start_fight(req, FIGHT_TYPE_MAIN, &ctx, 0.1),
            FightSelection::Started(_)
        ));
        dir.register_fight_units(req, &[501, 502]);
        assert_eq!(dir.living_unit_count(), 2);
        dir.prune_dead_units(|id| id == 502);
        assert_eq!(dir.living_unit_count(), 1);

        assert_eq!(dir.step_fight(req, true, true, false), None);
        assert_eq!(
            dir.step_fight(req, true, false, false),
            Some(FightOutcome::Finished)
        );
        assert_eq!(
            dir.step_fight(req, false, false, false),
            Some(FightOutcome::Finished)
        );
        assert_eq!(dir.active_fight_count(), 0);
    }

    #[test]
    fn director_parses_instance_data_json() {
        let data = json!({
            "m_debugSuppress": false,
            "m_fights": [{
                "m_fightID": "0x00000000000000AA",
                "m_fightTypeID": "0x0000000000003001",
                "m_fightWeight": 2.5,
                "m_useOnlyOnce": true,
                "m_constraints": [
                    {
                        "$": DIFFICULTY_CONSTRAINT,
                        "m_difficultyConstraint": {
                            "m_atLeastDifficulty": "0x0000000000000102",
                            "m_atMostDifficulty": "0x0000000000000104"
                        }
                    },
                    {
                        "$": GAME_RULE_SET_CONSTRAINT,
                        "m_gameRuleSetConstraint": {
                            "m_requiredRulesetIdentifiers": ["0x0000000000002001"]
                        }
                    }
                ]
            }]
        });
        let dir =
            DirectorGraph::from_instance_data(3, 0x8000_0003, &data, vec![], vec![], &DIFF_IDS)
                .unwrap();
        assert_eq!(dir.index(), 3);
        assert_eq!(dir.spec.fights.len(), 1);
        assert_eq!(dir.spec.fights[0].id, 0xaa);
        assert!(dir.spec.fights[0].use_only_once);
    }
}
