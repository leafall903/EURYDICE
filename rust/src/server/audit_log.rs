//! Tamper-evident, append-only SHA-256 hash-chained audit log for admin acts.
//!
//! Format and invariants follow OpenWatch `internal/audit/audit.go` and
//! `internal/audit/repair.go` (`LicenseRef-OpenWatch-Snapshot-1.0`).
//!
//! Each line is a single canonical JSON object ending in `\n` with keys in exact
//! order: `seq` (from 1), `time` (UTC RFC 3339 with 9 fractional digits), `actor`,
//! `act`, `fields` (keys sorted lexicographically), `prev`, and `hash`.
//! `hash` is the lowercase hex SHA-256 of the canonical JSON object without its
//! `hash` field. `prev` is the previous entry's hash, or 64 `'0'` characters for
//! the first entry.
//!
//! Callers execute a mutating admin act only after [`AuditLog::append`] succeeds.
//! After any write or sync failure, the log latches into a failed state and
//! refuses all further appends (fail-closed).

use std::{
    collections::{BTreeMap, VecDeque},
    fmt,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::Value;
use sha2::{Digest, Sha256};

/// 64 zeros used as `prev` for the first entry and as `head` of an empty log.
pub const ZERO_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Maximum serialized line length in bytes, including the trailing `\n`.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

const HEX_RUN_LIMIT: usize = 32;
const REPAIR_ACT: &str = "repair";
const CLOCK_FIELD: &str = "clock";
const TEMP_MARK: &str = ".repair-";
const KEY_ORDER: [&str; 7] = ["seq", "time", "actor", "act", "fields", "prev", "hash"];
const SECRET_WORDS: [&str; 5] = ["password", "secret", "token", "verifier", "salt"];

const MAX_TIMESTAMP: Timestamp = Timestamp {
    secs: 253_402_300_799, // 9999-12-31T23:59:59Z
    nanos: 999_999_999,
};

/// Errors returned by audit log operations.
#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// The file violates the canonical hash-chain format (other than a
    /// half-written trailing line).
    #[error("audit: log is corrupt: line {line}: {reason}")]
    Corrupt { line: usize, reason: String },

    /// The chain before the final line is valid, but the final line lacks its
    /// trailing `\n` (typical of a crash mid-append). [`repair`] can mend it.
    #[error(
        "audit: the last line is half written: line {line}: no trailing newline after {bytes} bytes"
    )]
    HalfWritten { line: usize, bytes: usize },

    /// An entry failed validation before writing.
    #[error("audit: entry refused: {0}")]
    Refused(String),

    /// Append was attempted on a closed log.
    #[error("audit: log is closed")]
    Closed,

    /// Another writer currently holds the log lock.
    #[error("audit: log is open for writing elsewhere: {0}")]
    Busy(PathBuf),

    /// [`repair`] was called on a sound log with nothing to mend.
    #[error("audit: nothing to repair")]
    NothingToRepair,

    /// The log latched into a failed state after a prior write or sync error.
    #[error("audit: {0}")]
    Failed(String),

    /// The log changed on disk during repair.
    #[error("audit: the log changed while it was being repaired")]
    ChangedDuringRepair,

    /// Underlying filesystem or I/O error.
    #[error("audit: i/o error: {0}")]
    Io(#[from] io::Error),
}

/// Nanosecond-precision UTC timestamp formatted as `YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct Timestamp {
    pub secs: i64,
    pub nanos: u32,
}

impl Timestamp {
    /// Returns the current wall-clock UTC time.
    pub fn now() -> Self {
        Self::from_system_time(SystemTime::now())
    }

    /// Converts a [`SystemTime`] to a [`Timestamp`].
    pub fn from_system_time(t: SystemTime) -> Self {
        match t.duration_since(UNIX_EPOCH) {
            Ok(d) => Self {
                secs: i64::try_from(d.as_secs()).unwrap_or(MAX_TIMESTAMP.secs),
                nanos: d.subsec_nanos(),
            },
            Err(e) => {
                let d = e.duration();
                let whole = i64::try_from(d.as_secs()).unwrap_or(0);
                let sub = d.subsec_nanos();
                if sub == 0 {
                    Self {
                        secs: -whole,
                        nanos: 0,
                    }
                } else {
                    Self {
                        secs: -whole - 1,
                        nanos: 1_000_000_000 - sub,
                    }
                }
            }
        }
    }

    /// Formats as exact 30-byte RFC 3339 UTC with 9 fractional digits.
    pub fn to_rfc3339_nanos(self) -> String {
        let days = self.secs.div_euclid(86_400);
        let sod = self.secs.rem_euclid(86_400);
        let (year, month, day) = civil_from_days(days);
        let hour = sod / 3_600;
        let minute = (sod % 3_600) / 60;
        let second = sod % 60;
        format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:09}Z",
            self.nanos
        )
    }

    /// Strictly parses `YYYY-MM-DDTHH:MM:SS.nnnnnnnnnZ`.
    pub fn parse_rfc3339_nanos(s: &str) -> Option<Self> {
        let b = s.as_bytes();
        if b.len() != 30
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b'T'
            || b[13] != b':'
            || b[16] != b':'
            || b[19] != b'.'
            || b[29] != b'Z'
        {
            return None;
        }
        let year = i64::from(parse_ascii_uint(&b[0..4])?);
        let month = parse_ascii_uint(&b[5..7])?;
        let day = parse_ascii_uint(&b[8..10])?;
        let hour = i64::from(parse_ascii_uint(&b[11..13])?);
        let minute = i64::from(parse_ascii_uint(&b[14..16])?);
        let second = i64::from(parse_ascii_uint(&b[17..19])?);
        let nanos = parse_ascii_uint(&b[20..29])?;
        if !(1..=12).contains(&month)
            || day < 1
            || day > days_in_month(year, month)
            || hour > 23
            || minute > 59
            || second > 59
            || nanos >= 1_000_000_000
        {
            return None;
        }
        let days = days_from_civil(year, month, day);
        let secs = days
            .checked_mul(86_400)?
            .checked_add(hour * 3_600 + minute * 60 + second)?;
        Some(Self { secs, nanos })
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_rfc3339_nanos())
    }
}

fn parse_ascii_uint(bytes: &[u8]) -> Option<u32> {
    let mut val: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

fn is_leap_year(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(y) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's `civil_from_days`: converts days since 1970-01-01 to `(Y, M, D)`.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m as u32, d as u32)
}

/// Howard Hinnant's `days_from_civil`: converts `(Y, M, D)` to days since 1970-01-01.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Current head position of the audit chain.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct AuditHead {
    pub seq: u64,
    pub hash: String,
}

/// One administrative act recorded in the audit log.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct AuditEntry {
    pub seq: u64,
    pub time: String,
    pub actor: String,
    pub act: String,
    pub fields: BTreeMap<String, String>,
    pub prev: String,
    pub hash: String,
}

impl AuditEntry {
    /// Appends canonical JSON for this entry to `out`, omitting `"hash"` when
    /// `with_hash` is `false`.
    pub fn write_canonical_json(&self, out: &mut Vec<u8>, with_hash: bool) {
        out.extend_from_slice(br#"{"seq":"#);
        out.extend_from_slice(self.seq.to_string().as_bytes());
        out.extend_from_slice(br#","time":"#);
        append_json_string(out, &self.time);
        out.extend_from_slice(br#","actor":"#);
        append_json_string(out, &self.actor);
        out.extend_from_slice(br#","act":"#);
        append_json_string(out, &self.act);
        out.extend_from_slice(br#","fields":{"#);
        for (idx, (k, v)) in self.fields.iter().enumerate() {
            if idx > 0 {
                out.push(b',');
            }
            append_json_string(out, k);
            out.push(b':');
            append_json_string(out, v);
        }
        out.extend_from_slice(br#"},"prev":"#);
        append_json_string(out, &self.prev);
        if with_hash {
            out.extend_from_slice(br#","hash":"#);
            append_json_string(out, &self.hash);
        }
        out.push(b'}');
    }

    /// Computes the lowercase hex SHA-256 of the canonical JSON without `hash`.
    pub fn compute_hash(&self) -> String {
        let mut buf = Vec::with_capacity(256);
        self.write_canonical_json(&mut buf, false);
        let digest = Sha256::digest(&buf);
        encode_hex_lower(&digest)
    }
}

/// Encodes `bytes` as lowercase hexadecimal without external dependencies.
pub(crate) fn encode_hex_lower(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[usize::from(b >> 4)] as char);
        out.push(DIGITS[usize::from(b & 0x0f)] as char);
    }
    out
}

/// Appends a JSON string with only RFC 8259 minimal escapes (`\"`, `\\`, `\n`,
/// `\r`, `\t`, and lowercase `\u00xx` for other control bytes `< 0x20`).
fn append_json_string(out: &mut Vec<u8>, s: &str) {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    for &c in s.as_bytes() {
        match c {
            b'"' | b'\\' => {
                out.push(b'\\');
                out.push(c);
            }
            b'\n' => out.extend_from_slice(br"\n"),
            b'\r' => out.extend_from_slice(br"\r"),
            b'\t' => out.extend_from_slice(br"\t"),
            0..0x20 => {
                out.extend_from_slice(br"\u00");
                out.push(DIGITS[usize::from(c >> 4)]);
                out.push(DIGITS[usize::from(c & 0x0f)]);
            }
            _ => out.push(c),
        }
    }
    out.push(b'"');
}

/// Optional configuration for [`AuditLog::open_with_options`].
#[derive(Default)]
pub struct AuditOptions {
    /// Custom wall-clock source; defaults to [`Timestamp::now`].
    pub clock: Option<Arc<dyn Fn() -> Timestamp + Send + Sync>>,
    /// Invoked after releasing the log lock whenever the recorded timestamp
    /// differs from the clock reading (clock went backwards or exceeded year 9999).
    pub on_clock_behind: Option<Arc<dyn Fn(Timestamp, Timestamp) + Send + Sync>>,
}

trait LogSink: Send {
    fn write_all_and_sync(&mut self, line: &[u8]) -> io::Result<()>;
}

struct FileSink {
    file: File,
}

impl LogSink for FileSink {
    fn write_all_and_sync(&mut self, line: &[u8]) -> io::Result<()> {
        self.file.write_all(line)?;
        self.file.sync_all()
    }
}

struct LockFile {
    path: PathBuf,
    released: bool,
}

impl LockFile {
    fn acquire(log_path: &Path) -> Result<Self, AuditError> {
        let lock_path = lock_path_for(log_path);
        let file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(f) => f,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                return Err(AuditError::Busy(log_path.to_path_buf()));
            }
            Err(err) => return Err(AuditError::Io(err)),
        };
        let mut writer = file;
        if let Err(err) = writeln!(writer, "{}", std::process::id()) {
            orpheus_core::log_warn!("audit", "failed to write lock file pid: {err}");
        }
        if let Err(err) = writer.flush() {
            orpheus_core::log_warn!("audit", "failed to flush lock file: {err}");
        }
        Ok(Self {
            path: lock_path,
            released: false,
        })
    }

    fn release(&mut self) {
        if !self.released {
            self.released = true;
            if let Err(err) = fs::remove_file(&self.path) {
                if err.kind() != io::ErrorKind::NotFound {
                    orpheus_core::log_warn!(
                        "audit",
                        "could not remove lock file {}: {err}",
                        self.path.display()
                    );
                }
            }
        }
    }
}

impl Drop for LockFile {
    fn drop(&mut self) {
        self.release();
    }
}

fn lock_path_for(log_path: &Path) -> PathBuf {
    let mut name = log_path.as_os_str().to_os_string();
    name.push(".lock");
    PathBuf::from(name)
}

struct Inner {
    sink: Option<Box<dyn LogSink>>,
    lock: Option<LockFile>,
    seq: u64,
    hash: String,
    last: Option<Timestamp>,
    failed: Option<String>,
}

/// Thread-safe, single-writer, fail-closed append-only audit log.
pub struct AuditLog {
    clock: Arc<dyn Fn() -> Timestamp + Send + Sync>,
    on_clock_behind: Option<Arc<dyn Fn(Timestamp, Timestamp) + Send + Sync>>,
    inner: Mutex<Inner>,
}

impl AuditLog {
    /// Opens (or creates) an audit log at `path`, verifying any existing chain.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        Self::open_with_options(path, AuditOptions::default())
    }

    /// Opens (or creates) an audit log with custom clock and callback options.
    pub fn open_with_options(
        path: impl AsRef<Path>,
        opts: AuditOptions,
    ) -> Result<Self, AuditError> {
        let path = path.as_ref();
        let lock = LockFile::acquire(path)?;
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)?;
        file.seek(SeekFrom::Start(0))?;
        let st = verify_stream(&mut file, |_| {})?;
        let clock = opts.clock.unwrap_or_else(|| Arc::new(Timestamp::now));
        Ok(Self {
            clock,
            on_clock_behind: opts.on_clock_behind,
            inner: Mutex::new(Inner {
                sink: Some(Box::new(FileSink { file })),
                lock: Some(lock),
                seq: st.seq,
                hash: st.hash,
                last: st.last,
                failed: None,
            }),
        })
    }

    /// Returns the sequence number and hash of the latest entry (`0`, 64 zeros when empty).
    pub fn head(&self) -> AuditHead {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        AuditHead {
            seq: guard.seq,
            hash: guard.hash.clone(),
        }
    }

    /// Validates, appends, and syncs a new entry.
    ///
    /// On any write or sync error, the log latches into a failed state and
    /// refuses all subsequent appends.
    pub fn append(
        &self,
        actor: &str,
        act: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<AuditEntry, AuditError> {
        check_entry(actor, act, fields)?;
        let (entry, clock_reading, recorded_ts) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(reason) = &guard.failed {
                return Err(AuditError::Failed(reason.clone()));
            }
            if guard.sink.is_none() {
                return Err(AuditError::Closed);
            }
            let (entry, line, clock_ts, recorded_ts) = build_next(
                guard.seq,
                &guard.hash,
                guard.last,
                &*self.clock,
                actor,
                act,
                fields.clone(),
            )?;
            let Some(sink) = guard.sink.as_mut() else {
                return Err(AuditError::Closed);
            };
            if let Err(err) = sink.write_all_and_sync(&line) {
                let msg = format!(
                    "appending entry {} failed, the log takes no more entries: {err}",
                    entry.seq
                );
                guard.failed = Some(msg.clone());
                return Err(AuditError::Failed(msg));
            }
            guard.seq = entry.seq;
            guard.hash = entry.hash.clone();
            guard.last = Some(recorded_ts);
            (entry, clock_ts, recorded_ts)
        };
        if recorded_ts != clock_reading {
            if let Some(cb) = &self.on_clock_behind {
                cb(clock_reading, recorded_ts);
            }
        }
        Ok(entry)
    }

    /// Closes the underlying file and releases the exclusive writer lock.
    pub fn close(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.sink = None;
        if let Some(mut lock) = guard.lock.take() {
            lock.release();
        }
    }
}

impl Drop for AuditLog {
    fn drop(&mut self) {
        self.close();
    }
}

fn build_next(
    prev_seq: u64,
    prev_hash: &str,
    last_ts: Option<Timestamp>,
    clock: &(dyn Fn() -> Timestamp + Send + Sync),
    actor: &str,
    act: &str,
    mut fields: BTreeMap<String, String>,
) -> Result<(AuditEntry, Vec<u8>, Timestamp, Timestamp), AuditError> {
    let clock_ts = clock();
    let mut recorded_ts = clock_ts;
    if let Some(last) = last_ts {
        if recorded_ts < last {
            recorded_ts = last;
        }
    }
    if recorded_ts > MAX_TIMESTAMP {
        recorded_ts = MAX_TIMESTAMP;
    }
    if recorded_ts != clock_ts {
        fields.insert(CLOCK_FIELD.to_owned(), clock_ts.to_rfc3339_nanos());
    }
    let mut entry = AuditEntry {
        seq: prev_seq + 1,
        time: recorded_ts.to_rfc3339_nanos(),
        actor: actor.to_owned(),
        act: act.to_owned(),
        fields,
        prev: prev_hash.to_owned(),
        hash: String::new(),
    };
    entry.hash = entry.compute_hash();
    let mut line = Vec::with_capacity(256);
    entry.write_canonical_json(&mut line, true);
    line.push(b'\n');
    if line.len() > MAX_LINE_BYTES {
        return Err(AuditError::Refused(format!(
            "the entry is longer than {MAX_LINE_BYTES} bytes"
        )));
    }
    Ok((entry, line, clock_ts, recorded_ts))
}

/// Validates `actor`, `act`, and `fields` against the secret-screening rules.
pub fn check_entry(
    actor: &str,
    act: &str,
    fields: &BTreeMap<String, String>,
) -> Result<(), AuditError> {
    for (label, text) in [("actor", actor), ("act", act)] {
        if text.is_empty() {
            return Err(AuditError::Refused(format!("the {label} is empty")));
        }
        if text.chars().any(char::is_control) {
            return Err(AuditError::Refused(format!(
                "the {label} holds a control character"
            )));
        }
    }
    for (key, value) in fields {
        if key.eq_ignore_ascii_case(CLOCK_FIELD) {
            return Err(AuditError::Refused(format!(
                "the field {key:?} is the log's own"
            )));
        }
        if is_secret_key(key) {
            return Err(AuditError::Refused(format!(
                "field {key:?} looks like a secret"
            )));
        }
        if has_hex_run(value, HEX_RUN_LIMIT) {
            return Err(AuditError::Refused(format!(
                "the value of field {key:?} looks like a secret"
            )));
        }
    }
    Ok(())
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| lower.contains(word))
}

fn has_hex_run(value: &str, min_run: usize) -> bool {
    let mut run = 0usize;
    for b in value.bytes() {
        if b.is_ascii_hexdigit() {
            run += 1;
            if run >= min_run {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Verifies the entire hash chain at `path`, returning the count of valid entries.
pub fn verify_file(path: impl AsRef<Path>) -> Result<usize, AuditError> {
    let mut file = File::open(path)?;
    let st = verify_stream(&mut file, |_| {})?;
    Ok(st.entries)
}

/// Reads and returns the head of the audit log at `path` after verifying it.
pub fn read_head(path: impl AsRef<Path>) -> Result<AuditHead, AuditError> {
    match File::open(path) {
        Ok(mut file) => {
            let st = verify_stream(&mut file, |_| {})?;
            Ok(AuditHead {
                seq: st.seq,
                hash: st.hash,
            })
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(AuditHead {
            seq: 0,
            hash: ZERO_HASH.to_owned(),
        }),
        Err(err) => Err(AuditError::Io(err)),
    }
}

/// Returns entries from the audit log at `path` (oldest first) after verifying
/// the entire chain. When `after > 0`, returns the first `limit` entries with
/// `seq > after`; otherwise returns the last `limit` entries.
pub fn recent(
    path: impl AsRef<Path>,
    after: u64,
    limit: usize,
) -> Result<Vec<AuditEntry>, AuditError> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut file = File::open(path)?;
    let mut out = VecDeque::new();
    verify_stream(&mut file, |entry| {
        if after > 0 {
            if entry.seq > after && out.len() < limit {
                out.push_back(entry);
            }
        } else {
            if out.len() == limit {
                out.pop_front();
            }
            out.push_back(entry);
        }
    })?;
    Ok(out.into_iter().collect())
}

struct ChainState {
    entries: usize,
    seq: u64,
    hash: String,
    last: Option<Timestamp>,
    size: u64,
    partial: usize,
}

fn verify_stream(
    reader: &mut dyn Read,
    mut visit: impl FnMut(AuditEntry),
) -> Result<ChainState, AuditError> {
    let mut st = ChainState {
        entries: 0,
        seq: 0,
        hash: ZERO_HASH.to_owned(),
        last: None,
        size: 0,
        partial: 0,
    };
    let mut br = BufReader::with_capacity(MAX_LINE_BYTES, reader);
    let mut buf = Vec::with_capacity(1024);
    let mut line_no = 0usize;
    loop {
        line_no += 1;
        buf.clear();
        let read = read_bounded_line(&mut br, &mut buf, MAX_LINE_BYTES)?;
        if read == 0 {
            return Ok(st);
        }
        if buf.last() != Some(&b'\n') {
            if buf.len() >= MAX_LINE_BYTES {
                return Err(AuditError::Corrupt {
                    line: line_no,
                    reason: format!("longer than {MAX_LINE_BYTES} bytes"),
                });
            }
            st.partial = buf.len();
            return Err(AuditError::HalfWritten {
                line: line_no,
                bytes: buf.len(),
            });
        }
        let body = &buf[..buf.len() - 1];
        let entry = verify_line(&st, body).map_err(|reason| AuditError::Corrupt {
            line: line_no,
            reason,
        })?;
        st.entries += 1;
        st.seq = entry.seq;
        st.hash = entry.hash.clone();
        st.last = Timestamp::parse_rfc3339_nanos(&entry.time);
        st.size += read as u64;
        visit(entry);
    }
}

fn read_bounded_line(
    br: &mut impl BufRead,
    out: &mut Vec<u8>,
    max_len: usize,
) -> io::Result<usize> {
    let mut total = 0usize;
    loop {
        let avail = br.fill_buf()?;
        if avail.is_empty() {
            return Ok(total);
        }
        let remaining = max_len - total;
        let slice = &avail[..avail.len().min(remaining)];
        if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            out.extend_from_slice(&avail[..take]);
            br.consume(take);
            return Ok(total + take);
        }
        let take = slice.len();
        out.extend_from_slice(slice);
        br.consume(take);
        total += take;
        if total >= max_len {
            return Ok(total);
        }
    }
}

fn verify_line(st: &ChainState, body: &[u8]) -> Result<AuditEntry, String> {
    let entry = decode_entry(body)?;
    if entry.seq != st.seq + 1 {
        return Err(format!(
            "wrong seq: have {}, want {}",
            entry.seq,
            st.seq + 1
        ));
    }
    if entry.prev != st.hash {
        return Err("wrong prev".to_owned());
    }
    if entry.hash != entry.compute_hash() {
        return Err("wrong hash".to_owned());
    }
    let ts =
        Timestamp::parse_rfc3339_nanos(&entry.time).ok_or_else(|| "invalid time".to_owned())?;
    if let Some(last) = st.last {
        if ts < last {
            return Err("time earlier than the previous entry's".to_owned());
        }
    }
    let mut canonical = Vec::with_capacity(body.len());
    entry.write_canonical_json(&mut canonical, true);
    if canonical != body {
        return Err("not in canonical form".to_owned());
    }
    Ok(entry)
}

fn decode_entry(body: &[u8]) -> Result<AuditEntry, String> {
    let val: Value = serde_json::from_slice(body).map_err(|e| format!("invalid JSON: {e}"))?;
    let Some(obj) = val.as_object() else {
        return Err("invalid JSON: not an object".to_owned());
    };
    let mut unknown: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|k| !KEY_ORDER.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(format!("unknown key {:?}", clip_str(unknown[0])));
    }
    for key in KEY_ORDER {
        if !obj.contains_key(key) {
            return Err(format!("missing key {key:?}"));
        }
    }
    let seq = obj["seq"]
        .as_u64()
        .ok_or_else(|| "invalid value for key \"seq\"".to_owned())?;
    let time = obj["time"]
        .as_str()
        .ok_or_else(|| "invalid value for key \"time\"".to_owned())?
        .to_owned();
    if Timestamp::parse_rfc3339_nanos(&time).is_none() {
        return Err("invalid time".to_owned());
    }
    let actor = obj["actor"]
        .as_str()
        .ok_or_else(|| "invalid value for key \"actor\"".to_owned())?
        .to_owned();
    let act = obj["act"]
        .as_str()
        .ok_or_else(|| "invalid value for key \"act\"".to_owned())?
        .to_owned();
    let fields_obj = obj["fields"]
        .as_object()
        .ok_or_else(|| "invalid value for key \"fields\"".to_owned())?;
    let mut fields = BTreeMap::new();
    for (k, v) in fields_obj {
        let s = v
            .as_str()
            .ok_or_else(|| "invalid value for key \"fields\"".to_owned())?;
        fields.insert(k.clone(), s.to_owned());
    }
    let prev = obj["prev"]
        .as_str()
        .ok_or_else(|| "invalid value for key \"prev\"".to_owned())?
        .to_owned();
    let hash = obj["hash"]
        .as_str()
        .ok_or_else(|| "invalid value for key \"hash\"".to_owned())?
        .to_owned();
    Ok(AuditEntry {
        seq,
        time,
        actor,
        act,
        fields,
        prev,
        hash,
    })
}

fn clip_str(s: &str) -> String {
    if s.chars().count() > 32 {
        let prefix: String = s.chars().take(32).collect();
        format!("{prefix}...")
    } else {
        s.to_owned()
    }
}

/// Repairs a log whose only fault is a half-written trailing line (no `\n`).
///
/// Copies the verified prefix to a temporary file beside the log, appends a
/// `repair` entry attributed to `actor` with `bytes_cut`, syncs, and atomically
/// renames it over `path`. Refuses sound logs, corrupt interiors, and busy logs.
pub fn repair(path: impl AsRef<Path>, actor: &str) -> Result<AuditEntry, AuditError> {
    repair_with_clock(path, actor, Timestamp::now)
}

/// Same as [`repair`], using a caller-supplied clock function.
pub fn repair_with_clock(
    path: impl AsRef<Path>,
    actor: &str,
    clock: impl Fn() -> Timestamp + Send + Sync,
) -> Result<AuditEntry, AuditError> {
    let path = path.as_ref();
    let empty_fields = BTreeMap::new();
    check_entry(actor, REPAIR_ACT, &empty_fields)?;
    let _lock = LockFile::acquire(path)?;
    let mut file = File::open(path)?;
    let before_meta = file.metadata()?;
    let st = match verify_stream(&mut file, |_| {}) {
        Ok(_) => return Err(AuditError::NothingToRepair),
        Err(AuditError::HalfWritten { line, bytes }) => {
            let mut prefix_file = File::open(path)?;
            let mut prefix_st = verify_prefix(&mut prefix_file, line)?;
            prefix_st.partial = bytes;
            prefix_st
        }
        Err(other) => return Err(other),
    };
    sweep_temp_files(path);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audit.log".to_owned());
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!("{file_name}{TEMP_MARK}"))
        .tempfile_in(dir)?;
    file.seek(SeekFrom::Start(0))?;
    let mut prefix_reader = std::io::Read::by_ref(&mut file).take(st.size);
    io::copy(&mut prefix_reader, tmp.as_file_mut())?;
    let mut fields = BTreeMap::new();
    fields.insert("bytes_cut".to_owned(), st.partial.to_string());
    let (entry, line, _clock_ts, _recorded_ts) =
        build_next(st.seq, &st.hash, st.last, &clock, actor, REPAIR_ACT, fields)?;
    tmp.as_file_mut().write_all(&line)?;
    tmp.as_file_mut().sync_all()?;
    // Release handle before rename (required on Windows).
    drop(file);
    let now_meta = fs::metadata(path)?;
    if now_meta.len() != before_meta.len() {
        return Err(AuditError::ChangedDuringRepair);
    }
    tmp.persist(path).map_err(|e| AuditError::Io(e.error))?;
    Ok(entry)
}

fn verify_prefix(reader: &mut dyn Read, stop_at_line: usize) -> Result<ChainState, AuditError> {
    let mut st = ChainState {
        entries: 0,
        seq: 0,
        hash: ZERO_HASH.to_owned(),
        last: None,
        size: 0,
        partial: 0,
    };
    let mut br = BufReader::with_capacity(MAX_LINE_BYTES, reader);
    let mut buf = Vec::with_capacity(1024);
    for line_no in 1..stop_at_line {
        buf.clear();
        let read = read_bounded_line(&mut br, &mut buf, MAX_LINE_BYTES)?;
        if read == 0 || buf.last() != Some(&b'\n') {
            return Err(AuditError::Corrupt {
                line: line_no,
                reason: "unexpected truncation while reading verified prefix".to_owned(),
            });
        }
        let body = &buf[..buf.len() - 1];
        let entry = verify_line(&st, body).map_err(|reason| AuditError::Corrupt {
            line: line_no,
            reason,
        })?;
        st.entries += 1;
        st.seq = entry.seq;
        st.hash = entry.hash.clone();
        st.last = Timestamp::parse_rfc3339_nanos(&entry.time);
        st.size += read as u64;
    }
    Ok(st)
}

fn sweep_temp_files(path: &Path) {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let Some(base) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let prefix = format!("{base}{TEMP_MARK}");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(&prefix) {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    if let Err(err) = fs::remove_file(entry.path()) {
                        orpheus_core::log_warn!(
                            "audit",
                            "could not remove stale repair file {}: {err}",
                            entry.path().display()
                        );
                    }
                }
            }
        }
    }
}

impl orpheus_lobby::chat_commands::AuditSink for AuditLog {
    fn record(
        &self,
        actor: &str,
        act: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        self.append(actor, act, fields)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    struct FailingSink {
        fail_on_call: usize,
        calls: usize,
    }

    impl LogSink for FailingSink {
        fn write_all_and_sync(&mut self, _line: &[u8]) -> io::Result<()> {
            self.calls += 1;
            if self.calls >= self.fail_on_call {
                Err(io::Error::new(io::ErrorKind::StorageFull, "disk full"))
            } else {
                Ok(())
            }
        }
    }

    fn fixed_clock(secs: i64, nanos: u32) -> Arc<dyn Fn() -> Timestamp + Send + Sync> {
        Arc::new(move || Timestamp { secs, nanos })
    }

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn empty_log_head_and_verify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).expect("open");
        assert_eq!(
            log.head(),
            AuditHead {
                seq: 0,
                hash: ZERO_HASH.to_owned()
            }
        );
        log.close();
        assert_eq!(verify_file(&path).expect("verify"), 0);
        assert!(recent(&path, 0, 10).expect("recent").is_empty());
    }

    #[test]
    fn append_verify_and_recent_roundtrip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open_with_options(
            &path,
            AuditOptions {
                clock: Some(fixed_clock(1_700_000_000, 123_456_789)),
                on_clock_behind: None,
            },
        )
        .expect("open");
        let e1 = log
            .append("admin", "match.end", &fields(&[("id", "abc")]))
            .expect("e1");
        let e2 = log
            .append("admin", "login.set", &fields(&[("limit", "10")]))
            .expect("e2");
        let e3 = log
            .append("admin", "map.set", &fields(&[("map", "none")]))
            .expect("e3");
        assert_eq!(e1.seq, 1);
        assert_eq!(e1.prev, ZERO_HASH);
        assert_eq!(e2.prev, e1.hash);
        assert_eq!(e3.prev, e2.hash);
        assert_eq!(log.head().seq, 3);
        assert_eq!(log.head().hash, e3.hash);
        log.close();

        assert_eq!(verify_file(&path).expect("verify"), 3);
        let tail = recent(&path, 0, 2).expect("tail");
        assert_eq!(tail.len(), 2);
        assert_eq!(tail[0].seq, 2);
        assert_eq!(tail[1].seq, 3);
        let after = recent(&path, 1, 1).expect("after");
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].seq, 2);
        assert_eq!(read_head(&path).expect("head").hash, e3.hash);
    }

    #[test]
    fn byte_tamper_breaks_verify_and_recent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).expect("open");
        log.append("admin", "a.one", &fields(&[("k", "v1")]))
            .expect("e1");
        log.append("admin", "a.two", &fields(&[("k", "v2")]))
            .expect("e2");
        log.close();

        let original = fs::read_to_string(&path).expect("read");
        let tampered = original.replacen("v1", "v9", 1);
        assert_ne!(original, tampered);
        fs::write(&path, tampered).expect("write");

        assert!(matches!(
            verify_file(&path),
            Err(AuditError::Corrupt { line: 1, .. })
        ));
        assert!(matches!(
            recent(&path, 0, 10),
            Err(AuditError::Corrupt { line: 1, .. })
        ));
    }

    #[test]
    fn secret_screening_rejects_sensitive_fields_and_hex_runs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).expect("open");

        assert!(matches!(
            log.append("", "act", &BTreeMap::new()),
            Err(AuditError::Refused(_))
        ));
        assert!(matches!(
            log.append("admin\n", "act", &BTreeMap::new()),
            Err(AuditError::Refused(_))
        ));
        assert!(matches!(
            log.append("admin", "act", &fields(&[("clock", "2026")])),
            Err(AuditError::Refused(_))
        ));
        for key in ["Password", "my_secret", "authToken", "verifier", "salt_hex"] {
            assert!(
                matches!(
                    log.append("admin", "act", &fields(&[(key, "x")])),
                    Err(AuditError::Refused(_))
                ),
                "expected refusal for key {key}"
            );
        }
        let hex32 = "0123456789abcdef0123456789abcdef";
        assert!(matches!(
            log.append("admin", "act", &fields(&[("id", hex32)])),
            Err(AuditError::Refused(_))
        ));
        let hex31 = &hex32[..31];
        log.append("admin", "act", &fields(&[("id", hex31)]))
            .expect("31 hex digits allowed");
    }

    #[test]
    fn clock_behind_is_clamped_and_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let now_sec = Arc::new(AtomicI64::new(1_700_000_100));
        let now_sec_clone = Arc::clone(&now_sec);
        let behind_calls = Arc::new(Mutex::new(Vec::new()));
        let behind_clone = Arc::clone(&behind_calls);
        let log = AuditLog::open_with_options(
            &path,
            AuditOptions {
                clock: Some(Arc::new(move || Timestamp {
                    secs: now_sec_clone.load(Ordering::SeqCst),
                    nanos: 0,
                })),
                on_clock_behind: Some(Arc::new(move |clock, recorded| {
                    behind_clone
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push((clock, recorded));
                })),
            },
        )
        .expect("open");
        let e1 = log.append("admin", "one", &BTreeMap::new()).expect("e1");
        now_sec.store(1_700_000_050, Ordering::SeqCst);
        let e2 = log.append("admin", "two", &BTreeMap::new()).expect("e2");
        assert_eq!(e2.time, e1.time);
        assert!(e2.fields.contains_key(CLOCK_FIELD));
        assert_eq!(
            behind_calls.lock().unwrap_or_else(|e| e.into_inner()).len(),
            1
        );
        log.close();
        assert_eq!(verify_file(&path).expect("verify"), 2);
    }

    #[test]
    fn exclusive_writer_lock_rejects_second_open_but_allows_verify() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open(&path).expect("open1");
        assert!(matches!(AuditLog::open(&path), Err(AuditError::Busy(_))));
        assert_eq!(verify_file(&path).expect("verify while open"), 0);
        log.close();
        assert!(AuditLog::open(&path).is_ok());
    }

    #[test]
    fn failed_write_latches_fail_closed() {
        let log = AuditLog {
            clock: fixed_clock(1_700_000_000, 0),
            on_clock_behind: None,
            inner: Mutex::new(Inner {
                sink: Some(Box::new(FailingSink {
                    fail_on_call: 2,
                    calls: 0,
                })),
                lock: None,
                seq: 0,
                hash: ZERO_HASH.to_owned(),
                last: None,
                failed: None,
            }),
        };
        assert!(log.append("admin", "ok", &BTreeMap::new()).is_ok());
        assert!(matches!(
            log.append("admin", "boom", &BTreeMap::new()),
            Err(AuditError::Failed(_))
        ));
        assert!(matches!(
            log.append("admin", "after", &BTreeMap::new()),
            Err(AuditError::Failed(_))
        ));
        assert_eq!(log.head().seq, 1);
    }

    #[test]
    fn repair_recovers_truncated_tail_and_rejects_other_states() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("audit.log");
        let log = AuditLog::open_with_options(
            &path,
            AuditOptions {
                clock: Some(fixed_clock(1_700_000_000, 0)),
                on_clock_behind: None,
            },
        )
        .expect("open");
        log.append("admin", "first", &fields(&[("x", "1")]))
            .expect("e1");
        log.close();

        assert!(matches!(
            repair(&path, "ops"),
            Err(AuditError::NothingToRepair)
        ));

        let stale = dir.path().join("audit.log.repair-stale");
        fs::write(&stale, b"junk").expect("stale");

        let partial = br#"{"seq":2,"time":"2023"#;
        let mut f = OpenOptions::new().append(true).open(&path).expect("append");
        f.write_all(partial).expect("write partial");
        drop(f);

        assert!(matches!(
            verify_file(&path),
            Err(AuditError::HalfWritten { line: 2, bytes }) if bytes == partial.len()
        ));

        let entry = repair_with_clock(&path, "ops", || Timestamp {
            secs: 1_700_000_010,
            nanos: 0,
        })
        .expect("repair");
        assert_eq!(entry.seq, 2);
        assert_eq!(entry.act, REPAIR_ACT);
        assert_eq!(entry.actor, "ops");
        let expected_cut = partial.len().to_string();
        assert_eq!(
            entry.fields.get("bytes_cut").map(String::as_str),
            Some(expected_cut.as_str())
        );
        assert!(!stale.exists());
        assert_eq!(verify_file(&path).expect("verify repaired"), 2);
    }
}
