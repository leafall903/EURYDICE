use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AchievementGrantRequest {
    pub settlement_key: String,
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
}
