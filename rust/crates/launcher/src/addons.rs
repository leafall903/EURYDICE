//! Companion add-on manifest validator and process supervisor.
//!
//! Adapted from OpenWatch `internal/addons` (`addons.go`, `manifest.go`,
//! `process.go`; OpenWatch Snapshot License 1.0, commit `45b5c2ce`).
//! Per CMP-X01 (`KEEP`), ORPHEUS keeps its sandboxed `orpheus-lua-mod` runtime
//! as the primary in-room gameplay scripting engine. Companion add-ons are
//! optional out-of-process tools that talk to the server strictly over its
//! loopback `--admin` endpoint and never modify the game installation.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, SocketAddr},
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    time::Duration,
};

/// File name of an add-on manifest inside its directory.
pub const MANIFEST_FILE: &str = "addon.json";

/// Hard byte cap for `addon.json` and `addons.json`.
pub const MAX_CONFIG_BYTES: u64 = 64 * 1024;

/// Maximum length of an add-on identifier.
pub const MAX_ADDON_NAME_LEN: usize = 32;

/// Default timeout for a data hook when omitted in `addon.json`.
pub const DEFAULT_HOOK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Maximum allowed timeout for a data hook.
pub const MAX_HOOK_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

/// CLI flag passed to companion add-ons carrying the server's loopback admin endpoint.
pub const ADMIN_FLAG: &str = "--admin";

const DEFAULT_ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "LANG",
    "LC_ALL",
    "PATH",
    "PATHEXT",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "TZ",
    "USERPROFILE",
    "WINDIR",
];

/// Classification of add-on validation or supervisor errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddonErrorKind {
    InvalidName,
    NotRegularFile,
    TooLarge,
    InvalidManifest,
    PathEscape,
    InvalidAdminEndpoint,
    Io,
    Spawn,
}

/// Error returned by add-on manifest validation and supervision routines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonError {
    pub kind: AddonErrorKind,
    pub message: String,
}

impl AddonError {
    fn new(kind: AddonErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for AddonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for AddonError {}

impl From<io::Error> for AddonError {
    fn from(err: io::Error) -> Self {
        Self::new(AddonErrorKind::Io, err.to_string())
    }
}

/// Optional one-shot hook command declared in `addon.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonHook {
    pub command: String,
    pub args: Vec<String>,
    pub timeout: Option<Duration>,
}

/// Validated companion add-on manifest (`addon.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonManifest {
    pub name: String,
    pub description: String,
    pub command: String,
    pub args: Vec<String>,
    /// Defaults to `true`; when `false`, `--admin <endpoint>` is omitted.
    pub admin: bool,
    pub data: Option<AddonHook>,
    pub icon: Option<String>,
}

/// Supervisor configuration for running companion add-on processes.
#[derive(Clone, Debug)]
pub struct SupervisorConfig {
    pub addons_dir: PathBuf,
    pub admin_endpoint: String,
    pub template_values: BTreeMap<String, String>,
    pub env_allowlist: Vec<String>,
}

impl SupervisorConfig {
    /// Construct a supervisor configuration with the minimal default environment allowlist.
    pub fn new(addons_dir: PathBuf, admin_endpoint: impl Into<String>) -> Self {
        Self {
            addons_dir,
            admin_endpoint: admin_endpoint.into(),
            template_values: BTreeMap::new(),
            env_allowlist: DEFAULT_ENV_ALLOWLIST
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }
}

/// Validate an add-on name against `^[a-z0-9][a-z0-9_-]{0,31}$`.
pub fn validate_addon_name(name: &str) -> Result<(), AddonError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_ADDON_NAME_LEN {
        return Err(AddonError::new(
            AddonErrorKind::InvalidName,
            format!(
                "{name:?} is not a valid add-on name: expected 1..={MAX_ADDON_NAME_LEN} chars matching ^[a-z0-9][a-z0-9_-]{{0,31}}$"
            ),
        ));
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Err(AddonError::new(
            AddonErrorKind::InvalidName,
            format!("{name:?} must start with a lowercase ASCII letter or digit"),
        ));
    }
    for &b in &bytes[1..] {
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
            return Err(AddonError::new(
                AddonErrorKind::InvalidName,
                format!("{name:?} contains invalid character {:?}", b as char),
            ));
        }
    }
    Ok(())
}

/// Read a regular file capped at `limit` bytes, rejecting symlinks, directories, and oversized files.
pub fn read_limited_regular_file(path: &Path, limit: u64) -> Result<Vec<u8>, AddonError> {
    let link_meta = fs::symlink_metadata(path)?;
    if link_meta.file_type().is_symlink() || !link_meta.file_type().is_file() {
        return Err(AddonError::new(
            AddonErrorKind::NotRegularFile,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if link_meta.len() > limit {
        return Err(AddonError::new(
            AddonErrorKind::TooLarge,
            format!(
                "{} has {} bytes, exceeding limit of {} bytes",
                path.display(),
                link_meta.len(),
                limit
            ),
        ));
    }

    let file = File::open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(AddonError::new(
            AddonErrorKind::NotRegularFile,
            format!("{} is not a regular file", path.display()),
        ));
    }
    if meta.len() > limit {
        return Err(AddonError::new(
            AddonErrorKind::TooLarge,
            format!(
                "{} has {} bytes, exceeding limit of {} bytes",
                path.display(),
                meta.len(),
                limit
            ),
        ));
    }

    let mut raw = Vec::new();
    // Read at most limit + 1 bytes so a file growing between stat() and read() is still caught.
    file.take(limit.saturating_add(1)).read_to_end(&mut raw)?;
    if raw.len() as u64 > limit {
        return Err(AddonError::new(
            AddonErrorKind::TooLarge,
            format!(
                "{} exceeded limit of {} bytes while reading",
                path.display(),
                limit
            ),
        ));
    }
    Ok(raw)
}

/// Validate that an `--admin` endpoint refers strictly to loopback without control characters.
pub fn validate_loopback_endpoint(endpoint: &str) -> Result<(), AddonError> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() || trimmed != endpoint {
        return Err(AddonError::new(
            AddonErrorKind::InvalidAdminEndpoint,
            "admin endpoint must be non-empty without surrounding whitespace",
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(AddonError::new(
            AddonErrorKind::InvalidAdminEndpoint,
            "admin endpoint must not contain whitespace or control characters",
        ));
    }
    if trimmed.starts_with('-') {
        return Err(AddonError::new(
            AddonErrorKind::InvalidAdminEndpoint,
            "admin endpoint must not start with '-'",
        ));
    }

    let authority = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(trimmed);
    let host_port = authority.split('/').next().unwrap_or(authority);

    if let Ok(sock) = host_port.parse::<SocketAddr>() {
        if sock.ip().is_loopback() && sock.port() != 0 {
            return Ok(());
        }
        return Err(AddonError::new(
            AddonErrorKind::InvalidAdminEndpoint,
            format!("admin endpoint {endpoint:?} is not a non-zero loopback socket address"),
        ));
    }

    if let Some((host, port_str)) = host_port.rsplit_once(':') {
        let port = port_str.parse::<u16>().map_err(|_| {
            AddonError::new(
                AddonErrorKind::InvalidAdminEndpoint,
                format!("admin endpoint {endpoint:?} has an invalid port"),
            )
        })?;
        if port == 0 {
            return Err(AddonError::new(
                AddonErrorKind::InvalidAdminEndpoint,
                "admin endpoint port must be non-zero",
            ));
        }
        if host.eq_ignore_ascii_case("localhost") {
            return Ok(());
        }
        if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
            if ip.is_loopback() {
                return Ok(());
            }
        }
    }

    Err(AddonError::new(
        AddonErrorKind::InvalidAdminEndpoint,
        format!("admin endpoint {endpoint:?} must target loopback (127.0.0.1, ::1, or localhost)"),
    ))
}

fn validate_local_relative_command(command: &str) -> Result<(), AddonError> {
    if command.is_empty() || command.contains('\0') {
        return Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            "command must be non-empty and must not contain NUL bytes",
        ));
    }
    let path = Path::new(command);
    if path.is_absolute() {
        return Err(AddonError::new(
            AddonErrorKind::PathEscape,
            format!("command {command:?} must be relative to the add-on folder"),
        ));
    }
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => {
                return Err(AddonError::new(
                    AddonErrorKind::PathEscape,
                    format!("command {command:?} escapes the add-on folder"),
                ));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

fn parse_go_duration(raw: &str) -> Result<Duration, AddonError> {
    if raw.is_empty() {
        return Ok(DEFAULT_HOOK_TIMEOUT);
    }
    let bytes = raw.as_bytes();
    let mut idx = 0usize;
    let mut total_ms: u128 = 0;
    while idx < bytes.len() {
        let num_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx == num_start || idx == bytes.len() {
            return Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!("timeout {raw:?} is not a valid duration (e.g. 90s or 15m)"),
            ));
        }
        let value: u128 = raw[num_start..idx].parse().map_err(|_| {
            AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!("timeout {raw:?} overflowed"),
            )
        })?;
        let unit_start = idx;
        while idx < bytes.len() && !bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        let mult_ms: u128 = match &raw[unit_start..idx] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            unit => {
                return Err(AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("timeout {raw:?} has unsupported unit {unit:?}"),
                ));
            }
        };
        total_ms = total_ms
            .checked_add(value.checked_mul(mult_ms).ok_or_else(|| {
                AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("timeout {raw:?} overflowed"),
                )
            })?)
            .ok_or_else(|| {
                AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("timeout {raw:?} overflowed"),
                )
            })?;
    }
    let duration = Duration::from_millis(u64::try_from(total_ms).map_err(|_| {
        AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("timeout {raw:?} overflowed"),
        )
    })?);
    if duration.is_zero() || duration > MAX_HOOK_TIMEOUT {
        return Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("timeout {raw:?} must be > 0 and <= {MAX_HOOK_TIMEOUT:?}"),
        ));
    }
    Ok(duration)
}

/// Strictly parse and validate `addon.json` bytes against `expected_name`.
///
/// Rejects payloads over `MAX_CONFIG_BYTES`, unknown fields, duplicate keys,
/// trailing non-whitespace bytes, path-escaping commands, and invalid durations.
pub fn parse_manifest(raw: &[u8], expected_name: &str) -> Result<AddonManifest, AddonError> {
    validate_addon_name(expected_name)?;
    if raw.len() as u64 > MAX_CONFIG_BYTES {
        return Err(AddonError::new(
            AddonErrorKind::TooLarge,
            format!(
                "{MANIFEST_FILE} has {} bytes, exceeding limit of {MAX_CONFIG_BYTES} bytes",
                raw.len()
            ),
        ));
    }
    let text = std::str::from_utf8(raw).map_err(|err| {
        AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("{MANIFEST_FILE} is not valid UTF-8: {err}"),
        )
    })?;
    let mut parser = JsonParser::new(text);
    let obj = parser.parse_object()?;
    parser.skip_ws();
    if !parser.is_eof() {
        return Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("trailing content after JSON object in {MANIFEST_FILE}"),
        ));
    }

    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    let mut command: Option<String> = None;
    let mut args: Vec<String> = Vec::new();
    let mut admin = true;
    let mut data: Option<AddonHook> = None;
    let mut icon: Option<String> = None;

    for (key, value) in obj {
        match key.as_str() {
            "name" => name = Some(expect_string(value, "name")?),
            "description" => description = Some(expect_string(value, "description")?),
            "command" => command = Some(expect_string(value, "command")?),
            "args" => args = expect_string_array(value, "args")?,
            "admin" => admin = expect_bool(value, "admin")?,
            "icon" => icon = Some(expect_string(value, "icon")?),
            "data" => data = Some(parse_hook_object(value, "data")?),
            other => {
                return Err(AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("unknown field {other:?} in {MANIFEST_FILE}"),
                ));
            }
        }
    }

    let name = name.ok_or_else(|| {
        AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("missing required field \"name\" in {MANIFEST_FILE}"),
        )
    })?;
    if name != expected_name {
        return Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("manifest name {name:?} does not match folder name {expected_name:?}"),
        ));
    }
    let command = command.ok_or_else(|| {
        AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("missing required field \"command\" in {MANIFEST_FILE}"),
        )
    })?;
    validate_local_relative_command(&command)?;
    for arg in &args {
        if arg.contains('\0') {
            return Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                "argument must not contain NUL bytes",
            ));
        }
    }

    Ok(AddonManifest {
        name,
        description: description.unwrap_or_default(),
        command,
        args,
        admin,
        data,
        icon,
    })
}

fn parse_hook_object(value: JsonValue, field: &str) -> Result<AddonHook, AddonError> {
    let JsonValue::Object(entries) = value else {
        return Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("field {field:?} must be an object"),
        ));
    };
    let mut command: Option<String> = None;
    let mut args = Vec::new();
    let mut timeout: Option<Duration> = None;
    for (key, val) in entries {
        match key.as_str() {
            "command" => command = Some(expect_string(val, "data.command")?),
            "args" => args = expect_string_array(val, "data.args")?,
            "timeout" => {
                let text = expect_string(val, "data.timeout")?;
                timeout = Some(parse_go_duration(&text)?);
            }
            other => {
                return Err(AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("unknown field {other:?} in {field}"),
                ));
            }
        }
    }
    let command = command.ok_or_else(|| {
        AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("missing required field \"command\" in {field}"),
        )
    })?;
    validate_local_relative_command(&command)?;
    Ok(AddonHook {
        command,
        args,
        timeout,
    })
}

/// Load and validate `<addons_dir>/<name>/addon.json` and resolve its executable path.
pub fn load_manifest(
    addons_dir: &Path,
    name: &str,
) -> Result<(PathBuf, AddonManifest), AddonError> {
    validate_addon_name(name)?;
    let root = fs::canonicalize(addons_dir)?;
    let addon_dir = fs::canonicalize(addons_dir.join(name))?;
    if addon_dir == root || !addon_dir.starts_with(&root) {
        return Err(AddonError::new(
            AddonErrorKind::PathEscape,
            format!(
                "add-on folder for {name:?} escapes {}",
                addons_dir.display()
            ),
        ));
    }
    let raw = read_limited_regular_file(&addon_dir.join(MANIFEST_FILE), MAX_CONFIG_BYTES)?;
    let manifest = parse_manifest(&raw, name)?;
    let exe_candidate = addon_dir.join(&manifest.command);
    let exe_meta = fs::symlink_metadata(&exe_candidate)?;
    if exe_meta.file_type().is_symlink() || !exe_meta.file_type().is_file() {
        return Err(AddonError::new(
            AddonErrorKind::NotRegularFile,
            format!(
                "add-on command {} is not a regular file",
                exe_candidate.display()
            ),
        ));
    }
    let exe = fs::canonicalize(&exe_candidate)?;
    if !exe.starts_with(&addon_dir) {
        return Err(AddonError::new(
            AddonErrorKind::PathEscape,
            format!(
                "add-on command {:?} escapes add-on directory",
                manifest.command
            ),
        ));
    }
    Ok((exe, manifest))
}

/// Replace `{word}` placeholders in arguments once; unknown or empty keys fail.
pub fn expand_arg_templates(
    args: &[String],
    values: &BTreeMap<String, String>,
) -> Result<Vec<String>, AddonError> {
    let mut expanded = Vec::with_capacity(args.len());
    for arg in args {
        let mut out = String::with_capacity(arg.len());
        let mut rest = arg.as_str();
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('}') else {
                out.push('{');
                rest = after_open;
                continue;
            };
            let key = &after_open[..close];
            if is_template_word(key) {
                let value = values.get(key).filter(|v| !v.is_empty()).ok_or_else(|| {
                    AddonError::new(
                        AddonErrorKind::InvalidManifest,
                        format!("argument {arg:?} references unknown placeholder {{{key}}}"),
                    )
                })?;
                out.push_str(value);
                rest = &after_open[close + 1..];
            } else {
                out.push('{');
                rest = after_open;
            }
        }
        out.push_str(rest);
        expanded.push(out);
    }
    Ok(expanded)
}

fn is_template_word(word: &str) -> bool {
    let bytes = word.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

/// Build the argv passed to a companion add-on process, appending `--admin <endpoint>`
/// when `manifest.admin` is enabled.
pub fn build_command_args(
    manifest: &AddonManifest,
    admin_endpoint: &str,
    values: &BTreeMap<String, String>,
) -> Result<Vec<String>, AddonError> {
    validate_loopback_endpoint(admin_endpoint)?;
    let mut args = expand_arg_templates(&manifest.args, values)?;
    if manifest.admin {
        args.push(ADMIN_FLAG.to_owned());
        args.push(admin_endpoint.to_owned());
    }
    Ok(args)
}

/// Supervises optional out-of-process companion add-ons and terminates them on shutdown or drop.
pub struct AddonSupervisor {
    config: SupervisorConfig,
    children: BTreeMap<String, Child>,
}

impl AddonSupervisor {
    /// Create a supervisor after verifying its `--admin` endpoint is strictly loopback.
    pub fn new(config: SupervisorConfig) -> Result<Self, AddonError> {
        validate_loopback_endpoint(&config.admin_endpoint)?;
        Ok(Self {
            config,
            children: BTreeMap::new(),
        })
    }

    pub fn config(&self) -> &SupervisorConfig {
        &self.config
    }

    /// Build a sanitized `std::process::Command` for the named add-on without spawning it.
    pub fn build_command(&self, name: &str) -> Result<Command, AddonError> {
        let (exe, manifest) = load_manifest(&self.config.addons_dir, name)?;
        let args = build_command_args(
            &manifest,
            &self.config.admin_endpoint,
            &self.config.template_values,
        )?;
        let mut cmd = Command::new(&exe);
        if let Some(parent) = exe.parent() {
            cmd.current_dir(parent);
        }
        cmd.env_clear();
        for (k, v) in std::env::vars_os() {
            if let Some(key) = k.to_str() {
                if self
                    .config
                    .env_allowlist
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(key))
                {
                    cmd.env(&k, v);
                }
            }
        }
        cmd.args(args);
        cmd.stdin(Stdio::null());
        Ok(cmd)
    }

    /// Load, validate, and spawn a companion add-on process.
    pub fn spawn(&mut self, name: &str) -> Result<(), AddonError> {
        if self.is_running(name) {
            return Err(AddonError::new(
                AddonErrorKind::Spawn,
                format!("add-on {name:?} is already running"),
            ));
        }
        let mut cmd = self.build_command(name)?;
        let child = cmd.spawn().map_err(|err| {
            AddonError::new(
                AddonErrorKind::Spawn,
                format!("failed to spawn add-on {name:?}: {err}"),
            )
        })?;
        self.children.insert(name.to_owned(), child);
        Ok(())
    }

    /// Check whether a supervised add-on is still running, reaping it if it already exited.
    pub fn is_running(&mut self, name: &str) -> bool {
        let Some(child) = self.children.get_mut(name) else {
            return false;
        };
        match child.try_wait() {
            Ok(None) => true,
            Ok(Some(_)) => {
                self.children.remove(name);
                false
            }
            Err(err) => {
                orpheus_core::log_warn!("addons", "failed to poll add-on {name}: {err}");
                false
            }
        }
    }

    /// Return the names of all currently tracked add-on children.
    pub fn tracked_names(&self) -> Vec<String> {
        self.children.keys().cloned().collect()
    }

    /// Terminate and wait for a single supervised add-on.
    pub fn stop(&mut self, name: &str) -> Result<Option<ExitStatus>, AddonError> {
        let Some(mut child) = self.children.remove(name) else {
            return Ok(None);
        };
        Ok(Some(terminate_child(name, &mut child)?))
    }

    /// Terminate and wait for every running companion add-on cleanly.
    pub fn shutdown(&mut self) {
        let children = std::mem::take(&mut self.children);
        for (name, mut child) in children {
            if let Err(err) = terminate_child(&name, &mut child) {
                orpheus_core::log_warn!("addons", "failed to terminate add-on {name}: {err}");
            }
        }
    }
}

impl Drop for AddonSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn terminate_child(name: &str, child: &mut Child) -> Result<ExitStatus, AddonError> {
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    if let Err(err) = child.kill() {
        // The child may have exited between try_wait() and kill(); still reap via wait().
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        return Err(AddonError::new(
            AddonErrorKind::Io,
            format!("failed to kill add-on {name}: {err}"),
        ));
    }
    child.wait().map_err(AddonError::from)
}

#[derive(Debug)]
enum JsonValue {
    Object(Vec<(String, JsonValue)>),
    Array(Vec<JsonValue>),
    String(String),
    Bool(bool),
    Null,
}

fn expect_string(value: JsonValue, field: &str) -> Result<String, AddonError> {
    match value {
        JsonValue::String(s) => Ok(s),
        _ => Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("field {field:?} must be a string"),
        )),
    }
}

fn expect_bool(value: JsonValue, field: &str) -> Result<bool, AddonError> {
    match value {
        JsonValue::Bool(b) => Ok(b),
        _ => Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("field {field:?} must be a boolean"),
        )),
    }
}

fn expect_string_array(value: JsonValue, field: &str) -> Result<Vec<String>, AddonError> {
    match value {
        JsonValue::Array(items) => items
            .into_iter()
            .map(|item| expect_string(item, field))
            .collect(),
        _ => Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            format!("field {field:?} must be an array of strings"),
        )),
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn parse_object(&mut self) -> Result<Vec<(String, JsonValue)>, AddonError> {
        self.skip_ws();
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut entries = Vec::new();
        let mut seen = BTreeSet::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(entries);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if !seen.insert(key.clone()) {
                return Err(AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    format!("duplicate field {key:?} in {MANIFEST_FILE}"),
                ));
            }
            self.skip_ws();
            self.expect_byte(b':')?;
            self.skip_ws();
            let value = self.parse_value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(entries);
                }
                _ => {
                    return Err(AddonError::new(
                        AddonErrorKind::InvalidManifest,
                        "expected ',' or '}' in JSON object",
                    ));
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<Vec<JsonValue>, AddonError> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(items);
        }
        loop {
            self.skip_ws();
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(items);
                }
                _ => {
                    return Err(AddonError::new(
                        AddonErrorKind::InvalidManifest,
                        "expected ',' or ']' in JSON array",
                    ));
                }
            }
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue, AddonError> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object().map(JsonValue::Object),
            Some(b'[') => self.parse_array().map(JsonValue::Array),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.expect_literal(b"true").map(|()| JsonValue::Bool(true)),
            Some(b'f') => self
                .expect_literal(b"false")
                .map(|()| JsonValue::Bool(false)),
            Some(b'n') => self.expect_literal(b"null").map(|()| JsonValue::Null),
            _ => Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!("unexpected JSON token at byte {}", self.pos),
            )),
        }
    }

    fn parse_string(&mut self) -> Result<String, AddonError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(esc) = self.peek() else {
                        return Err(AddonError::new(
                            AddonErrorKind::InvalidManifest,
                            "unterminated escape sequence in JSON string",
                        ));
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let ch = self.parse_unicode_escape()?;
                            out.push(ch);
                        }
                        _ => {
                            return Err(AddonError::new(
                                AddonErrorKind::InvalidManifest,
                                format!("invalid escape sequence \\{} in JSON string", esc as char),
                            ));
                        }
                    }
                }
                0x00..=0x1f => {
                    return Err(AddonError::new(
                        AddonErrorKind::InvalidManifest,
                        "unescaped control character in JSON string",
                    ));
                }
                _ => {
                    let start = self.pos - 1;
                    let slice = &self.bytes[start..];
                    let text = std::str::from_utf8(slice).unwrap_or("");
                    let ch = if let Some(c) = text.chars().next() {
                        c
                    } else {
                        let full = std::str::from_utf8(self.bytes).map_err(|err| {
                            AddonError::new(AddonErrorKind::InvalidManifest, err.to_string())
                        })?;
                        full[start..].chars().next().ok_or_else(|| {
                            AddonError::new(
                                AddonErrorKind::InvalidManifest,
                                "unterminated JSON string",
                            )
                        })?
                    };
                    out.push(ch);
                    self.pos = start + ch.len_utf8();
                }
            }
        }
        Err(AddonError::new(
            AddonErrorKind::InvalidManifest,
            "unterminated JSON string",
        ))
    }

    fn parse_unicode_escape(&mut self) -> Result<char, AddonError> {
        let code = self.parse_hex4()?;
        if (0xd800..=0xdbff).contains(&code) {
            self.expect_byte(b'\\')?;
            self.expect_byte(b'u')?;
            let low = self.parse_hex4()?;
            if !(0xdc00..=0xdfff).contains(&low) {
                return Err(AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    "invalid UTF-16 surrogate pair in JSON string",
                ));
            }
            let combined = 0x10000 + ((u32::from(code) - 0xd800) << 10) + (u32::from(low) - 0xdc00);
            char::from_u32(combined).ok_or_else(|| {
                AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    "invalid Unicode scalar value in JSON string",
                )
            })
        } else {
            char::from_u32(u32::from(code)).ok_or_else(|| {
                AddonError::new(
                    AddonErrorKind::InvalidManifest,
                    "invalid Unicode scalar value in JSON string",
                )
            })
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, AddonError> {
        let end = self.pos.saturating_add(4);
        if end > self.bytes.len() {
            return Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                "truncated \\uXXXX escape in JSON string",
            ));
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..end]).map_err(|_| {
            AddonError::new(
                AddonErrorKind::InvalidManifest,
                "invalid \\uXXXX escape in JSON string",
            )
        })?;
        self.pos = end;
        u16::from_str_radix(hex, 16).map_err(|_| {
            AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!("invalid hex escape \\u{hex}"),
            )
        })
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), AddonError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!(
                    "expected {:?} at byte {} in {MANIFEST_FILE}",
                    expected as char, self.pos
                ),
            )),
        }
    }

    fn expect_literal(&mut self, expected: &[u8]) -> Result<(), AddonError> {
        let end = self.pos.saturating_add(expected.len());
        if self.bytes.get(self.pos..end) == Some(expected) {
            self.pos = end;
            Ok(())
        } else {
            Err(AddonError::new(
                AddonErrorKind::InvalidManifest,
                format!("invalid JSON literal at byte {}", self.pos),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_addon_name_rules() {
        for valid in [
            "a",
            "0",
            "my-addon_1",
            "a0123456789012345678901234567890", // 32 chars
        ] {
            assert!(
                validate_addon_name(valid).is_ok(),
                "expected valid: {valid}"
            );
        }
        for invalid in [
            "",
            "-leading-dash",
            "_leading_underscore",
            "UpperCase",
            "has space",
            "../escape",
            "a/b",
            "a01234567890123456789012345678901", // 33 chars
        ] {
            assert_eq!(
                validate_addon_name(invalid).unwrap_err().kind,
                AddonErrorKind::InvalidName,
                "expected invalid: {invalid:?}"
            );
        }
    }

    #[test]
    fn read_limited_enforces_cap_and_regular_file_check() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("addon.json");
        fs::write(&file, vec![b'x'; MAX_CONFIG_BYTES as usize]).unwrap();
        assert_eq!(
            read_limited_regular_file(&file, MAX_CONFIG_BYTES)
                .unwrap()
                .len() as u64,
            MAX_CONFIG_BYTES
        );

        let too_big = dir.path().join("big.json");
        fs::write(&too_big, vec![b'x'; MAX_CONFIG_BYTES as usize + 1]).unwrap();
        assert_eq!(
            read_limited_regular_file(&too_big, MAX_CONFIG_BYTES)
                .unwrap_err()
                .kind,
            AddonErrorKind::TooLarge
        );

        assert_eq!(
            read_limited_regular_file(dir.path(), MAX_CONFIG_BYTES)
                .unwrap_err()
                .kind,
            AddonErrorKind::NotRegularFile
        );
    }

    #[test]
    fn parse_manifest_accepts_valid_and_rejects_bad_inputs() {
        let raw = br#"{
            "name": "metrics",
            "description": "Local metrics companion",
            "command": "bin/metrics.exe",
            "args": ["--data", "{data}"],
            "data": {"command": "tools/build.exe", "timeout": "90s"}
        }"#;
        let parsed = parse_manifest(raw, "metrics").unwrap();
        assert_eq!(parsed.name, "metrics");
        assert!(parsed.admin);
        assert_eq!(
            parsed.data.as_ref().unwrap().timeout,
            Some(Duration::from_secs(90))
        );

        // Name mismatch
        assert_eq!(
            parse_manifest(raw, "other").unwrap_err().kind,
            AddonErrorKind::InvalidManifest
        );
        // Unknown field
        let unknown = br#"{"name":"metrics","command":"a.exe","extra":"nope"}"#;
        assert_eq!(
            parse_manifest(unknown, "metrics").unwrap_err().kind,
            AddonErrorKind::InvalidManifest
        );
        // Duplicate field
        let dup = br#"{"name":"metrics","name":"metrics","command":"a.exe"}"#;
        assert_eq!(
            parse_manifest(dup, "metrics").unwrap_err().kind,
            AddonErrorKind::InvalidManifest
        );
        // Trailing bytes
        let trailing = br#"{"name":"metrics","command":"a.exe"} trailing"#;
        assert_eq!(
            parse_manifest(trailing, "metrics").unwrap_err().kind,
            AddonErrorKind::InvalidManifest
        );
        // Path escape
        let escape = br#"{"name":"metrics","command":"../evil.exe"}"#;
        assert_eq!(
            parse_manifest(escape, "metrics").unwrap_err().kind,
            AddonErrorKind::PathEscape
        );
        // Over 64 KiB cap
        let oversized = vec![b' '; MAX_CONFIG_BYTES as usize + 1];
        assert_eq!(
            parse_manifest(&oversized, "metrics").unwrap_err().kind,
            AddonErrorKind::TooLarge
        );
    }

    #[test]
    fn loopback_endpoint_validation_rejects_remote_and_malformed_values() {
        for ok in [
            "127.0.0.1:3726",
            "http://127.0.0.1:3726",
            "[::1]:3726",
            "http://localhost:3726",
            "localhost:3726",
        ] {
            assert!(validate_loopback_endpoint(ok).is_ok(), "expected ok: {ok}");
        }
        for bad in [
            "",
            "0.0.0.0:3726",
            "192.168.1.5:3726",
            "http://example.com:3726",
            "127.0.0.1:0",
            "--flag=127.0.0.1:3726",
            "127.0.0.1:3726\n",
        ] {
            assert_eq!(
                validate_loopback_endpoint(bad).unwrap_err().kind,
                AddonErrorKind::InvalidAdminEndpoint,
                "expected invalid: {bad:?}"
            );
        }
    }

    #[test]
    fn supervisor_passes_loopback_admin_arg_and_cleans_up_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let addon_dir = dir.path().join("echo");
        fs::create_dir_all(&addon_dir).unwrap();

        #[cfg(windows)]
        let (cmd_name, cmd_body, args) = (
            "helper.cmd",
            "@echo off\r\nping -n 30 127.0.0.1 >nul\r\n",
            vec!["--data".to_owned(), "{data}".to_owned()],
        );
        #[cfg(not(windows))]
        let (cmd_name, cmd_body, args) = (
            "helper.sh",
            "#!/bin/sh\nsleep 30\n",
            vec!["--data".to_owned(), "{data}".to_owned()],
        );

        let cmd_path = addon_dir.join(cmd_name);
        fs::write(&cmd_path, cmd_body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&cmd_path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&cmd_path, perms).unwrap();
        }
        let manifest_json = format!(
            r#"{{"name":"echo","command":"{cmd_name}","args":["{}","{}"]}}"#,
            args[0], args[1]
        );
        fs::write(addon_dir.join(MANIFEST_FILE), manifest_json).unwrap();

        let mut cfg = SupervisorConfig::new(dir.path().to_path_buf(), "127.0.0.1:3726");
        cfg.template_values
            .insert("data".to_owned(), "/tmp/orpheus-data".to_owned());

        let mut sup = AddonSupervisor::new(cfg).unwrap();
        let built = sup.build_command("echo").unwrap();
        let argv: Vec<String> = built
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            vec!["--data", "/tmp/orpheus-data", "--admin", "127.0.0.1:3726"]
        );

        sup.spawn("echo").unwrap();
        assert!(sup.is_running("echo"));
        assert_eq!(sup.tracked_names(), vec!["echo".to_owned()]);

        // Explicit shutdown terminates child cleanly.
        sup.shutdown();
        assert!(!sup.is_running("echo"));
        assert!(sup.tracked_names().is_empty());

        // Rejects non-loopback supervisor endpoint.
        let bad_cfg = SupervisorConfig::new(dir.path().to_path_buf(), "10.0.0.5:3726");
        assert_eq!(
            AddonSupervisor::new(bad_cfg).err().unwrap().kind,
            AddonErrorKind::InvalidAdminEndpoint
        );
    }
}
