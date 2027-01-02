//! In-game admin/test chat commands, Staff channel isolation, GM mode helpers,
//! and fail-closed audit recording for lobby chat.
//!
//! Design and command contracts adapted from OpenWatch
//! `internal/lobby/handlers/{chat,moderate,endgame,gmmode,card,staff}.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`).
//!
//! Channel encoding preserves EURYDICE's `lobby_chat.rs` / `match_handoff.rs`
//! wire contract (`CMP-B09`). All hero and map selectors remain opaque strings
//! resolved by the host 鈥?zero hero/map display names or GUIDs are hardcoded.

use std::collections::BTreeMap;

use crate::{
    chat_wordlists::WordlistFilter,
    jam_codec::{Fields, Value, id16},
    lobby_transport::LobbyMessage,
    match_handoff::{CHAT_IN, join_chat_channel, leave_chat_channel},
};

/// Channel kind for the admin-only Staff room (`ChannelSystemMessage` in retail).
pub const STAFF_CHANNEL_KIND: i64 = 2;

/// Deterministic synthetic channel ID for the Staff room, distinct from General
/// (`kind=7`), Match (`kind=6`), and Party (`kind=4`).
const STAFF_CHANNEL_ID: [u64; 2] = [0x8b0c, 0xcccc_0000_0000_0002];

/// Maximum players per team accepted by `!map`.
pub const MAX_MAP_PLAYERS: u32 = 12;

/// Maximum phase timer seconds accepted by `!set.remainingtime`.
pub const MAX_PHASE_SECONDS: f64 = 3600.0;

/// Competitive unlock level used by `/resetlevels confirm`.
pub const COMPETITIVE_LEVEL: u32 = 25;

/// Maximum account level accepted by `/border`.
pub const MAX_ACCOUNT_LEVEL: u32 = 5000;

/// Returns the canonical Staff channel descriptor (`kind = 2`).
pub fn staff_channel() -> Fields {
    Fields::from([
        (
            0,
            Value::Struct(id16(STAFF_CHANNEL_ID[0], STAFF_CHANNEL_ID[1])),
        ),
        (0x10, Value::Signed(STAFF_CHANNEL_KIND)),
        (0x14, Value::Signed(0)),
    ])
}

/// Reports whether `channel` is the Staff room.
pub fn is_staff_channel(channel: &Fields) -> bool {
    matches!(channel.get(&0x10), Some(Value::Signed(kind)) if *kind == STAFF_CHANNEL_KIND)
}

/// Enforces Staff channel access control. Non-staff accounts receive an explicit
/// permission denial message.
pub fn check_staff_channel_access(is_staff: bool) -> Result<(), &'static str> {
    if is_staff {
        Ok(())
    } else {
        Err("Permission denied: the Staff channel is restricted to staff and admins.")
    }
}

/// Builds the `20402` (join) or `20404` (leave) notification when an account's
/// staff status changes.
pub fn staff_changed_message(is_staff: bool) -> LobbyMessage {
    if is_staff {
        join_chat_channel(staff_channel())
    } else {
        leave_chat_channel(staff_channel())
    }
}

/// Formats the private reply sent when a staff member posts an unrecognized
/// command line in the Staff room.
pub fn unknown_staff_command_reply(text: &str) -> String {
    let command = text.split_whitespace().next().unwrap_or(text);
    format!("There is no command '{command}'. Nobody else sees this line.")
}

/// Wraps a BattleTag with the GM display marker when GM mode is active.
pub fn format_gm_tag(battle_tag: &str) -> String {
    format!("<GM> {battle_tag}")
}

/// Returns the group opcode for outgoing chat deliveries (`CHAT_IN`).
pub const fn staff_chat_group() -> u32 {
    CHAT_IN
}

/// Caller identity and permission context supplied to [`dispatch_command`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandCaller {
    pub account_name: String,
    pub is_admin: bool,
    pub in_custom_room: bool,
}

/// Outcome class for logging and UI feedback (mirrors OpenWatch `commandOutcome`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandOutcome {
    Done,
    Refused,
    Usage,
    Unavailable,
    PermissionDenied,
    AuditFailed,
}

impl CommandOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Refused => "refused",
            Self::Usage => "usage",
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission_denied",
            Self::AuditFailed => "audit_failed",
        }
    }
}

/// Result of attempting to dispatch a chat line as a command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DispatchResult {
    /// The line did not start with a command prefix or is not a known command;
    /// callers should deliver it as ordinary chat.
    NotACommand,
    /// The line was consumed as a command.
    Handled {
        command: String,
        outcome: CommandOutcome,
        reply: String,
    },
}

/// Team side selector for `!team`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TeamSide {
    Attack,
    Defend,
    None,
}

impl TeamSide {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "attack" => Some(Self::Attack),
            "defend" => Some(Self::Defend),
            "none" => Some(Self::None),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attack => "attack",
            Self::Defend => "defend",
            Self::None => "none",
        }
    }
}

/// Match ending mode for `!endgame`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameEnd {
    Victory,
    Defeat,
    Draw,
    Cheat,
}

impl GameEnd {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "draw" => Some(Self::Draw),
            "victory" => Some(Self::Victory),
            "defeat" => Some(Self::Defeat),
            "cheat" => Some(Self::Cheat),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Victory => "victory",
            Self::Defeat => "defeat",
            Self::Draw => "draw",
            Self::Cheat => "cheat",
        }
    }
}

/// PvE difficulty modifier accepted by `!hero`, `!bot`, `!ally`, and `!pocket`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Difficulty {
    Normal,
    Hard,
    Expert,
    Legendary,
}

impl Difficulty {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "hard" => Some(Self::Hard),
            "expert" => Some(Self::Expert),
            "legendary" => Some(Self::Legendary),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Hard => "hard",
            Self::Expert => "expert",
            Self::Legendary => "legendary",
        }
    }
}

/// Bot spawn options parsed from `!bot`, `!ally`, and `!pocket`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BotOptions {
    pub ally_team: bool,
    pub pocket: bool,
    pub ally_ai: bool,
    pub puppet: bool,
    pub difficulty: Option<Difficulty>,
}

/// Map launch request parsed from `!map`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MapRequest {
    pub map: String,
    pub mode: Option<String>,
    pub players_per_team: Option<u32>,
}

/// Toggleable test boost kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoostKind {
    Nano,
    Damage,
    Supercharge,
    Lamp,
    NoCooldown,
    InfiniteUltimate,
    InfiniteAmmo,
}

impl BoostKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nano => "nano",
            Self::Damage => "dmgboost",
            Self::Supercharge => "supercharge",
            Self::Lamp => "lamp",
            Self::NoCooldown => "nocd",
            Self::InfiniteUltimate => "infult",
            Self::InfiniteAmmo => "infammo",
        }
    }
}

/// Parsed chat command name and trimmed argument tail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RawCommand<'a> {
    pub prefix: char,
    pub name: String,
    pub rest: &'a str,
}

/// Extracts a command prefix (`!`, `/`, or `.`), lowercased name, and trimmed args.
pub fn parse_raw_command(text: &str) -> Option<RawCommand<'_>> {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix = chars.next()?;
    if !matches!(prefix, '!' | '/' | '.') {
        return None;
    }
    let after_prefix = &trimmed[prefix.len_utf8()..];
    if after_prefix.is_empty() {
        return None;
    }
    let (name, rest) = match after_prefix.find(char::is_whitespace) {
        Some(idx) => (&after_prefix[..idx], after_prefix[idx..].trim()),
        None => (after_prefix, ""),
    };
    if name.is_empty() {
        return None;
    }
    Some(RawCommand {
        prefix,
        name: name.to_ascii_lowercase(),
        rest,
    })
}

/// Returns `true` for commands that any member of a custom game room may invoke.
pub fn is_custom_room_command(name: &str) -> bool {
    matches!(name, "team1" | "team2")
}

/// Returns `true` if `name` is a recognized admin, match-control, moderation, or card command.
pub fn is_known_command(name: &str) -> bool {
    matches!(
        name,
        "hero"
            | "leave"
            | "map"
            | "ult"
            | "heal"
            | "bot"
            | "bots"
            | "ally"
            | "pocket"
            | "puppet"
            | "forcemap"
            | "set.remainingtime"
            | "team"
            | "team1"
            | "team2"
            | "nano"
            | "dmgboost"
            | "supercharge"
            | "lamp"
            | "nocd"
            | "infult"
            | "infammo"
            | "norecoil"
            | "endgame"
            | "theme"
            | "que"
            | "gmmode"
            | "kick"
            | "ban"
            | "suspend"
            | "silence"
            | "testban"
            | "unsilence"
            | "unsuspend"
            | "unban"
            | "rename"
            | "border"
            | "resetlevels"
    )
}

/// Fail-closed audit recorder invoked before every mutating command executes.
///
/// Implemented by `orpheus::server::audit_log::AuditLog`.
pub trait AuditSink {
    fn record(
        &self,
        actor: &str,
        act: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String>;
}

/// Reply returned by a [`CommandHost`] execution method.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostReply {
    pub outcome: CommandOutcome,
    pub message: String,
}

impl HostReply {
    pub fn done(message: impl Into<String>) -> Self {
        Self {
            outcome: CommandOutcome::Done,
            message: message.into(),
        }
    }

    pub fn refused(message: impl Into<String>) -> Self {
        Self {
            outcome: CommandOutcome::Refused,
            message: message.into(),
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            outcome: CommandOutcome::Usage,
            message: message.into(),
        }
    }
}

/// Decoupled host backend for match-control, moderation, and card commands.
/// Keeping this trait in `orpheus-lobby` preserves the crate boundary against
/// simulation (`orpheus`).
pub trait CommandHost {
    fn is_target_admin(&self, target: &str) -> bool;

    fn switch_hero(
        &mut self,
        caller: &str,
        query: &str,
        target: Option<&str>,
        difficulty: Option<Difficulty>,
    ) -> HostReply;

    fn load_map(&mut self, caller: &str, request: &MapRequest) -> HostReply;

    fn set_team_side(&mut self, caller: &str, side: TeamSide) -> HostReply;

    fn move_to_team(&mut self, caller: &str, team_index: u8) -> HostReply;

    fn fill_ultimate(&mut self, caller: &str) -> HostReply;

    fn heal_player(&mut self, caller: &str) -> HostReply;

    fn spawn_bot(&mut self, caller: &str, query: &str, options: &BotOptions) -> HostReply;

    fn list_bots(&self, page: u32) -> HostReply;

    fn remove_bot(&mut self, caller: &str) -> HostReply;

    fn remove_all_bots(&mut self, caller: &str) -> HostReply;

    fn toggle_puppet(&mut self, caller: &str) -> HostReply;

    fn end_game(&mut self, caller: &str, end: GameEnd) -> HostReply;

    fn leave_match(&mut self, caller: &str) -> HostReply;

    fn force_map(&mut self, caller: &str, map: Option<&str>) -> HostReply;

    fn set_remaining_time(&mut self, caller: &str, seconds: f64) -> HostReply;

    fn toggle_boost(&mut self, caller: &str, boost: BoostKind, target: Option<&str>) -> HostReply;

    fn toggle_gm_mode(&mut self, caller: &str) -> HostReply;

    fn set_theme(&mut self, caller: &str, theme: &str) -> HostReply;

    fn queue_mode(&mut self, caller: &str, mode: &str) -> HostReply;

    fn moderate(
        &mut self,
        caller: &str,
        act: &str,
        target: &str,
        args: &BTreeMap<String, String>,
    ) -> HostReply;
}

/// Parses `!map <query> [mode|auto] [players_per_team]`.
pub fn parse_map_request(text: &str) -> Option<MapRequest> {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let mut players_per_team = None;
    if words.len() >= 2 {
        if let Ok(n) = words[words.len() - 1].parse::<u32>() {
            if (1..=MAX_MAP_PLAYERS).contains(&n) {
                players_per_team = Some(n);
                words.pop();
            }
        }
    }
    let mut mode = None;
    if words.len() >= 2 {
        let last = words[words.len() - 1];
        if last.eq_ignore_ascii_case("auto") {
            words.pop();
        } else if looks_like_mode_token(last) {
            mode = Some(last.to_owned());
            words.pop();
        }
    }
    if words.is_empty() {
        return None;
    }
    Some(MapRequest {
        map: words.join(" "),
        mode,
        players_per_team,
    })
}

fn looks_like_mode_token(token: &str) -> bool {
    if let Some(hex) = token
        .strip_prefix("0x")
        .or_else(|| token.strip_prefix("0X"))
    {
        return !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit());
    }
    if let Some((left, right)) = token.split_once('.') {
        return !left.is_empty()
            && !right.is_empty()
            && left.chars().all(|c| c.is_ascii_hexdigit())
            && right.chars().all(|c| c.is_ascii_hexdigit());
    }
    false
}

/// Splits an optional trailing difficulty keyword off `text`.
pub fn split_last_difficulty(text: &str) -> (&str, Option<Difficulty>) {
    let trimmed = text.trim();
    if let Some(idx) = trimmed.rfind(char::is_whitespace) {
        if let Some(diff) = Difficulty::parse(&trimmed[idx..]) {
            return (trimmed[..idx].trim_end(), Some(diff));
        }
    }
    (trimmed, None)
}

/// Parses `!bot <query> [self|-self] [difficulty] [0|1]`.
pub fn parse_bot_request(text: &str) -> (String, BotOptions) {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let mut opts = BotOptions::default();
    if words.len() > 1 {
        match words[words.len() - 1] {
            "0" => {
                opts.puppet = false;
                words.pop();
            }
            "1" => {
                opts.puppet = true;
                words.pop();
            }
            _ => {}
        }
    }
    while words.len() > 1 {
        let last = words[words.len() - 1];
        if let Some(diff) = Difficulty::parse(last) {
            opts.difficulty = Some(diff);
            words.pop();
        } else if last.eq_ignore_ascii_case("self") {
            opts.ally_team = true;
            words.pop();
        } else if last.eq_ignore_ascii_case("-self") {
            opts.ally_team = false;
            words.pop();
        } else {
            break;
        }
    }
    (words.join(" "), opts)
}

/// Validates a new display name (3-12 ASCII alphanumeric chars, starting with a letter).
pub fn is_valid_new_name(name: &str) -> bool {
    let len = name.chars().count();
    if !(3..=12).contains(&len) {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric())
}

fn next_word(text: &str) -> (&str, &str) {
    let trimmed = text.trim();
    match trimmed.find(char::is_whitespace) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    }
}

fn normalize_duration(raw: &str, bare_is_hours: bool) -> String {
    if bare_is_hours && !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
        format!("{raw}h")
    } else {
        raw.to_owned()
    }
}

fn record_then_run<F>(
    audit: &dyn AuditSink,
    actor: &str,
    act: &str,
    fields: BTreeMap<String, String>,
    run: F,
) -> (CommandOutcome, String)
where
    F: FnOnce() -> HostReply,
{
    if let Err(err) = audit.record(actor, act, &fields) {
        return (
            CommandOutcome::AuditFailed,
            format!("Action refused: audit log failed ({err})."),
        );
    }
    let reply = run();
    (reply.outcome, reply.message)
}

/// Dispatches an incoming chat line against the permission gate, audit log,
/// wordlist checker, and [`CommandHost`].
pub fn dispatch_command(
    caller: &CommandCaller,
    text: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
    wordlists: &WordlistFilter,
) -> DispatchResult {
    let Some(raw) = parse_raw_command(text) else {
        return DispatchResult::NotACommand;
    };
    if !is_known_command(&raw.name) {
        return DispatchResult::NotACommand;
    }

    let allowed = caller.is_admin || (caller.in_custom_room && is_custom_room_command(&raw.name));
    if !allowed {
        return DispatchResult::Handled {
            command: raw.name.clone(),
            outcome: CommandOutcome::PermissionDenied,
            reply: format!(
                "Permission denied: '{}{}' requires admin privileges.",
                raw.prefix, raw.name
            ),
        };
    }

    let actor = caller.account_name.as_str();
    let rest = raw.rest;
    let (outcome, reply) = match raw.name.as_str() {
        "hero" => handle_hero(actor, rest, host, audit),
        "map" => handle_map(actor, rest, host, audit),
        "team" => handle_team(actor, rest, host, audit),
        "team1" => handle_team_number(actor, 0, host, audit),
        "team2" => handle_team_number(actor, 1, host, audit),
        "ult" => record_then_run(audit, actor, "chat.ult", BTreeMap::new(), || {
            host.fill_ultimate(actor)
        }),
        "heal" => record_then_run(audit, actor, "chat.heal", BTreeMap::new(), || {
            host.heal_player(actor)
        }),
        "bot" => handle_bot(actor, rest, host, audit),
        "bots" => handle_bots(actor, rest, host, audit),
        "ally" => handle_follower(actor, rest, false, host, audit),
        "pocket" => handle_follower(actor, rest, true, host, audit),
        "puppet" => record_then_run(audit, actor, "chat.puppet", BTreeMap::new(), || {
            host.toggle_puppet(actor)
        }),
        "endgame" => handle_endgame(actor, rest, host, audit),
        "leave" => record_then_run(audit, actor, "chat.leave", BTreeMap::new(), || {
            host.leave_match(actor)
        }),
        "forcemap" => handle_forcemap(actor, rest, host, audit),
        "set.remainingtime" => handle_remaining_time(actor, rest, host, audit),
        "nano" => handle_boost(actor, BoostKind::Nano, rest, host, audit),
        "dmgboost" => handle_boost(actor, BoostKind::Damage, rest, host, audit),
        "supercharge" => handle_boost(actor, BoostKind::Supercharge, rest, host, audit),
        "lamp" => handle_boost(actor, BoostKind::Lamp, rest, host, audit),
        "nocd" => handle_boost(actor, BoostKind::NoCooldown, rest, host, audit),
        "infult" => handle_boost(actor, BoostKind::InfiniteUltimate, rest, host, audit),
        "infammo" => handle_boost(actor, BoostKind::InfiniteAmmo, rest, host, audit),
        "norecoil" => (
            CommandOutcome::Refused,
            ".norecoil is disabled in release builds.".to_owned(),
        ),
        "gmmode" => {
            if !rest.is_empty() {
                (
                    CommandOutcome::Usage,
                    "Use !gmmode alone to toggle GM mode.".to_owned(),
                )
            } else {
                record_then_run(audit, actor, "chat.gmmode", BTreeMap::new(), || {
                    host.toggle_gm_mode(actor)
                })
            }
        }
        "theme" => handle_simple_arg(
            actor,
            "chat.theme",
            "theme",
            rest,
            |v| host.set_theme(actor, v),
            audit,
        ),
        "que" => handle_simple_arg(
            actor,
            "chat.que",
            "mode",
            rest,
            |v| host.queue_mode(actor, v),
            audit,
        ),
        "kick" => handle_kick(actor, rest, host, audit),
        "ban" => handle_ban(actor, rest, host, audit),
        "suspend" => handle_suspend(actor, rest, host, audit),
        "silence" => handle_silence(actor, rest, host, audit),
        "testban" => handle_testban(actor, rest, host, audit),
        "unsilence" => handle_lift(actor, "unsilence", "account.unsilence", rest, host, audit),
        "unsuspend" => handle_lift(actor, "unsuspend", "account.unsuspend", rest, host, audit),
        "unban" => handle_lift(actor, "unban", "account.unban", rest, host, audit),
        "rename" => handle_rename(actor, rest, host, audit, wordlists),
        "border" => handle_border(actor, rest, host, audit),
        "resetlevels" => handle_reset_levels(actor, rest, host, audit),
        _ => return DispatchResult::NotACommand,
    };

    DispatchResult::Handled {
        command: raw.name,
        outcome,
        reply,
    }
}

fn handle_hero(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if rest.is_empty() {
        return (
            CommandOutcome::Usage,
            "Use !hero <hero> [player] [difficulty].".to_owned(),
        );
    }
    let (without_diff, difficulty) = split_last_difficulty(rest);
    let (query, target) = match without_diff.rfind(char::is_whitespace) {
        Some(idx) => (
            without_diff[..idx].trim_end(),
            Some(without_diff[idx..].trim()),
        ),
        None => (without_diff, None),
    };
    let mut fields = BTreeMap::from([("hero".to_owned(), query.to_owned())]);
    if let Some(t) = target {
        fields.insert("target".to_owned(), t.to_owned());
    }
    if let Some(d) = difficulty {
        fields.insert("difficulty".to_owned(), d.as_str().to_owned());
    }
    record_then_run(audit, actor, "chat.hero", fields, || {
        host.switch_hero(actor, query, target, difficulty)
    })
}

fn handle_map(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let Some(req) = parse_map_request(rest) else {
        return (
            CommandOutcome::Usage,
            "Use !map <map> [mode|auto] [players per team, 1 to 12].".to_owned(),
        );
    };
    let mut fields = BTreeMap::from([("map".to_owned(), req.map.clone())]);
    if let Some(mode) = &req.mode {
        fields.insert("mode".to_owned(), mode.clone());
    }
    if let Some(players) = req.players_per_team {
        fields.insert("players".to_owned(), players.to_string());
    }
    record_then_run(audit, actor, "chat.map", fields, || {
        host.load_map(actor, &req)
    })
}

fn handle_team(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let Some(side) = TeamSide::parse(rest) else {
        return (
            CommandOutcome::Usage,
            "Use !team attack, !team defend, or !team none.".to_owned(),
        );
    };
    let fields = BTreeMap::from([("side".to_owned(), side.as_str().to_owned())]);
    record_then_run(audit, actor, "chat.team", fields, || {
        host.set_team_side(actor, side)
    })
}

fn handle_team_number(
    actor: &str,
    team_index: u8,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let fields = BTreeMap::from([("team".to_owned(), (team_index + 1).to_string())]);
    record_then_run(audit, actor, "chat.team", fields, || {
        host.move_to_team(actor, team_index)
    })
}

fn handle_bot(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let (first, tail) = next_word(rest);
    if first.eq_ignore_ascii_case("list") {
        let page = if tail.is_empty() {
            1
        } else {
            match tail.parse::<u32>() {
                Ok(p) if p >= 1 => p,
                _ => return (CommandOutcome::Usage, "Use !bot list [page].".to_owned()),
            }
        };
        let reply = host.list_bots(page);
        return (reply.outcome, reply.message);
    }
    if rest.eq_ignore_ascii_case("remove") {
        let fields = BTreeMap::from([("action".to_owned(), "remove".to_owned())]);
        return record_then_run(audit, actor, "chat.bot", fields, || host.remove_bot(actor));
    }
    let (query, opts) = parse_bot_request(rest);
    if query.is_empty() {
        return (
            CommandOutcome::Usage,
            "Use !bot <hero/NPC> [self|-self] [difficulty] [0|1], !bot list [page], or !bot remove."
                .to_owned(),
        );
    }
    let mut fields = BTreeMap::from([
        ("hero".to_owned(), query.clone()),
        (
            "team".to_owned(),
            if opts.ally_team { "self" } else { "enemy" }.to_owned(),
        ),
        ("puppet".to_owned(), opts.puppet.to_string()),
    ]);
    if let Some(d) = opts.difficulty {
        fields.insert("difficulty".to_owned(), d.as_str().to_owned());
    }
    record_then_run(audit, actor, "chat.bot", fields, || {
        host.spawn_bot(actor, &query, &opts)
    })
}

fn handle_bots(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if !rest.eq_ignore_ascii_case("off") {
        return (
            CommandOutcome::Usage,
            "Use !bots off to remove your bots.".to_owned(),
        );
    }
    record_then_run(audit, actor, "chat.bots_off", BTreeMap::new(), || {
        host.remove_all_bots(actor)
    })
}

fn handle_follower(
    actor: &str,
    rest: &str,
    pocket: bool,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let (cmd, act) = if pocket {
        ("pocket", "chat.pocket")
    } else {
        ("ally", "chat.ally")
    };
    if rest.is_empty() {
        return (
            CommandOutcome::Usage,
            format!("Use !{cmd} <hero> [difficulty]. !bots off removes it."),
        );
    }
    let (query, difficulty) = split_last_difficulty(rest);
    let opts = BotOptions {
        ally_team: true,
        pocket,
        ally_ai: !pocket,
        puppet: false,
        difficulty,
    };
    let mut fields = BTreeMap::from([("hero".to_owned(), query.to_owned())]);
    if let Some(d) = difficulty {
        fields.insert("difficulty".to_owned(), d.as_str().to_owned());
    }
    record_then_run(audit, actor, act, fields, || {
        host.spawn_bot(actor, query, &opts)
    })
}

fn handle_endgame(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let Some(end) = GameEnd::parse(rest) else {
        return (
            CommandOutcome::Usage,
            "Use !endgame victory, !endgame defeat, !endgame draw, or !endgame cheat.".to_owned(),
        );
    };
    let fields = BTreeMap::from([("outcome".to_owned(), end.as_str().to_owned())]);
    record_then_run(audit, actor, "chat.endgame", fields, || {
        host.end_game(actor, end)
    })
}

fn handle_forcemap(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if rest.is_empty() {
        let reply = host.force_map(actor, None);
        return (reply.outcome, reply.message);
    }
    let fields = BTreeMap::from([("map".to_owned(), rest.to_owned())]);
    record_then_run(audit, actor, "chat.forcemap", fields, || {
        host.force_map(actor, Some(rest))
    })
}

fn handle_remaining_time(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let Ok(seconds) = rest.parse::<f64>() else {
        return (
            CommandOutcome::Usage,
            format!("Use !set.remainingtime <seconds>, above 0 and at most {MAX_PHASE_SECONDS}."),
        );
    };
    if !(seconds > 0.0 && seconds <= MAX_PHASE_SECONDS) {
        return (
            CommandOutcome::Usage,
            format!("Use !set.remainingtime <seconds>, above 0 and at most {MAX_PHASE_SECONDS}."),
        );
    }
    let fields = BTreeMap::from([("seconds".to_owned(), seconds.to_string())]);
    record_then_run(audit, actor, "chat.remaining_time", fields, || {
        host.set_remaining_time(actor, seconds)
    })
}

fn handle_boost(
    actor: &str,
    boost: BoostKind,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if boost != BoostKind::Nano && !rest.is_empty() {
        return (
            CommandOutcome::Usage,
            format!(
                "Use !{} alone: it applies to your own hero.",
                boost.as_str()
            ),
        );
    }
    let target = (!rest.is_empty()).then_some(rest);
    let mut fields = BTreeMap::from([("boost".to_owned(), boost.as_str().to_owned())]);
    if let Some(t) = target {
        fields.insert("target".to_owned(), t.to_owned());
    }
    record_then_run(audit, actor, "chat.boost", fields, || {
        host.toggle_boost(actor, boost, target)
    })
}

fn handle_simple_arg<F>(
    actor: &str,
    act: &str,
    key: &str,
    rest: &str,
    run: F,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String)
where
    F: FnOnce(&str) -> HostReply,
{
    if rest.is_empty() {
        return (CommandOutcome::Usage, format!("Missing {key} argument."));
    }
    let fields = BTreeMap::from([(key.to_owned(), rest.to_owned())]);
    record_then_run(audit, actor, act, fields, || run(rest))
}

fn moderate_guarded(
    actor: &str,
    act: &str,
    target: &str,
    mut fields: BTreeMap<String, String>,
    allow_self_admin: bool,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if host.is_target_admin(target) && !(allow_self_admin && target.eq_ignore_ascii_case(actor)) {
        return (CommandOutcome::Refused, format!("{target} is an admin."));
    }
    fields.insert("name".to_owned(), target.to_owned());
    let audit_fields = fields.clone();
    record_then_run(audit, actor, act, audit_fields, || {
        host.moderate(actor, act, target, &fields)
    })
}

fn handle_kick(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if rest.is_empty() {
        return (CommandOutcome::Usage, "Use /kick <player>.".to_owned());
    }
    moderate_guarded(
        actor,
        "account.kick",
        rest,
        BTreeMap::new(),
        false,
        host,
        audit,
    )
}

fn handle_ban(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if rest.is_empty() {
        return (
            CommandOutcome::Usage,
            "Use /ban <player> [reason].".to_owned(),
        );
    }
    let (target, reason) = next_word(rest);
    let mut fields = BTreeMap::new();
    if !reason.is_empty() {
        fields.insert("reason".to_owned(), reason.to_owned());
    }
    moderate_guarded(actor, "account.ban", target, fields, false, host, audit)
}

fn handle_suspend(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let (target, tail) = next_word(rest);
    let (until, reason) = next_word(tail);
    if target.is_empty() || until.is_empty() {
        return (
            CommandOutcome::Usage,
            "Use /suspend <player> <hours|duration> [reason].".to_owned(),
        );
    }
    let mut fields = BTreeMap::from([("until".to_owned(), normalize_duration(until, true))]);
    if !reason.is_empty() {
        fields.insert("reason".to_owned(), reason.to_owned());
    }
    moderate_guarded(actor, "account.suspend", target, fields, false, host, audit)
}

fn handle_silence(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let (target, tail) = next_word(rest);
    let (until, reason) = next_word(tail);
    if target.is_empty() || until.is_empty() {
        return (
            CommandOutcome::Usage,
            "Use /silence <player> <time|permanent> [reason].".to_owned(),
        );
    }
    let mut fields = BTreeMap::from([("until".to_owned(), until.to_owned())]);
    if !reason.is_empty() {
        fields.insert("reason".to_owned(), reason.to_owned());
    }
    moderate_guarded(actor, "account.silence", target, fields, false, host, audit)
}

fn handle_testban(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let target = if rest.is_empty() { actor } else { rest };
    moderate_guarded(
        actor,
        "account.testban",
        target,
        BTreeMap::new(),
        true,
        host,
        audit,
    )
}

fn handle_lift(
    actor: &str,
    cmd: &str,
    act: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if rest.is_empty() {
        return (CommandOutcome::Usage, format!("Use /{cmd} <player>."));
    }
    moderate_guarded(actor, act, rest, BTreeMap::new(), false, host, audit)
}

fn handle_rename(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
    wordlists: &WordlistFilter,
) -> (CommandOutcome, String) {
    let (target, raw_to) = next_word(rest);
    let to = raw_to.trim_matches(|c| c == '"' || c == ' ');
    if target.is_empty() || !is_valid_new_name(to) {
        return (
            CommandOutcome::Usage,
            "Use /rename <player> <new name>. A name has 3 to 12 letters and digits and starts with a letter."
                .to_owned(),
        );
    }
    if wordlists.is_bad_name(to) {
        return (
            CommandOutcome::Refused,
            format!("Nothing done to {target}: the new name is not allowed by the name filter."),
        );
    }
    let fields = BTreeMap::from([("to".to_owned(), to.to_owned())]);
    moderate_guarded(actor, "account.rename", target, fields, true, host, audit)
}

fn handle_border(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    let (target, raw_level) = next_word(rest);
    let level = raw_level.to_ascii_lowercase();
    let valid_level = level == "off"
        || level
            .parse::<u32>()
            .is_ok_and(|n| (1..=MAX_ACCOUNT_LEVEL).contains(&n));
    if target.is_empty() || !valid_level {
        return (
            CommandOutcome::Usage,
            "Use /border <player> <level> or /border <player> off.".to_owned(),
        );
    }
    let fields = BTreeMap::from([("level".to_owned(), level)]);
    moderate_guarded(actor, "account.border", target, fields, true, host, audit)
}

fn handle_reset_levels(
    actor: &str,
    rest: &str,
    host: &mut dyn CommandHost,
    audit: &dyn AuditSink,
) -> (CommandOutcome, String) {
    if !rest.eq_ignore_ascii_case("confirm") {
        return (
            CommandOutcome::Usage,
            format!(
                "This resets every account to level {COMPETITIVE_LEVEL}. Type /resetlevels confirm to proceed."
            ),
        );
    }
    let fields = BTreeMap::from([("level".to_owned(), COMPETITIVE_LEVEL.to_string())]);
    let audit_fields = fields.clone();
    record_then_run(audit, actor, "level.all", audit_fields, || {
        host.moderate(actor, "level.all", "*", &fields)
    })
}

#[cfg(test)]
mod tests;
