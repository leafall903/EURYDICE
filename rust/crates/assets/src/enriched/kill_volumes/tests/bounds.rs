use super::*;

const AREA: [u8; 16] = [7; 16];
const OTHER: [u8; 16] = [9; 16];

fn contract() -> JsonValue {
    serde_json::from_str(include_str!(
        "../../../../../../../fixtures/behavior/damage-area-reference-bounds-v1.json"
    ))
    .unwrap()
}

fn word(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn chunk(count: usize, stride: usize) -> Vec<u8> {
    let mut bytes = vec![0; 16 + count * stride];
    word(&mut bytes, 0, count as u32);
    word(&mut bytes, 8, 16);
    bytes
}

fn areas(ids: &[[u8; 16]]) -> Vec<u8> {
    let values: [f32; 10] = serde_json::from_value(contract()["box"].clone()).unwrap();
    let mut bytes = chunk(ids.len(), 108);
    for (record, id) in bytes[16..].chunks_exact_mut(108).zip(ids) {
        record[..16].copy_from_slice(id);
        record[19] = 8;
        word(record, 20, 108);
        word(record, 24 + 12, 1);
        word(record, 24 + 24, 44);
        for (i, value) in values.iter().enumerate() {
            word(record, 68 + i * 4, value.to_bits());
        }
    }
    bytes
}

fn component(uuid: [u8; 16]) -> Vec<u8> {
    let mut blob = vec![0; 64];
    blob[..4].copy_from_slice(b"DUTS");
    word(&mut blob, 4, 1);
    word(&mut blob, 8, 32);
    word(&mut blob, 32, IMPACT_OVERRIDE_AREA_CLASS);
    blob[40..56].copy_from_slice(&uuid);
    word(&mut blob, 56, 100f32.to_bits());
    blob[60] = 1;
    blob
}

fn entities(components: &[(u32, &[u8])]) -> Vec<u8> {
    let mut bytes = chunk(components.len(), 144);
    word(&mut bytes, 4, (components.len() * 144) as u32);
    for (index, &(kind, blob)) in components.iter().enumerate() {
        let record = 16 + index * 144;
        bytes[record + 19] = 9;
        word(&mut bytes, record + 20, 144);
        word(&mut bytes, record + 24 + 64, 1);
        let entry = record + 136;
        let relative = bytes.len() - entry;
        word(&mut bytes, entry, kind);
        word(&mut bytes, entry + 4, relative as u32);
        bytes.extend_from_slice(blob);
    }
    bytes
}

#[test]
fn indexed_area_links_use_the_stu_field_and_deduplicate_shared_boxes() {
    let first = component(AREA);
    let second = component(OTHER);
    let data = entities(&[(5, &first), (5, &second), (5, &first)]);
    let case = contract();
    for ids in [&[AREA][..], &[OTHER][..], &[AREA, OTHER][..]] {
        let output = extract_area_obbs_from_chunks(&areas(ids), &data);
        assert_eq!(JsonValue::Array(output), case["expected"]);
    }
    // Float and flag semantics are separate from UUID ownership.
    let samples: Vec<(f32, u8, u8)> =
        serde_json::from_value(case["profile_samples"].clone()).unwrap();
    for (value, a, b) in samples {
        let mut blob = component(AREA);
        word(&mut blob, 56, value.to_bits());
        blob[60..62].copy_from_slice(&[a, b]);
        assert_eq!(damage_area_uuid(&blob, false), Some(AREA));
    }
}

#[test]
fn unresolved_area_does_not_bind_payload_or_adjacent_uuids() {
    let area = areas(&[AREA]);
    let unrelated = component(OTHER);
    let neighbor = component(AREA);
    let mut shifted = unrelated.clone();
    shifted[48..64].copy_from_slice(&AREA);
    let mut indexed_inline = entities(&[(5, &shifted)]);
    word(&mut indexed_inline, 16 + 20, 144 + 64);
    let mut two_instances = unrelated.clone();
    word(&mut two_instances, 4, 2);
    word(&mut two_instances, 16, 64);
    two_instances.extend_from_slice(&neighbor[32..]);
    for data in [
        entities(&[(5, &shifted)]),
        indexed_inline,
        entities(&[(5, &two_instances)]),
        entities(&[(5, &unrelated), (3, &neighbor)]),
    ] {
        assert!(extract_area_obbs_from_chunks(&area, &data).is_empty());
    }
    let missing = entities(&[(5, &component([0; 16]))]);
    assert!(extract_area_obbs_from_chunks(&areas(&[[0; 16]]), &missing).is_empty());
}

#[test]
fn indexed_area_requires_disjoint_instances_even_in_reverse_storage_order() {
    let case = contract();
    let offsets = &case["reverse_index"];
    let sibling = offsets["sibling_offset"].as_u64().unwrap() as usize;
    let extract = |root: usize| {
        let mut blob = vec![0; root + 32];
        blob[..4].copy_from_slice(b"DUTS");
        word(&mut blob, 4, 2);
        word(&mut blob, 8, root as u32);
        word(&mut blob, 16, sibling as u32);
        blob[sibling..sibling + 32].copy_from_slice(&component(OTHER)[32..]);
        blob[root..].copy_from_slice(&component(AREA)[32..]);
        extract_area_obbs_from_chunks(&areas(&[AREA]), &entities(&[(5, &blob)]))
    };
    for offset in offsets["overlapping_root_offsets"].as_array().unwrap() {
        assert!(
            extract(offset.as_u64().unwrap() as usize).is_empty(),
            "{offset}"
        );
    }
    let adjacent = offsets["adjacent_root_offset"].as_u64().unwrap() as usize;
    assert_eq!(JsonValue::Array(extract(adjacent)), case["expected"]);
}

#[test]
fn shared_area_tail_rejects_mixed_owners_and_truncated_sibling_fields() {
    let case = contract();
    let area = areas(&[AREA]);
    let mut first = component(AREA);
    for (kind, accepted) in [(5, true), (3, false)] {
        let mut data = entities(&[(5, &first), (kind, &[])]);
        let second = 16 + 144 + 136;
        word(&mut data, second + 4, 8);
        let output = extract_area_obbs_from_chunks(&area, &data);
        if accepted {
            assert_eq!(JsonValue::Array(output), case["expected"]);
        } else {
            assert!(output.is_empty());
        }
    }

    word(&mut first, 4, 2);
    word(&mut first, 16, 64);
    first.extend_from_slice(&component(OTHER)[32..]);
    for end in 64..first.len() {
        let data = entities(&[(5, &first[..end]), (3, &component(OTHER))]);
        assert!(
            extract_area_obbs_from_chunks(&area, &data).is_empty(),
            "{end}"
        );
    }
    let data = entities(&[(5, &first), (3, &component(OTHER))]);
    assert_eq!(
        JsonValue::Array(extract_area_obbs_from_chunks(&area, &data)),
        case["expected"]
    );
}

#[test]
fn rounded_degenerate_area_does_not_remove_a_valid_neighbor() {
    let case = contract();
    let tiny = case["rounded_degenerate"].as_f64().unwrap() as f32;
    for field in [3, 7, 8, 9] {
        let mut input = areas(&[AREA, OTHER]);
        word(&mut input, 16 + 68 + field * 4, tiny.to_bits());
        let first = component(AREA);
        assert!(extract_area_obbs_from_chunks(&input, &entities(&[(5, &first)])).is_empty());
        let data = entities(&[(5, &first), (5, &component(OTHER))]);
        assert_eq!(
            JsonValue::Array(extract_area_obbs_from_chunks(&input, &data)),
            case["expected"]
        );
    }
}

#[test]
fn damage_area_rejects_truncated_overlapping_and_out_of_bounds_records() {
    let area = areas(&[AREA]);
    let blob = component(AREA);
    let valid = entities(&[(5, &blob)]);
    for end in 0..valid.len() {
        assert!(
            extract_area_obbs_from_chunks(&area, &valid[..end]).is_empty(),
            "{end}"
        );
    }
    // The following unrelated component must not complete a partial root,
    // even when its offset is the only evidence of the boundary.
    let truncated = entities(&[(5, &blob[..56]), (3, &component(OTHER))]);
    assert!(extract_area_obbs_from_chunks(&area, &truncated).is_empty());
    for (at, value) in [
        // A missing second record must not turn its bytes into a shared tail.
        (0, 2),
        (16 + 24 + 64, 2),
        (16 + 136 + 4, u32::MAX),
        (160 + 4, 0),
        (160 + 4, u32::MAX),
        (160 + 8, u32::MAX),
        (160 + 32, 0),
    ] {
        let mut malformed = valid.clone();
        word(&mut malformed, at, value);
        assert!(
            extract_area_obbs_from_chunks(&area, &malformed).is_empty(),
            "{at}"
        );
    }
    let mut overlap = blob;
    word(&mut overlap, 4, 2);
    word(&mut overlap, 16, 48);
    assert!(extract_area_obbs_from_chunks(&area, &entities(&[(5, &overlap)])).is_empty());
}
