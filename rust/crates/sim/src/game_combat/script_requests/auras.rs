//! Generation-bound admission of continuous recipient effects.

use super::{
    Entity, MAX_BODY_SCRIPT_REQUESTS, RoomScriptRequest, RoomScriptRequests, RoomScriptTarget,
    RoomSpatialFrame, ScriptEffect,
};
use crate::{script_init::Site, script_wire::Variables};

impl RoomScriptTarget {
    pub(super) fn accepts_status_script(&self) -> bool {
        self.messages && self.candidate_index.is_some()
    }
}

/// Only bodies admitted by the room outbox belong here. A wire can be
/// reused between samples while its previous status is being retired.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct AuraRecipients {
    effect: u64,
    bodies: Vec<(u32, Entity)>,
}

impl AuraRecipients {
    pub(crate) fn sample(frame: Option<&RoomSpatialFrame>, targets: &[u32], effect: u64) -> Self {
        let mut bodies = Vec::new();
        if let Some(frame) = frame {
            for &wire in targets {
                let Some(target) = frame.script_targets.get(&wire) else {
                    continue;
                };
                let body = (wire, target.entity);
                if crate::script_expr::valid_entity(wire)
                    && target.accepts_status_script()
                    && !bodies.contains(&body)
                {
                    bodies.push(body);
                }
            }
        }
        Self { effect, bodies }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bodies.is_empty()
    }
}

impl RoomScriptRequests {
    /// Stage the entire transition before publishing any part. Retirements
    /// carry the original admitted body even if this frame has no such wire.
    pub(crate) fn queue_aura_transition(
        &mut self,
        frame: Option<&RoomSpatialFrame>,
        site: Site,
        previous: &AuraRecipients,
        next: &AuraRecipients,
        parameters: &Variables,
    ) -> bool {
        let changed = previous.effect != next.effect;
        let mut staged = Self::default();
        let capacity = MAX_BODY_SCRIPT_REQUESTS.saturating_sub(self.work_len());
        for &(wire, entity) in &previous.bodies {
            if !changed && next.bodies.contains(&(wire, entity)) {
                continue;
            }
            if staged.0.len() >= capacity {
                return false;
            }
            if let Some(frame) = frame.filter(|f| {
                f.script_targets
                    .get(&wire)
                    .is_some_and(|target| target.entity == entity && target.accepts_status_script())
            }) {
                if !staged.queue_detach_aura_status(frame, wire, site, previous.effect) {
                    return false;
                }
            } else {
                // A death or replacement can remove a previously admitted
                // body from the live query. Never re-key its withdrawal to
                // the new occupant. Settlement checks this exact generation.
                staged.0.push(RoomScriptRequest {
                    wire,
                    entity,
                    instigator: None,
                    message_sender: None,
                    effect: ScriptEffect::DetachAuraStatus {
                        site,
                        effect: previous.effect,
                    },
                    projectile_amplification: None,
                });
            }
        }
        for &(wire, entity) in &next.bodies {
            if !changed && previous.bodies.contains(&(wire, entity)) {
                continue;
            }
            if staged.0.len() >= capacity {
                return false;
            }
            let Some(frame) = frame else { return false };
            if frame.body_generation(wire) != Some(entity.to_bits())
                || !staged.queue_attach_aura_status(
                    frame,
                    wire,
                    site,
                    next.effect,
                    parameters.clone(),
                )
            {
                return false;
            }
        }
        self.0.extend(staged.0);
        true
    }
}
