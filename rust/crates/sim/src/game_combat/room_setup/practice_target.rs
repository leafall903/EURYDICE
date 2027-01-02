use super::*;

impl RoomSimulation {
    pub fn set_practice_target_bot(
        &mut self,
        entity: u32,
        position: [f64; 3],
        yaw: f64,
        heroes: Vec<(u64, u64, String, crate::game_pools::HealthPools)>,
    ) {
        if let (Some((_, _, _, pools)), Ok(Some(state))) = (heroes.first(), self.state_mut(entity))
        {
            state.vitals = pools.vitals();
        }
        self.services_mut().practice_target_bot = Some(PracticeTargetBotState {
            entity,
            position,
            yaw,
            heroes,
            index: 0,
            cooldown_until_tick: 0,
        });
    }

    pub fn set_practice_target_hero(&mut self, hero_guid: u64, tick: u32) -> bool {
        let Some(next_index) = self
            .services()
            .practice_target_bot
            .as_ref()
            .and_then(|target| target.heroes.iter().position(|(g, ..)| *g == hero_guid))
        else {
            return false;
        };
        self.swap_practice_target_index(next_index, tick)
    }

    pub fn practice_target_hero(&self) -> Option<u64> {
        let target = self.services().practice_target_bot.as_ref()?;
        target.heroes.get(target.index).map(|(g, ..)| *g)
    }

    /// Advance the Practice Range target-hero bot to its next hero.
    pub fn cycle_practice_target_hero(&mut self, tick: u32) -> bool {
        let Some(target) = self.services().practice_target_bot.as_ref() else {
            return false;
        };
        if target.heroes.len() <= 1 || tick < target.cooldown_until_tick {
            return false;
        }
        let next_index = (target.index + 1) % target.heroes.len();
        self.swap_practice_target_index(next_index, tick)
    }

    pub(in crate::game_combat) fn try_cycle_practice_target_bot(
        &mut self,
        player_pos: [f64; 3],
        tick: u32,
    ) {
        let Some(target) = self.services().practice_target_bot.as_ref() else {
            return;
        };
        if target.heroes.len() <= 1 || tick < target.cooldown_until_tick {
            return;
        }
        let dist = (player_pos[0] - target.position[0])
            .hypot(player_pos[1] - target.position[1])
            .hypot(player_pos[2] - target.position[2]);
        if dist > 7.5 {
            return;
        }
        let next_index = (target.index + 1) % target.heroes.len();
        self.swap_practice_target_index(next_index, tick);
    }

    pub(in crate::game_combat) fn swap_practice_target_index(
        &mut self,
        next_index: usize,
        tick: u32,
    ) -> bool {
        let Some((old_wire, hero, body, name, pools, position, yaw)) = self
            .services()
            .practice_target_bot
            .as_ref()
            .and_then(|target| {
                let (hero, body, name, pools) = target.heroes.get(next_index)?.clone();
                Some((
                    target.entity,
                    hero,
                    body,
                    name,
                    pools,
                    target.position,
                    target.yaw,
                ))
            })
        else {
            return false;
        };
        let new_wire = self.actors_index().next_bot;
        if let Err(error) = self.validate_bot_replacement_wire(new_wire) {
            orpheus_core::log_warn!("game_combat", "target replacement rejected: {error}");
            return false;
        }
        let Some(next_bot) = new_wire.checked_add(1) else {
            orpheus_core::log_warn!(
                "game_combat",
                "target replacement rejected: bot IDs exhausted"
            );
            return false;
        };
        if self.actors_index().by_wire.contains_key(&new_wire) {
            return false;
        }
        let Some((slot, _, &previous)) = self.actors_index().by_wire.get_full(&old_wire) else {
            return false;
        };
        let Some(old) = self.world.get::<BotState>(previous) else {
            return false;
        };
        if old.bot.entity != old_wire {
            return false;
        }
        let walk = self
            .spatial()
            .spatial_queries
            .as_ref()
            .and_then(|queries| queries.actor_movers.as_ref())
            .and_then(|movers| movers.for_body(body))
            .map_or_else(Default::default, crate::game_bots::BotWalk::from_settings);
        let mut bot = Bot::practice_target(
            new_wire,
            hero,
            body,
            name,
            pools.total(),
            position,
            yaw,
            walk,
            tick,
        );
        bot.slot = old.bot.slot;
        let vitals = pools.vitals();
        let update = match bot_create(&bot, Some(&vitals)) {
            Ok(update) => update,
            Err(error) => {
                orpheus_core::log_warn!(
                    "game_combat",
                    "target replacement rejected old={old_wire:08X} new={new_wire:08X}: {error}"
                );
                return false;
            }
        };
        static EMPTY_TAGS: std::sync::LazyLock<std::collections::BTreeSet<u64>> =
            std::sync::LazyLock::new(std::collections::BTreeSet::new);
        let base_target_tags =
            self.config()
                .script_graphs
                .as_ref()
                .map_or_else(Default::default, |(graphs, _)| {
                    let body_def = graphs
                        .bodies()
                        .get(&body)
                        .or_else(|| graphs.entity_body(body));
                    crate::script_init::TargetTagEffects::default().snapshot(Some(
                        body_def
                            .and_then(|def| def.target_tags.as_ref())
                            .unwrap_or(&EMPTY_TAGS),
                    ))
                });
        let mut state = BotState::new(bot, None);
        state.vitals = vitals;
        state.base_target_tags = base_target_tags;
        if let Some(catalog) = &self.config().stock_bots {
            state.stock_script = stock_bot::StockBotScript::start(
                catalog,
                &state.bot,
                tick,
                stock_bot::BodyEntry::Initial,
            );
            if let (Some(script), Some((_, frame))) = (
                state.stock_script.as_mut(),
                self.spatial().spatial_frame.as_ref(),
            ) {
                script.set_spatial_frame(Arc::clone(frame));
            }
        }
        let waits_for_presentation = state
            .stock_script
            .as_ref()
            .and_then(stock_bot::StockBotScript::projection)
            .is_some();
        if !self.world.despawn(previous) {
            return false;
        }
        let entity = self.world.spawn(state).id();
        let index = self.actors_index_mut();
        if index.by_wire.replace_index(slot, new_wire).is_err() {
            orpheus_core::log_warn!(
                "game_combat",
                "target replacement wire {new_wire:08X} collided during index commit"
            );
            return false;
        }
        let Some((_, entry)) = index.by_wire.get_index_mut(slot) else {
            return false;
        };
        *entry = entity;
        index.next_bot = next_bot;
        index.entity_registry.remove(old_wire);
        Arc::make_mut(&mut index.retired_entity_ids).insert(old_wire);
        index
            .entity_registry
            .register(new_wire, entity, crate::sim_ecs::CombatActorKind::StockBot);
        self.remove_actor_status(old_wire);
        self.retire_bot_resurrection(old_wire);
        self.retire_body_status_scripts(previous);
        if let Some(target) = self.services_mut().practice_target_bot.as_mut() {
            target.index = next_index;
            target.entity = new_wire;
            target.cooldown_until_tick = tick.saturating_add(31);
        }
        // The old body can still be waiting behind its predecessor's death
        // notice. A separate retire/create would bypass that peer's queue.
        self.events_mut().bot_replacements.push(BotReplacement {
            retired: old_wire,
            created: update,
            waits_for_presentation,
        });
        true
    }
}
