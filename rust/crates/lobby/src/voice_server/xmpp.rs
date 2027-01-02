//! XMPP signaling server for the built-in voice server.
//!
//! Provenance: adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`,
//! commit `45b5c2ce`), `internal/voiceserver/xmpp.go`.
//! Supports SASL PLAIN token authentication, bind/session/ping/roster/blocklist IQs,
//! XEP-0045 MUC joins with replay-protected join tokens and leave/kick token voiding,
//! and `urn:vivox:muc` invite SDP negotiation backed by `MediaRelay`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;

use crate::voice_server::media::{MediaError, MediaRelay, VoiceChannelKind, answer_sdp};
use crate::voice_server::token::{
    REPLAY_MIN_TOTAL, REPLAY_PER_CALL, REPLAY_PER_USER, ReplaySet, TOKEN_SKEW, TokenClaims,
    TokenError, TokenSigner, sip_node, verify_token,
};

pub const NS_STREAM: &str = "http://etherx.jabber.org/streams";
pub const NS_SASL: &str = "urn:ietf:params:xml:ns:xmpp-sasl";
pub const NS_BIND: &str = "urn:ietf:params:xml:ns:xmpp-bind";
pub const NS_SESSION: &str = "urn:ietf:params:xml:ns:xmpp-session";
pub const NS_SM: &str = "urn:xmpp:sm:3";
pub const NS_PING: &str = "urn:xmpp:ping";
pub const NS_ROSTER: &str = "jabber:iq:roster";
pub const NS_BLOCK: &str = "urn:xmpp:blocking";
pub const NS_MUC: &str = "http://jabber.org/protocol/muc";
pub const NS_MUC_USER: &str = "http://jabber.org/protocol/muc#user";
pub const NS_VIVOX: &str = "urn:vivox:muc";
pub const NS_STANZAS: &str = "urn:ietf:params:xml:ns:xmpp-stanzas";

/// Maximum rooms a single XMPP connection may join simultaneously.
pub const MAX_ROOMS_PER_CONN: usize = 8;
/// Maximum byte length of a room bare JID.
pub const MAX_ROOM_BYTES: usize = 256;
/// Maximum byte length of a MUC nick.
pub const MAX_NICK_BYTES: usize = 128;

/// Errors returned by XMPP signaling operations.
#[derive(Debug)]
pub enum XmppError {
    SessionNotFound,
    AlreadyAuthenticated,
    NotAuthenticated,
    NotBound,
    InvalidAuth(&'static str),
    Token(TokenError),
    RoomLimit(usize),
    InvalidRoom(&'static str),
    NickConflict,
    RoomNotJoined,
    VoidedToken,
    Media(MediaError),
}

impl fmt::Display for XmppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SessionNotFound => f.write_str("voice XMPP session not found"),
            Self::AlreadyAuthenticated => f.write_str("already logged in"),
            Self::NotAuthenticated => f.write_str("not authenticated"),
            Self::NotBound => f.write_str("resource not bound"),
            Self::InvalidAuth(msg) => write!(f, "invalid SASL PLAIN payload: {msg}"),
            Self::Token(err) => write!(f, "token rejected: {err}"),
            Self::RoomLimit(n) => write!(f, "{n} rooms already joined"),
            Self::InvalidRoom(msg) => write!(f, "invalid room: {msg}"),
            Self::NickConflict => f.write_str("nick is held by another user"),
            Self::RoomNotJoined => f.write_str("room is not joined"),
            Self::VoidedToken => f.write_str("token signed before leave or kick"),
            Self::Media(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for XmppError {}

impl From<TokenError> for XmppError {
    fn from(value: TokenError) -> Self {
        Self::Token(value)
    }
}

impl From<MediaError> for XmppError {
    fn from(value: MediaError) -> Self {
        Self::Media(value)
    }
}

/// Escape text or attribute values for XML output.
pub fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Joined room entry tracked per XMPP session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinedRoom {
    pub nick: String,
    pub kind: VoiceChannelKind,
}

/// Signaling state for a single authenticated or pre-auth XMPP connection.
#[derive(Clone, Debug)]
pub struct XmppSession {
    pub id: String,
    pub ip: IpAddr,
    pub authed: bool,
    pub user_node: String,
    pub jid: String,
    pub joined: BTreeMap<String, JoinedRoom>,
    pub legs: BTreeMap<String, (String, u16)>,
}

/// Successful result of a `urn:vivox:muc` SDP invite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteAnswer {
    pub call_id: String,
    pub media_port: u16,
    pub sdp_answer: String,
    pub iq_xml: String,
}

/// Result of a successful MUC join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinResponse {
    pub room: String,
    pub nick: String,
    pub created: bool,
    pub stanzas: Vec<String>,
}

/// Self-contained XMPP signaling + token replay/voiding + UDP media coordinator.
pub struct XmppServer {
    signer: TokenSigner,
    public_ip: String,
    replay: ReplaySet,
    voided: BTreeMap<(String, String), i64>,
    sessions: BTreeMap<String, XmppSession>,
    rooms: BTreeMap<String, BTreeMap<String, String>>,
    next_sdp_id: u32,
    pub media: MediaRelay,
}

impl XmppServer {
    pub fn new(
        signer: TokenSigner,
        public_ip: impl Into<String>,
        calls_per_ip: usize,
        media_port_count: usize,
        media: MediaRelay,
    ) -> Self {
        let replay = ReplaySet::new(
            REPLAY_PER_USER,
            REPLAY_PER_CALL.saturating_mul(calls_per_ip.max(1)),
            REPLAY_MIN_TOTAL.max(REPLAY_PER_CALL.saturating_mul(media_port_count.max(1))),
        );
        Self {
            signer,
            public_ip: public_ip.into(),
            replay,
            voided: BTreeMap::new(),
            sessions: BTreeMap::new(),
            rooms: BTreeMap::new(),
            next_sdp_id: 1,
            media,
        }
    }

    pub fn signer(&self) -> &TokenSigner {
        &self.signer
    }

    pub fn session(&self, session_id: &str) -> Option<&XmppSession> {
        self.sessions.get(session_id)
    }

    pub fn room_member_count(&self, room: &str) -> usize {
        self.rooms.get(room).map_or(0, BTreeMap::len)
    }

    pub fn is_in_room(&self, session_id: &str, room: &str) -> bool {
        self.sessions
            .get(session_id)
            .is_some_and(|s| s.joined.contains_key(room))
    }

    pub fn open_session(&mut self, session_id: impl Into<String>, ip: IpAddr) {
        let id = session_id.into();
        self.sessions.insert(
            id.clone(),
            XmppSession {
                id,
                ip,
                authed: false,
                user_node: String::new(),
                jid: String::new(),
                joined: BTreeMap::new(),
                legs: BTreeMap::new(),
            },
        );
    }

    /// Authenticate a session using SASL PLAIN fields `(authcid, token)`.
    pub fn authenticate_plain(
        &mut self,
        session_id: &str,
        authcid: &str,
        token: &str,
        now_unix: i64,
    ) -> Result<String, XmppError> {
        let ip_str = {
            let session = self
                .sessions
                .get(session_id)
                .ok_or(XmppError::SessionNotFound)?;
            if session.authed {
                return Err(XmppError::AlreadyAuthenticated);
            }
            session.ip.to_string()
        };

        let claims = verify_token(token, self.signer.key(), self.signer.issuer(), now_unix)?;
        if claims.action != "login" {
            return Err(XmppError::InvalidAuth("token action is not login"));
        }
        let from_node =
            sip_node(&claims.from).ok_or(XmppError::InvalidAuth("token f URI does not parse"))?;
        if from_node != authcid {
            return Err(XmppError::InvalidAuth(
                "authcid does not match token f node",
            ));
        }
        self.replay
            .use_token(&claims, from_node, &ip_str, now_unix)?;

        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or(XmppError::SessionNotFound)?;
        session.authed = true;
        session.user_node = from_node.to_string();
        Ok(format!("<success xmlns='{NS_SASL}'/>"))
    }

    /// Bind an XMPP resource for an authenticated session.
    pub fn bind_resource(
        &mut self,
        session_id: &str,
        iq_id: &str,
        resource: &str,
    ) -> Result<String, XmppError> {
        let domain = self.signer.domain().to_string();
        let session = self
            .sessions
            .get_mut(session_id)
            .ok_or(XmppError::SessionNotFound)?;
        if !session.authed {
            return Err(XmppError::NotAuthenticated);
        }
        let res = if resource.is_empty() {
            "voice"
        } else {
            resource
        };
        session.jid = format!("{}@{domain}/{res}", session.user_node);
        Ok(format!(
            "<iq type='result' id='{}'><bind xmlns='{NS_BIND}'><jid>{}</jid></bind></iq>",
            xml_escape(iq_id),
            xml_escape(&session.jid)
        ))
    }

    /// Join a MUC voice room using a signed `join` or `join_muted` token.
    pub fn join_room(
        &mut self,
        session_id: &str,
        room: &str,
        requested_nick: &str,
        kind: VoiceChannelKind,
        join_token: &str,
        now_unix: i64,
    ) -> Result<JoinResponse, XmppError> {
        let expected_domain = format!("muc.{}", self.signer.domain());
        let (local, room_domain) = room
            .split_once('@')
            .ok_or(XmppError::InvalidRoom("missing @domain"))?;
        if room.len() > MAX_ROOM_BYTES {
            return Err(XmppError::InvalidRoom("room JID too long"));
        }
        if room_domain != expected_domain {
            return Err(XmppError::InvalidRoom("room is on wrong MUC domain"));
        }

        let (user_node, user_jid, ip_str, joined_count) = {
            let s = self
                .sessions
                .get(session_id)
                .ok_or(XmppError::SessionNotFound)?;
            if !s.authed {
                return Err(XmppError::NotAuthenticated);
            }
            if s.jid.is_empty() {
                return Err(XmppError::NotBound);
            }
            (
                s.user_node.clone(),
                s.jid.clone(),
                s.ip.to_string(),
                s.joined.len(),
            )
        };

        let nick = if requested_nick.is_empty() {
            user_node.as_str()
        } else {
            requested_nick
        };
        if nick.len() > MAX_NICK_BYTES {
            return Err(XmppError::InvalidRoom("nick too long"));
        }
        if joined_count >= MAX_ROOMS_PER_CONN {
            return Err(XmppError::RoomLimit(joined_count));
        }

        let claims = verify_token(
            join_token,
            self.signer.key(),
            self.signer.issuer(),
            now_unix,
        )?;
        self.validate_join_claims(&claims, &user_node, local)?;
        if self.is_voided(&claims, &user_node, local) {
            return Err(XmppError::VoidedToken);
        }
        self.replay
            .use_token(&claims, &user_node, &ip_str, now_unix)?;

        if let Some(occupants) = self.rooms.get(room) {
            if let Some(existing_sid) = occupants.get(nick) {
                if existing_sid != session_id {
                    let same_user = self
                        .sessions
                        .get(existing_sid)
                        .is_some_and(|s| s.user_node == user_node);
                    if !same_user {
                        return Err(XmppError::NickConflict);
                    }
                }
            }
        }

        let created = !self.rooms.contains_key(room);
        self.rooms
            .entry(room.to_string())
            .or_default()
            .insert(nick.to_string(), session_id.to_string());
        if let Some(s) = self.sessions.get_mut(session_id) {
            s.joined.insert(
                room.to_string(),
                JoinedRoom {
                    nick: nick.to_string(),
                    kind,
                },
            );
        }

        if claims.action == "join_muted" && kind.is_team_or_match() {
            self.media.gate.set_team_self_muted(&user_node, true);
        }

        let status = if created {
            "<status code='110'/><status code='100'/><status code='201'/>"
        } else {
            "<status code='110'/><status code='100'/>"
        };
        let self_presence = format!(
            "<presence from='{}/{}' to='{}'><x xmlns='{NS_MUC_USER}'><item affiliation='none' jid='{}' role='participant'/>{status}</x></presence>",
            xml_escape(room),
            xml_escape(nick),
            xml_escape(&user_jid),
            xml_escape(&user_jid)
        );
        let subject = format!(
            "<message type='groupchat' from='{}' to='{}'><subject/><body/></message>",
            xml_escape(room),
            xml_escape(&user_jid)
        );

        Ok(JoinResponse {
            room: room.to_string(),
            nick: nick.to_string(),
            created,
            stanzas: vec![self_presence, subject],
        })
    }

    fn validate_join_claims(
        &self,
        claims: &TokenClaims,
        user_node: &str,
        room_local: &str,
    ) -> Result<(), XmppError> {
        if claims.action != "join" && claims.action != "join_muted" {
            return Err(XmppError::InvalidAuth("token action is not join"));
        }
        let from_node =
            sip_node(&claims.from).ok_or(XmppError::InvalidAuth("token f URI does not parse"))?;
        if from_node != user_node {
            return Err(XmppError::InvalidAuth("token f names another user"));
        }
        let to_node =
            sip_node(&claims.to).ok_or(XmppError::InvalidAuth("token t URI does not parse"))?;
        if to_node != room_local {
            return Err(XmppError::InvalidAuth("token t names another room"));
        }
        Ok(())
    }

    /// Negotiate a `urn:vivox:muc` SDP invite and open a UDP media leg.
    pub fn invite(
        &mut self,
        session_id: &str,
        iq_id: &str,
        room: &str,
        call_id: &str,
        sdp_offer: &str,
    ) -> Result<InviteAnswer, XmppError> {
        let (user_node, resource, ip, kind, old_port) = {
            let s = self
                .sessions
                .get(session_id)
                .ok_or(XmppError::SessionNotFound)?;
            let Some(joined) = s.joined.get(room) else {
                return Err(XmppError::RoomNotJoined);
            };
            let res = s.jid.split_once('/').map(|(_, r)| r).unwrap_or("voice");
            let old = s.legs.get(call_id).map(|(_, p)| *p);
            (s.user_node.clone(), res.to_string(), s.ip, joined.kind, old)
        };

        if let Some(port) = old_port {
            self.media.close_leg(port);
        }

        let port = self
            .media
            .open_leg(call_id, room, kind, &user_node, &resource, ip)?;
        let sdp_id = self.next_sdp_id;
        self.next_sdp_id = self.next_sdp_id.wrapping_add(1).max(1);

        let sdp_answer = match answer_sdp(sdp_offer, &self.public_ip, port, sdp_id) {
            Ok(ans) => ans,
            Err(err) => {
                self.media.close_leg(port);
                return Err(XmppError::Media(err));
            }
        };

        if let Some(s) = self.sessions.get_mut(session_id) {
            s.legs.insert(call_id.to_string(), (room.to_string(), port));
        }

        let iq_xml = format!(
            "<iq type='result' id='{}' from='{}'><invite xmlns='{NS_VIVOX}' callid='{}'>{}</invite></iq>",
            xml_escape(iq_id),
            xml_escape(room),
            xml_escape(call_id),
            xml_escape(&sdp_answer)
        );
        Ok(InviteAnswer {
            call_id: call_id.to_string(),
            media_port: port,
            sdp_answer,
            iq_xml,
        })
    }

    /// Leave a single room from one session, closing all of its forwarding legs in that room.
    pub fn leave_session_room(&mut self, session_id: &str, room: &str) -> bool {
        let (nick, legs_to_close) = {
            let Some(s) = self.sessions.get_mut(session_id) else {
                return false;
            };
            let Some(joined) = s.joined.remove(room) else {
                return false;
            };
            let call_ids: Vec<String> = s
                .legs
                .iter()
                .filter_map(|(cid, (r, _))| (r == room).then_some(cid.clone()))
                .collect();
            let mut ports = Vec::with_capacity(call_ids.len());
            for cid in call_ids {
                if let Some((_, port)) = s.legs.remove(&cid) {
                    ports.push(port);
                }
            }
            (joined.nick, ports)
        };

        for port in legs_to_close {
            self.media.close_leg(port);
        }

        if let Some(occupants) = self.rooms.get_mut(room) {
            if occupants.get(&nick).is_some_and(|sid| sid == session_id) {
                occupants.remove(&nick);
            }
            if occupants.is_empty() {
                self.rooms.remove(room);
            }
        }
        true
    }

    /// Void previously signed join tokens for `(user, channel)` and remove all of `user`'s
    /// sessions and forwarding legs from that room.
    ///
    /// Returns the number of session-room memberships removed.
    pub fn leave_user_channel(&mut self, user: &str, channel: &str, now_unix: i64) -> usize {
        let user_node = self.signer.user_node(user);
        let local = self.signer.channel_local(channel);
        self.void_tokens(&user_node, &local, now_unix);

        let room = format!("{local}@muc.{}", self.signer.domain());
        let session_ids: Vec<String> = self
            .sessions
            .iter()
            .filter_map(|(sid, s)| {
                (s.user_node == user_node && s.joined.contains_key(&room)).then_some(sid.clone())
            })
            .collect();

        let mut removed = 0usize;
        for sid in session_ids {
            if self.leave_session_room(&sid, &room) {
                removed += 1;
            }
        }
        let _extra_closed = self.media.close_user_room_legs(&user_node, &room);
        removed
    }

    /// Kick `user` from `channel`, voiding previously signed join tokens and tearing down legs.
    pub fn kick_user_channel(&mut self, user: &str, channel: &str, now_unix: i64) -> usize {
        self.leave_user_channel(user, channel, now_unix)
    }

    /// Disconnect a session, cleaning up every joined room and every forwarding leg.
    pub fn disconnect(&mut self, session_id: &str) -> bool {
        let rooms: Vec<String> = match self.sessions.get(session_id) {
            Some(s) => s.joined.keys().cloned().collect(),
            None => return false,
        };
        for room in rooms {
            self.leave_session_room(session_id, &room);
        }
        let remaining_ports: Vec<u16> = self
            .sessions
            .remove(session_id)
            .map(|s| s.legs.into_values().map(|(_, p)| p).collect())
            .unwrap_or_default();
        for port in remaining_ports {
            self.media.close_leg(port);
        }
        true
    }

    /// Collect the `user_node`s currently present in `room`.
    pub fn room_users(&self, room: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        if let Some(occupants) = self.rooms.get(room) {
            for sid in occupants.values() {
                if let Some(s) = self.sessions.get(sid) {
                    out.insert(s.user_node.clone());
                }
            }
        }
        out
    }

    fn void_tokens(&mut self, user_node: &str, room_local: &str, now_unix: i64) {
        let ttl = self.signer.token_seconds() as i64;
        if ttl <= 0 {
            return;
        }
        let skew = TOKEN_SKEW.as_secs() as i64;
        self.voided
            .retain(|_, exp| now_unix <= exp.saturating_add(skew));
        self.voided.insert(
            (user_node.to_string(), room_local.to_string()),
            now_unix.saturating_add(ttl),
        );
    }

    pub fn is_voided(&self, claims: &TokenClaims, user_node: &str, room_local: &str) -> bool {
        self.voided
            .get(&(user_node.to_string(), room_local.to_string()))
            .is_some_and(|&void_exp| claims.expires <= void_exp)
    }

    /// Number of currently tracked live tokens in `ReplaySet`.
    pub fn replay_len(&self) -> usize {
        self.replay.len()
    }
}
