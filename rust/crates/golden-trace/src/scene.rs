//! Versioned scene snapshot normalization for deterministic test observation.
//!
//! Provenance (CMP-T07 / F-T07):
//! - Adapted concepts from OpenWatch `internal/game/match/missiontape_test.go`
//!   (`tick`, `acknowledge`, `finish`, `nameServerEntities`): capturing stage/perspective
//!   moments, isolating transient entity IDs from logical subjects, and keeping ordered
//!   event histories explicit.
//! - Intentionally NOT ported from OpenWatch: display-name labeling (`player:<name>`,
//!   `body:<name>`, `<def>#<count>`), automatic `acknowledge()` mutation inside observation,
//!   and formatted-text golden files.
//! - Retained from EURYDICE `orpheus-golden-trace`: strict versioned schema validation,
//!   read-only observation (unACKed items preserved verbatim), exact frame matching (no
//!   fuzzy timestamps), generation tracking, and finite IEEE-754 `_bits` enforcement.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde_json::{Map, Value};

pub const SCENE_SCHEMA_NAME: &str = "orpheus.scene.v1";
pub const SCENE_SCHEMA_VERSION: u64 = 1;

const MAX_JSON_DEPTH: usize = 64;
const MAX_SCENE_RECORDS: usize = 65_536;
const MAX_SCENE_EVENTS: usize = 65_536;
const MAX_SCENE_PENDING: usize = 65_536;

const HEADER_FIELDS: &[&str] = &[
    "schema",
    "version",
    "session",
    "frame",
    "stage",
    "perspective",
    "records",
    "events",
    "pending",
];

const EVENT_FIELDS: &[&str] = &["kind", "logical_subject", "generation", "payload"];
const PENDING_FIELDS: &[&str] = &[
    "channel",
    "sequence",
    "kind",
    "logical_subject",
    "generation",
    "payload",
];

/// Error returned when a scene snapshot fails strict validation or parsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SceneError {
    pub reason: String,
}

impl SceneError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for SceneError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for SceneError {}

/// Canonical key for a normalized scene record.
///
/// Replaces display-name binding with exact structural identity so ephemeral
/// transport entity IDs never affect normalized equality.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SceneKey {
    pub session: String,
    pub frame: u64,
    pub stage: String,
    pub perspective: String,
    pub logical_subject: String,
    pub generation: u64,
}

/// Ordered observation event retained verbatim without sorting.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneEvent {
    pub kind: String,
    pub logical_subject: String,
    pub generation: u64,
    pub payload: Value,
}

/// Unacknowledged item retained read-only without auto-ACKing or dropping.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingItem {
    pub channel: String,
    pub sequence: u64,
    pub kind: String,
    pub logical_subject: String,
    pub generation: u64,
    pub payload: Value,
}

/// Single logical entity state record inside a normalized scene snapshot.
///
/// `temp_entity_id` is ephemeral diagnostic metadata and is excluded from
/// normalized comparison and canonical JSON serialization.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneRecord {
    pub key: SceneKey,
    pub temp_entity_id: Option<u64>,
    pub unordered_fields: BTreeMap<String, Value>,
}

/// Normalized versioned scene snapshot (`orpheus.scene.v1`).
#[derive(Clone, Debug, PartialEq)]
pub struct SceneSnapshot {
    pub schema: String,
    pub version: u64,
    pub session: String,
    pub frame: u64,
    pub stage: String,
    pub perspective: String,
    pub records: BTreeMap<SceneKey, SceneRecord>,
    pub events: Vec<SceneEvent>,
    pub pending: Vec<PendingItem>,
}

/// Earliest semantic difference between two normalized scene snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneDifference {
    pub phase: &'static str,
    pub key: Option<SceneKey>,
    pub index: Option<usize>,
    pub field: String,
    pub expected: Option<Value>,
    pub actual: Option<Value>,
}

impl SceneSnapshot {
    /// Parse raw JSON text strictly, rejecting duplicate keys, non-finite values,
    /// unknown schema versions, and missing/invalid required fields.
    pub fn parse_and_normalize(raw: &str) -> Result<Self, SceneError> {
        check_no_duplicate_keys(raw)?;
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| SceneError::new(format!("invalid scene JSON: {err}")))?;
        Self::from_value(value)
    }

    /// Validate and normalize an already-parsed JSON value.
    ///
    /// Prefer [`Self::parse_and_normalize`] when raw JSON text is available so
    /// duplicate object keys are rejected before map construction.
    pub fn from_value(value: Value) -> Result<Self, SceneError> {
        let obj = value
            .as_object()
            .ok_or_else(|| SceneError::new("scene snapshot must be a JSON object"))?;
        require_exact_keys(obj, HEADER_FIELDS, "scene header")?;

        let schema = require_non_empty_string(obj, "schema", "scene header")?;
        let version = require_u64(obj, "version", "scene header")?;
        if schema != SCENE_SCHEMA_NAME || version != SCENE_SCHEMA_VERSION {
            return Err(SceneError::new(format!(
                "unknown scene schema version: {schema} v{version}"
            )));
        }

        let session = require_non_empty_string(obj, "session", "scene header")?;
        let frame = require_u64(obj, "frame", "scene header")?;
        let stage = require_non_empty_string(obj, "stage", "scene header")?;
        let perspective = require_non_empty_string(obj, "perspective", "scene header")?;

        let raw_records = obj["records"]
            .as_array()
            .ok_or_else(|| SceneError::new("scene records must be an array"))?;
        if raw_records.len() > MAX_SCENE_RECORDS {
            return Err(SceneError::new("too many scene records"));
        }
        let mut records = BTreeMap::new();
        for (idx, item) in raw_records.iter().enumerate() {
            let record = parse_record(item, &session, frame, &stage, &perspective, idx)?;
            if records.contains_key(&record.key) {
                return Err(SceneError::new(format!(
                    "duplicate scene record key: ({}, {}, {}, {}, {}, {})",
                    record.key.session,
                    record.key.frame,
                    record.key.stage,
                    record.key.perspective,
                    record.key.logical_subject,
                    record.key.generation
                )));
            }
            records.insert(record.key.clone(), record);
        }

        let raw_events = obj["events"]
            .as_array()
            .ok_or_else(|| SceneError::new("scene events must be an array"))?;
        if raw_events.len() > MAX_SCENE_EVENTS {
            return Err(SceneError::new("too many scene events"));
        }
        let mut events = Vec::with_capacity(raw_events.len());
        for (idx, item) in raw_events.iter().enumerate() {
            events.push(parse_event(item, idx)?);
        }

        let raw_pending = obj["pending"]
            .as_array()
            .ok_or_else(|| SceneError::new("scene pending items must be an array"))?;
        if raw_pending.len() > MAX_SCENE_PENDING {
            return Err(SceneError::new("too many pending items"));
        }
        let mut pending = Vec::with_capacity(raw_pending.len());
        for (idx, item) in raw_pending.iter().enumerate() {
            pending.push(parse_pending(item, idx)?);
        }

        Ok(Self {
            schema,
            version,
            session,
            frame,
            stage,
            perspective,
            records,
            events,
            pending,
        })
    }

    /// Compare two normalized snapshots and return the earliest semantic difference.
    ///
    /// - `records` are compared in sorted [`SceneKey`] order with `temp_entity_id` ignored.
    /// - `unordered_fields` are compared in sorted key order.
    /// - `events` and `pending` are compared strictly in raw order.
    pub fn first_difference(&self, actual: &Self) -> Option<SceneDifference> {
        if let Some(diff) = compare_header(self, actual) {
            return Some(diff);
        }
        if let Some(diff) = compare_records(&self.records, &actual.records) {
            return Some(diff);
        }
        if let Some(diff) = compare_events(&self.events, &actual.events) {
            return Some(diff);
        }
        compare_pending(&self.pending, &actual.pending)
    }

    /// Render the normalized snapshot as canonical JSON with `temp_entity_id` omitted.
    pub fn to_canonical_json(&self) -> Result<String, SceneError> {
        let records: Vec<Value> = self
            .records
            .values()
            .map(|rec| {
                let mut fields = Map::new();
                for (k, v) in &rec.unordered_fields {
                    fields.insert(k.clone(), v.clone());
                }
                let mut obj = Map::new();
                obj.insert("fields".to_owned(), Value::Object(fields));
                obj.insert("generation".to_owned(), Value::from(rec.key.generation));
                obj.insert(
                    "logical_subject".to_owned(),
                    Value::from(rec.key.logical_subject.as_str()),
                );
                Value::Object(obj)
            })
            .collect();

        let events: Vec<Value> = self
            .events
            .iter()
            .map(|ev| {
                let mut obj = Map::new();
                obj.insert("generation".to_owned(), Value::from(ev.generation));
                obj.insert("kind".to_owned(), Value::from(ev.kind.as_str()));
                obj.insert(
                    "logical_subject".to_owned(),
                    Value::from(ev.logical_subject.as_str()),
                );
                obj.insert("payload".to_owned(), ev.payload.clone());
                Value::Object(obj)
            })
            .collect();

        let pending: Vec<Value> = self
            .pending
            .iter()
            .map(|item| {
                let mut obj = Map::new();
                obj.insert("channel".to_owned(), Value::from(item.channel.as_str()));
                obj.insert("generation".to_owned(), Value::from(item.generation));
                obj.insert("kind".to_owned(), Value::from(item.kind.as_str()));
                obj.insert(
                    "logical_subject".to_owned(),
                    Value::from(item.logical_subject.as_str()),
                );
                obj.insert("payload".to_owned(), item.payload.clone());
                obj.insert("sequence".to_owned(), Value::from(item.sequence));
                Value::Object(obj)
            })
            .collect();

        let mut root = Map::new();
        root.insert("events".to_owned(), Value::Array(events));
        root.insert("frame".to_owned(), Value::from(self.frame));
        root.insert("pending".to_owned(), Value::Array(pending));
        root.insert(
            "perspective".to_owned(),
            Value::from(self.perspective.as_str()),
        );
        root.insert("records".to_owned(), Value::Array(records));
        root.insert("schema".to_owned(), Value::from(self.schema.as_str()));
        root.insert("session".to_owned(), Value::from(self.session.as_str()));
        root.insert("stage".to_owned(), Value::from(self.stage.as_str()));
        root.insert("version".to_owned(), Value::from(self.version));

        serde_json::to_string(&Value::Object(root))
            .map_err(|err| SceneError::new(format!("failed to serialize scene JSON: {err}")))
    }
}

/// Validate frame order and monotonic entity generation across consecutive snapshots.
///
/// Destroy-and-recreate of the same `logical_subject` must bump `generation`;
/// reusing a lower generation in a later frame is rejected.
pub fn validate_generation_transition(
    previous: &SceneSnapshot,
    next: &SceneSnapshot,
) -> Result<(), SceneError> {
    if previous.session != next.session {
        return Err(SceneError::new(
            "cannot compare generations across sessions",
        ));
    }
    if next.frame < previous.frame {
        return Err(SceneError::new("scene frame regressed"));
    }
    let mut max_prev: BTreeMap<&str, u64> = BTreeMap::new();
    for key in previous.records.keys() {
        let entry = max_prev.entry(key.logical_subject.as_str()).or_insert(0);
        if key.generation > *entry {
            *entry = key.generation;
        }
    }
    for key in next.records.keys() {
        if let Some(&prev_gen) = max_prev.get(key.logical_subject.as_str()) {
            if key.generation < prev_gen {
                return Err(SceneError::new(format!(
                    "entity generation regressed for {}: {} < {}",
                    key.logical_subject, key.generation, prev_gen
                )));
            }
        }
    }
    Ok(())
}

fn compare_header(expected: &SceneSnapshot, actual: &SceneSnapshot) -> Option<SceneDifference> {
    let checks: [(&str, Value, Value); 6] = [
        (
            "schema",
            Value::from(expected.schema.as_str()),
            Value::from(actual.schema.as_str()),
        ),
        (
            "version",
            Value::from(expected.version),
            Value::from(actual.version),
        ),
        (
            "session",
            Value::from(expected.session.as_str()),
            Value::from(actual.session.as_str()),
        ),
        (
            "frame",
            Value::from(expected.frame),
            Value::from(actual.frame),
        ),
        (
            "stage",
            Value::from(expected.stage.as_str()),
            Value::from(actual.stage.as_str()),
        ),
        (
            "perspective",
            Value::from(expected.perspective.as_str()),
            Value::from(actual.perspective.as_str()),
        ),
    ];
    for (field, exp, act) in checks {
        if exp != act {
            return Some(SceneDifference {
                phase: "header",
                key: None,
                index: None,
                field: field.to_owned(),
                expected: Some(exp),
                actual: Some(act),
            });
        }
    }
    None
}

fn compare_records(
    expected: &BTreeMap<SceneKey, SceneRecord>,
    actual: &BTreeMap<SceneKey, SceneRecord>,
) -> Option<SceneDifference> {
    let all_keys: BTreeSet<&SceneKey> = expected.keys().chain(actual.keys()).collect();
    for key in all_keys {
        match (expected.get(key), actual.get(key)) {
            (Some(_), None) => {
                return Some(SceneDifference {
                    phase: "records",
                    key: Some(key.clone()),
                    index: None,
                    field: "record".to_owned(),
                    expected: Some(Value::Bool(true)),
                    actual: None,
                });
            }
            (None, Some(_)) => {
                return Some(SceneDifference {
                    phase: "records",
                    key: Some(key.clone()),
                    index: None,
                    field: "record".to_owned(),
                    expected: None,
                    actual: Some(Value::Bool(true)),
                });
            }
            (Some(exp_rec), Some(act_rec)) => {
                let field_names: BTreeSet<&String> = exp_rec
                    .unordered_fields
                    .keys()
                    .chain(act_rec.unordered_fields.keys())
                    .collect();
                for name in field_names {
                    let exp_val = exp_rec.unordered_fields.get(name);
                    let act_val = act_rec.unordered_fields.get(name);
                    if exp_val != act_val {
                        return Some(SceneDifference {
                            phase: "records",
                            key: Some(key.clone()),
                            index: None,
                            field: name.clone(),
                            expected: exp_val.cloned(),
                            actual: act_val.cloned(),
                        });
                    }
                }
            }
            (None, None) => {}
        }
    }
    None
}

fn compare_events(expected: &[SceneEvent], actual: &[SceneEvent]) -> Option<SceneDifference> {
    for idx in 0..expected.len().max(actual.len()) {
        match (expected.get(idx), actual.get(idx)) {
            (Some(e), None) => {
                return Some(SceneDifference {
                    phase: "events",
                    key: None,
                    index: Some(idx),
                    field: "event".to_owned(),
                    expected: Some(event_summary(e)),
                    actual: None,
                });
            }
            (None, Some(a)) => {
                return Some(SceneDifference {
                    phase: "events",
                    key: None,
                    index: Some(idx),
                    field: "event".to_owned(),
                    expected: None,
                    actual: Some(event_summary(a)),
                });
            }
            (Some(e), Some(a)) => {
                if e.kind != a.kind {
                    return Some(event_diff(
                        idx,
                        "kind",
                        Value::from(e.kind.as_str()),
                        Value::from(a.kind.as_str()),
                    ));
                }
                if e.logical_subject != a.logical_subject {
                    return Some(event_diff(
                        idx,
                        "logical_subject",
                        Value::from(e.logical_subject.as_str()),
                        Value::from(a.logical_subject.as_str()),
                    ));
                }
                if e.generation != a.generation {
                    return Some(event_diff(
                        idx,
                        "generation",
                        Value::from(e.generation),
                        Value::from(a.generation),
                    ));
                }
                if e.payload != a.payload {
                    return Some(event_diff(
                        idx,
                        "payload",
                        e.payload.clone(),
                        a.payload.clone(),
                    ));
                }
            }
            (None, None) => {}
        }
    }
    None
}

fn compare_pending(expected: &[PendingItem], actual: &[PendingItem]) -> Option<SceneDifference> {
    for idx in 0..expected.len().max(actual.len()) {
        match (expected.get(idx), actual.get(idx)) {
            (Some(e), None) => {
                return Some(SceneDifference {
                    phase: "pending",
                    key: None,
                    index: Some(idx),
                    field: "item".to_owned(),
                    expected: Some(pending_summary(e)),
                    actual: None,
                });
            }
            (None, Some(a)) => {
                return Some(SceneDifference {
                    phase: "pending",
                    key: None,
                    index: Some(idx),
                    field: "item".to_owned(),
                    expected: None,
                    actual: Some(pending_summary(a)),
                });
            }
            (Some(e), Some(a)) => {
                let checks: [(&str, Value, Value); 6] = [
                    (
                        "channel",
                        Value::from(e.channel.as_str()),
                        Value::from(a.channel.as_str()),
                    ),
                    ("sequence", Value::from(e.sequence), Value::from(a.sequence)),
                    (
                        "kind",
                        Value::from(e.kind.as_str()),
                        Value::from(a.kind.as_str()),
                    ),
                    (
                        "logical_subject",
                        Value::from(e.logical_subject.as_str()),
                        Value::from(a.logical_subject.as_str()),
                    ),
                    (
                        "generation",
                        Value::from(e.generation),
                        Value::from(a.generation),
                    ),
                    ("payload", e.payload.clone(), a.payload.clone()),
                ];
                for (field, exp, act) in checks {
                    if exp != act {
                        return Some(SceneDifference {
                            phase: "pending",
                            key: None,
                            index: Some(idx),
                            field: field.to_owned(),
                            expected: Some(exp),
                            actual: Some(act),
                        });
                    }
                }
            }
            (None, None) => {}
        }
    }
    None
}

fn event_diff(index: usize, field: &str, expected: Value, actual: Value) -> SceneDifference {
    SceneDifference {
        phase: "events",
        key: None,
        index: Some(index),
        field: field.to_owned(),
        expected: Some(expected),
        actual: Some(actual),
    }
}

fn event_summary(ev: &SceneEvent) -> Value {
    let mut obj = Map::new();
    obj.insert("generation".to_owned(), Value::from(ev.generation));
    obj.insert("kind".to_owned(), Value::from(ev.kind.as_str()));
    obj.insert(
        "logical_subject".to_owned(),
        Value::from(ev.logical_subject.as_str()),
    );
    obj.insert("payload".to_owned(), ev.payload.clone());
    Value::Object(obj)
}

fn pending_summary(item: &PendingItem) -> Value {
    let mut obj = Map::new();
    obj.insert("channel".to_owned(), Value::from(item.channel.as_str()));
    obj.insert("generation".to_owned(), Value::from(item.generation));
    obj.insert("kind".to_owned(), Value::from(item.kind.as_str()));
    obj.insert(
        "logical_subject".to_owned(),
        Value::from(item.logical_subject.as_str()),
    );
    obj.insert("payload".to_owned(), item.payload.clone());
    obj.insert("sequence".to_owned(), Value::from(item.sequence));
    Value::Object(obj)
}

fn parse_record(
    value: &Value,
    header_session: &str,
    header_frame: u64,
    header_stage: &str,
    header_perspective: &str,
    index: usize,
) -> Result<SceneRecord, SceneError> {
    let obj = value
        .as_object()
        .ok_or_else(|| SceneError::new(format!("record[{index}] must be an object")))?;
    let context = format!("record[{index}]");
    for key in obj.keys() {
        if !matches!(
            key.as_str(),
            "session"
                | "frame"
                | "stage"
                | "perspective"
                | "logical_subject"
                | "generation"
                | "temp_entity_id"
                | "fields"
        ) {
            return Err(SceneError::new(format!(
                "unexpected field {key} in {context}"
            )));
        }
    }

    if let Some(session) = obj.get("session") {
        let s = session
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SceneError::new(format!("invalid session in {context}")))?;
        if s != header_session {
            return Err(SceneError::new(format!(
                "session mismatch in {context}: {s} != {header_session}"
            )));
        }
    }
    if let Some(frame) = obj.get("frame") {
        let f = frame
            .as_u64()
            .ok_or_else(|| SceneError::new(format!("invalid frame in {context}")))?;
        if f != header_frame {
            return Err(SceneError::new(format!(
                "frame mismatch in {context}: {f} != {header_frame}"
            )));
        }
    }
    if let Some(stage) = obj.get("stage") {
        let s = stage
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SceneError::new(format!("invalid stage in {context}")))?;
        if s != header_stage {
            return Err(SceneError::new(format!(
                "stage mismatch in {context}: {s} != {header_stage}"
            )));
        }
    }
    if let Some(perspective) = obj.get("perspective") {
        let p = perspective
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| SceneError::new(format!("invalid perspective in {context}")))?;
        if p != header_perspective {
            return Err(SceneError::new(format!(
                "perspective mismatch in {context}: {p} != {header_perspective}"
            )));
        }
    }

    let logical_subject = require_non_empty_string(obj, "logical_subject", &context)?;
    let generation = require_positive_u64(obj, "generation", &context)?;
    let temp_entity_id = match obj.get("temp_entity_id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| SceneError::new(format!("invalid temp_entity_id in {context}")))?,
        ),
    };

    let raw_fields = obj
        .get("fields")
        .and_then(Value::as_object)
        .ok_or_else(|| SceneError::new(format!("missing or invalid fields object in {context}")))?;
    let mut unordered_fields = BTreeMap::new();
    for (k, v) in raw_fields {
        let mut normalized = v.clone();
        let field_ctx = format!("{context}.fields.{k}");
        if k.ends_with("_bits") {
            validate_finite_bits_field(&normalized, &field_ctx)?;
        } else {
            validate_finite_value(&normalized, &field_ctx)?;
        }
        normalized.sort_all_objects();
        unordered_fields.insert(k.clone(), normalized);
    }

    Ok(SceneRecord {
        key: SceneKey {
            session: header_session.to_owned(),
            frame: header_frame,
            stage: header_stage.to_owned(),
            perspective: header_perspective.to_owned(),
            logical_subject,
            generation,
        },
        temp_entity_id,
        unordered_fields,
    })
}

fn parse_event(value: &Value, index: usize) -> Result<SceneEvent, SceneError> {
    let context = format!("event[{index}]");
    let obj = value
        .as_object()
        .ok_or_else(|| SceneError::new(format!("{context} must be an object")))?;
    require_exact_keys(obj, EVENT_FIELDS, &context)?;
    let kind = require_non_empty_string(obj, "kind", &context)?;
    let logical_subject = require_non_empty_string(obj, "logical_subject", &context)?;
    let generation = require_positive_u64(obj, "generation", &context)?;
    let mut payload = obj["payload"].clone();
    validate_finite_value(&payload, &format!("{context}.payload"))?;
    payload.sort_all_objects();
    Ok(SceneEvent {
        kind,
        logical_subject,
        generation,
        payload,
    })
}

fn parse_pending(value: &Value, index: usize) -> Result<PendingItem, SceneError> {
    let context = format!("pending[{index}]");
    let obj = value
        .as_object()
        .ok_or_else(|| SceneError::new(format!("{context} must be an object")))?;
    require_exact_keys(obj, PENDING_FIELDS, &context)?;
    let channel = require_non_empty_string(obj, "channel", &context)?;
    let sequence = require_u64(obj, "sequence", &context)?;
    let kind = require_non_empty_string(obj, "kind", &context)?;
    let logical_subject = require_non_empty_string(obj, "logical_subject", &context)?;
    let generation = require_positive_u64(obj, "generation", &context)?;
    let mut payload = obj["payload"].clone();
    validate_finite_value(&payload, &format!("{context}.payload"))?;
    payload.sort_all_objects();
    Ok(PendingItem {
        channel,
        sequence,
        kind,
        logical_subject,
        generation,
        payload,
    })
}

fn require_exact_keys(
    obj: &Map<String, Value>,
    expected: &[&str],
    context: &str,
) -> Result<(), SceneError> {
    if obj.len() != expected.len() || !expected.iter().all(|k| obj.contains_key(*k)) {
        return Err(SceneError::new(format!(
            "unexpected or missing fields in {context}"
        )));
    }
    Ok(())
}

fn require_non_empty_string(
    obj: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<String, SceneError> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| SceneError::new(format!("missing or invalid {key} in {context}")))
}

fn require_u64(obj: &Map<String, Value>, key: &str, context: &str) -> Result<u64, SceneError> {
    obj.get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| SceneError::new(format!("missing or invalid {key} in {context}")))
}

fn require_positive_u64(
    obj: &Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<u64, SceneError> {
    let val = require_u64(obj, key, context)?;
    if val == 0 {
        return Err(SceneError::new(format!("{key} must be >= 1 in {context}")));
    }
    Ok(val)
}

fn validate_finite_value(value: &Value, context: &str) -> Result<(), SceneError> {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64() {
                if !f.is_finite() {
                    return Err(SceneError::new(format!("non-finite number in {context}")));
                }
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                validate_finite_value(item, &format!("{context}[{idx}]"))?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (k, v) in map {
                let child_ctx = format!("{context}.{k}");
                if k.ends_with("_bits") {
                    validate_finite_bits_field(v, &child_ctx)?;
                } else {
                    validate_finite_value(v, &child_ctx)?;
                }
            }
            Ok(())
        }
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
    }
}

fn validate_finite_bits_field(value: &Value, context: &str) -> Result<(), SceneError> {
    match value {
        Value::String(s) => {
            if !is_finite_hex_bits(s) {
                return Err(SceneError::new(format!(
                    "non-finite IEEE-754 bits in {context}"
                )));
            }
            Ok(())
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let s = item.as_str().ok_or_else(|| {
                    SceneError::new(format!("invalid IEEE-754 bits entry in {context}[{idx}]"))
                })?;
                if !is_finite_hex_bits(s) {
                    return Err(SceneError::new(format!(
                        "non-finite IEEE-754 bits in {context}[{idx}]"
                    )));
                }
            }
            Ok(())
        }
        _ => Err(SceneError::new(format!(
            "invalid IEEE-754 bits value in {context}"
        ))),
    }
}

fn is_finite_hex_bits(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && u64::from_str_radix(s, 16)
            .ok()
            .is_some_and(|bits| f64::from_bits(bits).is_finite())
}

/// Reject duplicate object keys in raw JSON text (including escaped equivalents).
fn check_no_duplicate_keys(raw: &str) -> Result<(), SceneError> {
    let mut scanner = JsonKeyScanner {
        bytes: raw.as_bytes(),
        pos: 0,
    };
    scanner.skip_ws();
    scanner.scan_value(0)?;
    scanner.skip_ws();
    if scanner.pos != scanner.bytes.len() {
        return Err(SceneError::new("trailing data in scene JSON"));
    }
    Ok(())
}

struct JsonKeyScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonKeyScanner<'a> {
    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn scan_value(&mut self, depth: usize) -> Result<(), SceneError> {
        if depth > MAX_JSON_DEPTH {
            return Err(SceneError::new("scene JSON nesting depth exceeded"));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.scan_object(depth + 1),
            Some(b'[') => self.scan_array(depth + 1),
            Some(b'"') => {
                let _key = self.scan_string()?;
                Ok(())
            }
            Some(_) => self.scan_primitive(),
            None => Err(SceneError::new("unexpected end of scene JSON")),
        }
    }

    fn scan_object(&mut self, depth: usize) -> Result<(), SceneError> {
        self.pos += 1; // '{'
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        let mut seen = BTreeSet::new();
        loop {
            self.skip_ws();
            let key = self.scan_string()?;
            if !seen.insert(key.clone()) {
                return Err(SceneError::new(format!("duplicate JSON object key: {key}")));
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(SceneError::new("expected ':' after JSON object key"));
            }
            self.pos += 1;
            self.scan_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(SceneError::new("expected ',' or '}' in JSON object")),
            }
        }
    }

    fn scan_array(&mut self, depth: usize) -> Result<(), SceneError> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.scan_value(depth)?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(SceneError::new("expected ',' or ']' in JSON array")),
            }
        }
    }

    fn scan_string(&mut self) -> Result<String, SceneError> {
        if self.peek() != Some(b'"') {
            return Err(SceneError::new("expected JSON string"));
        }
        let start = self.pos;
        self.pos += 1;
        let mut escaped = false;
        while let Some(&b) = self.bytes.get(self.pos) {
            self.pos += 1;
            if escaped {
                escaped = false;
                continue;
            }
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| SceneError::new("invalid UTF-8 in JSON string"))?;
                return serde_json::from_str::<String>(slice)
                    .map_err(|err| SceneError::new(format!("invalid JSON string: {err}")));
            }
        }
        Err(SceneError::new("unterminated JSON string"))
    }

    fn scan_primitive(&mut self) -> Result<(), SceneError> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return Err(SceneError::new("invalid token in scene JSON"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE_JSON: &str =
        include_str!("../../../../fixtures/behavior/scene-observation-v1.json");

    fn parse_fixture() -> Value {
        serde_json::from_str(FIXTURE_JSON).unwrap()
    }

    #[test]
    fn swapping_temp_ids_and_unordered_insertion_order_still_matches() {
        let fixture = parse_fixture();
        let reference = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["reference"]).unwrap(),
        )
        .unwrap();
        let candidate = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["reordered_temp_ids"]).unwrap(),
        )
        .unwrap();

        assert_eq!(reference.first_difference(&candidate), None);
        assert_eq!(
            reference.to_canonical_json().unwrap(),
            candidate.to_canonical_json().unwrap()
        );
    }

    #[test]
    fn destroy_and_recreate_bumps_generation_and_surfaces_diff() {
        let fixture = parse_fixture();
        let reference = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["reference"]).unwrap(),
        )
        .unwrap();
        let recreated = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["recreated_generation"]).unwrap(),
        )
        .unwrap();

        assert!(validate_generation_transition(&reference, &recreated).is_ok());
        // Reverse transition (reusing older generation on a later or equal frame) must fail.
        let mut stale = reference.clone();
        stale.frame = recreated.frame;
        assert!(validate_generation_transition(&recreated, &stale).is_err());

        let diff = reference.first_difference(&recreated).unwrap();
        assert_eq!(diff.phase, "records");
        assert_eq!(diff.key.unwrap().generation, 1);
    }

    #[test]
    fn swapped_events_missed_revocation_and_changed_perspective_surface_first_diff() {
        let fixture = parse_fixture();
        let reference = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["reference"]).unwrap(),
        )
        .unwrap();

        let swapped = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["swapped_events"]).unwrap(),
        )
        .unwrap();
        let diff = reference.first_difference(&swapped).unwrap();
        assert_eq!(diff.phase, "events");
        assert_eq!(diff.index, Some(0));

        let missed = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["missed_revocation"]).unwrap(),
        )
        .unwrap();
        let diff = reference.first_difference(&missed).unwrap();
        assert_eq!(diff.phase, "events");
        assert_eq!(diff.index, Some(1));
        assert!(diff.expected.is_some());
        assert!(diff.actual.is_none());

        let perspective = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["changed_perspective"]).unwrap(),
        )
        .unwrap();
        let diff = reference.first_difference(&perspective).unwrap();
        assert_eq!(diff.phase, "header");
        assert_eq!(diff.field, "perspective");
    }

    #[test]
    fn pending_unacked_items_are_preserved_in_order() {
        let fixture = parse_fixture();
        let reference = SceneSnapshot::parse_and_normalize(
            &serde_json::to_string(&fixture["input"]["reference"]).unwrap(),
        )
        .unwrap();
        assert_eq!(reference.pending.len(), 2);
        assert_eq!(reference.pending[0].sequence, 10);
        assert_eq!(reference.pending[1].sequence, 11);

        let mut reordered_pending = reference.clone();
        reordered_pending.pending.reverse();
        let diff = reference.first_difference(&reordered_pending).unwrap();
        assert_eq!(diff.phase, "pending");
        assert_eq!(diff.index, Some(0));
    }

    #[test]
    fn rejects_duplicate_keys_including_escaped_unicode_keys() {
        let dup_raw = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [],
            "records": [],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(dup_raw).unwrap_err();
        assert!(err.reason.contains("duplicate JSON object key"), "{err}");

        let dup_escaped = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [{
                "logical_subject": "actor/0",
                "generation": 1,
                "fields": {"a": 1, "\u0061": 2}
            }],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(dup_escaped).unwrap_err();
        assert!(err.reason.contains("duplicate JSON object key"), "{err}");
    }

    #[test]
    fn rejects_non_finite_values_and_unknown_versions() {
        let non_finite_bits = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [{
                "logical_subject": "actor/0",
                "generation": 1,
                "fields": {"health_bits": "7ff8000000000001"}
            }],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(non_finite_bits).unwrap_err();
        assert!(err.reason.contains("non-finite"), "{err}");

        let non_finite_num = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [{
                "logical_subject": "actor/0",
                "generation": 1,
                "fields": {"x": 1e400}
            }],
            "events": [],
            "pending": []
        }"#;
        assert!(SceneSnapshot::parse_and_normalize(non_finite_num).is_err());

        let unknown_version = r#"{
            "schema": "orpheus.scene.v99",
            "version": 99,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(unknown_version).unwrap_err();
        assert!(err.reason.contains("unknown scene schema version"), "{err}");
    }

    #[test]
    fn rejects_duplicate_logical_record_keys_and_zero_generation() {
        let dup_record = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [
                {"logical_subject": "actor/0", "generation": 1, "temp_entity_id": 10, "fields": {"alive": true}},
                {"logical_subject": "actor/0", "generation": 1, "temp_entity_id": 11, "fields": {"alive": true}}
            ],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(dup_record).unwrap_err();
        assert!(err.reason.contains("duplicate scene record key"), "{err}");

        let zero_gen = r#"{
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "s1",
            "frame": 1,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [
                {"logical_subject": "actor/0", "generation": 0, "fields": {"alive": true}}
            ],
            "events": [],
            "pending": []
        }"#;
        let err = SceneSnapshot::parse_and_normalize(zero_gen).unwrap_err();
        assert!(err.reason.contains("generation must be >= 1"), "{err}");
    }

    #[test]
    fn fixture_invalid_cases_are_all_rejected() {
        let fixture = parse_fixture();
        let cases = fixture["input"]["invalid_cases"].as_array().unwrap();
        assert!(cases.len() >= 3);
        for case in cases {
            let raw = case.as_str().unwrap();
            assert!(
                SceneSnapshot::parse_and_normalize(raw).is_err(),
                "expected invalid case to be rejected: {raw}"
            );
        }
    }
}
