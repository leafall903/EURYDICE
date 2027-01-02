use super::*;

/// Match report key kinds separating completed results, leaver results, early leaves,
/// ranked exits, and seasonal challenge settlements.
///
/// Provenance: `keyResult`/`keyLeaver`/`keyLeave`/`keyRankedExit` key format
/// informed by OpenWatch `internal/progression/progression.go`
/// (Copyright (C) 2026 OpenWatch Team, LicenseRef-OpenWatch-Snapshot-1.0),
/// extended with disjoint seasonal challenge namespaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum SettlementKeyKind {
    /// Result of a match played to game over (`"result"`).
    Result,
    /// Result of a player who left before game over (`"leaver"`).
    Leaver,
    /// Early-leave penalty recorded in leave history (`"leave"`).
    Leave,
    /// Competitive departure recorded once (`"ranked-exit"`).
    RankedExit,
    /// Seasonal challenge credit from a completed match (`"challenge-result"`).
    ChallengeResult,
    /// Seasonal challenge credit from a leaver match result (`"challenge-leaver"`).
    ChallengeLeaver,
    /// Seasonal challenge tracking for an early leave (`"challenge-leave"`).
    ChallengeLeave,
}

impl SettlementKeyKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::Leaver => "leaver",
            Self::Leave => "leave",
            Self::RankedExit => "ranked-exit",
            Self::ChallengeResult => "challenge-result",
            Self::ChallengeLeaver => "challenge-leaver",
            Self::ChallengeLeave => "challenge-leave",
        }
    }

    pub const fn is_challenge(self) -> bool {
        matches!(
            self,
            Self::ChallengeResult | Self::ChallengeLeaver | Self::ChallengeLeave
        )
    }

    /// Map a match completion outcome to its achievement/career settlement key kind.
    pub const fn for_match_result(left_early: bool) -> Self {
        if left_early {
            Self::Leaver
        } else {
            Self::Result
        }
    }

    /// Map a match completion outcome to its seasonal challenge settlement key kind.
    pub const fn for_challenge_result(left_early: bool) -> Self {
        if left_early {
            Self::ChallengeLeaver
        } else {
            Self::ChallengeResult
        }
    }
}

/// Format a deterministic deduplication key matching OpenWatch's
/// `{match_id[0]:016X}{match_id[1]:016X}/{kind}` convention.
pub fn settlement_report_key(match_id: [u64; 2], kind: SettlementKeyKind) -> String {
    format!("{:016X}{:016X}/{}", match_id[0], match_id[1], kind.as_str())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AchievementGrantRequest {
    pub settlement_key: String,
    pub account_lo: u32,
    pub match_canceled: bool,
    pub eligible: bool,
    pub unlock_item: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChallengeGrantRequest {
    pub match_id: [u64; 2],
    pub kind: SettlementKeyKind,
    pub account_lo: u32,
    pub match_canceled: bool,
    pub eligible: bool,
    pub unlock_item: String,
}

impl Account {
    /// Deduplicate verified achievement grants by `(settlement_key, unlock_item)`
    /// and write both the unlock item and settlement receipt inside one durable
    /// `edit_profile` transaction.
    pub fn settle_achievements(
        &self,
        requests: &[AchievementGrantRequest],
    ) -> io::Result<Vec<AchievementSettlementReceipt>> {
        for req in requests {
            if req.account_lo != self.account_lo {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "achievement settlement account mismatch",
                ));
            }
        }
        let granted = self.edit_profile(|profile| {
            let mut newly_granted = Vec::new();
            for req in requests {
                if req.match_canceled
                    || !req.eligible
                    || req.settlement_key.is_empty()
                    || req.unlock_item.is_empty()
                {
                    continue;
                }
                let receipt = AchievementSettlementReceipt {
                    settlement_key: req.settlement_key.clone(),
                    unlock_item: req.unlock_item.clone(),
                };
                if profile.achievement_receipts.contains(&receipt) {
                    continue;
                }
                let item_val = Value::String(req.unlock_item.clone());
                if !profile.unlocked_items.contains(&item_val) {
                    profile.unlocked_items.push(item_val);
                }
                profile.achievement_receipts.push(receipt.clone());
                newly_granted.push(receipt);
            }
            if newly_granted.is_empty() {
                return Ok(None);
            }
            Ok(Some(newly_granted))
        })?;
        Ok(granted.unwrap_or_default())
    }

    /// Deduplicate seasonal challenge grants using disjoint challenge report keys
    /// (`challenge-result`/`challenge-leaver`/`challenge-leave`) and a dedicated
    /// `challenge_receipts` ledger inside one durable `edit_profile` transaction.
    pub fn settle_seasonal_challenges(
        &self,
        requests: &[ChallengeGrantRequest],
    ) -> io::Result<Vec<AchievementSettlementReceipt>> {
        for req in requests {
            if req.account_lo != self.account_lo {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "seasonal challenge settlement account mismatch",
                ));
            }
            if !req.kind.is_challenge() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "seasonal challenge settlement requires a challenge key kind",
                ));
            }
        }
        let granted = self.edit_profile(|profile| {
            let mut newly_granted = Vec::new();
            for req in requests {
                if req.match_canceled || !req.eligible || req.unlock_item.is_empty() {
                    continue;
                }
                let receipt = AchievementSettlementReceipt {
                    settlement_key: settlement_report_key(req.match_id, req.kind),
                    unlock_item: req.unlock_item.clone(),
                };
                if profile.challenge_receipts.contains(&receipt) {
                    continue;
                }
                let item_val = Value::String(req.unlock_item.clone());
                if !profile.unlocked_items.contains(&item_val) {
                    profile.unlocked_items.push(item_val);
                }
                profile.challenge_receipts.push(receipt.clone());
                newly_granted.push(receipt);
            }
            if newly_granted.is_empty() {
                return Ok(None);
            }
            Ok(Some(newly_granted))
        })?;
        Ok(granted.unwrap_or_default())
    }

    /// Reports whether the profile already settled a completed match result (`keyResult`).
    pub fn has_settled_match_result(&self, match_id: [u64; 2]) -> bool {
        let key = settlement_report_key(match_id, SettlementKeyKind::Result);
        let profile = self.profile();
        profile
            .achievement_receipts
            .iter()
            .any(|r| r.settlement_key == key)
    }

    /// Reports whether an early-leave report for `match_id` should be ignored because
    /// either a completed `keyResult` or a prior `keyLeave` was already recorded.
    pub fn should_ignore_early_leave(&self, match_id: [u64; 2]) -> bool {
        let result_key = settlement_report_key(match_id, SettlementKeyKind::Result);
        let leave_key = settlement_report_key(match_id, SettlementKeyKind::Leave);
        let profile = self.profile();
        profile
            .achievement_receipts
            .iter()
            .any(|r| r.settlement_key == result_key || r.settlement_key == leave_key)
    }
}
