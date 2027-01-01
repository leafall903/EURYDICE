//! Extract retail 104319 world-space AREA boxes referenced by placed damage areas.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
};

use orpheus_stu::Types;
use serde_json::{Value as JsonValue, json};

use super::r3;
use crate::Install;

const DAMAGE_AREA_COMPONENT: u32 = 5;

fn u16_le(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([data[off], data[off + 1]])
}

fn u32_le(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn f32_le(data: &[u8], off: usize) -> f32 {
    f32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn read_placeables(data: &[u8]) -> Vec<Range<usize>> {
    if data.len() < 12 {
        return Vec::new();
    }
    let count = u32_le(data, 0) as usize;
    let mut offset = u32_le(data, 8) as usize;
    if offset < 12 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for _ in 0..count {
        if data.len().saturating_sub(offset) < 24 {
            break;
        }
        let length = u32_le(data, offset + 20) as usize;
        if length < 24 || length > data.len() - offset {
            break;
        }
        out.push(offset..offset + length);
        offset += length;
    }
    out
}

/// Component tables belong to their ENTITY records. The referenced DUTS
/// blobs can instead occupy a shared tail after *all* placeable records.
fn damage_area_components(data: &[u8]) -> impl Iterator<Item = (&[u8], bool)> {
    let records = read_placeables(data);
    // A truncated placeable list cannot establish where the shared tail
    // begins. Inline components still have an independent record boundary.
    let tail = records
        .last()
        .filter(|_| records.len() == u32_le(data, 0) as usize)
        .map(|record| record.end);
    let mut starts = BTreeSet::new();
    let mut other_starts = BTreeSet::new();
    let mut components = Vec::new();
    for record in records {
        let body = record.start + 24;
        if record.end - body < 112 {
            continue;
        }
        let count = u32_le(data, body + 64) as usize;
        let table = body + 112;
        if count > (record.end - table) / 8 {
            continue;
        }
        let table_end = table + count * 8;
        for entry in (table..table_end).step_by(8) {
            let Some(start) = entry.checked_add(u32_le(data, entry + 4) as usize) else {
                continue;
            };
            let inline = start < record.end;
            if start < table_end
                || (!inline && tail.is_none_or(|end| start < end))
                || start >= data.len()
            {
                continue;
            }
            // Even an unrelated component terminates the preceding blob.
            starts.insert(start);
            if u32_le(data, entry) == DAMAGE_AREA_COMPONENT {
                components.push((start, record.end));
            } else {
                other_starts.insert(start);
            }
        }
    }
    components
        .into_iter()
        .filter_map(move |(start, record_end)| {
            // A shared reference of the same kind is valid. Conflicting component
            // kinds cannot establish which record owns the data at this offset.
            if other_starts.contains(&start) {
                return None;
            }
            let inline = start < record_end;
            let limit = if inline { record_end } else { data.len() };
            let end = starts
                .range(start + 1..limit)
                .next()
                .copied()
                .unwrap_or(limit);
            Some((&data[start..end], inline))
        })
}

fn damage_area_uuid(blob: &[u8], inline: bool) -> Option<[u8; 16]> {
    if blob.len() < 12 || !blob.starts_with(b"DUTS") {
        return None;
    }
    let count = u32_le(blob, 4) as usize;
    let root = u32_le(blob, 8) as usize;
    let types = Types::get();
    let class = types.class_named("STUECDamageAreaInstanceData")?;
    let end = root.checked_add(class.size as usize)?;
    let instance = blob.get(root..end)?;
    if u32_le(instance, 0) != class.hash {
        return None;
    }
    if count == 0 {
        // The unindexed inline encoding has a direct offset after the magic
        // and count, and a trailing UUID. It is not a V1 offset table.
        return (inline && root == 12).then_some(*instance.last_chunk::<16>()?);
    }
    let table_end = 8usize.checked_add(count.checked_mul(8)?)?;
    if root < table_end {
        return None;
    }
    for entry in (16..table_end).step_by(8) {
        let other = u32_le(blob, entry) as usize;
        if other < table_end || blob.len().saturating_sub(other) < 8 || (root..end).contains(&other)
        {
            return None;
        }
        // Table order is not physical order. An earlier instance must fit
        // before the root, including its STUv1 prefix and fixed fields.
        let sibling = types.class(u32_le(blob, other));
        if other < root && (sibling?.size as usize).max(8) > root - other {
            return None;
        }
        // A later known class must fit in this DUTS blob, not borrow its
        // final fields from the next component in the shared tail.
        if sibling.is_some_and(|class| class.size as usize > blob.len() - other) {
            return None;
        }
    }
    let mut references = types
        .fields(class.hash)
        .filter(|field| field.type_name == "teUUID" && !field.ty.array);
    let field = references.next()?;
    if references.next().is_some() {
        return None;
    }
    let uuid = instance.get(field.offset as usize..)?.first_chunk::<16>()?;
    Some(*uuid)
}

/// Parse `AREA` box records in retail `0x0A` chunk layout:
/// `[qx, qy, qz, qw, cx, cy, cz, hx, hy, hz]` (40 bytes per box).
fn read_area_obbs(data: &[u8], offset: usize) -> Option<([u8; 16], Vec<[f64; 10]>)> {
    let body = offset + 24;
    let end = offset + u32_le(data, offset + 20) as usize;
    if end < body + 44 || end > data.len() {
        return None;
    }
    let boxes = u16_le(data, body + 12) as usize;
    let other_shapes = (1..5).any(|i| u16_le(data, body + 12 + i * 2) != 0);
    let start = body + u32_le(data, body + 24) as usize;
    if boxes == 0 || other_shapes || start < body + 44 || start + boxes * 40 > end {
        return None;
    }
    let uuid: [u8; 16] = data[offset..offset + 16].try_into().ok()?;
    let obbs = (0..boxes)
        .map(|index| {
            std::array::from_fn(|component| {
                f64::from(f32_le(data, start + index * 40 + component * 4))
            })
        })
        .collect();
    Some((uuid, obbs))
}

/// Extract validated OBB lethal volume JSON entries from a map's `0x0A` (`AREA`)
/// and `0x0B` (`ENTITY`) chunks.
pub(super) fn extract_area_obbs_from_chunks(
    area_data: &[u8],
    entity_data: &[u8],
) -> Vec<JsonValue> {
    let mut areas: HashMap<[u8; 16], Vec<[f64; 10]>> = HashMap::new();
    for record in read_placeables(area_data) {
        if let Some((uuid, boxes)) = read_area_obbs(area_data, record.start) {
            if uuid == [0; 16] {
                continue;
            }
            areas.insert(uuid, boxes);
        }
    }
    if areas.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for (blob, inline) in damage_area_components(entity_data) {
        let Some(uuid) = damage_area_uuid(blob, inline) else {
            continue;
        };
        let Some(boxes) = areas.get(&uuid) else {
            continue;
        };
        for b in boxes {
            let (qx, qy, qz, qw) = (b[0], b[1], b[2], b[3]);
            let (cx, cy, cz) = (b[4], b[5], b[6]);
            let (hx, hy, hz) = (b[7], b[8], b[9]);
            if !b.iter().all(|v| v.is_finite()) {
                continue;
            }
            let center = [r3(cx), r3(cy), r3(cz)];
            let half_extents = [r3(hx), r3(hy), r3(hz)];
            let rotation = [r3(qx), r3(qy), r3(qz), r3(qw)];
            if half_extents.iter().any(|&v| v <= 0.0) || rotation == [0.0; 4] {
                continue;
            }
            let key = format!("{center:?}|{half_extents:?}|{rotation:?}");
            if seen.insert(key) {
                out.push(json!({
                    "center": center,
                    "half_extents": half_extents,
                    "rotation": rotation,
                }));
            }
        }
    }
    out
}

pub(super) fn read_map_casc_lethal_obbs(install: &Install, map_guid: u64) -> Vec<JsonValue> {
    let idx = map_guid & 0xFFFF_FFFF;
    let area_guid = 0x0DD0_000A_0000_0000 | idx;
    let entity_guid = 0x0DD0_000B_0000_0000 | idx;
    let (Ok(area_bytes), Ok(entity_bytes)) = (
        install.game().read(area_guid),
        install.game().read(entity_guid),
    ) else {
        return Vec::new();
    };
    extract_area_obbs_from_chunks(&area_bytes, &entity_bytes)
}

#[cfg(test)]
mod tests {
    mod bounds;

    use super::*;

    const IMPACT_OVERRIDE_AREA_CLASS: u32 = 0x6E7E_D1C2;

    #[test]
    fn parses_impact_override_area_obb_layout() {
        // Build minimal 0x0A chunk with 1 AREA containing 1 box [qx,qy,qz,qw,cx,cy,cz,hx,hy,hz].
        let uuid: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        let mut area = vec![0u8; 12];
        area[0..4].copy_from_slice(&1u32.to_le_bytes());
        area[8..12].copy_from_slice(&12u32.to_le_bytes());
        let mut rec = vec![0u8; 24 + 44 + 40];
        rec[0..16].copy_from_slice(&uuid);
        rec[16] = 8;
        let rec_len = rec.len() as u32;
        rec[20..24].copy_from_slice(&rec_len.to_le_bytes());
        rec[24 + 12..24 + 14].copy_from_slice(&1u16.to_le_bytes());
        rec[24 + 24..24 + 28].copy_from_slice(&44u32.to_le_bytes());
        let vals: [f32; 10] = [0.0, 0.0, 0.0, 1.0, 62.1, -18.4, -60.0, 53.2, 15.2, 73.0];
        for (i, v) in vals.iter().enumerate() {
            rec[24 + 44 + i * 4..24 + 44 + i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        area.extend_from_slice(&rec);

        // Build minimal 0x0B chunk with 1 ENTITY linking that UUID via comp_kind=5, cls=0x6E7ED1C2.
        let mut ent = vec![0u8; 12];
        ent[0..4].copy_from_slice(&1u32.to_le_bytes());
        ent[8..12].copy_from_slice(&12u32.to_le_bytes());
        let mut erec = vec![0u8; 24 + 112 + 8 + 48];
        erec[16] = 9;
        let erec_len = erec.len() as u32;
        erec[20..24].copy_from_slice(&erec_len.to_le_bytes());
        erec[24 + 64..24 + 68].copy_from_slice(&1u32.to_le_bytes());
        let entry_off = 24 + 112;
        erec[entry_off..entry_off + 4].copy_from_slice(&DAMAGE_AREA_COMPONENT.to_le_bytes());
        erec[entry_off + 4..entry_off + 8].copy_from_slice(&8u32.to_le_bytes());
        let blob = entry_off + 8;
        erec[blob..blob + 4].copy_from_slice(b"DUTS");
        erec[blob + 8..blob + 12].copy_from_slice(&12u32.to_le_bytes());
        let inst = blob + 12;
        erec[inst..inst + 4].copy_from_slice(&IMPACT_OVERRIDE_AREA_CLASS.to_le_bytes());
        erec[inst + 16..inst + 32].copy_from_slice(&uuid);
        ent.extend_from_slice(&erec);

        let obbs = extract_area_obbs_from_chunks(&area, &ent);
        assert_eq!(obbs.len(), 1);
        assert_eq!(obbs[0]["center"], json!([62.1, -18.4, -60.0]));
        assert_eq!(obbs[0]["half_extents"], json!([53.2, 15.2, 73.0]));
        assert_eq!(obbs[0]["rotation"], json!([0.0, 0.0, 0.0, 1.0]));
    }

    #[test]
    #[ignore = "tier:t3b-casc: requires local 104319 Overwatch install in ORPHEUS_GAME_DIR"]
    fn live_104319_extracts_rialto_and_ilios_well_obbs() {
        let dir = std::env::var_os("ORPHEUS_GAME_DIR").expect("set ORPHEUS_GAME_DIR");
        let install = Install::open(std::path::Path::new(&dir), "zhCN").expect("open install");
        for (name, map_guid) in [
            ("Rialto", 0x0800_0000_0000_0871_u64),
            ("IliosWell", 0x0800_0000_0000_073A_u64),
        ] {
            let obbs = read_map_casc_lethal_obbs(&install, map_guid);
            eprintln!("{name}: obbs={}", obbs.len());
            for o in &obbs {
                eprintln!("  {o}");
            }
            assert!(!obbs.is_empty(), "{name} should yield >= 1 CASC OBB");
        }
    }
}
