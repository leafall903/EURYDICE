//! Pure-Rust Archives arrival root-motion curves and encounter tables.
//!
//! Emits:
//! - `data/archives_arrival_roots_174.json`
//! - `data/archives_encounter_174.json`
//!
//! # OpenWatch Provenance
//! Schema and root-motion sampling semantics are informed by OpenWatch
//! (`LicenseRef-OpenWatch-Snapshot-1.0`):
//! - `internal/game/archives/encounter.go` (`RootTrack`, `Encounter`, `Spawner`, `Point`, `Director`)
//! - `data/retribution_arrival_roots_174.json`
//! - `data/retribution_encounter_174.json`
//!
//! Unlike OpenWatch's offline Python dumps pinned to Rialto's entity chunk and
//! spawn table GUIDs, this derivation scans all `STUAnimBlendTreeSet` (`0x021`)
//! assets and all selected map entity chunks (`0x0DD0_000B_...`) generically in
//! pure Rust with zero hardcoded mission, map, hero, phase, or spawn-group GUIDs.
//! Unrelated PvP maps and blend tree sets without moving root curves degrade
//! cleanly and are omitted without error.

use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use orpheus_stu::{Asset, Object, Value};
use serde::{Deserialize, Serialize};

use crate::{
    Install, Output, Result, guid_hex, guid_type, maps,
    model::{AnimationPositionTrack, parse_animation_bone_positions},
};

pub const ARCHIVES_ARRIVAL_ROOTS: &str = "data/archives_arrival_roots_174.json";
pub const ARCHIVES_ENCOUNTER: &str = "data/archives_encounter_174.json";

/// Root bone ID in `0x006` `teAnimation` assets (matching OpenWatch `encounter.go`: bone 1).
pub const ROOT_BONE_ID: u32 = 1;

const ANIM_TYPE: u16 = 0x006;
const ANIM_ALIAS_TYPE: u16 = 0x014;
const BLEND_TREE_SET_TYPE: u16 = 0x021;

const STU_ANIM_BLEND_TREE_SET: u32 = 0xFC47_A2ED;
const STU_ANIM_GAME_DATA: u32 = 0x7D00_A73D;
const STU_LEAF_NODE: u32 = 0x3C8F_B392;
const STU_EMBED_NODE: u32 = 0x331B_7B06;
const STU_SWITCH_NODE: u32 = 0x4178_508A;
const STU_CATEGORY_NODE: u32 = 0x623B_2B19;

const STU_EC_AI_SPAWNER_INSTANCE_DATA: u32 = 0x9925_7985;
const STU_EC_HINT_POINT_INSTANCE_DATA: u32 = 0xF199_249B;
const GRAPH_STRIDE: usize = 40;

const MIN_DISPLACEMENT_EPS: f64 = 1e-4;
const MAX_TREE_DEPTH: usize = 32;

/// Sampled root-motion translation curve in the unit's local frame (`x` left, `y` up, `z` ahead, meters).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RootMotionCurve {
    pub duration: f64,
    pub times: Vec<f64>,
    pub positions: Vec<[f64; 3]>,
}

impl RootMotionCurve {
    /// Build a validated, finite, rounded root-motion curve from a parsed `0x006` bone position track.
    ///
    /// Returns `None` if the track has fewer than 2 finite samples, non-finite/negative timing,
    /// non-monotonic timestamps, or no meaningful root displacement.
    pub(crate) fn from_animation_track(track: &AnimationPositionTrack) -> Option<Self> {
        if !track.duration.is_finite()
            || track.duration < 0.0
            || !track.fps.is_finite()
            || track.fps <= 0.0
            || track.samples.len() < 2
        {
            return None;
        }
        let mut times = Vec::with_capacity(track.samples.len());
        let mut positions = Vec::with_capacity(track.samples.len());
        for &(frame, pos) in &track.samples {
            let t = r3(f64::from(frame) / track.fps);
            let p = [
                r3(f64::from(pos[0])),
                r3(f64::from(pos[1])),
                r3(f64::from(pos[2])),
            ];
            if !t.is_finite() || !p.iter().all(|v| v.is_finite()) {
                return None;
            }
            if let Some(&prev) = times.last() {
                if t < prev {
                    return None;
                }
            }
            times.push(t);
            positions.push(p);
        }
        let curve = Self {
            duration: r3(track.duration),
            times,
            positions,
        };
        if !curve.is_valid() || !curve.has_displacement() {
            return None;
        }
        Some(curve)
    }

    /// Returns `true` when the curve has finite duration, aligned arrays of length `>= 2`,
    /// monotonically non-decreasing finite timestamps, and finite coordinates.
    pub fn is_valid(&self) -> bool {
        if !self.duration.is_finite()
            || self.duration < 0.0
            || self.times.len() < 2
            || self.times.len() != self.positions.len()
        {
            return false;
        }
        let mut prev_t = f64::NEG_INFINITY;
        for (&t, pos) in self.times.iter().zip(self.positions.iter()) {
            if !t.is_finite() || t < prev_t || !pos.iter().all(|v| v.is_finite()) {
                return false;
            }
            prev_t = t;
        }
        true
    }

    /// Returns `true` when root displacement exceeds [`MIN_DISPLACEMENT_EPS`] on any axis.
    pub fn has_displacement(&self) -> bool {
        let Some(&first) = self.positions.first() else {
            return false;
        };
        self.positions.iter().skip(1).any(|p| {
            (p[0] - first[0]).abs() > MIN_DISPLACEMENT_EPS
                || (p[1] - first[1]).abs() > MIN_DISPLACEMENT_EPS
                || (p[2] - first[2]).abs() > MIN_DISPLACEMENT_EPS
        })
    }

    /// Linearly interpolate the root position at time `t` seconds, clamping outside `[times[0], times[last]]`.
    pub fn sample(&self, t: f64) -> [f64; 3] {
        let Some(&first) = self.positions.first() else {
            return [0.0, 0.0, 0.0];
        };
        if !t.is_finite() || self.times.is_empty() || t <= self.times[0] {
            return first;
        }
        for i in 1..self.times.len() {
            if t <= self.times[i] {
                let span = self.times[i] - self.times[i - 1];
                let frac = if span > 0.0 {
                    (t - self.times[i - 1]) / span
                } else {
                    1.0
                };
                let a = self.positions[i - 1];
                let b = self.positions[i];
                return [
                    a[0] + (b[0] - a[0]) * frac,
                    a[1] + (b[1] - a[1]) * frac,
                    a[2] + (b[2] - a[2]) * frac,
                ];
            }
        }
        self.positions.last().copied().unwrap_or(first)
    }
}

/// Top-level output document for `data/archives_arrival_roots_174.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArrivalRootsTable {
    /// Map of `blend_set_guid -> alias_guid -> RootMotionCurve`.
    pub blend_sets: BTreeMap<String, BTreeMap<String, RootMotionCurve>>,
}

/// Generic spawner record extracted from a map's `0x0DD0_000B` entity chunk.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpawnerEntry {
    pub index: usize,
    pub at: [f64; 3],
    pub yaw_deg: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hero: Option<String>,
    pub team: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identifier: Option<String>,
    pub graphs: Vec<String>,
}

/// Per-map encounter records discovered generically from entity chunks.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MapEncounterEntry {
    pub spawners: Vec<SpawnerEntry>,
    pub hint_points: BTreeMap<String, [f64; 3]>,
}

impl MapEncounterEntry {
    pub fn is_empty(&self) -> bool {
        self.spawners.is_empty() && self.hint_points.is_empty()
    }
}

/// Top-level output document for `data/archives_encounter_174.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EncounterTable {
    /// Map of `map_guid -> MapEncounterEntry` (only maps with discovered spawners or hint points).
    pub maps: BTreeMap<String, MapEncounterEntry>,
    /// Map of `blend_set_guid -> alias_guid -> animation_guid[]` for moving arrival clips.
    pub arrival_clips: BTreeMap<String, BTreeMap<String, Vec<String>>>,
}

/// Derive `archives_arrival_roots_174.json` and `archives_encounter_174.json` generically
/// from blend tree sets (`0x021`), animations (`0x006`), and selected map entity chunks (`0x0DD0_000B`).
pub fn derive(install: &Install, _out: &Path) -> Result<Vec<Output>> {
    let (roots_table, arrival_clips) = derive_arrival_roots(install);
    let maps = derive_map_encounters(install)?;
    let encounter_table = EncounterTable {
        maps,
        arrival_clips,
    };
    Ok(vec![
        Output::json_typed(ARCHIVES_ARRIVAL_ROOTS, &roots_table),
        Output::json_typed(ARCHIVES_ENCOUNTER, &encounter_table),
    ])
}

fn derive_arrival_roots(
    install: &Install,
) -> (
    ArrivalRootsTable,
    BTreeMap<String, BTreeMap<String, Vec<String>>>,
) {
    let mut blend_sets: BTreeMap<String, BTreeMap<String, RootMotionCurve>> = BTreeMap::new();
    let mut arrival_clips: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut anim_curve_cache: BTreeMap<u64, Option<RootMotionCurve>> = BTreeMap::new();

    let set_guids = install.guids(BLEND_TREE_SET_TYPE);
    for (set_guid, result) in install.stu_all(&set_guids) {
        let Ok(asset) = result else {
            continue;
        };
        let Some(set) = asset.instance(STU_ANIM_BLEND_TREE_SET) else {
            continue;
        };
        let Some(Value::Array(aliases)) = set.get("m_253EE7C8") else {
            continue;
        };
        let Some(Value::Array(items)) = set.get("m_blendTreeItems") else {
            continue;
        };
        if aliases.len() != items.len() {
            continue;
        }

        let mut curves_for_set: BTreeMap<String, RootMotionCurve> = BTreeMap::new();
        let mut clips_for_set: BTreeMap<String, Vec<String>> = BTreeMap::new();

        for (alias_val, item_val) in aliases.iter().zip(items.iter()) {
            let alias = match alias_val {
                Value::UInt(u) | Value::Guid(u) => *u,
                _ => continue,
            };
            if alias == 0 || (alias >> 48) != 0x0C80 || (alias & 0xFFFF_FFFF) == 0 {
                continue;
            }
            let Some(item) = asset.resolve(item_val) else {
                continue;
            };
            let Some(gd) = item.get("m_gameData").and_then(|v| asset.resolve(v)) else {
                continue;
            };
            if gd.class != STU_ANIM_GAME_DATA {
                continue;
            }

            let mut anim_guids = Vec::new();
            let mut visited_aliases = HashSet::new();
            visited_aliases.insert(alias);
            collect_node_animations(
                &asset,
                set,
                gd,
                first_anim_node(&asset, gd),
                0,
                &mut visited_aliases,
                &mut anim_guids,
            );
            anim_guids.sort_unstable();
            anim_guids.dedup();

            let mut chosen_curve: Option<RootMotionCurve> = None;
            let mut moving_clips: Vec<String> = Vec::new();
            for anim_guid in anim_guids {
                let cached = anim_curve_cache
                    .entry(anim_guid)
                    .or_insert_with(|| load_root_motion_curve(install, anim_guid));
                if let Some(curve) = cached {
                    moving_clips.push(guid_hex(anim_guid));
                    if chosen_curve.is_none() {
                        chosen_curve = Some(curve.clone());
                    }
                }
            }

            if let Some(curve) = chosen_curve {
                let alias_hex = guid_hex(alias);
                curves_for_set.insert(alias_hex.clone(), curve);
                clips_for_set.insert(alias_hex, moving_clips);
            }
        }

        if !curves_for_set.is_empty() {
            let set_hex = guid_hex(set_guid);
            blend_sets.insert(set_hex.clone(), curves_for_set);
            arrival_clips.insert(set_hex, clips_for_set);
        }
    }

    (ArrivalRootsTable { blend_sets }, arrival_clips)
}

fn load_root_motion_curve(install: &Install, anim_guid: u64) -> Option<RootMotionCurve> {
    if guid_type(anim_guid) != ANIM_TYPE {
        return None;
    }
    let bytes = install.game().read(anim_guid).ok()?;
    let track = parse_animation_bone_positions(&bytes, ROOT_BONE_ID)?;
    RootMotionCurve::from_animation_track(&track)
}

fn derive_map_encounters(install: &Install) -> Result<BTreeMap<String, MapEncounterEntry>> {
    let selected = maps::selected_maps(install)?;
    let chunk_guids: Vec<u64> = selected
        .iter()
        .map(|&map_guid| 0x0DD0_000B_0000_0000 | (map_guid & 0xFFFF_FFFF))
        .collect();

    let mut out = BTreeMap::new();
    for (chunk_guid, res) in install.game().read_all(&chunk_guids) {
        let Ok(bytes) = res else {
            // Missing entity chunk degrades cleanly without failing unrelated maps.
            continue;
        };
        let entry = parse_map_encounter_chunk(&bytes);
        if !entry.is_empty() {
            let map_guid = 0x0800_0000_0000_0000 | (chunk_guid & 0xFFFF_FFFF);
            out.insert(guid_hex(map_guid), entry);
        }
    }
    Ok(out)
}

/// Parse a map's `0x0DD0_000B` entity chunk for AI spawners and hint points.
///
/// Degrades cleanly to an empty [`MapEncounterEntry`] on truncated, non-matching,
/// or unrelated PvP chunks, and drops any record with non-finite coordinates.
pub fn parse_map_encounter_chunk(data: &[u8]) -> MapEncounterEntry {
    let mut entry = MapEncounterEntry::default();
    if data.len() < 16 {
        return entry;
    }
    let count = u32_le(data, 0) as usize;
    let mut position = u32_le(data, 8) as usize;

    for index in 0..count {
        if position + 24 > data.len() {
            break;
        }
        let size = u32_le(data, position + 20) as usize;
        let body = position + 24;
        if body + 112 > data.len() {
            break;
        }
        let translation = [
            f64::from(f32_le(data, body + 24)),
            f64::from(f32_le(data, body + 28)),
            f64::from(f32_le(data, body + 32)),
        ];
        let rotation = [
            f64::from(f32_le(data, body + 48)),
            f64::from(f32_le(data, body + 52)),
            f64::from(f32_le(data, body + 56)),
            f64::from(f32_le(data, body + 60)),
        ];
        let pos_finite = translation.iter().all(|v| v.is_finite());
        let comp_count = u32_le(data, body + 64) as usize;

        if pos_finite {
            let rounded_pos = [r3(translation[0]), r3(translation[1]), r3(translation[2])];
            let yaw_deg = quat_yaw_deg(rotation);

            for k in 0..comp_count {
                let comp_entry = body + 112 + 8 * k;
                if comp_entry + 8 > data.len() {
                    break;
                }
                let rel = u32_le(data, comp_entry + 4) as usize;
                let Some(blob) = comp_entry.checked_add(rel) else {
                    continue;
                };
                if blob + 12 > data.len() || &data[blob..blob + 4] != b"DUTS" {
                    continue;
                }
                let inst_rel = u32_le(data, blob + 8) as usize;
                let Some(inst) = blob.checked_add(inst_rel) else {
                    continue;
                };
                if inst + 4 > data.len() {
                    continue;
                }
                let kind = u32_le(data, inst);
                if kind == STU_EC_HINT_POINT_INSTANCE_DATA && inst + 24 <= data.len() {
                    let id = u64_le(data, inst + 16);
                    if id != 0 {
                        entry.hint_points.insert(guid_hex(id), rounded_pos);
                    }
                    continue;
                }
                if kind == STU_EC_AI_SPAWNER_INSTANCE_DATA && inst + 60 <= data.len() {
                    let hero_guid = u64_le(data, inst + 16);
                    let identifier = u64_le(data, inst + 32);
                    let team = i32_le(data, inst + 56);
                    let mut graphs = Vec::new();
                    let graphs_rel = u64_le(data, inst + 40) as usize;
                    if graphs_rel != 0 {
                        if let Some(hdr) = blob.checked_add(graphs_rel) {
                            if hdr + 16 <= data.len() {
                                let total = u64_le(data, hdr) as usize;
                                let first = u64_le(data, hdr + 8) as usize;
                                if let Some(first_abs) = blob.checked_add(first) {
                                    for n in 0..total {
                                        let Some(at) = first_abs.checked_add(GRAPH_STRIDE * n)
                                        else {
                                            break;
                                        };
                                        if at + 16 > data.len() {
                                            break;
                                        }
                                        let g = u64_le(data, at + 8);
                                        if g != 0 {
                                            graphs.push(guid_hex(g));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    entry.spawners.push(SpawnerEntry {
                        index,
                        at: rounded_pos,
                        yaw_deg,
                        hero: (hero_guid != 0).then(|| guid_hex(hero_guid)),
                        team,
                        identifier: (identifier != 0).then(|| guid_hex(identifier)),
                        graphs,
                    });
                }
            }
        }

        if size == 0 {
            break;
        }
        let Some(next) = position.checked_add(size) else {
            break;
        };
        position = next;
    }

    entry
}

fn first_anim_node<'a>(asset: &'a Asset, gd: &'a Object) -> Option<&'a Object> {
    let Value::Array(nodes) = gd.get("m_animNodes")? else {
        return None;
    };
    nodes.first().and_then(|v| asset.resolve(v))
}

fn lookup_blend_tree_item<'a>(
    asset: &'a Asset,
    set: &'a Object,
    alias_guid: u64,
) -> Option<&'a Object> {
    let Value::Array(aliases) = set.get("m_253EE7C8")? else {
        return None;
    };
    let Value::Array(items) = set.get("m_blendTreeItems")? else {
        return None;
    };
    for (alias_val, item_val) in aliases.iter().zip(items.iter()) {
        if let Value::UInt(u) | Value::Guid(u) = alias_val {
            if *u == alias_guid {
                return asset.resolve(item_val);
            }
        }
    }
    None
}

fn collect_node_animations(
    asset: &Asset,
    set: &Object,
    gd: &Object,
    node: Option<&Object>,
    depth: usize,
    visited_aliases: &mut HashSet<u64>,
    out: &mut Vec<u64>,
) {
    if depth >= MAX_TREE_DEPTH {
        return;
    }
    let Some(node) = node else {
        return;
    };
    if node.class == STU_LEAF_NODE {
        if let Some(idx) = node.i64("m_9D16E038").and_then(|i| usize::try_from(i).ok()) {
            if let Some(Value::Array(anim_datas)) = gd.get("m_animDatas") {
                if let Some(ad) = anim_datas.get(idx).and_then(|v| asset.resolve(v)) {
                    for field in ["m_584DEF6E", "m_9FCB2C8A"] {
                        let g = ad.u64_or_guid(field);
                        if g != 0 && guid_type(g) == ANIM_TYPE {
                            out.push(g);
                        }
                    }
                }
            }
        }
        return;
    }
    if node.class == STU_EMBED_NODE {
        if let Some(nested) = node.get("m_EB45D767").and_then(|v| asset.resolve(v)) {
            if nested.class == STU_ANIM_GAME_DATA {
                collect_node_animations(
                    asset,
                    set,
                    nested,
                    first_anim_node(asset, nested),
                    depth + 1,
                    visited_aliases,
                    out,
                );
            }
        }
        if let Some(Value::UInt(alias_ref) | Value::Guid(alias_ref)) = node.stored(0xF9C9_453C) {
            if *alias_ref != 0
                && guid_type(*alias_ref) == ANIM_ALIAS_TYPE
                && visited_aliases.insert(*alias_ref)
            {
                if let Some(item) = lookup_blend_tree_item(asset, set, *alias_ref) {
                    if let Some(sub_gd) = item.get("m_gameData").and_then(|v| asset.resolve(v)) {
                        if sub_gd.class == STU_ANIM_GAME_DATA {
                            collect_node_animations(
                                asset,
                                set,
                                sub_gd,
                                first_anim_node(asset, sub_gd),
                                depth + 1,
                                visited_aliases,
                                out,
                            );
                        }
                    }
                }
            }
        }
        return;
    }
    if node.class == STU_SWITCH_NODE || node.class == STU_CATEGORY_NODE {
        if let Some(Value::Array(children)) = node.get("m_children") {
            for child in children {
                let Some(child_obj) = asset.resolve(child) else {
                    continue;
                };
                if let Some(next_val) = child_obj.get("m_child") {
                    collect_node_animations(
                        asset,
                        set,
                        gd,
                        asset.resolve(next_val),
                        depth + 1,
                        visited_aliases,
                        out,
                    );
                }
            }
        }
    }
}

fn quat_yaw_deg(q: [f64; 4]) -> f64 {
    if !q.iter().all(|v| v.is_finite()) {
        return 0.0;
    }
    let siny_cosp = 2.0 * (q[3] * q[1] + q[0] * q[2]);
    let cosy_cosp = 1.0 - 2.0 * (q[1] * q[1] + q[2] * q[2]);
    r3(siny_cosp.atan2(cosy_cosp).to_degrees())
}

fn r3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn u32_le(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4)
        .and_then(|s| s.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0)
}

fn i32_le(data: &[u8], at: usize) -> i32 {
    data.get(at..at + 4)
        .and_then(|s| s.try_into().ok())
        .map(i32::from_le_bytes)
        .unwrap_or(0)
}

fn u64_le(data: &[u8], at: usize) -> u64 {
    data.get(at..at + 8)
        .and_then(|s| s.try_into().ok())
        .map(u64::from_le_bytes)
        .unwrap_or(0)
}

fn f32_le(data: &[u8], at: usize) -> f32 {
    data.get(at..at + 4)
        .and_then(|s| s.try_into().ok())
        .map(f32::from_le_bytes)
        .unwrap_or(f32::NAN)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a synthetic `0x006` `teAnimation` binary containing one bone with position keyframes.
    fn build_synthetic_anim(
        bone_id: u32,
        duration: f32,
        fps: f32,
        keys: &[(i32, [f32; 3])],
    ) -> Vec<u8> {
        let info_table_size = ((f64::from(fps) * f64::from(duration)) as i32) + 1;
        let use_u8 = info_table_size <= 255;

        let bone_list_offset: usize = 80;
        let info_table_offset: usize = 88; // 8-byte aligned
        let stream_pos = info_table_offset;
        let idx_base = stream_pos + 32;
        let idx_bytes_len = if use_u8 { keys.len() } else { keys.len() * 2 };
        let padded_idx = (idx_bytes_len + 3) & !3;
        let data_base = idx_base + padded_idx;
        let total_len = data_base + keys.len() * 12;

        let mut buf = vec![0u8; total_len];
        buf[2..4].copy_from_slice(&1u16.to_le_bytes()); // bone_count = 1
        buf[16..20].copy_from_slice(&duration.to_le_bytes());
        buf[24..28].copy_from_slice(&fps.to_le_bytes());
        buf[48..56].copy_from_slice(&(bone_list_offset as i64).to_le_bytes());
        buf[72..80].copy_from_slice(&(info_table_offset as i64).to_le_bytes());

        buf[bone_list_offset..bone_list_offset + 4]
            .copy_from_slice(&(bone_id as i32).to_le_bytes());

        // Info table entry (32 bytes): pos_count at +2, pos_idx_off at +12, pos_data_off at +24
        let pos_idx_off = ((idx_base - stream_pos) / 4) as i32;
        let pos_data_off = ((data_base - stream_pos) / 4) as i32;
        buf[stream_pos + 2..stream_pos + 4].copy_from_slice(&(keys.len() as u16).to_le_bytes());
        buf[stream_pos + 12..stream_pos + 16].copy_from_slice(&pos_idx_off.to_le_bytes());
        buf[stream_pos + 24..stream_pos + 28].copy_from_slice(&pos_data_off.to_le_bytes());

        for (j, &(frame, pos)) in keys.iter().enumerate() {
            if use_u8 {
                buf[idx_base + j] = frame as u8;
            } else {
                let at = idx_base + j * 2;
                buf[at..at + 2].copy_from_slice(&(frame as i16).to_le_bytes());
            }
            let pat = data_base + j * 12;
            buf[pat..pat + 4].copy_from_slice(&pos[0].to_le_bytes());
            buf[pat + 4..pat + 8].copy_from_slice(&pos[1].to_le_bytes());
            buf[pat + 8..pat + 12].copy_from_slice(&pos[2].to_le_bytes());
        }
        buf
    }

    fn build_synthetic_entity_chunk(
        translation: [f32; 3],
        rotation: [f32; 4],
        component_class: u32,
        hero_or_id: u64,
        team: i32,
    ) -> Vec<u8> {
        let placeable_off: usize = 16;
        let body_off = placeable_off + 24;
        let comp_entry_off = body_off + 112;
        let blob_off = comp_entry_off + 8;
        let inst_off = blob_off + 16;
        let inst_size = 64usize;
        let total_size = inst_off + inst_size;
        let record_size = total_size - placeable_off;

        let mut buf = vec![0u8; total_size];
        // Header: count=1, first_offset=16
        buf[0..4].copy_from_slice(&1u32.to_le_bytes());
        buf[8..12].copy_from_slice(&(placeable_off as u32).to_le_bytes());

        // Placeable record header: size at +20
        buf[placeable_off + 20..placeable_off + 24]
            .copy_from_slice(&(record_size as u32).to_le_bytes());

        // Translation at body+24..36, rotation at body+48..64, comp_count at body+64
        buf[body_off + 24..body_off + 28].copy_from_slice(&translation[0].to_le_bytes());
        buf[body_off + 28..body_off + 32].copy_from_slice(&translation[1].to_le_bytes());
        buf[body_off + 32..body_off + 36].copy_from_slice(&translation[2].to_le_bytes());
        buf[body_off + 48..body_off + 52].copy_from_slice(&rotation[0].to_le_bytes());
        buf[body_off + 52..body_off + 56].copy_from_slice(&rotation[1].to_le_bytes());
        buf[body_off + 56..body_off + 60].copy_from_slice(&rotation[2].to_le_bytes());
        buf[body_off + 60..body_off + 64].copy_from_slice(&rotation[3].to_le_bytes());
        buf[body_off + 64..body_off + 68].copy_from_slice(&1u32.to_le_bytes());

        // Component entry: relative offset from comp_entry to blob
        let rel = (blob_off - comp_entry_off) as u32;
        buf[comp_entry_off + 4..comp_entry_off + 8].copy_from_slice(&rel.to_le_bytes());

        // DUTS header
        buf[blob_off..blob_off + 4].copy_from_slice(b"DUTS");
        buf[blob_off + 8..blob_off + 12]
            .copy_from_slice(&((inst_off - blob_off) as u32).to_le_bytes());

        // Component instance
        buf[inst_off..inst_off + 4].copy_from_slice(&component_class.to_le_bytes());
        buf[inst_off + 16..inst_off + 24].copy_from_slice(&hero_or_id.to_le_bytes());
        buf[inst_off + 56..inst_off + 60].copy_from_slice(&team.to_le_bytes());
        buf
    }

    #[test]
    fn root_motion_curve_from_synthetic_animation_positive() {
        let raw = build_synthetic_anim(
            ROOT_BONE_ID,
            2.0,
            30.0,
            &[
                (60, [0.0, 0.0, 4.0]),
                (0, [0.0, 0.0, 0.0]),
                (30, [0.5, 1.0, 2.0]),
            ],
        );
        let track = parse_animation_bone_positions(&raw, ROOT_BONE_ID).expect("valid root track");
        let curve = RootMotionCurve::from_animation_track(&track).expect("valid moving curve");
        assert!(curve.is_valid());
        assert!(curve.has_displacement());
        assert_eq!(curve.duration, 2.0);
        assert_eq!(curve.times, vec![0.0, 1.0, 2.0]);
        assert_eq!(
            curve.positions,
            vec![[0.0, 0.0, 0.0], [0.5, 1.0, 2.0], [0.0, 0.0, 4.0]]
        );
    }

    #[test]
    fn root_motion_curve_sample_interpolates_and_clamps() {
        let curve = RootMotionCurve {
            duration: 2.0,
            times: vec![0.0, 1.0, 2.0],
            positions: vec![[0.0, 0.0, 0.0], [2.0, 4.0, 6.0], [2.0, 4.0, 10.0]],
        };
        assert_eq!(curve.sample(-5.0), [0.0, 0.0, 0.0]);
        assert_eq!(curve.sample(f64::NAN), [0.0, 0.0, 0.0]);
        assert_eq!(curve.sample(0.5), [1.0, 2.0, 3.0]);
        assert_eq!(curve.sample(1.5), [2.0, 4.0, 8.0]);
        assert_eq!(curve.sample(9.0), [2.0, 4.0, 10.0]);
    }

    #[test]
    fn root_motion_curve_rejects_static_and_single_key_tracks() {
        let single = build_synthetic_anim(ROOT_BONE_ID, 1.0, 30.0, &[(0, [0.0, 0.0, 1.0])]);
        let single_track = parse_animation_bone_positions(&single, ROOT_BONE_ID).expect("1 key");
        assert!(RootMotionCurve::from_animation_track(&single_track).is_none());

        let static_anim = build_synthetic_anim(
            ROOT_BONE_ID,
            1.0,
            30.0,
            &[(0, [1.0, 2.0, 3.0]), (30, [1.0, 2.0, 3.0])],
        );
        let static_track =
            parse_animation_bone_positions(&static_anim, ROOT_BONE_ID).expect("2 static keys");
        assert!(RootMotionCurve::from_animation_track(&static_track).is_none());
    }

    #[test]
    fn root_motion_curve_rejects_non_finite_and_truncated_buffers() {
        assert!(parse_animation_bone_positions(&[0u8; 16], ROOT_BONE_ID).is_none());
        let bad_dur = build_synthetic_anim(
            ROOT_BONE_ID,
            f32::NAN,
            30.0,
            &[(0, [0.0, 0.0, 0.0]), (10, [1.0, 0.0, 0.0])],
        );
        assert!(parse_animation_bone_positions(&bad_dur, ROOT_BONE_ID).is_none());

        let bad_fps = build_synthetic_anim(
            ROOT_BONE_ID,
            1.0,
            0.0,
            &[(0, [0.0, 0.0, 0.0]), (10, [1.0, 0.0, 0.0])],
        );
        assert!(parse_animation_bone_positions(&bad_fps, ROOT_BONE_ID).is_none());

        let nan_key = build_synthetic_anim(
            ROOT_BONE_ID,
            1.0,
            30.0,
            &[(0, [f32::NAN, 0.0, 0.0]), (10, [1.0, 0.0, 0.0])],
        );
        let nan_track =
            parse_animation_bone_positions(&nan_key, ROOT_BONE_ID).expect("1 valid key");
        assert!(RootMotionCurve::from_animation_track(&nan_track).is_none());
    }

    #[test]
    fn root_motion_curve_ignores_missing_root_bone() {
        let wrong_bone = build_synthetic_anim(
            42,
            1.0,
            30.0,
            &[(0, [0.0, 0.0, 0.0]), (30, [1.0, 2.0, 3.0])],
        );
        assert!(parse_animation_bone_positions(&wrong_bone, ROOT_BONE_ID).is_none());
    }

    #[test]
    fn root_motion_curve_supports_i16_frame_indices() {
        let long_anim = build_synthetic_anim(
            ROOT_BONE_ID,
            10.0,
            30.0,
            &[(0, [0.0, 0.0, 0.0]), (300, [0.0, 0.0, 12.5])],
        );
        let track =
            parse_animation_bone_positions(&long_anim, ROOT_BONE_ID).expect("i16 frame track");
        let curve = RootMotionCurve::from_animation_track(&track).expect("valid long curve");
        assert_eq!(curve.times, vec![0.0, 10.0]);
        assert_eq!(curve.positions[1], [0.0, 0.0, 12.5]);
    }

    #[test]
    fn parse_map_encounter_chunk_extracts_spawners_and_hints() {
        let spawner_chunk = build_synthetic_entity_chunk(
            [12.3456, 2.0, -7.5],
            [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ],
            STU_EC_AI_SPAWNER_INSTANCE_DATA,
            0x02E0_0000_0000_01AC,
            1,
        );
        let parsed = parse_map_encounter_chunk(&spawner_chunk);
        assert_eq!(parsed.spawners.len(), 1);
        assert_eq!(parsed.spawners[0].at, [12.346, 2.0, -7.5]);
        assert_eq!(parsed.spawners[0].team, 1);
        assert_eq!(
            parsed.spawners[0].hero.as_deref(),
            Some("0x02E00000000001AC")
        );
        assert!((parsed.spawners[0].yaw_deg - 90.0).abs() < 0.01);

        let hint_chunk = build_synthetic_entity_chunk(
            [5.0, 1.0, 3.0],
            [0.0, 0.0, 0.0, 1.0],
            STU_EC_HINT_POINT_INSTANCE_DATA,
            0x0D60_0000_0000_04D0,
            0,
        );
        let parsed_hint = parse_map_encounter_chunk(&hint_chunk);
        assert!(parsed_hint.spawners.is_empty());
        assert_eq!(
            parsed_hint.hint_points.get("0x0D600000000004D0"),
            Some(&[5.0, 1.0, 3.0])
        );
    }

    #[test]
    fn parse_map_encounter_chunk_degrades_cleanly_on_empty_or_pvp_chunk() {
        assert!(parse_map_encounter_chunk(&[]).is_empty());
        assert!(parse_map_encounter_chunk(&[0u8; 8]).is_empty());

        let unrelated_pvp =
            build_synthetic_entity_chunk([1.0, 2.0, 3.0], [0.0, 0.0, 0.0, 1.0], 0xDEAD_BEEF, 0, 0);
        assert!(parse_map_encounter_chunk(&unrelated_pvp).is_empty());
    }

    #[test]
    fn parse_map_encounter_chunk_skips_non_finite_coordinates() {
        let nan_chunk = build_synthetic_entity_chunk(
            [f32::NAN, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            STU_EC_AI_SPAWNER_INSTANCE_DATA,
            0x02E0_0000_0000_01AC,
            1,
        );
        assert!(parse_map_encounter_chunk(&nan_chunk).is_empty());
    }

    #[test]
    fn encounter_and_roots_tables_serialize_deterministically() {
        let mut blend_sets = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        aliases.insert(
            "0x0C800000000004E8".to_owned(),
            RootMotionCurve {
                duration: 2.0,
                times: vec![0.0, 2.0],
                positions: vec![[0.0, 0.0, 0.0], [0.0, 0.0, 3.5]],
            },
        );
        blend_sets.insert("0x004000000000079C".to_owned(), aliases);
        let roots = ArrivalRootsTable { blend_sets };
        let json = serde_json::to_string(&roots).expect("serialize roots");
        let back: ArrivalRootsTable = serde_json::from_str(&json).expect("deserialize roots");
        assert_eq!(roots, back);

        let empty_encounter = EncounterTable::default();
        let enc_json = serde_json::to_string(&empty_encounter).expect("serialize empty encounter");
        let enc_back: EncounterTable =
            serde_json::from_str(&enc_json).expect("deserialize empty encounter");
        assert_eq!(empty_encounter, enc_back);
    }
}
