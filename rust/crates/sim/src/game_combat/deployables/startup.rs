//! Roll back actor-local host writes when a root or recipient script fails.

use bevy_ecs::{component::Component, entity::Entity, world::World};

use super::{RoomDeployable, RoomPet};
use crate::room_script_world::components::{
    ScriptEnvResource, ScriptPoseComponent, ScriptRequestsOutboxComponent, ScriptSubjectComponent,
    ScriptTagsAndModsComponent, ScriptVitalsComponent,
};

pub(in crate::game_combat) struct ActorScriptSnapshot {
    entity: Entity,
    env: Option<ScriptEnvResource>,
    subject: Option<ScriptSubjectComponent>,
    pose: Option<ScriptPoseComponent>,
    vitals: Option<ScriptVitalsComponent>,
    tags: Option<ScriptTagsAndModsComponent>,
    outbox: Option<ScriptRequestsOutboxComponent>,
    retirement: Option<bool>,
}

impl ActorScriptSnapshot {
    pub(in crate::game_combat) fn capture(world: &World, entity: Entity) -> Self {
        Self {
            entity,
            env: world.get_resource::<ScriptEnvResource>().cloned(),
            subject: world.get::<ScriptSubjectComponent>(entity).cloned(),
            pose: world.get::<ScriptPoseComponent>(entity).cloned(),
            vitals: world.get::<ScriptVitalsComponent>(entity).cloned(),
            tags: world.get::<ScriptTagsAndModsComponent>(entity).cloned(),
            outbox: world.get::<ScriptRequestsOutboxComponent>(entity).cloned(),
            retirement: world
                .get::<RoomPet>(entity)
                .map(|p| p.retirement_requested)
                .or_else(|| {
                    world
                        .get::<RoomDeployable>(entity)
                        .map(|d| d.retirement_requested)
                }),
        }
    }

    pub(in crate::game_combat) fn restore(self, world: &mut World) {
        if let Some(env) = self.env {
            world.insert_resource(env);
        } else {
            world.remove_resource::<ScriptEnvResource>();
        }
        // A newly spawned actor can continue without a VM. A retry on a live
        // actor must keep its earlier effects and any undrained requests.
        restore_component(world, self.entity, self.subject);
        restore_component(world, self.entity, self.pose);
        restore_component(world, self.entity, self.vitals);
        restore_component(world, self.entity, self.tags);
        restore_component(world, self.entity, self.outbox);
        if let Some(requested) = self.retirement {
            if let Some(mut pet) = world.get_mut::<RoomPet>(self.entity) {
                pet.retirement_requested = requested;
            } else if let Some(mut dep) = world.get_mut::<RoomDeployable>(self.entity) {
                dep.retirement_requested = requested;
            }
        }
    }
}

fn restore_component<T: Component>(world: &mut World, entity: Entity, previous: Option<T>) {
    if let Some(previous) = previous {
        world.entity_mut(entity).insert(previous);
    } else {
        world.entity_mut(entity).remove::<T>();
    }
}
