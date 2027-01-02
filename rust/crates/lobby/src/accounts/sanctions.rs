//! Account sanctions, restriction slots (`41604`/`41605`), silence flag (`20811`),
//! player notification letters (`43000`/`43100`), match-cancel notices (`36313`),
//! and IP-bar safety predicates.
//!
//! Design reference: OpenWatch Team (2026), `internal/accounts/sanctions.go`,
//! `internal/content/restrictions.go`, `internal/content/letters.go`, and
//! `internal/signon/barred.go` (commit `45b5c2ce`),
//! LicenseRef-OpenWatch-Snapshot-1.0.

use std::net::{IpAddr, Ipv4Addr};

use orpheus_wire::jam_codec::{
    Fields,
    Value::{self, Array, Bool, Struct, Unsigned},
};
use serde::{Deserialize, Serialize};

use crate::{lobby_social::LOBBY, lobby_transport::LobbyMessage};

/// End timestamp representing a permanent sanction that never expires.
pub const SANCTION_FOREVER: i64 = i64::MAX;

/// Battle.net / login disconnect code for a permanently banned account.
pub const LOGIN_ERROR_ACCOUNT_BANNED: u32 = 0x34;
/// Battle.net / login disconnect code for a temporarily suspended account.
pub const LOGIN_ERROR_ACCOUNT_SUSPENDED: u32 = 0x35;

/// JAM group CRC for client restriction slots (`41604` set, `41605` clear).
pub const RESTRICTIONS_CRC: u32 = 0x4815_1833;
pub const MSG_RESTRICTIONS_SET: u32 = 41604;
pub const MSG_RESTRICTIONS_CLEAR: u32 = 41605;

/// `STUUXPARSRestriction + 1` slot for chat silence (value = end Unix ms or `u64::MAX`).
pub const SLOT_SILENCE: u64 = 4;
/// `STUUXPARSRestriction + 1` slot for multi-season competitive ban.
pub const SLOT_COMP_BAN: u64 = 8;

/// Lobby status message carrying the silence popup flag and voice switches.
pub const LOBBY_SILENCE_FLAG: u32 = 20811;

/// JAM group CRCs for unread client notification letters (`0EB` assets).
pub const LETTERS_CRC: u32 = 0xafbe_5037;
pub const LETTERS_OUT_CRC: u32 = 0x1d80_bd86;
pub const MSG_LETTERS_LIST: u32 = 43000;
pub const REQ_LETTER_READ: u32 = 43100;

/// Base GUID for asset type `0EB` (`STUPlayerNotification`).
pub const LETTER_BASE: u64 = 0x0570_0000_0000_0000;
pub const MAX_LETTERS: usize = 16;

/// JAM group CRC and message ID for competitive/non-range match cancelled by sanction.
pub const RANKED_CRC: u32 = 0x2372_a2e8;
pub const MSG_RANKED_MATCH_CANCELLED: u32 = 36313;

/// Chat channel kind value for Group/Party chat (kept enabled while silenced).
pub const CHANNEL_KIND_GROUP: u64 = 4;

const RESTRICTED_FOREVER: u64 = u64::MAX;
const SECS_PER_DAY: i64 = 24 * 60 * 60;

/// Known retail `0EB` letter definitions (type index + lifetime in days).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LetterType {
    pub name: &'static str,
    pub index: u64,
    pub lifetime_days: i64,
}

pub const LETTER_TYPES: &[LetterType] = &[
    LetterType {
        name: "thanks",
        index: 0x1,
        lifetime_days: 90,
    },
    LetterType {
        name: "chat",
        index: 0x2,
        lifetime_days: 90,
    },
    LetterType {
        name: "thanks-several",
        index: 0x3,
        lifetime_days: 90,
    },
    LetterType {
        name: "sabotage",
        index: 0x4,
        lifetime_days: 90,
    },
    LetterType {
        name: "avoid",
        index: 0x6,
        lifetime_days: 7,
    },
    LetterType {
        name: "thanks-cheating",
        index: 0x10,
        lifetime_days: 90,
    },
];

pub const LETTER_AVOID_INDEX: u64 = 0x6;

pub fn letter_type_by_index(index: u64) -> Option<&'static LetterType> {
    LETTER_TYPES.iter().find(|t| t.index == index)
}

pub fn letter_index_from_guid(guid: u64) -> Option<u64> {
    ((guid & !0xffff_ffff) == LETTER_BASE).then_some(guid & !LETTER_BASE)
}

/// One unread client letter shown at login until acknowledged with `43100`.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Letter {
    pub id: u64,
    #[serde(rename = "type")]
    pub letter_type: u64,
    pub sent: i64,
}

/// Public login denial exposed to a banned or suspended client.
/// Intentionally carries no admin reason string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoginDenial {
    pub code: u32,
}

/// Per-account moderation state persisted in `Profile`.
/// `admin_reason` is strictly internal/admin-facing and must never be sent to banned clients.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct SanctionState {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub banned: bool,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub suspended_until: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub silenced_until: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub admin_reason: String,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub comp_ban_season: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub letters: Vec<Letter>,
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

impl SanctionState {
    pub fn is_empty(&self) -> bool {
        !self.banned
            && self.suspended_until == 0
            && self.silenced_until == 0
            && self.admin_reason.is_empty()
            && self.comp_ban_season == 0
            && self.letters.is_empty()
    }

    pub fn is_banned(&self) -> bool {
        self.banned
    }

    pub fn is_suspended(&self, now_unix: i64) -> bool {
        self.suspended_until > now_unix
    }

    pub fn is_silenced(&self, now_unix: i64) -> bool {
        self.silenced_until > now_unix
    }

    /// Returns the public login denial code (`0x34` banned, `0x35` suspended) without
    /// ever exposing `admin_reason`.
    pub fn public_login_denial(&self, now_unix: i64) -> Option<LoginDenial> {
        if self.banned {
            Some(LoginDenial {
                code: LOGIN_ERROR_ACCOUNT_BANNED,
            })
        } else if self.suspended_until > now_unix {
            Some(LoginDenial {
                code: LOGIN_ERROR_ACCOUNT_SUSPENDED,
            })
        } else {
            None
        }
    }

    pub fn ban(&mut self, admin_reason: impl Into<String>) {
        self.banned = true;
        self.admin_reason = admin_reason.into();
    }

    pub fn unban(&mut self) {
        self.banned = false;
        self.admin_reason.clear();
    }

    pub fn suspend(&mut self, until_unix: i64, admin_reason: impl Into<String>) {
        self.suspended_until = until_unix;
        self.admin_reason = admin_reason.into();
    }

    pub fn unsuspend(&mut self) {
        self.suspended_until = 0;
        if !self.banned {
            self.admin_reason.clear();
        }
    }

    pub fn silence(&mut self, until_unix: i64, admin_reason: impl Into<String>) {
        self.silenced_until = until_unix;
        self.admin_reason = admin_reason.into();
    }

    pub fn clear_silence(&mut self) {
        self.silenced_until = 0;
        if !self.banned && self.suspended_until == 0 {
            self.admin_reason.clear();
        }
    }

    /// Expire a finished silence. Returns `true` if state changed and should be saved/pushed.
    pub fn drop_expired_silence(&mut self, now_unix: i64) -> bool {
        if self.silenced_until != 0
            && self.silenced_until != SANCTION_FOREVER
            && self.silenced_until <= now_unix
        {
            self.clear_silence();
            return true;
        }
        false
    }

    /// Add an unread letter of `letter_type`. Duplicate unread letters of the same type
    /// are rejected because the client allows only one unread letter per type.
    pub fn add_letter(
        &mut self,
        letter_type: u64,
        now_unix_secs: i64,
        now_unix_millis: u64,
    ) -> Result<u64, &'static str> {
        let mut id = now_unix_millis;
        for letter in &self.letters {
            if letter.letter_type == letter_type {
                return Err("a letter of this type is not read yet");
            }
            id = id.max(letter.id.saturating_add(1));
        }
        if self.letters.len() >= MAX_LETTERS {
            return Err("too many unread letters");
        }
        self.letters.push(Letter {
            id,
            letter_type,
            sent: now_unix_secs,
        });
        Ok(id)
    }

    /// Remove the unread letter matching `(id, letter_type)` on client `43100` ACK.
    pub fn read_letter(&mut self, id: u64, letter_type: u64) -> bool {
        let before = self.letters.len();
        self.letters
            .retain(|letter| !(letter.id == id && letter.letter_type == letter_type));
        self.letters.len() < before
    }

    /// Compute the active `(slot, value)` restriction table pairs.
    pub fn restriction_slots(&self, now_unix: i64, current_season: i64) -> [(u64, u64); 2] {
        let silence_val = if self.is_silenced(now_unix) {
            if self.silenced_until == SANCTION_FOREVER {
                RESTRICTED_FOREVER
            } else {
                (self.silenced_until as u64).saturating_mul(1000)
            }
        } else {
            0
        };
        let comp_ban_val = if current_season != 0 && self.comp_ban_season == current_season {
            RESTRICTED_FOREVER
        } else {
            0
        };
        [(SLOT_SILENCE, silence_val), (SLOT_COMP_BAN, comp_ban_val)]
    }

    /// Build `41604` carrying all currently held restriction slots.
    pub fn restrictions_41604(&self, now_unix: i64, current_season: i64) -> LobbyMessage {
        let slots: Vec<Value> = self
            .restriction_slots(now_unix, current_season)
            .into_iter()
            .filter(|(_, val)| *val != 0)
            .map(|(slot, val)| Struct(Fields::from([(0x0, Unsigned(val)), (0x8, Unsigned(slot))])))
            .collect();
        (
            RESTRICTIONS_CRC,
            MSG_RESTRICTIONS_SET,
            Fields::from([(0x78, Array(slots))]),
        )
    }

    /// Build `41604` followed by `41605` clears for every slot that does not currently hold.
    pub fn restriction_messages(&self, now_unix: i64, current_season: i64) -> Vec<LobbyMessage> {
        let mut out = vec![self.restrictions_41604(now_unix, current_season)];
        for (slot, val) in self.restriction_slots(now_unix, current_season) {
            if val == 0 {
                out.push((
                    RESTRICTIONS_CRC,
                    MSG_RESTRICTIONS_CLEAR,
                    Fields::from([(0x78, Unsigned(slot))]),
                ));
            }
        }
        out
    }

    /// Build `20811` (silence popup flag). Voice mic (`+0x88`) and voice chat (`+0x89`)
    /// stay enabled while silenced so group voice continues working.
    pub fn silence_flag_20811(&self, now_unix: i64) -> LobbyMessage {
        let silenced = self.is_silenced(now_unix);
        (
            LOBBY,
            LOBBY_SILENCE_FLAG,
            Fields::from([(
                0x78,
                Struct(Fields::from([
                    (0x0, Struct(Fields::from([(0x8, Bool(silenced))]))),
                    (
                        0x10,
                        Struct(Fields::from([(0x0, Bool(true)), (0x1, Bool(true))])),
                    ),
                ])),
            )]),
        )
    }

    /// Build `43000` containing unread, non-expired letters oldest first.
    pub fn letters_43000(&self, now_unix: i64) -> LobbyMessage {
        let items: Vec<Value> = self
            .letters
            .iter()
            .filter_map(|letter| {
                let meta = letter_type_by_index(letter.letter_type)?;
                let expires_at = letter
                    .sent
                    .saturating_add(meta.lifetime_days.saturating_mul(SECS_PER_DAY));
                if now_unix > expires_at {
                    return None;
                }
                Some(Struct(Fields::from([
                    (
                        0x0,
                        Struct(Fields::from([(
                            0x0,
                            Array(vec![Unsigned(letter.id), Unsigned(0)]),
                        )])),
                    ),
                    (0x10, Unsigned(LETTER_BASE | letter.letter_type)),
                    (0x18, Array(Vec::new())),
                ])))
            })
            .collect();
        (
            LETTERS_CRC,
            MSG_LETTERS_LIST,
            Fields::from([(0x78, Array(items))]),
        )
    }
}

/// Parse client `43100` letter acknowledgement into `(letter_id, letter_type_index)`.
pub fn parse_letter_read_43100(msg: &LobbyMessage) -> Option<(u64, u64)> {
    if msg.0 != LETTERS_OUT_CRC || msg.1 != REQ_LETTER_READ {
        return None;
    }
    let id = match msg.2.get(&0x78)? {
        Struct(inner) => match inner.get(&0x0)? {
            Array(items) => match items.first()? {
                Unsigned(val) => *val,
                _ => return None,
            },
            Unsigned(val) => *val,
            _ => return None,
        },
        _ => return None,
    };
    let guid = match msg.2.get(&0x88)? {
        Unsigned(val) => *val,
        _ => return None,
    };
    let letter_type = letter_index_from_guid(guid)?;
    Some((id, letter_type))
}

/// Build Ranked `36313` informing remaining match players that a sanctioned player
/// caused match cancellation. Carries only the offender account ID (never admin reasons).
pub fn match_cancelled_36313(offender_account_lo: u32) -> LobbyMessage {
    (
        RANKED_CRC,
        MSG_RANKED_MATCH_CANCELLED,
        Fields::from([(
            0x78,
            Struct(Fields::from([(
                0x0,
                Unsigned(u64::from(offender_account_lo)),
            )])),
        )]),
    )
}

/// Returns `true` if `channel` represents the player's Group/Party chat channel.
pub fn is_group_chat_channel(channel: &Fields) -> bool {
    matches!(channel.get(&0x10), Some(Unsigned(CHANNEL_KIND_GROUP)))
}

/// Returns `true` when a whisper from `sender` to `target_name` is permitted at `now_unix`.
/// Silenced players may only whisper their friends.
pub fn can_whisper_target(
    sanctions: &SanctionState,
    friends: &[String],
    target_name: &str,
    now_unix: i64,
) -> bool {
    if !sanctions.is_silenced(now_unix) {
        return true;
    }
    friends
        .iter()
        .any(|friend| friend.eq_ignore_ascii_case(target_name))
}

/// Returns `true` if `ip` is eligible for IP barring on a banned account.
/// Loopback, private, RFC 6598 carrier-shared (`100.64.0.0/10`), link-local,
/// unspecified, broadcast, and multicast addresses are never barred.
pub fn is_barrable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_barrable_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_barrable_ipv4(mapped);
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local())
        }
    }
}

fn is_barrable_ipv4(v4: Ipv4Addr) -> bool {
    let octets = v4.octets();
    let carrier_shared = octets[0] == 100 && (64..=127).contains(&octets[1]);
    !(v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || carrier_shared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_sets_slot_4_keeps_voice_on_and_clears_on_expiry() {
        let mut s = SanctionState::default();
        let now = 1_700_000_000i64;
        s.silence(now + 3600, "abusive chat");

        assert!(s.is_silenced(now));
        let set_msg = s.restrictions_41604(now, 32);
        assert_eq!(
            (set_msg.0, set_msg.1),
            (RESTRICTIONS_CRC, MSG_RESTRICTIONS_SET)
        );
        let Some(Array(slots)) = set_msg.2.get(&0x78) else {
            panic!("expected slot array");
        };
        assert_eq!(slots.len(), 1);
        let Struct(slot) = &slots[0] else {
            panic!("expected slot struct");
        };
        assert_eq!(slot.get(&0x8), Some(&Unsigned(SLOT_SILENCE)));
        assert_eq!(
            slot.get(&0x0),
            Some(&Unsigned(((now + 3600) as u64) * 1000))
        );

        let flag = s.silence_flag_20811(now);
        assert_eq!((flag.0, flag.1), (LOBBY, LOBBY_SILENCE_FLAG));
        let Struct(outer) = flag.2.get(&0x78).expect("outer") else {
            panic!("expected outer struct");
        };
        let Struct(sflag) = outer.get(&0x0).expect("flag") else {
            panic!("expected flag struct");
        };
        let Struct(voice) = outer.get(&0x10).expect("voice") else {
            panic!("expected voice struct");
        };
        assert_eq!(sflag.get(&0x8), Some(&Bool(true)));
        assert_eq!(voice.get(&0x0), Some(&Bool(true)));
        assert_eq!(voice.get(&0x1), Some(&Bool(true)));

        assert!(can_whisper_target(
            &s,
            &["FriendOne".into()],
            "friendone",
            now
        ));
        assert!(!can_whisper_target(
            &s,
            &["FriendOne".into()],
            "Stranger",
            now
        ));

        assert!(s.drop_expired_silence(now + 3600));
        assert!(!s.is_silenced(now + 3600));
        let cleared = s.restriction_messages(now + 3600, 32);
        assert_eq!(cleared.len(), 3);
        assert_eq!(
            (cleared[1].0, cleared[1].1),
            (RESTRICTIONS_CRC, MSG_RESTRICTIONS_CLEAR)
        );
        assert_eq!(cleared[1].2.get(&0x78), Some(&Unsigned(SLOT_SILENCE)));
    }

    #[test]
    fn ban_and_suspend_return_0x34_0x35_without_exposing_admin_reason() {
        let now = 1_700_000_000i64;
        let secret = "INTERNAL_ADMIN_NOTE_XYZ";

        let mut banned = SanctionState::default();
        banned.ban(secret);
        let denial = banned.public_login_denial(now).expect("banned denial");
        assert_eq!(denial.code, LOGIN_ERROR_ACCOUNT_BANNED);
        assert!(!format!("{denial:?}").contains(secret));

        let mut suspended = SanctionState::default();
        suspended.suspend(now + 600, secret);
        let denial = suspended
            .public_login_denial(now)
            .expect("suspended denial");
        assert_eq!(denial.code, LOGIN_ERROR_ACCOUNT_SUSPENDED);
        assert!(!format!("{denial:?}").contains(secret));
        assert!(suspended.public_login_denial(now + 600).is_none());

        let cancel = match_cancelled_36313(0x1234_5678);
        assert_eq!(
            (cancel.0, cancel.1),
            (RANKED_CRC, MSG_RANKED_MATCH_CANCELLED)
        );
        assert!(!format!("{cancel:?}").contains(secret));
    }

    #[test]
    fn letters_dedup_expire_and_clear_on_43100_ack() {
        let mut s = SanctionState::default();
        let now = 1_700_000_000i64;
        let id = s
            .add_letter(LETTER_AVOID_INDEX, now, (now as u64) * 1000)
            .expect("first avoid letter");
        assert!(
            s.add_letter(LETTER_AVOID_INDEX, now, (now as u64) * 1000 + 5)
                .is_err()
        );

        let list_msg = s.letters_43000(now + 60);
        let Some(Array(items)) = list_msg.2.get(&0x78) else {
            panic!("expected letters array");
        };
        assert_eq!(items.len(), 1);

        let expired_msg = s.letters_43000(now + 8 * SECS_PER_DAY);
        let Some(Array(expired_items)) = expired_msg.2.get(&0x78) else {
            panic!("expected letters array");
        };
        assert!(expired_items.is_empty());

        let ack: LobbyMessage = (
            LETTERS_OUT_CRC,
            REQ_LETTER_READ,
            Fields::from([
                (
                    0x78,
                    Struct(Fields::from([(
                        0x0,
                        Array(vec![Unsigned(id), Unsigned(0)]),
                    )])),
                ),
                (0x88, Unsigned(LETTER_BASE | LETTER_AVOID_INDEX)),
            ]),
        );
        let (ack_id, ack_type) = parse_letter_read_43100(&ack).expect("valid 43100");
        assert_eq!((ack_id, ack_type), (id, LETTER_AVOID_INDEX));
        assert!(s.read_letter(ack_id, ack_type));
        assert!(!s.read_letter(ack_id, ack_type));
    }

    #[test]
    fn barrable_ip_rejects_local_private_and_carrier_shared() {
        assert!(!is_barrable_ip("127.0.0.1".parse().expect("ip")));
        assert!(!is_barrable_ip("10.0.0.5".parse().expect("ip")));
        assert!(!is_barrable_ip("192.168.1.10".parse().expect("ip")));
        assert!(!is_barrable_ip("100.64.0.1".parse().expect("ip")));
        assert!(is_barrable_ip("198.51.100.7".parse().expect("ip")));
    }
}
