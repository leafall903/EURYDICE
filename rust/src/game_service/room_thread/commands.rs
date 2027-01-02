//! Command dispatch for resident room workers (`ResidentRoom::handle_command`).

use super::*;

impl ResidentRoom {
    pub(super) fn handle_command(&mut self, command: RoomCommand) {
        match command {
            RoomCommand::Receive {
                received,
                now,
                queued_at,
            } => {
                if let (Some(m), Some(q)) = (&mut self.stage_metrics, queued_at) {
                    m.record_queue_wait(self.stage_clock.now().saturating_duration_since(q));
                }
                self.dispatch_receive(received, now, queued_at);
            }
            RoomCommand::Expire { connection, reason } => {
                orpheus_core::log_warn!(
                    "game_service",
                    "game peer {connection:08X} expired: {reason:?}"
                );
                self.retire_member(connection);
            }
            RoomCommand::RetireMember { connection, reply } => {
                self.retire_member(connection);
                if reply.send(()).is_err() { /* disconnected */ }
            }
            RoomCommand::SendHome {
                connection,
                now,
                reason,
                reply,
            } => {
                self.send_home(connection, now, reason);
                if reply.send(()).is_err() { /* disconnected */ }
            }
            RoomCommand::CheckLoaded { connection, reply } => {
                if reply.send(self.room.member_loaded(connection)).is_err() { /* receiver disconnected */
                }
            }
            RoomCommand::HasWorld { reply } => {
                if reply.send(self.room.world.is_some()).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::StartCustomMode { connection, reply } => {
                let mut started = false;
                self.run_stage(RoomStage::Loading, Some(connection), |room| {
                    let loaded = room.member_loaded(connection);
                    if let Some(world) = room.world.as_mut().filter(|_| loaded) {
                        started = world.scene.request_custom_mode_start();
                    }
                    Ok(())
                });
                if reply.send(started).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::MoveCustomSeat {
                connection,
                lobby_team,
                slot,
                spectator_capacity,
                reply,
            } => {
                let mut moved = None;
                let schemas = Arc::clone(&self.tables.schemas);
                self.run_stage(RoomStage::Loading, Some(connection), |room| {
                    moved = room.move_custom_seat(
                        connection,
                        lobby_team,
                        slot,
                        spectator_capacity,
                        &schemas,
                    )?;
                    Ok(())
                });
                if reply.send(moved).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::ConfigureCustomHost { options, reply } => {
                let result = self.room.custom_host.configure(options);
                if reply.send(result).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::SetCustomAi { ai, reply } => {
                let result = self.room.custom_host.set_ai(&ai);
                if reply.send(result).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::EndCustomMatch { now, reply } => {
                let report = self.end_custom_match(now);
                if reply.send(report).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::RestartCustomMatch {
                target,
                keep_connections,
                now,
                reply,
            } => {
                let result = self.restart_custom_match(target, &keep_connections, now);
                if reply.send(result).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::ResumeCustomMatch { now, reply } => {
                let tick = self.clock.frame();
                let resumed = self.room.custom_host.resume(tick, now);
                #[cfg(any(test, feature = "inspector"))]
                if resumed {
                    self.room.debug_control.hold_while_paused(tick, now);
                }
                if reply.send(resumed).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::Skin {
                connection,
                hero,
                skin,
                now,
                reply,
            } => {
                let tick = self.clock.frame();
                self.run_stage(RoomStage::Skin, Some(connection), |room| {
                    let room_tick = room.sim_tick(tick);
                    if let (Some(world), Some(member)) =
                        (&mut room.world, room.members.get(&connection))
                    {
                        world.cards[member.slot].skins.insert(hero, skin);
                        if let Some(peer) = room
                            .members
                            .get_mut(&connection)
                            .and_then(|member| member.peer.as_mut())
                        {
                            peer.world.queue_skin(hero, room_tick, now);
                        }
                    }
                    Ok(())
                });
                if reply.send(()).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::SetWorkshopProgram { program } => {
                if let Some(world) = &mut self.room.world {
                    let workshop_heroes = world.scene.heroes_arc();
                    world
                        .scene
                        .simulation_mut()
                        .set_workshop_heroes(workshop_heroes);
                    let workshop_rays = world.scene.combat_rays_arc();
                    world
                        .scene
                        .simulation_mut()
                        .set_workshop_rays(workshop_rays);
                    world
                        .scene
                        .simulation_mut()
                        .attach_workshop_program(program.as_ref().clone());
                }
            }
            RoomCommand::KickEntity { entity, now, reply } => {
                let kicked = if let Some(connection) =
                    super::super::host_control::find_connection_for_entity(&self.room, entity)
                {
                    self.send_home(connection, now, "kicked by host console");
                    self.retire_member(connection);
                    true
                } else {
                    false
                };
                if reply.send(kicked).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::ClearBots { reply } => {
                let cleared = super::super::host_control::clear_bots_in_room(&mut self.room);
                if reply.send(cleared).is_err() { /* receiver disconnected */ }
            }
            RoomCommand::MatchControl {
                time_scale,
                phase,
                reply,
            } => {
                let outcome = super::super::host_control::apply_match_control_in_room(
                    &mut self.room,
                    time_scale,
                    phase.as_deref(),
                );
                if reply.send(outcome).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "lua-mods")]
            RoomCommand::SetModHost { host } => {
                if let Some(world) = &mut self.room.world {
                    let heroes = world.scene.heroes_arc();
                    let rays = world.scene.combat_rays_arc();
                    world
                        .scene
                        .simulation_mut()
                        .set_mod_world_assets(heroes, rays);
                    world.scene.simulation_mut().attach_mod_host(
                        host,
                        self.room.map.map_guid,
                        self.room.map.mode_guid,
                    );
                }
            }
            #[cfg(feature = "lua-mods")]
            RoomCommand::ModChat {
                connection,
                sender_name,
                text,
                now,
                reply,
            } => {
                let tick = self.clock.frame();
                let room_tick = self.room.sim_tick(tick);
                let room_now = self.room.sim_now(now);
                let sender_owner = self
                    .room
                    .members
                    .get(&connection)
                    .and_then(|m| self.room.players.get(m.slot))
                    .map(|p| p.entity);
                let replies = if let Some(world) = &mut self.room.world {
                    world.scene.simulation_mut().mod_dispatch_chat_from(
                        sender_owner,
                        &sender_name,
                        &text,
                        room_tick,
                        room_now,
                    )
                } else {
                    Vec::new()
                };
                if reply.send(replies).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "lua-mods")]
            RoomCommand::DrainModChat { reply } => {
                let replies = self
                    .room
                    .world
                    .as_mut()
                    .map(|world| world.scene.simulation_mut().drain_mod_chat_replies())
                    .unwrap_or_default();
                if reply.send(replies).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "lua-debug")]
            RoomCommand::SwapPatrol {
                script,
                generation,
                reply,
            } => {
                let swapped = if let Some(world) = &mut self.room.world {
                    world.patrol = script;
                    world.patrol_generation = generation;
                    true
                } else {
                    false
                };
                if reply.send(swapped).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "inspector")]
            RoomCommand::WorkshopHud { owner, reply } => {
                let id = self.id;
                if let Some(world) = &self.room.world {
                    let simulation = world.scene.simulation();
                    let overlay = match owner {
                        None => simulation.workshop_hud(),
                        Some(id) if simulation.player_body_by_owner(id).is_some() => {
                            simulation.workshop_hud_for(id)
                        }
                        Some(_) => return,
                    };
                    if reply
                        .try_send(super::super::workshop_hud_json(Some(id), &overlay))
                        .is_err()
                    { /* another room answered first, or nobody waits */
                    }
                }
            }
            #[cfg(any(test, feature = "inspector"))]
            RoomCommand::DebugSnapshot {
                control_enabled,
                reply,
            } => {
                let snapshot = self.debug_snapshot(control_enabled);
                if reply.send(snapshot).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "inspector")]
            RoomCommand::DebugActors { reply } => {
                let snapshot = self.debug_actors();
                if reply.send(snapshot).is_err() { /* receiver disconnected */ }
            }
            #[cfg(any(test, feature = "inspector"))]
            RoomCommand::DebugControl { command, reply } => {
                let result = if self.clock.draining() {
                    Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "game clock is draining",
                    ))
                } else if self.room.world.is_none() {
                    Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "active room not found",
                    ))
                } else {
                    self.room.debug_control.apply(command)
                };
                if reply.send(result).is_err() { /* receiver disconnected */ }
            }
            #[cfg(feature = "inspector")]
            RoomCommand::DumpRepro { note, reply } => {
                let result = self
                    .room
                    .world
                    .as_ref()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "active room not found"))
                    .and_then(|world| {
                        world
                            .scene
                            .simulation()
                            .dump_repro_json(None, note.as_deref())
                            .map(String::into_bytes)
                            .map_err(io::Error::other)
                    });
                if reply.send(result).is_err() { /* receiver disconnected */ }
            }
            #[cfg(test)]
            RoomCommand::Inject {
                stage,
                fault,
                reply,
            } => {
                self.room.injection = Some((stage, fault));
                if reply.send(true).is_err() { /* receiver disconnected */ }
            }
            #[cfg(test)]
            RoomCommand::QueryThreadId { reply } => {
                if reply.send(thread::current().id()).is_err() { /* receiver disconnected */ }
            }
            #[cfg(test)]
            RoomCommand::UnwindWorker => {
                std::panic::resume_unwind(Box::new("synthetic resident failure"));
            }
            RoomCommand::Shutdown => {
                self.retire_all_links();
                self.alive = false;
            }
        }
    }

    fn end_custom_match(&mut self, now: Duration) -> super::super::EndMatchReport {
        if !self.room.custom_host.end_match() {
            return super::super::EndMatchReport {
                ended: false,
                notified_peers: 0,
            };
        }
        let connections: Vec<_> = self.order.keys().copied().collect();
        for connection in &connections {
            self.send_home(*connection, now, "custom match ended by host");
            if !self.alive {
                break;
            }
        }
        super::super::EndMatchReport {
            ended: true,
            notified_peers: connections.len(),
        }
    }

    fn restart_custom_match(
        &mut self,
        target: super::super::CustomRestartTarget,
        keep_connections: &[u32],
        now: Duration,
    ) -> Result<super::super::RestartMatchReport, super::super::CustomHostError> {
        let generation = self.room.custom_host.restart_match(
            self.room.map.map_guid,
            self.room.map.mode_guid,
            target,
        )?;
        let keep: HashSet<u32> = keep_connections.iter().copied().collect();
        let active: Vec<u32> = self.order.keys().copied().collect();
        let mut kept_peers = 0usize;
        let mut dropped_peers = 0usize;
        for connection in active {
            if keep.contains(&connection) {
                kept_peers += 1;
            } else {
                dropped_peers += 1;
                self.send_home(connection, now, "custom match restarted without seat");
                if !self.alive {
                    break;
                }
            }
        }
        if let Some(world) = &mut self.room.world {
            world.scene.clear_projectiles();
        }
        #[cfg(any(test, feature = "inspector"))]
        self.room.debug_control.reset_on_drain();
        Ok(super::super::RestartMatchReport {
            generation,
            kept_peers,
            dropped_peers,
        })
    }
}
