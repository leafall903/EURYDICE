//! Read-only scene first-diff reporting and reviewed, rollback-capable baseline updates.
//!
//! Provenance (CMP-T08 / F-T08):
//! - Adapted concepts from OpenWatch `internal/testutil/golden.go` (`CheckGolden`,
//!   `firstDifference`) and `internal/game/match/missiontape_test.go` (`check`):
//!   reporting the first mismatch concisely and supporting explicit baseline refreshes.
//! - Intentionally NOT ported from OpenWatch: silent environment-variable overwrites
//!   (`OPENWATCH_UPDATE_GOLDEN=1`), plain line-by-line diffing without semantic coordinates,
//!   and unconditional `os.WriteFile` replacement without digest, seed, or backup guards.
//! - Retained from EURYDICE `orpheus-golden-trace`: full footer-checksum validation before
//!   exposing any difference (so tail corruption invalidates earlier mismatches), strict
//!   versioned scene parsing from `scene.rs`, and atomic temp-file writes.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::scene::{SceneDifference, SceneError, SceneSnapshot};

pub const SCENE_BASELINE_SCHEMA: &str = "orpheus.scene-baseline.v1";
const SHA256_HEX_LEN: usize = 64;

/// Error returned by scene baseline validation, comparison, approval, or replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineError {
    pub reason: String,
}

impl BaselineError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl fmt::Display for BaselineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for BaselineError {}

impl From<SceneError> for BaselineError {
    fn from(err: SceneError) -> Self {
        Self::new(err.reason)
    }
}

/// Structured read-only first difference between two normalized scene snapshots.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneFirstDiff {
    pub match_id: String,
    pub frame: u64,
    pub stage: String,
    pub viewpoint: String,
    pub subject: Option<String>,
    pub generation: Option<u64>,
    pub field: String,
    pub phase: &'static str,
    pub index: Option<usize>,
    pub expected: Option<Value>,
    pub actual: Option<Value>,
}

impl SceneFirstDiff {
    /// Convert the first difference into a structured JSON object for reports.
    pub fn to_json(&self) -> Value {
        json!({
            "match": self.match_id,
            "frame": self.frame,
            "stage": self.stage,
            "viewpoint": self.viewpoint,
            "subject": self.subject,
            "generation": self.generation,
            "field": self.field,
            "phase": self.phase,
            "index": self.index,
            "expected": {
                "present": self.expected.is_some(),
                "value": self.expected,
            },
            "actual": {
                "present": self.actual.is_some(),
                "value": self.actual,
            },
        })
    }
}

impl fmt::Display for SceneFirstDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "match={} frame={} stage={} viewpoint={} subject={} generation={} field={}",
            self.match_id,
            self.frame,
            self.stage,
            self.viewpoint,
            self.subject.as_deref().unwrap_or("-"),
            self.generation
                .map(|g| g.to_string())
                .unwrap_or_else(|| "-".to_owned()),
            self.field,
        )
    }
}

/// Outcome of a read-only scene baseline comparison.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum SceneCompareReport {
    Match {
        scene_id: String,
        seed: u64,
        baseline_digest: String,
        candidate_digest: String,
    },
    Mismatch {
        scene_id: String,
        seed: u64,
        baseline_digest: String,
        candidate_digest: String,
        first_diff: SceneFirstDiff,
    },
    SeedMismatch {
        scene_id: String,
        expected_seed: u64,
        actual_seed: u64,
    },
    SceneIdMismatch {
        expected_scene_id: String,
        actual_scene_id: String,
    },
}

/// Validated scene baseline envelope protected by a trailing SHA-256 footer.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneBaseline {
    pub scene_id: String,
    pub seed: u64,
    pub snapshot: SceneSnapshot,
    pub digest: String,
}

impl SceneBaseline {
    /// Parse and strictly validate a baseline envelope including its trailing checksum footer.
    ///
    /// Any truncation, missing newline, trailing garbage after the footer, or checksum
    /// mismatch is rejected before inspecting scene fields.
    pub fn parse_and_validate(raw: &[u8]) -> Result<Self, BaselineError> {
        if raw.is_empty() {
            return Err(BaselineError::new("baseline payload is empty"));
        }
        let text = std::str::from_utf8(raw)
            .map_err(|_| BaselineError::new("baseline payload is not valid UTF-8"))?;
        let Some(without_final_nl) = text.strip_suffix('\n') else {
            return Err(BaselineError::new(
                "tail corruption: baseline must end with a newline",
            ));
        };
        let Some(split_pos) = without_final_nl.find('\n') else {
            return Err(BaselineError::new(
                "tail corruption: baseline is missing checksum footer line",
            ));
        };
        let body_line = &without_final_nl[..split_pos];
        let rest = &without_final_nl[split_pos + 1..];
        if rest.contains('\n') {
            return Err(BaselineError::new(
                "tail corruption: unexpected trailing data after checksum footer",
            ));
        }

        let body_with_nl = format!("{body_line}\n");
        let footer: Value = serde_json::from_str(rest)
            .map_err(|err| BaselineError::new(format!("tail corruption: invalid footer: {err}")))?;
        let footer_obj = footer
            .as_object()
            .ok_or_else(|| BaselineError::new("tail corruption: footer must be an object"))?;
        if footer_obj.len() != 2
            || footer_obj.get("footer").and_then(Value::as_str) != Some(SCENE_BASELINE_SCHEMA)
        {
            return Err(BaselineError::new(
                "tail corruption: unexpected footer schema or fields",
            ));
        }
        let expected_sha = footer_obj
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|s| is_sha256_hex(s))
            .ok_or_else(|| BaselineError::new("tail corruption: invalid footer sha256"))?;
        let actual_sha = sha256_hex(body_with_nl.as_bytes());
        if actual_sha != expected_sha {
            return Err(BaselineError::new(format!(
                "tail corruption: footer checksum mismatch ({actual_sha} != {expected_sha})"
            )));
        }

        let envelope: Value = serde_json::from_str(body_line)
            .map_err(|err| BaselineError::new(format!("invalid baseline JSON: {err}")))?;
        let obj = envelope
            .as_object()
            .ok_or_else(|| BaselineError::new("baseline body must be a JSON object"))?;
        if obj.len() != 4
            || !obj.contains_key("schema")
            || !obj.contains_key("scene_id")
            || !obj.contains_key("seed")
            || !obj.contains_key("snapshot")
        {
            return Err(BaselineError::new(
                "unexpected or missing fields in baseline envelope",
            ));
        }
        if obj.get("schema").and_then(Value::as_str) != Some(SCENE_BASELINE_SCHEMA) {
            return Err(BaselineError::new("unknown scene baseline schema"));
        }
        let scene_id = require_non_empty_str(obj, "scene_id", "baseline")?;
        let seed = obj
            .get("seed")
            .and_then(Value::as_u64)
            .ok_or_else(|| BaselineError::new("missing or invalid seed in baseline"))?;
        let snapshot = SceneSnapshot::from_value(obj["snapshot"].clone())?;

        Ok(Self {
            scene_id,
            seed,
            snapshot,
            digest: sha256_hex(raw),
        })
    }

    /// Encode a scene baseline envelope with its canonical snapshot and trailing SHA-256 footer.
    pub fn encode(
        scene_id: &str,
        seed: u64,
        snapshot: &SceneSnapshot,
    ) -> Result<Vec<u8>, BaselineError> {
        if scene_id.trim().is_empty() {
            return Err(BaselineError::new("scene_id must be non-empty"));
        }
        let canonical = snapshot.to_canonical_json()?;
        let snapshot_val: Value = serde_json::from_str(&canonical).map_err(|err| {
            BaselineError::new(format!("failed to parse canonical snapshot: {err}"))
        })?;
        let body = json!({
            "schema": SCENE_BASELINE_SCHEMA,
            "scene_id": scene_id,
            "seed": seed,
            "snapshot": snapshot_val,
        });
        let mut body_line = serde_json::to_vec(&body)
            .map_err(|err| BaselineError::new(format!("failed to encode baseline body: {err}")))?;
        body_line.push(b'\n');
        let body_sha = sha256_hex(&body_line);
        let footer = json!({
            "footer": SCENE_BASELINE_SCHEMA,
            "sha256": body_sha,
        });
        let mut footer_line = serde_json::to_vec(&footer).map_err(|err| {
            BaselineError::new(format!("failed to encode baseline footer: {err}"))
        })?;
        footer_line.push(b'\n');
        body_line.extend_from_slice(&footer_line);
        Ok(body_line)
    }

    /// Returns true if the snapshot carries no records, no events, and no pending items.
    pub fn is_empty_observation(&self) -> bool {
        self.snapshot.records.is_empty()
            && self.snapshot.events.is_empty()
            && self.snapshot.pending.is_empty()
    }
}

/// Review metadata required to approve an explicit scene baseline replacement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineApproval {
    pub source: String,
    pub parent_digest: String,
    pub reason: String,
    pub affected_scenes: Vec<String>,
}

impl BaselineApproval {
    /// Validate all required approval metadata fields.
    pub fn validate(&self) -> Result<(), BaselineError> {
        if self.source.trim().is_empty() {
            return Err(BaselineError::new("approval source must be non-empty"));
        }
        if !is_sha256_hex(&self.parent_digest) {
            return Err(BaselineError::new(
                "approval parent_digest must be a 64-character lowercase SHA-256 hex digest",
            ));
        }
        if self.reason.trim().is_empty() {
            return Err(BaselineError::new("approval reason must be non-empty"));
        }
        if self.affected_scenes.is_empty() {
            return Err(BaselineError::new(
                "approval affected_scenes must list at least one scene",
            ));
        }
        let mut seen = BTreeSet::new();
        for scene in &self.affected_scenes {
            if scene.trim().is_empty() {
                return Err(BaselineError::new(
                    "approval affected_scenes must not contain empty entries",
                ));
            }
            if !seen.insert(scene.as_str()) {
                return Err(BaselineError::new(format!(
                    "approval affected_scenes contains duplicate scene: {scene}"
                )));
            }
        }
        Ok(())
    }

    /// Parse approval metadata from strict JSON.
    pub fn from_json(raw: &str) -> Result<Self, BaselineError> {
        let value: Value = serde_json::from_str(raw)
            .map_err(|err| BaselineError::new(format!("invalid approval JSON: {err}")))?;
        let obj = value
            .as_object()
            .ok_or_else(|| BaselineError::new("approval metadata must be a JSON object"))?;
        if obj.len() != 4
            || !obj.contains_key("source")
            || !obj.contains_key("parent_digest")
            || !obj.contains_key("reason")
            || !obj.contains_key("affected_scenes")
        {
            return Err(BaselineError::new(
                "unexpected or missing fields in approval metadata",
            ));
        }
        let source = require_non_empty_str(obj, "source", "approval")?;
        let parent_digest = require_non_empty_str(obj, "parent_digest", "approval")?;
        let reason = require_non_empty_str(obj, "reason", "approval")?;
        let raw_scenes = obj
            .get("affected_scenes")
            .and_then(Value::as_array)
            .ok_or_else(|| BaselineError::new("affected_scenes must be an array"))?;
        let mut affected_scenes = Vec::with_capacity(raw_scenes.len());
        for entry in raw_scenes {
            let scene = entry
                .as_str()
                .ok_or_else(|| BaselineError::new("affected_scenes entries must be strings"))?;
            affected_scenes.push(scene.to_owned());
        }
        let approval = Self {
            source,
            parent_digest,
            reason,
            affected_scenes,
        };
        approval.validate()?;
        Ok(approval)
    }

    /// Serialize approval metadata into a JSON value.
    pub fn to_json(&self) -> Value {
        json!({
            "source": self.source,
            "parent_digest": self.parent_digest,
            "reason": self.reason,
            "affected_scenes": self.affected_scenes,
        })
    }
}

/// Receipt produced by an approved baseline replacement, enabling exact rollback.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineReplacementReceipt {
    pub scene_id: String,
    pub previous_digest: String,
    pub new_digest: String,
    pub backup_path: PathBuf,
    pub approval: BaselineApproval,
    pub first_diff_summary: Option<String>,
}

/// Compute the structured read-only first difference between two validated snapshots.
pub fn first_scene_difference(
    expected: &SceneSnapshot,
    actual: &SceneSnapshot,
) -> Option<SceneFirstDiff> {
    let diff = expected.first_difference(actual)?;
    Some(enrich_difference(expected, actual, diff))
}

/// Validate both baseline envelopes (including trailing checksums) before exposing
/// any difference. Never writes to disk.
pub fn compare_scene_baselines(
    baseline_bytes: &[u8],
    candidate_bytes: &[u8],
) -> Result<SceneCompareReport, BaselineError> {
    let baseline = SceneBaseline::parse_and_validate(baseline_bytes)?;
    let candidate = SceneBaseline::parse_and_validate(candidate_bytes)?;

    if baseline.scene_id != candidate.scene_id {
        return Ok(SceneCompareReport::SceneIdMismatch {
            expected_scene_id: baseline.scene_id,
            actual_scene_id: candidate.scene_id,
        });
    }
    if baseline.seed != candidate.seed {
        return Ok(SceneCompareReport::SeedMismatch {
            scene_id: baseline.scene_id,
            expected_seed: baseline.seed,
            actual_seed: candidate.seed,
        });
    }
    match first_scene_difference(&baseline.snapshot, &candidate.snapshot) {
        None => Ok(SceneCompareReport::Match {
            scene_id: baseline.scene_id,
            seed: baseline.seed,
            baseline_digest: baseline.digest,
            candidate_digest: candidate.digest,
        }),
        Some(first_diff) => Ok(SceneCompareReport::Mismatch {
            scene_id: baseline.scene_id,
            seed: baseline.seed,
            baseline_digest: baseline.digest,
            candidate_digest: candidate.digest,
            first_diff,
        }),
    }
}

/// Atomically replace an existing baseline file after verifying approval metadata,
/// parent digest freshness, seed equality, footer integrity, and non-empty content.
///
/// Writes a verified rollback backup copy to `backup_path` before swapping `target_path`.
pub fn replace_baseline_with_review(
    target_path: &Path,
    backup_path: &Path,
    candidate_bytes: &[u8],
    approval: &BaselineApproval,
) -> Result<BaselineReplacementReceipt, BaselineError> {
    approval.validate()?;
    if candidate_bytes.is_empty() {
        return Err(BaselineError::new(
            "refusing empty overwrite of baseline file",
        ));
    }

    let current_bytes = fs::read(target_path)
        .map_err(|err| BaselineError::new(format!("cannot read current baseline: {err}")))?;
    let current = SceneBaseline::parse_and_validate(&current_bytes)?;
    if current.digest != approval.parent_digest {
        return Err(BaselineError::new(format!(
            "stale parent digest: approval expects {}, current baseline is {}",
            approval.parent_digest, current.digest
        )));
    }
    if !approval
        .affected_scenes
        .iter()
        .any(|scene| scene == &current.scene_id)
    {
        return Err(BaselineError::new(format!(
            "scene {} is not listed in approval affected_scenes",
            current.scene_id
        )));
    }

    let candidate = SceneBaseline::parse_and_validate(candidate_bytes)?;
    if candidate.is_empty_observation() {
        return Err(BaselineError::new(
            "refusing empty scene observation overwrite",
        ));
    }
    if candidate.scene_id != current.scene_id {
        return Err(BaselineError::new(format!(
            "scene_id mismatch: baseline is {}, candidate is {}",
            current.scene_id, candidate.scene_id
        )));
    }
    if candidate.seed != current.seed {
        return Err(BaselineError::new(format!(
            "seed mismatch: baseline seed is {}, candidate seed is {}",
            current.seed, candidate.seed
        )));
    }

    let first_diff_summary =
        first_scene_difference(&current.snapshot, &candidate.snapshot).map(|diff| diff.to_string());

    atomic_write(backup_path, &current_bytes)?;
    atomic_write(target_path, candidate_bytes)?;

    Ok(BaselineReplacementReceipt {
        scene_id: current.scene_id,
        previous_digest: current.digest,
        new_digest: candidate.digest,
        backup_path: backup_path.to_path_buf(),
        approval: approval.clone(),
        first_diff_summary,
    })
}

/// Roll back a baseline file to the exact previous contents captured in `receipt`.
///
/// Refuses to overwrite if the current file has diverged from `receipt.new_digest`
/// or if the backup file digest no longer matches `receipt.previous_digest`.
pub fn rollback_baseline(
    target_path: &Path,
    receipt: &BaselineReplacementReceipt,
) -> Result<(), BaselineError> {
    let current_bytes = fs::read(target_path)
        .map_err(|err| BaselineError::new(format!("cannot read current baseline: {err}")))?;
    let current_digest = sha256_hex(&current_bytes);
    if current_digest != receipt.new_digest {
        return Err(BaselineError::new(format!(
            "refusing rollback: current baseline digest {current_digest} != expected {}",
            receipt.new_digest
        )));
    }

    let backup_bytes = fs::read(&receipt.backup_path)
        .map_err(|err| BaselineError::new(format!("cannot read rollback backup: {err}")))?;
    let backup_digest = sha256_hex(&backup_bytes);
    if backup_digest != receipt.previous_digest {
        return Err(BaselineError::new(format!(
            "refusing rollback: backup digest {backup_digest} != expected {}",
            receipt.previous_digest
        )));
    }

    atomic_write(target_path, &backup_bytes)
}

fn enrich_difference(
    expected: &SceneSnapshot,
    actual: &SceneSnapshot,
    diff: SceneDifference,
) -> SceneFirstDiff {
    let (match_id, frame, stage, viewpoint, subject, generation) = match diff.phase {
        "records" => {
            if let Some(key) = &diff.key {
                (
                    key.session.clone(),
                    key.frame,
                    key.stage.clone(),
                    key.perspective.clone(),
                    Some(key.logical_subject.clone()),
                    Some(key.generation),
                )
            } else {
                (
                    expected.session.clone(),
                    expected.frame,
                    expected.stage.clone(),
                    expected.perspective.clone(),
                    None,
                    None,
                )
            }
        }
        "events" => {
            let ev = diff
                .index
                .and_then(|idx| expected.events.get(idx).or_else(|| actual.events.get(idx)));
            (
                expected.session.clone(),
                expected.frame,
                expected.stage.clone(),
                expected.perspective.clone(),
                ev.map(|item| item.logical_subject.clone()),
                ev.map(|item| item.generation),
            )
        }
        "pending" => {
            let item = diff.index.and_then(|idx| {
                expected
                    .pending
                    .get(idx)
                    .or_else(|| actual.pending.get(idx))
            });
            (
                expected.session.clone(),
                expected.frame,
                expected.stage.clone(),
                expected.perspective.clone(),
                item.map(|entry| entry.logical_subject.clone()),
                item.map(|entry| entry.generation),
            )
        }
        _ => (
            expected.session.clone(),
            expected.frame,
            expected.stage.clone(),
            expected.perspective.clone(),
            None,
            None,
        ),
    };

    SceneFirstDiff {
        match_id,
        frame,
        stage,
        viewpoint,
        subject,
        generation,
        field: diff.field,
        phase: diff.phase,
        index: diff.index,
        expected: diff.expected,
        actual: diff.actual,
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), BaselineError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|err| BaselineError::new(format!("cannot create temporary file: {err}")))?;
    temp.write_all(bytes)
        .map_err(|err| BaselineError::new(format!("cannot write temporary file: {err}")))?;
    temp.flush()
        .map_err(|err| BaselineError::new(format!("cannot flush temporary file: {err}")))?;
    temp.persist(path)
        .map_err(|err| BaselineError::new(format!("cannot persist file: {}", err.error)))?;
    Ok(())
}

fn require_non_empty_str(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    context: &str,
) -> Result<String, BaselineError> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| BaselineError::new(format!("missing or invalid {key} in {context}")))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == SHA256_HEX_LEN
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot(health: i64, frame: u64, generation: u64) -> SceneSnapshot {
        let raw = json!({
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "match-alpha",
            "frame": frame,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [{
                "logical_subject": "actor/0",
                "generation": generation,
                "temp_entity_id": 42,
                "fields": {
                    "alive": true,
                    "health": health
                }
            }],
            "events": [{
                "kind": "damage",
                "logical_subject": "actor/0",
                "generation": generation,
                "payload": {"amount": 25}
            }],
            "pending": []
        });
        SceneSnapshot::from_value(raw).unwrap()
    }

    fn encoded_baseline(scene_id: &str, seed: u64, snapshot: &SceneSnapshot) -> Vec<u8> {
        SceneBaseline::encode(scene_id, seed, snapshot).unwrap()
    }

    fn approval_for(parent_digest: &str, scene_id: &str) -> BaselineApproval {
        BaselineApproval {
            source: "pr-158-review".to_owned(),
            parent_digest: parent_digest.to_owned(),
            reason: "verified intended balance update".to_owned(),
            affected_scenes: vec![scene_id.to_owned()],
        }
    }

    #[test]
    fn first_diff_reports_full_structured_coordinates_read_only() {
        let base_snap = sample_snapshot(200, 12, 2);
        let cand_snap = sample_snapshot(175, 12, 2);
        let base_bytes = encoded_baseline("range-scene", 77, &base_snap);
        let cand_bytes = encoded_baseline("range-scene", 77, &cand_snap);

        let report = compare_scene_baselines(&base_bytes, &cand_bytes).unwrap();
        match report {
            SceneCompareReport::Mismatch { first_diff, .. } => {
                assert_eq!(first_diff.match_id, "match-alpha");
                assert_eq!(first_diff.frame, 12);
                assert_eq!(first_diff.stage, "active");
                assert_eq!(first_diff.viewpoint, "viewer-0");
                assert_eq!(first_diff.subject.as_deref(), Some("actor/0"));
                assert_eq!(first_diff.generation, Some(2));
                assert_eq!(first_diff.field, "health");
                let report_json = first_diff.to_json();
                assert_eq!(report_json["match"], "match-alpha");
                assert_eq!(report_json["subject"], "actor/0");
                assert_eq!(report_json["generation"], 2);
            }
            other => panic!("expected mismatch, got {other:?}"),
        }
    }

    #[test]
    fn matching_baselines_and_seed_mismatch_are_distinguished() {
        let snap = sample_snapshot(200, 12, 1);
        let base = encoded_baseline("scene-a", 10, &snap);
        let same = encoded_baseline("scene-a", 10, &snap);
        let diff_seed = encoded_baseline("scene-a", 11, &snap);

        assert!(matches!(
            compare_scene_baselines(&base, &same).unwrap(),
            SceneCompareReport::Match { .. }
        ));
        assert!(matches!(
            compare_scene_baselines(&base, &diff_seed).unwrap(),
            SceneCompareReport::SeedMismatch {
                expected_seed: 10,
                actual_seed: 11,
                ..
            }
        ));
    }

    #[test]
    fn tail_corruption_invalidates_earlier_difference() {
        let base = encoded_baseline("scene-a", 10, &sample_snapshot(200, 12, 1));
        let mut corrupted = encoded_baseline("scene-a", 10, &sample_snapshot(100, 12, 1));
        corrupted.extend_from_slice(b"junk\n");

        let err = compare_scene_baselines(&base, &corrupted).unwrap_err();
        assert!(err.reason.contains("tail corruption"), "{err}");

        let truncated = &corrupted[..corrupted.len() - 10];
        assert!(compare_scene_baselines(&base, truncated).is_err());
    }

    #[test]
    fn approval_metadata_round_trips_and_rejects_missing_or_duplicate_fields() {
        let digest = sha256_hex(b"parent");
        let approval = approval_for(&digest, "scene-a");
        let raw = serde_json::to_string(&approval.to_json()).unwrap();
        assert_eq!(BaselineApproval::from_json(&raw).unwrap(), approval);

        let mut bad_source = approval.clone();
        bad_source.source = "   ".to_owned();
        assert!(bad_source.validate().is_err());

        let mut bad_digest = approval.clone();
        bad_digest.parent_digest = "not-a-digest".to_owned();
        assert!(bad_digest.validate().is_err());

        let mut dup_scene = approval;
        dup_scene.affected_scenes.push("scene-a".to_owned());
        assert!(dup_scene.validate().is_err());
    }

    #[test]
    fn replace_and_rollback_restore_exact_previous_baseline() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("scene.baseline");
        let backup = dir.path().join("scene.baseline.bak");

        let old_bytes = encoded_baseline("scene-a", 55, &sample_snapshot(200, 10, 1));
        let new_bytes = encoded_baseline("scene-a", 55, &sample_snapshot(250, 10, 1));
        fs::write(&target, &old_bytes).unwrap();

        let approval = approval_for(&sha256_hex(&old_bytes), "scene-a");
        let receipt =
            replace_baseline_with_review(&target, &backup, &new_bytes, &approval).unwrap();
        assert_eq!(fs::read(&target).unwrap(), new_bytes);
        assert_eq!(fs::read(&backup).unwrap(), old_bytes);
        assert!(receipt.first_diff_summary.is_some());

        rollback_baseline(&target, &receipt).unwrap();
        assert_eq!(fs::read(&target).unwrap(), old_bytes);
    }

    #[test]
    fn replace_rejects_stale_digest_mismatched_seed_tail_corruption_and_empty_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("scene.baseline");
        let backup = dir.path().join("scene.baseline.bak");

        let old_bytes = encoded_baseline("scene-a", 55, &sample_snapshot(200, 10, 1));
        let new_bytes = encoded_baseline("scene-a", 55, &sample_snapshot(250, 10, 1));
        fs::write(&target, &old_bytes).unwrap();
        let valid_approval = approval_for(&sha256_hex(&old_bytes), "scene-a");

        // Stale parent digest
        let stale = approval_for(&sha256_hex(b"other"), "scene-a");
        assert!(replace_baseline_with_review(&target, &backup, &new_bytes, &stale).is_err());

        // Scene not listed in affected_scenes
        let wrong_scope = approval_for(&sha256_hex(&old_bytes), "other-scene");
        assert!(replace_baseline_with_review(&target, &backup, &new_bytes, &wrong_scope).is_err());

        // Mismatched seed
        let bad_seed = encoded_baseline("scene-a", 99, &sample_snapshot(250, 10, 1));
        assert!(
            replace_baseline_with_review(&target, &backup, &bad_seed, &valid_approval).is_err()
        );

        // Tail corruption
        let mut corrupt = new_bytes.clone();
        corrupt.extend_from_slice(b"trailing\n");
        assert!(replace_baseline_with_review(&target, &backup, &corrupt, &valid_approval).is_err());

        // Empty raw overwrite
        assert!(replace_baseline_with_review(&target, &backup, b"", &valid_approval).is_err());

        // Empty observation overwrite
        let empty_snap = SceneSnapshot::from_value(json!({
            "schema": "orpheus.scene.v1",
            "version": 1,
            "session": "match-alpha",
            "frame": 10,
            "stage": "active",
            "perspective": "viewer-0",
            "records": [],
            "events": [],
            "pending": []
        }))
        .unwrap();
        let empty_bytes = encoded_baseline("scene-a", 55, &empty_snap);
        assert!(
            replace_baseline_with_review(&target, &backup, &empty_bytes, &valid_approval).is_err()
        );

        // Original baseline must remain untouched after every rejected update.
        assert_eq!(fs::read(&target).unwrap(), old_bytes);
        assert!(!backup.exists());
    }
}
