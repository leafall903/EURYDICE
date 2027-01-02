//! Datagram-over-TCP framing, relay, and direct-UDP-first bridge.
//!
//! Each datagram travels on a TCP stream as a 2-byte big-endian length followed
//! by its payload bytes. EURYDICE's direct UDP path ([`crate::game_link`]) and
//! end-to-end [`crate::game_link::LinkCipher`] encryption remain the default
//! primary transport; this module is a transport-level fallback for networks
//! that block or throttle UDP, carrying already-encrypted datagrams verbatim.
//!
//! Provenance: framing protocol (`PORT_MARK`, `VOICE_LATEST`), per-source /
//! separate game-vs-voice stream caps, and direct-UDP-first fallback timing
//! adapted from OpenWatch `internal/dgramtcp/dgramtcp.go` (commit `45b5c2ce`,
//! `LicenseRef-OpenWatch-Snapshot-1.0`).

use std::{
    collections::HashMap,
    fmt,
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Reserved frame length prefix indicating that the next 2 bytes name a target
/// UDP port from an allowed [`PortRange`] instead of the relay's default target.
///
/// No IPv4 UDP datagram can be 65,535 bytes long (65,507 bytes max payload), so
/// a regular datagram stream never starts with this sentinel.
pub const PORT_MARK: u16 = 0xFFFF;

/// Maximum datagram payload encodable in a wire frame (`PORT_MARK` is reserved).
pub const MAX_WIRE_DATAGRAM: usize = (u16::MAX - 1) as usize;

/// Maximum datagram size for encrypted [`crate::game_link`] packets.
pub const GAME_LINK_MAX_DATAGRAM: usize = crate::game_link::MAX_DATAGRAM;

/// Default idle timeout before a relay closes an inactive stream.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// Default deadline for a newly accepted stream to deliver its first frame.
pub const DEFAULT_INITIAL_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Default simultaneous stream cap per class (game and voice are counted apart
/// so voice traffic never starves game streams).
pub const DEFAULT_MAX_STREAMS: usize = 64;

/// Default cap on simultaneous relay streams accepted from a single source IP.
pub const DEFAULT_MAX_CONNS_PER_SOURCE: usize = 8;

/// Number of complete frames that may sit buffered behind a voice/real-time
/// frame before the older frame is dropped to prevent TCP stall backlog.
pub const VOICE_LATEST: usize = 5;

/// Default initial wait for a direct UDP answer before falling back to TCP.
pub const DIRECT_WAIT: Duration = Duration::from_secs(3);

/// Default quiet period after the last direct UDP answer before falling back.
pub const DIRECT_QUIET: Duration = Duration::from_secs(5);

const FRAME_HEADER_LEN: usize = 2;
const PORT_HEADER_LEN: usize = 4;
const READER_BUF_CAPACITY: usize = 64 * 1024;
const DISCARD_CHUNK_LEN: usize = 4 * 1024;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const SOCKET_READ_POLL: Duration = Duration::from_millis(50);

/// Error returned when reading, writing, or validating a framed datagram stream.
#[derive(Debug)]
pub enum FrameError {
    Io(io::Error),
    Oversized { len: usize, max: usize },
    InvalidPortMark,
    PortNotAllowed(u16),
    UnexpectedEof,
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "stream I/O error: {err}"),
            Self::Oversized { len, max } => {
                write!(f, "frame length {len} exceeds maximum {max}")
            }
            Self::InvalidPortMark => f.write_str("incomplete port-mark header"),
            Self::PortNotAllowed(port) => write!(f, "UDP port {port} is not in allowed range"),
            Self::UnexpectedEof => f.write_str("unexpected EOF inside framed datagram"),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Optional contiguous UDP port range that a stream may select via [`PORT_MARK`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortRange {
    pub first: u16,
    pub last: u16,
}

impl PortRange {
    pub const fn disabled() -> Self {
        Self { first: 0, last: 0 }
    }

    pub const fn allows(self, port: u16) -> bool {
        self.first != 0 && port >= self.first && port <= self.last
    }
}

/// Configuration for [`relay_ports`].
#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub max_streams: usize,
    pub max_conns_per_source: usize,
    pub idle_timeout: Duration,
    pub initial_read_timeout: Duration,
    pub max_frame_len: usize,
    pub ports: PortRange,
    pub voice_latest: usize,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            max_streams: DEFAULT_MAX_STREAMS,
            max_conns_per_source: DEFAULT_MAX_CONNS_PER_SOURCE,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            initial_read_timeout: DEFAULT_INITIAL_READ_TIMEOUT,
            max_frame_len: MAX_WIRE_DATAGRAM,
            ports: PortRange::disabled(),
            voice_latest: VOICE_LATEST,
        }
    }
}

/// Direct-UDP-first configuration for [`bridge_direct`].
#[derive(Clone, Debug)]
pub struct DirectConfig {
    /// Game server UDP address to probe directly before falling back to TCP.
    /// `None` forces every source directly into a TCP relay stream.
    pub addr: Option<SocketAddr>,
    pub wait: Duration,
    pub quiet: Duration,
    /// When non-zero, drops an incoming stream frame if at least this many
    /// complete frames are already buffered behind it.
    pub latest: usize,
}

impl Default for DirectConfig {
    fn default() -> Self {
        Self {
            addr: None,
            wait: DIRECT_WAIT,
            quiet: DIRECT_QUIET,
            latest: 0,
        }
    }
}

/// Configuration for [`bridge`] and [`bridge_direct`].
#[derive(Clone, Debug)]
pub struct BridgeConfig {
    pub max_streams: usize,
    pub max_frame_len: usize,
    pub direct: DirectConfig,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            max_streams: DEFAULT_MAX_STREAMS,
            max_frame_len: MAX_WIRE_DATAGRAM,
            direct: DirectConfig::default(),
        }
    }
}

/// Write a 4-byte port selection header (`PORT_MARK` + big-endian `port`).
pub fn write_port_header<W: Write>(writer: &mut W, port: u16) -> Result<(), FrameError> {
    let mark = PORT_MARK.to_be_bytes();
    let p = port.to_be_bytes();
    writer.write_all(&[mark[0], mark[1], p[0], p[1]])?;
    Ok(())
}

/// Write a length-prefixed datagram frame after enforcing `max_frame_len`.
pub fn write_frame<W: Write>(
    writer: &mut W,
    payload: &[u8],
    max_frame_len: usize,
) -> Result<(), FrameError> {
    let limit = max_frame_len.min(MAX_WIRE_DATAGRAM);
    if payload.len() > limit {
        return Err(FrameError::Oversized {
            len: payload.len(),
            max: limit,
        });
    }
    let header = (payload.len() as u16).to_be_bytes();
    writer.write_all(&header)?;
    writer.write_all(payload)?;
    Ok(())
}

/// Read one framed datagram into a freshly allocated `Vec<u8>`.
///
/// Validates the 2-byte length against `max_frame_len` before allocating so an
/// oversized length prefix cannot trigger unbounded memory allocation. Returns
/// `Ok(None)` on clean EOF at a frame boundary.
pub fn read_frame<R: Read>(
    reader: &mut R,
    max_frame_len: usize,
) -> Result<Option<Vec<u8>>, FrameError> {
    let mut out = Vec::new();
    if read_frame_into(reader, &mut out, max_frame_len)? {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}

/// Read one framed datagram into `out`, validating length before resizing.
///
/// Returns `Ok(false)` on clean EOF at a frame boundary.
pub fn read_frame_into<R: Read>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_frame_len: usize,
) -> Result<bool, FrameError> {
    let Some(len) = read_frame_len(reader)? else {
        return Ok(false);
    };
    let limit = max_frame_len.min(MAX_WIRE_DATAGRAM);
    if len > limit {
        return Err(FrameError::Oversized { len, max: limit });
    }
    out.resize(len, 0);
    if len > 0 {
        read_exact_eof_as_error(reader, &mut out[..len])?;
    }
    Ok(true)
}

fn read_frame_len<R: Read>(reader: &mut R) -> Result<Option<usize>, FrameError> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    let mut filled = 0;
    while filled < FRAME_HEADER_LEN {
        match reader.read(&mut header[filled..]) {
            Ok(0) => {
                if filled == 0 {
                    return Ok(None);
                }
                return Err(FrameError::UnexpectedEof);
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(FrameError::Io(err)),
        }
    }
    Ok(Some(usize::from(u16::from_be_bytes(header))))
}

fn read_exact_eof_as_error<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<(), FrameError> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Err(FrameError::UnexpectedEof),
        Err(err) => Err(FrameError::Io(err)),
    }
}

fn discard_exact<R: Read>(reader: &mut R, mut remaining: usize) -> Result<(), FrameError> {
    let mut scratch = [0u8; DISCARD_CHUNK_LEN];
    while remaining > 0 {
        let to_read = remaining.min(scratch.len());
        read_exact_eof_as_error(reader, &mut scratch[..to_read])?;
        remaining -= to_read;
    }
    Ok(())
}

/// Buffered reader for framed datagrams supporting port-mark peeking,
/// zero-overallocation oversized-frame skipping, and stale-frame detection.
pub struct FrameReader<R: Read> {
    inner: BufReader<R>,
    max_frame_len: usize,
    pending_header: Option<[u8; FRAME_HEADER_LEN]>,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R, max_frame_len: usize) -> Self {
        Self {
            inner: BufReader::with_capacity(READER_BUF_CAPACITY, inner),
            max_frame_len: max_frame_len.min(MAX_WIRE_DATAGRAM),
            pending_header: None,
        }
    }

    pub fn max_frame_len(&self) -> usize {
        self.max_frame_len
    }

    /// Inspect the stream's opening 2 bytes for [`PORT_MARK`].
    ///
    /// If present, consumes the 4-byte port header and returns `Ok(Some(port))`.
    /// Otherwise leaves the buffered bytes untouched and returns `Ok(None)`.
    pub fn peek_port_header(&mut self) -> Result<Option<u16>, FrameError> {
        let available = self.inner.fill_buf()?;
        if available.is_empty() {
            return Err(FrameError::UnexpectedEof);
        }
        if available.len() < FRAME_HEADER_LEN {
            // Only one byte is available; read through the slow path so we do
            // not lose it when checking whether a port mark follows.
            let first = available[0];
            self.inner.consume(1);
            let mut second = [0u8; 1];
            read_exact_eof_as_error(&mut self.inner, &mut second)?;
            let marker = u16::from_be_bytes([first, second[0]]);
            if marker == PORT_MARK {
                let mut port_bytes = [0u8; 2];
                read_exact_eof_as_error(&mut self.inner, &mut port_bytes)?;
                return Ok(Some(u16::from_be_bytes(port_bytes)));
            }
            // Non-port-mark stream whose first header arrived split across reads:
            // retain both bytes so the next frame read consumes them intact.
            self.pending_header = Some([first, second[0]]);
            return Ok(None);
        }
        let marker = u16::from_be_bytes([available[0], available[1]]);
        if marker != PORT_MARK {
            return Ok(None);
        }
        let mut header = [0u8; PORT_HEADER_LEN];
        read_exact_eof_as_error(&mut self.inner, &mut header)?;
        Ok(Some(u16::from_be_bytes([header[2], header[3]])))
    }

    fn next_frame_len(&mut self) -> Result<Option<usize>, FrameError> {
        if let Some(header) = self.pending_header.take() {
            return Ok(Some(usize::from(u16::from_be_bytes(header))));
        }
        read_frame_len(&mut self.inner)
    }

    /// Read the next frame into `out`, returning `Err(FrameError::Oversized)`
    /// without allocating if its length exceeds `max_frame_len`.
    pub fn read_frame_into(&mut self, out: &mut Vec<u8>) -> Result<bool, FrameError> {
        let Some(len) = self.next_frame_len()? else {
            return Ok(false);
        };
        let limit = self.max_frame_len.min(MAX_WIRE_DATAGRAM);
        if len > limit {
            return Err(FrameError::Oversized { len, max: limit });
        }
        out.resize(len, 0);
        if len > 0 {
            read_exact_eof_as_error(&mut self.inner, &mut out[..len])?;
        }
        Ok(true)
    }

    /// Read the next valid frame into `out`, discarding any oversized frames
    /// using a fixed stack buffer so memory stays bounded.
    ///
    /// Returns `(has_frame, dropped_oversized_count)`.
    pub fn read_frame_skip_oversized(
        &mut self,
        out: &mut Vec<u8>,
    ) -> Result<(bool, u64), FrameError> {
        let mut dropped = 0u64;
        loop {
            let Some(len) = self.next_frame_len()? else {
                return Ok((false, dropped));
            };
            if len > self.max_frame_len {
                discard_exact(&mut self.inner, len)?;
                dropped = dropped.saturating_add(1);
                continue;
            }
            out.resize(len, 0);
            if len > 0 {
                read_exact_eof_as_error(&mut self.inner, &mut out[..len])?;
            }
            return Ok((true, dropped));
        }
    }

    /// Return `true` if at least `most` complete frames are already buffered in
    /// the reader behind the frame just consumed (without issuing any I/O).
    pub fn is_behind(&self, most: usize) -> bool {
        if most == 0 {
            return false;
        }
        let mut remaining = self.inner.buffer();
        for _ in 0..most {
            if remaining.len() < FRAME_HEADER_LEN {
                return false;
            }
            let frame_len = usize::from(u16::from_be_bytes([remaining[0], remaining[1]]));
            let total = FRAME_HEADER_LEN + frame_len;
            if remaining.len() < total {
                return false;
            }
            remaining = &remaining[total..];
        }
        true
    }
}

/// Statistics returned when a relay or bridge finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayStats {
    pub accepted_streams: u64,
    pub rejected_streams: u64,
    pub dropped_oversized: u64,
}

fn normalize_ip(addr: SocketAddr) -> IpAddr {
    match addr.ip() {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    }
}

fn bind_udp_for_target(target: SocketAddr) -> io::Result<UdpSocket> {
    let bind_addr = if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let udp = UdpSocket::bind(bind_addr)?;
    udp.connect(target)?;
    Ok(udp)
}

/// Run a datagram-over-TCP relay accepting connections on `listener` until
/// `shutdown` is set to `true`.
///
/// Each accepted TCP stream gets its own ephemeral UDP socket connected to
/// `target` (or a port inside `config.ports` when the stream begins with
/// [`PORT_MARK`]) so the server distinguishes players by source socket.
pub fn relay_ports(
    listener: TcpListener,
    target: SocketAddr,
    config: RelayConfig,
    shutdown: Arc<AtomicBool>,
) -> io::Result<RelayStats> {
    listener.set_nonblocking(true)?;
    let by_source: Arc<Mutex<HashMap<IpAddr, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let held_game = Arc::new(AtomicUsize::new(0));
    let held_voice = Arc::new(AtomicUsize::new(0));
    let dropped_oversized = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut accepted_streams = 0u64;
    let mut rejected_streams = 0u64;
    let mut handles = Vec::new();

    while !shutdown.load(Ordering::Acquire) {
        let (stream, peer) = match listener.accept() {
            Ok(pair) => pair,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL_INTERVAL);
                continue;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                return Err(err);
            }
        };

        let src_ip = normalize_ip(peer);
        let max_total = config.max_streams.saturating_mul(2);
        let current_total = held_game.load(Ordering::Acquire) + held_voice.load(Ordering::Acquire);
        if current_total >= max_total {
            rejected_streams += 1;
            drop(stream);
            continue;
        }

        let allowed = {
            let mut guard = by_source
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let count = guard.entry(src_ip).or_insert(0);
            if *count >= config.max_conns_per_source {
                false
            } else {
                *count += 1;
                true
            }
        };
        if !allowed {
            rejected_streams += 1;
            drop(stream);
            continue;
        }

        accepted_streams += 1;
        let cfg = config.clone();
        let shut = Arc::clone(&shutdown);
        let sources = Arc::clone(&by_source);
        let game_cnt = Arc::clone(&held_game);
        let voice_cnt = Arc::clone(&held_voice);
        let dropped = Arc::clone(&dropped_oversized);
        handles.push(thread::spawn(move || {
            let _source_guard = SourceSlotGuard {
                sources,
                ip: src_ip,
            };
            relay_single_stream(stream, target, &cfg, &shut, &game_cnt, &voice_cnt, &dropped);
        }));
    }

    for handle in handles {
        if let Err(panic) = handle.join() {
            std::panic::resume_unwind(panic);
        }
    }

    Ok(RelayStats {
        accepted_streams,
        rejected_streams,
        dropped_oversized: dropped_oversized.load(Ordering::Acquire),
    })
}

struct SourceSlotGuard {
    sources: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip: IpAddr,
}

impl Drop for SourceSlotGuard {
    fn drop(&mut self) {
        let mut guard = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(count) = guard.get_mut(&self.ip) {
            if *count <= 1 {
                guard.remove(&self.ip);
            } else {
                *count -= 1;
            }
        }
    }
}

struct AtomicSlotGuard<'a> {
    counter: &'a AtomicUsize,
}

impl Drop for AtomicSlotGuard<'_> {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_slot(counter: &AtomicUsize, limit: usize) -> Option<AtomicSlotGuard<'_>> {
    let prev = counter.fetch_add(1, Ordering::AcqRel);
    if prev >= limit {
        counter.fetch_sub(1, Ordering::AcqRel);
        return None;
    }
    Some(AtomicSlotGuard { counter })
}

fn relay_single_stream(
    stream: TcpStream,
    default_target: SocketAddr,
    config: &RelayConfig,
    shutdown: &AtomicBool,
    held_game: &AtomicUsize,
    held_voice: &AtomicUsize,
    dropped_oversized: &std::sync::atomic::AtomicU64,
) {
    // On Windows, `TcpListener::accept()` inherits non-blocking mode from the
    // listener. Reset to blocking so `initial_read_timeout` governs the first
    // read instead of returning `WouldBlock` and dropping the stream.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    if stream.set_nodelay(true).is_err() {
        return;
    }
    if stream
        .set_read_timeout(Some(config.initial_read_timeout))
        .is_err()
    {
        return;
    }
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = FrameReader::new(read_stream, config.max_frame_len);
    let named_port = match reader.peek_port_header() {
        Ok(port) => port,
        Err(_) => return,
    };
    let target = match named_port {
        Some(port) => {
            if !config.ports.allows(port) {
                return;
            }
            SocketAddr::new(default_target.ip(), port)
        }
        None => default_target,
    };
    let is_voice = named_port.is_some();
    let slot_counter = if is_voice { held_voice } else { held_game };
    let Some(_slot_guard) = try_acquire_slot(slot_counter, config.max_streams) else {
        return;
    };

    let Ok(udp_send) = bind_udp_for_target(target) else {
        return;
    };
    let Ok(udp_recv) = udp_send.try_clone() else {
        return;
    };
    if udp_recv.set_read_timeout(Some(SOCKET_READ_POLL)).is_err() {
        return;
    }
    if reader
        .inner
        .get_ref()
        .set_read_timeout(Some(config.idle_timeout))
        .is_err()
    {
        return;
    }

    let done = Arc::new(AtomicBool::new(false));
    let back_done = Arc::clone(&done);
    let mut write_stream = stream;
    let max_frame_len = config.max_frame_len;
    let back_handle = thread::spawn(move || {
        let mut buf = vec![0u8; max_frame_len.min(MAX_WIRE_DATAGRAM)];
        while !back_done.load(Ordering::Acquire) {
            match udp_recv.recv(&mut buf) {
                Ok(n) => {
                    if write_frame(&mut write_stream, &buf[..n], max_frame_len).is_err() {
                        break;
                    }
                }
                Err(err)
                    if err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut
                        || err.kind() == io::ErrorKind::Interrupted =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        let _shutdown_res = write_stream.shutdown(std::net::Shutdown::Both);
        back_done.store(true, Ordering::Release);
    });

    let mut frame = Vec::new();
    while !shutdown.load(Ordering::Acquire) && !done.load(Ordering::Acquire) {
        match reader.read_frame_skip_oversized(&mut frame) {
            Ok((true, dropped)) => {
                if dropped > 0 {
                    dropped_oversized.fetch_add(dropped, Ordering::AcqRel);
                }
                if is_voice && config.voice_latest > 0 && reader.is_behind(config.voice_latest) {
                    continue;
                }
                if let Err(err) = udp_send.send(&frame) {
                    if err.kind() == io::ErrorKind::ConnectionReset
                        || err.kind() == io::ErrorKind::NotConnected
                    {
                        break;
                    }
                }
            }
            Ok((false, dropped)) => {
                if dropped > 0 {
                    dropped_oversized.fetch_add(dropped, Ordering::AcqRel);
                }
                break;
            }
            Err(_) => break,
        }
    }

    done.store(true, Ordering::Release);
    if let Err(panic) = back_handle.join() {
        std::panic::resume_unwind(panic);
    }
}

fn unix_now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos().min(i64::MAX as u128) as i64)
}

struct BridgeSource {
    udp: Option<UdpSocket>,
    since: Instant,
    heard_unix_ns: Arc<AtomicI64>,
    stream: Option<TcpStream>,
    active: Arc<AtomicBool>,
}

/// Bridge local UDP datagrams on `local_udp` to a remote relay obtained from
/// `dial`, using TCP streams immediately (no direct UDP probing).
pub fn bridge<F>(local_udp: UdpSocket, dial: F, shutdown: Arc<AtomicBool>) -> io::Result<()>
where
    F: Fn() -> io::Result<TcpStream> + Send + Sync + 'static,
{
    bridge_direct(local_udp, BridgeConfig::default(), dial, shutdown)
}

/// Bridge local UDP datagrams on `local_udp`, trying `config.direct.addr` over
/// direct UDP first and falling back to TCP streams from `dial` if UDP goes
/// unanswered for `wait` (initial) or `quiet` (after receiving answers).
pub fn bridge_direct<F>(
    local_udp: UdpSocket,
    config: BridgeConfig,
    dial: F,
    shutdown: Arc<AtomicBool>,
) -> io::Result<()>
where
    F: Fn() -> io::Result<TcpStream> + Send + Sync + 'static,
{
    local_udp.set_read_timeout(Some(SOCKET_READ_POLL))?;
    let mut sources: HashMap<SocketAddr, BridgeSource> = HashMap::new();
    let blocked = Arc::new(AtomicBool::new(config.direct.addr.is_none()));
    let mut handles = Vec::new();
    let mut recv_buf = vec![0u8; config.max_frame_len.min(MAX_WIRE_DATAGRAM)];

    while !shutdown.load(Ordering::Acquire) {
        let (n, src) = match local_udp.recv_from(&mut recv_buf) {
            Ok(pair) => pair,
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut
                    || err.kind() == io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(err) => {
                if shutdown.load(Ordering::Acquire) {
                    break;
                }
                return Err(err);
            }
        };

        let now = Instant::now();
        if !sources.contains_key(&src) {
            if sources.len() >= config.max_streams {
                continue;
            }
            let heard_unix_ns = Arc::new(AtomicI64::new(0));
            let active = Arc::new(AtomicBool::new(true));
            let direct_udp = if !blocked.load(Ordering::Acquire) {
                config
                    .direct
                    .addr
                    .and_then(|addr| bind_udp_for_target(addr).ok())
            } else {
                None
            };
            if let Some(ref udp) = direct_udp {
                if let (Ok(udp_back), Ok(local_back)) = (udp.try_clone(), local_udp.try_clone()) {
                    let heard = Arc::clone(&heard_unix_ns);
                    let flag = Arc::clone(&active);
                    let shut = Arc::clone(&shutdown);
                    let max_len = config.max_frame_len;
                    handles.push(thread::spawn(move || {
                        if udp_back.set_read_timeout(Some(SOCKET_READ_POLL)).is_err() {
                            return;
                        }
                        let mut buf = vec![0u8; max_len.min(MAX_WIRE_DATAGRAM)];
                        while flag.load(Ordering::Acquire) && !shut.load(Ordering::Acquire) {
                            match udp_back.recv(&mut buf) {
                                Ok(len) => {
                                    heard.store(unix_now_ns(), Ordering::Release);
                                    let _sent = local_back.send_to(&buf[..len], src);
                                }
                                Err(err)
                                    if err.kind() == io::ErrorKind::WouldBlock
                                        || err.kind() == io::ErrorKind::TimedOut
                                        || err.kind() == io::ErrorKind::Interrupted =>
                                {
                                    continue;
                                }
                                Err(_) => continue,
                            }
                        }
                    }));
                }
            }
            sources.insert(
                src,
                BridgeSource {
                    udp: direct_udp,
                    since: now,
                    heard_unix_ns,
                    stream: None,
                    active,
                },
            );
        }

        let Some(entry) = sources.get_mut(&src) else {
            continue;
        };

        if let Some(ref udp) = entry.udp {
            let heard = entry.heard_unix_ns.load(Ordering::Acquire);
            let unanswered = if heard == 0 {
                now.duration_since(entry.since) > config.direct.wait
            } else {
                let elapsed_ns = unix_now_ns().saturating_sub(heard).max(0) as u64;
                Duration::from_nanos(elapsed_ns) > config.direct.quiet
            };
            if !unanswered {
                let _sent = udp.send(&recv_buf[..n]);
                continue;
            }
            entry.active.store(false, Ordering::Release);
            entry.udp = None;
            blocked.store(true, Ordering::Release);
        }

        if entry.stream.is_none() {
            let Ok(stream) = dial() else {
                continue;
            };
            if stream.set_nodelay(true).is_err() {
                continue;
            }
            let Ok(read_stream) = stream.try_clone() else {
                continue;
            };
            let Ok(local_back) = local_udp.try_clone() else {
                continue;
            };
            let active = Arc::new(AtomicBool::new(true));
            entry.active = Arc::clone(&active);
            let flag = Arc::clone(&active);
            let shut = Arc::clone(&shutdown);
            let max_len = config.max_frame_len;
            let latest = config.direct.latest;
            handles.push(thread::spawn(move || {
                let _timeout_res = read_stream.set_read_timeout(Some(SOCKET_READ_POLL));
                let mut reader = FrameReader::new(read_stream, max_len);
                let mut frame = Vec::new();
                while flag.load(Ordering::Acquire) && !shut.load(Ordering::Acquire) {
                    match reader.read_frame_skip_oversized(&mut frame) {
                        Ok((true, _dropped)) => {
                            if latest > 0 && reader.is_behind(latest) {
                                continue;
                            }
                            let _sent = local_back.send_to(&frame, src);
                        }
                        Ok((false, _)) => break,
                        Err(FrameError::Io(err))
                            if err.kind() == io::ErrorKind::WouldBlock
                                || err.kind() == io::ErrorKind::TimedOut
                                || err.kind() == io::ErrorKind::Interrupted =>
                        {
                            continue;
                        }
                        Err(_) => break,
                    }
                }
                flag.store(false, Ordering::Release);
            }));
            entry.stream = Some(stream);
        }

        if let Some(ref mut stream) = entry.stream {
            if write_frame(stream, &recv_buf[..n], config.max_frame_len).is_err() {
                entry.active.store(false, Ordering::Release);
                entry.stream = None;
            }
        }
    }

    for entry in sources.values() {
        entry.active.store(false, Ordering::Release);
        if let Some(ref stream) = entry.stream {
            let _shutdown_res = stream.shutdown(std::net::Shutdown::Both);
        }
    }
    for handle in handles {
        if let Err(panic) = handle.join() {
            std::panic::resume_unwind(panic);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game_link::{KIND_FRAME, LinkCipher, Packet};
    use std::io::Cursor;

    fn link_pair() -> (LinkCipher, LinkCipher) {
        let client_key = std::array::from_fn(|i| i as u8);
        let server_key = std::array::from_fn(|i| 32 + i as u8);
        (
            LinkCipher::with_salts(client_key, server_key, *b"clients!", *b"servers!"),
            LinkCipher::with_salts(server_key, client_key, *b"servers!", *b"clients!"),
        )
    }

    #[test]
    fn frame_round_trip_and_port_header() {
        let mut wire = Vec::new();
        write_port_header(&mut wire, 41_234).unwrap();
        write_frame(&mut wire, b"hello", MAX_WIRE_DATAGRAM).unwrap();
        write_frame(&mut wire, b"", MAX_WIRE_DATAGRAM).unwrap();

        let mut reader = FrameReader::new(Cursor::new(wire), MAX_WIRE_DATAGRAM);
        assert_eq!(reader.peek_port_header().unwrap(), Some(41_234));
        let mut out = Vec::new();
        assert!(reader.read_frame_into(&mut out).unwrap());
        assert_eq!(out, b"hello");
        assert!(reader.read_frame_into(&mut out).unwrap());
        assert!(out.is_empty());
        assert!(!reader.read_frame_into(&mut out).unwrap());
    }

    #[test]
    fn oversized_frame_rejected_without_allocation_and_skipped() {
        // Declared length is 50_000 (> max_frame_len = 16); payload matches so
        // skip_oversized drains it and recovers the following valid frame.
        let mut wire = Vec::new();
        wire.extend_from_slice(&50_000u16.to_be_bytes());
        wire.extend(std::iter::repeat_n(0xABu8, 50_000));
        write_frame(&mut wire, b"ok!", 16).unwrap();

        let mut strict = Cursor::new(&wire);
        let mut out = Vec::new();
        let err = read_frame_into(&mut strict, &mut out, 16).unwrap_err();
        assert!(matches!(
            err,
            FrameError::Oversized {
                len: 50_000,
                max: 16
            }
        ));
        assert_eq!(out.capacity(), 0);

        let mut reader = FrameReader::new(Cursor::new(&wire), 16);
        let (has_frame, dropped) = reader.read_frame_skip_oversized(&mut out).unwrap();
        assert!(has_frame);
        assert_eq!(dropped, 1);
        assert_eq!(out, b"ok!");

        let err = write_frame(&mut Vec::new(), &[0u8; 17], 16).unwrap_err();
        assert!(matches!(err, FrameError::Oversized { len: 17, max: 16 }));
    }

    #[test]
    fn is_behind_detects_buffered_voice_backlog() {
        let mut wire = Vec::new();
        for i in 0..6u8 {
            write_frame(&mut wire, &[i; 4], MAX_WIRE_DATAGRAM).unwrap();
        }
        let mut reader = FrameReader::new(Cursor::new(wire), MAX_WIRE_DATAGRAM);
        let mut out = Vec::new();
        assert!(reader.read_frame_into(&mut out).unwrap());
        assert_eq!(out, [0u8; 4]);
        assert!(reader.is_behind(VOICE_LATEST));
        assert!(reader.read_frame_into(&mut out).unwrap());
        assert!(!reader.is_behind(VOICE_LATEST));
    }

    #[test]
    fn port_range_validation() {
        assert!(!PortRange::disabled().allows(0));
        assert!(!PortRange::disabled().allows(1000));
        let range = PortRange {
            first: 30_000,
            last: 30_002,
        };
        assert!(!range.allows(29_999));
        assert!(range.allows(30_000));
        assert!(range.allows(30_002));
        assert!(!range.allows(30_003));
    }

    #[test]
    fn encrypted_game_link_datagrams_round_trip_through_relay_and_bridge() {
        let (server_cipher, client_cipher) = link_pair();

        // Mock game server echoing encrypted packets with a server-sealed reply.
        let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server_udp.local_addr().unwrap();
        server_udp
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shut = Arc::clone(&shutdown);
        let server_thread = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            while !server_shut.load(Ordering::Acquire) {
                match server_udp.recv_from(&mut buf) {
                    Ok((n, peer)) => {
                        if let Ok(pkt) = server_cipher.open(&buf[..n]) {
                            let reply = Packet {
                                conn: pkt.conn,
                                kind: KIND_FRAME,
                                seq: pkt.seq,
                                ack: pkt.seq + 1,
                                ack_bits: 1,
                                flags: pkt.flags,
                                payload: pkt.payload,
                            };
                            let sealed = server_cipher.seal(&reply).unwrap();
                            server_udp.send_to(&sealed, peer).unwrap();
                        }
                    }
                    Err(err)
                        if err.kind() == io::ErrorKind::WouldBlock
                            || err.kind() == io::ErrorKind::TimedOut =>
                    {
                        continue;
                    }
                    Err(_) => break,
                }
            }
        });

        let relay_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let relay_shut = Arc::clone(&shutdown);
        let relay_cfg = RelayConfig {
            max_frame_len: GAME_LINK_MAX_DATAGRAM,
            idle_timeout: Duration::from_secs(5),
            initial_read_timeout: Duration::from_secs(5),
            ..RelayConfig::default()
        };
        let relay_thread = thread::spawn(move || {
            relay_ports(relay_listener, server_addr, relay_cfg, relay_shut).unwrap()
        });

        let bridge_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bridge_addr = bridge_udp.local_addr().unwrap();
        let bridge_shut = Arc::clone(&shutdown);
        let bridge_cfg = BridgeConfig {
            max_frame_len: GAME_LINK_MAX_DATAGRAM,
            ..BridgeConfig::default()
        };
        let bridge_thread = thread::spawn(move || {
            bridge_direct(
                bridge_udp,
                bridge_cfg,
                move || TcpStream::connect(relay_addr),
                bridge_shut,
            )
            .unwrap();
        });

        let client_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        client_udp
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();

        let pkt = Packet {
            conn: 42,
            kind: KIND_FRAME,
            seq: 7,
            ack: 0,
            ack_bits: 0,
            flags: 0,
            payload: b"encrypted-over-tcp".to_vec(),
        };
        let sealed = client_cipher.seal(&pkt).unwrap();

        // Retry UDP send on timeout so a loaded CI host cannot drop the first
        // datagram while the bridge/relay threads finish spinning up.
        let mut reply_buf = [0u8; 2048];
        let deadline = Instant::now() + Duration::from_secs(10);
        let n = loop {
            client_udp.send_to(&sealed, bridge_addr).unwrap();
            match client_udp.recv_from(&mut reply_buf) {
                Ok((n, _)) => break n,
                Err(err)
                    if (err.kind() == io::ErrorKind::WouldBlock
                        || err.kind() == io::ErrorKind::TimedOut)
                        && Instant::now() < deadline =>
                {
                    continue;
                }
                Err(err) => panic!("timed out waiting for encrypted relay echo: {err}"),
            }
        };
        let opened = client_cipher.open(&reply_buf[..n]).unwrap();
        assert_eq!(opened.conn, 42);
        assert_eq!(opened.seq, 7);
        assert_eq!(opened.ack, 8);
        assert_eq!(opened.payload, b"encrypted-over-tcp");

        shutdown.store(true, Ordering::Release);
        bridge_thread.join().unwrap();
        let stats = relay_thread.join().unwrap();
        assert_eq!(stats.accepted_streams, 1);
        assert_eq!(stats.dropped_oversized, 0);
        server_thread.join().unwrap();
    }

    #[test]
    fn relay_drops_oversized_frame_and_forwards_next_valid_datagram() {
        let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server_udp.local_addr().unwrap();
        server_udp
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();

        let relay_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let shutdown = Arc::new(AtomicBool::new(false));
        let relay_shut = Arc::clone(&shutdown);
        let relay_cfg = RelayConfig {
            max_frame_len: 64,
            idle_timeout: Duration::from_secs(5),
            initial_read_timeout: Duration::from_secs(5),
            ..RelayConfig::default()
        };
        let relay_thread = thread::spawn(move || {
            relay_ports(relay_listener, server_addr, relay_cfg, relay_shut).unwrap()
        });

        let mut client_tcp = TcpStream::connect(relay_addr).unwrap();
        client_tcp.set_nodelay(true).unwrap();

        // Send an oversized frame followed by a valid frame.
        client_tcp.write_all(&512u16.to_be_bytes()).unwrap();
        client_tcp.write_all(&[0xEEu8; 512]).unwrap();
        write_frame(&mut client_tcp, b"after-drop", 64).unwrap();
        client_tcp.flush().unwrap();

        let mut buf = [0u8; 128];
        let (n, _) = server_udp.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"after-drop");

        drop(client_tcp);
        shutdown.store(true, Ordering::Release);
        let stats = relay_thread.join().unwrap();
        assert_eq!(stats.accepted_streams, 1);
        assert_eq!(stats.dropped_oversized, 1);
    }
}
