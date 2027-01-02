//! Live `Create HUD Text` entries: re-evaluation, audience and colours for the overlay.

use crate::{
    ast::WorkshopExpr,
    vm::{EvalContext, WorkshopEffect, WorkshopHudText, WorkshopValue, WorkshopVm},
    world::WorkshopWorldSnapshot,
};
use serde::Serialize;

/// Ticks between two evaluations: about ten a second.
const REFRESH_TICKS: u32 = 6;
const MAX_HUD_TEXTS: usize = 128;
/// The three lines of one text must fit a single packet.
const MAX_TEXT_BYTES: usize = 340;
const WHITE: [u8; 4] = [255, 255, 255, 255];

/// One HUD text as the local player sees it now.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct WorkshopHudView {
    pub id: u32,
    /// Entities of the players who see it.
    #[serde(skip)]
    pub audience: Vec<u32>,
    pub location: String,
    pub sort: f64,
    pub header: String,
    pub subheader: String,
    pub text: String,
    pub header_color: [u8; 4],
    pub subheader_color: [u8; 4],
    pub text_color: [u8; 4],
    /// Filled percentage, absent for ordinary text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar_color: Option<[u8; 4]>,
}

/// Arguments of `Create HUD Text` with the players of the rule that made it. Parts that are not
/// re-evaluated are already constants.
#[derive(Clone, Debug)]
pub(crate) struct HudSource {
    pub(crate) visible_to: WorkshopExpr,
    progress: Option<ProgressSource>,
    strings: [WorkshopExpr; 3],
    colors: [WorkshopExpr; 3],
    sort: WorkshopExpr,
    location: String,
    pub(crate) event_player: Option<u32>,
    pub(crate) attacker: Option<u32>,
    pub(crate) victim: Option<u32>,
    pub(crate) healer: Option<u32>,
    critical: bool,
    damage: f64,
}

/// Borrowed action arguments, in the game's order.
pub(crate) struct HudArgs<'a> {
    pub progress: Option<(&'a WorkshopExpr, &'a WorkshopExpr)>,
    pub visible_to: &'a WorkshopExpr,
    pub strings: [&'a WorkshopExpr; 3],
    pub location: &'a str,
    pub sort: &'a WorkshopExpr,
    pub colors: &'a [WorkshopExpr; 3],
    pub reevaluation: &'a str,
}

#[derive(Clone, Debug)]
pub(crate) struct ProgressSource {
    pub(crate) value: WorkshopExpr,
    pub(crate) color: WorkshopExpr,
}

impl WorkshopVm {
    pub(crate) fn progress_fields(
        &mut self,
        source: Option<&ProgressSource>,
        ctx: &EvalContext<'_>,
    ) -> (Option<f64>, Option<[u8; 4]>) {
        let Some(source) = source else {
            return (None, None);
        };
        // Input is a percentage. Clamp only the view, preserving the rule's value.
        let percent = self
            .eval_expr(&source.value, ctx)
            .as_f64()
            .clamp(0.0, 100.0);
        let color = rgba(&self.eval_expr(&source.color, ctx));
        (Some(percent), Some(color))
    }

    pub(crate) fn create_progress_hud(
        &mut self,
        args: &[WorkshopExpr],
        ctx: &EvalContext<'_>,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        let [
            visible_to,
            value,
            text,
            location,
            sort,
            bar,
            color,
            mode,
            ..,
        ] = args
        else {
            return;
        };
        let empty = WorkshopExpr::Null;
        let args = HudArgs {
            visible_to,
            strings: [&empty, &empty, text],
            location: &crate::parser::expr_as_label(location),
            sort,
            colors: &[WorkshopExpr::Null, WorkshopExpr::Null, color.clone()],
            reevaluation: &crate::parser::expr_as_label(mode),
            progress: Some((value, bar)),
        };
        self.create_hud(&args, ctx, effects);
    }

    pub(crate) fn create_hud(
        &mut self,
        args: &HudArgs<'_>,
        ctx: &EvalContext<'_>,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        if self.hud_texts.len() >= MAX_HUD_TEXTS {
            return;
        }
        let Some(id) = self.allocate_handle() else {
            return;
        };
        let hud = WorkshopHudText {
            id,
            audience: self.eval_expr(args.visible_to, ctx).as_entities(),
            header: self.eval_expr(args.strings[0], ctx).as_display_string(),
            subheader: self.eval_expr(args.strings[1], ctx).as_display_string(),
            text: self.eval_expr(args.strings[2], ctx).as_display_string(),
            location: args.location.to_owned(),
            sort_order: self.eval_expr(args.sort, ctx).as_f64(),
        };
        let mode = args.reevaluation.to_ascii_lowercase();
        let mut part = |expr: &WorkshopExpr, live: bool| {
            if live {
                self.freeze_once(expr, ctx)
            } else {
                WorkshopExpr::Const(Box::new(self.eval_expr(expr, ctx)))
            }
        };
        let source = HudSource {
            visible_to: part(args.visible_to, mode.contains("visible to")),
            strings: args
                .strings
                .map(|e| part(e, mode.contains("string") || mode.contains("values"))),
            progress: args.progress.map(|(value, color)| ProgressSource {
                value: part(value, mode.contains("values")),
                color: part(color, mode.contains("color")),
            }),
            colors: args
                .colors
                .each_ref()
                .map(|e| part(e, mode.contains("color"))),
            sort: part(args.sort, mode.contains("sort order")),
            location: args.location.to_owned(),
            event_player: ctx.event_player,
            attacker: ctx.attacker,
            victim: ctx.victim,
            healer: ctx.healer,
            critical: ctx.critical,
            damage: ctx.damage,
        };
        self.hud_sources.insert(id, source);
        self.hud_texts.insert(id, hud.clone());
        self.latest.entry(ctx.event_player).or_default().text = id;
        effects.push(WorkshopEffect::CreateHudText { hud });
    }

    pub(crate) fn destroy_hud(
        &mut self,
        target: Option<&WorkshopExpr>,
        progress: bool,
        ctx: &EvalContext<'_>,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        if let Some(target) = target {
            let id = self.eval_expr(target, ctx).as_f64().round().max(0.0) as u32;
            if self
                .hud_sources
                .get(&id)
                .is_some_and(|s| s.progress.is_some() == progress)
                && self.remove_hud(id)
            {
                effects.push(WorkshopEffect::DestroyHudText { id });
            }
            return;
        }
        let ids: Vec<_> = self
            .hud_sources
            .iter()
            .filter_map(|(&id, s)| (s.progress.is_some() == progress).then_some(id))
            .collect();
        for id in ids {
            if self.remove_hud(id) && progress {
                effects.push(WorkshopEffect::DestroyHudText { id });
            }
        }
        if !progress {
            effects.push(WorkshopEffect::DestroyAllHudText);
        }
    }

    /// Texts somebody sees, by location and sort order.
    pub fn hud_views(&self) -> &[WorkshopHudView] {
        &self.hud_views
    }

    pub(crate) fn refresh_hud(
        &mut self,
        world: &WorkshopWorldSnapshot,
        effects: &mut Vec<WorkshopEffect>,
    ) {
        self.refresh_eye(world);
        let full = world.tick % REFRESH_TICKS == 0;
        if !full
            && !self
                .hud_sources
                .values()
                .any(|source| source.progress.is_some())
        {
            self.refresh_marks(world, false, effects);
            return;
        }
        self.hud_views
            .retain(|view| !full && view.progress.is_none());
        let sources = std::mem::take(&mut self.hud_sources);
        let mut views = std::mem::take(&mut self.hud_views);
        for (id, source) in &sources {
            if !full && source.progress.is_none() {
                continue;
            }
            let ctx = EvalContext {
                world,
                event_player: source.event_player,
                attacker: source.attacker,
                victim: source.victim,
                healer: source.healer,
                critical: source.critical,
                damage: source.damage,
                viewer: None,
                current_array_element: None,
                current_array_index: None,
            };
            let mut audience = self.eval_expr(&source.visible_to, &ctx).as_entities();
            audience.retain(|entity| self.eyes.iter().any(|(viewer, _)| viewer == entity));
            if audience.is_empty() {
                continue;
            }
            let [header, subheader, text] = source
                .strings
                .each_ref()
                .map(|e| shown(&self.eval_expr(e, &ctx)));
            let [header_color, subheader_color, text_color] = source
                .colors
                .each_ref()
                .map(|e| rgba(&self.eval_expr(e, &ctx)));
            let (progress, bar_color) = self.progress_fields(source.progress.as_ref(), &ctx);
            views.push(WorkshopHudView {
                progress,
                bar_color,
                id: *id,
                audience,
                location: source.location.clone(),
                sort: self.eval_expr(&source.sort, &ctx).as_f64(),
                header,
                subheader,
                text,
                header_color,
                subheader_color,
                text_color,
            });
        }
        self.hud_sources = sources;
        views.sort_by(|a, b| {
            a.location
                .cmp(&b.location)
                .then(a.sort.total_cmp(&b.sort))
                .then(a.id.cmp(&b.id))
        });
        self.hud_views = views;
        self.refresh_marks(world, full, effects);
    }

    /// Copies an expression with every `Evaluate Once(x)` replaced by its value now.
    pub(crate) fn freeze_once(
        &mut self,
        expr: &WorkshopExpr,
        ctx: &EvalContext<'_>,
    ) -> WorkshopExpr {
        match expr {
            WorkshopExpr::Call { name, .. } if name == "evaluate once" => {
                WorkshopExpr::Const(Box::new(self.eval_expr(expr, ctx)))
            }
            WorkshopExpr::Call { name, args } => WorkshopExpr::Call {
                name: name.clone(),
                args: args.iter().map(|a| self.freeze_once(a, ctx)).collect(),
            },
            WorkshopExpr::PlayerVar { target, name } => WorkshopExpr::PlayerVar {
                target: Box::new(self.freeze_once(target, ctx)),
                name: name.clone(),
            },
            WorkshopExpr::Vector { x, y, z } => WorkshopExpr::Vector {
                x: Box::new(self.freeze_once(x, ctx)),
                y: Box::new(self.freeze_once(y, ctx)),
                z: Box::new(self.freeze_once(z, ctx)),
            },
            WorkshopExpr::Unary { op, expr } => WorkshopExpr::Unary {
                op: *op,
                expr: Box::new(self.freeze_once(expr, ctx)),
            },
            WorkshopExpr::Binary { op, left, right } => WorkshopExpr::Binary {
                op: *op,
                left: Box::new(self.freeze_once(left, ctx)),
                right: Box::new(self.freeze_once(right, ctx)),
            },
            other => other.clone(),
        }
    }
}

pub(crate) fn shown(value: &WorkshopValue) -> String {
    match value {
        WorkshopValue::Null => String::new(),
        other => {
            let mut text = other.as_display_string();
            crate::values::cut_to_bytes(&mut text, MAX_TEXT_BYTES);
            text
        }
    }
}

/// Colours reach here as packed RGBA (`Custom Color`), a label, or legacy `Custom Color(...)` text.
pub(crate) fn rgba(value: &WorkshopValue) -> [u8; 4] {
    if let WorkshopValue::Color(packed) = value {
        return packed.to_le_bytes();
    }
    let WorkshopValue::String(name) = value else {
        return WHITE;
    };
    let lower = name.trim().to_ascii_lowercase();
    if let Some(parts) = lower
        .strip_prefix("custom color(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        let mut color = WHITE;
        for (slot, part) in color.iter_mut().zip(parts.split(',')) {
            *slot = part
                .trim()
                .parse::<f64>()
                .unwrap_or(255.0)
                .clamp(0.0, 255.0) as u8;
        }
        return color;
    }
    let [r, g, b] = match lower.as_str() {
        "yellow" => [255, 255, 0],
        "green" => [0, 200, 0],
        "lime green" => [160, 232, 27],
        "red" => [230, 30, 30],
        "team 2" => [234, 35, 61],
        "blue" => [60, 110, 255],
        "team 1" => [41, 183, 255],
        "sky blue" => [108, 190, 244],
        "aqua" => [0, 234, 234],
        "turquoise" => [0, 230, 151],
        "purple" => [161, 73, 197],
        "violet" => [100, 50, 255],
        "rose" => [255, 0, 126],
        "orange" => [255, 135, 0],
        "gray" | "grey" => [127, 127, 127],
        "black" => [0, 0, 0],
        _ => return WHITE,
    };
    [r, g, b, 255]
}
