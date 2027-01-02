//! Data-driven Archives PvE mission host (`Uprising`, `Retribution`, `Storm Rising`).
//!
//! Adapted in design from OpenWatch snapshot `internal/game/archives/{mission,uprising,retribution,storm_rising}.go`
//! and `internal/game/match/pve.go` (`LicenseRef-OpenWatch-Snapshot-1.0`).
//!
//! All mission behavior is driven by authored mode graphs, `ArchivesMissionConfig`,
//! `DirectorGraph`, and `PveSpawningRuntime` — zero hardcoded wave tables, mission
//! GUIDs, or display-name branches.

use std::collections::{BTreeMap, BTreeSet};

use orpheus_core::{HeroGuid, ModeGuid};

use crate::script_graph::ModeScripts;

use super::{
    director::{DifficultyBand, DirectorGraph},
    pve_spawning::{BlackDoorArrival, PveSpawningRuntime, VehicleStepOutput},
};

/// Default delay (s) after entering the play stage before sending the authored
/// mission-start message, giving objective graphs time to bind their targets.
pub const DEFAULT_BEGIN_DELAY_S: f64 = 1.0;

/// Natural completion result for an Archives PvE encounter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncounterResult {
    Pending,
    /// `winner == 0` for squad victory (objective complete), `winner == 1` for
    /// defeat (squad wipe or graph failure).
    Ready {
        winner: u8,
        elapsed_ms: u64,
    },
}

/// Lifecycle phase of an `ArchivesMissionHost`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchivesMissionPhase {
    Loading,
    HeroSelect,
    WaitingForBegin { begin_at_s: u64 },
    Active,
    Ended(EncounterResult),
}

/// Authored configuration for any Archives-style PvE mission host.
///
/// Constructed from mode/ruleset/card asset records rather than hardcoded tables.
#[derive(Clone, Debug, PartialEq)]
pub struct ArchivesMissionConfig {
    pub mode: ModeGuid,
    /// Stage index in the mode graph's stage switch where active gameplay starts.
    pub play_stage: i32,
    /// True when the mode controller holds picks until the play stage (line-up).
    pub uses_lineup_controller: bool,
    /// True when the mission runs encounter `directorGraph` scripts.
    pub uses_encounter_directors: bool,
    /// True when the server must emit `start_message_guid` after entering play stage.
    pub send_start_message: bool,
    pub start_message_guid: Option<u64>,
    /// Bool master vars authored on the mode record.
    pub mode_values: Vec<u32>,
    /// Bool master vars authored on the queue card's ruleset record.
    pub ruleset_values: Vec<u32>,
    pub all_heroes: bool,
    pub difficulty: DifficultyBand,
    /// Authored `[Normal, Hard, Expert, Legendary]` difficulty identifier GUIDs.
    pub difficulty_identifiers: [u64; 4],
    /// Team 0 hero restriction for `STUGameModeAvailableHeroesSpecific`; `None` for unrestricted.
    pub forced_roster: Option<Vec<HeroGuid>>,
    /// Forced skin theme GUIDs per hero for story rulesets.
    pub forced_skins: BTreeMap<HeroGuid, u64>,
    /// Grace delay (s) after entering `play_stage` before emitting the start message.
    pub start_delay_s: f64,
    /// `(graph_id, var_id)` instance variables preserved across in-place resurrection.
    pub respawn_vars: Vec<(u32, u32)>,
}

/// Per-tick inputs supplied to `ArchivesMissionHost::step`.
#[derive(Clone, Copy, Debug)]
pub struct ArchivesStepInput<'a> {
    pub now_s: f64,
    pub dt_s: f64,
    pub stage: i32,
    pub player_count: usize,
    pub living_players: usize,
    pub living_player_positions: &'a [[f64; 3]],
    pub trigger_activation: Option<super::director::DirectorActivation>,
    pub objective_complete: bool,
    /// Optional outcome reported by the mode graph when reaching `play_stage + 1`.
    pub graph_success: Option<bool>,
}

/// Per-tick actions emitted by `ArchivesMissionHost::step`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArchivesStepOutput {
    pub emit_start_message: Option<u64>,
    pub triggered_directors: Vec<usize>,
    pub ready_door_arrivals: Vec<BlackDoorArrival>,
    pub vehicle_events: Vec<(u32, VehicleStepOutput)>,
    pub result: Option<EncounterResult>,
}

/// Data-driven runtime host unifying Uprising, Retribution, and Storm Rising.
#[derive(Clone, Debug)]
pub struct ArchivesMissionHost {
    config: ArchivesMissionConfig,
    phase: ArchivesMissionPhase,
    result: EncounterResult,
    told_players: BTreeSet<u32>,
    started_anyway: bool,
    begun: bool,
    begin_at_s: Option<f64>,
    elapsed_s: f64,
    directors: Vec<DirectorGraph>,
    pub spawning: PveSpawningRuntime,
    survived_phases: BTreeSet<i32>,
}

impl ArchivesMissionHost {
    pub fn new(config: ArchivesMissionConfig) -> Self {
        Self {
            config,
            phase: ArchivesMissionPhase::Loading,
            result: EncounterResult::Pending,
            told_players: BTreeSet::new(),
            started_anyway: false,
            begun: false,
            begin_at_s: None,
            elapsed_s: 0.0,
            directors: Vec::new(),
            spawning: PveSpawningRuntime::new(),
            survived_phases: BTreeSet::new(),
        }
    }

    /// Construct a host only when `scripts` describes a valid asymmetric PvE
    /// encounter mode with an authored root mode graph.
    pub fn from_mode_scripts(scripts: &ModeScripts, config: ArchivesMissionConfig) -> Option<Self> {
        if !scripts.is_pve_encounter() || scripts.graph.is_none() {
            return None;
        }
        Some(Self::new(config))
    }

    pub const fn config(&self) -> &ArchivesMissionConfig {
        &self.config
    }

    pub const fn phase(&self) -> ArchivesMissionPhase {
        self.phase
    }

    pub const fn result(&self) -> EncounterResult {
        self.result
    }

    pub const fn begun(&self) -> bool {
        self.begun
    }

    pub const fn started_anyway(&self) -> bool {
        self.started_anyway
    }

    pub fn directors(&self) -> &[DirectorGraph] {
        &self.directors
    }

    pub fn directors_mut(&mut self) -> &mut [DirectorGraph] {
        &mut self.directors
    }

    pub fn register_director(&mut self, director: DirectorGraph) {
        self.directors.push(director);
    }

    /// Returns whether `hero` is allowed on `team` under this mission's authored ruleset.
    pub fn hero_allowed(&self, team: u8, hero: HeroGuid) -> bool {
        if self.config.all_heroes || team != 0 {
            return true;
        }
        match &self.config.forced_roster {
            Some(roster) => roster.contains(&hero),
            None => true,
        }
    }

    /// Forced skin theme GUID for `hero` under story rulesets (`None` in All Heroes).
    pub fn forced_skin(&self, hero: HeroGuid) -> Option<u64> {
        if self.config.all_heroes {
            return None;
        }
        self.config.forced_skins.get(&hero).copied()
    }

    /// Merged mode and ruleset bool variables to seed onto the mode entity.
    pub fn mode_rules(&self) -> BTreeMap<u32, bool> {
        let mut out = BTreeMap::new();
        for &id in &self.config.mode_values {
            out.insert(id, true);
        }
        for &id in &self.config.ruleset_values {
            out.insert(id, true);
        }
        out
    }

    pub fn difficulty_of_identifier(&self, identifier: u64) -> Option<DifficultyBand> {
        DifficultyBand::from_identifier(identifier, &self.config.difficulty_identifiers)
    }

    /// Record a player pick announcement; returns `true` the first time per player.
    pub fn mark_player_picked(&mut self, player_entity: u32) -> bool {
        self.told_players.insert(player_entity)
    }

    /// Trigger the early-start override (`#8613`) once every present player has picked.
    pub fn try_complete_picks(&mut self, waiting_player_count: usize) -> bool {
        if !self.started_anyway && waiting_player_count == 0 && !self.told_players.is_empty() {
            self.started_anyway = true;
            true
        } else {
            false
        }
    }

    /// Record an objective phase survival completion once per phase index.
    pub fn mark_phase_survived(&mut self, phase_index: i32) -> bool {
        self.survived_phases.insert(phase_index)
    }

    /// Advance the mission host by one tick.
    pub fn step(&mut self, input: ArchivesStepInput<'_>) -> ArchivesStepOutput {
        let mut output = ArchivesStepOutput::default();
        if matches!(self.result, EncounterResult::Ready { .. }) {
            return output;
        }

        // Mode graph reached its end stage (`play_stage + 1`).
        if input.stage >= self.config.play_stage + 1 {
            let winner = match input.graph_success {
                Some(false) => 1,
                _ => 0,
            };
            let res = self.commit_result(winner);
            output.result = Some(res);
            return output;
        }

        if input.stage < self.config.play_stage {
            self.phase = if input.stage == self.config.play_stage - 1 {
                ArchivesMissionPhase::HeroSelect
            } else {
                ArchivesMissionPhase::Loading
            };
            return output;
        }

        // Begin transition: wait `start_delay_s` after entering play stage before
        // emitting the optional start message (matching OpenWatch `stepWaves`).
        if !self.begun {
            let target = *self
                .begin_at_s
                .get_or_insert(input.now_s + self.config.start_delay_s.max(0.0));
            if input.now_s < target {
                self.phase = ArchivesMissionPhase::WaitingForBegin {
                    begin_at_s: (target * 1000.0).max(0.0) as u64,
                };
                return output;
            }
            self.begun = true;
            self.phase = ArchivesMissionPhase::Active;
            if self.config.send_start_message {
                output.emit_start_message = self.config.start_message_guid;
            }
        }

        self.elapsed_s += input.dt_s.max(0.0);

        // Natural defeat on squad wipe.
        if input.player_count > 0 && input.living_players == 0 {
            let res = self.commit_result(1);
            output.result = Some(res);
            return output;
        }

        // Natural victory on objective completion.
        if input.objective_complete {
            let res = self.commit_result(0);
            output.result = Some(res);
            return output;
        }

        if self.config.uses_encounter_directors {
            if let Some(activation) = input.trigger_activation {
                for director in &mut self.directors {
                    if director.check_trigger(activation, input.living_player_positions) {
                        output.triggered_directors.push(director.index());
                    }
                }
            }
        }

        output.ready_door_arrivals = self.spawning.drain_ready_black_door_arrivals(input.now_s);
        output.vehicle_events = self.spawning.step_vehicles(input.dt_s);
        output
    }

    fn commit_result(&mut self, winner: u8) -> EncounterResult {
        let res = EncounterResult::Ready {
            winner,
            elapsed_ms: (self.elapsed_s * 1000.0).round().max(0.0) as u64,
        };
        self.result = res;
        self.phase = ArchivesMissionPhase::Ended(res);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script_graph::TeamScripts;

    fn test_config(
        mode_raw: u64,
        play_stage: i32,
        send_start_message: bool,
        all_heroes: bool,
    ) -> ArchivesMissionConfig {
        ArchivesMissionConfig {
            mode: ModeGuid::new(mode_raw),
            play_stage,
            uses_lineup_controller: send_start_message,
            uses_encounter_directors: send_start_message,
            send_start_message,
            start_message_guid: send_start_message.then_some(0x0240_0000_0000_085a),
            mode_values: vec![0x2822, 0x3460],
            ruleset_values: vec![0x3741],
            all_heroes,
            difficulty: DifficultyBand::Expert,
            difficulty_identifiers: [0x195e, 0x195f, 0x26df, 0x1960],
            forced_roster: Some(vec![HeroGuid::new(1), HeroGuid::new(2)]),
            forced_skins: BTreeMap::from([(HeroGuid::new(1), 0xaaa)]),
            start_delay_s: 1.0,
            respawn_vars: vec![(0x125e, 688)],
        }
    }

    #[test]
    fn host_validates_asymmetric_pve_mode_scripts() {
        let valid = ModeScripts {
            pve: true,
            scripted_loading: false,
            graph: Some(0x100b),
            shared_graph: Some(0x197b),
            teams: BTreeMap::from([(
                0,
                TeamScripts {
                    controller: Some(0xf44),
                    body: Some(0xf45),
                },
            )]),
        };
        assert!(
            ArchivesMissionHost::from_mode_scripts(&valid, test_config(0x25, 3, true, false))
                .is_some()
        );

        // Symmetric PvP mode must be rejected.
        let symmetric = ModeScripts {
            pve: true,
            scripted_loading: false,
            graph: Some(0x100b),
            shared_graph: None,
            teams: BTreeMap::from([
                (
                    0,
                    TeamScripts {
                        controller: Some(1),
                        body: Some(2),
                    },
                ),
                (
                    1,
                    TeamScripts {
                        controller: Some(1),
                        body: Some(2),
                    },
                ),
            ]),
        };
        assert!(
            ArchivesMissionHost::from_mode_scripts(&symmetric, test_config(0x25, 3, true, false))
                .is_none()
        );
    }

    #[test]
    fn host_handles_roster_skins_and_mode_rules() {
        let story = ArchivesMissionHost::new(test_config(0x0f, 2, false, false));
        assert!(story.hero_allowed(0, HeroGuid::new(1)));
        assert!(!story.hero_allowed(0, HeroGuid::new(99)));
        assert!(story.hero_allowed(1, HeroGuid::new(99)));
        assert_eq!(story.forced_skin(HeroGuid::new(1)), Some(0xaaa));
        assert_eq!(story.mode_rules().get(&0x2822), Some(&true));
        assert_eq!(story.mode_rules().get(&0x3741), Some(&true));

        let all_heroes = ArchivesMissionHost::new(test_config(0x1a, 2, false, true));
        assert!(all_heroes.hero_allowed(0, HeroGuid::new(99)));
        assert_eq!(all_heroes.forced_skin(HeroGuid::new(1)), None);
        assert_eq!(
            all_heroes.difficulty_of_identifier(0x26df),
            Some(DifficultyBand::Expert)
        );
        assert_eq!(all_heroes.difficulty_of_identifier(0x9999), None);
    }

    #[test]
    fn host_emits_start_message_after_delay_and_completes_on_wipe_or_objective() {
        // Retribution-style host with start message at play_stage 3.
        let mut host = ArchivesMissionHost::new(test_config(0x25, 3, true, false));
        let pre = host.step(ArchivesStepInput {
            now_s: 0.0,
            dt_s: 0.1,
            stage: 2,
            player_count: 4,
            living_players: 4,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: None,
        });
        assert_eq!(host.phase(), ArchivesMissionPhase::HeroSelect);
        assert!(pre.emit_start_message.is_none());

        let wait = host.step(ArchivesStepInput {
            now_s: 1.0,
            dt_s: 0.1,
            stage: 3,
            player_count: 4,
            living_players: 4,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: None,
        });
        assert!(matches!(wait.emit_start_message, None));
        assert!(!host.begun());

        let begin = host.step(ArchivesStepInput {
            now_s: 2.0,
            dt_s: 0.5,
            stage: 3,
            player_count: 4,
            living_players: 4,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: None,
        });
        assert_eq!(begin.emit_start_message, Some(0x0240_0000_0000_085a));
        assert!(host.begun());

        // Squad wipe -> EncounterResult::Ready { winner: 1, .. }.
        let wipe = host.step(ArchivesStepInput {
            now_s: 2.5,
            dt_s: 0.5,
            stage: 3,
            player_count: 4,
            living_players: 0,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: None,
        });
        assert_eq!(
            wipe.result,
            Some(EncounterResult::Ready {
                winner: 1,
                elapsed_ms: 1000
            })
        );

        // Storm-Rising-style host without start message -> objective completion wins.
        let mut storm = ArchivesMissionHost::new(test_config(0x43, 3, false, false));
        let wait_storm = storm.step(ArchivesStepInput {
            now_s: 0.0,
            dt_s: 0.1,
            stage: 3,
            player_count: 4,
            living_players: 4,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: None,
        });
        assert!(wait_storm.result.is_none());
        let started = storm.step(ArchivesStepInput {
            now_s: 1.0,
            dt_s: 1.0,
            stage: 3,
            player_count: 4,
            living_players: 4,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: true,
            graph_success: None,
        });
        assert!(started.emit_start_message.is_none());
        assert_eq!(
            started.result,
            Some(EncounterResult::Ready {
                winner: 0,
                elapsed_ms: 1000
            })
        );
    }

    #[test]
    fn host_tracks_picks_and_end_stage_graph_result() {
        let mut host = ArchivesMissionHost::new(test_config(0x0f, 2, false, false));
        assert!(host.mark_player_picked(1));
        assert!(!host.mark_player_picked(1));
        assert!(!host.try_complete_picks(1));
        assert!(host.try_complete_picks(0));
        assert!(host.started_anyway());
        assert!(!host.try_complete_picks(0));

        let end = host.step(ArchivesStepInput {
            now_s: 5.0,
            dt_s: 0.0,
            stage: 3,
            player_count: 4,
            living_players: 2,
            living_player_positions: &[],
            trigger_activation: None,
            objective_complete: false,
            graph_success: Some(false),
        });
        assert_eq!(
            end.result,
            Some(EncounterResult::Ready {
                winner: 1,
                elapsed_ms: 0
            })
        );
    }
}
