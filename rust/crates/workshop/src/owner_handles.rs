//! Last-created values belong to the event player (or to the global rule context).
//! The id namespace is shared so that saved ids still address exactly one object.

use crate::{
    ast::WorkshopExpr,
    vm::{EvalContext, WorkshopEffect, WorkshopValue, WorkshopVm},
};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LastCreated {
    pub(crate) entity: u32,
    pub(crate) text: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Icon,
    Effect,
    WorldText,
    WorldProgress,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Created {
    pub(crate) owner: Option<u32>,
    kind: Kind,
}

fn withdraw_frozen_viewer(expr: &mut WorkshopExpr, player: u32) {
    if let WorkshopExpr::Const(value) = expr {
        match value.as_mut() {
            WorkshopValue::Array(items) => items.retain(|v| v.as_entity() != Some(player)),
            WorkshopValue::Entity(id) if *id == player => **value = WorkshopValue::Null,
            _ => {}
        }
    }
}

impl WorkshopVm {
    pub(crate) fn last_created(&self, owner: Option<u32>) -> LastCreated {
        self.latest.get(&owner).copied().unwrap_or_default()
    }

    pub(crate) fn allocate_handle(&mut self) -> Option<u32> {
        let id = self.next_entity_id;
        self.next_entity_id = id.checked_add(1)?;
        Some(id)
    }

    fn forget_handle(&mut self, owner: Option<u32>, id: u32) {
        if let Some(last) = self.latest.get_mut(&owner) {
            if last.entity == id {
                last.entity = 0;
            }
            if last.text == id {
                last.text = 0;
            }
        }
    }

    pub(crate) fn remove_hud(&mut self, id: u32) -> bool {
        if self.hud_texts.remove(&id).is_none() {
            return false;
        }
        if let Some(source) = self.hud_sources.remove(&id) {
            self.forget_handle(source.event_player, id);
        }
        self.hud_views.retain(|view| view.id != id);
        true
    }

    pub(crate) fn remove_mark(&mut self, id: u32, effects: &mut Vec<WorkshopEffect>) {
        if let Some(created) = self.created_entities.remove(&id) {
            self.forget_handle(created.owner, id);
            self.mark_sources.remove(&id);
            self.mark_views.retain(|view| view.id != id);
            effects.push(WorkshopEffect::DestroyWorkshopEntity { id });
        }
    }

    pub(crate) fn execute_entity_action(
        &mut self,
        name: &str,
        args: &[WorkshopExpr],
        ctx: &EvalContext<'_>,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        let kind = match name {
            "create progress bar hud text" => {
                self.create_progress_hud(args, ctx, effects);
                return;
            }
            "destroy progress bar hud text" => {
                if let [id] = args {
                    self.destroy_hud(Some(id), true, ctx, effects);
                }
                return;
            }
            "destroy all progress bar hud text" => {
                self.destroy_hud(None, true, ctx, effects);
                return;
            }
            "create progress bar in-world text"
            | "destroy progress bar in-world text"
            | "destroy all progress bar in-world text" => Kind::WorldProgress,
            "create icon" | "destroy icon" | "destroy all icons" => Kind::Icon,
            "create effect" | "create beam effect" | "destroy effect" | "destroy all effects" => {
                Kind::Effect
            }
            "create in-world text" | "destroy in-world text" | "destroy all in-world text" => {
                Kind::WorldText
            }
            _ => return,
        };
        if name.starts_with("create ") {
            if self.created_entities.len() >= 128 {
                return;
            }
            let Some(id) = self.allocate_handle() else {
                return;
            };
            let values = args.iter().map(|arg| self.eval_expr(arg, ctx)).collect();
            self.track_mark(id, name, args, ctx);
            self.created_entities.insert(
                id,
                Created {
                    owner: ctx.event_player,
                    kind,
                },
            );
            let last = self.latest.entry(ctx.event_player).or_default();
            match kind {
                Kind::Icon | Kind::Effect => last.entity = id,
                Kind::WorldText | Kind::WorldProgress => last.text = id,
            }
            effects.push(WorkshopEffect::WorkshopEntity {
                id,
                name: name.to_owned(),
                args: values,
            });
        } else if name.starts_with("destroy all ") {
            let ids: Vec<_> = self
                .created_entities
                .iter()
                .filter_map(|(&id, created)| (created.kind == kind).then_some(id))
                .collect();
            for id in ids {
                self.remove_mark(id, effects);
            }
        } else if let Some(arg) = args.first() {
            let value = self.eval_expr(arg, ctx);
            let id = value
                .as_entity()
                .unwrap_or_else(|| value.as_f64().round().max(0.0) as u32);
            if self
                .created_entities
                .get(&id)
                .is_some_and(|created| created.kind == kind)
            {
                self.remove_mark(id, effects);
            }
        }
    }

    /// Drop the cached view synchronously with a real departure. The old rule
    /// context and its handles stay addressable through Player Left Match.
    pub fn withdraw_player_view(&mut self, player: u32) {
        self.eyes.retain(|(viewer, _)| *viewer != player);
        for source in self.mark_sources.values_mut() {
            withdraw_frozen_viewer(&mut source.visible_to, player);
        }
        for source in self.hud_sources.values_mut() {
            withdraw_frozen_viewer(&mut source.visible_to, player);
        }
        self.mark_views.retain_mut(|view| {
            view.audience.retain(|&viewer| viewer != player);
            !view.audience.is_empty()
                && self.mark_sources.get(&view.id).is_some_and(|source| {
                    source.event_player != Some(player) && !source.attached_to(player)
                })
        });
        self.hud_views.retain_mut(|view| {
            view.audience.retain(|&viewer| viewer != player);
            !view.audience.is_empty()
                && self
                    .hud_sources
                    .get(&view.id)
                    .is_some_and(|source| source.event_player != Some(player))
        });
    }

    /// The leaving rule can still use its own ids. Once it finishes, its waits must
    /// not resume under the next occupant of this player number.
    pub(crate) fn retire_presentations(&mut self, player: u32, effects: &mut Vec<WorkshopEffect>) {
        self.withdraw_player_view(player);
        let owner = Some(player);
        let marks: Vec<_> = self
            .created_entities
            .iter()
            .filter_map(|(&id, created)| {
                let attached = self
                    .mark_sources
                    .get(&id)
                    .is_some_and(|source| source.attached_to(player));
                (created.owner == owner || attached).then_some(id)
            })
            .collect();
        for id in marks {
            self.remove_mark(id, effects);
        }
        let hud: Vec<_> = self
            .hud_sources
            .iter()
            .filter_map(|(&id, source)| (source.event_player == owner).then_some(id))
            .collect();
        for id in hud {
            if self.remove_hud(id) {
                effects.push(WorkshopEffect::DestroyHudText { id });
            }
        }
        self.latest.remove(&owner);
        self.suspended.retain(|task| task.event_player != owner);
        self.ongoing_latched
            .retain(|&(_, entity), _| entity != player);
        self.player_vars.remove(&player);
        self.player_chases
            .retain(|(entity, _), _| *entity != player);
    }
}
