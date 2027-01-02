//! Standalone built-in voice server (XMPP signaling + signed tokens + SDP/UDP relay).
//!
//! # Provenance & Comparison (`F-B29` / `CMP-B29`)
//! - Reference: OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`),
//!   `internal/voiceserver/{server,xmpp,media,token}.go` and `internal/voice/voice.go`.
//! - Retained from EURYDICE (`F-B07`): logical `Team` / `Match` / `Group` channel
//!   taxonomy and mute/deafen semantics from `VoiceChatRouter` (kept decoupled from
//!   `orpheus-sim` to preserve the `orpheus-lobby` crate DAG boundary).
//! - Adopted from OpenWatch: Vivox-compatible HMAC-SHA256 access tokens with
//!   monotonic `vxi` serials and `ReplaySet` caps, leave/kick token voiding,
//!   XEP-0045 MUC signaling state, SDP answer formatting, and source-IP + SSRC
//!   latched UDP voice frame forwarding with roster/keepalive frame encoding.
//! - Intentionally simplified: in-process state-machine coordinator with real
//!   non-blocking `std::net::UdpSocket` forwarding (no background goroutine/thread
//!   leak risk, no extra Cargo dependencies, `#![forbid(unsafe_code)]`).

pub mod media;
pub mod token;
pub mod xmpp;

use std::net::Ipv4Addr;

pub use media::{
    CALLS_PER_ACCOUNT, DEFAULT_CALLS_PER_ADDRESS, DEFAULT_MEDIA_FIRST, DEFAULT_MEDIA_LAST,
    FLAG_KEEPALIVE, FLAG_ROSTER, FLAG_SPEAKING, FLAG_UNVOICED, FRAME_FROM_CLIENT,
    FRAME_FROM_SERVER, FRAME_HEAD, FRAME_TYPE_KEEPALIVE, FRAME_TYPE_ROSTER, FRAME_TYPE_SENDER,
    LegStats, MAX_DATAGRAM, MAX_MEDIA_PORTS, MediaError, MediaLeg, MediaRelay, PACKET_MOST,
    PT_PING, PT_VOICE, ROSTER_CODECS, ROSTER_MOST, RTP_HEAD, RosterMember, SLOT_STAMP,
    VoiceChannelKind, VoiceGate, answer_sdp, build_client_voice_packet, build_keepalive_frame,
    build_roster_frames, build_rtp_packet, mark_forwarded, parse_client_frame,
};
pub use token::{
    DEFAULT_TOKEN_SECONDS, REPLAY_MIN_TOTAL, REPLAY_PER_CALL, REPLAY_PER_USER, REPLAY_SWEEP_EVERY,
    ReplaySet, TOKEN_SKEW, TokenClaims, TokenError, TokenSigner, base64url_decode,
    base64url_encode, channel_name, channel_number, hmac_sha256, sip_node, verify_token,
};
pub use xmpp::{
    InviteAnswer, JoinResponse, JoinedRoom, MAX_NICK_BYTES, MAX_ROOM_BYTES, MAX_ROOMS_PER_CONN,
    NS_BIND, NS_BLOCK, NS_MUC, NS_MUC_USER, NS_PING, NS_ROSTER, NS_SASL, NS_SESSION, NS_SM,
    NS_STANZAS, NS_STREAM, NS_VIVOX, XmppError, XmppServer, XmppSession, xml_escape,
};

/// Default TCP port for XMPP signaling.
pub const DEFAULT_XMPP_PORT: u16 = 5222;
/// Default TCP port for the Vivox prelogin HTTP API base.
pub const DEFAULT_HTTP_PORT: u16 = 13729;

/// Configuration for the standalone built-in voice server.
#[derive(Clone, Debug)]
pub struct VoiceServerConfig {
    pub bind_ip: Ipv4Addr,
    pub public_host: String,
    pub xmpp_port: u16,
    pub http_port: u16,
    pub media_port_first: u16,
    pub media_port_last: u16,
    pub issuer: String,
    pub domain: String,
    pub key: Vec<u8>,
    pub token_seconds: u64,
    pub calls_per_account: usize,
    pub calls_per_address: usize,
}

impl VoiceServerConfig {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.key.is_empty() {
            return Err("voice server signing key must not be empty");
        }
        if self.issuer.is_empty() || self.domain.is_empty() {
            return Err("voice server issuer and domain must not be empty");
        }
        if self.public_host.is_empty() {
            return Err("voice server public host must not be empty");
        }
        let ephemeral = self.media_port_first == 0 && self.media_port_last == 0;
        if !ephemeral {
            if self.media_port_first == 0 || self.media_port_last < self.media_port_first {
                return Err("voice server media port range is invalid");
            }
            let span = usize::from(self.media_port_last - self.media_port_first) + 1;
            if span > MAX_MEDIA_PORTS {
                return Err("voice server media port range exceeds MAX_MEDIA_PORTS");
            }
        }
        if self.calls_per_account == 0 || self.calls_per_address == 0 {
            return Err("voice server call limits must be positive");
        }
        Ok(())
    }

    pub fn media_port_count(&self) -> usize {
        if self.media_port_first == 0 && self.media_port_last == 0 {
            MAX_MEDIA_PORTS
        } else {
            usize::from(self.media_port_last - self.media_port_first) + 1
        }
    }
}

/// Top-level built-in voice server facade uniting token signing, XMPP signaling, and UDP relay.
pub struct VoiceServer {
    pub config: VoiceServerConfig,
    pub xmpp: XmppServer,
}

impl VoiceServer {
    pub fn new(config: VoiceServerConfig) -> Result<Self, &'static str> {
        config.validate()?;
        let signer = TokenSigner::new(
            config.issuer.clone(),
            config.domain.clone(),
            config.key.clone(),
            config.token_seconds,
        );
        let media = MediaRelay::new(
            config.bind_ip,
            config.media_port_first,
            config.media_port_last,
            config.calls_per_account,
            config.calls_per_address,
        );
        let xmpp = XmppServer::new(
            signer,
            config.public_host.clone(),
            config.calls_per_address,
            config.media_port_count(),
            media,
        );
        Ok(Self { config, xmpp })
    }

    /// Silence or unsilence `user` on team/match voice without affecting group voice.
    pub fn set_team_silenced(&mut self, user: &str, silenced: bool) {
        let node = self.xmpp.signer().user_node(user);
        self.xmpp.media.gate.set_team_silenced(&node, silenced);
    }

    /// Self-mute or unmute `user` on team/match voice without affecting group voice.
    pub fn set_team_self_muted(&mut self, user: &str, muted: bool) {
        let node = self.xmpp.signer().user_node(user);
        self.xmpp.media.gate.set_team_self_muted(&node, muted);
    }

    /// Deafen or undeafen `user` on team/match voice without affecting group voice.
    pub fn set_team_deafened(&mut self, user: &str, deafened: bool) {
        let node = self.xmpp.signer().user_node(user);
        self.xmpp.media.gate.set_team_deafened(&node, deafened);
    }

    /// Leave a channel, voiding prior join tokens and closing forwarding legs.
    pub fn leave(&mut self, user: &str, channel: &str, now_unix: i64) -> usize {
        self.xmpp.leave_user_channel(user, channel, now_unix)
    }

    /// Kick a user from a channel, voiding prior join tokens and closing forwarding legs.
    pub fn kick(&mut self, user: &str, channel: &str, now_unix: i64) -> usize {
        self.xmpp.kick_user_channel(user, channel, now_unix)
    }

    /// Poll all non-blocking UDP media legs once and forward eligible frames.
    pub fn poll_media(&mut self) -> usize {
        self.xmpp.media.poll_once()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use std::io;
    use std::net::{IpAddr, SocketAddr, UdpSocket};
    use std::time::Duration;

    const SAMPLE_OFFER: &str = "\
v=0\r\n\
o=vivox 0 0 IN IP4 10.0.0.11\r\n\
c=IN IP4 10.0.0.11\r\n\
t=0 0\r\n\
m=audio 40000 RTP/AVP 127\r\n\
a=rtpmap:127 VIVOXVANI/32000\r\n\
a=fmtp:127 ver=3;mode=3;sub-types=1,7;codecs=0x26\r\n\
a=vx_rtcp:0\r\n\
a=vx_rtpe:1\r\n";

    fn test_server() -> VoiceServer {
        let cfg = VoiceServerConfig {
            bind_ip: Ipv4Addr::LOCALHOST,
            public_host: "127.0.0.1".to_string(),
            xmpp_port: DEFAULT_XMPP_PORT,
            http_port: DEFAULT_HTTP_PORT,
            media_port_first: 0,
            media_port_last: 0,
            issuer: "eurydice".to_string(),
            domain: "voice.eurydice.invalid".to_string(),
            key: b"super-secret-voice-test-key-0123456789".to_vec(),
            token_seconds: DEFAULT_TOKEN_SECONDS,
            calls_per_account: CALLS_PER_ACCOUNT,
            calls_per_address: DEFAULT_CALLS_PER_ADDRESS,
        };
        VoiceServer::new(cfg).expect("valid config")
    }

    fn login_and_bind(server: &mut VoiceServer, sid: &str, user: &str, now: i64) {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        server.xmpp.open_session(sid, ip);
        let authcid = server.xmpp.signer().user_node(user);
        let token = server
            .xmpp
            .signer()
            .sign_login(user, "127.0.0.1", now)
            .expect("sign login");
        let auth_res = server
            .xmpp
            .authenticate_plain(sid, &authcid, &token, now)
            .expect("auth succeeds");
        assert!(auth_res.contains("<success"));
        let bind_res = server
            .xmpp
            .bind_resource(sid, "bind1", "res1")
            .expect("bind succeeds");
        assert!(bind_res.contains("<jid>"));
    }

    fn join_and_invite(
        server: &mut VoiceServer,
        sid: &str,
        user: &str,
        channel: &str,
        kind: VoiceChannelKind,
        call_id: &str,
        now: i64,
    ) -> (String, InviteAnswer, UdpSocket) {
        let room = server.xmpp.signer().channel_room_jid(channel);
        let token = server
            .xmpp
            .signer()
            .sign_join(user, channel, now)
            .expect("sign join");
        let join = server
            .xmpp
            .join_room(sid, &room, user, kind, &token, now)
            .expect("join room");
        assert_eq!(join.room, room);
        let inv = server
            .xmpp
            .invite(sid, "inv1", &room, call_id, SAMPLE_OFFER)
            .expect("invite succeeds");
        assert!(
            inv.sdp_answer
                .contains(&format!("m=audio {} RTP/AVP 127", inv.media_port))
        );
        assert!(inv.sdp_answer.contains("a=vx_rtpe:0"));
        assert!(inv.sdp_answer.contains("a=vx_chan_type:static"));

        let client = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("udp bind");
        client
            .set_read_timeout(Some(Duration::from_millis(80)))
            .expect("set timeout");
        (room, inv, client)
    }

    fn try_recv(sock: &UdpSocket) -> Option<Vec<u8>> {
        let mut buf = [0u8; MAX_DATAGRAM];
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => Some(buf[..n].to_vec()),
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                None
            }
            Err(e) => panic!("unexpected udp recv error: {e}"),
        }
    }

    #[test]
    fn hmac_sha256_matches_hmac_crate_and_base64url_roundtrips() {
        let key = b"test-hmac-key";
        let data = b"e30.eyJpc3MiOiJldXJ5ZGljZSJ9";
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
        mac.update(data);
        let expected = mac.finalize().into_bytes();
        assert_eq!(&hmac_sha256(key, data)[..], &expected[..]);

        for sample in [
            b"".as_slice(),
            b"a",
            b"ab",
            b"abc",
            b"abcd",
            b"hello\xff\xfe",
        ] {
            let enc = base64url_encode(sample);
            assert!(!enc.contains('='));
            assert_eq!(base64url_decode(&enc).as_deref(), Some(sample));
        }
    }

    #[test]
    fn team_and_group_members_exchange_udp_media_and_non_members_receive_nothing() {
        let mut server = test_server();
        let now = 1_700_000_000;

        login_and_bind(&mut server, "s1", "alice", now);
        login_and_bind(&mut server, "s2", "bob", now);
        login_and_bind(&mut server, "s3", "charlie", now);

        let (_team_room, alice_inv, alice_udp) = join_and_invite(
            &mut server,
            "s1",
            "alice",
            "team_alpha",
            VoiceChannelKind::Team(0),
            "c-a-team",
            now,
        );
        let (_team_room2, bob_inv, bob_udp) = join_and_invite(
            &mut server,
            "s2",
            "bob",
            "team_alpha",
            VoiceChannelKind::Team(0),
            "c-b-team",
            now,
        );
        // Charlie joins a different channel (Group).
        let (_grp_room, charlie_inv, charlie_udp) = join_and_invite(
            &mut server,
            "s3",
            "charlie",
            "group_99",
            VoiceChannelKind::Group(99),
            "c-c-grp",
            now,
        );

        let alice_dst = server
            .xmpp
            .media
            .leg_local_addr(alice_inv.media_port)
            .expect("alice addr");
        let bob_dst = server
            .xmpp
            .media
            .leg_local_addr(bob_inv.media_port)
            .expect("bob addr");
        let charlie_dst = server
            .xmpp
            .media
            .leg_local_addr(charlie_inv.media_port)
            .expect("charlie addr");

        // Latch all three peers with idle frames (no voice payload).
        alice_udp
            .send_to(
                &build_client_voice_packet(101, 1, 0, 1001, 55, 0, 0, &[]),
                alice_dst,
            )
            .expect("alice latch");
        bob_udp
            .send_to(
                &build_client_voice_packet(202, 1, 0, 2002, 55, 0, 0, &[]),
                bob_dst,
            )
            .expect("bob latch");
        charlie_udp
            .send_to(
                &build_client_voice_packet(303, 1, 0, 3003, 77, 0, 0, &[]),
                charlie_dst,
            )
            .expect("charlie latch");
        assert_eq!(server.poll_media(), 0);

        // Alice speaks on Team(0); Bob receives it with server marker & speaking flag; Charlie receives nothing.
        let voice_bytes = [0xABu8; 40];
        alice_udp
            .send_to(
                &build_client_voice_packet(
                    101,
                    2,
                    SLOT_STAMP,
                    1001,
                    55,
                    12,
                    FLAG_UNVOICED,
                    &voice_bytes,
                ),
                alice_dst,
            )
            .expect("alice voice");
        assert_eq!(server.poll_media(), 1);

        let recv_bob = try_recv(&bob_udp).expect("bob should receive alice voice");
        assert_eq!(recv_bob[1] & 0x7f, PT_VOICE);
        let frame = &recv_bob[RTP_HEAD..];
        assert_eq!(u16::from_be_bytes([frame[0], frame[1]]), FRAME_FROM_SERVER);
        let flags = u32::from_be_bytes([frame[16], frame[17], frame[18], frame[19]]);
        assert_eq!(flags & FLAG_UNVOICED, 0);
        assert_ne!(flags & FLAG_SPEAKING, 0);
        assert_eq!(&frame[FRAME_HEAD..], &voice_bytes);

        assert!(
            try_recv(&alice_udp).is_none(),
            "sender must not echo own frame"
        );
        assert!(
            try_recv(&charlie_udp).is_none(),
            "non-member must receive nothing"
        );

        // Wrong sender/channel/ssrc on an already-latched leg is rejected.
        alice_udp
            .send_to(
                &build_client_voice_packet(999, 3, SLOT_STAMP * 2, 1001, 55, 12, 0, &voice_bytes),
                alice_dst,
            )
            .expect("spoofed ssrc");
        assert_eq!(server.poll_media(), 0);
        let stats = server
            .xmpp
            .media
            .leg_stats(alice_inv.media_port)
            .expect("stats");
        assert_eq!(stats.dropped_ids, 1);
    }

    #[test]
    fn expired_and_replayed_tokens_are_rejected_by_replay_set() {
        let mut server = test_server();
        let now = 1_700_000_000;
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);

        server.xmpp.open_session("s1", ip);
        let authcid = server.xmpp.signer().user_node("alice");
        let login_tok = server
            .xmpp
            .signer()
            .sign_login("alice", "127.0.0.1", now)
            .expect("login token");
        assert!(
            server
                .xmpp
                .authenticate_plain("s1", &authcid, &login_tok, now)
                .is_ok()
        );

        // Replaying the same login token on another session must fail with AlreadyUsed.
        server.xmpp.open_session("s2", ip);
        let replay_err = server
            .xmpp
            .authenticate_plain("s2", &authcid, &login_tok, now)
            .expect_err("replayed login token must fail");
        assert!(matches!(
            replay_err,
            XmppError::Token(TokenError::AlreadyUsed(_))
        ));

        // Expired token (past exp + TOKEN_SKEW) must fail with Expired.
        let expired_time = now + DEFAULT_TOKEN_SECONDS as i64 + TOKEN_SKEW.as_secs() as i64 + 1;
        let fresh_tok = server
            .xmpp
            .signer()
            .sign_login("bob", "127.0.0.1", now)
            .expect("bob token");
        let bob_authcid = server.xmpp.signer().user_node("bob");
        let exp_err = server
            .xmpp
            .authenticate_plain("s2", &bob_authcid, &fresh_tok, expired_time)
            .expect_err("expired token must fail");
        assert!(matches!(
            exp_err,
            XmppError::Token(TokenError::Expired { .. })
        ));

        // Replaying a join token must fail too.
        server
            .xmpp
            .bind_resource("s1", "b1", "r1")
            .expect("bind s1");
        let room = server.xmpp.signer().channel_room_jid("team_beta");
        let join_tok = server
            .xmpp
            .signer()
            .sign_join("alice", "team_beta", now)
            .expect("join token");
        assert!(
            server
                .xmpp
                .join_room(
                    "s1",
                    &room,
                    "alice",
                    VoiceChannelKind::Team(0),
                    &join_tok,
                    now
                )
                .is_ok()
        );
        let join_replay = server
            .xmpp
            .join_room(
                "s1",
                &room,
                "alice",
                VoiceChannelKind::Team(0),
                &join_tok,
                now,
            )
            .expect_err("replayed join token must fail");
        assert!(matches!(
            join_replay,
            XmppError::Token(TokenError::AlreadyUsed(_))
        ));
    }

    #[test]
    fn silenced_muted_deafened_users_are_gated_on_team_without_breaking_group_voice() {
        let mut server = test_server();
        let now = 1_700_000_000;

        login_and_bind(&mut server, "s1", "alice", now);
        login_and_bind(&mut server, "s2", "bob", now);

        // Both join Team(0) AND Group(42).
        let (_t1, a_team, a_team_udp) = join_and_invite(
            &mut server,
            "s1",
            "alice",
            "team_0",
            VoiceChannelKind::Team(0),
            "c-a-t",
            now,
        );
        let (_t2, b_team, b_team_udp) = join_and_invite(
            &mut server,
            "s2",
            "bob",
            "team_0",
            VoiceChannelKind::Team(0),
            "c-b-t",
            now,
        );
        let (_g1, a_grp, a_grp_udp) = join_and_invite(
            &mut server,
            "s1",
            "alice",
            "group_42",
            VoiceChannelKind::Group(42),
            "c-a-g",
            now,
        );
        let (_g2, b_grp, b_grp_udp) = join_and_invite(
            &mut server,
            "s2",
            "bob",
            "group_42",
            VoiceChannelKind::Group(42),
            "c-b-g",
            now,
        );

        let a_team_dst = server
            .xmpp
            .media
            .leg_local_addr(a_team.media_port)
            .expect("addr");
        let b_team_dst = server
            .xmpp
            .media
            .leg_local_addr(b_team.media_port)
            .expect("addr");
        let a_grp_dst = server
            .xmpp
            .media
            .leg_local_addr(a_grp.media_port)
            .expect("addr");
        let b_grp_dst = server
            .xmpp
            .media
            .leg_local_addr(b_grp.media_port)
            .expect("addr");

        // Latch all 4 legs.
        for (sock, dst, ssrc, sid, cid) in [
            (&a_team_udp, a_team_dst, 11, 101, 1),
            (&b_team_udp, b_team_dst, 22, 202, 1),
            (&a_grp_udp, a_grp_dst, 33, 101, 2),
            (&b_grp_udp, b_grp_dst, 44, 202, 2),
        ] {
            sock.send_to(
                &build_client_voice_packet(ssrc, 1, 0, sid, cid, 0, 0, &[]),
                dst,
            )
            .expect("latch");
        }
        assert_eq!(server.poll_media(), 0);

        // Silence + self-mute Alice on team voice, deafen Bob on team voice.
        server.set_team_silenced("alice", true);
        server.set_team_self_muted("alice", true);
        server.set_team_deafened("bob", true);

        let payload = [0x5Au8; 24];
        // Team voice from Alice is blocked.
        a_team_udp
            .send_to(
                &build_client_voice_packet(11, 2, SLOT_STAMP, 101, 1, 5, 0, &payload),
                a_team_dst,
            )
            .expect("alice team");
        // Group voice from Alice STILL reaches Bob.
        a_grp_udp
            .send_to(
                &build_client_voice_packet(33, 2, SLOT_STAMP, 101, 2, 5, 0, &payload),
                a_grp_dst,
            )
            .expect("alice group");
        assert_eq!(server.poll_media(), 1);
        assert!(try_recv(&b_team_udp).is_none(), "team voice must be gated");
        assert!(
            try_recv(&b_grp_udp).is_some(),
            "group voice must keep flowing"
        );

        // Unsilence & unmute Alice, but Bob remains deafened on team voice.
        server.set_team_silenced("alice", false);
        server.set_team_self_muted("alice", false);
        a_team_udp
            .send_to(
                &build_client_voice_packet(11, 3, SLOT_STAMP * 2, 101, 1, 5, 0, &payload),
                a_team_dst,
            )
            .expect("alice team 2");
        assert_eq!(server.poll_media(), 0);
        assert!(
            try_recv(&b_team_udp).is_none(),
            "deafened listener must be gated on team"
        );

        // Undeafening Bob restores team voice.
        server.set_team_deafened("bob", false);
        a_team_udp
            .send_to(
                &build_client_voice_packet(11, 4, SLOT_STAMP * 3, 101, 1, 5, 0, &payload),
                a_team_dst,
            )
            .expect("alice team 3");
        assert_eq!(server.poll_media(), 1);
        assert!(
            try_recv(&b_team_udp).is_some(),
            "undeafened listener should receive team voice"
        );
    }

    #[test]
    fn leaving_or_kicking_voids_prior_tokens_and_cleans_up_forwarding_legs() {
        let mut server = test_server();
        let now = 1_700_000_000;

        login_and_bind(&mut server, "s1", "alice", now);
        let (room, _inv, _udp) = join_and_invite(
            &mut server,
            "s1",
            "alice",
            "team_gamma",
            VoiceChannelKind::Team(1),
            "c-a",
            now,
        );
        assert_eq!(server.xmpp.room_member_count(&room), 1);
        assert_eq!(server.xmpp.media.active_leg_count(), 1);

        // Mint a fresh join token BEFORE the kick/leave (simulating a pre-issued lobby token).
        let stale_join = server
            .xmpp
            .signer()
            .sign_join("alice", "team_gamma", now)
            .expect("pre-kick join token");

        let removed = server.kick("alice", "team_gamma", now);
        assert_eq!(removed, 1);
        assert_eq!(server.xmpp.room_member_count(&room), 0);
        assert_eq!(server.xmpp.media.active_leg_count(), 0);
        assert_eq!(server.xmpp.media.room_leg_count(&room), 0);
        assert!(!server.xmpp.is_in_room("s1", &room));

        // Pre-issued join token must be rejected as VoidedToken.
        let err = server
            .xmpp
            .join_room(
                "s1",
                &room,
                "alice",
                VoiceChannelKind::Team(1),
                &stale_join,
                now,
            )
            .expect_err("token signed before kick must be voided");
        assert!(matches!(err, XmppError::VoidedToken));

        // A token signed AFTER the kick/leave (with later exp) is accepted.
        let after = now + server.config.token_seconds as i64 + 1;
        let fresh_after = server
            .xmpp
            .signer()
            .sign_join("alice", "team_gamma", after)
            .expect("post-kick join token");
        assert!(
            server
                .xmpp
                .join_room(
                    "s1",
                    &room,
                    "alice",
                    VoiceChannelKind::Team(1),
                    &fresh_after,
                    now
                )
                .is_ok()
        );
        assert_eq!(server.xmpp.room_member_count(&room), 1);

        // Leaving removes session membership and tears down legs.
        let _inv2 = server
            .xmpp
            .invite("s1", "inv2", &room, "c-a2", SAMPLE_OFFER)
            .expect("re-invite");
        assert_eq!(server.xmpp.media.active_leg_count(), 1);
        assert_eq!(server.leave("alice", "team_gamma", now), 1);
        assert_eq!(server.xmpp.media.active_leg_count(), 0);
        assert_eq!(server.xmpp.room_member_count(&room), 0);
    }

    #[test]
    fn roster_frames_split_cleanly_within_roster_most() {
        let long_node = ".eurydice.ow0123456789abcdef0123456789abcdef.";
        let members: Vec<RosterMember<'_>> = (0..20)
            .map(|i| RosterMember {
                channel_id: 7,
                sender_id: 100 + i,
                user_node: long_node,
                tag: "voice.call-id-0123456789abcdef",
            })
            .collect();
        let frames = build_roster_frames(&members, true);
        assert!(
            frames.len() >= 2,
            "20 long entries must split across multiple frames"
        );
        for f in &frames {
            assert!(f.len() <= ROSTER_MOST);
            assert_eq!(u16::from_be_bytes([f[0], f[1]]), FRAME_FROM_SERVER);
            assert_eq!(u16::from_be_bytes([f[2], f[3]]) & 0x3f, FRAME_TYPE_ROSTER);
        }
    }
}
