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

#[test]
fn team_index_maps_blue_and_red_only() {
    assert_eq!(team_index("TeamBlue"), Some(0));
    assert_eq!(team_index("TeamRed"), Some(1));
    assert_eq!(team_index("FFA"), None);
    assert_eq!(team_index("Spectator"), None);
}

#[test]
fn packed_date_decodes_rfc3339_and_rejects_invalid_inputs() {
    let pack = |year_off: u64, month: u64, day: u64, hour: u64, min: u64, sec: u64| -> [u8; 8] {
        let v = (year_off << 36)
            | (month << 32)
            | (day << 27)
            | (hour << 22)
            | (min << 16)
            | (sec << 10);
        v.to_le_bytes()
    };

    // Positive: 2017-08-08T18:00:00Z
    let encoded = pack(17, 8, 8, 18, 0, 0);
    assert_eq!(
        packed_date_rfc3339(&encoded).unwrap(),
        "2017-08-08T18:00:00Z"
    );

    // Boundary: empty and all-zero packed dates
    assert_eq!(packed_date_rfc3339(&[]).unwrap(), "2000-01-01T00:00:00Z");
    assert_eq!(
        packed_date_rfc3339(&[0u8; 8]).unwrap(),
        "2000-01-01T00:00:00Z"
    );

    // Negative: wrong length
    assert!(packed_date_rfc3339(&[1, 2, 3]).is_err());

    // Negative: out-of-range month/hour
    assert!(packed_date_rfc3339(&pack(20, 13, 1, 0, 0, 0)).is_err());
    assert!(packed_date_rfc3339(&pack(20, 1, 1, 24, 0, 0)).is_err());

    // Deterministic repeatability
    assert_eq!(
        packed_date_rfc3339(&encoded).unwrap(),
        packed_date_rfc3339(&encoded).unwrap()
    );
}

#[test]
fn ai_level_maps_known_members_and_rejects_unknown() {
    assert_eq!(ai_level("x65913A19"), Some(0));
    assert_eq!(ai_level("x78D9134A"), Some(1));
    assert_eq!(ai_level("x5F5E3636"), Some(2));
    assert_eq!(ai_level("xB54E4F48"), Some(3));
    assert_eq!(ai_level("unknown"), None);
}

#[test]
fn season_card_extracts_defaults_tiers_dates_and_is_deterministic() {
    let pack = |year_off: u64, month: u64, day: u64| -> Value {
        let v = (year_off << 36) | (month << 32) | (day << 27);
        Value::Bytes(v.to_le_bytes().to_vec())
    };
    let make_unlock_container = |guid: u64| Object {
        class: 0x5ABF_8769, // STUUnlocks
        fields: vec![(0xDB80_3F2F, Value::Array(vec![Value::Guid(guid)]))],
        stored: 1,
    };
    let tier_unlock = guid_from_parts(0x0A5, 0x1265);
    let placement_unlock = guid_from_parts(0x0A5, 0x126F);
    let heroic_unlock = guid_from_parts(0x0A5, 0x1270);
    let new_hero = guid_from_parts(0x075, 0x195);
    let card_image = guid_from_parts(0x0C0, 0xB32E);
    let title = guid_from_parts(0x07C, 0xAFF3);
    let desc = guid_from_parts(0x07C, 0xAFF4);

    let record_fields = vec![
        (0x1E4E_5957, Value::Guid(title)),
        (0xB804_C4DB, Value::Guid(desc)),
        (0xF82A_8727, pack(19, 7, 1)),
        (0x275B_6D5C, pack(19, 7, 15)),
        (0x961B_4853, pack(19, 8, 13)),
        (0x9A31_D01C, pack(19, 8, 13)),
        (0x5BB8_DFF3, Value::Array(vec![Value::Instance(0)])),
        (0x5806_6D8F, Value::Instance(1)),
        (0x3C18_94B2, Value::Instance(2)),
        (0xEC70_AD04, Value::Array(vec![Value::Guid(new_hero)])),
        (0x21EB_3E73, Value::Guid(card_image)),
    ];
    let record = Object {
        class: 0x8159_A26D,
        stored: record_fields.len(),
        fields: record_fields,
    };
    let asset = Asset {
        instances: vec![
            Some(Object {
                class: 0xA92F_620A,
                fields: vec![
                    (0xDB80_3F2F, Value::Instance(3)),
                    (0x4BF7_CD58, Value::UInt(1)),
                    (0xD2F1_4FFA, Value::UInt(1499)),
                ],
                stored: 3,
            }),
            Some(make_unlock_container(placement_unlock)),
            Some(make_unlock_container(heroic_unlock)),
            Some(make_unlock_container(tier_unlock)),
        ],
    };

    let first = extract_season_card(&asset, &record).expect("season card");
    let second = extract_season_card(&asset, &record).expect("season card");
    assert_eq!(first, second);
    assert_eq!(first["name"], json!(guid_hex(title)));
    assert_eq!(first["description"], json!(guid_hex(desc)));
    assert_eq!(
        first["dates"],
        json!([
            "2019-07-01T00:00:00Z",
            "2019-07-15T00:00:00Z",
            "2019-08-13T00:00:00Z",
            "2019-08-13T00:00:00Z"
        ])
    );
    assert_eq!(
        first["tiers"],
        json!([{
            "unlocks": [guid_hex(tier_unlock)],
            "low": 1,
            "high": 1499,
        }])
    );
    assert_eq!(first["lists"]["0x50"], json!([guid_hex(placement_unlock)]));
    assert_eq!(first["lists"]["0x68"], json!([guid_hex(heroic_unlock)]));
    assert_eq!(first["lists"]["0x80"], json!([guid_hex(new_hero)]));
    assert!(first["lists"].get("0x98").is_none());
    assert_eq!(first["ids"]["0xB8"], json!(guid_hex(card_image)));
    assert_eq!(first["numbers"]["0x110"], json!(DEFAULT_HEROIC_GAMES));
    assert_eq!(first["numbers"]["0x114"], json!(DEFAULT_PLACEMENT_GAMES));
    assert_eq!(first["flags"]["0x11C"], json!(true));
}
