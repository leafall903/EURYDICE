//! Data-driven hero and NPC tactic schema for vs-AI and ally/follower bots.
//!
//! Provenance: adapted from OpenWatch `data/bot_heroes.json`,
//! `internal/game/match/botheroes.go`, and the tactic/condition AST of
//! `internal/game/match/botdecide.go` (hand-tuned server-side AI design; zero
//! hero GUIDs or display names are hardcoded in Rust).

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::Path,
};

use serde::Deserialize;
use serde_json::Value as Json;

use crate::commands::{CROUCH, FIRE, JUMP, SECONDARY};
use crate::game_clock::TICK_PERIOD;

/// Input bitmasks matching `orpheus_statescript::script_runtime::INPUTS`.
pub const BUTTON_FIRE: u32 = FIRE;
pub const BUTTON_SECONDARY: u32 = SECONDARY;
pub const BUTTON_INTERACT: u32 = 0x004;
pub const BUTTON_ABILITY1: u32 = 0x008;
pub const BUTTON_ABILITY2: u32 = 0x010;
pub const BUTTON_ULTIMATE: u32 = 0x020;
pub const BUTTON_JUMP: u32 = JUMP;
pub const BUTTON_CROUCH: u32 = CROUCH;
pub const BUTTON_MELEE: u32 = 0x800;

/// Button mask for abilities owned by a hero's own AI graph (`graph` field).
const GRAPH_OWNED_BUTTONS: u32 =
    BUTTON_SECONDARY | BUTTON_ABILITY1 | BUTTON_ABILITY2 | BUTTON_ULTIMATE;

/// Embedded default tactics table covering all 32 playable heroes and 8 PvE NPC archetypes.
const EMBEDDED_BOT_HEROES_JSON: &str = include_str!("../../../../../assets/ai/bot_heroes.json");

/// Tactical position class a bot plays when not using its role's default.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum BotClass {
    Front,
    Mid,
    Back,
    Flank,
}

impl BotClass {
    /// Generic fallback class derived strictly from the hero's role label.
    pub fn from_role(role: &str) -> Self {
        match role {
            "Tank" => Self::Front,
            "Support" => Self::Back,
            _ => Self::Mid,
        }
    }

    fn parse(name: &str) -> io::Result<Self> {
        match name {
            "front" => Ok(Self::Front),
            "mid" => Ok(Self::Mid),
            "back" => Ok(Self::Back),
            "flank" => Ok(Self::Flank),
            other => Err(invalid_data(format!("unknown bot class {other:?}"))),
        }
    }
}

/// How a hero presses buttons to hurt an engaged target.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum AttackStyle {
    #[default]
    Fire,
    MeleeShield,
    Melee,
    Scoped,
    Bow,
    Secondary,
    Touch,
}

impl AttackStyle {
    fn parse(name: &str) -> io::Result<Self> {
        match name {
            "" | "fire" => Ok(Self::Fire),
            "meleeShield" => Ok(Self::MeleeShield),
            "melee" => Ok(Self::Melee),
            "scoped" => Ok(Self::Scoped),
            "bow" => Ok(Self::Bow),
            "secondary" => Ok(Self::Secondary),
            "touch" => Ok(Self::Touch),
            other => Err(invalid_data(format!("unknown attack style {other:?}"))),
        }
    }

    /// Button bitmask to press for this attack style at `distance` metres on `tick`.
    pub fn buttons_for(self, distance: f64, tick: u32) -> u32 {
        match self {
            Self::Fire | Self::Touch => BUTTON_FIRE,
            Self::Secondary => BUTTON_SECONDARY,
            Self::Melee => {
                if distance <= 5.5 {
                    BUTTON_FIRE
                } else {
                    0
                }
            }
            Self::MeleeShield => {
                if distance <= 5.5 {
                    BUTTON_FIRE
                } else {
                    BUTTON_SECONDARY
                }
            }
            Self::Scoped => {
                // Hold scope and pulse a shot periodically once settled.
                if tick % 40 >= 32 {
                    BUTTON_SECONDARY | BUTTON_FIRE
                } else {
                    BUTTON_SECONDARY
                }
            }
            Self::Bow => {
                // Draw then release periodically.
                if tick % 36 < 28 { BUTTON_FIRE } else { 0 }
            }
        }
    }
}

/// Who a tactic turns to face while held.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum AimTarget {
    #[default]
    None,
    LowestAlly,
    FallenAlly,
    Guarded,
}

impl AimTarget {
    fn parse(name: &str) -> io::Result<Self> {
        match name {
            "" => Ok(Self::None),
            "lowestAlly" => Ok(Self::LowestAlly),
            "fallenAlly" => Ok(Self::FallenAlly),
            "guarded" => Ok(Self::Guarded),
            other => Err(invalid_data(format!("unknown tactic aim {other:?}"))),
        }
    }
}

/// Follow-up steering directive for ultimates that spawn a controlled body or pet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SteerSpec {
    pub press: u32,
    pub within: f64,
    pub most_ticks: u32,
}

/// Single step of a combo chain triggered after a tactic press.
#[derive(Clone, Debug, PartialEq)]
pub struct ComboStep {
    pub name: String,
    pub button: u32,
    pub after_ticks: u32,
    pub hold_ticks: u32,
    pub within: f64,
}

/// Mobility ability kind used for route shortcuts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MoveKind {
    Hook,
    Gate,
    Ball,
}

/// Data-driven mobility shortcut specification (`move` field in `bot_heroes.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct MoveSpec {
    pub kind: MoveKind,
    pub button: u32,
    pub secondary_button: Option<u32>,
    pub tertiary_button: Option<u32>,
    pub form_var: Option<u32>,
    pub reach: f64,
    pub rise: f64,
    pub saves: f64,
    pub every_secs: f64,
}

/// Typed AST for tactic activation conditions.
#[derive(Clone, Debug, PartialEq)]
pub enum TacticCondition {
    All(Vec<TacticCondition>),
    Any(Vec<TacticCondition>),
    FoeUltOr(Box<TacticCondition>),
    AnswersUlt,
    InFight,
    Visible,
    TeamHasDivers,
    HasLowestAlly,
    AllyFallen,
    Guards,
    NeedsHeal,
    SelfBelow(f64),
    HealthBelow(f64),
    AllyBelow(f64),
    AlliesLowNear(usize),
    FoesNearAtLeast(usize),
    TargetCloser(f64),
    TargetBelow(f64),
    TargetBetween(f64, f64),
    FoesAtTarget(usize, f64),
    LowestBetween(f64, f64),
}

/// Pure observation snapshot evaluated against [`TacticCondition`].
#[derive(Clone, Copy, Debug)]
pub struct TacticContext {
    pub in_fight: bool,
    pub free_for_all: bool,
    pub has_target: bool,
    pub visible: bool,
    pub team_has_divers: bool,
    pub self_health: f64,
    pub target_dist: f64,
    pub target_health: f64,
    pub foes_near_target: usize,
    pub foes_near: usize,
    pub allies_low: usize,
    pub lowest_ally_health: Option<f64>,
    pub lowest_ally_dist: Option<f64>,
    pub lowest_ally_visible: bool,
    pub lowest_is_priority_charge: bool,
    pub fallen_ally_visible: bool,
    pub guards_visible: bool,
    pub foe_ult_near: bool,
    pub ult_ready: bool,
}

impl Default for TacticContext {
    fn default() -> Self {
        Self {
            in_fight: false,
            free_for_all: false,
            has_target: false,
            visible: false,
            team_has_divers: false,
            self_health: 1.0,
            target_dist: f64::INFINITY,
            target_health: 1.0,
            foes_near_target: 0,
            foes_near: 0,
            allies_low: 0,
            lowest_ally_health: None,
            lowest_ally_dist: None,
            lowest_ally_visible: false,
            lowest_is_priority_charge: false,
            fallen_ally_visible: false,
            guards_visible: false,
            foe_ult_near: false,
            ult_ready: false,
        }
    }
}

/// Default heal thresholds matching OpenWatch `botdecide.go` and `botpocket.go`.
pub const HEAL_BELOW: f64 = 0.8;
pub const CHARGE_HEAL_BELOW: f64 = 0.99;
pub const HEAL_HOLD_TICKS: u32 = 24;

impl TacticCondition {
    /// Evaluate this condition against a bot's current observation context.
    pub fn matches(&self, ctx: &TacticContext) -> bool {
        match self {
            Self::All(subs) => subs.iter().all(|sub| sub.matches(ctx)),
            Self::Any(subs) => subs.iter().any(|sub| sub.matches(ctx)),
            Self::FoeUltOr(sub) => {
                (ctx.foe_ult_near && (ctx.has_target || ctx.foes_near > 0)) || sub.matches(ctx)
            }
            Self::AnswersUlt => ctx.foe_ult_near,
            Self::InFight => ctx.has_target && (ctx.free_for_all || ctx.in_fight),
            Self::Visible => ctx.visible,
            Self::TeamHasDivers => ctx.team_has_divers,
            Self::HasLowestAlly => ctx.lowest_ally_health.is_some(),
            Self::AllyFallen => ctx.fallen_ally_visible,
            Self::Guards => ctx.guards_visible,
            Self::NeedsHeal => {
                let threshold = if ctx.lowest_is_priority_charge {
                    CHARGE_HEAL_BELOW
                } else {
                    HEAL_BELOW
                };
                ctx.lowest_ally_visible
                    && ctx
                        .lowest_ally_health
                        .is_some_and(|health| health < threshold)
            }
            Self::SelfBelow(share) => {
                ctx.self_health < *share && (ctx.has_target || ctx.foes_near > 0)
            }
            Self::HealthBelow(share) => ctx.self_health < *share,
            Self::AllyBelow(share) => {
                ctx.lowest_ally_visible
                    && ctx.lowest_ally_health.is_some_and(|health| health < *share)
            }
            Self::AlliesLowNear(count) => ctx.allies_low >= *count,
            Self::FoesNearAtLeast(count) => ctx.foes_near >= *count,
            Self::TargetCloser(dist) => ctx.target_dist < *dist,
            Self::TargetBelow(share) => ctx.visible && ctx.target_health < *share,
            Self::TargetBetween(near, far) => {
                ctx.visible && ctx.target_dist >= *near && ctx.target_dist <= *far
            }
            Self::FoesAtTarget(count, within) => {
                ctx.visible && ctx.foes_near_target >= *count && ctx.target_dist <= *within
            }
            Self::LowestBetween(least, most) => {
                ctx.lowest_ally_visible
                    && ctx
                        .lowest_ally_dist
                        .is_some_and(|dist| dist >= *least && dist <= *most)
            }
        }
    }

    fn parse(raw: &Json) -> io::Result<Self> {
        let parts = raw
            .as_array()
            .filter(|parts| !parts.is_empty())
            .ok_or_else(|| invalid_data(format!("invalid condition {raw}")))?;
        let name = parts[0]
            .as_str()
            .ok_or_else(|| invalid_data(format!("invalid condition name in {raw}")))?;
        let args = &parts[1..];
        match name {
            "all" => {
                if args.is_empty() {
                    return Err(invalid_data(format!("empty 'all' condition in {raw}")));
                }
                let subs = args
                    .iter()
                    .map(Self::parse)
                    .collect::<io::Result<Vec<_>>>()?;
                Ok(Self::All(subs))
            }
            "any" => {
                if args.is_empty() {
                    return Err(invalid_data(format!("empty 'any' condition in {raw}")));
                }
                let subs = args
                    .iter()
                    .map(Self::parse)
                    .collect::<io::Result<Vec<_>>>()?;
                Ok(Self::Any(subs))
            }
            "foeUltOr" => {
                if args.len() != 1 {
                    return Err(invalid_data(format!(
                        "'foeUltOr' expects 1 condition in {raw}"
                    )));
                }
                Ok(Self::FoeUltOr(Box::new(Self::parse(&args[0])?)))
            }
            "answersUlt" => expect_arity(name, args, 0, raw).map(|()| Self::AnswersUlt),
            "inFight" => expect_arity(name, args, 0, raw).map(|()| Self::InFight),
            "visible" => expect_arity(name, args, 0, raw).map(|()| Self::Visible),
            "teamHasDivers" => expect_arity(name, args, 0, raw).map(|()| Self::TeamHasDivers),
            "hasLowestAlly" => expect_arity(name, args, 0, raw).map(|()| Self::HasLowestAlly),
            "allyFallen" => expect_arity(name, args, 0, raw).map(|()| Self::AllyFallen),
            "guards" => expect_arity(name, args, 0, raw).map(|()| Self::Guards),
            "selfBelow" => parse_num_args::<1>(name, args, raw).map(|[v]| Self::SelfBelow(v)),
            "healthBelow" => parse_num_args::<1>(name, args, raw).map(|[v]| Self::HealthBelow(v)),
            "allyBelow" => parse_num_args::<1>(name, args, raw).map(|[v]| Self::AllyBelow(v)),
            "alliesLowNear" => {
                parse_usize_args::<1>(name, args, raw).map(|[n]| Self::AlliesLowNear(n))
            }
            "foesNearAtLeast" => {
                parse_usize_args::<1>(name, args, raw).map(|[n]| Self::FoesNearAtLeast(n))
            }
            "targetCloser" => parse_num_args::<1>(name, args, raw).map(|[v]| Self::TargetCloser(v)),
            "targetBelow" => parse_num_args::<1>(name, args, raw).map(|[v]| Self::TargetBelow(v)),
            "targetBetween" => {
                parse_num_args::<2>(name, args, raw).map(|[a, b]| Self::TargetBetween(a, b))
            }
            "foesAtTarget" => {
                expect_arity(name, args, 2, raw)?;
                let n = parse_non_negative_usize(&args[0], raw)?;
                let dist = parse_finite_f64(&args[1], raw)?;
                Ok(Self::FoesAtTarget(n, dist))
            }
            "lowestBetween" => {
                parse_num_args::<2>(name, args, raw).map(|[a, b]| Self::LowestBetween(a, b))
            }
            other => Err(invalid_data(format!(
                "unknown tactic condition {other:?} in {raw}"
            ))),
        }
    }
}

/// One data-driven ability or heal tactic for a hero or NPC archetype.
#[derive(Clone, Debug, PartialEq)]
pub struct Tactic {
    pub name: String,
    pub button: u32,
    pub every_secs: f64,
    pub hold_ticks: u32,
    pub level: u8,
    pub ult: bool,
    pub answer: bool,
    pub when: TacticCondition,
    pub aim: AimTarget,
    pub revives: bool,
    pub then_level: u8,
    pub then: Vec<ComboStep>,
    pub steer: Option<SteerSpec>,
}

/// Parsed per-hero/archetype AI tactics profile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeroTacticsProfile {
    pub class: Option<BotClass>,
    pub melee: bool,
    pub ult_reach: Option<f64>,
    pub attack: AttackStyle,
    pub graph_buttons: u32,
    pub graph_vars: BTreeMap<u32, u32>,
    pub graph_faces: bool,
    pub move_spec: Option<MoveSpec>,
    pub tactics: Vec<Tactic>,
}

impl HeroTacticsProfile {
    /// Effective tactical class, falling back to the generic hero role label.
    pub fn effective_class(&self, role: &str) -> BotClass {
        self.class.unwrap_or_else(|| BotClass::from_role(role))
    }

    /// True if this profile fights at melee distance (explicit `melee` or pocketed `MeleeShield`).
    pub fn swings(&self, pocketed: bool) -> bool {
        self.melee || (pocketed && self.attack == AttackStyle::MeleeShield)
    }
}

/// Loaded table of hero and PvE NPC tactic profiles keyed by asset/archetype name.
#[derive(Clone, Debug, Default)]
pub struct HeroTacticsTable {
    profiles: HashMap<String, HeroTacticsProfile>,
}

impl HeroTacticsTable {
    /// Load a tactics JSON file from disk.
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let text = fs::read_to_string(path.as_ref())?;
        Self::from_json(&text)
    }

    /// Parse a tactics JSON document with strict schema validation.
    pub fn from_json(text: &str) -> io::Result<Self> {
        let raw: RawTacticsFile =
            serde_json::from_str(text).map_err(|e| invalid_data(e.to_string()))?;
        let mut profiles = HashMap::with_capacity(raw.heroes.len());
        for (name, entry) in raw.heroes {
            let profile = parse_profile(&name, entry)?;
            profiles.insert(name, profile);
        }
        Ok(Self { profiles })
    }

    /// Load the embedded default table from `assets/ai/bot_heroes.json`.
    pub fn embedded() -> io::Result<Self> {
        Self::from_json(EMBEDDED_BOT_HEROES_JSON)
    }

    pub fn get(&self, name: &str) -> Option<&HeroTacticsProfile> {
        self.profiles.get(name)
    }

    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &HeroTacticsProfile)> {
        self.profiles.iter().map(|(k, v)| (k.as_str(), v))
    }
}

#[derive(Deserialize)]
struct RawTacticsFile {
    heroes: HashMap<String, RawHeroProfile>,
}

#[derive(Deserialize)]
struct RawHeroProfile {
    #[serde(default)]
    class: String,
    #[serde(default)]
    melee: bool,
    #[serde(default, rename = "ultReach")]
    ult_reach: f64,
    #[serde(default)]
    attack: String,
    #[serde(default)]
    graph: Vec<String>,
    #[serde(default)]
    tactics: Vec<RawTactic>,
    #[serde(default, rename = "move")]
    move_spec: Option<RawMove>,
    #[serde(default, rename = "graphVars")]
    graph_vars: HashMap<String, u32>,
    #[serde(default, rename = "graphFaces")]
    graph_faces: bool,
}

#[derive(Deserialize)]
struct RawTactic {
    #[serde(default)]
    heal: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    button: String,
    #[serde(default)]
    every: f64,
    #[serde(default)]
    hold: u32,
    #[serde(default)]
    level: u8,
    #[serde(default)]
    ult: bool,
    #[serde(default)]
    answer: bool,
    #[serde(default)]
    when: Json,
    #[serde(default)]
    aim: String,
    #[serde(default, rename = "thenLevel")]
    then_level: u8,
    #[serde(default)]
    then: Vec<RawComboStep>,
    #[serde(default)]
    steer: Option<RawSteer>,
}

#[derive(Deserialize)]
struct RawComboStep {
    name: String,
    button: String,
    #[serde(default)]
    after: u32,
    #[serde(default)]
    hold: u32,
    #[serde(default)]
    within: f64,
}

#[derive(Deserialize)]
struct RawSteer {
    press: String,
    within: f64,
    most: f64,
}

#[derive(Deserialize)]
struct RawMove {
    kind: String,
    button: String,
    #[serde(default)]
    claw: String,
    #[serde(default)]
    slam: String,
    #[serde(default)]
    place: String,
    #[serde(default)]
    enter: String,
    #[serde(default)]
    form: Option<u32>,
    #[serde(default)]
    reach: f64,
    #[serde(default)]
    rise: f64,
    #[serde(default)]
    saves: f64,
    #[serde(default)]
    every: f64,
}

fn parse_profile(hero: &str, raw: RawHeroProfile) -> io::Result<HeroTacticsProfile> {
    let class = if raw.class.is_empty() {
        None
    } else {
        Some(BotClass::parse(&raw.class).map_err(|err| invalid_data(format!("{hero}: {err}")))?)
    };
    if !raw.ult_reach.is_finite() || raw.ult_reach < 0.0 {
        return Err(invalid_data(format!(
            "{hero}: invalid ultReach {}",
            raw.ult_reach
        )));
    }
    let ult_reach = (raw.ult_reach > 0.0).then_some(raw.ult_reach);
    let attack =
        AttackStyle::parse(&raw.attack).map_err(|err| invalid_data(format!("{hero}: {err}")))?;
    let mut graph_buttons = 0u32;
    for btn_name in &raw.graph {
        let mask = parse_button(btn_name).map_err(|err| invalid_data(format!("{hero}: {err}")))?;
        if mask & GRAPH_OWNED_BUTTONS == 0 {
            return Err(invalid_data(format!(
                "{hero}: graph button {btn_name:?} is not an ability/secondary button"
            )));
        }
        graph_buttons |= mask;
    }
    let mut graph_vars = BTreeMap::new();
    for (k, v) in raw.graph_vars {
        let key = k
            .parse::<u32>()
            .map_err(|err| invalid_data(format!("{hero}: invalid graphVars key {k:?}: {err}")))?;
        graph_vars.insert(key, v);
    }
    let move_spec = raw
        .move_spec
        .map(|mv| parse_move(mv).map_err(|err| invalid_data(format!("{hero}: {err}"))))
        .transpose()?;
    let mut tactics = Vec::with_capacity(raw.tactics.len());
    for raw_tactic in raw.tactics {
        let tactic =
            parse_tactic(raw_tactic).map_err(|err| invalid_data(format!("{hero}: {err}")))?;
        tactics.push(tactic);
    }
    Ok(HeroTacticsProfile {
        class,
        melee: raw.melee,
        ult_reach,
        attack,
        graph_buttons,
        graph_vars,
        graph_faces: raw.graph_faces,
        move_spec,
        tactics,
    })
}

fn parse_move(raw: RawMove) -> io::Result<MoveSpec> {
    let kind = match raw.kind.as_str() {
        "hook" => MoveKind::Hook,
        "gate" => MoveKind::Gate,
        "ball" => MoveKind::Ball,
        other => return Err(invalid_data(format!("unknown move kind {other:?}"))),
    };
    let button = parse_button(&raw.button)?;
    let (secondary_button, tertiary_button) = match kind {
        MoveKind::Hook => (None, None),
        MoveKind::Gate => (
            if raw.place.is_empty() {
                None
            } else {
                Some(parse_button(&raw.place)?)
            },
            if raw.enter.is_empty() {
                None
            } else {
                Some(parse_button(&raw.enter)?)
            },
        ),
        MoveKind::Ball => (
            if raw.claw.is_empty() {
                None
            } else {
                Some(parse_button(&raw.claw)?)
            },
            if raw.slam.is_empty() {
                None
            } else {
                Some(parse_button(&raw.slam)?)
            },
        ),
    };
    if !raw.reach.is_finite() || raw.reach <= 0.0 || !raw.saves.is_finite() || raw.saves < 0.0 {
        return Err(invalid_data(format!(
            "invalid move reach/saves ({}, {})",
            raw.reach, raw.saves
        )));
    }
    if !raw.rise.is_finite() || raw.rise < 0.0 || !raw.every.is_finite() || raw.every < 0.0 {
        return Err(invalid_data(format!(
            "invalid move rise/every ({}, {})",
            raw.rise, raw.every
        )));
    }
    Ok(MoveSpec {
        kind,
        button,
        secondary_button,
        tertiary_button,
        form_var: raw.form,
        reach: raw.reach,
        rise: raw.rise,
        saves: raw.saves,
        every_secs: raw.every,
    })
}

fn parse_tactic(raw: RawTactic) -> io::Result<Tactic> {
    if !raw.heal.is_empty() {
        let button = parse_button(&raw.heal)?;
        return Ok(Tactic {
            name: "heal".to_owned(),
            button,
            every_secs: 0.0,
            hold_ticks: HEAL_HOLD_TICKS,
            level: 0,
            ult: false,
            answer: false,
            when: TacticCondition::NeedsHeal,
            aim: AimTarget::LowestAlly,
            revives: false,
            then_level: 0,
            then: Vec::new(),
            steer: None,
        });
    }
    if raw.name.is_empty() {
        return Err(invalid_data("tactic missing name"));
    }
    let button =
        parse_button(&raw.button).map_err(|err| invalid_data(format!("{}: {err}", raw.name)))?;
    if !raw.every.is_finite() || raw.every < 0.0 {
        return Err(invalid_data(format!(
            "{}: invalid every {}",
            raw.name, raw.every
        )));
    }
    let when = TacticCondition::parse(&raw.when)
        .map_err(|err| invalid_data(format!("{}: {err}", raw.name)))?;
    let aim =
        AimTarget::parse(&raw.aim).map_err(|err| invalid_data(format!("{}: {err}", raw.name)))?;
    let revives = aim == AimTarget::FallenAlly;
    let steer = raw
        .steer
        .map(|s| {
            let press = parse_button(&s.press)?;
            if !s.within.is_finite() || s.within <= 0.0 || !s.most.is_finite() || s.most <= 0.0 {
                return Err(invalid_data(format!(
                    "{}: invalid steer parameters",
                    raw.name
                )));
            }
            let tick_secs = TICK_PERIOD.as_secs_f64();
            let most_ticks = ((s.most / tick_secs).round().max(1.0)) as u32;
            Ok(SteerSpec {
                press,
                within: s.within,
                most_ticks,
            })
        })
        .transpose()?;
    let mut then = Vec::with_capacity(raw.then.len());
    for step in raw.then {
        let step_button = parse_button(&step.button)
            .map_err(|err| invalid_data(format!("{}: step {}: {err}", raw.name, step.name)))?;
        if !step.within.is_finite() || step.within < 0.0 {
            return Err(invalid_data(format!(
                "{}: step {}: invalid within {}",
                raw.name, step.name, step.within
            )));
        }
        then.push(ComboStep {
            name: step.name,
            button: step_button,
            after_ticks: step.after,
            hold_ticks: step.hold,
            within: step.within,
        });
    }
    Ok(Tactic {
        name: raw.name,
        button,
        every_secs: raw.every,
        hold_ticks: raw.hold,
        level: raw.level,
        ult: raw.ult,
        answer: raw.answer,
        when,
        aim,
        revives,
        then_level: raw.then_level,
        then,
        steer,
    })
}

pub(crate) fn parse_button(name: &str) -> io::Result<u32> {
    match name {
        "fire" => Ok(BUTTON_FIRE),
        "secondary" => Ok(BUTTON_SECONDARY),
        "ability1" => Ok(BUTTON_ABILITY1),
        "ability2" => Ok(BUTTON_ABILITY2),
        "ultimate" => Ok(BUTTON_ULTIMATE),
        "melee" => Ok(BUTTON_MELEE),
        "interact" => Ok(BUTTON_INTERACT),
        "jump" => Ok(BUTTON_JUMP),
        "crouch" => Ok(BUTTON_CROUCH),
        other => Err(invalid_data(format!("unknown bot button {other:?}"))),
    }
}

fn expect_arity(name: &str, args: &[Json], expected: usize, raw: &Json) -> io::Result<()> {
    if args.len() != expected {
        return Err(invalid_data(format!(
            "condition {name:?} expects {expected} args, got {} in {raw}",
            args.len()
        )));
    }
    Ok(())
}

fn parse_finite_f64(value: &Json, raw: &Json) -> io::Result<f64> {
    value
        .as_f64()
        .filter(|num| num.is_finite())
        .ok_or_else(|| invalid_data(format!("expected finite number in {raw}")))
}

fn parse_non_negative_usize(value: &Json, raw: &Json) -> io::Result<usize> {
    let num = value
        .as_u64()
        .ok_or_else(|| invalid_data(format!("expected non-negative integer in {raw}")))?;
    usize::try_from(num).map_err(|_| invalid_data(format!("integer overflow in {raw}")))
}

fn parse_num_args<const N: usize>(name: &str, args: &[Json], raw: &Json) -> io::Result<[f64; N]> {
    expect_arity(name, args, N, raw)?;
    let mut out = [0.0; N];
    for (slot, value) in out.iter_mut().zip(args) {
        *slot = parse_finite_f64(value, raw)?;
    }
    Ok(out)
}

fn parse_usize_args<const N: usize>(
    name: &str,
    args: &[Json],
    raw: &Json,
) -> io::Result<[usize; N]> {
    expect_arity(name, args, N, raw)?;
    let mut out = [0usize; N];
    for (slot, value) in out.iter_mut().zip(args) {
        *slot = parse_non_negative_usize(value, raw)?;
    }
    Ok(out)
}

fn invalid_data(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}
