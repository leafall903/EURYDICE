//! Pure-Rust queue card, queue AI, and competitive season catalogs:
//! - `data/game_queues_174.json`
//! - `data/game_queue_ai_174.json`
//! - `data/lobby_seasons_174.json`
//!
//! `game_queues_174.json` is ported from `tools/extract_game_queues.py` and uses
//! English (`enUS`) `0x07C` display strings to match Arcade `"MAPS: ..."` tags and
//! card names.
//!
//! `game_queue_ai_174.json` and `lobby_seasons_174.json` schemas follow OpenWatch
//! `data/{game_queue_ai_174,lobby_seasons_174}.json`, `internal/lobby/matchmaker/rules.go`,
//! `internal/catalog/seasonlist.go`, and `internal/game/gamedata/seasons.go`
//! (LicenseRef-OpenWatch-Snapshot-1.0), derived purely from STU `0x0C7` queue cards.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};

use orpheus_stu::{Asset, Object, Types, Value};
use serde_json::{Map, Value as Json, json};

use crate::{Install, Output, Result, asset_error, guid_from_parts, guid_hex, lobby_templates};

pub const GAME_QUEUES: &str = "data/game_queues_174.json";
pub const GAME_QUEUE_AI: &str = "data/game_queue_ai_174.json";
pub const LOBBY_SEASONS: &str = "data/lobby_seasons_174.json";

const INDEX_MASK: u64 = 0xFFFF_FFFF_FFFF;

// STU field names for `STURulesetQueue.m_rankedData` (`STURankedData` / `STURankedSeason`),
// matching OpenWatch `internal/game/gamedata/seasons.go` and `orpheus-stu/data/types.txt`.
const RANKED_DATA_FIELD: &str = "m_2226CBD8";
const SEASON_TITLE_FIELD: &str = "m_1E4E5957";
const SEASON_NAME_FIELD: &str = "m_B804C4DB";
const SEASON_DATE_FIELDS: [&str; 4] = ["m_F82A8727", "m_275B6D5C", "m_961B4853", "m_9A31D01C"];
const SEASON_END_UNLOCKS_FIELD: &str = "m_5BB8DFF3";
const SEASON_TIER_MIN_FIELD: &str = "m_4BF7CD58";
const SEASON_TIER_MAX_FIELD: &str = "m_D2F14FFA";
const SEASON_PLACEMENT_UNLOCKS_FIELD: &str = "m_58066D8F";
const SEASON_HEROIC_UNLOCKS_FIELD: &str = "m_heroicUnlocks";
const SEASON_NEW_HEROES_FIELD: &str = "m_EC70AD04";
const SEASON_NEW_MAPS_FIELD: &str = "m_590CF462";
const SEASON_DENYLISTED_ASSETS_FIELD: &str = "m_56E7DD46";
const SEASON_DIALOG_IMAGE_FIELD: &str = "m_E0B3D69F";
const SEASON_CARD_IMAGE_FIELD: &str = "m_21EB3E73";
const SEASON_HEROIC_GAMES_FIELD: &str = "m_AE69132D";
const SEASON_PLACEMENT_GAMES_FIELD: &str = "m_82AA08B4";
const SEASON_HEROIC_SMS_FIELD: &str = "m_B5DD91B7";

const DEFAULT_HEROIC_GAMES: i64 = 50;
const DEFAULT_PLACEMENT_GAMES: i64 = 10;
const DEFAULT_HEROIC_SMS: i64 = 1;

pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let queues = Queues::load(install)?;
    let mut cards = Map::new();
    let mut skipped = Map::new();

    for (&card_guid, asset) in &queues.cards {
        let Some(root) = asset.root() else {
            continue;
        };
        let rulesets = guid_list(root.get("m_rulesets"));
        if rulesets.is_empty() {
            let name = queues
                .card_name(card_guid, asset, root)
                .unwrap_or_else(|| "None".into());
            skipped.insert(
                guid_hex(card_guid),
                Json::String(format!("{name}: no rulesets, so no game to start")),
            );
            continue;
        }
        cards.insert(
            guid_hex(card_guid),
            queues.build_card(card_guid, asset, root)?,
        );
    }

    if cards.is_empty() {
        return Err(asset_error("did not produce any queue cards"));
    }

    let mut variants: BTreeMap<String, Vec<Json>> = BTreeMap::new();
    for asset in queues.headers.values() {
        let Some(root) = asset.root() else {
            continue;
        };
        if scene(root).to_ascii_lowercase().contains("lobby") {
            continue;
        }
        let base_map = root.guid("m_map");
        if let Some(Value::Array(overrides)) = root.get("m_celebrationOverrides") {
            for item in overrides {
                let Some(ov) = asset.resolve(item) else {
                    continue;
                };
                variants.entry(guid_hex(base_map)).or_default().push(json!({
                    "celebration": guid_hex(ov.guid("m_celebrationType")),
                    "map": guid_hex(ov.guid("m_map")),
                }));
            }
        }
    }

    let variants_obj: Map<String, Json> = variants
        .into_iter()
        .map(|(k, v)| (k, Json::Array(v)))
        .collect();

    let doc = json!({
        "cards": cards,
        "skipped": skipped,
        "variants": variants_obj,
    });
    Ok(vec![Output::json(GAME_QUEUES, &doc)])
}

struct Queues<'a> {
    install: &'a Install,
    cards: BTreeMap<u64, Asset>,
    rulesets: BTreeMap<u64, Asset>,
    modes: BTreeMap<u64, Asset>,
    catalogs: BTreeMap<u64, Asset>,
    headers: BTreeMap<u64, Asset>,
    titles: BTreeMap<u64, Asset>,
    menu_names: HashMap<u64, String>,
    captured: HashMap<u64, Vec<u64>>,
    variant_of: HashMap<u64, HashSet<u64>>,
    tag_maps: HashMap<u64, BTreeSet<String>>,
}

impl<'a> Queues<'a> {
    fn load(install: &'a Install) -> Result<Self> {
        let load_type = |kind: u16| -> BTreeMap<u64, Asset> {
            let guids = install.stored_guids(kind);
            install
                .stu_all(&guids)
                .into_iter()
                .filter_map(|(g, res)| res.ok().map(|asset| (g, asset)))
                .collect()
        };

        let cards = load_type(0x0C7);
        let rulesets = load_type(0x0C0);
        let modes = load_type(0x0C5);
        let catalogs = load_type(0x039);
        let headers = load_type(0x09F);
        let titles = load_type(0x0D9);
        let nodes = load_type(0x0EE);
        let tags = load_type(0x0CC);

        let (menu_names, menu_tags) = build_menu(install, &nodes, &tags);
        let captured = load_captured(install, &cards)?;
        let variant_of = build_variants(&headers);

        let mut tag_maps: HashMap<u64, BTreeSet<String>> = HashMap::new();
        for (&card_guid, asset) in &cards {
            let Some(root) = asset.root() else {
                continue;
            };
            let catalog = root.guid("m_catalog");
            if let Some(card_tags) = menu_tags.get(&card_guid) {
                for tag in card_tags {
                    if tag != "MAP: Random" {
                        if let Some(rest) = tag
                            .strip_prefix("MAPS: ")
                            .or_else(|| tag.strip_prefix("MAP: "))
                        {
                            let entry = tag_maps.entry(catalog).or_default();
                            for name in split_map_tag_names(rest) {
                                entry.insert(name);
                            }
                        }
                    }
                }
            }
        }

        Ok(Self {
            install,
            cards,
            rulesets,
            modes,
            catalogs,
            headers,
            titles,
            menu_names,
            captured,
            variant_of,
            tag_maps,
        })
    }

    fn text(&self, guid: u64) -> Option<String> {
        if guid == 0 {
            None
        } else {
            self.install.english_string(guid)
        }
    }

    fn replaces(&self, header_guid: u64, mode_guid: u64) -> bool {
        let Some(bases) = self.variant_of.get(&header_guid) else {
            return false;
        };
        bases.iter().any(|base_guid| {
            self.headers
                .get(base_guid)
                .and_then(Asset::root)
                .is_some_and(|root| {
                    guid_list(root.get("m_supportedGamemodes")).contains(&mode_guid)
                })
        })
    }

    fn card_name(&self, card_guid: u64, asset: &Asset, card: &Object) -> Option<String> {
        let index = card_guid & INDEX_MASK;
        let title_guid = card.guid("m_A848F2C7");
        let title = self
            .titles
            .get(&title_guid)
            .and_then(Asset::root)
            .and_then(|t| self.text(t.guid("m_name")));
        let ranked = card
            .get("m_2226CBD8")
            .and_then(|v| asset.resolve(v))
            .and_then(|obj| self.text(obj.guid("m_1E4E5957")));

        let mut found: Option<String> = code_name(index).map(str::to_owned);
        if found.is_none() && title.is_some() && card.i64("m_DF9B21EF").unwrap_or(0) != 0 {
            found = title.clone();
        }
        if found.is_none() {
            found = self
                .menu_names
                .get(&card_guid)
                .filter(|s| !s.is_empty())
                .cloned()
                .or(title);
        }
        if found.is_none() {
            if let Some(ranked_text) = ranked.filter(|s| !s.is_empty()) {
                found = Some(if ranked_text.starts_with("Competitive") {
                    ranked_text
                } else {
                    format!("Competitive {ranked_text}")
                });
            }
        }
        if found.is_none() {
            let rulesets = guid_list(card.get("m_rulesets"));
            if rulesets.len() == 1 {
                if let Some(rs_asset) = self.rulesets.get(&rulesets[0]) {
                    if let Some(gm) = rs_asset
                        .root()
                        .and_then(|r| r.get("m_gamemode"))
                        .and_then(|v| rs_asset.resolve(v))
                    {
                        found = self.text(gm.guid("m_description"));
                    }
                }
            }
        }
        let Some(found) = found.filter(|s| !s.is_empty()) else {
            return (title_guid != 0).then(|| guid_hex(title_guid));
        };
        Some(strip_markup_tags(&found))
    }

    fn build_ruleset(&self, ruleset_guid: u64) -> Result<Json> {
        let types = Types::get();
        let rs_asset = self
            .rulesets
            .get(&ruleset_guid)
            .ok_or_else(|| asset_error(format!("missing ruleset {}", guid_hex(ruleset_guid))))?;
        let game = rs_asset
            .root()
            .and_then(|r| r.get("m_gamemode"))
            .and_then(|v| rs_asset.resolve(v))
            .ok_or_else(|| asset_error("ruleset missing m_gamemode"))?;
        let mode_guid = game.guid("m_gamemode");
        let mode_asset = self
            .modes
            .get(&mode_guid)
            .ok_or_else(|| asset_error(format!("missing gamemode {}", guid_hex(mode_guid))))?;
        let mode = mode_asset
            .root()
            .ok_or_else(|| asset_error("gamemode missing root"))?;

        let mut sizes: BTreeMap<String, i64> = BTreeMap::new();
        if let Some(Value::Array(teams)) = mode.get("m_teams") {
            for item in teams {
                let Some(team_obj) = mode_asset.resolve(item) else {
                    continue;
                };
                let side = enum_field_name(types, team_obj, "m_team")
                    .map(team_key)
                    .unwrap_or_default();
                let size = team_obj.i64("m_170AA4B8").unwrap_or(0);
                sizes.insert(side, size);
            }
        }

        let mut override_entries: Vec<(bool, i64, Option<String>)> = Vec::new();
        if let Some(Value::Array(entries)) = game.get("m_teams") {
            for item in entries {
                let Some(entry_obj) = rs_asset.resolve(item) else {
                    continue;
                };
                let size = entry_obj.i64("m_341EF5FA").unwrap_or(0);
                let team_selector = entry_obj.get("m_team").and_then(|v| rs_asset.resolve(v));
                let has_team = team_selector.is_some_and(|t| t.get("m_team").is_some());
                let team_name = team_selector
                    .and_then(|t| enum_field_name(types, t, "m_team"))
                    .map(team_key);
                override_entries.push((has_team, size, team_name));
            }
        }
        // All-teams entries first, per-team overrides second (stable sort).
        override_entries.sort_by_key(|(has_team, _, _)| *has_team);
        for (_, size, team_name) in override_entries {
            if size == 0 {
                continue;
            }
            match team_name {
                Some(side) => {
                    sizes.insert(side, size);
                }
                None => {
                    let keys: Vec<String> = sizes.keys().cloned().collect();
                    for side in keys {
                        sizes.insert(side, size);
                    }
                }
            }
        }

        let free_for_all = sizes.contains_key("ffa");
        let mut playing = Map::new();
        let mut playing_sum = 0i64;
        for (side, size) in &sizes {
            if *size != 0 && side != "ffa" {
                playing.insert(side.clone(), json!(*size));
                playing_sum += *size;
            }
        }
        let players = if free_for_all {
            sizes["ffa"]
        } else {
            playing_sum
        };

        Ok(json!({
            "ruleset": guid_hex(ruleset_guid),
            "name": self.text(game.guid("m_description")),
            "mode": guid_hex(mode_guid),
            "mode_name": self.text(mode.guid("m_displayName")),
            "free_for_all": free_for_all,
            "teams": playing.len(),
            "team_sizes": playing,
            "players": players,
        }))
    }

    fn build_maps(&self, card: &Object, modes: &[u64]) -> Result<(&'static str, Vec<Json>)> {
        let catalog = card.guid("m_catalog");
        let (source, found): (&'static str, Vec<u64>) =
            if let Some(cat_asset) = self.catalogs.get(&catalog) {
                let guids = cat_asset
                    .root()
                    .map(|r| u64_list(r.get("m_mapGUIDs")))
                    .unwrap_or_default();
                ("catalog", guids)
            } else if let Some(cap) = self.captured.get(&catalog) {
                ("retail capture", cap.clone())
            } else {
                self.derived_maps(catalog, modes)
            };

        let mut maps = Vec::with_capacity(found.len());
        for map_guid in found {
            let header_guid = guid_from_parts(0x09F, map_guid & INDEX_MASK);
            let header = self
                .headers
                .get(&header_guid)
                .and_then(Asset::root)
                .ok_or_else(|| {
                    asset_error(format!("missing 09F map header {}", guid_hex(header_guid)))
                })?;
            let supported = guid_list(header.get("m_supportedGamemodes"));
            let map_modes: Vec<String> = modes
                .iter()
                .copied()
                .filter(|m| supported.contains(m))
                .map(guid_hex)
                .collect();
            maps.push(json!({
                "map": guid_hex(map_guid),
                "name": self.text(header.guid("m_displayName")),
                "modes": map_modes,
            }));
        }
        Ok((source, maps))
    }

    fn derived_maps(&self, catalog: u64, modes: &[u64]) -> (&'static str, Vec<u64>) {
        let types = Types::get();
        let mut found: Vec<u64> = Vec::new();
        for &mode_guid in modes {
            let mut matching: Vec<(u64, &Object)> = self
                .headers
                .iter()
                .filter_map(|(&hguid, hasset)| {
                    let hroot = hasset.root()?;
                    if !guid_list(hroot.get("m_supportedGamemodes")).contains(&mode_guid) {
                        return None;
                    }
                    if scene(hroot).to_ascii_lowercase().contains("lobby") {
                        return None;
                    }
                    if folder(hroot) == "Workshop" {
                        return None;
                    }
                    if self.replaces(hguid, mode_guid) {
                        return None;
                    }
                    Some((hguid, hroot))
                })
                .collect();
            let is_pve_mode = self
                .modes
                .get(&mode_guid)
                .and_then(Asset::root)
                .and_then(|m| enum_field_name(types, m, "m_gameModeType"))
                == Some("PVE");
            if is_pve_mode
                && matching
                    .iter()
                    .any(|(_, h)| enum_field_name(types, h, "m_mapType") == Some("PVE"))
            {
                matching.retain(|(_, h)| enum_field_name(types, h, "m_mapType") == Some("PVE"));
            }
            for (hguid, _) in matching {
                if !found.contains(&hguid) {
                    found.push(hguid);
                }
            }
        }

        let Some(names) = self.tag_maps.get(&catalog).filter(|s| !s.is_empty()) else {
            let mut map_guids: Vec<u64> = found
                .into_iter()
                .map(|hguid| guid_from_parts(0x002, hguid & INDEX_MASK))
                .collect();
            map_guids.sort_unstable();
            return ("game modes", map_guids);
        };

        let display: HashMap<u64, String> = found
            .iter()
            .map(|&hguid| {
                let text = self
                    .headers
                    .get(&hguid)
                    .and_then(Asset::root)
                    .and_then(|h| self.text(h.guid("m_displayName")))
                    .unwrap_or_default()
                    .to_lowercase();
                (hguid, text)
            })
            .collect();
        let display_vals: HashSet<&str> = display.values().map(String::as_str).collect();
        let mut kept: Vec<u64> = found
            .iter()
            .copied()
            .filter(|hguid| names.contains(&display[hguid]))
            .collect();

        for missing in names {
            if display_vals.contains(missing.as_str()) {
                continue;
            }
            let folders: HashSet<String> = self
                .headers
                .values()
                .filter_map(Asset::root)
                .filter(|h| {
                    let d = self
                        .text(h.guid("m_displayName"))
                        .unwrap_or_default()
                        .to_lowercase();
                    d == *missing || folder(h).to_lowercase() == *missing
                })
                .map(|h| folder(h).to_owned())
                .collect();
            for &hguid in &found {
                if let Some(hroot) = self.headers.get(&hguid).and_then(Asset::root) {
                    if folders.contains(folder(hroot)) && !kept.contains(&hguid) {
                        kept.push(hguid);
                    }
                }
            }
        }

        let chosen = if kept.is_empty() { found } else { kept };
        let mut map_guids: Vec<u64> = chosen
            .into_iter()
            .map(|hguid| guid_from_parts(0x002, hguid & INDEX_MASK))
            .collect();
        map_guids.sort_unstable();
        ("arcade tags", map_guids)
    }

    fn build_card(&self, card_guid: u64, asset: &Asset, card: &Object) -> Result<Json> {
        let types = Types::get();
        let ruleset_guids = guid_list(card.get("m_rulesets"));
        let mut rulesets_json = Vec::with_capacity(ruleset_guids.len());
        let mut modes: Vec<u64> = Vec::new();
        for &rs in &ruleset_guids {
            rulesets_json.push(self.build_ruleset(rs)?);
            let mode = self
                .rulesets
                .get(&rs)
                .and_then(Asset::root)
                .and_then(|r| r.get("m_gamemode"))
                .and_then(|v| self.rulesets[&rs].resolve(v))
                .map(|gm| gm.guid("m_gamemode"))
                .unwrap_or(0);
            if mode != 0 && !modes.contains(&mode) {
                modes.push(mode);
            }
        }

        let mut ai_teams = Map::new();
        if let Some(Value::Array(rules)) = card.get("m_7FB46D96") {
            for item in rules {
                let Some(rule) = asset.resolve(item) else {
                    continue;
                };
                let level_name = enum_field_name(types, rule, "m_97CFD9DA").unwrap_or("");
                let level = ai_level(level_name).ok_or_else(|| {
                    asset_error(format!("unknown AI level enum member {level_name:?}"))
                })?;
                let team_opt = rule
                    .get("m_team")
                    .and_then(|v| asset.resolve(v))
                    .and_then(|t| enum_field_name(types, t, "m_team"));
                if level != 0 {
                    let side = match team_opt {
                        Some(t) => team_key(t),
                        None => "all".into(),
                    };
                    ai_teams.insert(side, json!(level));
                }
            }
        }

        let max_party = rulesets_json
            .iter()
            .map(|rs| {
                if rs.get("free_for_all").and_then(Json::as_bool) == Some(true) {
                    1i64
                } else {
                    rs.get("team_sizes")
                        .and_then(Json::as_object)
                        .map(|ts| {
                            ts.iter()
                                .filter(|(side, _)| !ai_teams.contains_key(*side))
                                .filter_map(|(_, n)| n.as_i64())
                                .max()
                                .unwrap_or(0)
                        })
                        .unwrap_or(0)
                }
            })
            .min()
            .unwrap_or(0);

        let mut roles = Map::new();
        if let Some(Value::Array(slots)) = card.get("m_66C923AF") {
            for item in slots {
                let Some(slot) = asset.resolve(item) else {
                    continue;
                };
                roles.insert(
                    guid_hex(slot.guid("m_1F753B44")),
                    json!(slot.i64("m_AC4BF158").unwrap_or(0)),
                );
            }
        }

        let (maps_source, maps) = self.build_maps(card, &modes)?;
        let parent = card.guid("m_2593569C");
        let queue_with = card.guid("m_679737B3");

        Ok(json!({
            "name": self.card_name(card_guid, asset, card),
            "competitive": card.i64("m_157AF68C").unwrap_or(0) == 1,
            "groups_only": card.i64("m_E566638A").unwrap_or(0) == 1,
            "parent": if parent != 0 { Json::String(guid_hex(parent)) } else { Json::Null },
            "queue_with": if queue_with != 0 { Json::String(guid_hex(queue_with)) } else { Json::Null },
            "rulesets": rulesets_json,
            "ai_teams": ai_teams,
            "roles": roles,
            "max_party": max_party,
            "catalog": guid_hex(card.guid("m_catalog")),
            "maps_source": maps_source,
            "maps": maps,
        }))
    }
}

fn build_menu(
    install: &Install,
    nodes: &BTreeMap<u64, Asset>,
    tags: &BTreeMap<u64, Asset>,
) -> (HashMap<u64, String>, HashMap<u64, Vec<String>>) {
    let mut parent: HashMap<u64, u64> = HashMap::new();
    for (&node_guid, asset) in nodes {
        let Some(root) = asset.root() else {
            continue;
        };
        for child in guid_list(root.get("m_children")) {
            parent.insert(child, node_guid);
        }
    }

    let own_tags = |node_guid: u64| -> Vec<String> {
        let Some(root) = nodes.get(&node_guid).and_then(Asset::root) else {
            return Vec::new();
        };
        guid_list(root.get("m_5797DE13"))
            .into_iter()
            .filter_map(|t| {
                let tag_root = tags.get(&t)?.root()?;
                install.english_string(tag_root.guid("m_name"))
            })
            .filter(|s| !s.is_empty())
            .collect()
    };

    let mut names = HashMap::new();
    let mut card_tags = HashMap::new();
    for (&node_guid, asset) in nodes {
        let Some(root) = asset.root() else {
            continue;
        };
        let card = root.guid("m_5DC61E59");
        if card == 0 || names.contains_key(&card) {
            continue;
        }
        let mut title = install
            .english_string(root.guid("m_name"))
            .unwrap_or_default();
        let mut found = own_tags(node_guid);
        let mut up = parent.get(&node_guid).copied();
        if found.is_empty() {
            if let Some(up_guid) = up {
                let parent_title = nodes
                    .get(&up_guid)
                    .and_then(Asset::root)
                    .and_then(|r| install.english_string(r.guid("m_name")))
                    .unwrap_or_default();
                title = format!("{parent_title}: {}", title_case(&title));
            }
        }
        while found.is_empty() {
            let Some(up_guid) = up else {
                break;
            };
            found = own_tags(up_guid);
            up = parent.get(&up_guid).copied();
        }
        names.insert(card, title);
        card_tags.insert(card, found);
    }
    (names, card_tags)
}

fn load_captured(
    install: &Install,
    cards: &BTreeMap<u64, Asset>,
) -> Result<HashMap<u64, Vec<u64>>> {
    // Queues also run independently of the lobby_templates derivation. Its
    // on-disk output may belong to a previous run or still be in progress.
    let outputs = lobby_templates::derive(install, Path::new(""))?;
    captured_maps(template_bytes(&outputs)?, |card_guid| {
        cards
            .get(&card_guid)
            .and_then(Asset::root)
            .map(|r| r.guid("m_catalog"))
            .filter(|&c| c != 0)
    })
}

fn template_bytes(outputs: &[Output]) -> Result<&[u8]> {
    let mut matching = outputs
        .iter()
        .filter(|output| output.path == lobby_templates::RETAIL_TEMPLATES);
    let templates = matching
        .next()
        .ok_or_else(|| asset_error("missing retail_templates output for queues"))?;
    if matching.next().is_some() {
        return Err(asset_error("duplicate retail_templates output for queues"));
    }
    Ok(&templates.bytes)
}

fn captured_maps(
    bytes: &[u8],
    catalog_for: impl Fn(u64) -> Option<u64>,
) -> Result<HashMap<u64, Vec<u64>>> {
    let templates: Json = serde_json::from_slice(bytes)
        .map_err(|e| asset_error(format!("retail_templates decode failed: {e}")))?;
    if templates.get("format").and_then(Json::as_u64) != Some(1) {
        return Err(asset_error("unsupported retail_templates format"));
    }
    let mut ranked = templates
        .get("server")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter(|row| {
            row.get(0).and_then(Json::as_str) == Some(lobby_templates::RANKED)
                && row.get(1).and_then(Json::as_u64) == Some(36300)
        });
    let history = ranked
        .next()
        .and_then(Json::as_array)
        .filter(|row| row.len() == 3)
        .and_then(|row| row.get(2))
        .and_then(|ranked| ranked.get("+0x98"))
        .and_then(Json::as_array)
        .ok_or_else(|| asset_error("prepared retail templates are missing the ranked map table"))?;
    if ranked.next().is_some() {
        return Err(asset_error(
            "duplicate ranked map table in retail_templates",
        ));
    }

    let mut maps = HashMap::new();
    for (index, entry) in history.iter().enumerate() {
        let entry = entry
            .as_object()
            .ok_or_else(|| asset_error(format!("invalid ranked entry at +0x98[{index}]")))?;
        let Some(card) = entry.get("+0x18") else {
            continue;
        };
        let card_id = card
            .as_u64()
            .ok_or_else(|| asset_error(format!("invalid ranked card at +0x98[{index}].+0x18")))?;
        // The producer supplies full card GUIDs. Rebuilding the type from
        // the index would let an unrelated asset overwrite a bound card.
        let Some(catalog) = catalog_for(card_id) else {
            continue;
        };
        // An explicitly empty rotation is authoritative. Dropping malformed
        // items here would instead publish a different, partial rotation.
        let items = entry.get("+0xD8").and_then(Json::as_array).ok_or_else(|| {
            asset_error(format!("invalid ranked map list at +0x98[{index}].+0xD8"))
        })?;
        let mut rotation = Vec::with_capacity(items.len());
        for (slot, item) in items.iter().enumerate() {
            let map = item
                .as_u64()
                .filter(|&guid| guid >> 48 == 0x0800)
                .ok_or_else(|| {
                    asset_error(format!(
                        "invalid ranked map at +0x98[{index}].+0xD8[{slot}]"
                    ))
                })?;
            rotation.push(map);
        }
        maps.insert(catalog, rotation);
    }
    Ok(maps)
}

fn build_variants(headers: &BTreeMap<u64, Asset>) -> HashMap<u64, HashSet<u64>> {
    let mut variants: HashMap<u64, HashSet<u64>> = HashMap::new();
    for (&header_guid, asset) in headers {
        let Some(root) = asset.root() else {
            continue;
        };
        let base_map = root.guid("m_baseMap");
        if base_map != 0 {
            variants
                .entry(header_guid)
                .or_default()
                .insert(guid_from_parts(0x09F, base_map & INDEX_MASK));
        }
        if let Some(Value::Array(overrides)) = root.get("m_celebrationOverrides") {
            for item in overrides {
                let Some(ov) = asset.resolve(item) else {
                    continue;
                };
                let ov_map = ov.guid("m_map");
                if ov_map != 0 {
                    variants
                        .entry(guid_from_parts(0x09F, ov_map & INDEX_MASK))
                        .or_default()
                        .insert(header_guid);
                }
            }
        }
    }
    variants
}

fn code_name(index: u64) -> Option<&'static str> {
    match index {
        0x6D => Some("Quick Play (no role queue)"),
        0xED => Some("Quick Play"),
        0x70 => Some("Play vs AI (AI level 1)"),
        0x71 => Some("Play vs AI (AI level 2)"),
        0x72 => Some("Play vs AI (AI level 3)"),
        _ => None,
    }
}

fn team_key(member: &str) -> String {
    match member {
        "TeamBlue" => "blue".into(),
        "TeamRed" => "red".into(),
        "FFA" => "ffa".into(),
        other => other.to_owned(),
    }
}

fn team_index(member: &str) -> Option<u32> {
    match member {
        "TeamBlue" => Some(0),
        "TeamRed" => Some(1),
        _ => None,
    }
}

fn ai_level(member: &str) -> Option<u32> {
    match member {
        "x65913A19" => Some(0),
        "x78D9134A" => Some(1),
        "x5F5E3636" => Some(2),
        "xB54E4F48" => Some(3),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct QueueAiEntry {
    team: u32,
    level: u32,
}

fn extract_card_ai_entries(
    types: &Types,
    asset: &Asset,
    card: &Object,
) -> Result<Vec<QueueAiEntry>> {
    let mut entries = Vec::new();
    let Some(Value::Array(rules)) = card.get("m_7FB46D96") else {
        return Ok(entries);
    };
    for item in rules {
        let Some(rule) = asset.resolve(item) else {
            continue;
        };
        let level_name = enum_field_name(types, rule, "m_97CFD9DA").unwrap_or("");
        let level = ai_level(level_name)
            .ok_or_else(|| asset_error(format!("unknown AI level enum member {level_name:?}")))?;
        if level == 0 {
            continue;
        }
        let Some(team_name) = rule
            .get("m_team")
            .and_then(|v| asset.resolve(v))
            .and_then(|t| enum_field_name(types, t, "m_team"))
        else {
            continue;
        };
        let Some(team) = team_index(team_name) else {
            continue;
        };
        entries.push(QueueAiEntry { team, level });
    }
    entries.sort_by_key(|entry| (entry.team, entry.level));
    Ok(entries)
}

/// Derive `data/game_queue_ai_174.json` purely from `0x0C7` queue cards.
pub fn derive_queue_ai(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let types = Types::get();
    let guids = install.stored_guids(0x0C7);
    let cards: BTreeMap<u64, Asset> = install
        .stu_all(&guids)
        .into_iter()
        .filter_map(|(g, res)| res.ok().map(|asset| (g, asset)))
        .collect();

    let mut out_cards = Map::new();
    for (&card_guid, asset) in &cards {
        let Some(root) = asset.root() else {
            continue;
        };
        let entries = extract_card_ai_entries(types, asset, root)?;
        if !entries.is_empty() {
            out_cards.insert(guid_hex(card_guid), json!({ "ai": entries }));
        }
    }

    if out_cards.is_empty() {
        return Err(asset_error("did not derive any AI queue cards"));
    }

    let doc = json!({ "cards": out_cards });
    Ok(vec![Output::json(GAME_QUEUE_AI, &doc)])
}

/// Decode a little-endian 8-byte `teStructuredDataDateAndTime` bitfield to RFC3339 UTC.
///
/// Layout (from MSB, matching OpenWatch `internal/catalog/seasonlist.go`):
/// years after 2000 (bits 36+), month (32..36), day (27..32), hour (22..27),
/// minute (16..22), second (10..16).
fn packed_date_rfc3339(bytes: &[u8]) -> Result<String> {
    if bytes.is_empty() {
        return Ok("2000-01-01T00:00:00Z".to_owned());
    }
    let raw: [u8; 8] = bytes
        .try_into()
        .map_err(|_| asset_error(format!("invalid packed date length: {}", bytes.len())))?;
    let value = u64::from_le_bytes(raw);
    if value == 0 {
        return Ok("2000-01-01T00:00:00Z".to_owned());
    }
    let year = 2000 + (value >> 36);
    let month = (value >> 32) & 0xF;
    let day = (value >> 27) & 0x1F;
    let hour = (value >> 22) & 0x1F;
    let minute = (value >> 16) & 0x3F;
    let second = (value >> 10) & 0x3F;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return Err(asset_error(format!(
            "out-of-range packed date 0x{value:016X}: {year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
        )));
    }
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn season_unlock_guids(asset: &Asset, value: Option<&Value>) -> Vec<String> {
    let Some(container) = value.and_then(|v| asset.resolve(v)) else {
        return Vec::new();
    };
    guid_list(container.get("m_unlocks"))
        .into_iter()
        .map(guid_hex)
        .collect()
}

fn season_date_field(record: &Object, field_name: &str) -> Result<String> {
    match record.get(field_name) {
        Some(Value::Bytes(raw)) => packed_date_rfc3339(raw),
        None => Ok("2000-01-01T00:00:00Z".to_owned()),
        Some(other) => Err(asset_error(format!(
            "unexpected season date value for {field_name}: {other:?}"
        ))),
    }
}

fn extract_season_card(asset: &Asset, record: &Object) -> Result<Json> {
    let mut dates = Vec::with_capacity(SEASON_DATE_FIELDS.len());
    for field in SEASON_DATE_FIELDS {
        dates.push(season_date_field(record, field)?);
    }

    let mut tiers = Vec::new();
    if let Some(Value::Array(items)) = record.get(SEASON_END_UNLOCKS_FIELD) {
        for item in items {
            let Some(tier) = asset.resolve(item) else {
                continue;
            };
            tiers.push(json!({
                "unlocks": season_unlock_guids(asset, tier.get("m_unlocks")),
                "low": tier.u64(SEASON_TIER_MIN_FIELD).unwrap_or(0),
                "high": tier.u64(SEASON_TIER_MAX_FIELD).unwrap_or(0),
            }));
        }
    }

    let mut lists = Map::new();
    lists.insert(
        "0x50".to_owned(),
        json!(season_unlock_guids(
            asset,
            record.get(SEASON_PLACEMENT_UNLOCKS_FIELD)
        )),
    );
    lists.insert(
        "0x68".to_owned(),
        json!(season_unlock_guids(
            asset,
            record.get(SEASON_HEROIC_UNLOCKS_FIELD)
        )),
    );
    for (offset, field) in [
        ("0x80", SEASON_NEW_HEROES_FIELD),
        ("0x98", SEASON_NEW_MAPS_FIELD),
        ("0xC0", SEASON_DENYLISTED_ASSETS_FIELD),
    ] {
        let guids: Vec<String> = guid_list(record.get(field))
            .into_iter()
            .map(guid_hex)
            .collect();
        if !guids.is_empty() {
            lists.insert(offset.to_owned(), json!(guids));
        }
    }

    let mut ids = Map::new();
    for (offset, field) in [
        ("0xB0", SEASON_DIALOG_IMAGE_FIELD),
        ("0xB8", SEASON_CARD_IMAGE_FIELD),
    ] {
        let g = record.guid(field);
        if g != 0 {
            ids.insert(offset.to_owned(), json!(guid_hex(g)));
        }
    }

    let heroic_games = record
        .i64(SEASON_HEROIC_GAMES_FIELD)
        .unwrap_or(DEFAULT_HEROIC_GAMES);
    let placement_games = record
        .i64(SEASON_PLACEMENT_GAMES_FIELD)
        .unwrap_or(DEFAULT_PLACEMENT_GAMES);
    let sms_required = record
        .i64(SEASON_HEROIC_SMS_FIELD)
        .unwrap_or(DEFAULT_HEROIC_SMS)
        != 0;

    Ok(json!({
        "name": guid_hex(record.guid(SEASON_TITLE_FIELD)),
        "description": guid_hex(record.guid(SEASON_NAME_FIELD)),
        "dates": dates,
        "tiers": tiers,
        "maps": [],
        "lists": lists,
        "ids": ids,
        "numbers": {
            "0x110": heroic_games,
            "0x114": placement_games,
        },
        "flags": {
            "0x11C": sms_required,
        },
    }))
}

/// Derive `data/lobby_seasons_174.json` purely from `0x0C7` competitive queue cards.
pub fn derive_seasons(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let guids = install.stored_guids(0x0C7);
    let cards: BTreeMap<u64, Asset> = install
        .stu_all(&guids)
        .into_iter()
        .filter_map(|(g, res)| res.ok().map(|asset| (g, asset)))
        .collect();

    let mut out_cards = Map::new();
    for (&card_guid, asset) in &cards {
        let Some(root) = asset.root() else {
            continue;
        };
        let Some(ranked) = root.get(RANKED_DATA_FIELD).and_then(|v| asset.resolve(v)) else {
            continue;
        };
        out_cards.insert(guid_hex(card_guid), extract_season_card(asset, ranked)?);
    }

    if out_cards.is_empty() {
        return Err(asset_error("did not derive any competitive season cards"));
    }

    let doc = json!({ "cards": out_cards });
    Ok(vec![Output::json(LOBBY_SEASONS, &doc)])
}

fn enum_field_name(types: &Types, obj: &Object, field_name: &str) -> Option<&'static str> {
    let val = obj.i64(field_name)?;
    let field = types.field_named(obj.class, field_name)?;
    types.enum_member(field.type_name, val)
}

fn scene(header: &Object) -> &str {
    header.str("m_mapName").unwrap_or("")
}

fn folder(header: &Object) -> &str {
    let parts: Vec<&str> = scene(header)
        .split('\\')
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() > 2 { parts[1] } else { "" }
}

fn guid_list(val: Option<&Value>) -> Vec<u64> {
    let Some(Value::Array(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::Guid(g) if *g != 0 => Some(*g),
            _ => None,
        })
        .collect()
}

fn u64_list(val: Option<&Value>) -> Vec<u64> {
    let Some(Value::Array(items)) = val else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match item {
            Value::UInt(v) => Some(*v),
            Value::Guid(v) => Some(*v),
            Value::Int(v) => u64::try_from(*v).ok(),
            _ => None,
        })
        .collect()
}

/// Match Python's `re.split(r",\s*(?:and\s+)?", text)` + `.strip().lower()`.
fn split_map_tag_names(text: &str) -> Vec<String> {
    text.split(',')
        .map(|part| {
            let trimmed = part.trim_start();
            let without_and = match trimmed.strip_prefix("and") {
                Some(rest) if rest.chars().next().is_some_and(char::is_whitespace) => {
                    rest.trim_start()
                }
                _ => trimmed,
            };
            without_and.trim().to_lowercase()
        })
        .collect()
}

/// Match Python's `re.sub(r"\s*<[^>]*>", "", text)`.
fn strip_markup_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // Check if optional whitespace starting at `i` is followed by `<...>`.
        let mut j = i;
        while j < chars.len() && chars[j].is_whitespace() {
            j += 1;
        }
        if j < chars.len() && chars[j] == '<' {
            if let Some(rel_close) = chars[j + 1..].iter().position(|&c| c == '>') {
                i = j + 1 + rel_close + 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Match Python's `str.title()`.
fn title_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_cased = false;
    for ch in text.chars() {
        let is_cased = ch.is_alphabetic();
        if is_cased {
            if prev_cased {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            } else {
                for uc in ch.to_uppercase() {
                    out.push(uc);
                }
            }
        } else {
            out.push(ch);
        }
        prev_cased = is_cased;
    }
    out
}

#[cfg(test)]
mod tests;
