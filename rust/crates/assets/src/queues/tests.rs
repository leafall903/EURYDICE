use super::*;

fn contract() -> Json {
    serde_json::from_str(include_str!(
        "../../../../../fixtures/behavior/queue-captured-history-v1.json"
    ))
    .expect("synthetic queue history")
}

fn decode_history(case: &Json, history: &Json) -> Result<HashMap<u64, Vec<u64>>> {
    let catalogs: HashMap<u64, u64> =
        serde_json::from_value(case["input"]["catalogs"].clone()).expect("synthetic catalogs");
    let templates = json!({
        "format": 1,
        "server": [
            ["other", 1, {}],
            case["input"]["other_service"],
            [case["input"]["ranked_service"], 36300, {"+0x98": history}]
        ]
    });
    captured_maps(templates.to_string().as_bytes(), |card| {
        catalogs
            .iter()
            .find_map(|(&id, &catalog)| (card == guid_from_parts(0x0C7, id)).then_some(catalog))
    })
}

#[test]
fn queue_input_requires_exactly_one_named_template() {
    let other = Output::json_compact("data/other.json", &json!({}));
    let templates =
        || Output::json_compact(lobby_templates::RETAIL_TEMPLATES, &json!({"format":1}));
    let outputs = [other, templates(), templates()];
    assert!(
        template_bytes(&outputs[..1])
            .unwrap_err()
            .to_string()
            .contains("missing")
    );
    assert_eq!(
        template_bytes(&outputs[..2]).unwrap(),
        outputs[1].bytes.as_slice()
    );
    assert!(
        template_bytes(&outputs)
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );
}

#[test]
fn captured_maps_preserve_order_and_explicit_empty_rotations() {
    let case = contract();
    let rotations = decode_history(&case, &case["input"]["history"]).expect("valid history");
    assert_eq!(json!(rotations), case["expected"]["rotations"]);
    assert!(decode_history(&case, &json!([])).expect("empty").is_empty());
}

#[test]
fn captured_maps_isolate_service_and_asset_types_with_matching_numbers() {
    let case = contract();
    let wrong_card = &case["input"]["same_index_non_card"];
    let history = json!([case["input"]["history"][2], wrong_card]);
    let rotations = decode_history(&case, &history).expect("ignore unrelated asset");
    assert_eq!(
        json!(rotations),
        json!({"42": case["expected"]["rotations"]["42"]})
    );

    let bad_map = &case["input"]["same_index_non_map"];
    let history = json!([case["input"]["history"][0], bad_map]);
    let err = decode_history(&case, &history).expect_err("wrong map type");
    assert!(err.to_string().contains("+0x98[1].+0xD8[1]"), "{err}");
}

#[test]
fn captured_maps_reject_invalid_or_incomplete_templates() {
    let err = captured_maps(b"{", |_| None).expect_err("invalid JSON");
    assert!(err.to_string().contains("decode failed"), "{err}");
    let case = contract();
    let rows = case["input"]["invalid_templates"]
        .as_array()
        .expect("cases");
    for row in rows {
        let err = captured_maps(row[0].to_string().as_bytes(), |_| None)
            .expect_err("invalid ranked table");
        let expected = row[1].as_str().expect("diagnostic");
        assert!(err.to_string().contains(expected), "{err}");
    }
}

#[test]
fn captured_maps_reject_partial_rotations_only_for_bound_cards() {
    let case = contract();
    let location = case["expected"]["invalid_location"].as_str().expect("path");
    for entry in case["input"]["invalid_bound_entries"]
        .as_array()
        .expect("cases")
    {
        let history = json!([case["input"]["history"][0], entry]);
        let err = decode_history(&case, &history).expect_err("invalid bound rotation");
        assert!(err.to_string().contains(location), "{err}");
    }
}
