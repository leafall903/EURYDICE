//! Server-side account lifecycle, atomic balance adjustments, and catalog-driven
//! item grants with live connected-session push messages.
//!
//! Provenance: Validation bounds (`MAX_BALANCE = i32::MAX`, `MAX_LEVEL = 9999`,
//! `MAX_BOXES_PER_ACT = 1000`, `MAX_ANNOUNCED_ITEMS = 400`), BattleTag name rules,
//! signed `N`/`+N`/`-N` balance parsing, and `.removed-<UTC>` soft-delete archive
//! semantics are adapted from OpenWatch `internal/accounts/balance.go`,
//! `internal/accounts/registry.go`, and `docs/ADMIN-PROTOCOL.md` (commit `45b5c2ce`,
//! OpenWatch Snapshot License 1.0). EURYDICE's atomic `edit_profile` transactions
//! (`CMP-B02`), exclusive `persist_noclobber` creation, and existing `Profile` JSON
//! serialization format are preserved.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::collection::{Collection, HERO_CATALOG, PROGRESSION};
use crate::jam_codec::{Fields, Value as JamValue};
use crate::lobby_transport::LobbyMessage;

use super::{
    Account, Accounts, BOT_NAME, BOX_TYPES, LootBox, Profile, account_id_for, creation_seconds,
    name_key, new_profile, parse_guid, read_profile, write_profile_with_account,
};

/// Highest credits, competitive points, and league tokens accepted by the client (`i32::MAX`).
pub const MAX_BALANCE: i64 = i32::MAX as i64;
/// Minimum valid account level.
pub const MIN_LEVEL: i64 = 1;
/// Maximum valid account level shown in the 4-digit menu field.
pub const MAX_LEVEL: i64 = 9_999;
/// Maximum unopened loot boxes a single admin act may add so sign-in/live frames stay bounded.
pub const MAX_BOXES_PER_ACT: u64 = 1_000;
/// Maximum newly granted items pushed individually via `24901`/`24301` before falling back
/// to full `24300`/`24900` list refreshes.
pub const MAX_ANNOUNCED_ITEMS: usize = 400;

const MAX_NAME_RUNES: usize = 64;
const MIN_NEW_NAME_RUNES: usize = 3;
const MAX_NEW_NAME_RUNES: usize = 12;
const HEX_RUN_LIMIT: usize = 32;

/// Progression service opcodes for live balance and level updates.
const CREDITS_UPDATED: u32 = 24307;
const COMP_POINTS_UPDATED: u32 = 24308;
const LEAGUE_TOKENS_UPDATED: u32 = 24309;
const LEVEL_UPDATED: u32 = 24313;
const PROGRESSION_SNAPSHOT: u32 = 24300;
const HERO_CATALOG_SNAPSHOT: u32 = 24900;

/// Reserved Windows device names rejected as account filenames.
const RESERVED_FILE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn is_disallowed_letter(c: char) -> bool {
    let cp = c as u32;
    // Full-width forms and Hangul fillers render blank or spoof ASCII letters.
    (0xFF00..=0xFFEF).contains(&cp)
        || matches!(cp, 0x115F | 0x1160 | 0x3164)
        // Common Unicode modifier letters (Lm).
        || (0x02B0..=0x02FF).contains(&cp)
        || matches!(cp, 0x0559 | 0x0640 | 0x06E5 | 0x06E6 | 0x3005 | 0x3031..=0x3035 | 0x309D | 0x309E | 0x30FC..=0x30FE)
        || (0x1D2C..=0x1D6A).contains(&cp)
}

/// Validates an existing account name (1..=64 safe filename characters, no Windows reserved
/// device name, not the built-in bot name, no 32+ consecutive hex digits).
pub fn valid_name(raw: &str) -> io::Result<()> {
    let name = raw.trim();
    let mut len = 0usize;
    let mut hex_run = 0usize;
    for c in name.chars() {
        if !(c.is_alphanumeric() || matches!(c, '-' | '_' | ' ')) {
            return Err(invalid_input(format!("invalid account name: {name:?}")));
        }
        len += 1;
        if c.is_ascii_hexdigit() {
            hex_run += 1;
            if hex_run >= HEX_RUN_LIMIT {
                return Err(invalid_input(format!(
                    "account name {name:?} contains {HEX_RUN_LIMIT} hex digits in a row"
                )));
            }
        } else {
            hex_run = 0;
        }
    }
    let lower = name.to_ascii_lowercase();
    if len == 0
        || len > MAX_NAME_RUNES
        || RESERVED_FILE_NAMES.contains(&lower.as_str())
        || name.eq_ignore_ascii_case(BOT_NAME)
    {
        return Err(invalid_input(format!("invalid account name: {name:?}")));
    }
    Ok(())
}

/// Validates a new account name against BattleTag rules: must pass [`valid_name`], contain
/// no leading/trailing whitespace, be 3..=12 characters long, start with a non-modifier
/// alphabetic letter, and contain only non-modifier letters and ASCII digits thereafter.
pub fn valid_new_name(raw: &str) -> io::Result<()> {
    if raw != raw.trim() {
        return Err(invalid_input(format!(
            "account name {raw:?} must not have leading or trailing whitespace"
        )));
    }
    valid_name(raw)?;
    let chars: Vec<char> = raw.chars().collect();
    if !(MIN_NEW_NAME_RUNES..=MAX_NEW_NAME_RUNES).contains(&chars.len()) {
        return Err(invalid_input(format!(
            "account name {raw:?} must be {MIN_NEW_NAME_RUNES} to {MAX_NEW_NAME_RUNES} letters and digits starting with a letter"
        )));
    }
    for (idx, &c) in chars.iter().enumerate() {
        let valid_char =
            (c.is_alphabetic() && !is_disallowed_letter(c)) || (idx > 0 && c.is_ascii_digit());
        if !valid_char {
            return Err(invalid_input(format!(
                "account name {raw:?} is not a valid BattleTag name"
            )));
        }
    }
    Ok(())
}

/// Formats a UTC `SystemTime` as `YYYYMMDDTHHMMSSZ` for `.removed-<UTC>` archive suffixes.
pub fn delete_archive_suffix(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map_or(0i64, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Howard Hinnant's `civil_from_days`: converts days since `1970-01-01` to `(Y, M, D)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + i64::from(m <= 2);
    (year, m, d)
}

/// Parses an operator balance adjustment (`N`, `+N`, or `-N`) within `low..=high` using
/// checked `i128` arithmetic so overflow is impossible.
pub fn parse_balance_change(
    what: &str,
    current: i64,
    text: &str,
    low: i64,
    high: i64,
) -> io::Result<i64> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(invalid_input(format!(
            "{what}: {text:?} is not a number, +number or -number"
        )));
    }
    let (sign, digits) = if let Some(rest) = trimmed.strip_prefix('+') {
        (Some('+'), rest)
    } else if let Some(rest) = trimmed.strip_prefix('-') {
        (Some('-'), rest)
    } else {
        (None, trimmed)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_input(format!(
            "{what}: {text:?} is not a number, +number or -number"
        )));
    }
    let n: u64 = digits.parse().map_err(|_| {
        invalid_input(format!(
            "{what}: {text:?} is out of range for a balance change"
        ))
    })?;
    let next = match sign {
        Some('+') => i128::from(current) + i128::from(n),
        Some('-') => i128::from(current) - i128::from(n),
        _ => i128::from(n),
    };
    if next < i128::from(low) || next > i128::from(high) {
        return Err(invalid_input(format!(
            "{what} would be {next}, and must be between {low} and {high}"
        )));
    }
    i64::try_from(next)
        .map_err(|_| invalid_input(format!("{what} would be {next}, which exceeds i64")))
}

/// Requested adjustments for `account.balance`. Every supplied field is validated and
/// applied atomically inside one `edit_profile` transaction; if any field fails, nothing changes.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BalanceUpdate {
    pub credits: Option<String>,
    pub comp_points: Option<String>,
    pub league_tokens: Option<String>,
    pub level: Option<String>,
    pub boxes: Option<String>,
    pub box_type: Option<String>,
}

impl BalanceUpdate {
    fn has_any_change(&self) -> bool {
        self.credits.is_some()
            || self.comp_points.is_some()
            || self.league_tokens.is_some()
            || self.level.is_some()
            || self.boxes.is_some()
    }
}

/// Post-commit balance snapshot and live push messages for a connected session.
#[derive(Clone, Debug, PartialEq)]
pub struct BalanceSnapshot {
    pub level: i64,
    pub credits: i64,
    pub comp_points: i64,
    pub league_tokens: i64,
    pub boxes_by_type: Vec<(i32, u64)>,
    pub changed_fields: Vec<&'static str>,
    pub live_messages: Vec<LobbyMessage>,
}

fn validate_box_type(raw: Option<&str>) -> io::Result<i32> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    let box_type: i32 = text
        .parse()
        .map_err(|_| invalid_input(format!("invalid box_type: {text:?}")))?;
    if !BOX_TYPES.iter().any(|&(known, _)| known == box_type) {
        return Err(invalid_input(format!("unknown box_type: {box_type}")));
    }
    Ok(box_type)
}

fn box_count_of(profile: &Profile, box_type: i32) -> u64 {
    profile
        .loot_boxes
        .iter()
        .filter(|b| b.box_type == box_type)
        .count() as u64
}

fn non_empty_boxes_by_type(profile: &Profile) -> Vec<(i32, u64)> {
    let mut counts = BTreeMap::new();
    for b in &profile.loot_boxes {
        *counts.entry(b.box_type).or_insert(0u64) += 1;
    }
    counts.into_iter().collect()
}

fn set_profile_boxes(profile: &mut Profile, box_type: i32, target: u64) -> io::Result<()> {
    let have = box_count_of(profile, box_type);
    if have == target {
        return Ok(());
    }
    if target > have {
        let to_add = target - have;
        if to_add > MAX_BOXES_PER_ACT {
            return Err(invalid_input(format!(
                "boxes would add {to_add}, and at most {MAX_BOXES_PER_ACT} may be added at once"
            )));
        }
        let _added: Vec<LootBox> = profile.add_boxes(box_type, to_add)?;
        return Ok(());
    }
    // Build a new Vec so any concurrent encoder holding a snapshot stays unaffected.
    let mut kept = Vec::with_capacity(profile.loot_boxes.len() - (have - target) as usize);
    let mut seen = 0u64;
    for item in &profile.loot_boxes {
        if item.box_type == box_type {
            seen += 1;
            if seen > target {
                continue;
            }
        }
        kept.push(item.clone());
    }
    profile.loot_boxes = kept;
    Ok(())
}

impl Account {
    /// Applies all supplied balance, level, and loot-box adjustments atomically via
    /// [`Account::edit_profile`]. If any field is invalid or out of range, no field is
    /// modified in memory or on disk.
    pub fn apply_balance_update(&self, update: &BalanceUpdate) -> io::Result<BalanceSnapshot> {
        if !update.has_any_change() {
            return Err(invalid_input(
                "at least one of credits, comp_points, league_tokens, level, or boxes is required",
            ));
        }
        // Validate box_type even when boxes is omitted, matching admin protocol semantics.
        let box_type = validate_box_type(update.box_type.as_deref())?;

        let committed = self.edit_profile(|profile| {
            let mut changed_fields = Vec::new();
            let mut live_messages = Vec::new();

            if let Some(raw) = update.credits.as_deref() {
                let next = parse_balance_change("credits", profile.credits, raw, 0, MAX_BALANCE)?;
                profile.credits = next;
                changed_fields.push("credits");
                live_messages.push((
                    PROGRESSION,
                    CREDITS_UPDATED,
                    Fields::from([(0x78, JamValue::Signed(next))]),
                ));
            }
            if let Some(raw) = update.comp_points.as_deref() {
                let next = parse_balance_change(
                    "competitive points",
                    profile.comp_points,
                    raw,
                    0,
                    MAX_BALANCE,
                )?;
                profile.comp_points = next;
                changed_fields.push("comp_points");
                live_messages.push((
                    PROGRESSION,
                    COMP_POINTS_UPDATED,
                    Fields::from([(0x78, JamValue::Signed(next))]),
                ));
            }
            if let Some(raw) = update.league_tokens.as_deref() {
                let next = parse_balance_change(
                    "league tokens",
                    profile.league_tokens,
                    raw,
                    0,
                    MAX_BALANCE,
                )?;
                profile.league_tokens = next;
                changed_fields.push("league_tokens");
                live_messages.push((
                    PROGRESSION,
                    LEAGUE_TOKENS_UPDATED,
                    Fields::from([(0x78, JamValue::Signed(next))]),
                ));
            }
            if let Some(raw) = update.level.as_deref() {
                let next = parse_balance_change("level", profile.level, raw, MIN_LEVEL, MAX_LEVEL)?;
                profile.level = next;
                changed_fields.push("level");
                live_messages.push((
                    PROGRESSION,
                    LEVEL_UPDATED,
                    Fields::from([(0x78, JamValue::Signed(next)), (0x80, JamValue::Signed(0))]),
                ));
            }
            if let Some(raw) = update.boxes.as_deref() {
                let current = i64::try_from(box_count_of(profile, box_type))
                    .map_err(|_| invalid_input("current loot box count exceeds i64"))?;
                let max_target = current.saturating_add(MAX_BOXES_PER_ACT as i64);
                let target = parse_balance_change("boxes", current, raw, 0, max_target)?;
                set_profile_boxes(profile, box_type, target as u64)?;
                changed_fields.push("boxes");
                live_messages.push(Collection::boxes_update(&profile.loot_boxes));
            }

            Ok(Some(BalanceSnapshot {
                level: profile.level,
                credits: profile.credits,
                comp_points: profile.comp_points,
                league_tokens: profile.league_tokens,
                boxes_by_type: non_empty_boxes_by_type(profile),
                changed_fields,
                live_messages,
            }))
        })?;

        committed.ok_or_else(|| invalid_input("balance update produced no snapshot"))
    }
}

/// Outcome of a catalog-driven `account.give` or `account.take` operation.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemGrantResult {
    /// GUIDs newly granted (for `give`) or removed (for `take`).
    pub changed: Vec<u64>,
    /// Requested items that were already owned (for `give`) or not owned (for `take`).
    pub already: usize,
    /// Requested items kept because defaults or `unlock_all` still grant them (`take` only).
    pub kept: usize,
    /// Count pushed individually via `24901`/`24301` when online and `<= MAX_ANNOUNCED_ITEMS`.
    pub announced: Option<usize>,
    /// Live messages to send to a connected client without kicking the session.
    pub live_messages: Vec<LobbyMessage>,
}

/// Parses a comma-separated list of hex item GUIDs, rejecting empty entries and malformed GUIDs.
pub fn parse_item_guid_list(raw: &str) -> io::Result<Vec<u64>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(invalid_input("item GUID list is empty"));
    }
    let mut out = Vec::new();
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            return Err(invalid_input("item GUID list contains an empty entry"));
        }
        let guid = parse_guid(token)
            .ok_or_else(|| invalid_input(format!("invalid item GUID: {token:?}")))?;
        out.push(guid);
    }
    Ok(out)
}

fn is_known_catalog_item(collection: &Collection, guid: u64) -> bool {
    collection.items().get(guid).is_some()
        || collection.store().contains_key(&guid)
        || collection.hero_for(guid).is_some()
}

fn dedupe_ordered(guids: &[u64]) -> Vec<u64> {
    let mut seen = HashSet::with_capacity(guids.len());
    let mut out = Vec::with_capacity(guids.len());
    for &guid in guids {
        if seen.insert(guid) {
            out.push(guid);
        }
    }
    out
}

fn unlocked_value_guid(value: &Value) -> Option<u64> {
    match value {
        Value::String(text) => parse_guid(text),
        Value::Number(number) => number.as_u64().or_else(|| {
            let f = number.as_f64()?;
            (f >= 0.0 && f < u64::MAX as f64).then_some(f as u64)
        }),
        Value::Bool(b) => Some(u64::from(*b)),
        _ => None,
    }
}

/// Grants catalog-validated item GUIDs atomically, skips already-owned items accurately,
/// and builds live push messages (`24901`/`24301` up to [`MAX_ANNOUNCED_ITEMS`], else
/// full `24300`/`24900` refreshes) for an online session without kicking it.
pub fn give_catalog_items(
    account: &Account,
    collection: &Collection,
    requested: &[u64],
    online: bool,
) -> io::Result<ItemGrantResult> {
    if requested.is_empty() {
        return Err(invalid_input("at least one item GUID is required"));
    }
    let unique = dedupe_ordered(requested);
    for &guid in &unique {
        if !is_known_catalog_item(collection, guid) {
            return Err(invalid_input(format!(
                "unknown catalog item GUID: 0x{guid:016X}"
            )));
        }
    }

    let mut already = 0usize;
    let committed = account.edit_profile(|profile| {
        let mut changed = Vec::new();
        for &guid in &unique {
            if collection.owns(profile, guid) {
                already += 1;
                continue;
            }
            profile
                .unlocked_items
                .push(Value::String(format!("0x{guid:016X}")));
            changed.push(guid);
        }
        if changed.is_empty() {
            return Ok(None);
        }
        let (announced, live_messages) = if online {
            if changed.len() <= MAX_ANNOUNCED_ITEMS {
                let msgs = changed
                    .iter()
                    .map(|&guid| collection.unlock_granted(guid))
                    .collect();
                (Some(changed.len()), msgs)
            } else {
                let msgs = vec![
                    (
                        PROGRESSION,
                        PROGRESSION_SNAPSHOT,
                        collection.progression(profile)?,
                    ),
                    (
                        HERO_CATALOG,
                        HERO_CATALOG_SNAPSHOT,
                        collection.hero_catalog(profile)?,
                    ),
                ];
                (None, msgs)
            }
        } else {
            (None, Vec::new())
        };
        Ok(Some(ItemGrantResult {
            changed,
            already,
            kept: 0,
            announced,
            live_messages,
        }))
    })?;

    Ok(committed.unwrap_or(ItemGrantResult {
        changed: Vec::new(),
        already,
        kept: 0,
        announced: None,
        live_messages: Vec::new(),
    }))
}

/// Removes catalog-validated item GUIDs from `profile.unlocked_items` atomically.
/// Tracks items the player did not own (`already`) and items retained by defaults or
/// `unlock_all` (`kept`). Emits full `24300`/`24900` refreshes when online and modified.
pub fn take_catalog_items(
    account: &Account,
    collection: &Collection,
    requested: &[u64],
    online: bool,
) -> io::Result<ItemGrantResult> {
    if requested.is_empty() {
        return Err(invalid_input("at least one item GUID is required"));
    }
    let unique = dedupe_ordered(requested);
    for &guid in &unique {
        if !is_known_catalog_item(collection, guid) {
            return Err(invalid_input(format!(
                "unknown catalog item GUID: 0x{guid:016X}"
            )));
        }
    }

    let mut already = 0usize;
    let mut kept = 0usize;
    let committed = account.edit_profile(|profile| {
        let target: HashSet<u64> = unique.iter().copied().collect();
        let owned_before: HashSet<u64> = unique
            .iter()
            .copied()
            .filter(|&guid| collection.owns(profile, guid))
            .collect();
        let mut removed_set = HashSet::new();
        profile
            .unlocked_items
            .retain(|entry| match unlocked_value_guid(entry) {
                Some(guid) if target.contains(&guid) => {
                    removed_set.insert(guid);
                    false
                }
                _ => true,
            });
        let mut changed = Vec::new();
        for &guid in &unique {
            if !owned_before.contains(&guid) {
                already += 1;
            } else if collection.owns(profile, guid) {
                // Still owned via hero/account defaults or unlock_all.
                kept += 1;
            } else if removed_set.contains(&guid) {
                changed.push(guid);
            }
        }
        if removed_set.is_empty() {
            return Ok(None);
        }
        let live_messages = if online && !changed.is_empty() {
            vec![
                (
                    PROGRESSION,
                    PROGRESSION_SNAPSHOT,
                    collection.progression(profile)?,
                ),
                (
                    HERO_CATALOG,
                    HERO_CATALOG_SNAPSHOT,
                    collection.hero_catalog(profile)?,
                ),
            ]
        } else {
            Vec::new()
        };
        Ok(Some(ItemGrantResult {
            changed,
            already,
            kept,
            announced: None,
            live_messages,
        }))
    })?;

    Ok(committed.unwrap_or(ItemGrantResult {
        changed: Vec::new(),
        already,
        kept,
        announced: None,
        live_messages: Vec::new(),
    }))
}

impl Accounts {
    /// Creates a new account using BattleTag validation, case-insensitive duplicate
    /// rejection, and exclusive atomic file creation (`persist_noclobber`, `CMP-B02`).
    pub fn create_account(&self, name: &str) -> io::Result<Arc<Account>> {
        valid_new_name(name)?;
        let key = name_key(name);
        let new_id = account_id_for(name);

        let mut accounts = self
            .by_name
            .lock()
            .map_err(|_| io::Error::other("account registry lock was poisoned"))?;
        if accounts.contains_key(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("account {name:?} already exists"),
            ));
        }
        for existing in accounts.values() {
            if existing.account_lo == new_id {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "account {name:?} collides with existing account ID of {:?}",
                        existing.name
                    ),
                ));
            }
        }
        for saved in self.saved_paths()? {
            let saved_name = match read_profile(&saved) {
                Ok((_, Some(account_name), _)) => account_name,
                _ => match saved.file_stem().and_then(|s| s.to_str()) {
                    Some(stem) => stem.to_owned(),
                    None => continue,
                },
            };
            if name_key(&saved_name) == key {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("account {name:?} already exists"),
                ));
            }
            if account_id_for(&saved_name) == new_id {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("account {name:?} collides with saved account ID of {saved_name:?}"),
                ));
            }
        }

        let (path, disambiguated) = self.path_for(name)?;
        let saved_account_name = disambiguated.then(|| name.to_owned());
        let mut profile = match read_profile(&self.template) {
            Ok((profile, _, _)) => profile,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::InvalidData
                ) =>
            {
                new_profile()
            }
            Err(error) => return Err(error),
        };
        profile.player_name = name.to_owned();
        profile.friends.clear();
        profile.friend_requests.clear();
        profile.career_reports.clear();
        profile.last_online = 0;

        write_profile_with_account(&profile, saved_account_name.as_deref(), &path, false)?;
        let created = creation_seconds(&fs::metadata(&path)?);
        let account = Arc::new(Account::new(
            name.to_owned(),
            profile,
            Some(path),
            created,
            saved_account_name,
        ));
        accounts.insert(key, Arc::clone(&account));
        Ok(account)
    }

    /// Soft-deletes an account by removing it from the active registry and, unless
    /// `keep_profile` is true, archiving its profile file to `<file>.removed-<UTC>`.
    /// Also removes references from other profiles' `friends` and `friend_requests`
    /// when archiving so the name is fully freed for re-creation.
    ///
    /// Returns the archived filename (e.g. `Alice.json.removed-20270102T070000Z`), or
    /// `None` if `keep_profile` was set or no profile file existed.
    pub fn delete_account(
        &self,
        name: &str,
        now: SystemTime,
        keep_profile: bool,
    ) -> io::Result<Option<String>> {
        valid_name(name)?;
        let trimmed = name.trim();
        let key = name_key(trimmed);

        let archived_name = {
            let mut accounts = self
                .by_name
                .lock()
                .map_err(|_| io::Error::other("account registry lock was poisoned"))?;
            let removed = accounts.remove(&key);
            if keep_profile {
                return Ok(None);
            }
            let path = match removed.and_then(|acc| acc.path.clone()) {
                Some(path) => path,
                None => self.path_for(trimmed)?.0,
            };
            if !path.try_exists()? {
                None
            } else {
                let base_name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| invalid_input("invalid profile filename"))?;
                let stamp = delete_archive_suffix(now);
                let parent = path.parent().unwrap_or(&self.directory);
                let mut archive_path = parent.join(format!("{base_name}.removed-{stamp}"));
                let mut attempt = 1u32;
                while archive_path.try_exists()? {
                    archive_path = parent.join(format!("{base_name}.removed-{stamp}-{attempt}"));
                    attempt = attempt
                        .checked_add(1)
                        .ok_or_else(|| io::Error::other("archive suffix counter overflow"))?;
                }
                fs::rename(&path, &archive_path)?;
                archive_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_owned)
            }
        };

        self.unfriend_account(trimmed)?;
        Ok(archived_name)
    }

    fn unfriend_account(&self, name: &str) -> io::Result<usize> {
        let target_key = name_key(name);
        let mut updated = 0usize;
        for other in self.all_saved()? {
            if name_key(&other) == target_key {
                continue;
            }
            let account = self.get(&other)?;
            let changed = account.edit_profile(|profile| {
                let friends_before = profile.friends.len();
                let reqs_before = profile.friend_requests.len();
                profile.friends.retain(|n| name_key(n) != target_key);
                profile
                    .friend_requests
                    .retain(|n| name_key(n) != target_key);
                if profile.friends.len() == friends_before
                    && profile.friend_requests.len() == reqs_before
                {
                    return Ok(None);
                }
                Ok(Some(()))
            })?;
            if changed.is_some() {
                updated += 1;
            }
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ItemDb;
    use crate::retail_templates::RetailTemplates;
    use serde_json::json;
    use std::time::Duration;

    const TEST_HERO: u64 = 0x02E0_0000_0000_0001;
    const TEST_DEFAULT_SKIN: u64 = 0x0250_0000_0000_0010;
    const TEST_NEW_SKIN: u64 = 0x0250_0000_0000_0011;
    const TEST_HERO_SPRAY: u64 = 0x0250_0000_0000_0012;
    const TEST_ACCOUNT_ICON: u64 = 0x0250_0000_0000_0020;
    const TEST_EXTRA_ICON: u64 = 0x0250_0000_0000_0021;
    const TEST_UNKNOWN_ITEM: u64 = 0x0250_0000_0000_DEAD;

    fn test_accounts() -> (tempfile::TempDir, Accounts) {
        let dir = tempfile::tempdir().unwrap();
        let template = dir.path().join("template.json");
        let registry = Accounts::new(dir.path().join("profiles"), template).unwrap();
        (dir, registry)
    }

    fn test_collection(extra_account_items: &[u64]) -> Collection {
        let store_entry =
            |guid: u64, level: i64| json!({"+0x0": guid, "+0x10": level, "+0x14": 0, "+0x16": -1});
        let template = json!({
            "format": 1,
            "server": [
                ["70E5A247", 24900, {
                    "+0x80": [{"+0x0": [{"+0x0": TEST_DEFAULT_SKIN}], "+0x30": TEST_HERO,
                        "+0x38": TEST_DEFAULT_SKIN, "+0x40": 0, "+0x48": 0, "+0x50": 0,
                        "+0x58": [], "+0x70": [], "+0x88": []}],
                    "+0x98": [{"+0x18": TEST_HERO, "+0x0": [
                        store_entry(TEST_DEFAULT_SKIN, 0),
                        store_entry(TEST_NEW_SKIN, 0),
                        store_entry(TEST_HERO_SPRAY, 0)
                    ]}]
                }],
                ["779A8581", 24300, {
                    "+0x78": {"+0x30": [{"+0x0": TEST_ACCOUNT_ICON}]},
                    "+0xF8": {"+0x0": []}
                }]
            ]
        });
        let templates = RetailTemplates::from_reader(template.to_string().as_bytes()).unwrap();
        let mut items = ItemDb::default();
        items.hero_names.insert(TEST_HERO, "Test Hero".into());
        for (guid, item_type, hero) in [
            (TEST_DEFAULT_SKIN, "Skin", true),
            (TEST_NEW_SKIN, "Skin", true),
            (TEST_HERO_SPRAY, "Spray", true),
            (TEST_ACCOUNT_ICON, "Icon", false),
            (TEST_EXTRA_ICON, "Icon", false),
        ] {
            items.unlocks.insert(
                guid,
                orpheus_content::catalog::Unlock {
                    guid,
                    name: format!("0x{guid:016X}"),
                    item_type: item_type.into(),
                    rarity: String::new(),
                    hero: hero.then(|| "Test Hero".into()),
                    source: String::new(),
                    box_type: None,
                    categories: Vec::new(),
                    available_in: String::new(),
                    skin_theme: 0,
                    esports_team: String::new(),
                },
            );
        }
        for &guid in extra_account_items {
            items.unlocks.insert(
                guid,
                orpheus_content::catalog::Unlock {
                    guid,
                    name: format!("0x{guid:016X}"),
                    item_type: "Icon".into(),
                    rarity: String::new(),
                    hero: None,
                    source: String::new(),
                    box_type: None,
                    categories: Vec::new(),
                    available_in: String::new(),
                    skin_theme: 0,
                    esports_team: String::new(),
                },
            );
        }
        Collection::new(&templates, Arc::new(items)).unwrap()
    }

    #[test]
    fn valid_new_name_enforces_battletag_and_safety_rules() {
        assert!(valid_new_name("Alice").is_ok());
        assert!(valid_new_name("Tracer99").is_ok());
        assert!(valid_new_name("Åsa1").is_ok());

        // Length, leading digit, whitespace, punctuation
        assert!(valid_new_name("ab").is_err());
        assert!(valid_new_name("ThirteenChars").is_err());
        assert!(valid_new_name("1Alice").is_err());
        assert!(valid_new_name(" Alice").is_err());
        assert!(valid_new_name("Alice ").is_err());
        assert!(valid_new_name("Alice#1").is_err());
        assert!(valid_new_name("Alice_1").is_err());
        // Reserved names & bot
        assert!(valid_new_name("con").is_err());
        assert!(valid_new_name("NUL").is_err());
        assert!(valid_new_name("com1").is_err());
        assert!(valid_new_name("Bot").is_err());
        assert!(valid_new_name("bot").is_err());
        // Disallowed full-width / Hangul filler
        assert!(valid_new_name("Ａbc").is_err());
        assert!(valid_new_name("ab\u{3164}").is_err());
        // 32-hex run in valid_name
        assert!(valid_name("0123456789abcdef0123456789abcdef").is_err());
        assert!(valid_name("valid-user_name 1").is_ok());
    }

    #[test]
    fn create_rejects_duplicates_case_insensitively_and_delete_archives_and_frees_name() {
        let (dir, accounts) = test_accounts();
        let alice = accounts.create_account("Alice").unwrap();
        assert_eq!(alice.name, "Alice");

        // Case-insensitive duplicates rejected
        let dup_lower = accounts.create_account("alice");
        assert!(dup_lower.is_err());
        assert_eq!(
            dup_lower.err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        let dup_upper = accounts.create_account("ALICE");
        assert!(dup_upper.is_err());

        // Invalid BattleTag rejected
        assert!(accounts.create_account("1bad").is_err());

        // Another account lists Alice as friend and request
        let bob = accounts.create_account("Bob").unwrap();
        bob.edit_profile(|p| {
            p.friends.push("alice".into());
            p.friend_requests.push("ALICE".into());
            Ok(Some(()))
        })
        .unwrap();

        // Soft-delete archives to .removed-<UTC> and clears friend refs
        let fixed_time = UNIX_EPOCH + Duration::from_secs(1_798_873_200); // 2027-01-02T07:00:00Z
        let expected_suffix = delete_archive_suffix(fixed_time);
        assert_eq!(expected_suffix, "20270102T070000Z");

        let archived = accounts
            .delete_account("alice", fixed_time, false)
            .unwrap()
            .unwrap();
        assert_eq!(archived, format!("Alice.json.removed-{expected_suffix}"));
        let profiles_dir = dir.path().join("profiles");
        assert!(profiles_dir.join(&archived).exists());
        assert!(!profiles_dir.join("Alice.json").exists());
        assert!(bob.profile().friends.is_empty());
        assert!(bob.profile().friend_requests.is_empty());

        // Name is now free to re-create with a different case
        let recreated = accounts.create_account("ALICE").unwrap();
        assert_eq!(recreated.name, "ALICE");

        // keep_profile leaves the file on disk
        let kept = accounts.delete_account("ALICE", fixed_time, true).unwrap();
        assert!(kept.is_none());
        assert!(profiles_dir.join("ALICE.json").exists());
    }

    #[test]
    fn balance_update_applies_atomically_and_rejects_all_on_out_of_range() {
        let (_dir, accounts) = test_accounts();
        let alice = accounts.create_account("Alice").unwrap();
        alice
            .edit_profile(|p| {
                p.level = 10;
                p.credits = 1_000;
                p.comp_points = 500;
                p.league_tokens = 200;
                p.loot_boxes.clear();
                p.next_box_id = 1;
                Ok(Some(()))
            })
            .unwrap();

        // Empty update rejected
        assert!(
            alice
                .apply_balance_update(&BalanceUpdate::default())
                .is_err()
        );

        // Invalid box_type rejected even without boxes
        assert!(
            alice
                .apply_balance_update(&BalanceUpdate {
                    credits: Some("2000".into()),
                    box_type: Some("999".into()),
                    ..BalanceUpdate::default()
                })
                .is_err()
        );
        assert_eq!(alice.profile().credits, 1_000);

        // Atomicity: valid credits + out-of-range comp_points rejects ALL changes
        let err = alice
            .apply_balance_update(&BalanceUpdate {
                credits: Some("+500".into()),
                comp_points: Some(format!("{}", MAX_BALANCE + 1)),
                level: Some("25".into()),
                ..BalanceUpdate::default()
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(alice.profile().credits, 1_000);
        assert_eq!(alice.profile().comp_points, 500);
        assert_eq!(alice.profile().level, 10);

        // Negative result rejected atomically
        assert!(
            alice
                .apply_balance_update(&BalanceUpdate {
                    credits: Some("-1001".into()),
                    league_tokens: Some("+50".into()),
                    ..BalanceUpdate::default()
                })
                .is_err()
        );
        assert_eq!(alice.profile().league_tokens, 200);

        // Verify disk copy also remained untouched
        let (on_disk, _, _) = read_profile(alice.path.as_ref().unwrap()).unwrap();
        assert_eq!(on_disk.credits, 1_000);
        assert_eq!(on_disk.comp_points, 500);
        assert_eq!(on_disk.league_tokens, 200);

        // Positive atomic update with N, +N, -N, level, and boxes
        let snap = alice
            .apply_balance_update(&BalanceUpdate {
                credits: Some(format!("{MAX_BALANCE}")),
                comp_points: Some("-500".into()),
                league_tokens: Some("+300".into()),
                level: Some("9999".into()),
                boxes: Some("+3".into()),
                box_type: Some("0".into()),
            })
            .unwrap();
        assert_eq!(snap.credits, MAX_BALANCE);
        assert_eq!(snap.comp_points, 0);
        assert_eq!(snap.league_tokens, 500);
        assert_eq!(snap.level, 9_999);
        assert_eq!(snap.boxes_by_type, vec![(0, 3)]);
        assert_eq!(snap.live_messages.len(), 5);
        assert_eq!(snap.live_messages[0].1, CREDITS_UPDATED);
        assert_eq!(snap.live_messages[1].1, COMP_POINTS_UPDATED);
        assert_eq!(snap.live_messages[2].1, LEAGUE_TOKENS_UPDATED);
        assert_eq!(snap.live_messages[3].1, LEVEL_UPDATED);
        assert_eq!(snap.live_messages[4].1, 24302);

        // Shrink boxes
        let shrink = alice
            .apply_balance_update(&BalanceUpdate {
                boxes: Some("-2".into()),
                box_type: Some("0".into()),
                ..BalanceUpdate::default()
            })
            .unwrap();
        assert_eq!(shrink.boxes_by_type, vec![(0, 1)]);

        // Adding > MAX_BOXES_PER_ACT rejected
        assert!(
            alice
                .apply_balance_update(&BalanceUpdate {
                    boxes: Some("+1001".into()),
                    box_type: Some("0".into()),
                    ..BalanceUpdate::default()
                })
                .is_err()
        );
        assert_eq!(alice.profile().loot_boxes.len(), 1);
    }

    #[test]
    fn parse_balance_change_rejects_malformed_and_overflow() {
        assert_eq!(parse_balance_change("c", 10, "50", 0, 100).unwrap(), 50);
        assert_eq!(parse_balance_change("c", 10, "+50", 0, 100).unwrap(), 60);
        assert_eq!(parse_balance_change("c", 10, "-10", 0, 100).unwrap(), 0);
        assert!(parse_balance_change("c", 10, "", 0, 100).is_err());
        assert!(parse_balance_change("c", 10, "++5", 0, 100).is_err());
        assert!(parse_balance_change("c", 10, "+-5", 0, 100).is_err());
        assert!(parse_balance_change("c", 10, "12a", 0, 100).is_err());
        assert!(
            parse_balance_change("c", 10, "99999999999999999999999999", 0, MAX_BALANCE).is_err()
        );
    }

    #[test]
    fn give_and_take_catalog_items_validate_skip_duplicates_and_push_live() {
        let (_dir, accounts) = test_accounts();
        let alice = accounts.create_account("Alice").unwrap();
        alice
            .edit_profile(|p| {
                p.unlock_all = false;
                p.unlocked_items.clear();
                Ok(Some(()))
            })
            .unwrap();
        let collection = test_collection(&[]);

        // Unknown GUID rejected without mutating profile
        let err = give_catalog_items(
            &alice,
            &collection,
            &[TEST_NEW_SKIN, TEST_UNKNOWN_ITEM],
            true,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(alice.profile().unlocked_items.is_empty());

        // Grant new hero + account items + already-owned default skin online
        let given = give_catalog_items(
            &alice,
            &collection,
            &[
                TEST_NEW_SKIN,
                TEST_DEFAULT_SKIN,
                TEST_EXTRA_ICON,
                TEST_NEW_SKIN,
            ],
            true,
        )
        .unwrap();
        assert_eq!(given.changed, vec![TEST_NEW_SKIN, TEST_EXTRA_ICON]);
        assert_eq!(given.already, 1);
        assert_eq!(given.announced, Some(2));
        assert_eq!(given.live_messages.len(), 2);
        assert_eq!(given.live_messages[0].1, 24901); // hero item grant
        assert_eq!(given.live_messages[1].1, 24301); // account item grant

        // Re-giving same items skips all cleanly with no push messages
        let repeat =
            give_catalog_items(&alice, &collection, &[TEST_NEW_SKIN, TEST_EXTRA_ICON], true)
                .unwrap();
        assert!(repeat.changed.is_empty());
        assert_eq!(repeat.already, 2);
        assert_eq!(repeat.announced, None);
        assert!(repeat.live_messages.is_empty());

        // Take removes unlocked item, reports default as kept, and unowned as already
        let taken = take_catalog_items(
            &alice,
            &collection,
            &[TEST_NEW_SKIN, TEST_DEFAULT_SKIN, TEST_HERO_SPRAY],
            true,
        )
        .unwrap();
        assert_eq!(taken.changed, vec![TEST_NEW_SKIN]);
        assert_eq!(taken.kept, 1);
        assert_eq!(taken.already, 1);
        assert_eq!(taken.live_messages.len(), 2);
        assert_eq!(taken.live_messages[0].1, PROGRESSION_SNAPSHOT);
        assert_eq!(taken.live_messages[1].1, HERO_CATALOG_SNAPSHOT);

        // Offline grant persists without live push messages
        let offline = give_catalog_items(&alice, &collection, &[TEST_HERO_SPRAY], false).unwrap();
        assert_eq!(offline.changed, vec![TEST_HERO_SPRAY]);
        assert_eq!(offline.announced, None);
        assert!(offline.live_messages.is_empty());
        assert!(collection.owns(&alice.profile(), TEST_HERO_SPRAY));
    }

    #[test]
    fn give_over_400_items_switches_to_full_snapshot_refresh() {
        let (_dir, accounts) = test_accounts();
        let alice = accounts.create_account("Alice").unwrap();
        alice
            .edit_profile(|p| {
                p.unlock_all = false;
                p.unlocked_items.clear();
                Ok(Some(()))
            })
            .unwrap();
        let extra: Vec<u64> = (0..405).map(|i| 0x0250_0000_0001_0000 + i).collect();
        let collection = test_collection(&extra);

        let result = give_catalog_items(&alice, &collection, &extra, true).unwrap();
        assert_eq!(result.changed.len(), 405);
        assert_eq!(result.announced, None);
        assert_eq!(result.live_messages.len(), 2);
        assert_eq!(result.live_messages[0].1, PROGRESSION_SNAPSHOT);
        assert_eq!(result.live_messages[1].1, HERO_CATALOG_SNAPSHOT);
    }

    #[test]
    fn parse_item_guid_list_validates_entries() {
        assert_eq!(
            parse_item_guid_list("0x10, 0x0000000000000020").unwrap(),
            vec![0x10, 0x20]
        );
        assert!(parse_item_guid_list("").is_err());
        assert!(parse_item_guid_list("0x10,").is_err());
        assert!(parse_item_guid_list("not-a-guid").is_err());
    }
}
