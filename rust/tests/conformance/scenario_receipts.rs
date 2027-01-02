//! Reusable manifest and completion-receipt validation for reviewed synthetic
//! conformance scenarios.
//!
//! Design provenance:
//! - Contrasts with OpenWatch (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`):
//!   - `internal/testutil/golden.go` (`CheckGolden`) compares exact bytes against
//!     `testdata/<name>` and rewrites only when `OPENWATCH_UPDATE_GOLDEN=1`.
//!   - `internal/game/match/recordingreplay_test.go` (`TestARecordingReplays`)
//!     replays a single private recording selected via `OW_REPLAY_RECORDING`,
//!     skipping silently when unset or seedless.
//! - EURYDICE enforces fail-closed gate semantics: reviewed synthetic scenarios
//!   must all appear in the manifest, run without skips/ignores/filters, and
//!   emit matching completion receipts. Baseline changes require linked review
//!   metadata and a before/after summary rather than an env-var toggle alone.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// One reviewed scenario declared in a gate manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioManifestEntry {
    pub id: String,
    pub fixture_path: String,
    pub reviewed: bool,
    pub ignored: bool,
    pub synthetic: bool,
}

/// Complete manifest of reviewed scenarios expected to run in a quality gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioManifest {
    pub entries: Vec<ScenarioManifestEntry>,
    pub filter_applied: Option<String>,
}

/// Outcome recorded by a scenario runner in its completion receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScenarioReceiptStatus {
    Passed,
    Failed { reason: String },
    Ignored,
}

/// Completion receipt emitted after executing one scenario.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScenarioReceipt {
    pub id: String,
    pub fixture_path: String,
    pub status: ScenarioReceiptStatus,
    pub run_id: String,
}

/// Metadata required before updating a committed baseline or golden artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineChangeRecord {
    pub scenario_id: String,
    pub review_ref: String,
    pub before_summary: String,
    pub after_summary: String,
    pub synthetic: bool,
}

/// Structured failure returned by manifest, receipt, and baseline validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidationError {
    EmptyManifest,
    FilteredRun {
        filter: String,
    },
    EmptyScenarioId,
    EmptyFixturePath {
        scenario_id: String,
    },
    DuplicateManifestEntry {
        scenario_id: String,
    },
    UnreviewedManifestEntry {
        scenario_id: String,
    },
    NonSyntheticScenario {
        scenario_id: String,
    },
    IgnoredManifestEntry {
        scenario_id: String,
    },
    DuplicateReceipt {
        scenario_id: String,
    },
    MissingReceipt {
        scenario_id: String,
    },
    UnexpectedReceipt {
        scenario_id: String,
    },
    FixtureMismatch {
        scenario_id: String,
        expected: String,
        actual: String,
    },
    EmptyRunId {
        scenario_id: String,
    },
    ReceiptIgnored {
        scenario_id: String,
    },
    ReceiptFailed {
        scenario_id: String,
        reason: String,
    },
    MissingReviewMetadata {
        scenario_id: String,
    },
    MissingBeforeSummary {
        scenario_id: String,
    },
    MissingAfterSummary {
        scenario_id: String,
    },
    NonSyntheticBaseline {
        scenario_id: String,
    },
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyManifest => write!(f, "scenario manifest is empty"),
            Self::FilteredRun { filter } => {
                write!(f, "filtered scenario runs are forbidden in gates: {filter}")
            }
            Self::EmptyScenarioId => write!(f, "scenario id must not be empty"),
            Self::EmptyFixturePath { scenario_id } => {
                write!(f, "scenario `{scenario_id}` has an empty fixture path")
            }
            Self::DuplicateManifestEntry { scenario_id } => {
                write!(f, "duplicate manifest entry for scenario `{scenario_id}`")
            }
            Self::UnreviewedManifestEntry { scenario_id } => {
                write!(f, "manifest scenario `{scenario_id}` is not reviewed")
            }
            Self::NonSyntheticScenario { scenario_id } => {
                write!(
                    f,
                    "scenario `{scenario_id}` is not synthetic; private records are forbidden in CI"
                )
            }
            Self::IgnoredManifestEntry { scenario_id } => {
                write!(f, "manifest scenario `{scenario_id}` is marked ignored")
            }
            Self::DuplicateReceipt { scenario_id } => {
                write!(
                    f,
                    "duplicate completion receipt for scenario `{scenario_id}`"
                )
            }
            Self::MissingReceipt { scenario_id } => {
                write!(f, "missing completion receipt for scenario `{scenario_id}`")
            }
            Self::UnexpectedReceipt { scenario_id } => {
                write!(
                    f,
                    "unexpected receipt for scenario `{scenario_id}` not declared in manifest"
                )
            }
            Self::FixtureMismatch {
                scenario_id,
                expected,
                actual,
            } => write!(
                f,
                "fixture mismatch for scenario `{scenario_id}`: expected `{expected}`, got `{actual}`"
            ),
            Self::EmptyRunId { scenario_id } => {
                write!(
                    f,
                    "receipt for scenario `{scenario_id}` has an empty run id"
                )
            }
            Self::ReceiptIgnored { scenario_id } => {
                write!(f, "receipt for scenario `{scenario_id}` was ignored")
            }
            Self::ReceiptFailed {
                scenario_id,
                reason,
            } => write!(f, "receipt for scenario `{scenario_id}` failed: {reason}"),
            Self::MissingReviewMetadata { scenario_id } => {
                write!(
                    f,
                    "baseline change for `{scenario_id}` is missing linked review metadata"
                )
            }
            Self::MissingBeforeSummary { scenario_id } => {
                write!(
                    f,
                    "baseline change for `{scenario_id}` is missing before summary"
                )
            }
            Self::MissingAfterSummary { scenario_id } => {
                write!(
                    f,
                    "baseline change for `{scenario_id}` is missing after summary"
                )
            }
            Self::NonSyntheticBaseline { scenario_id } => {
                write!(
                    f,
                    "baseline change for `{scenario_id}` must reference a synthetic scenario"
                )
            }
        }
    }
}

impl std::error::Error for ValidationError {}

/// Validates that a reviewed synthetic scenario manifest is complete, unfiltered,
/// free of duplicates or ignores, and matched 1-to-1 by passing completion receipts.
pub fn validate_manifest_and_receipts(
    manifest: &ScenarioManifest,
    receipts: &[ScenarioReceipt],
) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();

    if manifest.entries.is_empty() {
        errors.push(ValidationError::EmptyManifest);
    }

    if let Some(filter) = manifest.filter_applied.as_deref() {
        let trimmed = filter.trim();
        if !trimmed.is_empty() {
            errors.push(ValidationError::FilteredRun {
                filter: trimmed.to_owned(),
            });
        }
    }

    let mut expected_entries: BTreeMap<&str, &ScenarioManifestEntry> = BTreeMap::new();
    for entry in &manifest.entries {
        let id = entry.id.trim();
        if id.is_empty() {
            errors.push(ValidationError::EmptyScenarioId);
            continue;
        }
        if entry.fixture_path.trim().is_empty() {
            errors.push(ValidationError::EmptyFixturePath {
                scenario_id: id.to_owned(),
            });
        }
        if expected_entries.contains_key(id) {
            errors.push(ValidationError::DuplicateManifestEntry {
                scenario_id: id.to_owned(),
            });
            continue;
        }
        if !entry.reviewed {
            errors.push(ValidationError::UnreviewedManifestEntry {
                scenario_id: id.to_owned(),
            });
        }
        if !entry.synthetic {
            errors.push(ValidationError::NonSyntheticScenario {
                scenario_id: id.to_owned(),
            });
        }
        if entry.ignored {
            errors.push(ValidationError::IgnoredManifestEntry {
                scenario_id: id.to_owned(),
            });
        }
        expected_entries.insert(id, entry);
    }

    let mut seen_receipts: BTreeSet<&str> = BTreeSet::new();
    for receipt in receipts {
        let id = receipt.id.trim();
        if id.is_empty() {
            errors.push(ValidationError::EmptyScenarioId);
            continue;
        }
        if !seen_receipts.insert(id) {
            errors.push(ValidationError::DuplicateReceipt {
                scenario_id: id.to_owned(),
            });
            continue;
        }
        let Some(entry) = expected_entries.get(id) else {
            errors.push(ValidationError::UnexpectedReceipt {
                scenario_id: id.to_owned(),
            });
            continue;
        };
        if receipt.fixture_path.trim() != entry.fixture_path.trim() {
            errors.push(ValidationError::FixtureMismatch {
                scenario_id: id.to_owned(),
                expected: entry.fixture_path.trim().to_owned(),
                actual: receipt.fixture_path.trim().to_owned(),
            });
        }
        if receipt.run_id.trim().is_empty() {
            errors.push(ValidationError::EmptyRunId {
                scenario_id: id.to_owned(),
            });
        }
        match &receipt.status {
            ScenarioReceiptStatus::Passed => {}
            ScenarioReceiptStatus::Ignored => {
                errors.push(ValidationError::ReceiptIgnored {
                    scenario_id: id.to_owned(),
                });
            }
            ScenarioReceiptStatus::Failed { reason } => {
                errors.push(ValidationError::ReceiptFailed {
                    scenario_id: id.to_owned(),
                    reason: reason.clone(),
                });
            }
        }
    }

    for id in expected_entries.keys() {
        if !seen_receipts.contains(id) {
            errors.push(ValidationError::MissingReceipt {
                scenario_id: (*id).to_owned(),
            });
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Validates that a baseline or golden update carries linked review metadata,
/// before/after summaries, and targets a synthetic scenario.
pub fn validate_baseline_change(change: &BaselineChangeRecord) -> Result<(), Vec<ValidationError>> {
    let mut errors = Vec::new();
    let id = change.scenario_id.trim();
    if id.is_empty() {
        errors.push(ValidationError::EmptyScenarioId);
    }
    if !change.synthetic {
        errors.push(ValidationError::NonSyntheticBaseline {
            scenario_id: id.to_owned(),
        });
    }
    if change.review_ref.trim().is_empty() {
        errors.push(ValidationError::MissingReviewMetadata {
            scenario_id: id.to_owned(),
        });
    }
    if change.before_summary.trim().is_empty() {
        errors.push(ValidationError::MissingBeforeSummary {
            scenario_id: id.to_owned(),
        });
    }
    if change.after_summary.trim().is_empty() {
        errors.push(ValidationError::MissingAfterSummary {
            scenario_id: id.to_owned(),
        });
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entry(id: &str, fixture_path: &str) -> ScenarioManifestEntry {
        ScenarioManifestEntry {
            id: id.to_owned(),
            fixture_path: fixture_path.to_owned(),
            reviewed: true,
            ignored: false,
            synthetic: true,
        }
    }

    fn sample_receipt(id: &str, fixture_path: &str) -> ScenarioReceipt {
        ScenarioReceipt {
            id: id.to_owned(),
            fixture_path: fixture_path.to_owned(),
            status: ScenarioReceiptStatus::Passed,
            run_id: "run-0001".to_owned(),
        }
    }

    fn sample_manifest() -> ScenarioManifest {
        ScenarioManifest {
            entries: vec![
                sample_entry("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
                sample_entry("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
            ],
            filter_applied: None,
        }
    }

    #[test]
    fn reviewed_synthetic_scenarios_pass_with_matching_receipts() {
        let manifest = sample_manifest();
        let receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
        ];
        assert_eq!(validate_manifest_and_receipts(&manifest, &receipts), Ok(()));
    }

    #[test]
    fn validator_rejects_empty_manifest() {
        let manifest = ScenarioManifest {
            entries: Vec::new(),
            filter_applied: None,
        };
        let err =
            validate_manifest_and_receipts(&manifest, &[]).expect_err("empty manifest must fail");
        assert!(err.contains(&ValidationError::EmptyManifest));
    }

    #[test]
    fn validator_rejects_filtered_run() {
        let mut manifest = sample_manifest();
        manifest.filter_applied = Some("--only syn_barrier_block".to_owned());
        let receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
        ];
        let err = validate_manifest_and_receipts(&manifest, &receipts)
            .expect_err("filtered run must fail");
        assert!(err.contains(&ValidationError::FilteredRun {
            filter: "--only syn_barrier_block".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_omitted_or_missing_receipt() {
        let manifest = sample_manifest();
        let receipts = vec![sample_receipt(
            "syn_barrier_block",
            "fixtures/behavior/barrier_block.json",
        )];
        let err = validate_manifest_and_receipts(&manifest, &receipts)
            .expect_err("missing receipt must fail");
        assert!(err.contains(&ValidationError::MissingReceipt {
            scenario_id: "syn_dot_cleanse".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_ignored_manifest_entry_and_ignored_receipt() {
        let mut manifest = sample_manifest();
        manifest.entries[0].ignored = true;
        let mut receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
        ];
        receipts[1].status = ScenarioReceiptStatus::Ignored;
        let err = validate_manifest_and_receipts(&manifest, &receipts)
            .expect_err("ignored entries/receipts must fail");
        assert!(err.contains(&ValidationError::IgnoredManifestEntry {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::ReceiptIgnored {
            scenario_id: "syn_dot_cleanse".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_duplicate_manifest_and_duplicate_receipt() {
        let mut manifest = sample_manifest();
        manifest.entries.push(sample_entry(
            "syn_barrier_block",
            "fixtures/behavior/barrier_block.json",
        ));
        let receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
        ];
        let err =
            validate_manifest_and_receipts(&manifest, &receipts).expect_err("duplicates must fail");
        assert!(err.contains(&ValidationError::DuplicateManifestEntry {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::DuplicateReceipt {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_unexpected_receipt_and_fixture_mismatch() {
        let manifest = sample_manifest();
        let receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/other.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
            sample_receipt("syn_unlisted", "fixtures/behavior/unlisted.json"),
        ];
        let err = validate_manifest_and_receipts(&manifest, &receipts)
            .expect_err("unexpected receipt or fixture mismatch must fail");
        assert!(err.contains(&ValidationError::FixtureMismatch {
            scenario_id: "syn_barrier_block".to_owned(),
            expected: "fixtures/behavior/barrier_block.json".to_owned(),
            actual: "fixtures/behavior/other.json".to_owned(),
        }));
        assert!(err.contains(&ValidationError::UnexpectedReceipt {
            scenario_id: "syn_unlisted".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_failed_receipt_and_empty_run_id() {
        let manifest = sample_manifest();
        let mut r0 = sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json");
        r0.status = ScenarioReceiptStatus::Failed {
            reason: "damage mismatch".to_owned(),
        };
        let mut r1 = sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json");
        r1.run_id.clear();
        let err = validate_manifest_and_receipts(&manifest, &[r0, r1])
            .expect_err("failed receipt and empty run id must fail");
        assert!(err.contains(&ValidationError::ReceiptFailed {
            scenario_id: "syn_barrier_block".to_owned(),
            reason: "damage mismatch".to_owned(),
        }));
        assert!(err.contains(&ValidationError::EmptyRunId {
            scenario_id: "syn_dot_cleanse".to_owned(),
        }));
    }

    #[test]
    fn validator_rejects_unreviewed_non_synthetic_and_empty_fields() {
        let mut manifest = sample_manifest();
        manifest.entries[0].reviewed = false;
        manifest.entries[1].synthetic = false;
        manifest.entries.push(ScenarioManifestEntry {
            id: " ".to_owned(),
            fixture_path: "fixtures/behavior/blank.json".to_owned(),
            reviewed: true,
            ignored: false,
            synthetic: true,
        });
        manifest.entries.push(sample_entry("syn_empty_path", " "));
        let receipts = vec![
            sample_receipt("syn_barrier_block", "fixtures/behavior/barrier_block.json"),
            sample_receipt("syn_dot_cleanse", "fixtures/behavior/dot_cleanse.json"),
            sample_receipt("syn_empty_path", " "),
        ];
        let err = validate_manifest_and_receipts(&manifest, &receipts)
            .expect_err("unreviewed, non-synthetic, and empty fields must fail");
        assert!(err.contains(&ValidationError::UnreviewedManifestEntry {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::NonSyntheticScenario {
            scenario_id: "syn_dot_cleanse".to_owned(),
        }));
        assert!(err.contains(&ValidationError::EmptyScenarioId));
        assert!(err.contains(&ValidationError::EmptyFixturePath {
            scenario_id: "syn_empty_path".to_owned(),
        }));
    }

    #[test]
    fn baseline_change_requires_review_metadata_and_before_after_summary() {
        let valid = BaselineChangeRecord {
            scenario_id: "syn_barrier_block".to_owned(),
            review_ref: "PR #161 / F-T11".to_owned(),
            before_summary: "tick 12: barrier absorbed 100 damage".to_owned(),
            after_summary: "tick 12: barrier absorbed 120 damage per retail timing".to_owned(),
            synthetic: true,
        };
        assert_eq!(validate_baseline_change(&valid), Ok(()));

        let invalid = BaselineChangeRecord {
            scenario_id: "syn_barrier_block".to_owned(),
            review_ref: " ".to_owned(),
            before_summary: "".to_owned(),
            after_summary: "\t".to_owned(),
            synthetic: false,
        };
        let err = validate_baseline_change(&invalid).expect_err("incomplete baseline must fail");
        assert!(err.contains(&ValidationError::NonSyntheticBaseline {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::MissingReviewMetadata {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::MissingBeforeSummary {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
        assert!(err.contains(&ValidationError::MissingAfterSummary {
            scenario_id: "syn_barrier_block".to_owned(),
        }));
    }

    #[test]
    fn validation_error_display_messages_include_context() {
        let msg = ValidationError::FixtureMismatch {
            scenario_id: "syn_dot_cleanse".to_owned(),
            expected: "a.json".to_owned(),
            actual: "b.json".to_owned(),
        }
        .to_string();
        assert!(msg.contains("syn_dot_cleanse"));
        assert!(msg.contains("a.json"));
        assert!(msg.contains("b.json"));
    }
}
