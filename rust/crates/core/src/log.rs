//! Zero-dependency structured level-filtered logger (`ORPHEUS_LOG` / `--log-level`).

use std::{
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

/// Log severity ordered from most critical (`Error`) to most verbose (`Trace`).
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum LogLevel {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
    Trace = 5,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
            Self::Trace => "TRACE",
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Error,
            2 => Self::Warn,
            3 => Self::Info,
            4 => Self::Debug,
            5 => Self::Trace,
            _ => Self::Info,
        }
    }
}

impl FromStr for LogLevel {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => Ok(Self::Error),
            "warn" | "warning" => Ok(Self::Warn),
            "info" => Ok(Self::Info),
            "debug" => Ok(Self::Debug),
            "trace" => Ok(Self::Trace),
            other => Err(format!(
                "invalid log level '{other}' (expected error, warn, info, debug, or trace)"
            )),
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

static MAX_LEVEL: AtomicU8 = AtomicU8::new(LogLevel::Info as u8);
static LOG_FILE: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

fn rotated_prev_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("orpheus_server");
    match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => path.with_file_name(format!("{file_name}.prev.{ext}")),
        _ => path.with_file_name(format!("{file_name}.prev")),
    }
}

/// Enable teeing structured server logs to `path` in addition to `stderr`.
///
/// If an existing log file is present at `path`, it is rotated to `<stem>.prev.<ext>`.
pub fn set_log_file(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    if path.is_file() {
        let prev = rotated_prev_path(&path);
        if let Err(err) = fs::remove_file(&prev) {
            if err.kind() != io::ErrorKind::NotFound {
                eprintln!("log rotate remove {}: {err}", prev.display());
            }
        }
        if let Err(err) = fs::rename(&path, &prev) {
            if err.kind() != io::ErrorKind::NotFound {
                eprintln!("log rotate rename {}: {err}", path.display());
            }
        }
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&path)?;
    if let Ok(mut slot) = LOG_FILE.lock() {
        *slot = Some((path.clone(), file));
    }
    Ok(path)
}

/// Disable file log teeing and close any open log file handle.
pub fn clear_log_file() {
    if let Ok(mut slot) = LOG_FILE.lock() {
        *slot = None;
    }
}

/// Return the currently configured log file path, if file teeing is active.
pub fn log_file_path() -> Option<PathBuf> {
    LOG_FILE
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|(path, _)| path.clone()))
}

/// Initialize the global log threshold from the `ORPHEUS_LOG` environment variable
/// if set to a valid level name.
pub fn init_from_env() {
    if let Ok(raw) = std::env::var("ORPHEUS_LOG") {
        if let Ok(level) = raw.parse::<LogLevel>() {
            set_log_level(level);
        }
    }
}

/// Set the global maximum log verbosity.
pub fn set_log_level(level: LogLevel) {
    MAX_LEVEL.store(level as u8, Ordering::Relaxed);
}

/// Read the active global maximum log verbosity.
pub fn log_level() -> LogLevel {
    LogLevel::from_u8(MAX_LEVEL.load(Ordering::Relaxed))
}

/// Return `true` when `level` passes the active threshold.
#[inline]
pub fn enabled(level: LogLevel) -> bool {
    (level as u8) <= MAX_LEVEL.load(Ordering::Relaxed)
}

pub use crate::log_redact::redact_line;

/// Format a single structured log line (separated for deterministic unit testing).
///
/// The formatted line passes through the unified privacy redaction boundary
/// (`redact_line`) so `stderr` and file outputs share identical redaction.
pub fn format_record(level: LogLevel, target: &str, args: fmt::Arguments<'_>) -> String {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = elapsed.as_secs();
    let millis = elapsed.subsec_millis();
    let thread = std::thread::current();
    let thread_name = thread.name().unwrap_or("worker");
    let raw = format!("[{secs}.{millis:03}] [{level}] [{thread_name}] {target}: {args}");
    redact_line(&raw)
}

/// Emit a formatted log line to `stderr` (and the configured log file, if any)
/// if `level` is enabled.
pub fn emit(level: LogLevel, target: &str, args: fmt::Arguments<'_>) {
    if !enabled(level) {
        return;
    }
    let line = format_record(level, target, args);
    eprintln!("{line}");
    if let Ok(mut slot) = LOG_FILE.lock() {
        if let Some((_, file)) = slot.as_mut() {
            if let Err(err) = writeln!(file, "{line}") {
                eprintln!("log write failed: {err}");
            }
            if let Err(err) = file.flush() {
                eprintln!("log flush failed: {err}");
            }
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($target:expr, $($arg:tt)+) => {
        if $crate::log::enabled($crate::log::LogLevel::Error) {
            $crate::log::emit($crate::log::LogLevel::Error, $target, format_args!($($arg)+));
        }
    };
}

#[macro_export]
macro_rules! log_warn {
    ($target:expr, $($arg:tt)+) => {
        if $crate::log::enabled($crate::log::LogLevel::Warn) {
            $crate::log::emit($crate::log::LogLevel::Warn, $target, format_args!($($arg)+));
        }
    };
}

#[macro_export]
macro_rules! log_info {
    ($target:expr, $($arg:tt)+) => {
        if $crate::log::enabled($crate::log::LogLevel::Info) {
            $crate::log::emit($crate::log::LogLevel::Info, $target, format_args!($($arg)+));
        }
    };
}

#[macro_export]
macro_rules! log_debug {
    ($target:expr, $($arg:tt)+) => {
        if $crate::log::enabled($crate::log::LogLevel::Debug) {
            $crate::log::emit($crate::log::LogLevel::Debug, $target, format_args!($($arg)+));
        }
    };
}

#[macro_export]
macro_rules! log_trace {
    ($target:expr, $($arg:tt)+) => {
        if $crate::log::enabled($crate::log::LogLevel::Trace) {
            $crate::log::emit($crate::log::LogLevel::Trace, $target, format_args!($($arg)+));
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("{prefix}_{unique}"))
    }

    fn fixture_string_array(json: &str, field: &str) -> Vec<String> {
        let marker = format!("\"{field}\"");
        let field_pos = json
            .find(&marker)
            .unwrap_or_else(|| panic!("missing fixture field {field}"));
        let rest = &json[field_pos + marker.len()..];
        let open_bracket = rest.find('[').expect("missing array open bracket");
        let chars: Vec<char> = rest[open_bracket + 1..].chars().collect();
        let mut items = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                ']' => break,
                '"' => {
                    i += 1;
                    let mut value = String::new();
                    while i < chars.len() {
                        match chars[i] {
                            '\\' => {
                                i += 1;
                                if i >= chars.len() {
                                    break;
                                }
                                match chars[i] {
                                    '"' => value.push('"'),
                                    '\\' => value.push('\\'),
                                    'n' => value.push('\n'),
                                    't' => value.push('\t'),
                                    other => value.push(other),
                                }
                            }
                            '"' => {
                                i += 1;
                                break;
                            }
                            ch => value.push(ch),
                        }
                        i += 1;
                    }
                    items.push(value);
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        items
    }

    fn collect_tags(text: &str, prefix: &str) -> Vec<String> {
        let mut tags = Vec::new();
        let mut search = text;
        while let Some(idx) = search.find(prefix) {
            let after = &search[idx + prefix.len()..];
            if after.len() >= 8 && after.as_bytes()[..8].iter().all(|b| b.is_ascii_hexdigit()) {
                tags.push(format!("{prefix}{}", &after[..8]));
                search = &after[8..];
            } else {
                search = after;
            }
        }
        tags
    }

    #[test]
    fn log_level_parses_and_filters_monotonically() {
        let _guard = TEST_LOCK.lock().expect("lock log tests");
        assert_eq!("ERROR".parse::<LogLevel>(), Ok(LogLevel::Error));
        assert_eq!("warn".parse::<LogLevel>(), Ok(LogLevel::Warn));
        assert_eq!("info".parse::<LogLevel>(), Ok(LogLevel::Info));
        assert_eq!("Debug".parse::<LogLevel>(), Ok(LogLevel::Debug));
        assert_eq!("trace".parse::<LogLevel>(), Ok(LogLevel::Trace));
        assert!("verbose".parse::<LogLevel>().is_err());

        set_log_level(LogLevel::Warn);
        assert_eq!(log_level(), LogLevel::Warn);
        assert!(enabled(LogLevel::Error));
        assert!(enabled(LogLevel::Warn));
        assert!(!enabled(LogLevel::Info));
        assert!(!enabled(LogLevel::Debug));
        set_log_level(LogLevel::Info);

        let line = format_record(
            LogLevel::Info,
            "orpheus::test",
            format_args!("ready {}", 42),
        );
        assert!(line.contains("[INFO]"), "{line}");
        assert!(line.contains("orpheus::test: ready 42"), "{line}");
    }

    #[test]
    fn log_file_tees_records_and_rotates_previous_file() {
        let _guard = TEST_LOCK.lock().expect("lock log tests");
        let dir = unique_temp_dir("orpheus_log_test");
        let path = dir.join("orpheus_server.log");
        let prev = dir.join("orpheus_server.prev.log");

        set_log_level(LogLevel::Info);
        let opened = set_log_file(&path).expect("open first log");
        assert_eq!(opened, path);
        assert_eq!(log_file_path(), Some(path.clone()));
        emit(LogLevel::Info, "orpheus::test", format_args!("first run"));

        set_log_file(&path).expect("rotate and open second log");
        emit(LogLevel::Warn, "orpheus::test", format_args!("second run"));
        clear_log_file();
        assert_eq!(log_file_path(), None);

        let first_body = fs::read_to_string(&prev).expect("read rotated log");
        let second_body = fs::read_to_string(&path).expect("read active log");
        assert!(first_body.contains("first run"), "{first_body}");
        assert!(second_body.contains("second run"), "{second_body}");

        if let Err(err) = fs::remove_dir_all(&dir) {
            eprintln!("test cleanup remove {}: {err}", dir.display());
        }
    }

    #[test]
    fn redacted_log_fixture_masks_sensitive_values_and_preserves_diagnostics() {
        let _guard = TEST_LOCK.lock().expect("lock log tests");
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../fixtures/behavior/redacted-log-v1.json");
        let fixture = fs::read_to_string(&fixture_path).expect("read redacted-log-v1.json");
        let inputs = fixture_string_array(&fixture, "inputs");
        let forbidden = fixture_string_array(&fixture, "forbidden_substrings");
        let preserved = fixture_string_array(&fixture, "preserved_substrings");
        assert!(!inputs.is_empty());

        let dir = unique_temp_dir("orpheus_log_redact_test");
        let path = dir.join("orpheus_server.log");
        set_log_level(LogLevel::Info);
        set_log_file(&path).expect("open redacted log");

        let mut stderr_lines = String::new();
        for line in &inputs {
            let formatted = format_record(LogLevel::Info, "orpheus::net", format_args!("{line}"));
            assert_eq!(
                redact_line(&formatted),
                formatted,
                "redaction must be idempotent"
            );
            stderr_lines.push_str(&formatted);
            stderr_lines.push('\n');
            emit(LogLevel::Info, "orpheus::net", format_args!("{line}"));
        }
        clear_log_file();

        let file_body = fs::read_to_string(&path).expect("read redacted log file");
        for (label, output) in [
            ("stderr", stderr_lines.as_str()),
            ("file", file_body.as_str()),
        ] {
            for secret in &forbidden {
                assert!(
                    !output.contains(secret),
                    "{label} leaked sensitive substring {secret:?}:\n{output}"
                );
            }
            for kept in &preserved {
                assert!(
                    output.contains(kept),
                    "{label} dropped preserved substring {kept:?}:\n{output}"
                );
            }
            let ip_tags = collect_tags(output, "ip-");
            assert_eq!(
                ip_tags.len(),
                6,
                "{label} expected 6 ip tags (4x v4 incl. mapped, 2x v6), got {ip_tags:?}:\n{output}"
            );
            assert_eq!(ip_tags[0], ip_tags[1], "same IPv4 with port shares tag");
            assert_eq!(ip_tags[0], ip_tags[4], "IPv4-mapped IPv6 shares IPv4 tag");
            assert_ne!(ip_tags[0], ip_tags[2], "distinct IPv4 gets distinct tag");
            assert_eq!(ip_tags[3], ip_tags[5], "same IPv6 with port shares tag");
            assert_ne!(ip_tags[0], ip_tags[3], "IPv6 differs from IPv4 tag");

            let acct_tags = collect_tags(output, "acct-");
            assert_eq!(
                acct_tags.len(),
                5,
                "{label} expected 5 acct tags, got {acct_tags:?}:\n{output}"
            );
        }

        if let Err(err) = fs::remove_dir_all(&dir) {
            eprintln!("test cleanup remove {}: {err}", dir.display());
        }
    }

    #[test]
    fn redaction_handles_ipv6_canonical_form_and_boundaries() {
        let compressed = redact_line("peer:2001:db8::1");
        let expanded = redact_line("peer:2001:0db8:0000:0000::1");
        assert!(compressed.starts_with("peer:ip-"), "{compressed}");
        assert_eq!(compressed, expanded, "canonical IPv6 octets must share tag");

        let trailing_dot = redact_line("from 198.51.100.20.");
        assert!(trailing_dot.starts_with("from ip-"), "{trailing_dot}");
        assert!(trailing_dot.ends_with('.'), "{trailing_dot}");

        let untouched = "orpheus::log::emit 12:34:56 build=1.74.0.0.104319 ratio=12.5 [::1]:443";
        assert_eq!(redact_line(untouched), untouched);
    }

    #[test]
    fn redaction_respects_level_filtering_and_file_rotation() {
        let _guard = TEST_LOCK.lock().expect("lock log tests");
        let dir = unique_temp_dir("orpheus_log_rotate_redact_test");
        let path = dir.join("orpheus_server.log");
        let prev = dir.join("orpheus_server.prev.log");

        set_log_level(LogLevel::Warn);
        set_log_file(&path).expect("open first log");
        emit(
            LogLevel::Debug,
            "orpheus::test",
            format_args!("filtered 203.0.113.7"),
        );
        emit(
            LogLevel::Warn,
            "orpheus::test",
            format_args!("run1 203.0.113.7 frame=10"),
        );

        set_log_file(&path).expect("rotate log");
        emit(
            LogLevel::Error,
            "orpheus::test",
            format_args!("run2 2001:db8::1 error_kind=BrokenPipe"),
        );
        clear_log_file();
        set_log_level(LogLevel::Info);

        let first = fs::read_to_string(&prev).expect("read rotated log");
        let second = fs::read_to_string(&path).expect("read active log");
        assert!(!first.contains("filtered"), "{first}");
        assert!(!first.contains("203.0.113.7"), "{first}");
        assert!(first.contains("ip-"), "{first}");
        assert!(first.contains("frame=10"), "{first}");
        assert!(!second.contains("2001:db8::1"), "{second}");
        assert!(second.contains("ip-"), "{second}");
        assert!(second.contains("error_kind=BrokenPipe"), "{second}");

        if let Err(err) = fs::remove_dir_all(&dir) {
            eprintln!("test cleanup remove {}: {err}", dir.display());
        }
    }
}
