//! Operator overrides for the 7-slot Arcade menu (`arcade.set` / `arcade.reset`).
//!
//! Design adapted from OpenWatch `internal/content/arcadeslots.go`
//! (Copyright (C) 2026 OpenWatch Team, LicenseRef-OpenWatch-Snapshot-1.0,
//! commit `45b5c2ce`). Adapted to pure, lock-free Rust data types operating
//! on EURYDICE's `lobby_arcade` catalog without hardcoded dates or names.

use std::{
    collections::{BTreeMap, HashSet},
    io,
};

use serde::{Deserialize, Serialize};

use crate::{accounts::parse_guid, lobby_ranked::CARD_BASE};

/// Number of tile slots shown on the retail 104319 Arcade screen.
pub const ARCADE_SLOT_COUNT: usize = 7;

/// Serialized marker for an explicitly emptied slot.
const KEPT_EMPTY: &str = "none";

/// Reason a slot displays its current card group.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SlotSource {
    Event,
    DailyFixed,
    DailyRotating,
    Permanent,
    Operator,
    Empty,
}

impl SlotSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::DailyFixed => "daily-fixed",
            Self::DailyRotating => "daily-rotating",
            Self::Permanent => "permanent",
            Self::Operator => "operator",
            Self::Empty => "none",
        }
    }
}

/// A group of queue cards that share a single Arcade tile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArcadeGroup {
    pub lead: u32,
    pub cards: Vec<u32>,
    pub source: SlotSource,
    pub event: Option<String>,
}

impl ArcadeGroup {
    pub fn new(lead: u32, cards: Vec<u32>, source: SlotSource, event: Option<String>) -> Self {
        Self {
            lead,
            cards,
            source,
            event,
        }
    }

    pub fn contains_card(&self, card: u32) -> bool {
        self.cards.contains(&card)
    }
}

/// One resolved Arcade slot (`1..=7`) as presented to a client.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArcadeSlot {
    pub number: usize,
    pub lead: Option<u32>,
    pub cards: Vec<u32>,
    pub source: SlotSource,
    pub event: Option<String>,
    /// The lead card the game itself would show here without an override.
    pub own: Option<u32>,
}

/// Persistent operator choices mapping slot number (`1..=7`) to either
/// `Some(lead_card_index)` or `None` (explicitly emptied slot).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArcadeOverrides {
    chosen: BTreeMap<usize, Option<u32>>,
}

impl ArcadeOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    pub fn len(&self) -> usize {
        self.chosen.len()
    }

    /// Return the raw override map (`slot -> Option<lead_card>`).
    pub fn choices(&self) -> &BTreeMap<usize, Option<u32>> {
        &self.chosen
    }

    /// Assign the group containing `card` to `slot` (`1..=7`), or empty the
    /// slot when `card` is `None`.
    ///
    /// If the same group was previously assigned to another slot, it moves
    /// from that slot and the previous slot number is returned as `Ok(Some(old))`.
    pub fn choose(
        &mut self,
        slot: usize,
        card: Option<u32>,
        available_groups: &[ArcadeGroup],
    ) -> io::Result<Option<usize>> {
        validate_slot(slot)?;
        let Some(card_index) = card else {
            self.chosen.insert(slot, None);
            return Ok(None);
        };
        let group = find_group_for_card(available_groups, card_index)?;
        let lead = group.lead;
        let moved_from = self.chosen.iter().find_map(|(&other, &had)| {
            if other != slot && had == Some(lead) {
                Some(other)
            } else {
                None
            }
        });
        if let Some(old_slot) = moved_from {
            self.chosen.remove(&old_slot);
        }
        self.chosen.insert(slot, Some(lead));
        Ok(moved_from)
    }

    /// Remove the override for a single slot (`Some(1..=7)`), or clear all
    /// overrides when `slot` is `None`. Returns the number of entries removed.
    pub fn reset(&mut self, slot: Option<usize>) -> io::Result<usize> {
        let Some(target) = slot else {
            let removed = self.chosen.len();
            self.chosen.clear();
            return Ok(removed);
        };
        validate_slot(target)?;
        Ok(usize::from(self.chosen.remove(&target).is_some()))
    }

    /// Resolve the 7 Arcade slots by applying operator overrides on top of the
    /// default game ordering. Displaced default groups are filled from `spare`
    /// unchosen groups so no group appears in two slots.
    pub fn resolve_slots(
        &self,
        game_order: &[ArcadeGroup],
        available_groups: &[ArcadeGroup],
    ) -> Vec<ArcadeSlot> {
        let by_lead: BTreeMap<u32, &ArcadeGroup> = available_groups
            .iter()
            .map(|group| (group.lead, group))
            .collect();
        let taken: HashSet<u32> = self.chosen.values().filter_map(|&lead| lead).collect();

        let (head, tail) = game_order.split_at(game_order.len().min(ARCADE_SLOT_COUNT));
        let mut spare = tail.iter();
        let mut slots = Vec::with_capacity(ARCADE_SLOT_COUNT);

        for index in 0..ARCADE_SLOT_COUNT {
            let number = index + 1;
            let base = head.get(index);
            let own = base.map(|group| group.lead);

            let slot = if let Some(choice) = self.chosen.get(&number) {
                match choice {
                    Some(lead) => {
                        if let Some(group) = by_lead.get(lead) {
                            ArcadeSlot {
                                number,
                                lead: Some(group.lead),
                                cards: group.cards.clone(),
                                source: SlotSource::Operator,
                                event: None,
                                own,
                            }
                        } else {
                            empty_slot(number, SlotSource::Operator, own)
                        }
                    }
                    None => empty_slot(number, SlotSource::Operator, own),
                }
            } else if let Some(group) = base {
                if taken.contains(&group.lead) {
                    next_free_spare(&mut spare, &taken, number, own)
                } else {
                    ArcadeSlot {
                        number,
                        lead: Some(group.lead),
                        cards: group.cards.clone(),
                        source: group.source,
                        event: group.event.clone(),
                        own,
                    }
                }
            } else {
                empty_slot(number, SlotSource::Empty, None)
            };

            slots.push(slot);
        }

        slots
    }

    /// Flatten the resolved slots into the ordered card index list for wire
    /// messages (`39802`, `39810`, `39804`).
    pub fn ordered_cards(
        &self,
        game_order: &[ArcadeGroup],
        available_groups: &[ArcadeGroup],
    ) -> Vec<u32> {
        self.resolve_slots(game_order, available_groups)
            .into_iter()
            .flat_map(|slot| slot.cards)
            .collect()
    }

    /// Serialize overrides as `slot_number -> card_GUID | "none"` for storage.
    pub fn to_kept_map(&self) -> BTreeMap<String, String> {
        self.chosen
            .iter()
            .map(|(&slot, &lead)| {
                let value = match lead {
                    Some(index) => format!("0x{:016X}", CARD_BASE | u64::from(index)),
                    None => KEPT_EMPTY.to_owned(),
                };
                (slot.to_string(), value)
            })
            .collect()
    }

    /// Restore overrides from a persisted `slot_number -> card_GUID | "none"` map.
    /// Returns errors for any invalid entries while keeping valid ones in rising
    /// slot order (matching OpenWatch `RestoreChoices`).
    pub fn restore_from_kept_map(
        &mut self,
        kept: &BTreeMap<String, String>,
        available_groups: &[ArcadeGroup],
    ) -> Vec<io::Error> {
        let mut errors = Vec::new();
        for (slot_text, value) in kept {
            if let Err(err) = self.restore_one(slot_text, value, available_groups) {
                errors.push(invalid(format!("slot {slot_text:?} with {value:?}: {err}")));
            }
        }
        errors
    }

    fn restore_one(
        &mut self,
        slot_text: &str,
        value: &str,
        available_groups: &[ArcadeGroup],
    ) -> io::Result<()> {
        let slot: usize = slot_text
            .parse()
            .map_err(|_| invalid("slot is not a valid number"))?;
        if slot.to_string() != slot_text {
            return Err(invalid("slot is not in canonical decimal form"));
        }
        validate_slot(slot)?;
        if value == KEPT_EMPTY {
            self.chosen.insert(slot, None);
            return Ok(());
        }
        let card_guid =
            parse_guid(value).ok_or_else(|| invalid("value is neither a card GUID nor 'none'"))?;
        let index = u32::try_from(card_guid & u64::from(u32::MAX)).map_err(invalid)?;
        if card_guid != (CARD_BASE | u64::from(index)) || index == 0 {
            return Err(invalid("value is not a card GUID"));
        }
        let _moved = self.choose(slot, Some(index), available_groups)?;
        Ok(())
    }
}

fn validate_slot(slot: usize) -> io::Result<()> {
    if !(1..=ARCADE_SLOT_COUNT).contains(&slot) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("arcade slot {slot} out of range 1..={ARCADE_SLOT_COUNT}"),
        ));
    }
    Ok(())
}

fn find_group_for_card(groups: &[ArcadeGroup], card: u32) -> io::Result<&ArcadeGroup> {
    groups
        .iter()
        .find(|group| group.contains_card(card))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("no arcade group contains card 0x{card:X}"),
            )
        })
}

fn empty_slot(number: usize, source: SlotSource, own: Option<u32>) -> ArcadeSlot {
    ArcadeSlot {
        number,
        lead: None,
        cards: Vec::new(),
        source,
        event: None,
        own,
    }
}

fn next_free_spare<'a>(
    spare: &mut impl Iterator<Item = &'a ArcadeGroup>,
    taken: &HashSet<u32>,
    number: usize,
    own: Option<u32>,
) -> ArcadeSlot {
    for candidate in spare {
        if !taken.contains(&candidate.lead) {
            return ArcadeSlot {
                number,
                lead: Some(candidate.lead),
                cards: candidate.cards.clone(),
                source: candidate.source,
                event: candidate.event.clone(),
                own,
            };
        }
    }
    empty_slot(number, SlotSource::Empty, own)
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_groups() -> Vec<ArcadeGroup> {
        vec![
            ArcadeGroup::new(0x15c, vec![0x15c], SlotSource::DailyFixed, None),
            ArcadeGroup::new(0x34, vec![0x34], SlotSource::DailyFixed, None),
            ArcadeGroup::new(0x1c, vec![0x1c], SlotSource::DailyRotating, None),
            ArcadeGroup::new(0x64, vec![0x64], SlotSource::DailyRotating, None),
            ArcadeGroup::new(0xad, vec![0xad], SlotSource::DailyRotating, None),
            ArcadeGroup::new(0xef, vec![0xef], SlotSource::Permanent, None),
            ArcadeGroup::new(0x2, vec![0x2], SlotSource::Permanent, None),
            ArcadeGroup::new(0x1, vec![0x1], SlotSource::DailyRotating, None),
            ArcadeGroup::new(0x33, vec![0x33], SlotSource::DailyRotating, None),
        ]
    }

    #[test]
    fn choose_reorders_slots_moves_duplicates_and_resets_defaults() {
        let groups = sample_groups();
        let mut overrides = ArcadeOverrides::new();

        // Put rotating card 0x33 into slot 1; default lead 0x15c is displaced.
        assert_eq!(overrides.choose(1, Some(0x33), &groups).unwrap(), None);
        let resolved = overrides.resolve_slots(&groups, &groups);
        assert_eq!(resolved.len(), ARCADE_SLOT_COUNT);
        assert_eq!(resolved[0].lead, Some(0x33));
        assert_eq!(resolved[0].source, SlotSource::Operator);
        assert_eq!(resolved[0].own, Some(0x15c));

        // Move 0x33 from slot 1 to slot 3 -> returns moved_from = Some(1).
        assert_eq!(overrides.choose(3, Some(0x33), &groups).unwrap(), Some(1));
        let moved = overrides.resolve_slots(&groups, &groups);
        assert_eq!(moved[0].lead, Some(0x15c));
        assert_eq!(moved[0].source, SlotSource::DailyFixed);
        assert_eq!(moved[2].lead, Some(0x33));
        assert_eq!(moved[2].source, SlotSource::Operator);

        // No duplicate leads across all 7 slots.
        let leads: Vec<u32> = moved.iter().filter_map(|s| s.lead).collect();
        let unique: HashSet<u32> = leads.iter().copied().collect();
        assert_eq!(leads.len(), unique.len());

        // Reset all restores exact default order.
        assert_eq!(overrides.reset(None).unwrap(), 1);
        let restored = overrides.resolve_slots(&groups, &groups);
        assert_eq!(
            restored.iter().filter_map(|s| s.lead).collect::<Vec<_>>(),
            vec![0x15c, 0x34, 0x1c, 0x64, 0xad, 0xef, 0x2]
        );
    }

    #[test]
    fn choose_validates_slot_bounds_and_unknown_cards() {
        let groups = sample_groups();
        let mut overrides = ArcadeOverrides::new();

        assert!(overrides.choose(0, Some(0x15c), &groups).is_err());
        assert!(overrides.choose(8, Some(0x15c), &groups).is_err());
        assert!(overrides.choose(1, Some(0xdead), &groups).is_err());
        assert!(overrides.reset(Some(0)).is_err());
        assert!(overrides.reset(Some(8)).is_err());
        assert!(overrides.is_empty());
    }

    #[test]
    fn empty_slot_and_kept_map_roundtrip() {
        let groups = sample_groups();
        let mut overrides = ArcadeOverrides::new();
        overrides.choose(2, None, &groups).unwrap();
        overrides.choose(5, Some(0x1), &groups).unwrap();

        let kept = overrides.to_kept_map();
        assert_eq!(kept.get("2").map(String::as_str), Some("none"));
        assert_eq!(
            kept.get("5").map(String::as_str),
            Some("0x0630000000000001")
        );

        let mut restored = ArcadeOverrides::new();
        let errors = restored.restore_from_kept_map(&kept, &groups);
        assert!(errors.is_empty());
        assert_eq!(restored, overrides);

        let slots = restored.resolve_slots(&groups, &groups);
        assert_eq!(slots[1].lead, None);
        assert_eq!(slots[1].source, SlotSource::Operator);
        assert_eq!(slots[4].lead, Some(0x1));
        assert_eq!(slots[4].source, SlotSource::Operator);
    }
}
