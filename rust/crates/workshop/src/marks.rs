//! World-space effects, beams and text as each player sees them.

use crate::{
    ast::WorkshopExpr,
    hud::{ProgressSource, WorkshopHudView, rgba, shown},
    vm::{EvalContext, WorkshopEffect, WorkshopValue, WorkshopVm},
    world::WorkshopWorldSnapshot,
};
use serde::Serialize;

/// One mark as its audience sees it now. A text has no effect name and radius zero.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkshopMarkView {
    pub id: u32,
    /// Entities of the players who see it.
    #[serde(skip)]
    pub audience: Vec<u32>,
    /// Lower-case effect name, `sphere` for one.
    pub effect: String,
    pub position: [f64; 3],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<[f64; 3]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub offscreen: bool,
    /// Filled percentage, absent for ordinary text, effects and icons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_color: Option<[u8; 4]>,
    pub radius: f64,
    /// Text size; one for effects.
    pub scale: f64,
    /// Whether walls hide the text.
    pub clipped: bool,
    pub text: String,
    pub color: [u8; 4],
}

/// The local player's eye; `forward` is a unit vector.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct WorkshopEyeView {
    pub position: [f64; 3],
    pub forward: [f64; 3],
}

/// Everything the overlay draws.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WorkshopOverlay {
    pub texts: Vec<WorkshopHudView>,
    pub eye: Option<WorkshopEyeView>,
    pub marks: Vec<WorkshopMarkView>,
}

/// Arguments of the creating action, frozen where its reevaluation mode says so.
#[derive(Clone, Debug)]
pub(crate) struct MarkSource {
    pub(crate) visible_to: WorkshopExpr,
    effect: String,
    scale: f64,
    clipped: bool,
    position: WorkshopExpr,
    end: Option<WorkshopExpr>,
    icon: Option<String>,
    offscreen: bool,
    progress: Option<ProgressSource>,
    targets: [Option<u32>; 2],
    radius: Option<WorkshopExpr>,
    text: Option<WorkshopExpr>,
    color: WorkshopExpr,
    pub(crate) event_player: Option<u32>,
}

impl MarkSource {
    pub(crate) fn attached_to(&self, player: u32) -> bool {
        let frozen_target = |expr: &WorkshopExpr| matches!(expr, WorkshopExpr::Const(value) if value.first_value().as_entity() == Some(player));
        self.targets.contains(&Some(player))
            || frozen_target(&self.position)
            || self.end.as_ref().is_some_and(frozen_target)
    }

    fn per_tick(&self) -> bool {
        self.end.is_some() || self.icon.is_some() || self.progress.is_some()
    }
}

fn point(value: &WorkshopValue, world: &WorkshopWorldSnapshot) -> Option<[f64; 3]> {
    match value.first_value() {
        WorkshopValue::Vector(point) if point.iter().all(|n| n.is_finite()) => Some(*point),
        WorkshopValue::Entity(id) => world.player(*id).map(|p| p.position),
        _ => None,
    }
}

impl WorkshopVm {
    pub(crate) fn track_mark(
        &mut self,
        id: u32,
        name: &str,
        args: &[WorkshopExpr],
        ctx: &EvalContext<'_>,
    ) {
        let mut effect = String::new();
        let mut end = None;
        let mut progress = None;
        let mut icon = None;
        let mut offscreen = false;
        let (mut scale, mut clipped) = (1.0, false);
        let (visible_to, position, radius, text, color, mode) = match (name, args) {
            ("create effect", [visible, kind, color, position, radius, mode]) => {
                effect = self
                    .eval_expr(kind, ctx)
                    .as_display_string()
                    .to_ascii_lowercase();
                (visible, position, Some(radius), None, color, mode)
            }
            ("create icon", [visible, position, kind, mode, color, rest @ ..]) => {
                icon = Some(crate::parser::expr_as_label(kind).to_ascii_lowercase());
                offscreen = rest
                    .first()
                    .is_none_or(|expr| self.eval_expr(expr, ctx).as_bool());
                (visible, position, None, None, color, mode)
            }
            ("create beam effect", [visible, kind, start, finish, color, mode]) => {
                effect = self.expr_label_or_eval(Some(kind), ctx);
                end = Some(finish);
                (visible, start, None, None, color, mode)
            }
            (
                "create progress bar in-world text",
                [
                    visible,
                    value,
                    text,
                    position,
                    size,
                    clip,
                    bar,
                    color,
                    mode,
                    ..,
                ],
            ) => {
                scale = self.eval_expr(size, ctx).as_f64();
                clipped = self.expr_label_or_eval(Some(clip), ctx) == "clip against surfaces";
                progress = Some((value, bar));
                (visible, position, None, Some(text), color, mode)
            }
            ("create in-world text", [visible, text, position, size, clip, mode, color, ..]) => {
                scale = self.eval_expr(size, ctx).as_f64();
                clipped = self
                    .eval_expr(clip, ctx)
                    .as_display_string()
                    .eq_ignore_ascii_case("clip against surfaces");
                (visible, position, None, Some(text), color, mode)
            }
            _ => return,
        };
        let mode = self
            .eval_expr(mode, ctx)
            .as_display_string()
            .to_ascii_lowercase();
        let mut part = |expr: &WorkshopExpr, live: bool| {
            if live {
                self.freeze_once(expr, ctx)
            } else {
                WorkshopExpr::Const(Box::new(self.eval_expr(expr, ctx)))
            }
        };
        let source = MarkSource {
            visible_to: part(visible_to, mode.contains("visible to")),
            effect,
            scale,
            clipped,
            position: part(position, mode.contains("position")),
            targets: [None; 2],
            icon,
            offscreen,
            end: end.map(|e| part(e, mode.contains("position"))),
            radius: radius.map(|e| part(e, mode.contains("radius"))),
            text: text.map(|e| part(e, mode.contains("string") || mode.contains("values"))),
            progress: progress.map(|(value, bar)| ProgressSource {
                value: part(value, mode.contains("values")),
                color: part(bar, mode.contains("color")),
            }),
            color: part(color, mode.contains("color")),
            event_player: ctx.event_player,
        };
        self.mark_sources.insert(id, source);
    }

    /// Effects and in-world texts somebody sees.
    pub fn mark_views(&self) -> &[WorkshopMarkView] {
        &self.mark_views
    }

    /// The debug port defaults to the same player as Local Player.
    pub fn overlay(&self) -> WorkshopOverlay {
        self.eyes
            .first()
            .map(|(owner, _)| self.overlay_for(*owner))
            .unwrap_or_default()
    }

    pub fn overlay_for(&self, owner: u32) -> WorkshopOverlay {
        let Some((_, eye)) = self.eyes.iter().find(|(viewer, _)| *viewer == owner) else {
            return WorkshopOverlay::default();
        };
        WorkshopOverlay {
            texts: self
                .hud_views
                .iter()
                .filter(|v| v.audience.contains(&owner))
                .cloned()
                .collect(),
            eye: *eye,
            marks: self
                .mark_views
                .iter()
                .filter(|v| v.audience.contains(&owner))
                .cloned()
                .collect(),
        }
    }

    pub(crate) fn refresh_eye(&mut self, world: &WorkshopWorldSnapshot) {
        self.eyes.clear();
        let humans = world.players.iter().filter(|p| !p.is_dummy_bot);
        let local = humans.clone().min_by_key(|p| p.slot).map(|p| p.entity);
        self.eyes.extend(humans.map(|p| {
            (
                p.entity,
                p.alive.then_some(WorkshopEyeView {
                    position: p.eye_position,
                    forward: p.facing,
                }),
            )
        }));
        if let Some(idx) = self.eyes.iter().position(|(id, _)| Some(*id) == local) {
            self.eyes.swap(0, idx);
        }
    }

    pub(crate) fn refresh_marks(
        &mut self,
        world: &WorkshopWorldSnapshot,
        full: bool,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        if !full && !self.mark_sources.values().any(MarkSource::per_tick) {
            return;
        }
        let mut sources = std::mem::take(&mut self.mark_sources);
        self.mark_views.retain(|view| {
            !full && view.end.is_none() && view.icon.is_none() && view.progress.is_none()
        });
        let mut retired = Vec::new();
        for (&id, source) in &mut sources {
            if !full && !source.per_tick() {
                continue;
            }
            let ctx = EvalContext {
                world,
                event_player: source.event_player,
                attacker: None,
                victim: None,
                healer: None,
                critical: false,
                damage: 0.0,
                viewer: None,
                current_array_element: None,
                current_array_index: None,
            };
            let mut audience = self.eval_expr(&source.visible_to, &ctx).as_entities();
            audience.retain(|entity| self.eyes.iter().any(|(viewer, _)| viewer == entity));
            if audience.is_empty() && !source.per_tick() {
                continue;
            }
            let place = self.eval_expr(&source.position, &ctx);
            let finish = source.end.as_ref().map(|expr| self.eval_expr(expr, &ctx));
            let (position, end) = if source.per_tick() {
                source.targets = [
                    place.first_value().as_entity(),
                    finish.as_ref().and_then(|v| v.first_value().as_entity()),
                ];
                if source
                    .targets
                    .iter()
                    .flatten()
                    .any(|&entity| world.player(entity).is_none())
                {
                    retired.push(id);
                    continue;
                }
                let Some(position) = point(&place, world) else {
                    continue;
                };
                let end = match finish {
                    Some(value) => {
                        let Some(end) = point(&value, world) else {
                            continue;
                        };
                        Some(end)
                    }
                    None => None,
                };
                (position, end)
            } else {
                (point(&place, world).unwrap_or_default(), None)
            };
            if audience.is_empty() {
                continue;
            }
            let radius = match &source.radius {
                Some(e) => self.eval_expr(e, &ctx).as_f64(),
                None => 0.0,
            };
            let text = match &source.text {
                Some(e) => shown(&self.eval_expr(e, &ctx)),
                None => String::new(),
            };
            let color = rgba(&self.eval_expr(&source.color, &ctx));
            let (progress, bar_color) = self.progress_fields(source.progress.as_ref(), &ctx);
            self.mark_views.push(WorkshopMarkView {
                progress,
                bar_color,
                id,
                audience,
                effect: source.effect.clone(),
                icon: source.icon.clone(),
                offscreen: source.offscreen,
                position,
                end,
                radius,
                scale: source.scale,
                clipped: source.clipped,
                text,
                color,
            });
        }
        self.mark_sources = sources;
        for id in retired {
            self.remove_mark(id, effects);
        }
        if !full {
            self.mark_views.sort_unstable_by_key(|view| view.id);
        }
    }
}
