//! SDP negotiation, wire frame helpers, channel-scoped gating, and UDP media relay.
//!
//! Provenance: adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`,
//! commit `45b5c2ce`), `internal/voiceserver/media.go`.
//! Retains EURYDICE's logical channel and mute/deafen semantics from `VoiceChatRouter`
//! (`F-B07`): silencing, self-muting, or deafening a user on team/match voice does
//! not break their group voice channel.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default inclusive UDP port range for media legs (256 calls).
pub const DEFAULT_MEDIA_FIRST: u16 = 3850;
pub const DEFAULT_MEDIA_LAST: u16 = 4105;

/// Maximum number of UDP ports in a single server's media range.
pub const MAX_MEDIA_PORTS: usize = 4096;

/// Default simultaneous calls permitted per account (party + team + match).
pub const CALLS_PER_ACCOUNT: usize = 3;

/// Default simultaneous calls permitted per source IP address.
pub const DEFAULT_CALLS_PER_ADDRESS: usize = 8 * CALLS_PER_ACCOUNT;

/// Client-to-server media frame marker (big-endian u16).
pub const FRAME_FROM_CLIENT: u16 = 0x6001;
/// Server-to-client media frame marker (big-endian u16).
pub const FRAME_FROM_SERVER: u16 = 0x6003;

/// Sender voice/idle frame type.
pub const FRAME_TYPE_SENDER: u16 = 9;
/// Roster add/remove frame type.
pub const FRAME_TYPE_ROSTER: u16 = 7;
/// Server keepalive frame type.
pub const FRAME_TYPE_KEEPALIVE: u16 = 1;

/// Fixed frame header size following the 12-byte RTP header.
pub const FRAME_HEAD: usize = 20;
/// Fixed RTP header size.
pub const RTP_HEAD: usize = 12;

/// RTP payload type for voice frames.
pub const PT_VOICE: u8 = 127;
/// RTP payload type for keepalive pings.
pub const PT_PING: u8 = 126;

/// Flag set by the relay when forwarding speaking voice frames.
pub const FLAG_SPEAKING: u32 = 0x0001;
/// Flag cleared by the relay from client push-to-talk frames.
pub const FLAG_UNVOICED: u32 = 0x4000;
/// Flag set on roster frames.
pub const FLAG_ROSTER: u32 = 0x40;
/// Flag set on keepalive frames.
pub const FLAG_KEEPALIVE: u32 = 0x0120;
/// Codec bitmask advertised in roster add entries.
pub const ROSTER_CODECS: u32 = 0x26;

/// Maximum bytes in a single roster frame (10-bit length field after the 2-byte marker).
pub const ROSTER_MOST: usize = 1023 + 2;
/// Maximum UDP payload size before fragmentation risk.
pub const PACKET_MOST: usize = 1400;
/// Receive buffer size for UDP datagrams.
pub const MAX_DATAGRAM: usize = 2048;
/// 32 kHz RTP timestamp step for one 20 ms voice slot.
pub const SLOT_STAMP: u32 = 640;

/// Logical voice channel kind matching EURYDICE's `VoiceChatRouter` categories (`F-B07`).
///
/// Kept independent of `orpheus-sim` to respect the `orpheus-lobby` DAG boundary.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum VoiceChannelKind {
    Team(u8),
    Match,
    Group(u64),
}

impl VoiceChannelKind {
    pub fn is_group(self) -> bool {
        matches!(self, Self::Group(_))
    }

    pub fn is_team_or_match(self) -> bool {
        !self.is_group()
    }
}

/// Errors produced when negotiating SDP or opening/operating a UDP media leg.
#[derive(Debug)]
pub enum MediaError {
    BadOffer(&'static str),
    AccountLimit(usize),
    AddressLimit(usize),
    NoFreePort,
    Io(io::Error),
}

impl fmt::Display for MediaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadOffer(msg) => write!(f, "bad SDP offer: {msg}"),
            Self::AccountLimit(n) => write!(f, "{n} calls of one account already"),
            Self::AddressLimit(n) => write!(f, "{n} calls of one address already"),
            Self::NoFreePort => f.write_str("no free media port in configured range"),
            Self::Io(err) => write!(f, "media UDP error: {err}"),
        }
    }
}

impl std::error::Error for MediaError {}

impl From<io::Error> for MediaError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Build an SDP answer matching the retail voice library's expected shape.
///
/// Preserves the offer's `m=audio` payload types with the relay's `port`, copies
/// `a=rtpmap:` and `a=fmtp:` lines, echoes `a=vx_rtcp:` (default `0`), and forces
/// `a=vx_rtpe:0` when encryption is offered because the relay forwards raw frames.
pub fn answer_sdp(offer: &str, ip: &str, port: u16, session_id: u32) -> Result<String, MediaError> {
    let nl = if offer.contains("\r\n") { "\r\n" } else { "\n" };
    let normalized = offer.replace("\r\n", "\n");
    let mut media_line: Option<String> = None;
    let mut codecs: Vec<&str> = Vec::new();
    let mut rtcp = "0";
    let mut rtpe = false;

    for raw in normalized.split('\n') {
        let line = raw.trim();
        if line.starts_with("m=audio ") {
            let mut fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 4 {
                return Err(MediaError::BadOffer("malformed m=audio line"));
            }
            let port_str = port.to_string();
            fields[1] = port_str.as_str();
            media_line = Some(fields.join(" "));
        } else if line.starts_with("a=rtpmap:") || line.starts_with("a=fmtp:") {
            codecs.push(line);
        } else if let Some(val) = line.strip_prefix("a=vx_rtcp:") {
            rtcp = val;
        } else if line.starts_with("a=vx_rtpe:") {
            rtpe = true;
        }
    }

    let Some(media) = media_line else {
        return Err(MediaError::BadOffer("missing m=audio line"));
    };

    let mut out = Vec::with_capacity(10 + codecs.len());
    out.push("v=0".to_string());
    out.push(format!("o=- {session_id} {session_id} IN IP4 {ip}"));
    out.push("s=session".to_string());
    out.push(format!("c=IN IP4 {ip}"));
    out.push("t=0 0".to_string());
    out.push(media);
    for codec in codecs {
        out.push(codec.to_string());
    }
    out.push(format!(
        "a=candidate {session_id} 1 pas{session_id} UDP 1.0 {ip} {port}"
    ));
    out.push("a=vx_chan_type:static".to_string());
    out.push(format!("a=vx_rtcp:{rtcp}"));
    if rtpe {
        out.push("a=vx_rtpe:0".to_string());
    }

    let mut joined = out.join(nl);
    joined.push_str(nl);
    Ok(joined)
}

/// Extract the voice frame slice after the RTP header if `pkt` is a valid client type-9 frame.
pub fn parse_client_frame(pkt: &[u8]) -> Option<&[u8]> {
    if pkt.len() < RTP_HEAD + FRAME_HEAD {
        return None;
    }
    if (pkt[0] >> 6) != 2 || (pkt[1] & 0x7f) != PT_VOICE {
        return None;
    }
    let frame = &pkt[RTP_HEAD..];
    let marker = u16::from_be_bytes([frame[0], frame[1]]);
    let size_type = u16::from_be_bytes([frame[2], frame[3]]);
    if marker != FRAME_FROM_CLIENT || (size_type & 0x3f) != FRAME_TYPE_SENDER {
        return None;
    }
    Some(frame)
}

/// Rewrite a client voice frame header in place for server forwarding:
/// marker `0x6003`, clear `0x4000`, set `0x0001`.
pub fn mark_forwarded(frame: &mut [u8]) {
    if frame.len() < FRAME_HEAD {
        return;
    }
    frame[0..2].copy_from_slice(&FRAME_FROM_SERVER.to_be_bytes());
    let flags = u32::from_be_bytes([frame[16], frame[17], frame[18], frame[19]]);
    let updated = (flags & !FLAG_UNVOICED) | FLAG_SPEAKING;
    frame[16..20].copy_from_slice(&updated.to_be_bytes());
}

/// Build a client-shaped RTP voice packet for testing or local loopback clients.
pub fn build_client_voice_packet(
    ssrc: u32,
    seq: u16,
    timestamp: u32,
    sender_id: u32,
    channel_id: u32,
    level: u32,
    flags: u32,
    voice_data: &[u8],
) -> Vec<u8> {
    let frame_len = FRAME_HEAD + voice_data.len();
    let mut pkt = Vec::with_capacity(RTP_HEAD + frame_len);
    pkt.push(0x80);
    pkt.push(PT_VOICE);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&timestamp.to_be_bytes());
    pkt.extend_from_slice(&ssrc.to_be_bytes());

    pkt.extend_from_slice(&FRAME_FROM_CLIENT.to_be_bytes());
    let size_type = (((frame_len.saturating_sub(2)) as u16) << 6) | FRAME_TYPE_SENDER;
    pkt.extend_from_slice(&size_type.to_be_bytes());
    pkt.extend_from_slice(&sender_id.to_be_bytes());
    pkt.extend_from_slice(&channel_id.to_be_bytes());
    pkt.extend_from_slice(&level.to_be_bytes());
    pkt.extend_from_slice(&flags.to_be_bytes());
    pkt.extend_from_slice(voice_data);
    pkt
}

/// Wrap a frame payload in a server RTP header.
pub fn build_rtp_packet(pt: u8, seq: u16, timestamp: u32, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(RTP_HEAD + payload.len());
    pkt.push(0x80);
    pkt.push(pt);
    pkt.extend_from_slice(&seq.to_be_bytes());
    pkt.extend_from_slice(&timestamp.to_be_bytes());
    pkt.extend_from_slice(&ssrc.to_be_bytes());
    pkt.extend_from_slice(payload);
    pkt
}

/// Build a server keepalive frame (`type 1`, `flags 0x0120`).
pub fn build_keepalive_frame() -> Vec<u8> {
    let mut frame = vec![0u8; FRAME_HEAD];
    frame[0..2].copy_from_slice(&FRAME_FROM_SERVER.to_be_bytes());
    let size_type = (((FRAME_HEAD - 2) as u16) << 6) | FRAME_TYPE_KEEPALIVE;
    frame[2..4].copy_from_slice(&size_type.to_be_bytes());
    frame[16..20].copy_from_slice(&FLAG_KEEPALIVE.to_be_bytes());
    frame
}

/// Single member description for roster frame encoding.
#[derive(Clone, Debug)]
pub struct RosterMember<'a> {
    pub channel_id: u32,
    pub sender_id: u32,
    pub user_node: &'a str,
    pub tag: &'a str,
}

fn roster_entry_size(member: &RosterMember<'_>, add: bool) -> usize {
    let tag_len = member.tag.len().min(255);
    16 + member.user_node.len() + 2 + tag_len + if add { 4 } else { 0 }
}

/// Encode roster add (`add == true`) or leave (`add == false`) frames, splitting at `ROSTER_MOST`.
pub fn build_roster_frames(members: &[RosterMember<'_>], add: bool) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    let mut idx = 0;
    while idx < members.len() {
        let mut end = idx + 1;
        let mut size = FRAME_HEAD + roster_entry_size(&members[idx], add);
        while end < members.len() {
            let next_size = size + roster_entry_size(&members[end], add);
            if next_size > ROSTER_MOST {
                break;
            }
            size = next_size;
            end += 1;
        }
        let mut frame = Vec::with_capacity(size);
        frame.extend_from_slice(&FRAME_FROM_SERVER.to_be_bytes());
        frame.extend_from_slice(&[0u8; 14]);
        frame.extend_from_slice(&FLAG_ROSTER.to_be_bytes());
        for m in &members[idx..end] {
            let entry_len = roster_entry_size(m, add);
            let payload_len = (entry_len.saturating_sub(16)) as u32;
            frame.extend_from_slice(&payload_len.to_be_bytes());
            let op: [u8; 4] = if add {
                [0x03, 0x20, 0x00, 0x01]
            } else {
                [0x01, 0x00, 0x00, 0x02]
            };
            frame.extend_from_slice(&op);
            frame.extend_from_slice(&m.channel_id.to_be_bytes());
            frame.extend_from_slice(&m.sender_id.to_be_bytes());
            frame.extend_from_slice(m.user_node.as_bytes());
            frame.push(0);
            let tag_bytes = &m.tag.as_bytes()[..m.tag.len().min(255)];
            frame.push(tag_bytes.len() as u8);
            frame.extend_from_slice(tag_bytes);
            if add {
                frame.extend_from_slice(&ROSTER_CODECS.to_be_bytes());
            }
        }
        let size_type = (((frame.len().saturating_sub(2)) as u16) << 6) | FRAME_TYPE_ROSTER;
        frame[2..4].copy_from_slice(&size_type.to_be_bytes());
        frames.push(frame);
        idx = end;
    }
    frames
}

/// Channel-aware mute, deafen, and silence gating table.
///
/// Team/match silence, self-mute, and deafen flags never block `VoiceChannelKind::Group`.
#[derive(Clone, Debug, Default)]
pub struct VoiceGate {
    silenced_team: BTreeSet<String>,
    self_muted_team: BTreeSet<String>,
    deafened_team: BTreeSet<String>,
    self_muted_group: BTreeSet<String>,
    deafened_group: BTreeSet<String>,
    muted_peers: BTreeMap<String, BTreeSet<String>>,
}

impl VoiceGate {
    pub fn set_team_silenced(&mut self, user_node: &str, silenced: bool) {
        update_set(&mut self.silenced_team, user_node, silenced);
    }

    pub fn is_team_silenced(&self, user_node: &str) -> bool {
        self.silenced_team.contains(user_node)
    }

    pub fn set_team_self_muted(&mut self, user_node: &str, muted: bool) {
        update_set(&mut self.self_muted_team, user_node, muted);
    }

    pub fn set_team_deafened(&mut self, user_node: &str, deafened: bool) {
        update_set(&mut self.deafened_team, user_node, deafened);
    }

    pub fn set_group_self_muted(&mut self, user_node: &str, muted: bool) {
        update_set(&mut self.self_muted_group, user_node, muted);
    }

    pub fn set_group_deafened(&mut self, user_node: &str, deafened: bool) {
        update_set(&mut self.deafened_group, user_node, deafened);
    }

    pub fn mute_peer(&mut self, listener_node: &str, target_node: &str, muted: bool) {
        if muted {
            self.muted_peers
                .entry(listener_node.to_string())
                .or_default()
                .insert(target_node.to_string());
        } else if let Some(set) = self.muted_peers.get_mut(listener_node) {
            set.remove(target_node);
            if set.is_empty() {
                self.muted_peers.remove(listener_node);
            }
        }
    }

    pub fn can_send(&self, user_node: &str, kind: VoiceChannelKind) -> bool {
        if kind.is_group() {
            !self.self_muted_group.contains(user_node)
        } else {
            !self.silenced_team.contains(user_node) && !self.self_muted_team.contains(user_node)
        }
    }

    pub fn can_receive(
        &self,
        listener_node: &str,
        sender_node: &str,
        kind: VoiceChannelKind,
    ) -> bool {
        let deafened = if kind.is_group() {
            self.deafened_group.contains(listener_node)
        } else {
            self.deafened_team.contains(listener_node)
        };
        if deafened {
            return false;
        }
        !self
            .muted_peers
            .get(listener_node)
            .is_some_and(|set| set.contains(sender_node))
    }
}

fn update_set(set: &mut BTreeSet<String>, key: &str, present: bool) {
    if present {
        set.insert(key.to_string());
    } else {
        set.remove(key);
    }
}

/// Snapshot of counters for a single media forwarding leg.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LegStats {
    pub packets_in: u64,
    pub packets_out: u64,
    pub forwarded_out: u64,
    pub dropped_source: u64,
    pub dropped_ids: u64,
    pub gated_send: u64,
    pub gated_receive: u64,
}

/// Active UDP forwarding leg for one client call in one voice room.
pub struct MediaLeg {
    pub call_id: String,
    pub room: String,
    pub kind: VoiceChannelKind,
    pub user_node: String,
    pub resource: String,
    pub port: u16,
    pub want_ip: IpAddr,
    pub peer: Option<SocketAddr>,
    pub sender_id: Option<u32>,
    pub channel_id: Option<u32>,
    pub client_ssrc: Option<u32>,
    pub server_ssrc: u32,
    pub server_seq: u16,
    pub stats: LegStats,
    socket: UdpSocket,
}

impl MediaLeg {
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.socket.local_addr()
    }

    pub fn is_latched(&self) -> bool {
        self.peer.is_some()
    }

    fn send_rtp_frame(&mut self, pt: u8, payload: &[u8], timestamp: u32) -> bool {
        let Some(to) = self.peer else {
            return false;
        };
        if payload.len() > PACKET_MOST {
            return false;
        }
        if pt != PT_PING {
            self.server_seq = self.server_seq.wrapping_add(1);
        }
        let pkt = build_rtp_packet(pt, self.server_seq, timestamp, self.server_ssrc, payload);
        match self.socket.send_to(&pkt, to) {
            Ok(_) => {
                self.stats.packets_out = self.stats.packets_out.saturating_add(1);
                true
            }
            Err(_) => false,
        }
    }
}

/// Bounded UDP media relay managing per-call sockets and room forwarding sets.
pub struct MediaRelay {
    bind_ip: Ipv4Addr,
    port_first: u16,
    port_last: u16,
    use_ephemeral_ports: bool,
    calls_per_account: usize,
    calls_per_address: usize,
    legs: BTreeMap<u16, MediaLeg>,
    rooms: HashMap<String, Vec<u16>>,
    next_ssrc: u32,
    pub gate: VoiceGate,
}

impl MediaRelay {
    pub fn new(
        bind_ip: Ipv4Addr,
        port_first: u16,
        port_last: u16,
        calls_per_account: usize,
        calls_per_address: usize,
    ) -> Self {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(1);
        Self {
            bind_ip,
            port_first,
            port_last,
            use_ephemeral_ports: port_first == 0 && port_last == 0,
            calls_per_account: calls_per_account.max(1),
            calls_per_address: calls_per_address.max(1),
            legs: BTreeMap::new(),
            rooms: HashMap::new(),
            next_ssrc: seed | 1,
            gate: VoiceGate::default(),
        }
    }

    pub fn active_leg_count(&self) -> usize {
        self.legs.len()
    }

    pub fn room_leg_count(&self, room: &str) -> usize {
        self.rooms.get(room).map_or(0, Vec::len)
    }

    pub fn leg_stats(&self, port: u16) -> Option<LegStats> {
        self.legs.get(&port).map(|l| l.stats)
    }

    pub fn leg_local_addr(&self, port: u16) -> Option<SocketAddr> {
        self.legs.get(&port).and_then(|l| l.local_addr().ok())
    }

    /// Open and bind a non-blocking UDP leg for a call inside `room`.
    pub fn open_leg(
        &mut self,
        call_id: &str,
        room: &str,
        kind: VoiceChannelKind,
        user_node: &str,
        resource: &str,
        want_ip: IpAddr,
    ) -> Result<u16, MediaError> {
        let of_user = self
            .legs
            .values()
            .filter(|l| l.user_node == user_node)
            .count();
        if of_user >= self.calls_per_account {
            return Err(MediaError::AccountLimit(of_user));
        }
        let of_ip = self.legs.values().filter(|l| l.want_ip == want_ip).count();
        if of_ip >= self.calls_per_address {
            return Err(MediaError::AddressLimit(of_ip));
        }

        let (socket, port) = self.bind_next_port()?;
        socket.set_nonblocking(true)?;

        let server_ssrc = self.next_ssrc;
        self.next_ssrc = self.next_ssrc.wrapping_add(0x9e37_79b9).max(1);

        let leg = MediaLeg {
            call_id: call_id.to_string(),
            room: room.to_string(),
            kind,
            user_node: user_node.to_string(),
            resource: resource.to_string(),
            port,
            want_ip,
            peer: None,
            sender_id: None,
            channel_id: None,
            client_ssrc: None,
            server_ssrc,
            server_seq: 0,
            stats: LegStats::default(),
            socket,
        };
        self.legs.insert(port, leg);
        self.rooms.entry(room.to_string()).or_default().push(port);
        Ok(port)
    }

    fn bind_next_port(&self) -> Result<(UdpSocket, u16), MediaError> {
        if self.use_ephemeral_ports {
            let sock = UdpSocket::bind(SocketAddr::from((self.bind_ip, 0)))?;
            let port = sock.local_addr()?.port();
            if self.legs.contains_key(&port) {
                return Err(MediaError::NoFreePort);
            }
            return Ok((sock, port));
        }
        for port in self.port_first..=self.port_last {
            if self.legs.contains_key(&port) {
                continue;
            }
            if let Ok(sock) = UdpSocket::bind(SocketAddr::from((self.bind_ip, port))) {
                return Ok((sock, port));
            }
        }
        Err(MediaError::NoFreePort)
    }

    /// Close a specific call leg by port and remove it from its room list.
    pub fn close_leg(&mut self, port: u16) -> bool {
        let Some(leg) = self.legs.remove(&port) else {
            return false;
        };
        if let Some(ports) = self.rooms.get_mut(&leg.room) {
            ports.retain(|&p| p != port);
            if ports.is_empty() {
                self.rooms.remove(&leg.room);
            }
        }
        true
    }

    /// Close all forwarding legs belonging to `user_node` inside `room`.
    pub fn close_user_room_legs(&mut self, user_node: &str, room: &str) -> usize {
        let to_close: Vec<u16> = self
            .legs
            .iter()
            .filter_map(|(&port, leg)| {
                (leg.user_node == user_node && leg.room == room).then_some(port)
            })
            .collect();
        let count = to_close.len();
        for port in to_close {
            self.close_leg(port);
        }
        count
    }

    /// Close all forwarding legs belonging to `user_node` across every room.
    pub fn close_user_legs(&mut self, user_node: &str) -> usize {
        let to_close: Vec<u16> = self
            .legs
            .iter()
            .filter_map(|(&port, leg)| (leg.user_node == user_node).then_some(port))
            .collect();
        let count = to_close.len();
        for port in to_close {
            self.close_leg(port);
        }
        count
    }

    /// Close every open leg and clear all rooms.
    pub fn close_all(&mut self) {
        self.legs.clear();
        self.rooms.clear();
    }

    /// Poll all non-blocking UDP sockets once and forward eligible voice frames.
    ///
    /// Returns the total number of packets forwarded to recipients during this poll.
    pub fn poll_once(&mut self) -> usize {
        let ports: Vec<u16> = self.legs.keys().copied().collect();
        let mut forwarded_total = 0usize;
        let mut buf = [0u8; MAX_DATAGRAM];

        for port in ports {
            loop {
                let recv = match self.legs.get(&port) {
                    Some(leg) => leg.socket.recv_from(&mut buf),
                    None => break,
                };
                let (len, src) = match recv {
                    Ok(res) => res,
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => break,
                };
                if let Some((room, kind, sender_node, ts, mut frame)) =
                    self.accept_packet(port, src, &buf[..len])
                {
                    if !self.gate.can_send(&sender_node, kind) {
                        if let Some(leg) = self.legs.get_mut(&port) {
                            leg.stats.gated_send = leg.stats.gated_send.saturating_add(1);
                        }
                        continue;
                    }
                    mark_forwarded(&mut frame);
                    let targets = self.rooms.get(&room).cloned().unwrap_or_default();
                    for target_port in targets {
                        if target_port == port {
                            continue;
                        }
                        let allowed = match self.legs.get(&target_port) {
                            Some(t) => self.gate.can_receive(&t.user_node, &sender_node, kind),
                            None => false,
                        };
                        if !allowed {
                            if let Some(t) = self.legs.get_mut(&target_port) {
                                t.stats.gated_receive = t.stats.gated_receive.saturating_add(1);
                            }
                            continue;
                        }
                        if let Some(t) = self.legs.get_mut(&target_port) {
                            if t.send_rtp_frame(PT_VOICE, &frame, ts) {
                                t.stats.forwarded_out = t.stats.forwarded_out.saturating_add(1);
                                forwarded_total += 1;
                            }
                        }
                    }
                }
            }
        }
        forwarded_total
    }

    fn accept_packet(
        &mut self,
        port: u16,
        src: SocketAddr,
        pkt: &[u8],
    ) -> Option<(String, VoiceChannelKind, String, u32, Vec<u8>)> {
        let leg = self.legs.get_mut(&port)?;
        if src.ip() != leg.want_ip {
            leg.stats.dropped_source = leg.stats.dropped_source.saturating_add(1);
            return None;
        }
        let frame = parse_client_frame(pkt)?;
        let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        let ts = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
        let sender_id = u32::from_be_bytes([frame[4], frame[5], frame[6], frame[7]]);
        let channel_id = u32::from_be_bytes([frame[8], frame[9], frame[10], frame[11]]);

        if sender_id == 0 {
            leg.stats.dropped_ids = leg.stats.dropped_ids.saturating_add(1);
            return None;
        }

        if let (Some(bound_sender), Some(bound_channel), Some(bound_ssrc)) =
            (leg.sender_id, leg.channel_id, leg.client_ssrc)
        {
            if bound_sender != sender_id || bound_channel != channel_id || bound_ssrc != ssrc {
                leg.stats.dropped_ids = leg.stats.dropped_ids.saturating_add(1);
                return None;
            }
        } else {
            leg.sender_id = Some(sender_id);
            leg.channel_id = Some(channel_id);
            leg.client_ssrc = Some(ssrc);
        }

        leg.peer = Some(src);
        leg.stats.packets_in = leg.stats.packets_in.saturating_add(1);

        // Idle frames latch the peer address without forwarding audio data.
        if frame.len() == FRAME_HEAD {
            return None;
        }
        Some((
            leg.room.clone(),
            leg.kind,
            leg.user_node.clone(),
            ts,
            frame.to_vec(),
        ))
    }
}
