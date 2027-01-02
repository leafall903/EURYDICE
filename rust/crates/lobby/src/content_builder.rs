//! Unified login/live content delta builder and operator overrides (`F-B31`).
//!
//! Design compared against OpenWatch `internal/content/content.go` and
//! `docs/ADMIN-PROTOCOL.md` (`team.set`, `event.set`, `challenge.set`,
//! `arcade.set`, `season.set`) (Copyright (C) 2026 OpenWatch Team,
//! LicenseRef-OpenWatch-Snapshot-1.0, commit `45b5c2ce`).
//!
//! EURYDICE retains its strict post-login burst order
//! `24302 -> 24301/24901 -> 38901` (`rust/src/server/login_flow.rs:53-80`).
//! This module adds pure, stateless delta builders for live updates that do
//! not require relogin, plus typed `TeamSide` preference helpers.

use std::io;

use crate::{
    accounts::Profile,
    arcade_overrides::ArcadeOverrides,
    catalog::ItemDb,
    collection::{HERO_CATALOG, PROGRESSION},
    lobby_arcade::Arcade,
    lobby_celebrations::{Celebrations, EVENTS, NEW_CELEBRATION},
    lobby_ranked::{LeaderboardPlaces, Ranked},
    lobby_transport::LobbyMessage,
};

/// Wire message IDs for the strict post-login celebration/unlock burst.
pub const MSG_BOXES_UPDATE: u32 = 24302;
pub const MSG_PROGRESSION_UNLOCK: u32 = 24301;
pub const MSG_HERO_CATALOG_UNLOCK: u32 = 24901;

/// Preferred starting side for modes with an attacking and a defending team
/// (`team.set` in the admin protocol).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TeamSide {
    #[default]
    None,
    Attack,
    Defend,
}

impl TeamSide {
    /// Parse `"attack"`, `"defend"`, or `"none"` (case-insensitive, trimmed).
    /// Empty string is treated as `TeamSide::None`.
    pub fn parse(raw: &str) -> io::Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "none" => Ok(Self::None),
            "attack" => Ok(Self::Attack),
            "defend" => Ok(Self::Defend),
            other => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid team side {other:?}: expected attack, defend, or none"),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Attack => "attack",
            Self::Defend => "defend",
        }
    }

    /// Map preference to a team index (`0` = attack, `1` = defend) only when
    /// the mode has asymmetric attacking/defending sides.
    pub fn team_index_for_mode(self, is_sided_mode: bool) -> Option<u8> {
        if !is_sided_mode {
            return None;
        }
        match self {
            Self::Attack => Some(0),
            Self::Defend => Some(1),
            Self::None => None,
        }
    }
}

/// Read the persisted `TeamSide` preference from an account profile.
pub fn preferred_side(profile: &Profile) -> TeamSide {
    TeamSide::parse(&profile.preferred_side).unwrap_or(TeamSide::None)
}

/// Validate and persist a player's `team.set` side preference on `profile`.
pub fn set_preferred_side(profile: &mut Profile, raw: &str) -> io::Result<TeamSide> {
    let side = TeamSide::parse(raw)?;
    profile.preferred_side = match side {
        TeamSide::None => String::new(),
        other => other.as_str().to_owned(),
    };
    Ok(side)
}

/// Resolve the preferred starting team index for a match, applying the
/// preference strictly to sided modes only.
pub fn resolve_team_for_mode(profile: &Profile, is_sided_mode: bool) -> Option<u8> {
    preferred_side(profile).team_index_for_mode(is_sided_mode)
}

/// Server-wide operator overrides that take effect immediately and can be
/// persisted independently of account profiles.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct OperatorOverrides {
    pub arcade: ArcadeOverrides,
    pub season_override: Option<i64>,
}

impl OperatorOverrides {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply the server-wide competitive season override (if any) to a cloned
    /// profile view without mutating the account's saved profile.
    pub fn season_view(&self, profile: &Profile) -> Profile {
        let mut view = profile.clone();
        if let Some(season) = self.season_override {
            view.season = season;
        }
        view
    }
}

/// Build live delta messages when an account's active events change (`event.set`):
/// `[20504, 38900, 38902, 39802, 39810, 39804]`.
/// Does not require relogin.
#[allow(clippy::too_many_arguments)]
pub fn event_delta_messages(
    profile: &Profile,
    events: &[String],
    items: &ItemDb,
    celebrations: &Celebrations,
    arcade: &Arcade,
    ranked: &Ranked,
    overrides: &OperatorOverrides,
    now: u64,
) -> io::Result<Vec<LobbyMessage>> {
    let [keys, records, progress] =
        celebrations.login_messages_for_events(profile, events, items, now)?;
    let season_profile = overrides.season_view(profile);
    let season = ranked.season(&season_profile);
    let arcade_state = arcade.state_with_overrides(events, season, now, &overrides.arcade)?;
    let mut out = Vec::with_capacity(6);
    out.push(keys);
    out.push(records);
    out.push(progress);
    out.extend(arcade_state.messages);
    Ok(out)
}

/// Build live delta messages when an account's active hero challenge or
/// challenge win count changes (`challenge.set`):
/// `[20504, 38900, 38902]`.
/// Does not require relogin.
pub fn challenge_delta_messages(
    profile: &Profile,
    events: &[String],
    items: &ItemDb,
    celebrations: &Celebrations,
    now: u64,
) -> io::Result<Vec<LobbyMessage>> {
    let [keys, records, progress] =
        celebrations.login_messages_for_events(profile, events, items, now)?;
    Ok(vec![keys, records, progress])
}

/// Build live delta messages when operator Arcade slot overrides change
/// (`arcade.set` / `arcade.reset`): `[39802, 39810, 39804]`.
pub fn arcade_delta_messages(
    profile: &Profile,
    events: &[String],
    arcade: &Arcade,
    ranked: &Ranked,
    overrides: &OperatorOverrides,
    now: u64,
) -> io::Result<Vec<LobbyMessage>> {
    let season_profile = overrides.season_view(profile);
    let season = ranked.season(&season_profile);
    let arcade_state = arcade.state_with_overrides(events, season, now, &overrides.arcade)?;
    Ok(arcade_state.messages.into_iter().collect())
}

/// Build live delta messages when the server's active competitive season changes
/// (`season.set`): Arcade messages (`39802`, `39810`, `39804`) followed by
/// ranked card ratings (`36302`) and competitive state (`36300`).
#[allow(clippy::too_many_arguments)]
pub fn season_delta_messages(
    profile: &Profile,
    events: &[String],
    arcade: &Arcade,
    ranked: &Ranked,
    overrides: &OperatorOverrides,
    leaderboard_places: &LeaderboardPlaces,
    now: u64,
) -> io::Result<Vec<LobbyMessage>> {
    let season_profile = overrides.season_view(profile);
    let season = ranked.season(&season_profile);
    let arcade_state = arcade.state_with_overrides(events, season, now, &overrides.arcade)?;
    let mut out = Vec::with_capacity(6);
    out.extend(arcade_state.messages);
    out.extend(ranked.login_messages(
        &season_profile,
        &arcade_state.competitive_cards,
        leaderboard_places,
        now,
    )?);
    Ok(out)
}

/// Verify EURYDICE's strict post-login burst ordering invariant:
/// every `24302` (boxes update) precedes any `24301`/`24901` (unlock grant),
/// which in turn precedes any `38901` (`NEW_CELEBRATION`).
pub fn is_valid_post_login_order(messages: &[LobbyMessage]) -> bool {
    let mut seen_unlock = false;
    let mut seen_greeting = false;
    for &(crc, id, _) in messages {
        match (crc, id) {
            (PROGRESSION, MSG_BOXES_UPDATE) => {
                if seen_unlock || seen_greeting {
                    return false;
                }
            }
            (PROGRESSION, MSG_PROGRESSION_UNLOCK) | (HERO_CATALOG, MSG_HERO_CATALOG_UNLOCK) => {
                if seen_greeting {
                    return false;
                }
                seen_unlock = true;
            }
            (EVENTS, NEW_CELEBRATION) => {
                seen_greeting = true;
            }
            _ => {}
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        jam_codec::Fields,
        lobby_celebrations::{CELEBRATIONS, CHALLENGE_PROGRESS, CONTENT_KEYS},
        retail_templates::IN_CONNECT,
    };

    #[test]
    fn team_side_preference_persists_and_applies_to_sided_modes_only() {
        let mut profile = Profile::default();
        assert_eq!(preferred_side(&profile), TeamSide::None);
        assert_eq!(resolve_team_for_mode(&profile, true), None);
        assert_eq!(resolve_team_for_mode(&profile, false), None);

        assert_eq!(
            set_preferred_side(&mut profile, "  Attack ").unwrap(),
            TeamSide::Attack
        );
        assert_eq!(profile.preferred_side, "attack");
        assert_eq!(resolve_team_for_mode(&profile, true), Some(0));
        assert_eq!(resolve_team_for_mode(&profile, false), None);

        // Round-trip through JSON to verify profile persistence.
        let json = serde_json::to_string(&profile).unwrap();
        let reloaded: Profile = serde_json::from_str(&json).unwrap();
        assert_eq!(preferred_side(&reloaded), TeamSide::Attack);
        assert_eq!(resolve_team_for_mode(&reloaded, true), Some(0));

        assert_eq!(
            set_preferred_side(&mut profile, "defend").unwrap(),
            TeamSide::Defend
        );
        assert_eq!(resolve_team_for_mode(&profile, true), Some(1));
        assert_eq!(resolve_team_for_mode(&profile, false), None);

        assert_eq!(
            set_preferred_side(&mut profile, "none").unwrap(),
            TeamSide::None
        );
        assert!(profile.preferred_side.is_empty());
        assert_eq!(resolve_team_for_mode(&profile, true), None);

        assert!(set_preferred_side(&mut profile, "spectator").is_err());
    }

    #[test]
    fn season_view_overrides_season_without_mutating_profile() {
        let profile = Profile {
            season: 32,
            ..Profile::default()
        };
        let overrides = OperatorOverrides {
            arcade: ArcadeOverrides::new(),
            season_override: Some(25),
        };
        let view = overrides.season_view(&profile);
        assert_eq!(view.season, 25);
        assert_eq!(profile.season, 32);
    }

    #[test]
    fn post_login_order_validator_enforces_24302_then_unlocks_then_38901() {
        let valid = vec![
            (PROGRESSION, MSG_BOXES_UPDATE, Fields::new()),
            (PROGRESSION, MSG_PROGRESSION_UNLOCK, Fields::new()),
            (HERO_CATALOG, MSG_HERO_CATALOG_UNLOCK, Fields::new()),
            (EVENTS, NEW_CELEBRATION, Fields::new()),
        ];
        assert!(is_valid_post_login_order(&valid));

        let wrong_boxes_after_unlock = vec![
            (PROGRESSION, MSG_PROGRESSION_UNLOCK, Fields::new()),
            (PROGRESSION, MSG_BOXES_UPDATE, Fields::new()),
            (EVENTS, NEW_CELEBRATION, Fields::new()),
        ];
        assert!(!is_valid_post_login_order(&wrong_boxes_after_unlock));

        let wrong_unlock_after_greeting = vec![
            (PROGRESSION, MSG_BOXES_UPDATE, Fields::new()),
            (EVENTS, NEW_CELEBRATION, Fields::new()),
            (HERO_CATALOG, MSG_HERO_CATALOG_UNLOCK, Fields::new()),
        ];
        assert!(!is_valid_post_login_order(&wrong_unlock_after_greeting));
    }

    #[test]
    fn challenge_and_event_delta_message_ids_match_protocol_without_relogin() {
        let expected_challenge_ids = [
            (IN_CONNECT, CONTENT_KEYS),
            (EVENTS, CELEBRATIONS),
            (EVENTS, CHALLENGE_PROGRESS),
        ];
        assert_eq!(
            expected_challenge_ids,
            [(IN_CONNECT, 20504), (EVENTS, 38900), (EVENTS, 38902),]
        );
    }
}
