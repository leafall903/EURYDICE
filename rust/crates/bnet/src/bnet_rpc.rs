//! Local Battle.net service handlers for login and lobby referral.

use std::borrow::Cow;
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::net::SocketAddrV4;
use std::sync::Arc;

use prost_reflect::{DynamicMessage, Value};

use crate::bnet_protocol as protocol;
use crate::bnet_protocol::Protocol;
use crate::bnet_session_key::session_key;
use crate::ticket_store::{
    IssuedTicket, REFERRAL_RESPONSE_TYPE, ReferralAttrValue, ReferralInfo, TicketError,
    TicketStore, derive_local_email, validate_referral_attrs, validate_referral_info,
};

const RESPONSE_SERVICE_ID: u32 = 254;
const ACCOUNT_HIGH: u64 = 0x0100_0000_0000_0000;
const GAME_ACCOUNT_HIGH: u64 = 0x0200_0001_0050_726f;

type RpcResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

pub struct Player {
    pub account: u64,
    pub game_account: u64,
    pub battle_tag: String,
    pub name: String,
}

#[derive(Clone, Copy)]
pub struct Clock {
    pub server_epoch: u32,
    pub wall_millis: u64,
}

pub struct RpcSession {
    token: u32,
    listener_ids: HashMap<u32, u32>,
    store: Arc<TicketStore>,
    issued: Option<IssuedTicket>,
    dev_name_in_key: bool,
}

impl Default for RpcSession {
    fn default() -> Self {
        Self::new()
    }
}

impl RpcSession {
    pub fn new() -> Self {
        Self::with_store(Arc::new(TicketStore::new()))
    }

    pub fn with_store(store: Arc<TicketStore>) -> Self {
        Self {
            token: 0x4000_0000,
            listener_ids: HashMap::new(),
            store,
            issued: None,
            dev_name_in_key: false,
        }
    }

    /// Opt-in development compatibility mode: emit `bnet_session_key::session_key`
    /// (account-name marker) in `OnLogonComplete` instead of the random ticket key.
    /// Disabled by default.
    pub fn with_dev_name_in_key(mut self, enabled: bool) -> Self {
        self.dev_name_in_key = enabled;
        self
    }

    pub fn store(&self) -> &Arc<TicketStore> {
        &self.store
    }

    pub fn issued_ticket(&self) -> Option<&IssuedTicket> {
        self.issued.as_ref()
    }

    /// Produce the response frames in send order for one request.
    pub fn dispatch(
        &mut self,
        protocol: &Protocol,
        data: &[u8],
        lobby: SocketAddrV4,
        clock: Clock,
        player: impl FnOnce() -> Player,
    ) -> RpcResult<Vec<Vec<u8>>> {
        let (header, body) = protocol.decode_frame(data)?;
        let service = u32_field(&header, "service_hash")?;
        let method = u32_field(&header, "method_id")?;
        let token = u32_field(&header, "token")?;
        let body = match (service, method) {
            (protocol::CONNECTION_HASH, protocol::CONNECT) => {
                self.connect(protocol, body, clock)?
            }
            (protocol::CONNECTION_HASH, protocol::KEEP_ALIVE | protocol::ECHO) => Vec::new(),
            (protocol::AUTH_SERVER_HASH, protocol::LOGON) => {
                protocol.decode_message(protocol::LOGON_REQUEST, body)?;
                let player = player();
                let ticket = self.store.issue(&player.name, &lobby.to_string())?;
                let key_bytes = if self.dev_name_in_key {
                    Vec::from(session_key(&player.name)?)
                } else {
                    ticket.session_key.to_vec()
                };
                let response = respond(protocol, token, &[])?;
                let result = logon_result(protocol, player, key_bytes)?;
                self.issued = Some(ticket);
                let notification = self.notify(
                    protocol,
                    protocol::AUTH_CLIENT_HASH,
                    protocol::ON_LOGON_COMPLETE,
                    &result,
                )?;
                return Ok(vec![response, notification]);
            }
            (protocol::GAME_UTILITIES_HASH, protocol::PROCESS_TASK) => {
                protocol.decode_message(protocol::PROCESS_TASK_REQUEST, body)?;
                let issued = self.issued.as_ref().ok_or(TicketError::UnknownTicket)?;
                let info = ReferralInfo::from_ticket(issued, lobby)?;
                referral(protocol, &info)?
            }
            (
                protocol::AUTH_SERVER_HASH | protocol::GAME_UTILITIES_HASH | protocol::ACCOUNT_HASH,
                _,
            ) => Vec::new(),
            _ => return Ok(Vec::new()),
        };
        Ok(vec![respond(protocol, token, &body)?])
    }

    fn connect(&mut self, protocol: &Protocol, data: &[u8], clock: Clock) -> RpcResult<Vec<u8>> {
        let request = protocol.decode_message(protocol::CONNECT_REQUEST, data)?;
        let bind_field = field(&request, "bind_request")?;
        let bind = bind_field
            .as_message()
            .ok_or_else(|| invalid_field("bind_request"))?;
        let imported_field = field(bind, "imported_service")?;
        let imported = imported_field
            .as_list()
            .ok_or_else(|| invalid_field("imported_service"))?;
        let exported_field = field(bind, "exported_service")?;
        let exported = exported_field
            .as_list()
            .ok_or_else(|| invalid_field("exported_service"))?;

        let mut response = protocol.new_message(protocol::CONNECT_RESPONSE)?;
        let server_id = message(
            protocol,
            "bgs.protocol.ProcessId",
            [
                ("label", Value::U32(0)),
                ("epoch", Value::U32(clock.server_epoch)),
            ],
        )?;
        response.try_set_field_by_name("server_id", Value::Message(server_id))?;
        if request.has_field_by_name("client_id") {
            response
                .try_set_field_by_name("client_id", field(&request, "client_id")?.into_owned())?;
        }
        if !imported.is_empty() {
            let ids = (1..=u32::try_from(imported.len())?)
                .map(Value::U32)
                .collect();
            let bind = message(
                protocol,
                "bgs.protocol.connection.v1.BindResponse",
                [("imported_service_id", Value::List(ids))],
            )?;
            response.try_set_field_by_name("bind_response", Value::Message(bind))?;
        }
        response.try_set_field_by_name("server_time", Value::U64(clock.wall_millis))?;
        response.try_set_field_by_name(
            "use_bindless_rpc",
            field(&request, "use_bindless_rpc")?.into_owned(),
        )?;
        let encoded = protocol::encode_message(&response)?;
        let listeners = exported
            .iter()
            .map(|value| {
                let service = value
                    .as_message()
                    .ok_or_else(|| invalid_field("exported_service"))?;
                Ok((u32_field(service, "hash")?, u32_field(service, "id")?))
            })
            .collect::<io::Result<Vec<_>>>()?;
        self.listener_ids.extend(listeners);
        Ok(encoded)
    }

    fn notify(
        &mut self,
        protocol: &Protocol,
        hash: u32,
        method: u32,
        body: &[u8],
    ) -> RpcResult<Vec<u8>> {
        let mut header = protocol.new_header();
        let token = self.token.wrapping_add(1);
        header.try_set_field_by_name(
            "service_id",
            Value::U32(*self.listener_ids.get(&hash).unwrap_or(&0)),
        )?;
        header.try_set_field_by_name("service_hash", Value::U32(hash))?;
        header.try_set_field_by_name("method_id", Value::U32(method))?;
        header.try_set_field_by_name("token", Value::U32(token))?;
        let frame = protocol.encode_frame(&mut header, body)?;
        self.token = token;
        Ok(frame)
    }
}

fn invalid_field(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("unexpected Battle.net field {name}"),
    )
}

fn field<'a>(message: &'a DynamicMessage, name: &str) -> io::Result<Cow<'a, Value>> {
    message
        .get_field_by_name(name)
        .ok_or_else(|| invalid_field(name))
}

fn u32_field(message: &DynamicMessage, name: &str) -> io::Result<u32> {
    field(message, name)?
        .as_u32()
        .ok_or_else(|| invalid_field(name))
}

fn message<const N: usize>(
    protocol: &Protocol,
    name: &str,
    fields: [(&str, Value); N],
) -> RpcResult<DynamicMessage> {
    let mut message = protocol.new_message(name)?;
    for (name, value) in fields {
        message.try_set_field_by_name(name, value)?;
    }
    Ok(message)
}

fn respond(protocol: &Protocol, token: u32, body: &[u8]) -> RpcResult<Vec<u8>> {
    let mut header = protocol.new_header();
    header.try_set_field_by_name("service_id", Value::U32(RESPONSE_SERVICE_ID))?;
    header.try_set_field_by_name("method_id", Value::U32(0))?;
    header.try_set_field_by_name("token", Value::U32(token))?;
    header.try_set_field_by_name("status", Value::U32(0))?;
    Ok(protocol.encode_frame(&mut header, body)?)
}

fn logon_result(protocol: &Protocol, player: Player, session_key: Vec<u8>) -> RpcResult<Vec<u8>> {
    let account = message(
        protocol,
        "bgs.protocol.EntityId",
        [
            ("high", Value::U64(ACCOUNT_HIGH)),
            ("low", Value::U64(player.account)),
        ],
    )?;
    let game_account = message(
        protocol,
        "bgs.protocol.EntityId",
        [
            ("high", Value::U64(GAME_ACCOUNT_HIGH)),
            ("low", Value::U64(player.game_account)),
        ],
    )?;
    let email = derive_local_email(&player.name);
    let logon = message(
        protocol,
        protocol::LOGON_RESULT,
        [
            ("error_code", Value::U32(0)),
            ("account_id", Value::Message(account)),
            (
                "game_account_id",
                Value::List(vec![Value::Message(game_account)]),
            ),
            ("email", Value::String(email)),
            ("available_region", Value::List(vec![Value::U32(1)])),
            ("connected_region", Value::U32(1)),
            ("battle_tag", Value::String(player.battle_tag)),
            ("geoip_country", Value::String("US".into())),
            ("session_key", Value::Bytes(session_key.into())),
            ("restricted_mode", Value::Bool(false)),
        ],
    )?;
    Ok(protocol::encode_message(&logon)?)
}

fn referral(protocol: &Protocol, info: &ReferralInfo) -> RpcResult<Vec<u8>> {
    validate_referral_info(info)?;
    let attributes = [
        (
            "response_type",
            "string_value",
            Value::String(REFERRAL_RESPONSE_TYPE.into()),
        ),
        (
            "k0",
            "blob_value",
            Value::Bytes(info.keys[0].to_vec().into()),
        ),
        (
            "k1",
            "blob_value",
            Value::Bytes(info.keys[1].to_vec().into()),
        ),
        (
            "k2",
            "blob_value",
            Value::Bytes(info.keys[2].to_vec().into()),
        ),
        (
            "k3",
            "blob_value",
            Value::Bytes(info.keys[3].to_vec().into()),
        ),
        ("cid", "uint_value", Value::U64(info.cid)),
        (
            "hostv4",
            "string_value",
            Value::String(info.hostv4.to_string()),
        ),
    ];
    let result = attributes
        .into_iter()
        .map(|(name, kind, value)| {
            let value = message(protocol, "bgs.protocol.v2.Variant", [(kind, value)])?;
            Ok(Value::Message(message(
                protocol,
                "bgs.protocol.v2.Attribute",
                [
                    ("name", Value::String(name.into())),
                    ("value", Value::Message(value)),
                ],
            )?))
        })
        .collect::<RpcResult<Vec<_>>>()?;
    let response = message(
        protocol,
        protocol::PROCESS_TASK_RESPONSE,
        [("result", Value::List(result))],
    )?;
    Ok(protocol::encode_message(&response)?)
}

/// Decode and strictly validate the seven `ReferralInfo` attributes from an
/// encoded `ProcessTaskResponse` protobuf body.
pub fn decode_referral_response(protocol: &Protocol, body: &[u8]) -> RpcResult<ReferralInfo> {
    let response = protocol.decode_message(protocol::PROCESS_TASK_RESPONSE, body)?;
    let result_field = field(&response, "result")?;
    let list = result_field
        .as_list()
        .ok_or_else(|| invalid_field("result"))?;
    let mut owned: Vec<(String, OwnedAttrValue)> = Vec::with_capacity(list.len());
    for item in list {
        let attr = item.as_message().ok_or_else(|| invalid_field("result"))?;
        let name = field(attr, "name")?
            .as_str()
            .ok_or_else(|| invalid_field("name"))?
            .to_owned();
        let variant_field = field(attr, "value")?;
        let variant = variant_field
            .as_message()
            .ok_or_else(|| invalid_field("value"))?;
        let value = extract_single_variant(variant)?;
        owned.push((name, value));
    }
    let borrowed: Vec<(&str, ReferralAttrValue<'_>)> = owned
        .iter()
        .map(|(name, value)| {
            let attr_value = match value {
                OwnedAttrValue::Text(s) => ReferralAttrValue::Text(s.as_str()),
                OwnedAttrValue::Blob(b) => ReferralAttrValue::Blob(b.as_slice()),
                OwnedAttrValue::Uint(v) => ReferralAttrValue::Uint(*v),
            };
            (name.as_str(), attr_value)
        })
        .collect();
    Ok(validate_referral_attrs(&borrowed)?)
}

enum OwnedAttrValue {
    Text(String),
    Blob(Vec<u8>),
    Uint(u64),
}

fn extract_single_variant(variant: &DynamicMessage) -> RpcResult<OwnedAttrValue> {
    let mut set_fields = variant.fields();
    let Some((descriptor, value)) = set_fields.next() else {
        return Err(TicketError::InvalidReferral("empty Variant attribute".into()).into());
    };
    if set_fields.next().is_some() {
        return Err(
            TicketError::InvalidReferral("Variant has multiple fields populated".into()).into(),
        );
    }
    match (descriptor.name(), value) {
        ("string_value", Value::String(s)) => Ok(OwnedAttrValue::Text(s.clone())),
        ("blob_value", Value::Bytes(b)) => Ok(OwnedAttrValue::Blob(b.to_vec())),
        ("uint_value", Value::U64(v)) => Ok(OwnedAttrValue::Uint(*v)),
        (other, _) => {
            Err(TicketError::InvalidReferral(format!("unsupported Variant field {other}")).into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn request(protocol: &Protocol, hash: u32, token: u32, body: &[u8]) -> Vec<u8> {
        let mut header = protocol.new_header();
        for (name, value) in [
            ("service_id", 0),
            ("service_hash", hash),
            ("method_id", 1),
            ("token", token),
        ] {
            header
                .try_set_field_by_name(name, Value::U32(value))
                .unwrap();
        }
        protocol.encode_frame(&mut header, body).unwrap()
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the separately prepared Battle.net descriptor set"]
    fn connect_logon_and_referral_match_the_python_rpc_frames() {
        let path = std::env::var_os("ORPHEUS_BNET_DESCRIPTORS")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("ORPHEUS_RUNTIME_DIR")
                    .map(|dir| std::path::PathBuf::from(dir).join("bnet/descriptors.pb"))
            })
            .expect(
                "set ORPHEUS_BNET_DESCRIPTORS or ORPHEUS_RUNTIME_DIR to the prepared descriptor set",
            );
        let protocol = Protocol::load(path).unwrap();
        let clock = Clock {
            server_epoch: 42,
            wall_millis: 1_700_000_000_123,
        };
        let lobby = "127.0.0.1:3724".parse().unwrap();
        let client_id = message(
            &protocol,
            "bgs.protocol.ProcessId",
            [("label", Value::U32(3)), ("epoch", Value::U32(7))],
        )
        .unwrap();
        let listener = message(
            &protocol,
            "bgs.protocol.connection.v1.BoundService",
            [
                ("hash", Value::U32(protocol::AUTH_CLIENT_HASH)),
                ("id", Value::U32(9)),
            ],
        )
        .unwrap();
        let bind = message(
            &protocol,
            "bgs.protocol.connection.v1.BindRequest",
            [
                (
                    "imported_service",
                    Value::List(vec![Value::Message(listener.clone())]),
                ),
                (
                    "exported_service",
                    Value::List(vec![Value::Message(listener)]),
                ),
            ],
        )
        .unwrap();
        let connect = message(
            &protocol,
            protocol::CONNECT_REQUEST,
            [
                ("client_id", Value::Message(client_id)),
                ("bind_request", Value::Message(bind)),
                ("use_bindless_rpc", Value::Bool(true)),
            ],
        )
        .unwrap();
        let mut session = RpcSession::new();
        let mut frames = session
            .dispatch(
                &protocol,
                &request(
                    &protocol,
                    protocol::CONNECTION_HASH,
                    10,
                    &protocol::encode_message(&connect).unwrap(),
                ),
                lobby,
                clock,
                || panic!("connect must not select an account"),
            )
            .unwrap();
        frames.extend(
            session
                .dispatch(
                    &protocol,
                    &request(&protocol, protocol::AUTH_SERVER_HASH, 11, &[]),
                    lobby,
                    clock,
                    || Player {
                        account: 0x1234_5678,
                        game_account: 0x2345_6789,
                        battle_tag: "Test#1234".into(),
                        name: "Test".into(),
                    },
                )
                .unwrap(),
        );
        frames.extend(
            session
                .dispatch(
                    &protocol,
                    &request(&protocol, protocol::GAME_UTILITIES_HASH, 12, &[]),
                    lobby,
                    clock,
                    || panic!("referral must not select an account"),
                )
                .unwrap(),
        );
        let digests: Vec<_> = frames
            .iter()
            .map(|frame| format!("{:x}", Sha256::digest(frame)))
            .collect();
        assert_eq!(digests.len(), 4);
        assert_eq!(
            &digests[..2],
            [
                "90d0eac714a8288ad7c4a8f7890879f25bddd16647f886b3db7615273d66ac25",
                "f09791df7941d5e4a654f0b9431c39dff64e8341a7b732c2355752117d4e7ea9",
            ]
        );
        // Frames 2 and 3 carry F-B24 CSPRNG rotating session keys and derived local email;
        // assert non-empty frames, absence of static player@localhost, and rotation per session.
        for frame in &frames[2..] {
            assert!(!frame.is_empty());
            assert!(
                !frame
                    .windows(b"player@localhost".len())
                    .any(|w| w == b"player@localhost")
            );
        }
        let mut session2 = RpcSession::new();
        let _ = session2
            .dispatch(
                &protocol,
                &request(
                    &protocol,
                    protocol::CONNECTION_HASH,
                    10,
                    &protocol::encode_message(&connect).unwrap(),
                ),
                lobby,
                clock,
                || panic!("connect must not select an account"),
            )
            .unwrap();
        let mut frames2 = session2
            .dispatch(
                &protocol,
                &request(&protocol, protocol::AUTH_SERVER_HASH, 11, &[]),
                lobby,
                clock,
                || Player {
                    account: 0x1234_5678,
                    game_account: 0x2345_6789,
                    battle_tag: "Test#1234".into(),
                    name: "Test".into(),
                },
            )
            .unwrap();
        frames2.extend(
            session2
                .dispatch(
                    &protocol,
                    &request(&protocol, protocol::GAME_UTILITIES_HASH, 12, &[]),
                    lobby,
                    clock,
                    || panic!("referral must not select an account"),
                )
                .unwrap(),
        );
        assert_eq!(frames2.len(), 3);
        let d2: Vec<_> = frames2
            .iter()
            .map(|frame| format!("{:x}", Sha256::digest(frame)))
            .collect();
        assert_ne!(
            d2[1], digests[2],
            "logon session key must rotate per session"
        );
        assert_ne!(
            d2[2], digests[3],
            "referral ticket key must rotate per session"
        );
    }
}
