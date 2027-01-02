//! Inspector and debug snapshot handlers for `RoomWorker`.

#[cfg(any(test, feature = "inspector"))]
use super::super::MAX_DEBUG_ACTORS;
use super::super::RoomStage;
use super::ResidentRoom;
#[cfg(any(test, feature = "inspector"))]
use crate::game_debug;

impl ResidentRoom {
    #[cfg(any(test, feature = "inspector"))]
    pub(super) fn debug_snapshot(
        &mut self,
        control_enabled: bool,
    ) -> Option<(game_debug::Room, bool, u32)> {
        let id = self.id;
        let room_clock_frame = self.clock.frame();
        let timing = self.timing.clone();
        self.run_stage(RoomStage::Debug, None, |room| {
            let Some(world) = &room.world else {
                return Ok(None);
            };
            let bots = world.scene.bot_actors()?;
            let truncated = bots.len() > MAX_DEBUG_ACTORS;
            let mut actors: Vec<_> = bots.take(MAX_DEBUG_ACTORS).collect();
            actors.sort_unstable_by_key(|actor| actor.entity);
            let simulation = world.scene.simulation();
            let physics = simulation.debug_physics()?;
            let navigation = simulation.debug_navigation()?;
            let (scripts, scripts_truncated) = simulation.debug_scripts()?;
            let workshop = simulation.workshop_status();
            #[cfg(feature = "lua-mods")]
            let lua_mods = simulation.mod_stack_status();
            #[cfg(not(feature = "lua-mods"))]
            let lua_mods = Vec::new();
            Ok(Some((
                game_debug::Room {
                    id: format!("{:016X}{:016X}", id[0], id[1]),
                    timing,
                    map: format!("{:016X}", room.map.map_guid),
                    name: room.map.name.clone(),
                    actors,
                    encounter: simulation.encounter_debug(),
                    ai_generation: Some(world.patrol_generation),
                    control: control_enabled.then(|| room.debug_control.status()),
                    physics,
                    navigation,
                    scripts,
                    scripts_truncated,
                    workshop,
                    lua_mods,
                    pets: simulation.debug_pets(),
                    barriers: simulation.debug_barriers(),
                    recent_explosions: simulation.debug_explosions(),
                    recent_defense_events: simulation.debug_defense_events(),
                },
                truncated,
                room_clock_frame,
            )))
        })
        .flatten()
    }

    #[cfg(feature = "inspector")]
    pub(super) fn debug_actors(&mut self) -> Option<(game_debug::ActorsRoom, bool, u32)> {
        let id = self.id;
        let room_clock_frame = self.clock.frame();
        self.run_stage(RoomStage::Debug, None, |room| {
            let Some(world) = &room.world else {
                return Ok(None);
            };
            let bots = world.scene.bot_actors()?;
            let truncated = bots.len() > MAX_DEBUG_ACTORS;
            let mut actors: Vec<_> = bots.take(MAX_DEBUG_ACTORS).collect();
            actors.sort_unstable_by_key(|actor| actor.entity);
            Ok(Some((
                game_debug::ActorsRoom {
                    id: format!("{:016X}{:016X}", id[0], id[1]),
                    map: format!("{:016X}", room.map.map_guid),
                    sim_tick: room.sim_tick(room_clock_frame),
                    actors,
                },
                truncated,
                room_clock_frame,
            )))
        })
        .flatten()
    }
}
