//! Dual-entity NPC (body + controller) StateScript host helpers on [`RoomScriptWorld`].
//!
//! Activated purely by component presence (`self.npc_pair().is_some()`), reading and
//! mutating `ScriptSubjectComponent`, `ScriptPoseComponent`, `ScriptVitalsComponent`,
//! `ScriptTagsAndModsComponent`, `ScriptNpcPairComponent`, and `ScriptEnvResource`.

use serde_json::Value as Json;

use super::RoomScriptWorld;
use crate::{
    pve_encounter::messages::{
        BOSS_INTRO_ENDED, BOSS_INTRO_STARTED, DefenderMessage, DefenderSighting, SIGHTING,
        SIGHTING_TAGS, SightingSource,
    },
    script_enemy::{EnemyDamage, LocalHealthChange, OutgoingDamageFilter, PairDelivery, PairInput},
    script_expr::{AngleQuery, BodyAngle, VelocityQuery},
    script_graph::asset_guid,
    script_init::{
        AiBehaviorRequest, BeamContact, MAX_INIT_WORK, PlayScript, RoomMessage, ScriptedMotion,
        Site,
    },
    script_wire::{Value, Variables},
    vitals::{NamedPoolLoss, PoolKind},
    world::GAME_MODE_ENTITY,
};

const MAX_LOCAL_HEALTH_CHANGES: usize = 64;

impl RoomScriptWorld<'_> {
    fn npc_record_local_health_change(
        &mut self,
        source: u32,
        delta: f64,
        killed: bool,
        named_pool_losses: Option<Vec<NamedPoolLoss>>,
    ) {
        if delta == 0.0 || !self.graphs().uses_host_health_events() {
            return;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return;
        };
        let changes = &mut npc.control_records.local_health_changes;
        if changes.len() < MAX_LOCAL_HEALTH_CHANGES {
            changes.push(LocalHealthChange {
                source,
                delta,
                killed,
                named_pool_losses,
            });
        }
    }

    fn npc_live_staff_source(&self, source: u32) -> bool {
        let Some(sub) = self.subject_comp() else {
            return false;
        };
        let Some(npc) = self.npc_pair() else {
            return false;
        };
        let team = sub.team.unwrap_or(0);
        npc.control_records
            .witch_staff_sources
            .contains_key(&source)
            && npc.roster.as_ref().is_some_and(|roster| {
                roster
                    .iter()
                    .any(|target| target.entity == source && target.alive && target.team == team)
            })
    }

    pub(super) fn npc_body_has_target_tag(&self, tag: u64) -> Option<bool> {
        let sub = self.subject_comp()?;
        if let Some(tags) = self.tags_mods() {
            if let Some(present) = tags.target_tag_effects.presence(tag) {
                return Some(present);
            }
        }
        let tags = self
            .graphs()
            .enemy_body(sub.body_definition)?
            .target_tags
            .as_ref()?;
        Some(tags.contains(&tag))
    }

    pub(super) fn npc_supports_static_model_protection(&self, site: Site) -> bool {
        let Some(sub) = self.subject_comp() else {
            return false;
        };
        site.entity == sub.entity
            && self.npc_pair().is_some()
            && self
                .graphs()
                .enemy_body(sub.body_definition)
                .is_some_and(|body| body.manager.is_some())
    }

    pub(super) fn npc_local_command_present(&self, site: Site) -> Option<bool> {
        let sub = self.subject_comp()?;
        (site.entity == sub.entity && self.npc_pair().is_some()).then_some(false)
    }

    pub(super) fn npc_has_dynamic_map_rigid_bodies(&self, site: Site) -> Option<bool> {
        let sub = self.subject_comp()?;
        (site.entity == sub.entity && crate::script_expr::valid_entity(site.entity))
            .then_some(false)
    }

    pub(super) fn npc_cap_horizontal_velocity(&mut self, site: Site, frame: u32, cap: f64) -> bool {
        let change = crate::mover::VelocityChange::HorizontalCap(cap);
        self.npc_queue_velocity_change(site, frame, change)
    }

    /// A live scene enemy accepts authored velocity operations at its own site.
    /// The consumer drains `control_records.velocity_changes` for every scene
    /// enemy each tick regardless of the room mode, so admission must not be
    /// mode-gated: a Junkenstein-only gate rejected the `STU_FF3471E9`
    /// velocity actions of played knockback status graphs (such as Doomfist
    /// Uppercut `0x0E7D`) on every non-Junkenstein scene enemy and aborted the
    /// whole status attach with `UnsupportedAction` (issue #217).
    pub(super) fn npc_admits_velocity_ops(&self, site: Site) -> bool {
        let Some(sub) = self.subject_comp() else {
            return false;
        };
        let dead = self
            .vitals_comp()
            .is_some_and(|v| v.vitals.death().is_some());
        site.entity == sub.entity && !dead
    }

    fn npc_queue_velocity_change(
        &mut self,
        site: Site,
        frame: u32,
        change: crate::mover::VelocityChange,
    ) -> bool {
        if !change.valid() || !self.npc_admits_velocity_ops(site) {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if npc.control_records.velocity_changes.len() >= MAX_INIT_WORK {
            return false;
        }
        npc.control_records
            .velocity_changes
            .push((frame.saturating_add(1), change));
        true
    }

    pub(super) fn npc_apply_velocity_impulse(
        &mut self,
        site: Site,
        frame: u32,
        vertical: f64,
        delta: [f64; 3],
    ) -> bool {
        self.npc_queue_velocity_change(
            site,
            frame,
            crate::mover::VelocityChange::VerticalImpulse { vertical, delta },
        )
    }

    pub(super) fn npc_edit_velocity(
        &mut self,
        site: Site,
        frame: u32,
        value: Value,
        cap: bool,
    ) -> bool {
        let change = match (value, cap) {
            (Value::Vector(velocity), false) => crate::mover::VelocityChange::SetVelocity(velocity),
            (Value::Float(cap), true) => crate::mover::VelocityChange::HorizontalCap(cap),
            _ => return false,
        };
        self.npc_queue_velocity_change(site, frame, change)
    }

    pub(super) fn npc_apply_velocity_ops(
        &mut self,
        site: Site,
        frame: u32,
        ops: &[crate::script_init::VelocityOp],
    ) -> bool {
        if !self.npc_admits_velocity_ops(site) {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        super::pose_and_motion::queue_velocity_ops(
            &mut npc.control_records.velocity_changes,
            ops,
            |change| (frame.saturating_add(1), change),
        )
    }

    pub(super) fn npc_queue_scripted_motion(
        &mut self,
        site: Site,
        frame: u32,
        motion: ScriptedMotion,
    ) -> Option<bool> {
        let body = self.subject_comp()?.entity;
        if site.entity != body || !crate::script_expr::valid_entity(site.entity) {
            return None;
        }
        let dead = self
            .vitals_comp()
            .is_some_and(|v| v.vitals.death().is_some());
        let npc = self.npc_pair_mut()?;
        if dead
            || npc.control_records.scripted_motion.len()
                >= super::components::MAX_SCRIPTED_MOTION_QUEUE
        {
            return Some(false);
        }
        npc.control_records
            .scripted_motion
            .push_back((frame, motion));
        Some(true)
    }

    pub(super) fn npc_summoner_beam_contact(&self, site: Site) -> Option<BeamContact> {
        let sub = self.subject_comp()?;
        if site.entity != sub.entity {
            return None;
        }
        let wide = self
            .graphs()
            .graph(site.graph)
            .and_then(|g| site.node.and_then(|pos| g.node(pos)))
            .and_then(|n| n.field(crate::schema::fields::ENTITY_FILTER_SOURCE))
            .is_some_and(|v| !v.is_null());
        Some(self.npc_pair()?.control_records.summoner_rays[usize::from(wide)])
    }

    pub(super) fn npc_summoner_beam_damage(
        &mut self,
        site: Site,
        target: u32,
        amount: f64,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        let [thin, wide] = npc.control_records.summoner_rays;
        if thin.entity.or(wide.entity) == Some(target) && !npc.control_records.room_boss_pause {
            npc.control_records.scripted_damage.push(EnemyDamage {
                impact: None,
                source: site.entity,
                target,
                amount,
            });
        }
        true
    }

    pub(super) fn npc_ruleset(&self, id: u32) -> Option<Value> {
        let sub = self.subject_comp()?;
        crate::body_ruleset::get(
            self.graphs(),
            self.mode(),
            sub.hero,
            crate::body_ruleset::ActorKind::Npc,
            id,
        )
    }

    pub(super) fn npc_objective_route_active(&self, site: Site) -> Option<bool> {
        let sub = self.subject_comp()?;
        if site.entity == sub.controller {
            self.npc_pair()?.control_records.objective_route_active
        } else {
            None
        }
    }

    pub(super) fn npc_request_corpse_retirement(
        &mut self,
        site: Site,
        entity: u32,
        phase_exit: bool,
    ) -> bool {
        let Some((body, controller)) = self.subject_comp().map(|s| (s.entity, s.controller)) else {
            return false;
        };
        let dead = self
            .vitals_comp()
            .is_some_and(|v| v.vitals.death().is_some());
        if site.entity != body || ![body, controller].contains(&entity) || (!phase_exit && !dead) {
            return false;
        }
        if let Some(npc) = self.npc_pair_mut() {
            npc.retirement_requested = true;
            true
        } else {
            false
        }
    }

    pub(super) fn npc_body_angle(&self, entity: u32, axis: BodyAngle) -> AngleQuery {
        if entity == 0 {
            return AngleQuery::Unbound;
        }
        let Some(sub) = self.subject_comp() else {
            return AngleQuery::Unavailable;
        };
        if entity != sub.entity {
            return AngleQuery::Unavailable;
        }
        let Some(pose) = self.pose() else {
            return AngleQuery::Unavailable;
        };
        AngleQuery::from_packed(match axis {
            BodyAngle::Yaw => pose.movement.yaw,
            BodyAngle::Pitch => pose.movement.pitch,
        })
    }

    pub(super) fn npc_entity_velocity(&self, entity: u32) -> VelocityQuery {
        if self.npc_pair().is_none() {
            return VelocityQuery::Unavailable;
        }
        if entity == 0 {
            return VelocityQuery::Unbound;
        }
        let Some(sub) = self.subject_comp() else {
            return VelocityQuery::Unavailable;
        };
        if entity == sub.entity {
            return self.pose().map_or(VelocityQuery::Unavailable, |p| {
                VelocityQuery::Present(p.movement.velocity)
            });
        }
        self.npc_pair()
            .and_then(|npc| npc.roster.as_ref())
            .and_then(|roster| roster.iter().find(|target| target.entity == entity))
            .and_then(|target| target.velocity)
            .map_or(VelocityQuery::Unavailable, VelocityQuery::Present)
    }

    pub(super) fn npc_known_position(&self, entity: u32) -> Option<[f64; 3]> {
        let sub = self.subject_comp()?;
        let npc = self.npc_pair()?;
        if entity == sub.entity {
            Some(self.pose()?.movement.position)
        } else if let Some(gate) = npc.gate.filter(|gate| gate.entity == entity) {
            Some(gate.position)
        } else if let Some(target) = npc
            .roster
            .as_ref()
            .and_then(|roster| roster.iter().find(|target| target.entity == entity))
        {
            Some(target.pose.feet)
        } else {
            npc.spawn_anchors.as_ref()?.position(entity)
        }
    }

    pub(super) fn npc_entity_exists(&self, entity: u32) -> Option<bool> {
        if self.env().retired_entities.contains(&entity) {
            return Some(false);
        }
        let sub = self.subject_comp()?;
        (entity == sub.controller
            || entity == GAME_MODE_ENTITY
            || self.npc_known_position(entity).is_some())
        .then_some(true)
    }

    pub(super) fn npc_emit_contact_effect(&self, site: Site, source: u32, targets: &[u32]) -> bool {
        let Some(sub) = self.subject_comp() else {
            return false;
        };
        site.entity == sub.entity
            && source == sub.entity
            && targets
                .iter()
                .all(|target| self.npc_known_position(*target).is_some())
    }

    pub(super) fn npc_entity_team(&self, entity: u32) -> Option<i8> {
        if self.env().retired_entities.contains(&entity) {
            return Some(-1);
        }
        let sub = self.subject_comp()?;
        if entity == sub.entity {
            i8::try_from(sub.team?).ok()
        } else {
            self.npc_pair()?
                .roster
                .as_ref()?
                .iter()
                .find(|target| target.entity == entity)
                .and_then(|target| i8::try_from(target.team).ok())
        }
    }

    pub(super) fn npc_team_members(&self, team: u8) -> Option<u32> {
        let npc = self.npc_pair()?;
        Some(if team == 0 {
            npc.control_records.defenders.len() as u32
        } else {
            0
        })
    }

    pub(super) fn npc_self_damage(&mut self, site: Site, amount: f64) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body {
            return false;
        }
        let now_secs = self.env().now_secs;
        let frame = self.env().frame;
        let Some(vitals) = self.vitals_comp_mut() else {
            return false;
        };
        let result = vitals.vitals.damage(
            amount,
            crate::vitals::Death {
                time: now_secs,
                frame,
                killer: body,
            },
        );
        self.npc_record_local_health_change(
            body,
            -result.dealt,
            result.killed,
            Some(result.named_pool_losses),
        );
        true
    }

    pub(super) fn npc_recharge_shields(&mut self, site: Site, amount: f64) -> bool {
        if !self.npc_supports_static_model_protection(site) || !amount.is_finite() || amount < 0.0 {
            return false;
        }
        if let Some(v) = self.vitals_comp_mut() {
            v.vitals.recharge_shields(amount);
            true
        } else {
            false
        }
    }

    pub(super) fn npc_explosion_damage(&mut self, site: Site, target: u32, amount: f64) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if site.entity != body
            || !npc.roster.as_ref().is_some_and(|roster| {
                roster
                    .iter()
                    .any(|candidate| candidate.entity == target && candidate.alive)
            })
        {
            return false;
        }
        npc.control_records.scripted_damage.push(EnemyDamage {
            impact: None,
            source: site.entity,
            target,
            amount,
        });
        true
    }

    pub(super) fn npc_tracked_targets(
        &self,
        site: Site,
        origin: u32,
        offset: [f64; 3],
        radius: f64,
        filter: &Json,
    ) -> Option<Vec<u32>> {
        let sub = self.subject_comp()?;
        if site.entity != sub.entity {
            return None;
        }
        if origin == 0 {
            let hostile_flag = filter
                .get(crate::schema::fields::ENTITY_FILTER_CATEGORY)
                .and_then(Json::as_u64)
                .unwrap_or(0);
            let is_hostile_filter = ((hostile_flag & 1) != 0 && (hostile_flag & 2) == 0)
                || filter
                    .get(crate::schema::fields::ENTITY_FILTER_RELATION)
                    .and_then(Json::as_u64)
                    == Some(2);
            if !is_hostile_filter {
                return self.npc_witch_staff_targets(site, radius);
            }
            return None;
        }
        if origin != sub.entity {
            return None;
        }
        if filter
            .get(crate::schema::fields::ENTITY_FILTER_ALIVE_MASK)
            .and_then(Json::as_u64)
            == Some(0x80)
        {
            return Some(Vec::new());
        }
        let pos = self.pose()?.movement.position;
        let center: [f64; 3] =
            std::array::from_fn(|axis| f64::from((pos[axis] + offset[axis]) as f32));
        let mut targets = Vec::new();
        for target in self.npc_pair()?.roster.as_ref()?.iter() {
            if target.entity == origin
                || target
                    .pose
                    .feet
                    .iter()
                    .zip(center)
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f64>()
                    .sqrt()
                    > radius
            {
                continue;
            }
            if target.alive {
                targets.push(target.entity);
            }
        }
        Some(targets)
    }

    pub(super) fn npc_witch_staff_targets(&self, site: Site, radius: f64) -> Option<Vec<u32>> {
        let sub = self.subject_comp()?;
        if site.entity != sub.entity {
            return None;
        }
        let npc = self.npc_pair()?;
        Some(
            npc.control_records
                .witch_ally
                .filter(|_| {
                    npc.control_records
                        .witch_target_distance
                        .is_some_and(|distance| distance <= radius)
                })
                .into_iter()
                .collect(),
        )
    }

    pub(super) fn npc_set_witch_staff_effect(
        &mut self,
        site: Site,
        effect: Option<(u32, f64)>,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body {
            return false;
        }
        if let Some(npc) = self.npc_pair_mut() {
            npc.control_records.witch_staff_effect = effect;
            true
        } else {
            false
        }
    }

    pub(super) fn npc_heal_from_witch_staff(
        &mut self,
        site: Site,
        source: u32,
        amount: f64,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body || site.entity == source || self.npc_pair().is_none() {
            return false;
        }
        let paused = self
            .npc_pair()
            .is_some_and(|npc| npc.control_records.room_boss_pause);
        if !paused && self.npc_live_staff_source(source) {
            if let Some(v) = self.vitals_comp_mut() {
                let healed = v.vitals.heal(amount);
                self.npc_record_local_health_change(source, healed, false, None);
            }
        }
        true
    }

    pub(super) fn npc_combat_targets(&self, site: Site, config: &Json) -> Option<Vec<u32>> {
        let sub = self.subject_comp()?;
        if site.entity != sub.entity || self.npc_pair().is_none() {
            return None;
        }
        let primary = &config[crate::schema::fields::ENTITY_FILTER_OWNER_MODE];
        let tag_filter = crate::script_expr::target_tag_config(primary).is_some()
            && config["m_filter"][crate::schema::fields::ENTITY_FILTER_OWNER_MODE].is_null();
        let team_filter = primary.is_null()
            && config["m_filter"][crate::schema::fields::ENTITY_FILTER_RELATION] == 1
            && config["m_filter"][crate::schema::fields::ENTITY_FILTER_CATEGORY] == 4;
        if !tag_filter && !team_filter {
            return None;
        }
        Some(
            self.npc_pair()?
                .roster
                .as_ref()?
                .iter()
                .map(|target| target.entity)
                .collect(),
        )
    }

    pub(super) fn npc_static_target(&self, tag: u64) -> Option<u32> {
        let npc = self.npc_pair()?;
        if tag == crate::scene_assets::JunkensteinGate::TAG {
            return npc.gate.map(|gate| gate.entity);
        }
        let &[entity] = npc.spawn_anchors.as_ref()?.targets(tag)? else {
            return None;
        };
        Some(entity)
    }

    pub(super) fn npc_route_game_message(
        &mut self,
        site: Site,
        message: u64,
        parameters: &Variables,
    ) -> bool {
        if !parameters.is_empty() {
            return false;
        }
        let Some(request) = DefenderMessage::authored(site, message) else {
            return false;
        };
        let Some((body, controller)) = self.subject_comp().map(|s| (s.entity, s.controller)) else {
            return false;
        };
        if site.entity != body || self.npc_pair().is_none() {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if npc.control_records.defender_messages.len() >= MAX_INIT_WORK
            || (message == BOSS_INTRO_ENDED && npc.messages.len() >= MAX_INIT_WORK)
        {
            return false;
        }
        npc.control_records.defender_messages.push(request);
        if message == BOSS_INTRO_ENDED {
            npc.messages.push_back(PairDelivery {
                target: controller,
                input: PairInput::Message {
                    sender: site.entity,
                    message,
                    parameters: Variables::new(),
                    required_graph: None,
                },
            });
        }
        true
    }

    fn npc_queue_defender_sighting(
        &mut self,
        site: Site,
        target: u32,
        message: u64,
        parameters: &Variables,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if self.npc_pair().is_none() || site.entity != body || message != SIGHTING {
            return false;
        }
        let contains = self
            .npc_pair()
            .is_some_and(|npc| npc.control_records.defenders.contains(&target));
        if !contains {
            return false;
        }
        let full = self
            .npc_pair()
            .is_some_and(|npc| npc.control_records.sightings.len() >= MAX_INIT_WORK);
        if full {
            return false;
        }
        let tags = SIGHTING_TAGS.map(|tag| self.npc_has_target_tag(site, site.entity, tag));
        let filter_flags = self.npc_entity_filter_flags(site.entity);
        let position = self.pose().map_or([0.0; 3], |p| p.movement.position);
        if let Some(npc) = self.npc_pair_mut() {
            npc.control_records.sightings.push(DefenderSighting {
                target,
                source: SightingSource {
                    entity: site.entity,
                    position,
                    tags,
                    filter_flags,
                },
                parameters: parameters.clone(),
            });
            return true;
        }
        false
    }

    pub(super) fn npc_send_message(
        &mut self,
        site: Site,
        target: u32,
        message: u64,
        parameters: &Variables,
    ) -> bool {
        let Some((body, controller)) = self.subject_comp().map(|s| (s.entity, s.controller)) else {
            return false;
        };
        let is_junk = self.npc_pair().is_some();
        if (site.entity, target, message) == (body, GAME_MODE_ENTITY, BOSS_INTRO_STARTED)
            && is_junk
            && parameters.len() == 1
            && parameters.get(&8) == Some(&Value::Entity(site.entity))
        {
            if let Some(npc) = self.npc_pair_mut() {
                if npc.control_records.boss_intro_starts.len() < MAX_INIT_WORK {
                    npc.control_records
                        .boss_intro_starts
                        .push(parameters.clone());
                    return true;
                }
            }
        }
        if message == crate::pve_encounter::messages::FLASHBANG_HIT
            && site.entity == body
            && is_junk
            && self
                .npc_pair()
                .is_some_and(|npc| npc.control_records.defenders.contains(&target))
        {
            let Some(npc) = self.npc_pair_mut() else {
                return false;
            };
            if npc.control_records.defender_messages.len() >= MAX_INIT_WORK {
                return false;
            }
            if let Some(request) = DefenderMessage::flashbang(site, target, parameters) {
                npc.control_records.defender_messages.push(request);
                return true;
            }
        }
        let valid_target = [body, controller, GAME_MODE_ENTITY].contains(&target)
            || self
                .npc_pair()
                .is_some_and(|npc| npc.gate.is_some_and(|gate| gate.entity == target));
        if valid_target {
            let Some(npc) = self.npc_pair_mut() else {
                return false;
            };
            if npc.messages.len() >= MAX_INIT_WORK {
                return false;
            }
            npc.messages.push_back(PairDelivery {
                target,
                input: PairInput::Message {
                    sender: site.entity,
                    message,
                    parameters: parameters.clone(),
                    required_graph: None,
                },
            });
            return true;
        }
        if self.npc_queue_defender_sighting(site, target, message, parameters) {
            return true;
        }
        if message == SIGHTING
            && site.entity == body
            && self
                .npc_pair()
                .is_some_and(|npc| npc.control_records.defenders.contains(&target))
        {
            return false;
        }
        // Mirror OpenWatch's BodyWorld.SendMessage delegation: non-partner
        // cross-actor messages route through the room's bounded message queue,
        // which rejects unknown/non-receiving targets and queue overflow.
        // Provenance: OpenWatch internal/game/script/driver/world.go:1032
        // (BodyWorld.SendMessage) adapted to EURYDICE's bounded
        // RoomScriptRequests queue and loud failure contract.
        self.npc_queue_room_message(
            site,
            target,
            RoomMessage {
                id: message,
                parameters: parameters.clone(),
            },
        )
    }

    pub(super) fn npc_play_script(
        &mut self,
        caller: Site,
        target: u32,
        request: PlayScript,
    ) -> bool {
        let Some((body, controller)) = self.subject_comp().map(|s| (s.entity, s.controller)) else {
            return false;
        };
        if (caller.entity, target) != (controller, body) || self.npc_pair().is_none() {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if npc.messages.len() >= MAX_INIT_WORK {
            return false;
        }
        npc.messages.push_back(PairDelivery {
            target,
            input: PairInput::PlayScript { caller, request },
        });
        true
    }

    pub(super) fn npc_ai_behavior_request(
        &mut self,
        site: Site,
        record: AiBehaviorRequest,
        active: bool,
    ) -> Option<bool> {
        let controller = self.subject_comp()?.controller;
        if site.entity != controller {
            return None;
        }
        let key = (site.entity, site.instance, site.node?);
        let npc = self.npc_pair_mut()?;
        if !active {
            npc.behavior_records.shift_remove(&key);
            return Some(true);
        }
        if let Some(previous) = npc.behavior_records.get_mut(&key) {
            *previous = record;
            return Some(true);
        }
        let previous = std::mem::take(&mut npc.behavior_records);
        let mut following = Vec::new();
        for (k, other) in previous {
            if record.priority > other.priority
                || (record.prefer_later && record.priority == other.priority)
            {
                following.push((k, other));
            } else {
                npc.behavior_records.insert(k, other);
            }
        }
        npc.behavior_records.insert(key, record);
        npc.behavior_records.extend(following);
        Some(true)
    }

    pub(super) fn npc_entity_hero(&self, site: Site, target: u32) -> Option<u64> {
        let sub = self.subject_comp()?;
        (target == sub.entity && [sub.entity, sub.controller].contains(&site.entity))
            .then_some(sub.hero)
    }

    pub(super) fn npc_entity_definition(&self, site: Site, target: u32) -> Option<u64> {
        let sub = self.subject_comp()?;
        let npc = self.npc_pair()?;
        if ![sub.entity, sub.controller].contains(&site.entity) {
            return None;
        }
        if target == sub.entity {
            Some(sub.body_definition)
        } else if target == sub.controller {
            Some(npc.controller_definition)
        } else {
            None
        }
    }

    pub(super) fn npc_entity_health(
        &self,
        site: Site,
        target: u32,
        kind: Option<PoolKind>,
        maximum: bool,
    ) -> Option<f64> {
        let sub = self.subject_comp()?;
        let npc = self.npc_pair()?;
        if let Some(source) = npc.control_records.witch_staff_sources.get(&target) {
            let pool = match kind? {
                PoolKind::Health => 0,
                PoolKind::Armour => 1,
                PoolKind::Shields => return None,
            };
            return Some(if maximum {
                source.capacity[pool]
            } else {
                source.health[pool]
            });
        }
        (target == sub.entity && [sub.entity, sub.controller].contains(&site.entity))
            .then(|| self.vitals_comp().map(|v| v.vitals.amount(kind, maximum)))
            .flatten()
    }

    pub(super) fn npc_body_display_name(&self, entity: u32) -> Option<String> {
        Some(
            self.npc_pair()?
                .control_records
                .witch_staff_sources
                .get(&entity)?
                .name
                .clone(),
        )
    }

    pub(super) fn npc_set_encounter_model_enabled(&mut self, site: Site, enabled: bool) -> bool {
        const MASK: u64 = (1 << 45) | (1 << 15);
        if !self.npc_supports_static_model_protection(site) {
            return false;
        }
        if let Some(npc) = self.npc_pair_mut() {
            if enabled {
                npc.control_records.model_flags &= !MASK;
            } else {
                npc.control_records.model_flags |= MASK;
            }
            true
        } else {
            false
        }
    }

    pub(super) fn npc_set_captured_aim_lock(
        &mut self,
        site: Site,
        degrees: Option<[f64; 2]>,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body || self.npc_pair().is_none() {
            return false;
        }
        let aim = if let Some(degrees) = degrees {
            let Some(aim) = crate::linked_aim::unparented_lock(degrees) else {
                return false;
            };
            Some(aim)
        } else {
            None
        };
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if let Some(aim) = aim {
            npc.control_records.cinematic_aim.insert(site, aim);
        } else {
            npc.control_records.cinematic_aim.shift_remove(&site);
        }
        true
    }

    pub(super) fn npc_set_cinematic_aim_lock(&mut self, site: Site, active: bool) -> bool {
        if !self.npc_supports_static_model_protection(site) {
            return false;
        }
        let aim = self.pose().map(|p| [p.movement.yaw, p.movement.pitch]);
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if active {
            if let Some(aim) = aim {
                npc.control_records.cinematic_aim.insert(site, aim);
            }
        } else {
            npc.control_records.cinematic_aim.shift_remove(&site);
        }
        true
    }

    pub(super) fn npc_set_same_team_contact_suppressed(
        &mut self,
        site: Site,
        suppressed: bool,
    ) -> bool {
        if !self.npc_supports_static_model_protection(site) {
            return false;
        }
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if suppressed {
            npc.control_records
                .same_team_contact_suppressions
                .insert(site);
        } else {
            npc.control_records
                .same_team_contact_suppressions
                .remove(&site);
        }
        true
    }

    pub(super) fn npc_set_outgoing_damage_filter(
        &mut self,
        site: Site,
        adjustment: Option<f64>,
    ) -> bool {
        let Some(body) = self.subject_comp().map(|s| s.entity) else {
            return false;
        };
        if site.entity != body {
            return false;
        }
        let filter = if let Some(adjustment) = adjustment {
            let excluded_tags = match self
                .graphs()
                .graph(site.graph)
                .and_then(|graph| site.node.and_then(|pos| graph.node(pos)))
                .and_then(|node| node.field(crate::schema::fields::AMP_MATRIX_PARAM_B))
            {
                Some(Json::Array(tags)) => {
                    let Some(parsed) = tags
                        .iter()
                        .map(|tag| asset_guid(tag).filter(|&guid| guid != 0))
                        .collect::<Option<Vec<_>>>()
                    else {
                        return false;
                    };
                    parsed
                }
                None | Some(Json::Null) => Vec::new(),
                Some(_) => return false,
            };
            Some(OutgoingDamageFilter {
                adjustment,
                excluded_tags,
            })
        } else {
            None
        };
        let Some(npc) = self.npc_pair_mut() else {
            return false;
        };
        if let Some(filter) = filter {
            npc.control_records
                .outgoing_damage_filters
                .insert(site, filter);
        } else {
            npc.control_records
                .outgoing_damage_filters
                .shift_remove(&site);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, sync::Arc};

    use bevy_ecs::entity::Entity;
    use indexmap::IndexMap;

    use super::*;
    use crate::{
        game_combat::RoomSpatialFrame,
        pve_encounter::messages::FLASHBANG_HIT,
        room_script_world::{
            RoomScriptWorld,
            components::{
                ScriptEnvResource, ScriptNpcPairComponent, ScriptPoseComponent,
                ScriptSubjectComponent,
            },
        },
        script_enemy::AiControlRecords,
        script_graph::GraphStore,
        script_init::WorldMessaging,
    };

    const NPC_BODY: u32 = 0x4000_0301;
    const NPC_CTRL: u32 = 0xa000_0301;
    const OTHER_ACTOR: u32 = 0x4000_0401;
    const NON_RECEIVER: u32 = 0x4000_0402;
    const UNKNOWN_ACTOR: u32 = 0x4000_0999;
    const GENERIC_STATUS_MSG: u64 = 0x0240_0000_0000_0099;

    fn empty_graphs() -> Arc<GraphStore> {
        Arc::new(
            GraphStore::from_json(br#"{"version":1,"missing":[],"bodies":{},"graphs":[]}"#)
                .unwrap(),
        )
    }

    fn body_site() -> Site {
        Site {
            entity: NPC_BODY,
            instance: 1,
            graph: 0x0001,
            node: Some(2),
        }
    }

    fn controller_site() -> Site {
        Site {
            entity: NPC_CTRL,
            instance: 1,
            graph: 0x0001,
            node: Some(2),
        }
    }

    fn spawn_npc_world(
        frame: Option<Arc<RoomSpatialFrame>>,
        npc: ScriptNpcPairComponent,
    ) -> (bevy_ecs::world::World, Entity) {
        let mut ecs = bevy_ecs::world::World::new();
        let mut env = ScriptEnvResource::new(empty_graphs(), 0);
        env.spatial_frame = frame;
        ecs.insert_resource(env);
        let subject = ecs
            .spawn((
                ScriptSubjectComponent {
                    entity: NPC_BODY,
                    controller: NPC_CTRL,
                    ..Default::default()
                },
                ScriptPoseComponent::default(),
                npc,
            ))
            .id();
        (ecs, subject)
    }

    fn make_npc_pair() -> ScriptNpcPairComponent {
        ScriptNpcPairComponent {
            controller_definition: 0,
            skin: None,
            gate: None,
            roster: None,
            spawn_anchors: None,
            game_params: None,
            body_variables: Variables::new(),
            controller_variables: Variables::new(),
            control_records: AiControlRecords::default(),
            behavior_records: IndexMap::new(),
            messages: VecDeque::new(),
            retirement_requested: false,
        }
    }

    fn test_frame() -> Arc<RoomSpatialFrame> {
        Arc::new(RoomSpatialFrame::for_message_routing_test(&[
            (OTHER_ACTOR, Entity::from_raw(10), true),
            (NON_RECEIVER, Entity::from_raw(11), false),
        ]))
    }

    #[test]
    fn npc_send_message_routes_cross_actor_status_message_through_room_queue() {
        let (mut ecs, subject) = spawn_npc_world(Some(test_frame()), make_npc_pair());
        let mut params = Variables::new();
        params.insert(8, Value::Entity(NPC_BODY));

        let delivered = {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            world.send_message(body_site(), OTHER_ACTOR, GENERIC_STATUS_MSG, &params)
        };
        assert!(delivered);

        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert!(npc.messages.is_empty());
        assert_eq!(npc.control_records.script_requests.take().len(), 1);
    }

    #[test]
    fn npc_send_message_rejects_invalid_and_non_receiving_targets() {
        let params = Variables::new();
        let (mut ecs, subject) = spawn_npc_world(Some(test_frame()), make_npc_pair());
        {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            assert!(!world.send_message(body_site(), UNKNOWN_ACTOR, GENERIC_STATUS_MSG, &params));
            assert!(!world.send_message(body_site(), NON_RECEIVER, GENERIC_STATUS_MSG, &params));
            assert!(!world.send_message(body_site(), OTHER_ACTOR, 0, &params));
            assert!(!world.send_message(
                controller_site(),
                OTHER_ACTOR,
                GENERIC_STATUS_MSG,
                &params
            ));
        }
        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert!(npc.messages.is_empty());
        assert_eq!(npc.control_records.script_requests.take().len(), 0);

        // Missing spatial frame also rejects external cross-actor delivery.
        let (mut ecs_no_frame, subject_no_frame) = spawn_npc_world(None, make_npc_pair());
        let delivered = {
            let mut world = RoomScriptWorld::new(&mut ecs_no_frame, subject_no_frame);
            world.send_message(body_site(), OTHER_ACTOR, GENERIC_STATUS_MSG, &params)
        };
        assert!(!delivered);
    }

    #[test]
    fn npc_send_message_rejects_room_queue_overflow() {
        let frame = test_frame();
        let mut npc = make_npc_pair();
        let mut filled = 0usize;
        while npc.control_records.script_requests.queue_message(
            &frame,
            OTHER_ACTOR,
            RoomMessage {
                id: GENERIC_STATUS_MSG,
                parameters: Variables::new(),
            },
        ) {
            filled += 1;
        }
        assert!(filled > 0);

        let (mut ecs, subject) = spawn_npc_world(Some(frame), npc);
        let delivered = {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            world.send_message(
                body_site(),
                OTHER_ACTOR,
                GENERIC_STATUS_MSG,
                &Variables::new(),
            )
        };
        assert!(!delivered);
        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert_eq!(npc.control_records.script_requests.take().len(), filled);
    }

    #[test]
    fn npc_send_message_rejects_pair_queue_overflow_without_falling_through() {
        let mut npc = make_npc_pair();
        for _ in 0..MAX_INIT_WORK {
            npc.messages.push_back(PairDelivery {
                target: NPC_CTRL,
                input: PairInput::Message {
                    sender: NPC_BODY,
                    message: GENERIC_STATUS_MSG,
                    parameters: Variables::new(),
                    required_graph: None,
                },
            });
        }
        let (mut ecs, subject) = spawn_npc_world(Some(test_frame()), npc);
        let delivered = {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            world.send_message(body_site(), NPC_CTRL, GENERIC_STATUS_MSG, &Variables::new())
        };
        assert!(!delivered);
        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert_eq!(npc.messages.len(), MAX_INIT_WORK);
        assert_eq!(npc.control_records.script_requests.take().len(), 0);
    }

    #[test]
    fn npc_send_message_rejects_defender_sighting_overflow_without_falling_through() {
        let mut npc = make_npc_pair();
        npc.control_records.defenders = Arc::from([OTHER_ACTOR]);
        for _ in 0..MAX_INIT_WORK {
            npc.control_records.sightings.push(DefenderSighting {
                target: OTHER_ACTOR,
                source: SightingSource {
                    entity: NPC_BODY,
                    position: [0.0; 3],
                    tags: [None; SIGHTING_TAGS.len()],
                    filter_flags: None,
                },
                parameters: Variables::new(),
            });
        }
        let (mut ecs, subject) = spawn_npc_world(Some(test_frame()), npc);
        let delivered = {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            world.send_message(body_site(), OTHER_ACTOR, SIGHTING, &Variables::new())
        };
        assert!(!delivered);
        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert_eq!(npc.control_records.sightings.len(), MAX_INIT_WORK);
        assert_eq!(npc.control_records.script_requests.take().len(), 0);
    }

    #[test]
    fn npc_send_message_preserves_boss_intro_started_and_flashbang_hit_guards() {
        let mut npc = make_npc_pair();
        npc.control_records.defenders = Arc::from([OTHER_ACTOR]);
        let (mut ecs, subject) = spawn_npc_world(Some(test_frame()), npc);

        let mut boss_params = Variables::new();
        boss_params.insert(8, Value::Entity(NPC_BODY));
        let mut flashbang_params = Variables::new();
        flashbang_params.insert(0x2b, Value::Bool(true));

        {
            let mut world = RoomScriptWorld::new(&mut ecs, subject);
            assert!(world.send_message(
                body_site(),
                GAME_MODE_ENTITY,
                BOSS_INTRO_STARTED,
                &boss_params
            ));
            assert!(world.send_message(body_site(), OTHER_ACTOR, FLASHBANG_HIT, &flashbang_params));
            // Malformed BOSS_INTRO_STARTED stays on the pair queue.
            assert!(world.send_message(
                body_site(),
                GAME_MODE_ENTITY,
                BOSS_INTRO_STARTED,
                &Variables::new()
            ));
        }

        let mut npc = ecs.get::<ScriptNpcPairComponent>(subject).unwrap().clone();
        assert_eq!(npc.control_records.boss_intro_starts.len(), 1);
        assert_eq!(npc.control_records.defender_messages.len(), 1);
        assert_eq!(npc.messages.len(), 1);
        assert_eq!(npc.control_records.script_requests.take().len(), 0);
    }
}
