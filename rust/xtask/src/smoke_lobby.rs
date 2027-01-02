//! Standalone headless fake-client lobby smoke CLI (`cargo xtask smoke-lobby`).
//!
//! Connects to a loopback lobby server, completes the retail 104319 handshake
//! and frame announcement using `orpheus-wire` primitives, optionally sends an
//! empty schema-encoded login message, and strictly decodes every server frame.
//! Any malformed frame, unannounced wire index, truncated header, or framing
//! error increments `bad` and causes a non-zero exit status.
//!
//! Design provenance:
//! - Smoke-runner flow (`Run`, `Summary`, `OK`/`BAD` accounting) adapted from
//!   OpenWatch `internal/fakeclient/run.go` and `internal/fakeclient/fakeclient.go`
//!   (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`).
//! - EURYDICE retains the full `LobbyClient`/`GameClient` inside `HybridLiveRig`
//!   (`CMP-T06`) for L3 conformance; this submodule reuses `orpheus-wire` JAM
//!   cipher, framing, and codec primitives directly with zero duplication.

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use orpheus_wire::jam_cipher::Jam;
use orpheus_wire::jam_codec::{Fields, Schemas, Value};
use orpheus_wire::jam_framing::{self, ANNOUNCE, CONTROL_WIRE, FrameReader};
use sha2::Sha256;

const HELLO_CLIENT: &[u8; 17] = b"HELLO PRO CLIENT\0";
const HELLO_SERVER: &[u8; 17] = b"HELLO PRO SERVER\0";
const ZERO_KEY: [u8; 32] = [0; 32];
const NONCE_SIZE: usize = 32;
const CHALLENGE_SIZE: usize = 2 * NONCE_SIZE + 1;
const STATE_BLOB_SIZE: usize = 292;
const HANDSHAKE_RESPONSE_SIZE: usize = 32 + STATE_BLOB_SIZE;
const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_READ_SLICE: Duration = Duration::from_millis(200);
const DEFAULT_WAIT: Duration = Duration::from_millis(1500);
const MAX_PREVIEW_BYTES: usize = 110;
const DEFAULT_CONN_ID: u64 = 0;
const PROOF_TAG: u64 = 1;

type HmacSha256 = Hmac<Sha256>;

/// Options controlling a single headless lobby smoke run.
#[derive(Clone, Debug)]
pub struct SmokeOptions {
    pub addr: String,
    pub schemas_path: Option<PathBuf>,
    pub groups: Vec<u32>,
    pub login: Option<(u32, u32)>,
    pub wait: Duration,
    pub io_timeout: Duration,
    pub max_frame_bytes: Option<usize>,
}

/// Counts of decoded and malformed frames observed during a smoke run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SmokeSummary {
    pub ok: usize,
    pub bad: usize,
    pub control: usize,
    pub frame_errors: usize,
}

impl SmokeSummary {
    /// Returns true when any frame failed strict decoding or framing checks.
    pub fn has_bad(&self) -> bool {
        self.bad > 0
    }
}

struct FrameOutcome {
    crc: Option<u32>,
    id: Option<u32>,
    size: usize,
    preview: String,
    err: Option<String>,
}

/// CLI entrypoint for `cargo xtask smoke-lobby`.
pub fn run_cli(args: &[String]) -> Result<(), String> {
    let opts = parse_args(args)?;
    let schemas = match &opts.schemas_path {
        Some(path) => {
            Some(Schemas::load(path).map_err(|e| format!("load schemas {}: {e}", path.display()))?)
        }
        None => None,
    };
    let mut stdout = io::stdout();
    let summary = run_smoke(&opts, schemas.as_ref(), &mut stdout)?;
    if summary.has_bad() {
        return Err(format!(
            "smoke-lobby finished with {} bad frame(s) ({} ok, {} control, {} framing error(s))",
            summary.bad, summary.ok, summary.control, summary.frame_errors
        ));
    }
    Ok(())
}

fn parse_args(args: &[String]) -> Result<SmokeOptions, String> {
    let mut addr: Option<String> = None;
    let mut schemas_path: Option<PathBuf> = None;
    let mut groups: Vec<u32> = Vec::new();
    let mut login_crc: Option<u32> = None;
    let mut login_id: Option<u32> = None;
    let mut wait = DEFAULT_WAIT;
    let mut max_frame_bytes: Option<usize> = None;

    let mut i = 0;
    while i < args.len() {
        let flag = args[i].as_str();
        let next = |idx: usize, name: &str| -> Result<&str, String> {
            args.get(idx + 1)
                .map(String::as_str)
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match flag {
            "--addr" => {
                addr = Some(next(i, flag)?.to_owned());
                i += 2;
            }
            "--schemas" => {
                schemas_path = Some(PathBuf::from(next(i, flag)?));
                i += 2;
            }
            "--groups" => {
                let raw = next(i, flag)?;
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    groups.push(parse_u32_hex_or_dec(trimmed, "--groups")?);
                }
                i += 2;
            }
            "--login-crc" => {
                login_crc = Some(parse_u32_hex_or_dec(next(i, flag)?, "--login-crc")?);
                i += 2;
            }
            "--login-id" => {
                let raw = next(i, flag)?;
                let id = raw
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --login-id '{raw}': {e}"))?;
                login_id = Some(id);
                i += 2;
            }
            "--wait-ms" => {
                let raw = next(i, flag)?;
                let ms = raw
                    .parse::<u64>()
                    .map_err(|e| format!("invalid --wait-ms '{raw}': {e}"))?;
                wait = Duration::from_millis(ms);
                i += 2;
            }
            "--max-frame-bytes" => {
                let raw = next(i, flag)?;
                let limit = raw
                    .parse::<usize>()
                    .map_err(|e| format!("invalid --max-frame-bytes '{raw}': {e}"))?;
                max_frame_bytes = Some(limit);
                i += 2;
            }
            other => {
                return Err(format!(
                    "unknown smoke-lobby flag '{other}'; expected --addr HOST:PORT [--schemas PATH] [--groups CRC,...] [--login-crc CRC --login-id ID] [--wait-ms MS] [--max-frame-bytes N]"
                ));
            }
        }
    }

    let addr = addr.ok_or_else(|| "usage: cargo xtask smoke-lobby --addr HOST:PORT".to_owned())?;
    let login = match (login_crc, login_id) {
        (Some(crc), Some(id)) => Some((crc, id)),
        (None, None) => None,
        _ => return Err("--login-crc and --login-id must be provided together".to_owned()),
    };

    Ok(SmokeOptions {
        addr,
        schemas_path,
        groups,
        login,
        wait,
        io_timeout: DEFAULT_IO_TIMEOUT,
        max_frame_bytes,
    })
}

fn parse_u32_hex_or_dec(raw: &str, flag: &str) -> Result<u32, String> {
    if let Some(hex) = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).map_err(|e| format!("invalid hex {flag} '{raw}': {e}"))
    } else if raw.len() == 8 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
        u32::from_str_radix(raw, 16).map_err(|e| format!("invalid hex {flag} '{raw}': {e}"))
    } else {
        raw.parse::<u32>()
            .map_err(|e| format!("invalid {flag} '{raw}': {e}"))
    }
}

fn hmac_proof(first: &[u8], second: &[u8]) -> Result<[u8; 32], String> {
    let mut mac = HmacSha256::new_from_slice(&ZERO_KEY)
        .map_err(|e| format!("init HMAC-SHA256 failed: {e}"))?;
    mac.update(first);
    mac.update(second);
    Ok(mac.finalize().into_bytes().into())
}

/// Runs the client side of the retail 104319 loopback lobby handshake.
fn client_handshake(stream: &mut TcpStream, timeout: Duration) -> Result<(Jam, Jam), String> {
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set_read_timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set_write_timeout: {e}"))?;

    stream
        .write_all(HELLO_CLIENT)
        .map_err(|e| format!("write client hello: {e}"))?;
    let mut server_hello = [0u8; HELLO_SERVER.len()];
    stream
        .read_exact(&mut server_hello)
        .map_err(|e| format!("read server hello: {e}"))?;
    if &server_hello != HELLO_SERVER {
        return Err(format!("unexpected server hello: {server_hello:?}"));
    }

    let mut client_nonce = [0u8; NONCE_SIZE];
    getrandom::fill(&mut client_nonce).map_err(|e| format!("generate client nonce: {e}"))?;
    let mut hello_nonce = [0u8; 8 + NONCE_SIZE];
    hello_nonce[..8].copy_from_slice(&DEFAULT_CONN_ID.to_le_bytes());
    hello_nonce[8..].copy_from_slice(&client_nonce);
    stream
        .write_all(&hello_nonce)
        .map_err(|e| format!("write client nonce: {e}"))?;

    let mut challenge = [0u8; CHALLENGE_SIZE];
    stream
        .read_exact(&mut challenge)
        .map_err(|e| format!("read server challenge: {e}"))?;
    let server_nonce = &challenge[NONCE_SIZE + 1..];

    let client_proof = hmac_proof(&client_nonce, server_nonce)?;
    let mut proof_msg = [0u8; 8 + 32];
    proof_msg[..8].copy_from_slice(&PROOF_TAG.to_le_bytes());
    proof_msg[8..].copy_from_slice(&client_proof);
    stream
        .write_all(&proof_msg)
        .map_err(|e| format!("write client proof: {e}"))?;

    let mut response = [0u8; HANDSHAKE_RESPONSE_SIZE];
    stream
        .read_exact(&mut response)
        .map_err(|e| format!("read handshake state response: {e}"))?;
    let expected_server_proof = hmac_proof(server_nonce, &client_nonce)?;
    if response[..32] != expected_server_proof {
        return Err("server proof mismatch".to_owned());
    }

    let mut rx = Jam::new(&client_proof);
    rx.crypt_in_place(&mut response[32..]);
    let tx = Jam::new(&expected_server_proof);
    Ok((tx, rx))
}

fn build_announcement(groups: &[u32]) -> Result<Vec<u8>, String> {
    let count =
        u32::try_from(groups.len()).map_err(|_| "announced group count exceeds u32".to_owned())?;
    let mut payload = Vec::with_capacity(6 + groups.len() * 4);
    payload.push(CONTROL_WIRE);
    payload.push(ANNOUNCE);
    payload.extend_from_slice(&count.to_le_bytes());
    for group in groups {
        payload.extend_from_slice(&group.to_le_bytes());
    }
    Ok(payload)
}

fn truncate_preview(text: &str) -> &str {
    if text.len() <= MAX_PREVIEW_BYTES {
        return text;
    }
    let mut end = MAX_PREVIEW_BYTES;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn decode_frame(
    frame: &[u8],
    crc_at: &BTreeMap<u8, u32>,
    schemas: Option<&Schemas>,
) -> Option<FrameOutcome> {
    let Some(&wire) = frame.first() else {
        return Some(FrameOutcome {
            crc: None,
            id: None,
            size: 0,
            preview: String::new(),
            err: Some("empty frame payload".to_owned()),
        });
    };
    if wire == CONTROL_WIRE {
        return None;
    }
    let Some(&crc) = crc_at.get(&wire) else {
        return Some(FrameOutcome {
            crc: None,
            id: None,
            size: frame.len(),
            preview: String::new(),
            err: Some(format!("wire index {wire} was never announced")),
        });
    };
    let Some(schemas) = schemas else {
        if frame.len() < 2 {
            return Some(FrameOutcome {
                crc: Some(crc),
                id: None,
                size: frame.len(),
                preview: String::new(),
                err: Some("truncated non-control frame header".to_owned()),
            });
        }
        return Some(FrameOutcome {
            crc: Some(crc),
            id: Some(u32::from(frame[1])),
            size: frame.len().saturating_sub(2),
            preview: "(framing-only; no --schemas loaded)".to_owned(),
            err: None,
        });
    };

    let (id, body) = match schemas.split(crc, frame) {
        Ok(parts) => parts,
        Err(err) => {
            return Some(FrameOutcome {
                crc: Some(crc),
                id: None,
                size: frame.len(),
                preview: String::new(),
                err: Some(err.to_string()),
            });
        }
    };
    match schemas.decode(crc, id, body, true) {
        Ok(fields) => {
            let rendered = format!("{}", Value::Struct(fields).to_jsonable());
            Some(FrameOutcome {
                crc: Some(crc),
                id: Some(id),
                size: body.len(),
                preview: truncate_preview(&rendered).to_owned(),
                err: None,
            })
        }
        Err(err) => Some(FrameOutcome {
            crc: Some(crc),
            id: Some(id),
            size: body.len(),
            preview: String::new(),
            err: Some(err.to_string()),
        }),
    }
}

fn report_outcome(out: &mut impl Write, outcome: &FrameOutcome) -> Result<(), String> {
    let tag = match (outcome.crc, outcome.id) {
        (Some(crc), Some(id)) => format!("{crc:08X}/{id}"),
        (Some(crc), None) => format!("{crc:08X}/-"),
        _ => "--------/-".to_owned(),
    };
    if let Some(err) = &outcome.err {
        writeln!(out, "  BAD {tag} {:6}B  {err}", outcome.size)
            .map_err(|e| format!("write smoke output: {e}"))?;
    } else {
        writeln!(out, "  OK  {tag} {:6}B  {}", outcome.size, outcome.preview)
            .map_err(|e| format!("write smoke output: {e}"))?;
    }
    Ok(())
}

/// Connects to `opts.addr`, completes handshake + announcement (+ optional login),
/// drains frames until `opts.wait` expires or EOF, and strictly decodes every frame.
pub fn run_smoke(
    opts: &SmokeOptions,
    schemas: Option<&Schemas>,
    out: &mut impl Write,
) -> Result<SmokeSummary, String> {
    let sock_addr = opts
        .addr
        .to_socket_addrs()
        .map_err(|e| format!("resolve {}: {e}", opts.addr))?
        .next()
        .ok_or_else(|| format!("no socket address resolved for {}", opts.addr))?;
    let mut stream = TcpStream::connect_timeout(&sock_addr, opts.io_timeout)
        .map_err(|e| format!("tcp connect {}: {e}", opts.addr))?;

    let (mut tx, rx) = client_handshake(&mut stream, opts.io_timeout)?;
    let mut reader = match opts.max_frame_bytes {
        Some(limit) => FrameReader::with_limit(rx, limit),
        None => FrameReader::new(rx),
    };

    let mut crc_at = BTreeMap::new();
    let mut wire_of = BTreeMap::new();
    for (idx, &crc) in opts.groups.iter().enumerate() {
        let wire = u8::try_from(idx + 1)
            .map_err(|_| "too many protocol groups for 1-byte wire index".to_owned())?;
        crc_at.insert(wire, crc);
        wire_of.insert(crc, wire);
    }

    let announce = build_announcement(&opts.groups)?;
    jam_framing::send_frame(&mut stream, &mut tx, &announce)
        .map_err(|e| format!("send announcement: {e}"))?;

    if let Some((login_crc, login_id)) = opts.login {
        let schemas = schemas.ok_or_else(|| {
            "--login-crc/--login-id requires --schemas to encode the login frame".to_owned()
        })?;
        let &wire = wire_of.get(&login_crc).ok_or_else(|| {
            format!("login group {login_crc:08X} was not included in --groups announcement")
        })?;
        let mut frame = schemas
            .header(login_crc, wire, login_id)
            .map_err(|e| format!("build login header {login_crc:08X}/{login_id}: {e}"))?;
        let body = schemas
            .encode(login_crc, login_id, &Fields::new())
            .map_err(|e| format!("encode empty login {login_crc:08X}/{login_id}: {e}"))?;
        frame.extend(body);
        jam_framing::send_frame(&mut stream, &mut tx, &frame)
            .map_err(|e| format!("send login frame: {e}"))?;
    }

    writeln!(out, "lobby smoke ({}):", opts.addr)
        .map_err(|e| format!("write smoke output: {e}"))?;
    let mut summary = SmokeSummary::default();
    let deadline = Instant::now() + opts.wait;
    let mut buf = [0u8; 8192];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let slice = (deadline - now).min(DEFAULT_READ_SLICE);
        stream
            .set_read_timeout(Some(slice))
            .map_err(|e| format!("set_read_timeout: {e}"))?;
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                for frame in reader.feed(&buf[..n]) {
                    match decode_frame(&frame, &crc_at, schemas) {
                        None => summary.control += 1,
                        Some(outcome) => {
                            if outcome.err.is_some() {
                                summary.bad += 1;
                            } else {
                                summary.ok += 1;
                            }
                            report_outcome(out, &outcome)?;
                        }
                    }
                }
                if let Some(frame_err) = reader.error() {
                    summary.bad += 1;
                    summary.frame_errors += 1;
                    writeln!(out, "  BAD --------/-      0B  {frame_err}")
                        .map_err(|e| format!("write smoke output: {e}"))?;
                    break;
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::TimedOut
                    || err.kind() == io::ErrorKind::WouldBlock =>
            {
                continue;
            }
            Err(err) => {
                return Err(format!("read lobby stream: {err}"));
            }
        }
    }

    if reader.has_partial_frame() {
        summary.bad += 1;
        summary.frame_errors += 1;
        writeln!(
            out,
            "  BAD --------/-      0B  truncated trailing JAM frame"
        )
        .map_err(|e| format!("write smoke output: {e}"))?;
    }

    writeln!(
        out,
        "frames: {} ok, {} bad ({} control, {} framing errors)",
        summary.ok, summary.bad, summary.control, summary.frame_errors
    )
    .map_err(|e| format!("write smoke output: {e}"))?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    use orpheus_wire::jam_handshake;

    const TEST_CRC: u32 = 0x1122_3344;
    const TEST_LOGIN_ID: u32 = 100;
    const TEST_REPLY_ID: u32 = 101;
    const TEST_SIGNING_KEY: [u8; 64] = [0x5a; 64];

    fn test_schemas() -> Schemas {
        let json = r#"{
            "11223344": {
                "100": [],
                "101": [
                    { "type": 1, "off": 0, "count": 1, "array": false }
                ]
            }
        }"#;
        Schemas::from_json(json).unwrap()
    }

    fn spawn_mock_lobby<F>(handler: F) -> (String, thread::JoinHandle<()>)
    where
        F: FnOnce(&mut TcpStream, Jam, Jam) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let channel =
                jam_handshake::server_handshake(&mut stream, 1, &TEST_SIGNING_KEY).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            handler(&mut stream, channel.tx, channel.rx);
        });
        (addr, handle)
    }

    fn read_n_frames(
        stream: &mut TcpStream,
        reader: &mut FrameReader,
        count: usize,
    ) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while out.len() < count {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF waiting for client frame");
            out.extend(reader.feed(&buf[..n]));
        }
        out
    }

    #[test]
    fn valid_exchange_decodes_cleanly_with_zero_bad_frames() {
        let schemas = test_schemas();
        let (addr, server) = spawn_mock_lobby(|stream, mut tx, rx| {
            let mut reader = FrameReader::new(rx);
            let frames = read_n_frames(stream, &mut reader, 2);
            assert_eq!(
                jam_framing::parse_announcement(&frames[0]).unwrap(),
                vec![TEST_CRC]
            );
            let s = test_schemas();
            let (id, body) = s.split(TEST_CRC, &frames[1]).unwrap();
            assert_eq!(id, TEST_LOGIN_ID);
            s.decode(TEST_CRC, id, body, true).unwrap();

            jam_framing::send_frame(stream, &mut tx, &jam_framing::CONNECTED).unwrap();
            let mut reply = s.header(TEST_CRC, 1, TEST_REPLY_ID).unwrap();
            let encoded = s
                .encode(
                    TEST_CRC,
                    TEST_REPLY_ID,
                    &Fields::from([(0, Value::Unsigned(42))]),
                )
                .unwrap();
            reply.extend(encoded);
            jam_framing::send_frame(stream, &mut tx, &reply).unwrap();
        });

        let opts = SmokeOptions {
            addr,
            schemas_path: None,
            groups: vec![TEST_CRC],
            login: Some((TEST_CRC, TEST_LOGIN_ID)),
            wait: Duration::from_secs(2),
            io_timeout: Duration::from_secs(5),
            max_frame_bytes: None,
        };
        let mut out = Vec::new();
        let summary = run_smoke(&opts, Some(&schemas), &mut out).unwrap();
        server.join().unwrap();

        assert_eq!(summary.bad, 0);
        assert_eq!(summary.ok, 1);
        assert_eq!(summary.control, 1);
        assert!(!summary.has_bad());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("OK  11223344/101"));
    }

    #[test]
    fn malformed_server_frame_increments_bad_counter() {
        let schemas = test_schemas();
        let (addr, server) = spawn_mock_lobby(|stream, mut tx, rx| {
            let mut reader = FrameReader::new(rx);
            let _ = read_n_frames(stream, &mut reader, 2);

            let s = test_schemas();
            let mut bad = s.header(TEST_CRC, 1, TEST_REPLY_ID).unwrap();
            let encoded = s
                .encode(
                    TEST_CRC,
                    TEST_REPLY_ID,
                    &Fields::from([(0, Value::Unsigned(7))]),
                )
                .unwrap();
            bad.extend(encoded);
            bad.push(0xFF); // unexpected trailing byte rejected in strict mode
            jam_framing::send_frame(stream, &mut tx, &bad).unwrap();
        });

        let opts = SmokeOptions {
            addr,
            schemas_path: None,
            groups: vec![TEST_CRC],
            login: Some((TEST_CRC, TEST_LOGIN_ID)),
            wait: Duration::from_secs(2),
            io_timeout: Duration::from_secs(5),
            max_frame_bytes: None,
        };
        let mut out = Vec::new();
        let summary = run_smoke(&opts, Some(&schemas), &mut out).unwrap();
        server.join().unwrap();

        assert!(summary.bad > 0);
        assert!(summary.has_bad());
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("BAD 11223344/101"));
    }

    #[test]
    fn unannounced_wire_index_increments_bad_counter() {
        let (addr, server) = spawn_mock_lobby(|stream, mut tx, rx| {
            let mut reader = FrameReader::new(rx);
            let _ = read_n_frames(stream, &mut reader, 1);
            // Wire index 9 was never announced.
            jam_framing::send_frame(stream, &mut tx, &[9, 0, 1, 2]).unwrap();
        });

        let opts = SmokeOptions {
            addr,
            schemas_path: None,
            groups: vec![TEST_CRC],
            login: None,
            wait: Duration::from_secs(2),
            io_timeout: Duration::from_secs(5),
            max_frame_bytes: None,
        };
        let mut out = Vec::new();
        let summary = run_smoke(&opts, None, &mut out).unwrap();
        server.join().unwrap();

        assert_eq!(summary.bad, 1);
        assert_eq!(summary.ok, 0);
        assert!(summary.has_bad());
    }

    #[test]
    fn oversized_frame_limit_records_framing_error() {
        let (addr, server) = spawn_mock_lobby(|stream, mut tx, rx| {
            let mut reader = FrameReader::new(rx);
            let _ = read_n_frames(stream, &mut reader, 1);
            jam_framing::send_frame(stream, &mut tx, &[1, 0, 1, 2, 3, 4, 5, 6]).unwrap();
        });

        let opts = SmokeOptions {
            addr,
            schemas_path: None,
            groups: vec![TEST_CRC],
            login: None,
            wait: Duration::from_secs(2),
            io_timeout: Duration::from_secs(5),
            max_frame_bytes: Some(4),
        };
        let mut out = Vec::new();
        let summary = run_smoke(&opts, None, &mut out).unwrap();
        server.join().unwrap();

        assert_eq!(summary.bad, 1);
        assert_eq!(summary.frame_errors, 1);
        assert!(summary.has_bad());
    }

    #[test]
    fn parse_args_validates_required_and_paired_flags() {
        let ok = parse_args(&[
            "--addr".into(),
            "127.0.0.1:12357".into(),
            "--groups".into(),
            "0x11223344,AABBCCDD".into(),
            "--login-crc".into(),
            "0x11223344".into(),
            "--login-id".into(),
            "100".into(),
            "--wait-ms".into(),
            "500".into(),
        ])
        .unwrap();
        assert_eq!(ok.addr, "127.0.0.1:12357");
        assert_eq!(ok.groups, vec![0x1122_3344, 0xAABB_CCDD]);
        assert_eq!(ok.login, Some((0x1122_3344, 100)));
        assert_eq!(ok.wait, Duration::from_millis(500));

        assert!(parse_args(&[]).is_err());
        assert!(
            parse_args(&[
                "--addr".into(),
                "127.0.0.1:12357".into(),
                "--login-crc".into(),
                "0x11223344".into(),
            ])
            .is_err()
        );
        assert!(
            parse_args(&["--addr".into(), "127.0.0.1:12357".into(), "--bogus".into()]).is_err()
        );
    }
}
