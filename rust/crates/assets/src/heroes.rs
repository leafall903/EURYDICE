//! Pure-Rust derivation of:
//! - `data/game_heroes_174.json` (playable heroes: name, class, 0x003 gameplay entity)
//! - `data/game_stats_174.json` (Tab board player/hero stats and `0x062` display types)
//! - `data/game_extra_bodies_174.json` (auxiliary walkable/bot `0x003` bodies mapped to `0x075` heroes)
//!
//! `game_extra_bodies_174.json` schema follows OpenWatch `data/game_extra_bodies_174.json`
//! and `internal/game/stu/graphmap/roster.go` (LicenseRef-OpenWatch-Snapshot-1.0),
//! derived purely from STU `0x075` hero records and `STUCharacterMoverComponent` checks.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use orpheus_stu::{Asset, Object, Value};
use serde::Serialize;

use crate::{
    Install, Output, Result, asset_error, guid_from_parts, guid_hex,
    guid_names::nullable_guid_name, guid_type,
};

pub const GAME_HEROES: &str = "data/game_heroes_174.json";
pub const GAME_STATS: &str = "data/game_stats_174.json";
pub const GAME_EXTRA_BODIES: &str = "data/game_extra_bodies_174.json";

const HERO_TYPE: u16 = 0x075;
const ENTITY_TYPE: u16 = 0x003;
const STAT_TYPE: u16 = 0x062;
const GAMEMODE_TYPE: u16 = 0x0C5;
const GENERIC_SETTINGS_TYPE: u16 = 0x054;
const PLAYER_STATS_SETTINGS_INDEX: u64 = 0x51;

const STU_HERO: u32 = 0x7C34_57DC;
const STU_PLAYER_STATS: u32 = 0x1304_7F85;
const STU_STAT: u32 = 0xC7BA_A017;
const STU_CHARACTER_MOVER_COMPONENT: u32 = 0x6EFD_BD73;

/// Secondary `STUEntityDefinition` slots on `STUHero` (checked for a character mover).
const HERO_AUX_ENTITY_FIELDS: &[&str] = &["m_322C521A", "m_26D71549", "m_8125713E"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtraBody {
    pub body: String,
    pub hero: String,
}

#[derive(Serialize)]
struct GameHero {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    en_name: Option<String>,
    class: String,
    body: String,
}

#[derive(Serialize)]
struct StatGroup {
    default: Vec<(String, u64)>,
    modes: BTreeMap<String, Vec<(String, u64)>>,
}

#[derive(Serialize)]
struct GameStats {
    player: StatGroup,
    heroes: BTreeMap<String, StatGroup>,
    stats: BTreeMap<String, Option<i64>>,
}

fn extract_stat_entries(
    asset: &Asset,
    value: Option<&Value>,
    used: &mut BTreeSet<u64>,
) -> Vec<(String, u64)> {
    let Some(Value::Array(items)) = value else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(entry) = asset.resolve(item) else {
            continue;
        };
        let stat = entry.guid("m_stat");
        if stat == 0 || guid_type(stat) != STAT_TYPE {
            continue;
        }
        let no_medal = entry.u64("m_60BFB2D1").unwrap_or(0);
        used.insert(stat);
        out.push((guid_hex(stat), no_medal));
    }
    out
}

fn extract_stat_group(
    asset: &Asset,
    root: &Object,
    default_field: &str,
    modes_field: &str,
    used: &mut BTreeSet<u64>,
) -> StatGroup {
    let default = extract_stat_entries(asset, root.get(default_field), used);
    let mut modes = BTreeMap::new();
    if let Some(Value::Array(items)) = root.get(modes_field) {
        for item in items {
            let Some(mode_entry) = asset.resolve(item) else {
                continue;
            };
            let mode = mode_entry.guid("m_gamemode");
            if mode == 0 || guid_type(mode) != GAMEMODE_TYPE {
                continue;
            }
            let Some(Value::Array(_)) = mode_entry.get("m_stats") else {
                continue;
            };
            let entries = extract_stat_entries(asset, mode_entry.get("m_stats"), used);
            modes.insert(guid_hex(mode), entries);
        }
    }
    StatGroup { default, modes }
}

pub fn derive(install: &Install, out: &Path) -> Result<Vec<Output>> {
    derive_with_progress(
        install,
        out,
        crate::ProgressCtx {
            step_index: 1,
            total_steps: 1,
            step_name: "heroes",
            sink: &crate::NoopProgress,
        },
    )
}

pub fn derive_with_progress(
    install: &Install,
    _out: &Path,
    progress: crate::ProgressCtx<'_>,
) -> Result<Vec<Output>> {
    let hero_guids = install.guids(HERO_TYPE);
    let total = hero_guids.len().max(1);
    progress.report(0, total, "hero catalogs");
    let hero_assets = install.stu_all(&hero_guids);

    let mut game_heroes = BTreeMap::new();
    let mut hero_stats = BTreeMap::new();
    let mut used_stats = BTreeSet::new();

    for (idx, (guid, result)) in hero_assets.iter().enumerate() {
        progress.report(idx + 1, total, "");
        let Ok(asset) = result else {
            continue;
        };
        let Some(hero) = asset.instance(STU_HERO) else {
            continue;
        };
        if hero.u64("m_62746D34").unwrap_or(0) == 0 {
            continue;
        }
        let body = hero.guid("m_gameplayEntity");
        if body == 0 || guid_type(body) != ENTITY_TYPE {
            continue;
        }
        let name = install
            .string(hero.guid("m_0EDCE350"))
            .map(|value| value.trim_end_matches(' ').to_owned())
            .unwrap_or_default();
        let en_name = install
            .english_string(hero.guid("m_0EDCE350"))
            .map(|value| value.trim_end_matches(' ').to_owned())
            .filter(|value| !value.is_empty());
        let class = nullable_guid_name(hero.guid("m_category")).unwrap_or_default();
        let key = guid_hex(*guid);
        game_heroes.insert(
            key.clone(),
            GameHero {
                name,
                en_name,
                class,
                body: guid_hex(body),
            },
        );
        hero_stats.insert(
            key,
            extract_stat_group(asset, hero, "m_FC833C02", "m_A341183E", &mut used_stats),
        );
    }

    if game_heroes.is_empty() {
        return Err(asset_error("no playable 0x075 heroes derived"));
    }

    let settings_guid = guid_from_parts(GENERIC_SETTINGS_TYPE, PLAYER_STATS_SETTINGS_INDEX);
    let settings_asset = install.stu(settings_guid)?;
    let settings_root = settings_asset
        .instance(STU_PLAYER_STATS)
        .ok_or_else(|| asset_error("0051.054 is not STU_13047F85"))?;
    let player_stats = extract_stat_group(
        &settings_asset,
        settings_root,
        "m_FC833C02",
        "m_A38A50B4",
        &mut used_stats,
    );

    let stat_guids: Vec<u64> = used_stats.into_iter().collect();
    let mut stats = BTreeMap::new();
    for (guid, result) in install.stu_all(&stat_guids) {
        let display_type = result.ok().and_then(|asset| {
            asset
                .instance(STU_STAT)
                .and_then(|s| s.i64("m_displayType"))
        });
        stats.insert(guid_hex(guid), display_type);
    }

    if stats.is_empty() {
        return Err(asset_error("no 0x062 gameplay stats derived"));
    }

    let game_stats = GameStats {
        player: player_stats,
        heroes: hero_stats,
        stats,
    };

    Ok(vec![
        Output::json_typed(GAME_HEROES, &game_heroes),
        Output::json_typed(GAME_STATS, &game_stats),
    ])
}

/// Purely build the sorted, deduplicated auxiliary body catalog from
/// `(hero_guid, is_playable, primary_body_guid, aux_mover_body_guids)` tuples.
fn collect_extra_bodies(hero_rows: &[(u64, bool, u64, Vec<u64>)]) -> Vec<ExtraBody> {
    let playable_primary: BTreeSet<u64> = hero_rows
        .iter()
        .filter(|&&(_, is_playable, body, _)| {
            is_playable && body != 0 && guid_type(body) == ENTITY_TYPE
        })
        .map(|&(_, _, body, _)| body)
        .collect();

    let mut pairs: BTreeSet<(u64, u64)> = BTreeSet::new();
    for (hero_guid, is_playable, primary_body, aux_bodies) in hero_rows {
        if *hero_guid == 0 || guid_type(*hero_guid) != HERO_TYPE {
            continue;
        }
        if !*is_playable
            && *primary_body != 0
            && guid_type(*primary_body) == ENTITY_TYPE
            && !playable_primary.contains(primary_body)
        {
            pairs.insert((*hero_guid, *primary_body));
        }
        for &aux in aux_bodies {
            if aux != 0
                && guid_type(aux) == ENTITY_TYPE
                && aux != *primary_body
                && !playable_primary.contains(&aux)
            {
                pairs.insert((*hero_guid, aux));
            }
        }
    }

    pairs
        .into_iter()
        .map(|(hero, body)| ExtraBody {
            body: guid_hex(body),
            hero: guid_hex(hero),
        })
        .collect()
}

/// Derive `data/game_extra_bodies_174.json` purely from `0x075` `STUHero` assets.
pub fn derive_extra_bodies(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let hero_guids = install.guids(HERO_TYPE);
    let hero_assets = install.stu_all(&hero_guids);

    let mut aux_candidates: BTreeSet<u64> = BTreeSet::new();
    let mut parsed_heroes: Vec<(u64, bool, u64, Vec<u64>)> = Vec::new();
    for (hero_guid, result) in &hero_assets {
        let Ok(asset) = result else {
            continue;
        };
        let Some(hero) = asset.instance(STU_HERO) else {
            continue;
        };
        let is_playable = hero.u64("m_62746D34").unwrap_or(0) != 0;
        let primary_body = hero.guid("m_gameplayEntity");
        let mut aux = Vec::new();
        if is_playable {
            for field in HERO_AUX_ENTITY_FIELDS {
                let candidate = hero.guid(field);
                if candidate != 0 && guid_type(candidate) == ENTITY_TYPE {
                    aux_candidates.insert(candidate);
                    aux.push(candidate);
                }
            }
        }
        parsed_heroes.push((*hero_guid, is_playable, primary_body, aux));
    }

    // Only keep playable-hero secondary entities that actually carry a character mover,
    // filtering out menu/preview/gallery entities.
    let aux_list: Vec<u64> = aux_candidates.into_iter().collect();
    let mover_bodies: BTreeSet<u64> = if aux_list.is_empty() {
        BTreeSet::new()
    } else {
        install
            .stu_all(&aux_list)
            .into_iter()
            .filter_map(|(guid, res)| {
                let asset = res.ok()?;
                asset.instance(STU_CHARACTER_MOVER_COMPONENT)?;
                Some(guid)
            })
            .collect()
    };

    for (_hero_guid, _is_playable, _primary_body, aux) in &mut parsed_heroes {
        aux.retain(|g| mover_bodies.contains(g));
    }

    let extra_bodies = collect_extra_bodies(&parsed_heroes);
    Ok(vec![Output::json_typed(GAME_EXTRA_BODIES, &extra_bodies)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extra_bodies_derives_bots_and_aux_bodies_and_excludes_playable_primaries() {
        let playable_hero = guid_from_parts(HERO_TYPE, 0x7A);
        let playable_body = guid_from_parts(ENTITY_TYPE, 0x100);
        let mech_aux_body = guid_from_parts(ENTITY_TYPE, 0x407);
        let bot_hero = guid_from_parts(HERO_TYPE, 0x16B);
        let bot_body = guid_from_parts(ENTITY_TYPE, 0x1403);
        let shared_body_bot = guid_from_parts(HERO_TYPE, 0x16C);

        let rows = vec![
            (playable_hero, true, playable_body, vec![mech_aux_body]),
            (bot_hero, false, bot_body, vec![]),
            // Non-playable record sharing a playable hero's primary body is excluded.
            (shared_body_bot, false, playable_body, vec![]),
        ];

        let got = collect_extra_bodies(&rows);
        assert_eq!(
            got,
            vec![
                ExtraBody {
                    body: guid_hex(mech_aux_body),
                    hero: guid_hex(playable_hero),
                },
                ExtraBody {
                    body: guid_hex(bot_body),
                    hero: guid_hex(bot_hero),
                },
            ]
        );
    }

    #[test]
    fn extra_bodies_rejects_zero_and_wrong_type_guids_and_is_deterministic() {
        let hero_a = guid_from_parts(HERO_TYPE, 0x10);
        let hero_b = guid_from_parts(HERO_TYPE, 0x20);
        let body_a = guid_from_parts(ENTITY_TYPE, 0x111);
        let body_b = guid_from_parts(ENTITY_TYPE, 0x222);
        let wrong_type = guid_from_parts(STAT_TYPE, 0x333);

        let forward = vec![
            (0, false, body_a, vec![]),
            (wrong_type, false, body_a, vec![]),
            (hero_a, false, 0, vec![wrong_type]),
            (hero_a, false, body_a, vec![body_a]),
            (hero_b, false, body_b, vec![]),
        ];
        let mut reversed = forward.clone();
        reversed.reverse();

        let out_a = collect_extra_bodies(&forward);
        let out_b = collect_extra_bodies(&reversed);
        assert_eq!(out_a, out_b);
        assert_eq!(out_a.len(), 2);
        assert_eq!(out_a[0].hero, guid_hex(hero_a));
        assert_eq!(out_a[1].hero, guid_hex(hero_b));
        assert!(collect_extra_bodies(&[]).is_empty());
    }
}
