//! Login identity selection shared by the lobby and its message builders.

use std::io;

use orpheus_bnet::bnet_session_key::name_in_key;
use orpheus_bnet::ticket_store::TicketStore;
use orpheus_wire::jam_codec::{Fields, Value, id16};

pub const OUT_CONNECT: u32 = 0x3c7e_3468;
pub const LOGIN_MESSAGE: u32 = 21800;
pub const INCOMPATIBLE_CLIENT: u64 = 0x0de0_0000_0001_03bf;
pub const SIGNED_IN_ELSEWHERE: u64 = 0x0de0_0000_0001_3c84;
const ID_HIGH_TAG: u64 = 1 << 56;
const PARTY_ENTITY_TYPE: u64 = 0x1d << 40;

/// Controls whether lobby login requires a valid rotating ticket from
/// [`TicketStore`] or permits the opt-in development fallback.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AdmissionPolicy {
    /// Default: require a valid, unexpired, single-use ticket in `TicketStore`.
    #[default]
    Strict,
    /// Opt-in dev/test compatibility: accept a valid ticket when present,
    /// otherwise fall back to [`identify`] (`bnet_session_key::name_in_key` / `local`).
    DevBypass,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Login {
    Named { name: String, tournament: bool },
    LocalDefault,
    IncompatibleRemote,
}

/// Authenticate a lobby login against `tickets` according to `policy`.
///
/// Under [`AdmissionPolicy::Strict`], expired, revoked, replayed, or missing
/// tickets return [`Login::IncompatibleRemote`] with no fallback to local
/// defaults or static `name_in_key` markers.
pub fn identify_with_ticket(
    fields: &Fields,
    local: bool,
    tickets: &TicketStore,
    policy: AdmissionPolicy,
) -> io::Result<Login> {
    let key = extract_session_key(fields)?;
    if let Some(key_bytes) = key.as_deref() {
        if let Ok(ticket) = tickets.redeem_session_key(key_bytes) {
            return Ok(Login::Named {
                name: ticket.account,
                tournament: false,
            });
        }
    }
    match policy {
        AdmissionPolicy::Strict => Ok(Login::IncompatibleRemote),
        AdmissionPolicy::DevBypass => identify(fields, local),
    }
}

fn extract_session_key(fields: &Fields) -> io::Result<Option<Vec<u8>>> {
    let Some(Value::Struct(bnet)) = fields.get(&0xb8) else {
        return Ok(None);
    };
    match bnet.get(&0x20) {
        None => Ok(None),
        Some(Value::Blob(key)) => Ok(Some(key.clone())),
        Some(Value::Array(key)) => key
            .iter()
            .map(|byte| match byte {
                Value::Unsigned(value) => u8::try_from(*value).map_err(|_| invalid_key()),
                _ => Err(invalid_key()),
            })
            .collect::<io::Result<Vec<_>>>()
            .map(Some),
        Some(_) => Err(invalid_key()),
    }
}

pub fn identify(fields: &Fields, local: bool) -> io::Result<Login> {
    if let Some(Value::String(name)) = fields.get(&0x78) {
        let name = name.trim();
        if !name.is_empty() {
            return Ok(Login::Named {
                name: name.into(),
                tournament: true,
            });
        }
    }

    if let Some(Value::Struct(bnet)) = fields.get(&0xb8) {
        let name = match bnet.get(&0x20) {
            None => None,
            Some(Value::Blob(key)) => name_in_key(key),
            Some(Value::Array(key)) => {
                let key = key
                    .iter()
                    .map(|byte| match byte {
                        Value::Unsigned(value) => u8::try_from(*value).map_err(|_| invalid_key()),
                        _ => Err(invalid_key()),
                    })
                    .collect::<io::Result<Vec<_>>>()?;
                name_in_key(&key)
            }
            Some(_) => return Err(invalid_key()),
        };
        if let Some(name) = name {
            return Ok(Login::Named {
                name,
                tournament: false,
            });
        }
    }

    Ok(if local {
        Login::LocalDefault
    } else {
        Login::IncompatibleRemote
    })
}

fn invalid_key() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid account-name session key",
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub account_lo: u32,
    pub session: [u64; 2],
    pub party_id: [u64; 2],
    pub party_entity: [u64; 2],
}

impl Identity {
    pub fn create(account_lo: u32, connection_seq: u32) -> io::Result<Self> {
        let mut random = [0; 24];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        Ok(Self::from_entropy(account_lo, connection_seq, random))
    }

    fn from_entropy(account_lo: u32, connection_seq: u32, random: [u8; 24]) -> Self {
        let connection = u64::from(connection_seq);
        Self {
            account_lo,
            session: [connection, 1],
            party_id: [
                u64::from_le_bytes(random[..8].try_into().expect("8-byte random slice")),
                u64::from_le_bytes(random[8..16].try_into().expect("8-byte random slice")),
            ],
            party_entity: [
                connection | PARTY_ENTITY_TYPE | ID_HIGH_TAG,
                u64::from_le_bytes(random[16..].try_into().expect("8-byte random slice")),
            ],
        }
    }

    pub fn for_account(account_lo: u32) -> Self {
        Self {
            account_lo,
            session: [u64::from(account_lo), 1],
            party_id: [0; 2],
            party_entity: [0; 2],
        }
    }

    pub fn account(self) -> Fields {
        let [low, high] = self.account_id();
        id16(low, high)
    }

    pub fn account_id(self) -> [u64; 2] {
        [u64::from(self.account_lo), ID_HIGH_TAG]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_bnet::bnet_session_key::session_key;

    #[test]
    fn login_uses_tournament_name_or_retail_session_key() {
        let key = session_key("rust").unwrap();
        let key = key
            .into_iter()
            .map(|byte| Value::Unsigned(u64::from(byte)))
            .collect();
        let mut fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(0x20, Value::Array(key))])),
        )]);
        assert_eq!(
            identify(&fields, false).unwrap(),
            Login::Named {
                name: "rust".into(),
                tournament: false
            }
        );
        fields.insert(0x78, Value::String("  Tournament ".into()));
        assert_eq!(
            identify(&fields, false).unwrap(),
            Login::Named {
                name: "Tournament".into(),
                tournament: true
            }
        );
        assert_eq!(identify(&Fields::new(), true).unwrap(), Login::LocalDefault);
        assert_eq!(
            identify(&Fields::new(), false).unwrap(),
            Login::IncompatibleRemote
        );
    }

    #[test]
    fn identity_matches_wire_tags_and_little_endian_random_halves() {
        let identity = Identity::from_entropy(0x1234_5678, 42, std::array::from_fn(|i| i as u8));
        assert_eq!(identity.session, [42, 1]);
        assert_eq!(
            identity.party_id,
            [0x0706_0504_0302_0100, 0x0f0e_0d0c_0b0a_0908]
        );
        assert_eq!(
            identity.party_entity,
            [0x0100_1d00_0000_002a, 0x1716_1514_1312_1110]
        );
        assert_eq!(identity.account()[&8], Value::Unsigned(1 << 56));
        assert_eq!(Identity::for_account(42).session, [42, 1]);
    }

    #[test]
    fn strict_admission_requires_valid_single_use_ticket() {
        let store = TicketStore::new();
        let ticket = store.issue("Alice", "127.0.0.1:3724").unwrap();
        let fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(
                0x20,
                Value::Blob(ticket.session_key.to_vec()),
            )])),
        )]);

        // First admission succeeds and consumes the ticket.
        assert_eq!(
            identify_with_ticket(&fields, false, &store, AdmissionPolicy::Strict).unwrap(),
            Login::Named {
                name: "Alice".into(),
                tournament: false,
            }
        );
        // Replay is refused even on a local socket.
        assert_eq!(
            identify_with_ticket(&fields, true, &store, AdmissionPolicy::Strict).unwrap(),
            Login::IncompatibleRemote
        );

        // Legacy marker key without a ticket is rejected in strict mode.
        let legacy_key = session_key("rust").unwrap();
        let legacy_fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(0x20, Value::Blob(legacy_key.to_vec()))])),
        )]);
        assert_eq!(
            identify_with_ticket(&legacy_fields, true, &store, AdmissionPolicy::Strict).unwrap(),
            Login::IncompatibleRemote
        );

        // Tournament string without a ticket is rejected in strict mode.
        let tournament_fields = Fields::from([(0x78, Value::String("Tournament".into()))]);
        assert_eq!(
            identify_with_ticket(&tournament_fields, true, &store, AdmissionPolicy::Strict)
                .unwrap(),
            Login::IncompatibleRemote
        );
    }

    #[test]
    fn opt_in_dev_bypass_preserves_legacy_key_and_local_default() {
        let store = TicketStore::new();
        let legacy_key = session_key("rust").unwrap();
        let legacy_fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(0x20, Value::Blob(legacy_key.to_vec()))])),
        )]);
        assert_eq!(
            identify_with_ticket(&legacy_fields, false, &store, AdmissionPolicy::DevBypass)
                .unwrap(),
            Login::Named {
                name: "rust".into(),
                tournament: false,
            }
        );
        assert_eq!(
            identify_with_ticket(&Fields::new(), true, &store, AdmissionPolicy::DevBypass).unwrap(),
            Login::LocalDefault
        );
    }

    #[test]
    fn strict_admission_rejects_revoked_and_malformed_ticket_keys() {
        let store = TicketStore::new();
        let ticket = store.issue("Bob", "127.0.0.1:3724").unwrap();
        assert_eq!(store.revoke_account("bob"), 1);
        let revoked_fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(
                0x20,
                Value::Blob(ticket.session_key.to_vec()),
            )])),
        )]);
        assert_eq!(
            identify_with_ticket(&revoked_fields, true, &store, AdmissionPolicy::Strict).unwrap(),
            Login::IncompatibleRemote
        );

        let bad_fields = Fields::from([(
            0xb8,
            Value::Struct(Fields::from([(0x20, Value::Unsigned(42))])),
        )]);
        assert!(identify_with_ticket(&bad_fields, true, &store, AdmissionPolicy::Strict).is_err());
    }
}
