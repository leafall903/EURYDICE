//! Offline-first `workshop.codes` share-code fetcher and bounded disk cache.
//!
//! Provenance: adapted from OpenWatch `internal/workshopcodes/workshopcodes.go`
//! (OpenWatch Snapshot License 1.0, commit `45b5c2ce`).
//!
//! Design split with existing EURYDICE code:
//! - [`crate::accounts`] (`share_codes.rs`) persists same-server custom share
//!   codes issued by local players inside account profile JSONs.
//! - `orpheus-workshop` stays strictly pure, offline, and deterministic with
//!   zero HTTP or filesystem dependencies.
//! - This module handles retail `workshop.codes` exports via a pluggable
//!   [`Transport`] trait so cache lookups, `Offline` gating, crawl-delay
//!   spacing, payload bounds, same-origin redirect guards, and atomic `.part`
//!   writes all run deterministically with no extra crates.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::Deserialize;

/// Default upstream host for retail share codes.
pub const DEFAULT_BASE: &str = "https://workshop.codes";
/// Default User-Agent sent on outbound requests.
pub const DEFAULT_USER_AGENT: &str = "EURYDICE-workshop-import/1.0";
/// Minimum spacing between outbound requests (`robots.txt: Crawl-delay 3`).
pub const DEFAULT_DELAY: Duration = Duration::from_secs(3);
/// Per-request timeout passed to the [`Transport`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum cached `CODE.txt` files retained in the cache directory.
pub const DEFAULT_MAX_KEPT_FILES: usize = 500;
/// Maximum total bytes retained across cached `CODE.txt` files (64 MiB).
pub const DEFAULT_MAX_KEPT_BYTES: u64 = 64 << 20;
/// Maximum metadata JSON response size (64 KiB).
pub const MAX_JSON_BYTES: usize = 64 << 10;
/// Maximum exported Workshop snippet size (2 MiB).
pub const MAX_SNIPPET_BYTES: usize = 2 << 20;
/// Maximum same-origin redirects followed per logical request.
pub const MAX_REDIRECTS: usize = 3;

const MIN_CODE_LEN: usize = 4;
const MAX_CODE_LEN: usize = 6;

/// Where a resolved Workshop export came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeSource {
    /// Loaded from the local `<dir>/<CODE>.txt` cache without network I/O.
    Kept,
    /// Retrieved through the [`Transport`] and persisted to the local cache.
    Fetched,
}

/// Outbound HTTP GET request handed to a [`Transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchRequest {
    pub url: String,
    pub user_agent: String,
    pub timeout: Duration,
    pub max_bytes: usize,
}

/// HTTP response returned by a [`Transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchResponse {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

impl FetchResponse {
    pub fn ok(body: Vec<u8>) -> Self {
        Self {
            status: 200,
            location: None,
            body,
        }
    }

    pub fn redirect(status: u16, location: impl Into<String>) -> Self {
        Self {
            status,
            location: Some(location.into()),
            body: Vec::new(),
        }
    }
}

/// Minimal HTTP GET abstraction so tests and offline deployments require no HTTP crate.
pub trait Transport: Send + Sync {
    fn get(&self, req: &FetchRequest) -> Result<FetchResponse, String>;
}

/// Monotonic clock abstraction used to enforce [`DEFAULT_DELAY`] deterministically.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

/// Wall monotonic clock backed by `std::time::Instant` and `std::thread::sleep`.
#[derive(Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Errors returned by [`Fetcher::get`] and redirect/origin checks.
#[derive(Debug)]
pub enum FetchError {
    InvalidCode(String),
    /// Mirrors OpenWatch `ErrOffline`: uncached code while fetching is disabled.
    Offline,
    InvalidUrl(String),
    CrossOriginRedirect {
        origin: String,
        target: String,
    },
    TooManyRedirects {
        max: usize,
    },
    HttpStatus {
        url: String,
        status: u16,
    },
    PayloadTooLarge {
        url: String,
        limit: usize,
    },
    InvalidJson {
        code: String,
        message: String,
    },
    InvalidSnippetUrl {
        code: String,
        snippet_url: String,
        expected_origin: String,
    },
    InvalidSnippet {
        code: String,
    },
    Transport(String),
    Io(io::Error),
}

impl FetchError {
    pub fn is_offline(&self) -> bool {
        matches!(self, Self::Offline)
    }
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCode(code) => {
                write!(
                    f,
                    "workshop codes: {code:?} is not a code ({MIN_CODE_LEN} to {MAX_CODE_LEN} letters and digits)"
                )
            }
            Self::Offline => write!(f, "workshop codes: not kept here, and fetching is off"),
            Self::InvalidUrl(msg) => write!(f, "workshop codes: invalid url: {msg}"),
            Self::CrossOriginRedirect { origin, target } => {
                write!(
                    f,
                    "workshop codes: refused cross-origin redirect from {origin} to {target}"
                )
            }
            Self::TooManyRedirects { max } => {
                write!(f, "workshop codes: too many redirects (max {max})")
            }
            Self::HttpStatus { url, status } => {
                write!(f, "workshop codes: {url}: HTTP {status}")
            }
            Self::PayloadTooLarge { url, limit } => {
                write!(f, "workshop codes: {url}: more than {limit} bytes")
            }
            Self::InvalidJson { code, message } => {
                write!(f, "workshop codes: {code}: invalid json: {message}")
            }
            Self::InvalidSnippetUrl {
                code,
                snippet_url,
                expected_origin,
            } => {
                write!(
                    f,
                    "workshop codes: {code}: snippet_url {snippet_url:?} is not on {expected_origin}"
                )
            }
            Self::InvalidSnippet { code } => {
                write!(f, "workshop codes: {code}: the snippet is no export")
            }
            Self::Transport(msg) => write!(f, "workshop codes: {msg}"),
            Self::Io(err) => write!(f, "workshop codes: {err}"),
        }
    }
}

impl std::error::Error for FetchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FetchError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Configuration for [`Fetcher`].
#[derive(Debug, Clone)]
pub struct FetcherConfig {
    pub dir: PathBuf,
    pub base: String,
    pub user_agent: String,
    pub delay: Duration,
    pub timeout: Duration,
    pub max_kept_files: usize,
    pub max_kept_bytes: u64,
}

impl FetcherConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            base: DEFAULT_BASE.to_owned(),
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            delay: DEFAULT_DELAY,
            timeout: DEFAULT_TIMEOUT,
            max_kept_files: DEFAULT_MAX_KEPT_FILES,
            max_kept_bytes: DEFAULT_MAX_KEPT_BYTES,
        }
    }

    fn effective_max_files(&self) -> usize {
        if self.max_kept_files == 0 {
            DEFAULT_MAX_KEPT_FILES
        } else {
            self.max_kept_files
        }
    }

    fn effective_max_bytes(&self) -> u64 {
        if self.max_kept_bytes == 0 {
            DEFAULT_MAX_KEPT_BYTES
        } else {
            self.max_kept_bytes
        }
    }
}

#[derive(Deserialize)]
struct CodeInfo {
    #[serde(default)]
    snippet_url: String,
}

/// Offline-first share-code fetcher with serialized rate limiting and a bounded cache.
pub struct Fetcher {
    config: FetcherConfig,
    transport: Option<Arc<dyn Transport>>,
    clock: Arc<dyn Clock>,
    offline: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Serializes outbound fetches and tracks the timestamp of the last request.
    last_request: Mutex<Option<Instant>>,
}

impl Fetcher {
    /// Creates an offline-only fetcher until [`Self::with_transport`] is configured.
    pub fn new(config: FetcherConfig) -> Self {
        Self {
            config,
            transport: None,
            clock: Arc::new(SystemClock),
            offline: None,
            last_request: Mutex::new(None),
        }
    }

    pub fn with_transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_offline_check(mut self, check: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.offline = Some(check);
        self
    }

    /// Returns `<dir>/<CODE>.txt` where `code` is uppercased.
    pub fn path(&self, code: &str) -> PathBuf {
        self.config
            .dir
            .join(format!("{}.txt", code.trim().to_ascii_uppercase()))
    }

    /// Returns the cached export text if `<CODE>.txt` exists and is non-empty.
    pub fn kept(&self, code: &str) -> Option<String> {
        let code = code.trim().to_ascii_uppercase();
        if !is_valid_code(&code) {
            return None;
        }
        let raw = fs::read_to_string(self.path(&code)).ok()?;
        (!raw.is_empty()).then_some(raw)
    }

    /// Resolves `code` from the local cache first, falling back to the [`Transport`]
    /// only when online and uncached.
    pub fn get(&self, code: &str) -> Result<(String, CodeSource), FetchError> {
        let code = code.trim().to_ascii_uppercase();
        if !is_valid_code(&code) {
            return Err(FetchError::InvalidCode(code));
        }
        if let Some(text) = self.kept(&code) {
            return Ok((text, CodeSource::Kept));
        }
        if self.is_offline() {
            return Err(FetchError::Offline);
        }
        let mut last = self
            .last_request
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Re-check after acquiring the fetch gate in case another thread populated the cache.
        if let Some(text) = self.kept(&code) {
            return Ok((text, CodeSource::Kept));
        }
        let Some(transport) = self.transport.as_deref() else {
            return Err(FetchError::Offline);
        };
        let base = ParsedUrl::parse(&self.config.base)?;
        let info_url = base.join_path(&format!("{code}.json"));
        let raw_info =
            self.fetch_following_redirects(transport, &mut last, &base, &info_url, MAX_JSON_BYTES)?;
        let info: CodeInfo =
            serde_json::from_slice(&raw_info).map_err(|err| FetchError::InvalidJson {
                code: code.clone(),
                message: err.to_string(),
            })?;
        if info.snippet_url.trim().is_empty() {
            return Err(FetchError::InvalidSnippetUrl {
                code,
                snippet_url: info.snippet_url,
                expected_origin: base.origin(),
            });
        }
        let snippet_url =
            base.resolve(&info.snippet_url)
                .map_err(|_| FetchError::InvalidSnippetUrl {
                    code: code.clone(),
                    snippet_url: info.snippet_url.clone(),
                    expected_origin: base.origin(),
                })?;
        if !base.same_origin(&snippet_url) {
            return Err(FetchError::InvalidSnippetUrl {
                code,
                snippet_url: info.snippet_url,
                expected_origin: base.origin(),
            });
        }
        let raw_snippet = self.fetch_following_redirects(
            transport,
            &mut last,
            &base,
            &snippet_url.raw,
            MAX_SNIPPET_BYTES,
        )?;
        let text = String::from_utf8(raw_snippet)
            .map_err(|_| FetchError::InvalidSnippet { code: code.clone() })?;
        if !text.contains('{') {
            return Err(FetchError::InvalidSnippet { code });
        }
        self.keep(&self.path(&code), text.as_bytes())?;
        Ok((text, CodeSource::Fetched))
    }

    fn is_offline(&self) -> bool {
        self.transport.is_none() || self.offline.as_ref().is_some_and(|check| check())
    }

    fn fetch_following_redirects(
        &self,
        transport: &dyn Transport,
        last_request: &mut Option<Instant>,
        origin: &ParsedUrl,
        initial_url: &str,
        max_bytes: usize,
    ) -> Result<Vec<u8>, FetchError> {
        let mut current = initial_url.to_owned();
        let mut redirects_seen = 0usize;
        loop {
            let response = self.request_once(transport, last_request, &current, max_bytes)?;
            if matches!(response.status, 301 | 302 | 303 | 307 | 308) {
                let location = response.location.as_deref().ok_or_else(|| {
                    FetchError::InvalidUrl(format!(
                        "redirect {} without Location header",
                        response.status
                    ))
                })?;
                let next = check_same_origin_redirect(origin, &current, location, redirects_seen)?;
                current = next;
                redirects_seen += 1;
                continue;
            }
            if response.status != 200 {
                return Err(FetchError::HttpStatus {
                    url: current,
                    status: response.status,
                });
            }
            if response.body.len() > max_bytes {
                return Err(FetchError::PayloadTooLarge {
                    url: current,
                    limit: max_bytes,
                });
            }
            return Ok(response.body);
        }
    }

    fn request_once(
        &self,
        transport: &dyn Transport,
        last_request: &mut Option<Instant>,
        url: &str,
        max_bytes: usize,
    ) -> Result<FetchResponse, FetchError> {
        if let Some(previous) = *last_request {
            let elapsed = self.clock.now().saturating_duration_since(previous);
            if elapsed < self.config.delay {
                self.clock.sleep(self.config.delay - elapsed);
            }
        }
        *last_request = Some(self.clock.now());
        let req = FetchRequest {
            url: url.to_owned(),
            user_agent: self.config.user_agent.clone(),
            timeout: self.config.timeout,
            max_bytes,
        };
        transport.get(&req).map_err(FetchError::Transport)
    }

    /// Writes `bytes` via `<CODE>.txt.part` + rename while enforcing cache bounds.
    fn keep(&self, path: &Path, bytes: &[u8]) -> Result<(), FetchError> {
        let max_files = self.config.effective_max_files();
        let max_bytes = self.config.effective_max_bytes();
        let incoming_len = bytes.len() as u64;
        if incoming_len > max_bytes {
            // Single export exceeds the configured cache cap; serve without persisting.
            return Ok(());
        }
        let dir = path
            .parent()
            .ok_or_else(|| FetchError::Io(io::Error::new(io::ErrorKind::InvalidInput, "no dir")))?;
        fs::create_dir_all(dir)?;
        let incoming_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        prune_cache(dir, incoming_name, max_files, max_bytes, incoming_len)?;
        let mut part = path.as_os_str().to_os_string();
        part.push(".part");
        let part_path = PathBuf::from(part);
        if let Err(err) = fs::write(&part_path, bytes) {
            remove_part_best_effort(&part_path);
            return Err(err.into());
        }
        if let Err(err) = fs::rename(&part_path, path) {
            remove_part_best_effort(&part_path);
            return Err(err.into());
        }
        Ok(())
    }
}

/// Reports whether `code` is 4 to 6 ASCII letters or digits.
pub fn is_valid_code(code: &str) -> bool {
    (MIN_CODE_LEN..=MAX_CODE_LEN).contains(&code.len())
        && code.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

fn check_same_origin_redirect(
    origin: &ParsedUrl,
    current_url: &str,
    location: &str,
    redirects_seen: usize,
) -> Result<String, FetchError> {
    if redirects_seen >= MAX_REDIRECTS {
        return Err(FetchError::TooManyRedirects { max: MAX_REDIRECTS });
    }
    let current = ParsedUrl::parse(current_url)?;
    let target = current.resolve(location)?;
    if !origin.same_origin(&target) {
        return Err(FetchError::CrossOriginRedirect {
            origin: origin.origin(),
            target: target.origin(),
        });
    }
    Ok(target.raw)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    path: String,
    raw: String,
}

impl ParsedUrl {
    fn parse(input: &str) -> Result<Self, FetchError> {
        let trimmed = input.trim();
        if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ') {
            return Err(FetchError::InvalidUrl(trimmed.to_owned()));
        }
        let no_fragment = trimmed.split('#').next().unwrap_or(trimmed);
        let (scheme_raw, rest) = no_fragment
            .split_once("://")
            .ok_or_else(|| FetchError::InvalidUrl(trimmed.to_owned()))?;
        let scheme = scheme_raw.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err(FetchError::InvalidUrl(trimmed.to_owned()));
        }
        let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if authority.is_empty() || authority.contains('@') {
            return Err(FetchError::InvalidUrl(trimmed.to_owned()));
        }
        let (host, port) =
            parse_host_port(authority).ok_or_else(|| FetchError::InvalidUrl(trimmed.to_owned()))?;
        let path_and_query = &rest[authority_end..];
        let path = path_and_query
            .split('?')
            .next()
            .unwrap_or_default()
            .to_owned();
        Ok(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            port,
            path,
            raw: no_fragment.to_owned(),
        })
    }

    fn effective_port(&self) -> u16 {
        self.port.unwrap_or(match self.scheme.as_str() {
            "https" => 443,
            _ => 80,
        })
    }

    fn origin(&self) -> String {
        let host_display = if self.host.contains(':') && !self.host.starts_with('[') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        match self.port {
            Some(port) => format!("{}://{host_display}:{port}", self.scheme),
            None => format!("{}://{host_display}", self.scheme),
        }
    }

    fn same_origin(&self, other: &Self) -> bool {
        self.scheme == other.scheme
            && self.host == other.host
            && self.effective_port() == other.effective_port()
    }

    fn join_path(&self, segment: &str) -> String {
        let base_path = self.path.trim_end_matches('/');
        let seg = segment.trim_start_matches('/');
        if base_path.is_empty() {
            format!("{}/{seg}", self.origin())
        } else {
            format!("{}{base_path}/{seg}", self.origin())
        }
    }

    fn resolve(&self, reference: &str) -> Result<Self, FetchError> {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return Err(FetchError::InvalidUrl("empty reference".to_owned()));
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Self::parse(trimmed);
        }
        if let Some(after_scheme) = trimmed.strip_prefix("//") {
            return Self::parse(&format!("{}://{after_scheme}", self.scheme));
        }
        if trimmed.starts_with('/') {
            return Self::parse(&format!("{}{trimmed}", self.origin()));
        }
        let dir = match self.path.rfind('/') {
            Some(idx) => &self.path[..=idx],
            None => "/",
        };
        Self::parse(&format!("{}{dir}{trimmed}", self.origin()))
    }
}

fn parse_host_port(authority: &str) -> Option<(&str, Option<u16>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        if host.is_empty() {
            return None;
        }
        let after = &rest[end + 1..];
        if after.is_empty() {
            return Some((host, None));
        }
        let port_str = after.strip_prefix(':')?;
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        return Some((host, Some(port)));
    }
    Some((authority, None))
}

fn remove_part_best_effort(path: &Path) {
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != io::ErrorKind::NotFound {
            // Primary write/rename error takes precedence; caller returns it directly.
        }
    }
}

struct CacheEntry {
    path: PathBuf,
    name: String,
    size: u64,
    modified: SystemTime,
}

fn prune_cache(
    dir: &Path,
    incoming_name: &str,
    max_files: usize,
    max_bytes: u64,
    incoming_size: u64,
) -> io::Result<()> {
    let mut kept = Vec::new();
    let mut total_bytes = 0u64;
    for entry in fs::read_dir(dir)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !name.ends_with(".txt") || name.eq_ignore_ascii_case(incoming_name) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let size = meta.len();
        let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(size);
        kept.push(CacheEntry {
            path: entry.path(),
            name: name.to_owned(),
            size,
            modified,
        });
    }
    kept.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut remaining = kept.len();
    for item in kept {
        if remaining < max_files && total_bytes.saturating_add(incoming_size) <= max_bytes {
            break;
        }
        if fs::remove_file(&item.path).is_ok() {
            remaining -= 1;
            total_bytes = total_bytes.saturating_sub(item.size);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    struct FakeClock {
        start: Instant,
        elapsed: Mutex<Duration>,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl FakeClock {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                elapsed: Mutex::new(Duration::ZERO),
                sleeps: Mutex::new(Vec::new()),
            }
        }

        fn recorded_sleeps(&self) -> Vec<Duration> {
            self.sleeps.lock().unwrap().clone()
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.start + *self.elapsed.lock().unwrap()
        }

        fn sleep(&self, duration: Duration) {
            self.sleeps.lock().unwrap().push(duration);
            *self.elapsed.lock().unwrap() += duration;
        }
    }

    struct StubTransport {
        responses: Mutex<VecDeque<Result<FetchResponse, String>>>,
        requests: Mutex<Vec<FetchRequest>>,
        call_count: AtomicUsize,
    }

    impl StubTransport {
        fn new(responses: Vec<Result<FetchResponse, String>>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
                call_count: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.call_count.load(Ordering::SeqCst)
        }

        fn recorded_requests(&self) -> Vec<FetchRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Transport for StubTransport {
        fn get(&self, req: &FetchRequest) -> Result<FetchResponse, String> {
            self.call_count.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(format!("unexpected request: {}", req.url)))
        }
    }

    fn json_ok(snippet_url: &str) -> Result<FetchResponse, String> {
        let body = format!(r#"{{"code":"ABCD","title":"Test","snippet_url":"{snippet_url}"}}"#);
        Ok(FetchResponse::ok(body.into_bytes()))
    }

    #[test]
    fn valid_code_accepts_4_to_6_alnum_only() {
        assert!(is_valid_code("ABCD"));
        assert!(is_valid_code("a1B2c3"));
        assert!(!is_valid_code("ABC"));
        assert!(!is_valid_code("ABCDEFG"));
        assert!(!is_valid_code("AB-D"));
        assert!(!is_valid_code("../A"));
    }

    #[test]
    fn cached_code_serves_offline_with_zero_requests() {
        let dir = tempfile::tempdir().unwrap();
        let cached = "settings { main { Description: \"kept\" } }";
        fs::write(dir.path().join("ABCD.txt"), cached).unwrap();

        let transport = Arc::new(StubTransport::new(vec![]));
        let offline = Arc::new(AtomicBool::new(true));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport.clone())
            .with_offline_check(Arc::new(move || offline.load(Ordering::SeqCst)));

        let (text, source) = fetcher.get(" abcd ").unwrap();
        assert_eq!(text, cached);
        assert_eq!(source, CodeSource::Kept);
        assert_eq!(transport.calls(), 0);
    }

    #[test]
    fn offline_mode_returns_err_offline_for_uncached_codes() {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(StubTransport::new(vec![]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport.clone())
            .with_offline_check(Arc::new(|| true));

        let err = fetcher.get("ABCD").unwrap_err();
        assert!(err.is_offline());
        assert_eq!(transport.calls(), 0);

        // Fetcher without any transport is also offline.
        let bare = Fetcher::new(FetcherConfig::new(dir.path()));
        assert!(bare.get("ABCD").unwrap_err().is_offline());
    }

    #[test]
    fn cross_origin_redirect_and_snippet_url_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(StubTransport::new(vec![Ok(FetchResponse::redirect(
            302,
            "https://evil.example/ABCD.json",
        ))]));
        let clock = Arc::new(FakeClock::new());
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport)
            .with_clock(clock.clone());

        let err = fetcher.get("ABCD").unwrap_err();
        assert!(matches!(err, FetchError::CrossOriginRedirect { .. }));

        // Scheme downgrade on redirect is also rejected.
        let transport = Arc::new(StubTransport::new(vec![Ok(FetchResponse::redirect(
            301,
            "http://workshop.codes/ABCD.json",
        ))]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport)
            .with_clock(clock.clone());
        let err = fetcher.get("ABCD").unwrap_err();
        assert!(matches!(err, FetchError::CrossOriginRedirect { .. }));

        // Cross-origin snippet_url is rejected before issuing the second request.
        let transport = Arc::new(StubTransport::new(vec![json_ok(
            "https://other.example/raw/1",
        )]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport.clone())
            .with_clock(clock);
        let err = fetcher.get("ABCD").unwrap_err();
        assert!(matches!(err, FetchError::InvalidSnippetUrl { .. }));
        assert_eq!(transport.calls(), 1);
    }

    #[test]
    fn too_many_same_origin_redirects_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(StubTransport::new(vec![
            Ok(FetchResponse::redirect(302, "/step1")),
            Ok(FetchResponse::redirect(302, "/step2")),
            Ok(FetchResponse::redirect(302, "/step3")),
            Ok(FetchResponse::redirect(302, "/step4")),
        ]));
        let clock = Arc::new(FakeClock::new());
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport.clone())
            .with_clock(clock);

        let err = fetcher.get("ABCD").unwrap_err();
        assert!(matches!(err, FetchError::TooManyRedirects { max: 3 }));
        assert_eq!(transport.calls(), 4);
    }

    #[test]
    fn payloads_over_size_caps_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new());

        // > 64 KiB JSON rejected.
        let big_json = vec![b'{'; MAX_JSON_BYTES + 1];
        let transport = Arc::new(StubTransport::new(vec![Ok(FetchResponse::ok(big_json))]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport)
            .with_clock(clock.clone());
        let err = fetcher.get("JSON1").unwrap_err();
        assert!(matches!(
            err,
            FetchError::PayloadTooLarge {
                limit: MAX_JSON_BYTES,
                ..
            }
        ));

        // > 2 MiB snippet rejected and not persisted.
        let big_snippet = vec![b'{'; MAX_SNIPPET_BYTES + 1];
        let transport = Arc::new(StubTransport::new(vec![
            json_ok("/raw/big"),
            Ok(FetchResponse::ok(big_snippet)),
        ]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport)
            .with_clock(clock);
        let err = fetcher.get("BIG1").unwrap_err();
        assert!(matches!(
            err,
            FetchError::PayloadTooLarge {
                limit: MAX_SNIPPET_BYTES,
                ..
            }
        ));
        assert!(!dir.path().join("BIG1.txt").exists());
    }

    #[test]
    fn three_second_delay_is_enforced_between_requests() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new());
        let transport = Arc::new(StubTransport::new(vec![
            json_ok("/raw/1"),
            Ok(FetchResponse::ok(b"{ rule(\"a\") }".to_vec())),
            json_ok("/raw/2"),
            Ok(FetchResponse::ok(b"{ rule(\"b\") }".to_vec())),
        ]));
        let fetcher = Fetcher::new(FetcherConfig::new(dir.path()))
            .with_transport(transport.clone())
            .with_clock(clock.clone());

        let (first, src1) = fetcher.get("CODE1").unwrap();
        assert_eq!(src1, CodeSource::Fetched);
        assert!(first.contains("rule(\"a\")"));

        let (second, src2) = fetcher.get("CODE2").unwrap();
        assert_eq!(src2, CodeSource::Fetched);
        assert!(second.contains("rule(\"b\")"));

        assert_eq!(
            clock.recorded_sleeps(),
            vec![DEFAULT_DELAY, DEFAULT_DELAY, DEFAULT_DELAY]
        );
        let reqs = transport.recorded_requests();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].url, "https://workshop.codes/CODE1.json");
        assert_eq!(reqs[0].max_bytes, MAX_JSON_BYTES);
        assert_eq!(reqs[1].url, "https://workshop.codes/raw/1");
        assert_eq!(reqs[1].max_bytes, MAX_SNIPPET_BYTES);
        assert_eq!(reqs[0].user_agent, DEFAULT_USER_AGENT);
    }

    #[test]
    fn atomic_part_write_and_bounded_cache_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(FakeClock::new());
        let mut config = FetcherConfig::new(dir.path());
        config.max_kept_files = 2;
        config.max_kept_bytes = 64;

        let transport = Arc::new(StubTransport::new(vec![
            json_ok("/raw/a"),
            Ok(FetchResponse::ok(b"{ a: 1234567890 }".to_vec())),
            json_ok("/raw/b"),
            Ok(FetchResponse::ok(b"{ b: 1234567890 }".to_vec())),
            json_ok("/raw/c"),
            Ok(FetchResponse::ok(b"{ c: 1234567890 }".to_vec())),
        ]));
        let fetcher = Fetcher::new(config)
            .with_transport(transport)
            .with_clock(clock.clone());

        fetcher.get("AAAA").unwrap();
        fetcher.get("BBBB").unwrap();
        fetcher.get("CCCC").unwrap();

        let entries: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        // No leftover .part files and file count stays bounded to 2.
        assert!(!entries.iter().any(|name| name.ends_with(".part")));
        assert_eq!(entries.len(), 2);
        assert!(!dir.path().join("AAAA.txt").exists());
        assert!(dir.path().join("BBBB.txt").exists());
        assert!(dir.path().join("CCCC.txt").exists());

        // Single export larger than max_kept_bytes is served without persisting.
        let mut small_cap = FetcherConfig::new(dir.path());
        small_cap.max_kept_files = 5;
        small_cap.max_kept_bytes = 10;
        let transport = Arc::new(StubTransport::new(vec![
            json_ok("/raw/big"),
            Ok(FetchResponse::ok(b"{ payload: 12345 }".to_vec())),
        ]));
        let fetcher = Fetcher::new(small_cap)
            .with_transport(transport)
            .with_clock(clock.clone());
        let (text, source) = fetcher.get("DDDD").unwrap();
        assert_eq!(source, CodeSource::Fetched);
        assert_eq!(text, "{ payload: 12345 }");
        assert!(!dir.path().join("DDDD.txt").exists());

        // Byte cap evicts oldest entry even when file count is below max_kept_files.
        let byte_dir = tempfile::tempdir().unwrap();
        let mut byte_cfg = FetcherConfig::new(byte_dir.path());
        byte_cfg.max_kept_files = 10;
        byte_cfg.max_kept_bytes = 35;
        let transport = Arc::new(StubTransport::new(vec![
            json_ok("/raw/1"),
            Ok(FetchResponse::ok(b"{ 1: 1234567890 }".to_vec())),
            json_ok("/raw/2"),
            Ok(FetchResponse::ok(b"{ 2: 1234567890 }".to_vec())),
            json_ok("/raw/3"),
            Ok(FetchResponse::ok(b"{ 3: 1234567890 }".to_vec())),
        ]));
        let fetcher = Fetcher::new(byte_cfg)
            .with_transport(transport)
            .with_clock(clock);
        fetcher.get("CODE1").unwrap();
        fetcher.get("CODE2").unwrap();
        fetcher.get("CODE3").unwrap();
        assert!(!byte_dir.path().join("CODE1.txt").exists());
        assert!(byte_dir.path().join("CODE2.txt").exists());
        assert!(byte_dir.path().join("CODE3.txt").exists());
    }
}
