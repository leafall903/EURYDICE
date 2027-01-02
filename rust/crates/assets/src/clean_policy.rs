//! Tier-1 clean-install integrity policy and cached SHA-256 preflight.
//!
//! Adapted from OpenWatch `internal/cleanpolicy/cleanpolicy.go`,
//! `internal/cleanpolicy/cache.go`, and `docs/INTEGRITY.md` (Tier 1 only),
//! distributed under OpenWatch Snapshot License 1.0 (commit `45b5c2ce`).
//!
//! Scope is strictly read-only local preflight verification against the game
//! install directory. Tier-2 elevated handle/window scanning, lobby message
//! `20819`, and automated bans are intentionally excluded.

#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use orpheus_casc::{BuildInfo, install_root};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Result, asset_error, cache::read_build_identity};

/// Current clean-install policy format version written by [`CleanPolicy::generate`].
pub const POLICY_VERSION: u32 = 3;
/// `"data"` mode verifying storage archives/indexes by size and SHA-256.
pub const DATA_MODE_HASH: &str = "hash";
/// Legacy version-2 `"data"` mode verifying storage archives/indexes by size only.
pub const DATA_MODE_INDEX: &str = "index";
/// Default operator policy filename.
pub const POLICY_FILE_NAME: &str = "clean_policy.json";
/// Current hash cache schema version.
pub const CACHE_VERSION: u32 = 1;

const HASH_BUFFER_SIZE: usize = 256 * 1024;
const DATA_DIR_REL: &str = "data/casc/data";

fn default_cache_version() -> u32 {
    CACHE_VERSION
}

/// One executable or asset file expected by a [`CleanPolicy`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyFile {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// One CASC storage archive or index file under `data/casc/data`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyDataFile {
    pub path: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sha256: String,
}

/// Tier-1 clean-install verification policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanPolicy {
    pub version: u32,
    #[serde(default)]
    pub build: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code: Vec<PolicyFile>,
    /// Legacy version-1 alias for `code`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<PolicyFile>,
    #[serde(default)]
    pub data: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_files: Vec<PolicyDataFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<PolicyFile>,
    #[serde(default)]
    pub no_stray_executables: bool,
    #[serde(default)]
    pub allow_extra: Vec<String>,
}

/// Cached file metadata and lowercase SHA-256 digest for one install-relative path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub size: u64,
    pub mtime_ns: i128,
    pub sha256: String,
}

/// Persistent hash cache keyed by slash-separated install-relative paths.
///
/// Entries are invalidated whenever a file's size or modification time changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanPolicyCache {
    #[serde(default = "default_cache_version")]
    pub version: u32,
    #[serde(default)]
    pub entries: BTreeMap<String, CacheEntry>,
}

impl Default for CleanPolicyCache {
    fn default() -> Self {
        Self::empty()
    }
}

/// Result returned by [`verify_install`] and [`verify_install_cached`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CleanPolicyVerifyReport {
    /// Sorted human-readable policy differences; empty means clean.
    pub diffs: Vec<String>,
    /// Number of files satisfied from cache without reading bytes from disk.
    pub cache_hits: usize,
    /// Number of files opened and SHA-256 hashed from disk.
    pub files_hashed: usize,
    /// Sorted slash paths of files hashed during this verification pass.
    pub hashed_paths: Vec<String>,
}

impl CleanPolicyVerifyReport {
    /// Returns `true` when the install satisfies every policy rule.
    pub fn is_clean(&self) -> bool {
        self.diffs.is_empty()
    }

    /// Convert a report with differences into a [`CleanPolicyVerifyError`].
    pub fn into_result(self) -> std::result::Result<(), CleanPolicyVerifyError> {
        if self.diffs.is_empty() {
            Ok(())
        } else {
            Err(CleanPolicyVerifyError { diffs: self.diffs })
        }
    }
}

/// Error describing one or more differences against a [`CleanPolicy`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanPolicyVerifyError {
    pub diffs: Vec<String>,
}

impl fmt::Display for CleanPolicyVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.diffs.is_empty() {
            return f.write_str("clean policy verification failed");
        }
        write!(
            f,
            "install does not match clean policy ({} differences): {}",
            self.diffs.len(),
            self.diffs.join("; ")
        )
    }
}

impl std::error::Error for CleanPolicyVerifyError {}

/// Returns `true` if `rel` ends with `.exe` or `.dll` (case-insensitive).
pub fn is_executable(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    lower.ends_with(".exe") || lower.ends_with(".dll")
}

/// Returns `true` if a filename directly inside `data/casc/data` is a CASC archive or index.
pub fn is_data_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("data.") || lower.ends_with(".idx")
}

/// Returns `true` if `s` is exactly 64 lowercase ASCII hex digits.
pub fn is_valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns the lowercase 64-hex SHA-256 digest of raw policy bytes.
pub fn policy_sha256(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

/// Returns `true` if `rel` is a valid slash-separated relative path inside an install root.
pub fn is_valid_rel_path(rel: &str) -> bool {
    if rel.is_empty() || rel == "." || rel.contains('\\') || rel.contains(':') {
        return false;
    }
    if rel.starts_with('/') || rel.ends_with('/') {
        return false;
    }
    rel.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn validate_glob_pattern(pat: &str) -> bool {
    if pat.is_empty() || pat.contains('\\') {
        return false;
    }
    let bytes = pat.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' {
            let mut j = i + 1;
            if j < bytes.len() && (bytes[j] == b'!' || bytes[j] == b'^') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b']' {
                j += 1;
            }
            while j < bytes.len() && bytes[j] != b']' {
                j += 1;
            }
            if j >= bytes.len() {
                return false;
            }
            i = j + 1;
        } else {
            i += 1;
        }
    }
    true
}

/// Returns `true` if `rel` matches any `allow_extra` glob pattern (case-insensitive).
///
/// `**` matches zero or more path segments; within a single segment, `*`, `?`,
/// and `[...]` character classes match like standard path globs.
pub fn is_allowed(patterns: &[String], rel: &str) -> bool {
    let rel_lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = rel_lower.split('/').collect();
    for pat in patterns {
        let pat_lower = pat.to_ascii_lowercase();
        let pat_parts: Vec<&str> = pat_lower.split('/').collect();
        if match_parts(&pat_parts, &parts) {
            return true;
        }
    }
    false
}

fn match_parts(pat: &[&str], parts: &[&str]) -> bool {
    if pat.is_empty() {
        return parts.is_empty();
    }
    if pat[0] == "**" {
        for i in 0..=parts.len() {
            if match_parts(&pat[1..], &parts[i..]) {
                return true;
            }
        }
        return false;
    }
    if parts.is_empty() {
        return false;
    }
    match_segment(pat[0].as_bytes(), parts[0].as_bytes()) && match_parts(&pat[1..], &parts[1..])
}

fn match_segment(pat: &[u8], text: &[u8]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < text.len() {
        if pi < pat.len() && pat[pi] == b'*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < pat.len() && (pat[pi] == b'?' || pat[pi] == text[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'[' {
            if let Some((matched, next_pi)) = match_char_class(&pat[pi..], text[ti]) {
                if matched {
                    pi += next_pi;
                    ti += 1;
                    continue;
                }
            }
            if let Some(sp) = star_pi {
                star_ti += 1;
                ti = star_ti;
                pi = sp + 1;
            } else {
                return false;
            }
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

fn match_char_class(pat: &[u8], ch: u8) -> Option<(bool, usize)> {
    if pat.is_empty() || pat[0] != b'[' {
        return None;
    }
    let mut idx = 1;
    let negate = if idx < pat.len() && (pat[idx] == b'!' || pat[idx] == b'^') {
        idx += 1;
        true
    } else {
        false
    };
    let mut matched = false;
    let mut first = true;
    while idx < pat.len() && (first || pat[idx] != b']') {
        first = false;
        let lo = pat[idx];
        idx += 1;
        if idx + 1 < pat.len() && pat[idx] == b'-' && pat[idx + 1] != b']' {
            let hi = pat[idx + 1];
            idx += 2;
            if lo <= ch && ch <= hi {
                matched = true;
            }
        } else if lo == ch {
            matched = true;
        }
    }
    if idx >= pat.len() || pat[idx] != b']' {
        return None;
    }
    let result = if negate { !matched } else { matched };
    Some((result, idx + 1))
}

impl CleanPolicy {
    /// Returns the active required executable list (`code`, or v1 legacy `files`).
    pub fn effective_code(&self) -> &[PolicyFile] {
        if self.code.is_empty() && self.version == 1 {
            &self.files
        } else {
            &self.code
        }
    }

    /// Validate structural invariants before trusting a loaded or generated policy.
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.version, 1..=POLICY_VERSION) {
            return Err(asset_error(format!(
                "cleanpolicy: unsupported version {}, expected 1, 2, or {POLICY_VERSION}",
                self.version
            )));
        }
        match self.data.as_str() {
            DATA_MODE_HASH => {
                if self.version != POLICY_VERSION {
                    return Err(asset_error(format!(
                        "cleanpolicy: data={DATA_MODE_HASH:?} requires version {POLICY_VERSION}"
                    )));
                }
            }
            DATA_MODE_INDEX | "" => {}
            other => {
                return Err(asset_error(format!(
                    "cleanpolicy: invalid data mode {other:?}"
                )));
            }
        }
        if self.data.is_empty() && !self.data_files.is_empty() {
            return Err(asset_error("cleanpolicy: data_files without data mode"));
        }
        if !self.optional.is_empty() && self.version != POLICY_VERSION {
            return Err(asset_error(format!(
                "cleanpolicy: optional requires version {POLICY_VERSION}"
            )));
        }
        let mut seen = BTreeSet::new();
        for f in self.effective_code() {
            if !is_valid_rel_path(&f.path) {
                return Err(asset_error(format!(
                    "cleanpolicy: {:?} is not a slash path inside the install",
                    f.path
                )));
            }
            if !seen.insert(f.path.to_ascii_lowercase()) {
                return Err(asset_error(format!(
                    "cleanpolicy: {:?} is listed twice",
                    f.path
                )));
            }
            if !is_valid_sha256(&f.sha256) {
                return Err(asset_error(format!(
                    "cleanpolicy: invalid sha256 for {:?}",
                    f.path
                )));
            }
        }
        for f in &self.data_files {
            if !is_valid_rel_path(&f.path) {
                return Err(asset_error(format!(
                    "cleanpolicy: {:?} is not a slash path inside the install",
                    f.path
                )));
            }
            if !seen.insert(f.path.to_ascii_lowercase()) {
                return Err(asset_error(format!(
                    "cleanpolicy: {:?} is listed twice",
                    f.path
                )));
            }
            if (self.data == DATA_MODE_HASH || !f.sha256.is_empty()) && !is_valid_sha256(&f.sha256)
            {
                return Err(asset_error(format!(
                    "cleanpolicy: invalid sha256 for data file {:?}",
                    f.path
                )));
            }
        }
        // Optional paths may list multiple allowed copies (versions) and may overlap `code`.
        for f in &self.optional {
            if !is_valid_rel_path(&f.path) {
                return Err(asset_error(format!(
                    "cleanpolicy: {:?} is not a slash path inside the install",
                    f.path
                )));
            }
            if !is_valid_sha256(&f.sha256) {
                return Err(asset_error(format!(
                    "cleanpolicy: invalid sha256 for optional file {:?}",
                    f.path
                )));
            }
        }
        for pat in &self.allow_extra {
            if !validate_glob_pattern(pat) {
                return Err(asset_error(format!(
                    "cleanpolicy: invalid allow_extra pattern {pat:?}"
                )));
            }
        }
        Ok(())
    }

    /// Parse and validate a policy from JSON bytes.
    pub fn from_json_bytes(raw: &[u8]) -> Result<Self> {
        let policy: Self = serde_json::from_slice(raw)
            .map_err(|err| asset_error(format!("cleanpolicy: parse json: {err}")))?;
        policy.validate()?;
        Ok(policy)
    }

    /// Read and validate a policy JSON file from disk.
    pub fn read(path: &Path) -> Result<Self> {
        let raw = fs::read(path)?;
        Self::from_json_bytes(&raw).map_err(|err| asset_error(format!("{}: {err}", path.display())))
    }

    /// Generate a version-3 policy by scanning `root` read-only.
    pub fn generate(root: &Path, optional_paths: &[&str]) -> Result<Self> {
        let mut opt_set = BTreeSet::new();
        for rel in optional_paths {
            if !is_valid_rel_path(rel) {
                return Err(asset_error(format!(
                    "cleanpolicy: optional path {rel:?} is not a slash path inside the install"
                )));
            }
            opt_set.insert(rel.to_ascii_lowercase());
        }
        let (build, _key) = read_build_identity(root)?;
        let mut all_rels = Vec::new();
        walk_regular_files(root, &mut all_rels)?;

        let mut code = Vec::new();
        let mut optional = Vec::new();
        for rel in all_rels {
            if !is_executable(&rel) {
                continue;
            }
            let full = path_from_rel(root, &rel);
            let (size, sha256) = match hash_file_streaming(&full) {
                Ok(pair) => pair,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            };
            let entry = PolicyFile {
                path: rel.clone(),
                size,
                sha256,
            };
            if opt_set.contains(&rel.to_ascii_lowercase()) {
                optional.push(entry);
            } else {
                code.push(entry);
            }
        }

        let mut data_files = Vec::new();
        let data_dir = path_from_rel(root, DATA_DIR_REL);
        match fs::read_dir(&data_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    let file_type = entry.file_type()?;
                    if !file_type.is_file() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !is_data_file(&name) {
                        continue;
                    }
                    let rel = format!("{DATA_DIR_REL}/{name}");
                    let (size, sha256) = match hash_file_streaming(&entry.path()) {
                        Ok(pair) => pair,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                        Err(err) => return Err(err.into()),
                    };
                    data_files.push(PolicyDataFile {
                        path: rel,
                        size,
                        sha256,
                    });
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }

        code.sort_by(|a, b| a.path.cmp(&b.path));
        optional.sort_by(|a, b| a.path.cmp(&b.path));
        data_files.sort_by(|a, b| a.path.cmp(&b.path));

        let policy = Self {
            version: POLICY_VERSION,
            build,
            code,
            files: Vec::new(),
            data: DATA_MODE_HASH.to_owned(),
            data_files,
            optional,
            no_stray_executables: true,
            allow_extra: Vec::new(),
        };
        policy.validate()?;
        Ok(policy)
    }
}

impl CleanPolicyCache {
    /// Construct an empty cache at [`CACHE_VERSION`].
    pub fn empty() -> Self {
        Self {
            version: CACHE_VERSION,
            entries: BTreeMap::new(),
        }
    }

    /// Load a persisted cache from `path`.
    ///
    /// Missing files and unrecognized schema versions return an empty cache.
    pub fn load(path: &Path) -> Result<Self> {
        let raw = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Self::empty()),
            Err(err) => return Err(err.into()),
        };
        let mut cache: Self = serde_json::from_slice(&raw)
            .map_err(|err| asset_error(format!("cleanpolicy: cache {}: {err}", path.display())))?;
        if cache.version != 0 && cache.version != CACHE_VERSION {
            return Ok(Self::empty());
        }
        cache.version = CACHE_VERSION;
        Ok(cache)
    }

    /// Atomically persist the cache to `path` via a sibling temp file and rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        let snapshot = Self {
            version: CACHE_VERSION,
            entries: self.entries.clone(),
        };
        let bytes = serde_json::to_vec(&snapshot)
            .map_err(|err| asset_error(format!("cleanpolicy: serialize cache: {err}")))?;
        write_atomic_cache_file(path, &bytes)
    }

    pub fn get(&self, rel: &str) -> Option<&CacheEntry> {
        self.entries.get(rel)
    }

    pub fn insert(&mut self, rel: impl Into<String>, entry: CacheEntry) {
        self.version = CACHE_VERSION;
        self.entries.insert(rel.into(), entry);
    }

    pub fn remove(&mut self, rel: &str) -> Option<CacheEntry> {
        self.entries.remove(rel)
    }
}

/// Verify `root` read-only against `policy` without caching hashes.
pub fn verify_install(root: &Path, policy: &CleanPolicy) -> Result<CleanPolicyVerifyReport> {
    verify_install_cached(root, policy, None)
}

/// Verify `root` read-only against `policy`, using `cache` to skip re-reading
/// files whose size and modification time have not changed.
pub fn verify_install_cached(
    root: &Path,
    policy: &CleanPolicy,
    mut cache: Option<&mut CleanPolicyCache>,
) -> Result<CleanPolicyVerifyReport> {
    let mut report = CleanPolicyVerifyReport::default();
    if !policy.build.is_empty() {
        let actual = BuildInfo::read(install_root(root))
            .ok()
            .and_then(|info| info.get("Version").map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned());
        if actual != policy.build {
            report
                .diffs
                .push(format!("build {actual}, the policy plays {}", policy.build));
        }
    }

    let mut named = BTreeSet::new();
    for want in policy.effective_code() {
        named.insert(want.path.to_ascii_lowercase());
        match hash_file_cached(root, &want.path, cache.as_deref_mut(), &mut report)? {
            None => report.diffs.push(format!("missing: {}", want.path)),
            Some((size, _)) if size != want.size => report.diffs.push(format!(
                "changed: {} ({size} bytes, should be {})",
                want.path, want.size
            )),
            Some((_, sha)) if !sha.eq_ignore_ascii_case(&want.sha256) => {
                report.diffs.push(format!("changed: {}", want.path));
            }
            Some(_) => {}
        }
    }

    if policy.data == DATA_MODE_HASH || policy.data == DATA_MODE_INDEX {
        let by_hash = policy.data == DATA_MODE_HASH;
        let mut listed = BTreeSet::new();
        for want in &policy.data_files {
            listed.insert(want.path.to_ascii_lowercase());
            if by_hash {
                match hash_file_cached(root, &want.path, cache.as_deref_mut(), &mut report)? {
                    None => report.diffs.push(format!("missing: {}", want.path)),
                    Some((size, _)) if size != want.size => report.diffs.push(format!(
                        "changed: {} ({size} bytes, should be {})",
                        want.path, want.size
                    )),
                    Some((_, sha))
                        if !want.sha256.is_empty() && !sha.eq_ignore_ascii_case(&want.sha256) =>
                    {
                        report.diffs.push(format!("changed: {}", want.path));
                    }
                    Some(_) => {}
                }
            } else {
                let full = path_from_rel(root, &want.path);
                match fs::metadata(&full) {
                    Ok(meta) if meta.len() != want.size => report.diffs.push(format!(
                        "changed: {} ({} bytes, should be {})",
                        want.path,
                        meta.len(),
                        want.size
                    )),
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        report.diffs.push(format!("missing: {}", want.path));
                    }
                    Err(err) => return Err(err.into()),
                }
            }
        }

        let data_dir = path_from_rel(root, DATA_DIR_REL);
        match fs::read_dir(&data_dir) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if !entry.file_type()?.is_file() {
                        continue;
                    }
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let rel = format!("{DATA_DIR_REL}/{name}");
                    if is_data_file(&name) && !listed.contains(&rel.to_ascii_lowercase()) {
                        report
                            .diffs
                            .push(format!("not part of the game (extra data file): {rel}"));
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }

    let mut optional_by_key: BTreeMap<String, Vec<&PolicyFile>> = BTreeMap::new();
    let mut optional_rels = Vec::new();
    for entry in &policy.optional {
        let key = entry.path.to_ascii_lowercase();
        if named.contains(&key) {
            continue;
        }
        if !optional_by_key.contains_key(&key) {
            optional_rels.push(entry.path.as_str());
        }
        optional_by_key.entry(key).or_default().push(entry);
    }
    for rel in optional_rels {
        let Some((size, sha)) = hash_file_cached(root, rel, cache.as_deref_mut(), &mut report)?
        else {
            continue;
        };
        let key = rel.to_ascii_lowercase();
        let matched = optional_by_key.get(&key).is_some_and(|allowed| {
            allowed
                .iter()
                .any(|opt| opt.size == size && opt.sha256.eq_ignore_ascii_case(&sha))
        });
        if !matched {
            report.diffs.push(format!(
                "changed: {rel} (an optional file, but not the game's copy)"
            ));
        }
    }

    if policy.no_stray_executables {
        let mut files = Vec::new();
        walk_regular_files(root, &mut files)?;
        for rel in files {
            let key = rel.to_ascii_lowercase();
            if !is_executable(&rel)
                || named.contains(&key)
                || optional_by_key.contains_key(&key)
                || is_allowed(&policy.allow_extra, &rel)
            {
                continue;
            }
            report
                .diffs
                .push(format!("stray executable, not part of the game: {rel}"));
        }
    }

    report.diffs.sort();
    report.hashed_paths.sort();
    Ok(report)
}

fn hash_file_cached(
    root: &Path,
    rel: &str,
    mut cache: Option<&mut CleanPolicyCache>,
    report: &mut CleanPolicyVerifyReport,
) -> io::Result<Option<(u64, String)>> {
    let full = path_from_rel(root, rel);
    let meta = match fs::metadata(&full) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(c) = cache.as_deref_mut() {
                drop(c.remove(rel));
            }
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    let size = meta.len();
    let mtime_ns = file_mtime_ns(&meta);
    if let (Some(c), Some(mtime)) = (cache.as_deref(), mtime_ns) {
        if let Some(entry) = c.get(rel) {
            if entry.size == size && entry.mtime_ns == mtime && is_valid_sha256(&entry.sha256) {
                report.cache_hits += 1;
                return Ok(Some((entry.size, entry.sha256.clone())));
            }
        }
    }

    let (hashed_size, sha256) = match hash_file_streaming(&full) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if let Some(c) = cache.as_deref_mut() {
                drop(c.remove(rel));
            }
            return Ok(None);
        }
        Err(err) => return Err(err),
    };
    report.files_hashed += 1;
    report.hashed_paths.push(rel.to_owned());

    // Re-stat after hashing so concurrent writes do not poison the cache.
    if let (Some(c), Some(mtime)) = (cache.as_deref_mut(), mtime_ns) {
        if let Ok(after) = fs::metadata(&full) {
            if after.len() == hashed_size && file_mtime_ns(&after) == Some(mtime) {
                c.insert(
                    rel,
                    CacheEntry {
                        size: hashed_size,
                        mtime_ns: mtime,
                        sha256: sha256.clone(),
                    },
                );
            }
        }
    }

    Ok(Some((hashed_size, sha256)))
}

fn hash_file_streaming(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUFFER_SIZE];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    Ok((total, format!("{:x}", hasher.finalize())))
}

fn file_mtime_ns(meta: &fs::Metadata) -> Option<i128> {
    let modified = meta.modified().ok()?;
    Some(system_time_to_unix_ns(modified))
}

fn system_time_to_unix_ns(ts: SystemTime) -> i128 {
    match ts.duration_since(UNIX_EPOCH) {
        Ok(dur) => i128::from(dur.as_secs())
            .saturating_mul(1_000_000_000)
            .saturating_add(i128::from(dur.subsec_nanos())),
        Err(err) => {
            let dur = err.duration();
            -(i128::from(dur.as_secs())
                .saturating_mul(1_000_000_000)
                .saturating_add(i128::from(dur.subsec_nanos())))
        }
    }
}

fn path_from_rel(root: &Path, rel: &str) -> std::path::PathBuf {
    let mut full = root.to_path_buf();
    for seg in rel.split('/') {
        full.push(seg);
    }
    full
}

fn walk_regular_files(root: &Path, out: &mut Vec<String>) -> io::Result<()> {
    walk_dir(root, root, out)
}

fn walk_dir(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        if file_type.is_dir() {
            walk_dir(root, &path, out)?;
        } else if file_type.is_file() {
            let rel = path.strip_prefix(root).map_err(io::Error::other)?;
            let slash = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            out.push(slash);
        }
    }
    Ok(())
}

fn write_atomic_cache_file(target: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let Some(parent) = target.parent() else {
            return Err(asset_error(format!(
                "target path has no parent directory: {}",
                target.display()
            )));
        };
        fs::create_dir_all(parent)?;
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "cache".to_owned());
        let temp = parent.join(format!(
            ".{file_name}.tmp.{}.{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let write_result = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut file| {
                file.write_all(bytes)?;
                file.flush()
            });
        if let Err(err) = write_result {
            drop(fs::remove_file(&temp));
            return Err(err.into());
        }
        if let Err(err) = fs::rename(&temp, target) {
            drop(fs::remove_file(&temp));
            return Err(err.into());
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        crate::state::write_atomic_bytes(target, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
        let full = path_from_rel(root, rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, bytes).unwrap();
    }

    fn write_build_info(root: &Path, version: &str) {
        let content = format!(
            "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|Version!STRING:0\n\
             us|1|0123456789abcdef0123456789abcdef|{version}\n"
        );
        fs::write(root.join(".build.info"), content).unwrap();
    }

    fn sha256_of(bytes: &[u8]) -> String {
        policy_sha256(bytes)
    }

    #[test]
    fn unchanged_files_hit_cache_without_rereading_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let exe_bytes = b"MZ-app-binary";
        let data_bytes = b"casc-archive-payload";
        write_build_info(root, "1.74.0.0.104319");
        write_file(root, "_retail_/Overwatch.exe", exe_bytes);
        write_file(root, "data/casc/data/data.000", data_bytes);

        let policy = CleanPolicy::generate(root, &[]).unwrap();
        let mut cache = CleanPolicyCache::empty();

        let first = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert!(first.is_clean(), "{:?}", first.diffs);
        assert_eq!(first.cache_hits, 0);
        assert_eq!(first.files_hashed, 2);
        assert_eq!(
            first.hashed_paths,
            vec!["_retail_/Overwatch.exe", "data/casc/data/data.000"]
        );

        let second = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert!(second.is_clean(), "{:?}", second.diffs);
        assert_eq!(second.cache_hits, 2);
        assert_eq!(second.files_hashed, 0);
        assert!(second.hashed_paths.is_empty());

        // Poison the cached digest to prove cache hits skip reading disk bytes.
        let exe_entry = cache.entries.get_mut("_retail_/Overwatch.exe").unwrap();
        exe_entry.sha256 = "0".repeat(64);
        let third = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert_eq!(third.cache_hits, 2);
        assert_eq!(third.files_hashed, 0);
        assert!(
            third
                .diffs
                .contains(&"changed: _retail_/Overwatch.exe".to_owned()),
            "expected cached bogus hash to be returned without re-reading disk: {:?}",
            third.diffs
        );
    }

    #[test]
    fn changing_size_or_mtime_invalidates_cache_and_rehashes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_build_info(root, "1.74.0.0.104319");
        write_file(root, "_retail_/app.exe", b"original-exe");
        write_file(root, "data/casc/data/data.000", b"original-data");

        let policy = CleanPolicy::generate(root, &[]).unwrap();
        let mut cache = CleanPolicyCache::empty();

        let first = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert!(first.is_clean());
        assert_eq!(first.files_hashed, 2);

        // Size change invalidates entry and triggers re-hash + diff.
        write_file(root, "_retail_/app.exe", b"modified-exe-longer");
        let after_size = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert!(!after_size.is_clean());
        assert_eq!(after_size.cache_hits, 1);
        assert_eq!(after_size.files_hashed, 1);
        assert_eq!(after_size.hashed_paths, vec!["_retail_/app.exe"]);
        assert!(
            after_size
                .diffs
                .iter()
                .any(|d| d.starts_with("changed: _retail_/app.exe ("))
        );

        // Mtime change (simulated by shifting cached mtime_ns) invalidates entry even with same size.
        let data_entry = cache.entries.get_mut("data/casc/data/data.000").unwrap();
        data_entry.mtime_ns = data_entry.mtime_ns.saturating_sub(1_000_000_000);
        // Restore app.exe back to original content too.
        write_file(root, "_retail_/app.exe", b"original-exe");
        let after_mtime = verify_install_cached(root, &policy, Some(&mut cache)).unwrap();
        assert!(after_mtime.is_clean(), "{:?}", after_mtime.diffs);
        assert_eq!(after_mtime.cache_hits, 0);
        assert_eq!(after_mtime.files_hashed, 2);
        assert_eq!(
            after_mtime.hashed_paths,
            vec!["_retail_/app.exe", "data/casc/data/data.000"]
        );
    }

    #[test]
    fn stray_executables_fail_unless_matched_by_allow_extra() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_build_info(root, "1.74.0.0.104319");
        write_file(root, "_retail_/app.exe", b"clean-app");
        write_file(root, "data/casc/data/data.000", b"clean-data");

        let mut policy = CleanPolicy::generate(root, &[]).unwrap();
        write_file(root, "_retail_/inject.dll", b"stray-dll");
        write_file(root, "tools/debug/helper.exe", b"stray-exe");

        let report = verify_install(root, &policy).unwrap();
        assert!(!report.is_clean());
        assert_eq!(
            report.diffs,
            vec![
                "stray executable, not part of the game: _retail_/inject.dll",
                "stray executable, not part of the game: tools/debug/helper.exe",
            ]
        );
        assert!(report.clone().into_result().is_err());

        policy.allow_extra = vec![
            "tools/**/*.exe".to_owned(),
            "_retail_/INJECT.DLL".to_owned(),
        ];
        policy.validate().unwrap();
        let allowed_report = verify_install(root, &policy).unwrap();
        assert!(allowed_report.is_clean(), "{:?}", allowed_report.diffs);
        assert!(allowed_report.into_result().is_ok());
    }

    #[test]
    fn cache_persists_atomically_via_temp_and_rename() {
        let dir = tempfile::tempdir().unwrap();
        let cache_path = dir.path().join("nested").join("clean_policy_cache.json");

        let mut cache = CleanPolicyCache::empty();
        cache.insert(
            "_retail_/app.exe",
            CacheEntry {
                size: 12,
                mtime_ns: 1_700_000_000_000_000_000,
                sha256: sha256_of(b"original-exe"),
            },
        );
        cache.save(&cache_path).unwrap();
        assert!(cache_path.is_file());

        // No leftover sibling temp files after atomic rename.
        let names: Vec<String> = fs::read_dir(cache_path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["clean_policy_cache.json"]);

        let loaded = CleanPolicyCache::load(&cache_path).unwrap();
        assert_eq!(loaded, cache);

        // Overwrite atomically with updated contents.
        cache.insert(
            "data/casc/data/data.000",
            CacheEntry {
                size: 4,
                mtime_ns: 1_700_000_001_000_000_000,
                sha256: sha256_of(b"data"),
            },
        );
        cache.save(&cache_path).unwrap();
        let reloaded = CleanPolicyCache::load(&cache_path).unwrap();
        assert_eq!(reloaded, cache);

        // Unknown schema version resets cleanly to an empty cache.
        fs::write(
            &cache_path,
            r#"{"version":999,"entries":{"a":{"size":1,"mtime_ns":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"}}}"#,
        )
        .unwrap();
        assert_eq!(
            CleanPolicyCache::load(&cache_path).unwrap(),
            CleanPolicyCache::empty()
        );

        // Missing file loads as an empty cache.
        assert_eq!(
            CleanPolicyCache::load(&dir.path().join("absent.json")).unwrap(),
            CleanPolicyCache::empty()
        );
    }

    #[test]
    fn optional_files_and_extra_data_files_are_checked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write_build_info(root, "1.74.0.0.104319");
        write_file(root, "_retail_/app.exe", b"clean-app");
        write_file(root, "helper.exe", b"good-helper");
        write_file(root, "data/casc/data/data.000", b"clean-data");

        let policy = CleanPolicy::generate(root, &["helper.exe"]).unwrap();
        assert_eq!(policy.optional.len(), 1);
        assert!(verify_install(root, &policy).unwrap().is_clean());

        // Absent optional file is permitted.
        fs::remove_file(root.join("helper.exe")).unwrap();
        assert!(verify_install(root, &policy).unwrap().is_clean());

        // Tampered optional file fails.
        write_file(root, "helper.exe", b"bad-helper");
        let bad_opt = verify_install(root, &policy).unwrap();
        assert!(bad_opt.diffs.contains(
            &"changed: helper.exe (an optional file, but not the game's copy)".to_owned()
        ));

        // Extra CASC archive fails.
        write_file(root, "helper.exe", b"good-helper");
        write_file(root, "data/casc/data/data.001", b"extra");
        let extra = verify_install(root, &policy).unwrap();
        assert!(extra.diffs.contains(
            &"not part of the game (extra data file): data/casc/data/data.001".to_owned()
        ));
    }

    #[test]
    fn validate_rejects_bad_paths_hashes_and_globs() {
        let valid_hash = sha256_of(b"ok");
        let mut policy = CleanPolicy {
            version: POLICY_VERSION,
            build: "1.74.0.0.104319".to_owned(),
            code: vec![PolicyFile {
                path: "_retail_/app.exe".to_owned(),
                size: 2,
                sha256: valid_hash.clone(),
            }],
            files: Vec::new(),
            data: DATA_MODE_HASH.to_owned(),
            data_files: Vec::new(),
            optional: Vec::new(),
            no_stray_executables: true,
            allow_extra: Vec::new(),
        };
        policy.validate().unwrap();

        policy.code[0].path = "../escape.exe".to_owned();
        assert!(policy.validate().is_err());

        policy.code[0].path = "_retail_\\app.exe".to_owned();
        assert!(policy.validate().is_err());

        policy.code[0].path = "_retail_/app.exe".to_owned();
        policy.code[0].sha256 = valid_hash.to_ascii_uppercase();
        assert!(policy.validate().is_err());

        policy.code[0].sha256 = valid_hash;
        policy.allow_extra = vec!["unclosed[abc".to_owned()];
        assert!(policy.validate().is_err());

        policy.allow_extra = vec![String::new()];
        assert!(policy.validate().is_err());

        policy.allow_extra = Vec::new();
        policy.version = 99;
        assert!(policy.validate().is_err());
    }

    #[test]
    fn glob_matching_handles_double_star_and_case_folding() {
        assert!(is_allowed(&["tools/**/*.exe".to_owned()], "tools/a.exe"));
        assert!(is_allowed(
            &["TOOLS/**/*.EXE".to_owned()],
            "tools/sub/deep/a.exe"
        ));
        assert!(is_allowed(
            &["**/*.dll".to_owned()],
            "_retail_/d3dcompiler_47.dll"
        ));
        assert!(is_allowed(
            &["_retail_/mod_?.dll".to_owned()],
            "_retail_/mod_1.dll"
        ));
        assert!(!is_allowed(
            &["_retail_/mod_?.dll".to_owned()],
            "_retail_/mod_12.dll"
        ));
        assert!(is_allowed(
            &["_retail_/mod_[0-9].dll".to_owned()],
            "_retail_/mod_7.dll"
        ));
        assert!(!is_allowed(
            &["_retail_/mod_[0-9].dll".to_owned()],
            "_retail_/mod_x.dll"
        ));
    }
}
