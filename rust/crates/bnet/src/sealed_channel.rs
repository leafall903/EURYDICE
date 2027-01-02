//! Authenticated, replay-resistant framed AES-256-GCM sign-on channel.
//!
//! Provenance: adapted from OpenWatch Snapshot License 1.0, commit `45b5c2ce`
//! (`internal/securechan/securechan.go`).
//!
//! Each [`ChannelKeys`] starts a single channel only, and traffic keys are
//! derived via HKDF-SHA256 over the channel base material salted with 32 random
//! opening bytes from each peer so no two connections share traffic keys.
//! Every frame carries a 2-byte big-endian body length followed by
//! `ciphertext || 16-byte GCM tag`. Nonces use a 4-byte direction IV prefix and
//! an implicit 8-byte big-endian monotonic counter; any auth failure, bad
//! length, or counter exhaustion permanently poisons the channel.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

pub const CHANNEL_LABEL: &[u8] = b"orpheus securechan v1";
const OPEN_INFO: &[u8] = b"orpheus securechan v1 open";

pub const KEY_SIZE: usize = 32;
pub const IV_SIZE: usize = 4;
pub const NONCE_SIZE: usize = IV_SIZE + 8;
pub const TAG_SIZE: usize = 16;
pub const OPENING_SIZE: usize = 32;

pub const HEADER_SIZE: usize = 2;
pub const MAX_PLAIN: usize = 16_384;
pub const MIN_BODY: usize = 1 + TAG_SIZE;
pub const MAX_BODY: usize = MAX_PLAIN + TAG_SIZE;
pub const MAX_FRAMES: u64 = 1u64 << 40;

const OKM_SIZE: usize = 2 * (KEY_SIZE + IV_SIZE);
const DIR_CLIENT_TO_SERVER: u8 = 1;
const DIR_SERVER_TO_CLIENT: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelRole {
    Client,
    Server,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelError {
    AuthFailed,
    Exhausted,
    KeyLength,
    KeysAlreadyUsed,
    PlainSize,
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AuthFailed => f.write_str("sealed channel: frame failed authentication"),
            Self::Exhausted => f.write_str("sealed channel: frame counter exhausted"),
            Self::KeyLength => {
                f.write_str("sealed channel: session key and transcript must be 32 bytes each")
            }
            Self::KeysAlreadyUsed => {
                f.write_str("sealed channel: these keys already started a channel")
            }
            Self::PlainSize => f.write_str("sealed channel: plaintext must be 1 to 16384 bytes"),
        }
    }
}

impl std::error::Error for ChannelError {}

#[derive(Clone, Copy)]
struct Half {
    key: [u8; KEY_SIZE],
    iv: [u8; IV_SIZE],
}

struct KeyMaterial {
    c2s: Half,
    s2c: Half,
    used: AtomicBool,
}

/// Single-use channel base keys derived from an SRP session key and transcript.
///
/// Cloning shares the same single-use guard so a key set can open at most one
/// channel across all clones. `Debug` and `Display` never print key bytes.
#[derive(Clone)]
pub struct ChannelKeys {
    material: Arc<KeyMaterial>,
}

impl fmt::Debug for ChannelKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChannelKeys{}")
    }
}

impl fmt::Display for ChannelKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ChannelKeys{}")
    }
}

impl ChannelKeys {
    fn take(&self) -> Result<(Half, Half), ChannelError> {
        if self
            .material
            .used
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ChannelError::KeysAlreadyUsed);
        }
        Ok((self.material.c2s, self.material.s2c))
    }
}

/// Derive single-use channel base keys from a 32-byte SRP session key and
/// 32-byte transcript hash.
pub fn derive_channel_keys(
    session_key: &[u8],
    transcript: &[u8],
    channel_index: u32,
) -> Result<ChannelKeys, ChannelError> {
    if session_key.len() != KEY_SIZE || transcript.len() != KEY_SIZE {
        return Err(ChannelError::KeyLength);
    }
    let mut info = Vec::with_capacity(CHANNEL_LABEL.len() + 4);
    info.extend_from_slice(CHANNEL_LABEL);
    info.extend_from_slice(&channel_index.to_be_bytes());

    let okm = hkdf_sha256(session_key, transcript, &info)?;
    let (c2s, s2c) = split_okm(&okm);
    Ok(ChannelKeys {
        material: Arc::new(KeyMaterial {
            c2s,
            s2c,
            used: AtomicBool::new(false),
        }),
    })
}

/// RFC 5869 HKDF-SHA256 expanding to `OKM_SIZE` (72) bytes.
fn hkdf_sha256(ikm: &[u8], salt: &[u8], info: &[u8]) -> Result<[u8; OKM_SIZE], ChannelError> {
    let mut extract =
        <HmacSha256 as Mac>::new_from_slice(salt).map_err(|_| ChannelError::KeyLength)?;
    extract.update(ikm);
    let prk = extract.finalize().into_bytes();

    let mut okm = [0u8; OKM_SIZE];
    let mut prev = [0u8; KEY_SIZE];
    let mut has_prev = false;
    let mut written = 0usize;
    let mut counter: u8 = 1;

    while written < OKM_SIZE {
        let mut expand =
            <HmacSha256 as Mac>::new_from_slice(&prk).map_err(|_| ChannelError::KeyLength)?;
        if has_prev {
            expand.update(&prev);
        }
        expand.update(info);
        expand.update(&[counter]);
        let block = expand.finalize().into_bytes();
        let take = (OKM_SIZE - written).min(block.len());
        okm[written..written + take].copy_from_slice(&block[..take]);
        prev.copy_from_slice(&block);
        has_prev = true;
        written += take;
        counter = counter.wrapping_add(1);
    }
    Ok(okm)
}

fn split_okm(okm: &[u8; OKM_SIZE]) -> (Half, Half) {
    let mut c2s_key = [0u8; KEY_SIZE];
    let mut c2s_iv = [0u8; IV_SIZE];
    let mut s2c_key = [0u8; KEY_SIZE];
    let mut s2c_iv = [0u8; IV_SIZE];
    c2s_key.copy_from_slice(&okm[0..32]);
    c2s_iv.copy_from_slice(&okm[32..36]);
    s2c_key.copy_from_slice(&okm[36..68]);
    s2c_iv.copy_from_slice(&okm[68..72]);
    (
        Half {
            key: c2s_key,
            iv: c2s_iv,
        },
        Half {
            key: s2c_key,
            iv: s2c_iv,
        },
    )
}

fn derive_traffic_keys(
    c2s: Half,
    s2c: Half,
    client_opening: &[u8; OPENING_SIZE],
    server_opening: &[u8; OPENING_SIZE],
) -> Result<(Half, Half), ChannelError> {
    let mut secret = [0u8; OKM_SIZE];
    secret[0..32].copy_from_slice(&c2s.key);
    secret[32..36].copy_from_slice(&c2s.iv);
    secret[36..68].copy_from_slice(&s2c.key);
    secret[68..72].copy_from_slice(&s2c.iv);

    let mut salt = [0u8; 2 * OPENING_SIZE];
    salt[..OPENING_SIZE].copy_from_slice(client_opening);
    salt[OPENING_SIZE..].copy_from_slice(server_opening);

    let okm = hkdf_sha256(&secret, &salt, OPEN_INFO)?;
    Ok(split_okm(&okm))
}

struct Direction {
    cipher: Aes256Gcm,
    iv: [u8; IV_SIZE],
    id: u8,
}

impl Direction {
    fn new(half: Half, id: u8) -> Result<Self, ChannelError> {
        let cipher = Aes256Gcm::new_from_slice(&half.key).map_err(|_| ChannelError::KeyLength)?;
        Ok(Self {
            cipher,
            iv: half.iv,
            id,
        })
    }

    fn nonce(&self, counter: u64) -> [u8; NONCE_SIZE] {
        let mut nonce = [0u8; NONCE_SIZE];
        nonce[..IV_SIZE].copy_from_slice(&self.iv);
        nonce[IV_SIZE..].copy_from_slice(&counter.to_be_bytes());
        nonce
    }

    fn additional(&self, body_len: usize) -> [u8; CHANNEL_LABEL.len() + 3] {
        let mut aad = [0u8; CHANNEL_LABEL.len() + 3];
        aad[..CHANNEL_LABEL.len()].copy_from_slice(CHANNEL_LABEL);
        aad[CHANNEL_LABEL.len()] = self.id;
        let len_u16 = body_len as u16;
        aad[CHANNEL_LABEL.len() + 1..].copy_from_slice(&len_u16.to_be_bytes());
        aad
    }

    fn seal(&self, counter: u64, plaintext: &[u8]) -> Result<Vec<u8>, ChannelError> {
        if counter >= MAX_FRAMES {
            return Err(ChannelError::Exhausted);
        }
        if plaintext.is_empty() || plaintext.len() > MAX_PLAIN {
            return Err(ChannelError::PlainSize);
        }
        let body_len = plaintext.len() + TAG_SIZE;
        let nonce_bytes = self.nonce(counter);
        let aad = self.additional(body_len);
        let ciphertext = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| ChannelError::AuthFailed)?;

        let mut frame = Vec::with_capacity(HEADER_SIZE + ciphertext.len());
        frame.extend_from_slice(&(body_len as u16).to_be_bytes());
        frame.extend_from_slice(&ciphertext);
        Ok(frame)
    }

    fn open(&self, counter: u64, frame: &[u8]) -> Result<Vec<u8>, ChannelError> {
        if counter >= MAX_FRAMES {
            return Err(ChannelError::Exhausted);
        }
        if frame.len() < HEADER_SIZE + MIN_BODY {
            return Err(ChannelError::AuthFailed);
        }
        let body_len = usize::from(u16::from_be_bytes([frame[0], frame[1]]));
        if !(MIN_BODY..=MAX_BODY).contains(&body_len) || frame.len() != HEADER_SIZE + body_len {
            return Err(ChannelError::AuthFailed);
        }
        let nonce_bytes = self.nonce(counter);
        let aad = self.additional(body_len);
        self.cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &frame[HEADER_SIZE..],
                    aad: &aad,
                },
            )
            .map_err(|_| ChannelError::AuthFailed)
    }
}

/// Stateful AES-256-GCM framed channel with strict monotonic counters.
///
/// Any authentication failure, malformed frame length, or counter exhaustion
/// permanently poisons the channel and rejects all further operations.
pub struct SealedChannel {
    send: Direction,
    recv: Direction,
    send_counter: u64,
    recv_counter: u64,
    poisoned: Option<ChannelError>,
}

impl fmt::Debug for SealedChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedChannel")
            .field("send_counter", &self.send_counter)
            .field("recv_counter", &self.recv_counter)
            .field("poisoned", &self.poisoned.is_some())
            .finish()
    }
}

impl SealedChannel {
    /// Open one endpoint of a sealed channel using single-use `keys` and the
    /// 32-byte random openings exchanged at connection start.
    pub fn open(
        keys: &ChannelKeys,
        role: ChannelRole,
        client_opening: &[u8; OPENING_SIZE],
        server_opening: &[u8; OPENING_SIZE],
    ) -> Result<Self, ChannelError> {
        let (base_c2s, base_s2c) = keys.take()?;
        let (c2s, s2c) = derive_traffic_keys(base_c2s, base_s2c, client_opening, server_opening)?;
        let (send, recv) = match role {
            ChannelRole::Client => (
                Direction::new(c2s, DIR_CLIENT_TO_SERVER)?,
                Direction::new(s2c, DIR_SERVER_TO_CLIENT)?,
            ),
            ChannelRole::Server => (
                Direction::new(s2c, DIR_SERVER_TO_CLIENT)?,
                Direction::new(c2s, DIR_CLIENT_TO_SERVER)?,
            ),
        };
        Ok(Self {
            send,
            recv,
            send_counter: 0,
            recv_counter: 0,
            poisoned: None,
        })
    }

    pub fn send_counter(&self) -> u64 {
        self.send_counter
    }

    pub fn recv_counter(&self) -> u64 {
        self.recv_counter
    }

    pub fn is_poisoned(&self) -> bool {
        self.poisoned.is_some()
    }

    /// Encrypt and frame `plaintext` using the next monotonic send counter.
    pub fn seal_frame(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, ChannelError> {
        if let Some(err) = self.poisoned {
            return Err(err);
        }
        match self.send.seal(self.send_counter, plaintext) {
            Ok(frame) => {
                self.send_counter += 1;
                Ok(frame)
            }
            Err(err) => {
                self.poisoned = Some(err);
                Err(err)
            }
        }
    }

    /// Authenticate and decrypt `frame` expecting the next monotonic receive counter.
    pub fn open_frame(&mut self, frame: &[u8]) -> Result<Vec<u8>, ChannelError> {
        if let Some(err) = self.poisoned {
            return Err(err);
        }
        match self.recv.open(self.recv_counter, frame) {
            Ok(plain) => {
                self.recv_counter += 1;
                Ok(plain)
            }
            Err(err) => {
                self.poisoned = Some(err);
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_pair() -> (SealedChannel, SealedChannel) {
        let session_key = [0x11u8; KEY_SIZE];
        let transcript = [0x22u8; KEY_SIZE];
        let c_keys = derive_channel_keys(&session_key, &transcript, 0).unwrap();
        let s_keys = derive_channel_keys(&session_key, &transcript, 0).unwrap();
        let client_open = [0x33u8; OPENING_SIZE];
        let server_open = [0x44u8; OPENING_SIZE];
        let client =
            SealedChannel::open(&c_keys, ChannelRole::Client, &client_open, &server_open).unwrap();
        let server =
            SealedChannel::open(&s_keys, ChannelRole::Server, &client_open, &server_open).unwrap();
        (client, server)
    }

    #[test]
    fn round_trip_and_keys_are_single_use_and_redacted() {
        let session_key = [0xAAu8; KEY_SIZE];
        let transcript = [0xBBu8; KEY_SIZE];
        let keys = derive_channel_keys(&session_key, &transcript, 1).unwrap();
        let cloned = keys.clone();
        assert_eq!(format!("{keys:?}"), "ChannelKeys{}");
        assert_eq!(format!("{keys}"), "ChannelKeys{}");

        let open_c = [0x01u8; OPENING_SIZE];
        let open_s = [0x02u8; OPENING_SIZE];
        let mut client = SealedChannel::open(&keys, ChannelRole::Client, &open_c, &open_s).unwrap();
        assert_eq!(
            SealedChannel::open(&cloned, ChannelRole::Client, &open_c, &open_s).err(),
            Some(ChannelError::KeysAlreadyUsed)
        );

        let s_keys = derive_channel_keys(&session_key, &transcript, 1).unwrap();
        let mut server =
            SealedChannel::open(&s_keys, ChannelRole::Server, &open_c, &open_s).unwrap();

        let frame = client.seal_frame(b"hello sealed signon").unwrap();
        let plain = server.open_frame(&frame).unwrap();
        assert_eq!(plain, b"hello sealed signon");

        let reply = server.seal_frame(b"ack").unwrap();
        assert_eq!(client.open_frame(&reply).unwrap(), b"ack");
    }

    #[test]
    fn rejects_tampered_ciphertext_and_poisons_channel() {
        let (mut client, mut server) = test_pair();
        let mut frame = client.seal_frame(b"secret payload").unwrap();
        let last = frame.len() - 1;
        frame[last] ^= 0x01;

        assert_eq!(
            server.open_frame(&frame).err(),
            Some(ChannelError::AuthFailed)
        );
        assert!(server.is_poisoned());

        let valid_next = client.seal_frame(b"next").unwrap();
        assert_eq!(
            server.open_frame(&valid_next).err(),
            Some(ChannelError::AuthFailed)
        );
    }

    #[test]
    fn rejects_replayed_and_reused_counter_frames() {
        let (mut client, mut server) = test_pair();
        let frame0 = client.seal_frame(b"frame-zero").unwrap();
        assert_eq!(server.open_frame(&frame0).unwrap(), b"frame-zero");

        // Replaying frame 0 (reusing counter 0) must fail and poison the channel.
        assert_eq!(
            server.open_frame(&frame0).err(),
            Some(ChannelError::AuthFailed)
        );
        assert!(server.is_poisoned());

        // Also test sealing directly with a reused counter on a fresh pair.
        let (mut c2, mut s2) = test_pair();
        let f0 = c2.seal_frame(b"first").unwrap();
        assert_eq!(s2.open_frame(&f0).unwrap(), b"first");
        let reused = c2.send.seal(0, b"forged-reuse").unwrap();
        assert_eq!(s2.open_frame(&reused).err(), Some(ChannelError::AuthFailed));
    }

    #[test]
    fn rejects_reflected_and_out_of_order_frames() {
        let (mut client, _server) = test_pair();
        let c_frame = client.seal_frame(b"from-client").unwrap();
        // Reflecting the client's own frame back fails direction AAD + key check.
        assert_eq!(
            client.open_frame(&c_frame).err(),
            Some(ChannelError::AuthFailed)
        );

        let (mut c2, mut s2) = test_pair();
        let f0 = c2.seal_frame(b"zero").unwrap();
        let f1 = c2.seal_frame(b"one").unwrap();
        // Delivering frame 1 before frame 0 fails counter check and poisons the channel.
        assert_eq!(s2.open_frame(&f1).err(), Some(ChannelError::AuthFailed));
        assert_eq!(s2.open_frame(&f0).err(), Some(ChannelError::AuthFailed));
    }

    #[test]
    fn rejects_bad_lengths_and_different_openings() {
        let session_key = [0x55u8; KEY_SIZE];
        let transcript = [0x66u8; KEY_SIZE];
        assert_eq!(
            derive_channel_keys(&[0u8; 16], &transcript, 0).err(),
            Some(ChannelError::KeyLength)
        );
        let c_keys = derive_channel_keys(&session_key, &transcript, 0).unwrap();
        let s_keys = derive_channel_keys(&session_key, &transcript, 0).unwrap();
        let mut client = SealedChannel::open(
            &c_keys,
            ChannelRole::Client,
            &[0x01u8; OPENING_SIZE],
            &[0x02u8; OPENING_SIZE],
        )
        .unwrap();
        let mut server = SealedChannel::open(
            &s_keys,
            ChannelRole::Server,
            &[0x09u8; OPENING_SIZE],
            &[0x02u8; OPENING_SIZE],
        )
        .unwrap();
        let frame = client.seal_frame(b"mismatch").unwrap();
        assert_eq!(
            server.open_frame(&frame).err(),
            Some(ChannelError::AuthFailed)
        );

        let (mut c2, mut s2) = test_pair();
        assert_eq!(c2.seal_frame(b"").err(), Some(ChannelError::PlainSize));
        assert!(c2.is_poisoned());
        assert_eq!(s2.open_frame(&[0, 1]).err(), Some(ChannelError::AuthFailed));
    }
}
