// SPDX-License-Identifier: LicenseRef-OpenWatch-Snapshot-1.0
//! Opt-in build-stamped signed release and community server-list feed verifier.
//!
//! Provenance: Adapted from OpenWatch `internal/selfupdate/selfupdate.go`,
//! `cmd/updatesign/main.go`, `tools/feedgen/main.go`, and `docs/RELEASE-FEED.md`
//! (OpenWatch Snapshot License 1.0, commit `45b5c2ce`).
//!
//! Design choices (CMP-X05 / CMP-X14):
//! - Public source leaves the feed URL and signing key empty (`DEFAULT_BUILD_URL`,
//!   `DEFAULT_BUILD_KEY`). Unconfigured builds perform zero network requests.
//! - Packaging and client launch remain separate: this module only verifies
//!   signed manifests, SHA-256 digests, feed redirects, and server-list merges.
//! - Because `Cargo.lock` contains no Ed25519 crate (`ed25519-dalek` / `ring`),
//!   signature verification is abstracted behind [`SignatureVerifier`] and the
//!   default [`UnconfiguredEd25519Verifier`] fails closed instead of accepting
//!   unverified manifests. Wire-compatible JSON and FIPS 180-4 SHA-256 are
//!   implemented in pure `std` so `Cargo.toml` and `Cargo.lock` stay unchanged.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt, fs,
    path::Path,
};

/// Manifest file name served at the root of a feed folder.
pub const MANIFEST_NAME: &str = "latest.json";

/// Maximum number of community servers accepted from a signed feed manifest.
pub const MAX_SERVERS: usize = 64;

/// Maximum manifest size accepted when polling a feed (64 KiB).
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;

/// Maximum release archive size accepted from a manifest (512 MiB).
pub const MAX_ZIP_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum number of signed `feed_url` redirect hops per sync.
pub const MAX_FEED_HOPS: usize = 3;

/// Maximum byte length for a community server address.
pub const MAX_SERVER_ADDRESS_LEN: usize = 256;

/// Maximum byte length for a community server display label.
pub const MAX_SERVER_LABEL_LEN: usize = 128;

/// Local cache file storing a verified signed `feed_url` redirect.
pub const FEED_FILE_NAME: &str = "update-feed.json";

/// Local cache file storing the last verified signed server-list manifest.
pub const SYNCED_SERVERS_FILE_NAME: &str = "synced-servers.json";

/// Expected decoded byte length of an Ed25519 public key.
pub const ED25519_PUBLIC_KEY_LEN: usize = 32;

/// Expected decoded byte length of an Ed25519 signature.
pub const ED25519_SIGNATURE_LEN: usize = 64;

/// Optional build-time feed URL; empty in public source builds.
pub const DEFAULT_BUILD_URL: &str = match option_env!("ORPHEUS_UPDATE_URL") {
    Some(value) => value,
    None => "",
};

/// Optional build-time base64 Ed25519 public key; empty in public source builds.
pub const DEFAULT_BUILD_KEY: &str = match option_env!("ORPHEUS_UPDATE_KEY") {
    Some(value) => value,
    None => "",
};

/// Errors returned while validating, verifying, caching, or syncing a feed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedError {
    InvalidKey(&'static str),
    InvalidManifest(String),
    InvalidSignature,
    CryptoBackendUnavailable,
    DigestMismatch { expected: String, actual: String },
    SizeMismatch { expected: u64, actual: u64 },
    InvalidUrl(&'static str),
    HttpsDowngrade,
    RedirectLoop,
    TooManyRedirects,
    ManifestTooLarge(usize),
    Fetch(String),
    Io(String),
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(msg) => write!(f, "invalid update public key: {msg}"),
            Self::InvalidManifest(msg) => write!(f, "invalid feed manifest: {msg}"),
            Self::InvalidSignature => f.write_str("feed manifest signature verification failed"),
            Self::CryptoBackendUnavailable => {
                f.write_str("no Ed25519 verification backend is configured")
            }
            Self::DigestMismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch: expected {expected}, got {actual}")
            }
            Self::SizeMismatch { expected, actual } => {
                write!(f, "size mismatch: expected {expected} bytes, got {actual}")
            }
            Self::InvalidUrl(msg) => write!(f, "invalid feed URL: {msg}"),
            Self::HttpsDowngrade => f.write_str("refusing HTTPS downgrade redirect"),
            Self::RedirectLoop => f.write_str("update feed redirect looped"),
            Self::TooManyRedirects => f.write_str("too many update feed redirects"),
            Self::ManifestTooLarge(len) => {
                write!(f, "manifest exceeds {MAX_MANIFEST_BYTES} bytes ({len})")
            }
            Self::Fetch(msg) => write!(f, "feed fetch failed: {msg}"),
            Self::Io(msg) => write!(f, "feed cache I/O failed: {msg}"),
        }
    }
}

impl Error for FeedError {}

/// Build-time or caller-supplied feed URL and base64-encoded public key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FeedConfig {
    pub url: String,
    pub key_b64: String,
}

impl FeedConfig {
    /// Construct a config from compile-time `ORPHEUS_UPDATE_URL` / `ORPHEUS_UPDATE_KEY`.
    pub fn from_build_env() -> Self {
        Self {
            url: DEFAULT_BUILD_URL.to_owned(),
            key_b64: DEFAULT_BUILD_KEY.to_owned(),
        }
    }

    /// Construct an explicitly unconfigured feed that never performs requests.
    pub fn unconfigured() -> Self {
        Self::default()
    }

    /// Report whether both a feed URL and a signing public key are configured.
    pub fn is_configured(&self) -> bool {
        !self.url.trim().is_empty() && !self.key_b64.trim().is_empty()
    }

    /// Decode and validate the configured base64 Ed25519 public key.
    pub fn decode_public_key(&self) -> Result<Vec<u8>, FeedError> {
        let trimmed = self.key_b64.trim();
        if trimmed.is_empty() {
            return Err(FeedError::InvalidKey("empty key"));
        }
        let decoded =
            decode_base64(trimmed).map_err(|_| FeedError::InvalidKey("key is not valid base64"))?;
        if decoded.len() != ED25519_PUBLIC_KEY_LEN {
            return Err(FeedError::InvalidKey("expected 32-byte Ed25519 public key"));
        }
        Ok(decoded)
    }
}

/// One community server entry advertised by a signed feed manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerEntry {
    pub address: String,
    pub label: String,
}

/// Decoded payload of a signed `latest.json` manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub version: String,
    pub zip: String,
    pub size: u64,
    pub sha256: String,
    pub feed_url: String,
    pub min_server_version: String,
    pub servers: Vec<ServerEntry>,
    pub clear_servers: bool,
    /// Base feed URL this manifest was fetched from (not serialized on wire).
    pub source_url: String,
}

/// Wire envelope matching OpenWatch's `latest.json` (`release` and `signature`
/// encoded as base64 strings, identical to Go `encoding/json` `[]byte` fields).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Envelope {
    pub release: Vec<u8>,
    pub signature: Vec<u8>,
}

/// Cached redirect or server-list envelope bound to the built-in origin URL.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedFeed {
    pub origin: String,
    pub envelope: Vec<u8>,
}

/// Verified outcome of polling a signed update and server-list feed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncResult {
    pub release: Option<ReleaseManifest>,
    pub servers: Vec<ServerEntry>,
    pub has_servers: bool,
    pub clear_servers: bool,
    pub min_server_version: String,
    pub feed_url: String,
}

/// Local server list combining signed feed entries with user overrides.
///
/// Applying a sync or following a signed `feed_url` migration only updates
/// `synced`; user `renames`, `custom` servers, and `hidden` addresses are
/// always preserved.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerListState {
    pub synced: Vec<ServerEntry>,
    pub custom: Vec<ServerEntry>,
    pub renames: BTreeMap<String, String>,
    pub hidden: BTreeSet<String>,
}

impl ServerListState {
    /// Merge a verified [`SyncResult`] into this state without touching user
    /// renames, custom servers, or hidden entries.
    pub fn apply_sync(&mut self, result: &SyncResult) {
        if !result.has_servers {
            return;
        }
        if result.clear_servers && result.servers.is_empty() {
            self.synced.clear();
            return;
        }
        self.synced = result.servers.clone();
    }

    /// Return visible servers with user renames applied (synced entries first,
    /// followed by custom servers that do not duplicate a visible synced address).
    pub fn effective_servers(&self) -> Vec<ServerEntry> {
        let mut out = Vec::with_capacity(self.synced.len() + self.custom.len());
        let mut seen = BTreeSet::new();
        for entry in &self.synced {
            if self.hidden.contains(&entry.address) {
                continue;
            }
            if !seen.insert(entry.address.as_str()) {
                continue;
            }
            let label = self
                .renames
                .get(&entry.address)
                .cloned()
                .unwrap_or_else(|| entry.label.clone());
            out.push(ServerEntry {
                address: entry.address.clone(),
                label,
            });
        }
        for entry in &self.custom {
            if self.hidden.contains(&entry.address) {
                continue;
            }
            if !seen.insert(entry.address.as_str()) {
                continue;
            }
            let label = self
                .renames
                .get(&entry.address)
                .cloned()
                .unwrap_or_else(|| entry.label.clone());
            out.push(ServerEntry {
                address: entry.address.clone(),
                label,
            });
        }
        out
    }
}

/// Pluggable signature verifier for signed feed envelopes.
///
/// The workspace `Cargo.lock` currently omits Ed25519 crates (`ed25519-dalek`,
/// `ring`). Callers that link an Ed25519 implementation implement this trait.
pub trait SignatureVerifier {
    fn verify(&self, public_key: &[u8], message: &[u8], signature: &[u8]) -> Result<(), FeedError>;
}

/// Default fail-closed verifier used when no Ed25519 backend is linked.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnconfiguredEd25519Verifier;

impl SignatureVerifier for UnconfiguredEd25519Verifier {
    fn verify(
        &self,
        _public_key: &[u8],
        _message: &[u8],
        _signature: &[u8],
    ) -> Result<(), FeedError> {
        Err(FeedError::CryptoBackendUnavailable)
    }
}

/// Abstract transport used to fetch `<base_url>/<name>` during feed sync.
pub trait FeedFetcher {
    fn fetch(&mut self, base_url: &str, name: &str) -> Result<Vec<u8>, FeedError>;
}

/// Parse a canonical `vMAJOR.MINOR.PATCH` release version.
/// Pre-release or malformed versions return `None`.
pub fn parse_release_version(version: &str) -> Option<[u32; 3]> {
    let rest = version.strip_prefix('v')?;
    let mut parts = rest.split('.');
    let major = parse_canonical_u32(parts.next()?)?;
    let minor = parse_canonical_u32(parts.next()?)?;
    let patch = parse_canonical_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

fn parse_canonical_u32(part: &str) -> Option<u32> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value = part.parse::<u32>().ok()?;
    if value.to_string() != part {
        return None;
    }
    Some(value)
}

/// Return `true` when `candidate` is strictly newer than `current` and both
/// are canonical `vMAJOR.MINOR.PATCH` release versions.
pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    let (Some(a), Some(b)) = (
        parse_release_version(candidate),
        parse_release_version(current),
    ) else {
        return false;
    };
    a > b
}

/// Validate community server entries against length and character bounds.
pub fn validate_servers(servers: &[ServerEntry]) -> Result<(), FeedError> {
    if servers.len() > MAX_SERVERS {
        return Err(FeedError::InvalidManifest(format!(
            "too many servers in feed ({}, max {MAX_SERVERS})",
            servers.len()
        )));
    }
    for (idx, server) in servers.iter().enumerate() {
        let trimmed = server.address.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_SERVER_ADDRESS_LEN || trimmed != server.address
        {
            return Err(FeedError::InvalidManifest(format!(
                "server[{idx}] address is empty, padded, or too long"
            )));
        }
        if trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        {
            return Err(FeedError::InvalidManifest(format!(
                "server[{idx}] address contains control or whitespace characters"
            )));
        }
        if server.label.len() > MAX_SERVER_LABEL_LEN {
            return Err(FeedError::InvalidManifest(format!(
                "server[{idx}] label is too long"
            )));
        }
        if server.label.chars().any(char::is_control) {
            return Err(FeedError::InvalidManifest(format!(
                "server[{idx}] label contains control characters"
            )));
        }
    }
    Ok(())
}

/// Return `true` if `raw` begins with an `http://` or `https://` scheme.
pub fn is_absolute_http(raw: &str) -> bool {
    let trimmed = raw.trim();
    has_ascii_prefix_ignore_case(trimmed, "http://")
        || has_ascii_prefix_ignore_case(trimmed, "https://")
}

fn has_ascii_prefix_ignore_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len() && s.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

/// Validate a feed or download target URL and forbid HTTPS-to-HTTP downgrades.
pub fn valid_target_url(raw: &str, base: &str) -> Result<String, FeedError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(FeedError::InvalidUrl("URL is empty or contains whitespace"));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(FeedError::InvalidUrl(
            "URL must include http:// or https://",
        ));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(FeedError::InvalidUrl("unsupported URL scheme"));
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err(FeedError::InvalidUrl("URL host is empty"));
    }
    if authority.contains('@') {
        return Err(FeedError::InvalidUrl("URL must not contain userinfo"));
    }
    let base_is_https = has_ascii_prefix_ignore_case(base.trim(), "https://");
    if base_is_https && scheme != "https" {
        return Err(FeedError::HttpsDowngrade);
    }
    Ok(trimmed.to_owned())
}

/// Validate a decoded manifest payload before trusting any field.
pub fn validate_manifest(manifest: &ReleaseManifest) -> Result<(), FeedError> {
    if (!manifest.version.is_empty() || !manifest.zip.is_empty())
        && parse_release_version(&manifest.version).is_none()
    {
        return Err(FeedError::InvalidManifest(format!(
            "version {:?} is not vMAJOR.MINOR.PATCH",
            manifest.version
        )));
    }
    if !manifest.min_server_version.is_empty()
        && parse_release_version(&manifest.min_server_version).is_none()
    {
        return Err(FeedError::InvalidManifest(format!(
            "min_server_version {:?} is not vMAJOR.MINOR.PATCH",
            manifest.min_server_version
        )));
    }
    if !manifest.feed_url.is_empty() {
        let _validated = valid_target_url(&manifest.feed_url, "")?;
    }
    validate_servers(&manifest.servers)?;
    if manifest.zip.is_empty()
        && manifest.feed_url.is_empty()
        && manifest.servers.is_empty()
        && !manifest.clear_servers
        && manifest.min_server_version.is_empty()
    {
        return Err(FeedError::InvalidManifest(
            "manifest has no download, redirect, server list, or min_server_version".to_owned(),
        ));
    }
    if !manifest.zip.is_empty() {
        if manifest.size == 0 || manifest.size > MAX_ZIP_BYTES {
            return Err(FeedError::InvalidManifest(format!(
                "release size {} is out of range",
                manifest.size
            )));
        }
        if manifest.sha256.len() != 64 || !manifest.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(FeedError::InvalidManifest(
                "release sha256 must be 64 hexadecimal characters".to_owned(),
            ));
        }
        if is_absolute_http(&manifest.zip) {
            let _validated = valid_target_url(&manifest.zip, "")?;
        }
    }
    Ok(())
}

/// Verify an envelope's signature before parsing and validating its payload.
pub fn verify_envelope(
    verifier: &dyn SignatureVerifier,
    public_key: &[u8],
    content: &[u8],
) -> Result<ReleaseManifest, FeedError> {
    if content.len() > MAX_MANIFEST_BYTES {
        return Err(FeedError::ManifestTooLarge(content.len()));
    }
    let text = std::str::from_utf8(content)
        .map_err(|err| FeedError::InvalidManifest(format!("manifest is not UTF-8: {err}")))?;
    let envelope = parse_envelope_json(text)?;
    verifier.verify(public_key, &envelope.release, &envelope.signature)?;
    let release_text = std::str::from_utf8(&envelope.release).map_err(|err| {
        FeedError::InvalidManifest(format!("release payload is not UTF-8: {err}"))
    })?;
    let manifest = parse_release_manifest_json(release_text)?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Verify exact byte length and SHA-256 hex digest using constant-time compare.
pub fn verify_payload_digest(
    data: &[u8],
    expected_size: u64,
    expected_sha256_hex: &str,
) -> Result<(), FeedError> {
    let actual_size = u64::try_from(data.len()).unwrap_or(u64::MAX);
    if actual_size != expected_size {
        return Err(FeedError::SizeMismatch {
            expected: expected_size,
            actual: actual_size,
        });
    }
    let expected_bytes = decode_hex(expected_sha256_hex.trim())?;
    if expected_bytes.len() != 32 {
        return Err(FeedError::InvalidManifest(
            "expected SHA-256 digest must be 32 bytes".to_owned(),
        ));
    }
    let actual_bytes = sha256_bytes(data);
    if !ct_eq(&actual_bytes, &expected_bytes) {
        return Err(FeedError::DigestMismatch {
            expected: expected_sha256_hex.trim().to_ascii_lowercase(),
            actual: encode_hex(&actual_bytes),
        });
    }
    Ok(())
}

/// Poll the configured signed feed for updates, server lists, and `feed_url`
/// redirects. Returns `Ok(None)` immediately with zero network requests when
/// `config` is unconfigured.
pub fn sync_from(
    config: &FeedConfig,
    current_version: &str,
    state_dir: Option<&Path>,
    verifier: &dyn SignatureVerifier,
    fetcher: &mut dyn FeedFetcher,
) -> Result<Option<SyncResult>, FeedError> {
    if !config.is_configured() {
        return Ok(None);
    }
    let origin = config.url.trim();
    let public_key = config.decode_public_key()?;
    let mut base =
        match state_dir.and_then(|dir| load_saved_feed(dir, origin, &public_key, verifier)) {
            Some(saved) => saved,
            None => origin.to_owned(),
        };
    let mut seen = BTreeSet::new();
    for _hop in 0..MAX_FEED_HOPS {
        if !seen.insert(base.clone()) {
            return Err(FeedError::RedirectLoop);
        }
        let raw = fetcher.fetch(&base, MANIFEST_NAME)?;
        if raw.len() > MAX_MANIFEST_BYTES {
            return Err(FeedError::ManifestTooLarge(raw.len()));
        }
        let mut manifest = verify_envelope(verifier, &public_key, &raw)?;
        if !manifest.feed_url.is_empty() {
            let next = valid_target_url(&manifest.feed_url, &base)?;
            if next != base {
                if let Some(dir) = state_dir {
                    save_envelope(dir, FEED_FILE_NAME, origin, &raw)?;
                }
                if manifest.zip.is_empty() || !is_newer_version(&manifest.version, current_version)
                {
                    base = next;
                    continue;
                }
            }
        }
        let mut result = SyncResult {
            feed_url: base.clone(),
            min_server_version: manifest.min_server_version.clone(),
            ..SyncResult::default()
        };
        if !manifest.servers.is_empty() || manifest.clear_servers {
            result.has_servers = true;
            result.clear_servers = manifest.clear_servers;
            result.servers = manifest.servers.clone();
            if let Some(dir) = state_dir {
                save_envelope(dir, SYNCED_SERVERS_FILE_NAME, origin, &raw)?;
            }
        } else if !manifest.min_server_version.is_empty() {
            if let Some(dir) = state_dir {
                save_envelope(dir, SYNCED_SERVERS_FILE_NAME, origin, &raw)?;
            }
        }
        if !manifest.zip.is_empty() && is_newer_version(&manifest.version, current_version) {
            manifest.source_url = base;
            result.release = Some(manifest);
        }
        return Ok(Some(result));
    }
    Err(FeedError::TooManyRedirects)
}

/// Load the last verified cached server list bound to `config.url`.
/// Returns `None` when unconfigured, missing, tampered, or bound to a different origin.
pub fn load_cached_servers(
    config: &FeedConfig,
    state_dir: &Path,
    verifier: &dyn SignatureVerifier,
) -> Option<(Vec<ServerEntry>, bool)> {
    if !config.is_configured() {
        return None;
    }
    let public_key = config.decode_public_key().ok()?;
    let manifest = load_cached_manifest(
        state_dir,
        SYNCED_SERVERS_FILE_NAME,
        config.url.trim(),
        &public_key,
        verifier,
    )?;
    if manifest.servers.is_empty() && !manifest.clear_servers {
        return None;
    }
    Some((manifest.servers, manifest.clear_servers))
}

/// Load the last verified cached `min_server_version` bound to `config.url`.
pub fn load_cached_min_server_version(
    config: &FeedConfig,
    state_dir: &Path,
    verifier: &dyn SignatureVerifier,
) -> Option<String> {
    if !config.is_configured() {
        return None;
    }
    let public_key = config.decode_public_key().ok()?;
    let manifest = load_cached_manifest(
        state_dir,
        SYNCED_SERVERS_FILE_NAME,
        config.url.trim(),
        &public_key,
        verifier,
    )?;
    (!manifest.min_server_version.is_empty()).then_some(manifest.min_server_version)
}

fn load_saved_feed(
    state_dir: &Path,
    origin: &str,
    public_key: &[u8],
    verifier: &dyn SignatureVerifier,
) -> Option<String> {
    let manifest = load_cached_manifest(state_dir, FEED_FILE_NAME, origin, public_key, verifier)?;
    if manifest.feed_url.is_empty() {
        return None;
    }
    valid_target_url(&manifest.feed_url, origin).ok()
}

fn load_cached_manifest(
    state_dir: &Path,
    file_name: &str,
    origin: &str,
    public_key: &[u8],
    verifier: &dyn SignatureVerifier,
) -> Option<ReleaseManifest> {
    if origin.is_empty() {
        return None;
    }
    let raw = fs::read_to_string(state_dir.join(file_name)).ok()?;
    let saved = parse_saved_feed_json(&raw).ok()?;
    if saved.origin != origin {
        return None;
    }
    verify_envelope(verifier, public_key, &saved.envelope).ok()
}

fn save_envelope(
    state_dir: &Path,
    file_name: &str,
    origin: &str,
    env_bytes: &[u8],
) -> Result<(), FeedError> {
    if origin.is_empty() {
        return Ok(());
    }
    fs::create_dir_all(state_dir).map_err(|err| FeedError::Io(err.to_string()))?;
    let serialized = encode_saved_feed_json(&SavedFeed {
        origin: origin.to_owned(),
        envelope: env_bytes.to_vec(),
    });
    let dest = state_dir.join(file_name);
    let tmp = state_dir.join(format!(".{file_name}.tmp"));
    fs::write(&tmp, serialized.as_bytes()).map_err(|err| FeedError::Io(err.to_string()))?;
    if dest.exists() {
        if let Err(err) = fs::remove_file(&dest) {
            if let Err(rm_err) = fs::remove_file(&tmp) {
                orpheus_core::log_warn!(
                    "launcher",
                    "failed to clean temp feed cache {}: {rm_err}",
                    tmp.display()
                );
            }
            return Err(FeedError::Io(err.to_string()));
        }
    }
    if let Err(err) = fs::rename(&tmp, &dest) {
        if let Err(rm_err) = fs::remove_file(&tmp) {
            orpheus_core::log_warn!(
                "launcher",
                "failed to clean temp feed cache {}: {rm_err}",
                tmp.display()
            );
        }
        return Err(FeedError::Io(err.to_string()));
    }
    Ok(())
}

use crate::release_feed_codec::{
    ct_eq, encode_saved_feed_json, parse_envelope_json, parse_release_manifest_json,
    parse_saved_feed_json,
};
pub use crate::release_feed_codec::{
    decode_base64, decode_hex, encode_base64, encode_envelope_json, encode_hex,
    encode_release_manifest_json, sha256_bytes, sha256_hex,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Deterministic keyed SHA-256 test verifier for offline unit tests only.
    struct TestKeyedSha256Verifier;

    impl TestKeyedSha256Verifier {
        fn sign(public_key: &[u8], message: &[u8]) -> Vec<u8> {
            let mut input = Vec::with_capacity(public_key.len() + message.len());
            input.extend_from_slice(public_key);
            input.extend_from_slice(message);
            sha256_bytes(&input).to_vec()
        }

        fn make_envelope(public_key: &[u8], manifest: &ReleaseManifest) -> Vec<u8> {
            let release = encode_release_manifest_json(manifest).into_bytes();
            let signature = Self::sign(public_key, &release);
            encode_envelope_json(&Envelope { release, signature }).into_bytes()
        }
    }

    impl SignatureVerifier for TestKeyedSha256Verifier {
        fn verify(
            &self,
            public_key: &[u8],
            message: &[u8],
            signature: &[u8],
        ) -> Result<(), FeedError> {
            let expected = Self::sign(public_key, message);
            if ct_eq(&expected, signature) {
                Ok(())
            } else {
                Err(FeedError::InvalidSignature)
            }
        }
    }

    struct MapFetcher {
        responses: HashMap<String, Vec<u8>>,
        requests: Vec<String>,
    }

    impl MapFetcher {
        fn new() -> Self {
            Self {
                responses: HashMap::new(),
                requests: Vec::new(),
            }
        }

        fn insert(&mut self, base: &str, name: &str, body: Vec<u8>) {
            let key = format!("{}/{name}", base.trim_end_matches('/'));
            self.responses.insert(key, body);
        }
    }

    impl FeedFetcher for MapFetcher {
        fn fetch(&mut self, base_url: &str, name: &str) -> Result<Vec<u8>, FeedError> {
            let key = format!("{}/{name}", base_url.trim_end_matches('/'));
            self.requests.push(key.clone());
            self.responses
                .get(&key)
                .cloned()
                .ok_or_else(|| FeedError::Fetch(format!("missing {key}")))
        }
    }

    fn test_key() -> ([u8; ED25519_PUBLIC_KEY_LEN], String) {
        let key = [0x42u8; ED25519_PUBLIC_KEY_LEN];
        (key, encode_base64(&key))
    }

    #[test]
    fn default_build_config_is_unconfigured_and_makes_zero_requests() {
        let cfg = FeedConfig::from_build_env();
        assert!(!cfg.is_configured());
        let mut fetcher = MapFetcher::new();
        let res = sync_from(
            &cfg,
            "v1.0.0",
            None,
            &UnconfiguredEd25519Verifier,
            &mut fetcher,
        )
        .expect("unconfigured sync succeeds");
        assert!(res.is_none());
        assert!(fetcher.requests.is_empty());
    }

    #[test]
    fn unconfigured_verifier_fails_closed() {
        let (key, key_b64) = test_key();
        let cfg = FeedConfig {
            url: "https://updates.example.invalid/feed".to_owned(),
            key_b64,
        };
        let manifest = ReleaseManifest {
            servers: vec![ServerEntry {
                address: "play.example.invalid:13726".to_owned(),
                label: "Community".to_owned(),
            }],
            ..ReleaseManifest::default()
        };
        let mut fetcher = MapFetcher::new();
        fetcher.insert(
            &cfg.url,
            MANIFEST_NAME,
            TestKeyedSha256Verifier::make_envelope(&key, &manifest),
        );
        let err = sync_from(
            &cfg,
            "v1.0.0",
            None,
            &UnconfiguredEd25519Verifier,
            &mut fetcher,
        )
        .expect_err("must fail closed without Ed25519 backend");
        assert_eq!(err, FeedError::CryptoBackendUnavailable);
    }

    #[test]
    fn tampered_signature_and_digest_are_rejected() {
        let (key, key_b64) = test_key();
        let cfg = FeedConfig {
            url: "https://updates.example.invalid/feed".to_owned(),
            key_b64,
        };
        let payload = b"authentic release archive bytes";
        let manifest = ReleaseManifest {
            version: "v1.2.0".to_owned(),
            zip: "v1.2.0/orpheus.zip".to_owned(),
            size: payload.len() as u64,
            sha256: sha256_hex(payload),
            ..ReleaseManifest::default()
        };
        assert!(verify_payload_digest(payload, manifest.size, &manifest.sha256).is_ok());

        let mut tampered_payload = payload.to_vec();
        tampered_payload[0] ^= 0x01;
        let digest_err = verify_payload_digest(&tampered_payload, manifest.size, &manifest.sha256)
            .expect_err("tampered payload digest must fail");
        assert!(matches!(digest_err, FeedError::DigestMismatch { .. }));

        let release = encode_release_manifest_json(&manifest).into_bytes();
        let mut bad_sig = TestKeyedSha256Verifier::sign(&key, &release);
        bad_sig[0] ^= 0xFF;
        let env = encode_envelope_json(&Envelope {
            release,
            signature: bad_sig,
        })
        .into_bytes();
        let mut fetcher = MapFetcher::new();
        fetcher.insert(&cfg.url, MANIFEST_NAME, env);
        let sig_err = sync_from(&cfg, "v1.0.0", None, &TestKeyedSha256Verifier, &mut fetcher)
            .expect_err("tampered signature must fail");
        assert_eq!(sig_err, FeedError::InvalidSignature);
    }

    #[test]
    fn signed_feed_url_migration_preserves_renames_custom_and_hidden_servers() {
        let dir = tempfile::tempdir().unwrap();
        let (key, key_b64) = test_key();
        let old_url = "https://old-host.example.invalid/feed";
        let new_url = "https://new-host.example.invalid/feed";
        let cfg = FeedConfig {
            url: old_url.to_owned(),
            key_b64,
        };

        let mut list = ServerListState {
            synced: vec![
                ServerEntry {
                    address: "na.example.invalid:13726".to_owned(),
                    label: "Old NA".to_owned(),
                },
                ServerEntry {
                    address: "eu.example.invalid:13726".to_owned(),
                    label: "Old EU".to_owned(),
                },
            ],
            custom: vec![ServerEntry {
                address: "lan.local:13726".to_owned(),
                label: "My LAN".to_owned(),
            }],
            renames: BTreeMap::from([(
                "na.example.invalid:13726".to_owned(),
                "Renamed NA".to_owned(),
            )]),
            hidden: BTreeSet::from(["eu.example.invalid:13726".to_owned()]),
        };

        let redirect_manifest = ReleaseManifest {
            feed_url: new_url.to_owned(),
            ..ReleaseManifest::default()
        };
        let new_manifest = ReleaseManifest {
            min_server_version: "v1.1.0".to_owned(),
            servers: vec![
                ServerEntry {
                    address: "na.example.invalid:13726".to_owned(),
                    label: "Updated NA".to_owned(),
                },
                ServerEntry {
                    address: "eu.example.invalid:13726".to_owned(),
                    label: "Updated EU".to_owned(),
                },
                ServerEntry {
                    address: "ap.example.invalid:13726".to_owned(),
                    label: "AP East".to_owned(),
                },
            ],
            ..ReleaseManifest::default()
        };

        let mut fetcher = MapFetcher::new();
        fetcher.insert(
            old_url,
            MANIFEST_NAME,
            TestKeyedSha256Verifier::make_envelope(&key, &redirect_manifest),
        );
        fetcher.insert(
            new_url,
            MANIFEST_NAME,
            TestKeyedSha256Verifier::make_envelope(&key, &new_manifest),
        );

        let result = sync_from(
            &cfg,
            "v1.0.0",
            Some(dir.path()),
            &TestKeyedSha256Verifier,
            &mut fetcher,
        )
        .expect("redirect sync succeeds")
        .expect("configured sync yields result");
        assert_eq!(result.feed_url, new_url);
        assert_eq!(result.min_server_version, "v1.1.0");
        assert!(result.has_servers);

        list.apply_sync(&result);
        let effective = list.effective_servers();
        assert_eq!(
            effective,
            vec![
                ServerEntry {
                    address: "na.example.invalid:13726".to_owned(),
                    label: "Renamed NA".to_owned(),
                },
                ServerEntry {
                    address: "ap.example.invalid:13726".to_owned(),
                    label: "AP East".to_owned(),
                },
                ServerEntry {
                    address: "lan.local:13726".to_owned(),
                    label: "My LAN".to_owned(),
                },
            ]
        );

        // Cached servers and min_server_version verify cleanly against the origin URL.
        let cached = load_cached_servers(&cfg, dir.path(), &TestKeyedSha256Verifier)
            .expect("cached servers load");
        assert_eq!(cached.0.len(), 3);
        assert!(!cached.1);
        assert_eq!(
            load_cached_min_server_version(&cfg, dir.path(), &TestKeyedSha256Verifier).as_deref(),
            Some("v1.1.0")
        );

        // A subsequent sync starts directly at the cached redirected host.
        fetcher.requests.clear();
        let _second = sync_from(
            &cfg,
            "v1.0.0",
            Some(dir.path()),
            &TestKeyedSha256Verifier,
            &mut fetcher,
        )
        .expect("cached redirect sync succeeds");
        assert_eq!(fetcher.requests, vec![format!("{new_url}/{MANIFEST_NAME}")]);
    }

    #[test]
    fn rejects_https_downgrade_and_redirect_loops() {
        assert_eq!(
            valid_target_url(
                "http://insecure.example.invalid",
                "https://secure.example.invalid"
            ),
            Err(FeedError::HttpsDowngrade)
        );
        assert!(valid_target_url("https://user:pass@example.invalid", "").is_err());

        let (key, key_b64) = test_key();
        let a = "https://a.example.invalid/feed";
        let b = "https://b.example.invalid/feed";
        let cfg = FeedConfig {
            url: a.to_owned(),
            key_b64,
        };
        let mut fetcher = MapFetcher::new();
        fetcher.insert(
            a,
            MANIFEST_NAME,
            TestKeyedSha256Verifier::make_envelope(
                &key,
                &ReleaseManifest {
                    feed_url: b.to_owned(),
                    ..ReleaseManifest::default()
                },
            ),
        );
        fetcher.insert(
            b,
            MANIFEST_NAME,
            TestKeyedSha256Verifier::make_envelope(
                &key,
                &ReleaseManifest {
                    feed_url: a.to_owned(),
                    ..ReleaseManifest::default()
                },
            ),
        );
        let err = sync_from(&cfg, "v1.0.0", None, &TestKeyedSha256Verifier, &mut fetcher)
            .expect_err("loop must be rejected");
        assert_eq!(err, FeedError::RedirectLoop);
    }

    #[test]
    fn sha256_and_base64_match_standard_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode_base64("Zm9vYg==").unwrap(), b"foob");
    }

    #[test]
    fn version_parsing_and_comparison_reject_prereleases() {
        assert_eq!(parse_release_version("v1.2.3"), Some([1, 2, 3]));
        assert_eq!(parse_release_version("v01.2.3"), None);
        assert_eq!(parse_release_version("1.2.3"), None);
        assert_eq!(parse_release_version("v1.2.3-rc1"), None);
        assert!(is_newer_version("v1.2.4", "v1.2.3"));
        assert!(!is_newer_version("v1.2.3", "v1.2.3"));
        assert!(!is_newer_version("v2.0.0-alpha", "v1.0.0"));
    }
}
