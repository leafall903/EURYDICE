//! Replay-protected HMAC-SHA256 voice access tokens and `ReplaySet`.
//!
//! Provenance: adapted from OpenWatch (`LicenseRef-OpenWatch-Snapshot-1.0`,
//! commit `45b5c2ce`), `internal/voiceserver/token.go` and `internal/voice/voice.go`.
//! Implemented with `sha2::Sha256` (RFC 2104 HMAC-SHA256) and pure-Rust unpadded
//! base64url (RFC 4648) so `orpheus-lobby` requires no extra crate dependencies.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Maximum clock skew tolerated past a token's `exp` timestamp.
pub const TOKEN_SKEW: Duration = Duration::from_secs(30);

/// Default lifetime of minted login and join tokens in seconds.
pub const DEFAULT_TOKEN_SECONDS: u64 = 90;

/// Base64url encoding of `"{}"`, matching the Vivox token header.
const TOKEN_HEADER: &str = "e30";

/// Default live-token cap per user inside `ReplaySet`.
pub const REPLAY_PER_USER: usize = 16;

/// Live-token cap per call slot used to size address and server caps.
pub const REPLAY_PER_CALL: usize = 4;

/// Minimum global live-token cap for `ReplaySet`.
pub const REPLAY_MIN_TOTAL: usize = 1024;

/// Minimum interval between opportunistic `ReplaySet` sweeps.
pub const REPLAY_SWEEP_EVERY: Duration = Duration::from_secs(30);

const HMAC_BLOCK_SIZE: usize = 64;

/// Claims carried inside a Vivox-compatible voice access token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenClaims {
    #[serde(rename = "iss")]
    pub issuer: String,
    #[serde(rename = "exp")]
    pub expires: i64,
    #[serde(rename = "vxa")]
    pub action: String,
    #[serde(rename = "vxi")]
    pub serial: u64,
    #[serde(rename = "f")]
    pub from: String,
    #[serde(rename = "t", default, skip_serializing_if = "String::is_empty")]
    pub to: String,
    #[serde(rename = "h", default, skip_serializing_if = "String::is_empty")]
    pub host: String,
}

/// Errors produced when verifying or consuming a voice access token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenError {
    Malformed(&'static str),
    NoKey,
    BadSignature,
    WrongIssuer(String),
    Expired { ago_secs: i64 },
    AlreadyUsed(u64),
    UserLimit(usize),
    IpLimit(usize),
    ReplayFull,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(msg) => f.write_str(msg),
            Self::NoKey => f.write_str("no signing key"),
            Self::BadSignature => f.write_str("bad signature"),
            Self::WrongIssuer(iss) => write!(f, "unexpected issuer {iss:?}"),
            Self::Expired { ago_secs } => write!(f, "token expired {ago_secs}s ago"),
            Self::AlreadyUsed(vxi) => write!(f, "vxi {vxi} already used"),
            Self::UserLimit(n) => write!(f, "{n} live tokens of this account already"),
            Self::IpLimit(n) => write!(f, "{n} live tokens of this address already"),
            Self::ReplayFull => f.write_str("too many live tokens (replay set full)"),
        }
    }
}

impl std::error::Error for TokenError {}

/// Compute RFC 2104 HMAC-SHA256(key, data).
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut key_block = [0u8; HMAC_BLOCK_SIZE];
    if key.len() > HMAC_BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; HMAC_BLOCK_SIZE];
    let mut opad = [0x5cu8; HMAC_BLOCK_SIZE];
    for i in 0..HMAC_BLOCK_SIZE {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let outer_digest = outer.finalize();

    let mut out = [0u8; 32];
    out.copy_from_slice(&outer_digest);
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const B64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encode bytes using unpadded RFC 4648 base64url.
pub fn base64url_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity((input.len() * 4).div_ceil(3));
    let mut i = 0;
    while i + 3 <= input.len() {
        let n =
            (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8) | u32::from(input[i + 2]);
        out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64URL_ALPHABET[(n & 0x3f) as usize] as char);
        i += 3;
    }
    match input.len() - i {
        1 => {
            let n = u32::from(input[i]) << 16;
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        }
        2 => {
            let n = (u32::from(input[i]) << 16) | (u32::from(input[i + 1]) << 8);
            out.push(B64URL_ALPHABET[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64URL_ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        _ => {}
    }
    out
}

fn b64url_val(b: u8) -> Option<u32> {
    match b {
        b'A'..=b'Z' => Some(u32::from(b - b'A')),
        b'a'..=b'z' => Some(u32::from(b - b'a') + 26),
        b'0'..=b'9' => Some(u32::from(b - b'0') + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

/// Decode unpadded RFC 4648 base64url bytes.
pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let a = b64url_val(bytes[i])?;
        let b = b64url_val(bytes[i + 1])?;
        let c = b64url_val(bytes[i + 2])?;
        let d = b64url_val(bytes[i + 3])?;
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        out.push(((n >> 8) & 0xff) as u8);
        out.push((n & 0xff) as u8);
        i += 4;
    }
    match bytes.len() - i {
        2 => {
            let a = b64url_val(bytes[i])?;
            let b = b64url_val(bytes[i + 1])?;
            let n = (a << 18) | (b << 12);
            out.push(((n >> 16) & 0xff) as u8);
        }
        3 => {
            let a = b64url_val(bytes[i])?;
            let b = b64url_val(bytes[i + 1])?;
            let c = b64url_val(bytes[i + 2])?;
            let n = (a << 18) | (b << 12) | (c << 6);
            out.push(((n >> 16) & 0xff) as u8);
            out.push(((n >> 8) & 0xff) as u8);
        }
        _ => {}
    }
    Some(out)
}

/// Parse the `<node>` component from a SIP URI of shape `sip:<node>@<domain>`.
pub fn sip_node(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("sip:")?;
    let (node, domain) = rest.split_once('@')?;
    if node.is_empty() || domain.is_empty() {
        return None;
    }
    Some(node)
}

/// Normalize a channel name into a Vivox-safe identifier, hashing unsafe names with SHA-256.
pub fn channel_name(name: &str) -> String {
    let safe = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.!~()%=+".contains(&b));
    if safe {
        return name.to_string();
    }
    let digest = Sha256::digest(name.as_bytes());
    let mut out = String::with_capacity(33);
    out.push('h');
    for byte in &digest[..16] {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Compute the 31-bit FNV-1a channel number used by retail voice reporting messages.
pub fn channel_number(name: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for &byte in name.as_bytes() {
        hash = (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
    }
    hash & 0x7fff_ffff
}

/// Verify a token's structure, HMAC-SHA256 signature, issuer, and expiry at `now_unix`.
pub fn verify_token(
    token: &str,
    key: &[u8],
    expected_issuer: &str,
    now_unix: i64,
) -> Result<TokenClaims, TokenError> {
    let mut parts = token.split('.');
    let Some(header) = parts.next() else {
        return Err(TokenError::Malformed("missing header"));
    };
    let Some(payload_b64) = parts.next() else {
        return Err(TokenError::Malformed("missing payload"));
    };
    let Some(sig_b64) = parts.next() else {
        return Err(TokenError::Malformed("missing signature"));
    };
    if parts.next().is_some() {
        return Err(TokenError::Malformed("more than three parts"));
    }
    if key.is_empty() {
        return Err(TokenError::NoKey);
    }

    let payload =
        base64url_decode(payload_b64).ok_or(TokenError::Malformed("invalid base64url payload"))?;
    let claims: TokenClaims = serde_json::from_slice(&payload)
        .map_err(|_| TokenError::Malformed("invalid claims json"))?;

    let sig =
        base64url_decode(sig_b64).ok_or(TokenError::Malformed("invalid base64url signature"))?;
    let mut signed = Vec::with_capacity(header.len() + 1 + payload_b64.len());
    signed.extend_from_slice(header.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(payload_b64.as_bytes());
    let expected_mac = hmac_sha256(key, &signed);
    if !ct_eq(&sig, &expected_mac) {
        return Err(TokenError::BadSignature);
    }
    if !expected_issuer.is_empty() && claims.issuer != expected_issuer {
        return Err(TokenError::WrongIssuer(claims.issuer));
    }
    let deadline = claims.expires.saturating_add(TOKEN_SKEW.as_secs() as i64);
    if now_unix > deadline {
        return Err(TokenError::Expired {
            ago_secs: now_unix.saturating_sub(claims.expires),
        });
    }
    Ok(claims)
}

/// Signer for Vivox-compatible login and channel-join access tokens.
pub struct TokenSigner {
    issuer: String,
    domain: String,
    key: Vec<u8>,
    token_seconds: u64,
    serial: AtomicU64,
}

impl TokenSigner {
    pub fn new(
        issuer: impl Into<String>,
        domain: impl Into<String>,
        key: Vec<u8>,
        token_seconds: u64,
    ) -> Self {
        let initial_serial = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        Self {
            issuer: issuer.into(),
            domain: domain.into(),
            key,
            token_seconds: if token_seconds == 0 {
                DEFAULT_TOKEN_SECONDS
            } else {
                token_seconds
            },
            serial: AtomicU64::new(initial_serial),
        }
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn key(&self) -> &[u8] {
        &self.key
    }

    pub fn token_seconds(&self) -> u64 {
        self.token_seconds
    }

    /// Format a user's bare node: `.<issuer>.<user>.`.
    pub fn user_node(&self, user: &str) -> String {
        format!(".{}.{}.", self.issuer, user)
    }

    /// Format a user's SIP URI: `sip:.<issuer>.<user>.@<domain>`.
    pub fn user_uri(&self, user: &str) -> String {
        format!("sip:{}@{}", self.user_node(user), self.domain)
    }

    /// Format a channel's local part: `confctl-g-<issuer>.<channel>`.
    pub fn channel_local(&self, channel: &str) -> String {
        format!("confctl-g-{}.{}", self.issuer, channel_name(channel))
    }

    /// Format a channel's SIP URI: `sip:confctl-g-<issuer>.<channel>@<domain>`.
    pub fn channel_uri(&self, channel: &str) -> String {
        format!("sip:{}@{}", self.channel_local(channel), self.domain)
    }

    /// Format a channel's MUC bare JID: `confctl-g-<issuer>.<channel>@muc.<domain>`.
    pub fn channel_room_jid(&self, channel: &str) -> String {
        format!("{}@muc.{}", self.channel_local(channel), self.domain)
    }

    /// Mint a signed token at `now_unix` with a unique monotonic `vxi` serial.
    pub fn sign_at(
        &self,
        action: &str,
        from: &str,
        to: &str,
        host: &str,
        now_unix: i64,
    ) -> Result<String, TokenError> {
        if self.key.is_empty() {
            return Err(TokenError::NoKey);
        }
        let serial = self
            .serial
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let claims = TokenClaims {
            issuer: self.issuer.clone(),
            expires: now_unix.saturating_add(self.token_seconds as i64),
            action: action.to_string(),
            serial,
            from: from.to_string(),
            to: to.to_string(),
            host: host.to_string(),
        };
        let payload = serde_json::to_vec(&claims)
            .map_err(|_| TokenError::Malformed("failed to serialize claims"))?;
        let signed = format!("{TOKEN_HEADER}.{}", base64url_encode(&payload));
        let mac = hmac_sha256(&self.key, signed.as_bytes());
        Ok(format!("{signed}.{}", base64url_encode(&mac)))
    }

    /// Mint a signed `login` token for `user` at `now_unix`.
    pub fn sign_login(&self, user: &str, host: &str, now_unix: i64) -> Result<String, TokenError> {
        self.sign_at("login", &self.user_uri(user), "", host, now_unix)
    }

    /// Mint a signed `join` token for `user` into `channel` at `now_unix`.
    pub fn sign_join(
        &self,
        user: &str,
        channel: &str,
        now_unix: i64,
    ) -> Result<String, TokenError> {
        self.sign_at(
            "join",
            &self.user_uri(user),
            &self.channel_uri(channel),
            "",
            now_unix,
        )
    }

    /// Mint a signed `join_muted` token for `user` into `channel` at `now_unix`.
    pub fn sign_join_muted(
        &self,
        user: &str,
        channel: &str,
        now_unix: i64,
    ) -> Result<String, TokenError> {
        self.sign_at(
            "join_muted",
            &self.user_uri(user),
            &self.channel_uri(channel),
            "",
            now_unix,
        )
    }
}

struct ReplayEntry {
    until_unix: i64,
    user: String,
    ip: String,
}

/// Tracks consumed token serials (`vxi`) until expiry to prevent replay attacks.
///
/// Caps live entries per user, per IP, and globally so one principal cannot exhaust
/// the set for others.
pub struct ReplaySet {
    per_user: usize,
    per_ip: usize,
    max_total: usize,
    until: HashMap<u64, ReplayEntry>,
    of_user: HashMap<String, usize>,
    of_ip: HashMap<String, usize>,
    last_sweep_unix: i64,
}

impl ReplaySet {
    pub fn new(per_user: usize, per_ip: usize, max_total: usize) -> Self {
        Self {
            per_user,
            per_ip,
            max_total,
            until: HashMap::new(),
            of_user: HashMap::new(),
            of_ip: HashMap::new(),
            last_sweep_unix: i64::MIN,
        }
    }

    /// Consume `claims.serial` for `(user, ip)` at `now_unix`.
    pub fn use_token(
        &mut self,
        claims: &TokenClaims,
        user: &str,
        ip: &str,
        now_unix: i64,
    ) -> Result<(), TokenError> {
        let user_count = self.of_user.get(user).copied().unwrap_or(0);
        let ip_count = self.of_ip.get(ip).copied().unwrap_or(0);
        let full = self.until.len() >= self.max_total
            || user_count >= self.per_user
            || ip_count >= self.per_ip;
        let sweep_due =
            now_unix.saturating_sub(self.last_sweep_unix) >= REPLAY_SWEEP_EVERY.as_secs() as i64;
        if sweep_due || full {
            self.sweep(now_unix);
        }

        if let Some(entry) = self.until.get(&claims.serial) {
            if now_unix <= entry.until_unix {
                return Err(TokenError::AlreadyUsed(claims.serial));
            }
        }

        let user_count = self.of_user.get(user).copied().unwrap_or(0);
        if user_count >= self.per_user {
            return Err(TokenError::UserLimit(user_count));
        }
        let ip_count = self.of_ip.get(ip).copied().unwrap_or(0);
        if ip_count >= self.per_ip {
            return Err(TokenError::IpLimit(ip_count));
        }
        if self.until.len() >= self.max_total {
            return Err(TokenError::ReplayFull);
        }

        self.drop_serial(claims.serial);
        let until_unix = claims.expires.saturating_add(TOKEN_SKEW.as_secs() as i64);
        self.until.insert(
            claims.serial,
            ReplayEntry {
                until_unix,
                user: user.to_string(),
                ip: ip.to_string(),
            },
        );
        *self.of_user.entry(user.to_string()).or_insert(0) += 1;
        *self.of_ip.entry(ip.to_string()).or_insert(0) += 1;
        Ok(())
    }

    /// Number of currently tracked live token serials.
    pub fn len(&self) -> usize {
        self.until.len()
    }

    pub fn is_empty(&self) -> bool {
        self.until.is_empty()
    }

    /// Remove all entries whose `until_unix` is strictly before `now_unix`.
    pub fn sweep(&mut self, now_unix: i64) {
        let expired: Vec<u64> = self
            .until
            .iter()
            .filter_map(|(&vxi, entry)| (now_unix > entry.until_unix).then_some(vxi))
            .collect();
        for vxi in expired {
            self.drop_serial(vxi);
        }
        self.last_sweep_unix = now_unix;
    }

    fn drop_serial(&mut self, vxi: u64) {
        let Some(entry) = self.until.remove(&vxi) else {
            return;
        };
        if let Some(count) = self.of_user.get_mut(&entry.user) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.of_user.remove(&entry.user);
            }
        }
        if let Some(count) = self.of_ip.get_mut(&entry.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.of_ip.remove(&entry.ip);
            }
        }
    }
}
