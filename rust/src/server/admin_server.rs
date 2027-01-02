//! Loopback-only JSON admin RPC server with per-run bearer token authentication
//! and fail-closed audited act serialization.
//!
//! Protocol and invariants follow OpenWatch `internal/admin/server.go`,
//! `internal/admin/admin.go`, `internal/admin/call.go`, and `internal/admin/actdoc.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`).
//!
//! Each TCP connection carries one JSON request (at most 64 KiB, 10 s read timeout)
//! and receives one JSON reply line (10 s write timeout), after which the server
//! closes the connection.
//!
//! At startup the server binds (or validates) a loopback address, generates an
//! ephemeral 32-byte (64 lowercase hex digit) token using [`getrandom::fill`],
//! and writes `admin.json` atomically with owner-only permissions (`0o600` on
//! Unix). On shutdown the file is removed only if it still contains this run's token.

use std::{
    collections::{BTreeMap, HashMap},
    fmt,
    fs::{self, File},
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::audit_log::{self, AuditError, AuditLog, encode_hex_lower};

/// Name of the per-run discovery and token file written inside `AdminConfig::dir`.
pub const ADDRESS_FILE: &str = "admin.json";

/// Maximum request payload size in bytes (64 KiB).
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Maximum reply payload size accepted by [`call`] (16 MiB).
pub const MAX_REPLY_BYTES: usize = 16 * 1024 * 1024;

/// Read deadline for an incoming admin request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Write deadline for an outgoing admin reply.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

const DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const DRAIN_LIMIT: u64 = 1024 * 1024;
const STALE_DIAL_TIMEOUT: Duration = Duration::from_secs(1);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const TOKEN_BYTES: usize = 32;
const DEFAULT_AUDIT_LIST_LIMIT: usize = 50;
const MAX_AUDIT_LIST_LIMIT: usize = 500;
const DEFAULT_ACTOR: &str = "admin";

/// Handler function signature for an admin act.
pub type ActFn = Arc<dyn Fn(&BTreeMap<String, String>) -> Result<Value, String> + Send + Sync>;

/// Redaction transform applied to raw request arguments before auditing and logging.
pub type RedactFn =
    Arc<dyn Fn(&BTreeMap<String, String>) -> BTreeMap<String, String> + Send + Sync>;

/// Pre-execution audit hook. Returning `Err` refuses the act without executing it.
pub type AuditHook =
    Arc<dyn Fn(&str, &str, &BTreeMap<String, String>) -> Result<(), String> + Send + Sync>;

/// Metadata for a single argument of an admin act.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ArgDoc {
    pub name: String,
    pub optional: bool,
    pub about: String,
}

/// Introspection metadata returned by [`AdminServer::acts`].
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ActDoc {
    pub name: String,
    pub about: String,
    pub audited: bool,
    pub args: Vec<ArgDoc>,
}

/// Configuration for [`AdminServer`].
pub struct AdminConfig {
    /// Directory where `admin.json` is written. Must exist.
    pub dir: PathBuf,
    /// Optional audit hook invoked before any audited act runs.
    pub audit: Option<AuditHook>,
}

impl AdminConfig {
    /// Builds a config writing `admin.json` into `dir` with no audit hook.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            audit: None,
        }
    }

    /// Attaches a fail-closed [`AuditLog`] as the pre-execution audit hook.
    pub fn with_audit_log(mut self, log: Arc<AuditLog>) -> Self {
        self.audit = Some(Arc::new(move |actor, act, fields| {
            log.append(actor, act, fields)
                .map(|_| ())
                .map_err(|err| err.to_string())
        }));
        self
    }

    /// Attaches a custom pre-execution audit hook.
    pub fn with_audit_hook(mut self, hook: AuditHook) -> Self {
        self.audit = Some(hook);
        self
    }
}

/// Wire reply returned for every valid TCP connection.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Reply {
    fn ok(result: Value) -> Self {
        Self {
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            result: None,
            error: Some(error.into()),
        }
    }
}

#[derive(Deserialize, Serialize)]
struct AddressFile {
    address: String,
    token: String,
}

/// Errors returned by [`call`] or [`AdminServer::start`].
#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("admin: no server is running")]
    NoServer,
    #[error("admin: the listener address {0} is not a loopback address")]
    NotLoopback(String),
    #[error("admin: another server is running at {0}")]
    AlreadyRunning(String),
    #[error("admin: the address file is damaged")]
    DamagedAddressFile,
    #[error("admin: the request is longer than {} KiB", MAX_REQUEST_BYTES / 1024)]
    RequestTooLong,
    #[error("admin: the reply is longer than {} MiB", MAX_REPLY_BYTES / (1024 * 1024))]
    ReplyTooLong,
    #[error("admin: token generation failed: {0}")]
    TokenGeneration(String),
    #[error("admin: {0}")]
    Remote(String),
    #[error("admin: {0}")]
    Io(#[from] io::Error),
}

struct ActHandler {
    name: String,
    act: ActFn,
    audited: bool,
    audit_args: Vec<String>,
    audit_redact: Option<RedactFn>,
    doc: Option<ActDoc>,
}

struct ServerState {
    audit: Option<AuditHook>,
    acts: RwLock<HashMap<String, Arc<ActHandler>>>,
    run_lock: Mutex<()>,
}

/// Loopback admin JSON server.
pub struct AdminServer {
    dir: PathBuf,
    state: Arc<ServerState>,
}

impl AdminServer {
    /// Creates a new server with no registered acts.
    pub fn new(cfg: AdminConfig) -> Self {
        Self {
            dir: cfg.dir,
            state: Arc::new(ServerState {
                audit: cfg.audit,
                acts: RwLock::new(HashMap::new()),
                run_lock: Mutex::new(()),
            }),
        }
    }

    /// Registers a read-only act that is not audited.
    pub fn handle(&self, name: impl Into<String>, act: ActFn) {
        self.register(ActHandler {
            name: name.into(),
            act,
            audited: false,
            audit_args: Vec::new(),
            audit_redact: None,
            doc: None,
        });
    }

    /// Registers a mutating act audited with the selected `audit_args` before running.
    pub fn handle_audited(&self, name: impl Into<String>, act: ActFn, audit_args: Vec<String>) {
        self.register(ActHandler {
            name: name.into(),
            act,
            audited: true,
            audit_args,
            audit_redact: None,
            doc: None,
        });
    }

    /// Registers a mutating act whose arguments pass through `redact` before
    /// being written to the audit hook or server log. The handler still receives
    /// the raw request arguments.
    pub fn handle_audited_redacted(
        &self,
        name: impl Into<String>,
        act: ActFn,
        redact: RedactFn,
        audit_args: Vec<String>,
    ) {
        self.register(ActHandler {
            name: name.into(),
            act,
            audited: true,
            audit_args,
            audit_redact: Some(redact),
            doc: None,
        });
    }

    /// Registers built-in read-only `audit.list`, `audit.head`, and `audit.verify`
    /// actions operating on `audit_path`.
    pub fn register_audit_acts(&self, audit_path: PathBuf) {
        let list_path = audit_path.clone();
        self.handle(
            "audit.list",
            Arc::new(move |args| {
                let after = match args.get("after") {
                    Some(raw) => raw
                        .trim()
                        .parse::<u64>()
                        .map_err(|_| format!("invalid after value: {raw:?}"))?,
                    None => 0,
                };
                let limit = match args.get("limit") {
                    Some(raw) => raw
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| format!("invalid limit value: {raw:?}"))?,
                    None => DEFAULT_AUDIT_LIST_LIMIT,
                };
                let limit = limit.clamp(1, MAX_AUDIT_LIST_LIMIT);
                match audit_log::recent(&list_path, after, limit) {
                    Ok(entries) => serde_json::to_value(serde_json::json!({ "entries": entries }))
                        .map_err(|err| err.to_string()),
                    Err(AuditError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
                        Ok(serde_json::json!({ "entries": [] }))
                    }
                    Err(err) => Err(err.to_string()),
                }
            }),
        );

        let head_path = audit_path.clone();
        self.handle(
            "audit.head",
            Arc::new(move |_args| {
                let head = audit_log::read_head(&head_path).map_err(|err| err.to_string())?;
                serde_json::to_value(head).map_err(|err| err.to_string())
            }),
        );

        self.handle(
            "audit.verify",
            Arc::new(move |_args| match audit_log::verify_file(&audit_path) {
                Ok(entries) => Ok(serde_json::json!({ "ok": true, "entries": entries })),
                Err(err) => Err(err.to_string()),
            }),
        );
    }

    /// Registers `switch.list`, `switch.get`, and audited `switch.set` acts
    /// backed by `switches` (OpenWatch `internal/switches/switches.go` contract).
    pub fn register_switch_acts(&self, switches: Arc<orpheus_core::SwitchSet>) {
        let list_store = Arc::clone(&switches);
        self.handle(
            "switch.list",
            Arc::new(move |_args| {
                Ok(serde_json::json!({
                    "switches": list_store.list(),
                    "generation": list_store.generation(),
                }))
            }),
        );

        let get_store = Arc::clone(&switches);
        self.handle(
            "switch.get",
            Arc::new(move |args| {
                let Some(name) = args
                    .get("name")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Err("missing switch name".to_owned());
                };
                if !get_store.is_registered(name) {
                    return Err(orpheus_core::SwitchError::Unknown(name.to_owned()).to_string());
                }
                let value = get_store.get(name);
                let set = value.is_some();
                Ok(serde_json::json!({
                    "name": name,
                    "value": value.unwrap_or_default(),
                    "set": set,
                    "generation": get_store.generation(),
                }))
            }),
        );

        self.handle_audited(
            "switch.set",
            Arc::new(move |args| {
                let Some(name) = args
                    .get("name")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                else {
                    return Err("missing switch name".to_owned());
                };
                let value = args.get("value").map_or("", String::as_str);
                switches.set(name, value).map_err(|err| err.to_string())?;
                Ok(serde_json::json!({
                    "ok": true,
                    "name": name,
                    "value": switches.lookup(name),
                    "generation": switches.generation(),
                }))
            }),
            vec!["name".to_owned(), "value".to_owned()],
        );
    }

    /// Registers documentation metadata for registered acts.
    pub fn describe(&self, docs: Vec<ActDoc>) -> Result<(), String> {
        let mut acts = self.state.acts.write().unwrap_or_else(|e| e.into_inner());
        for mut doc in docs {
            let Some(existing) = acts.get(&doc.name) else {
                return Err(format!(
                    "admin: the act {:?} is described but not registered",
                    doc.name
                ));
            };
            if existing.doc.is_some() {
                return Err(format!("admin: the act {:?} is described twice", doc.name));
            }
            if doc.about.is_empty() {
                return Err(format!(
                    "admin: the description of act {:?} is empty",
                    doc.name
                ));
            }
            doc.audited = existing.audited;
            let updated = ActHandler {
                name: existing.name.clone(),
                act: Arc::clone(&existing.act),
                audited: existing.audited,
                audit_args: existing.audit_args.clone(),
                audit_redact: existing.audit_redact.clone(),
                doc: Some(doc.clone()),
            };
            acts.insert(doc.name, Arc::new(updated));
        }
        Ok(())
    }

    /// Returns sorted metadata for all registered acts.
    pub fn acts(&self) -> Vec<ActDoc> {
        let acts = self.state.acts.read().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<ActDoc> = acts
            .values()
            .map(|h| {
                h.doc.clone().unwrap_or_else(|| ActDoc {
                    name: h.name.clone(),
                    about: String::new(),
                    audited: h.audited,
                    args: Vec::new(),
                })
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Executes a single act directly (serialized through the same mutex and
    /// audit hook as TCP requests).
    pub fn execute_act(&self, actor: &str, act: &str, args: &BTreeMap<String, String>) -> Reply {
        execute_act(&self.state, actor, act, args)
    }

    /// Binds to the default loopback ephemeral port (`127.0.0.1:0`) and starts serving.
    pub fn start_default(&self) -> Result<AdminHandle, AdminError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        self.start(listener)
    }

    /// Validates `listener` is loopback-only, writes `admin.json` with a fresh
    /// 64-hex token and owner-only permissions, and starts serving on a background
    /// thread.
    pub fn start(&self, listener: TcpListener) -> Result<AdminHandle, AdminError> {
        let addr = listener.local_addr()?;
        if !is_loopback_addr(addr) {
            return Err(AdminError::NotLoopback(addr.to_string()));
        }
        let here = addr.to_string();
        if let Ok(old) = read_address_file(&self.dir) {
            if old.address != here && address_answers(&old.address) {
                return Err(AdminError::AlreadyRunning(old.address));
            }
        }
        let token = generate_token()?;
        let token_path = self.dir.join(ADDRESS_FILE);
        let payload = AddressFile {
            address: here,
            token: token.clone(),
        };
        let mut bytes = serde_json::to_vec(&payload)
            .map_err(|err| AdminError::Io(io::Error::new(io::ErrorKind::InvalidData, err)))?;
        bytes.push(b'\n');
        write_owner_only_atomic(&self.dir, &token_path, &bytes)?;

        if let Err(err) = listener.set_nonblocking(true) {
            remove_address_file_if_matches(&token_path, &token);
            return Err(AdminError::Io(err));
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stop_worker = Arc::clone(&stop);
        let state = Arc::clone(&self.state);
        let token_worker = token.clone();
        let worker = thread::Builder::new()
            .name("orpheus-admin".to_owned())
            .spawn(move || serve_loop(listener, state, token_worker, stop_worker))
            .map_err(|err| {
                remove_address_file_if_matches(&token_path, &token);
                AdminError::Io(err)
            })?;

        orpheus_core::log_info!("admin", "listening on {addr}");
        Ok(AdminHandle {
            addr,
            token_path,
            token,
            stop,
            worker: Some(worker),
        })
    }

    fn register(&self, handler: ActHandler) {
        assert!(!handler.name.is_empty(), "admin: act name cannot be empty");
        let mut acts = self.state.acts.write().unwrap_or_else(|e| e.into_inner());
        assert!(
            !acts.contains_key(&handler.name),
            "admin: act {:?} is registered twice",
            handler.name
        );
        acts.insert(handler.name.clone(), Arc::new(handler));
    }
}

/// Running handle for an [`AdminServer`]. Dropping it stops the server and
/// removes `admin.json` if it still belongs to this run.
pub struct AdminHandle {
    addr: SocketAddr,
    token_path: PathBuf,
    token: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AdminHandle {
    /// Returns the bound loopback socket address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the path to `admin.json`.
    pub fn address_file(&self) -> &Path {
        &self.token_path
    }

    /// Stops the listener, waits for in-flight connections, and removes `admin.json`
    /// if it still holds this server's token.
    pub fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.stop.store(true, Ordering::SeqCst);
            if let Ok(stream) = TcpStream::connect_timeout(&self.addr, STALE_DIAL_TIMEOUT) {
                if let Err(err) = stream.shutdown(Shutdown::Both) {
                    orpheus_core::log_warn!("admin", "wakeup shutdown warning: {err}");
                }
            }
            if let Err(_panic) = worker.join() {
                orpheus_core::log_warn!("admin", "admin listener thread panicked");
            }
            remove_address_file_if_matches(&self.token_path, &self.token);
        }
    }
}

impl Drop for AdminHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_loop(
    listener: TcpListener,
    state: Arc<ServerState>,
    token: String,
    stop: Arc<AtomicBool>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                if stop.load(Ordering::SeqCst) {
                    if let Err(err) = stream.shutdown(Shutdown::Both) {
                        orpheus_core::log_warn!("admin", "closing connection on stop: {err}");
                    }
                    break;
                }
                let state = Arc::clone(&state);
                let token = token.clone();
                let stop = Arc::clone(&stop);
                let spawned = thread::Builder::new()
                    .name("orpheus-admin-conn".to_owned())
                    .spawn(move || serve_conn(stream, &state, &token, &stop));
                match spawned {
                    Ok(handle) => workers.push(handle),
                    Err(err) => {
                        orpheus_core::log_warn!(
                            "admin",
                            "could not spawn connection thread: {err}"
                        );
                    }
                }
                workers.retain(|h| !h.is_finished());
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => {
                if !stop.load(Ordering::SeqCst) {
                    orpheus_core::log_warn!("admin", "accept error: {err}");
                }
                break;
            }
        }
    }
    for handle in workers {
        if let Err(_panic) = handle.join() {
            orpheus_core::log_warn!("admin", "admin connection thread panicked");
        }
    }
}

fn serve_conn(mut stream: TcpStream, state: &ServerState, token: &str, stop: &AtomicBool) {
    if let Err(err) = stream.set_nonblocking(false) {
        orpheus_core::log_warn!("admin", "failed to switch socket to blocking mode: {err}");
        return;
    }
    if let Err(err) = stream.set_read_timeout(Some(READ_TIMEOUT)) {
        orpheus_core::log_warn!("admin", "failed to set read timeout: {err}");
        return;
    }
    if let Err(err) = stream.set_write_timeout(Some(WRITE_TIMEOUT)) {
        orpheus_core::log_warn!("admin", "failed to set write timeout: {err}");
        return;
    }
    let Some(reply) = respond(&mut stream, state, token, stop) else {
        return;
    };
    let mut out = match serde_json::to_vec(&reply) {
        Ok(bytes) => bytes,
        Err(err) => {
            orpheus_core::log_warn!("admin", "failed to encode reply: {err}");
            return;
        }
    };
    out.push(b'\n');
    if let Err(err) = stream.write_all(&out) {
        orpheus_core::log_warn!("admin", "failed to write reply: {err}");
        return;
    }
    if let Err(err) = stream.flush() {
        orpheus_core::log_warn!("admin", "failed to flush reply: {err}");
        return;
    }
    finish_conn(&mut stream);
}

enum ParseError {
    TooLong,
    Empty,
}

struct ParsedRequest {
    token: String,
    act: String,
    args: BTreeMap<String, String>,
}

fn respond(
    stream: &mut TcpStream,
    state: &ServerState,
    expected_token: &str,
    stop: &AtomicBool,
) -> Option<Reply> {
    let raw = match read_request_bounded(stream, MAX_REQUEST_BYTES) {
        Ok(bytes) => bytes,
        Err(ParseError::TooLong) => return Some(Reply::err("the request is too long")),
        Err(ParseError::Empty) => return None,
    };
    let req = match parse_request(&raw) {
        Ok(r) => r,
        Err(()) => return Some(Reply::err("the request is not valid")),
    };
    if !constant_time_eq(req.token.as_bytes(), expected_token.as_bytes()) {
        let peer = stream
            .peer_addr()
            .map_or_else(|_| "unknown".to_owned(), |a| a.to_string());
        orpheus_core::log_warn!("admin", "a request with a wrong token from {peer}");
        return Some(Reply::err("refused"));
    }
    if stop.load(Ordering::SeqCst) {
        return Some(Reply::err("the server is stopping"));
    }
    Some(execute_act(state, DEFAULT_ACTOR, &req.act, &req.args))
}

fn read_request_bounded(reader: &mut impl Read, limit: usize) -> Result<Vec<u8>, ParseError> {
    let mut out = Vec::with_capacity(512);
    let mut chunk = [0u8; 4096];
    loop {
        let max_read = (limit + 1).saturating_sub(out.len()).min(chunk.len());
        if max_read == 0 {
            return Err(ParseError::TooLong);
        }
        match reader.read(&mut chunk[..max_read]) {
            Ok(0) => {
                if out.is_empty() {
                    return Err(ParseError::Empty);
                }
                return Ok(out);
            }
            Ok(n) => {
                let slice = &chunk[..n];
                if let Some(pos) = slice.iter().position(|&b| b == b'\n') {
                    out.extend_from_slice(&slice[..pos]);
                    if out.len() > limit {
                        return Err(ParseError::TooLong);
                    }
                    if out.iter().all(u8::is_ascii_whitespace) {
                        return Err(ParseError::Empty);
                    }
                    return Ok(out);
                }
                out.extend_from_slice(slice);
                if out.len() > limit {
                    return Err(ParseError::TooLong);
                }
            }
            Err(err)
                if err.kind() == io::ErrorKind::WouldBlock
                    || err.kind() == io::ErrorKind::TimedOut =>
            {
                return Err(ParseError::Empty);
            }
            Err(_) => return Err(ParseError::Empty),
        }
    }
}

fn parse_request(raw: &[u8]) -> Result<ParsedRequest, ()> {
    let val: Value = serde_json::from_slice(raw).map_err(|_| ())?;
    let obj = val.as_object().ok_or(())?;
    let token = match obj.get("token") {
        Some(Value::String(s)) => s.clone(),
        None => String::new(),
        Some(_) => return Err(()),
    };
    let act = match obj.get("act") {
        Some(Value::String(s)) => s.clone(),
        None => String::new(),
        Some(_) => return Err(()),
    };
    let mut args = BTreeMap::new();
    if let Some(args_val) = obj.get("args") {
        match args_val {
            Value::Null => {}
            Value::Object(map) => {
                for (k, v) in map {
                    let s = v.as_str().ok_or(())?;
                    args.insert(k.clone(), s.to_owned());
                }
            }
            _ => return Err(()),
        }
    }
    Ok(ParsedRequest { token, act, args })
}

fn execute_act(
    state: &ServerState,
    actor: &str,
    act_name: &str,
    args: &BTreeMap<String, String>,
) -> Reply {
    let handler = {
        let acts = state.acts.read().unwrap_or_else(|e| e.into_inner());
        acts.get(act_name).cloned()
    };
    let Some(handler) = handler else {
        return Reply::err(format!("no such act: {act_name:?}"));
    };
    let _serial = state.run_lock.lock().unwrap_or_else(|e| e.into_inner());
    let result = catch_unwind(AssertUnwindSafe(|| {
        let audit_view = match &handler.audit_redact {
            Some(redact) => redact(args),
            None => args.clone(),
        };
        let picked = pick_args(&audit_view, &handler.audit_args);
        if handler.audited {
            if let Some(audit) = &state.audit {
                if let Err(err) = audit(actor, &handler.name, &picked) {
                    let msg = format!("the audit log refused the act: {err}");
                    orpheus_core::log_warn!("admin", "{} failed: {msg}", handler.name);
                    return Reply::err(msg);
                }
            }
        }
        match (handler.act)(args) {
            Ok(value) => {
                if handler.audited {
                    let formatted = format_audited_args(&audit_view, &handler.audit_args);
                    orpheus_core::log_info!("admin", "{} done{formatted}", handler.name);
                }
                Reply::ok(value)
            }
            Err(err) => {
                orpheus_core::log_warn!("admin", "{} failed: {err}", handler.name);
                Reply::err(err)
            }
        }
    }));
    match result {
        Ok(reply) => reply,
        Err(_) => {
            orpheus_core::log_warn!("admin", "{} panicked", handler.name);
            Reply::err("the act failed")
        }
    }
}

fn pick_args(args: &BTreeMap<String, String>, names: &[String]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for name in names {
        if let Some(val) = args.get(name) {
            out.insert(name.clone(), val.clone());
        }
    }
    out
}

fn format_audited_args(args: &BTreeMap<String, String>, names: &[String]) -> String {
    use fmt::Write;
    let mut out = String::new();
    for name in names {
        if let Some(val) = args.get(name) {
            if let Err(err) = write!(&mut out, " {name}={val:?}") {
                orpheus_core::log_warn!("admin", "format_audited_args error: {err}");
            }
        }
    }
    out
}

fn finish_conn(stream: &mut TcpStream) {
    if let Err(err) = stream.shutdown(Shutdown::Write) {
        orpheus_core::log_warn!("admin", "shutdown write warning: {err}");
    }
    if let Err(err) = stream.set_read_timeout(Some(DRAIN_TIMEOUT)) {
        orpheus_core::log_warn!("admin", "drain timeout warning: {err}");
        return;
    }
    let mut sink = io::sink();
    let mut limited = stream.take(DRAIN_LIMIT);
    if io::copy(&mut limited, &mut sink).is_err() {
        // Peer reset or timed out while draining; safe to close.
    }
}

fn generate_token() -> Result<String, AdminError> {
    let mut buf = [0u8; TOKEN_BYTES];
    getrandom::fill(&mut buf).map_err(|err| AdminError::TokenGeneration(err.to_string()))?;
    Ok(encode_hex_lower(&buf))
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len = a.len().max(b.len());
    let mut diff: u8 = u8::from(a.len() != b.len());
    for i in 0..len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= ab ^ bb;
    }
    diff == 0
}

fn is_loopback_addr(addr: SocketAddr) -> bool {
    addr.ip().to_canonical().is_loopback()
}

fn is_loopback_str(addr: &str) -> bool {
    addr.parse::<SocketAddr>().is_ok_and(is_loopback_addr)
}

fn address_answers(addr: &str) -> bool {
    let Ok(parsed) = addr.parse::<SocketAddr>() else {
        return false;
    };
    if !is_loopback_addr(parsed) {
        return false;
    }
    TcpStream::connect_timeout(&parsed, STALE_DIAL_TIMEOUT).is_ok()
}

fn read_address_file(dir: &Path) -> Result<AddressFile, AdminError> {
    let raw = fs::read(dir.join(ADDRESS_FILE))?;
    serde_json::from_slice(&raw).map_err(|_| AdminError::DamagedAddressFile)
}

fn write_owner_only_atomic(dir: &Path, target: &Path, data: &[u8]) -> Result<(), AdminError> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    set_owner_only_permissions(tmp.as_file())?;
    tmp.as_file_mut().write_all(data)?;
    tmp.as_file_mut().sync_all()?;
    tmp.persist(target).map_err(|e| AdminError::Io(e.error))?;
    Ok(())
}

#[cfg(unix)]
fn set_owner_only_permissions(file: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn set_owner_only_permissions(_file: &File) -> io::Result<()> {
    // On Windows, temp files inherit the user profile/dir ACL; owner-only POSIX
    // mode bits do not exist.
    Ok(())
}

fn remove_address_file_if_matches(path: &Path, expected_token: &str) {
    let Some(dir) = path.parent() else {
        return;
    };
    let Ok(file) = read_address_file(dir) else {
        return;
    };
    if !constant_time_eq(file.token.as_bytes(), expected_token.as_bytes()) {
        return;
    }
    if let Err(err) = fs::remove_file(path) {
        if err.kind() != io::ErrorKind::NotFound {
            orpheus_core::log_warn!("admin", "could not remove the address file: {err}");
        }
    }
}

/// Sends one admin request to the server advertised by `dir/admin.json`.
pub fn call(
    dir: &Path,
    act: &str,
    args: Option<&BTreeMap<String, String>>,
) -> Result<Value, AdminError> {
    let file = match read_address_file(dir) {
        Ok(f) => f,
        Err(AdminError::Io(err)) if err.kind() == io::ErrorKind::NotFound => {
            return Err(AdminError::NoServer);
        }
        Err(err) => return Err(err),
    };
    if !is_loopback_str(&file.address) {
        return Err(AdminError::NotLoopback(file.address));
    }
    let addr: SocketAddr = file
        .address
        .parse()
        .map_err(|_| AdminError::NotLoopback(file.address.clone()))?;
    let mut obj = Map::new();
    obj.insert("token".to_owned(), Value::String(file.token));
    obj.insert("act".to_owned(), Value::String(act.to_owned()));
    if let Some(args) = args {
        let args_obj: Map<String, Value> = args
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        obj.insert("args".to_owned(), Value::Object(args_obj));
    }
    let mut body = serde_json::to_vec(&Value::Object(obj))
        .map_err(|err| AdminError::Io(io::Error::new(io::ErrorKind::InvalidData, err)))?;
    if body.len() > MAX_REQUEST_BYTES {
        return Err(AdminError::RequestTooLong);
    }
    body.push(b'\n');

    let deadline = Instant::now() + CALL_TIMEOUT;
    let mut stream =
        TcpStream::connect_timeout(&addr, DIAL_TIMEOUT).map_err(|_| AdminError::NoServer)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    stream.set_read_timeout(Some(remaining))?;
    stream.set_write_timeout(Some(remaining))?;
    stream.write_all(&body)?;
    stream.flush()?;

    let mut limited = (&stream).take((MAX_REPLY_BYTES + 1) as u64);
    let mut reply_bytes = Vec::new();
    limited.read_to_end(&mut reply_bytes)?;
    if reply_bytes.len() > MAX_REPLY_BYTES {
        return Err(AdminError::ReplyTooLong);
    }
    if reply_bytes.is_empty() {
        return Err(AdminError::Remote(
            "the server closed the connection without a reply".to_owned(),
        ));
    }
    let reply: Reply = serde_json::from_slice(&reply_bytes)
        .map_err(|err| AdminError::Remote(format!("invalid reply JSON: {err}")))?;
    if !reply.ok {
        return Err(AdminError::Remote(
            reply
                .error
                .unwrap_or_else(|| "the request failed".to_owned()),
        ));
    }
    Ok(reply.result.unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn send_raw(addr: SocketAddr, payload: &[u8]) -> Reply {
        let mut stream = TcpStream::connect(addr).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        stream.write_all(payload).expect("write");
        stream.flush().expect("flush");
        stream.shutdown(Shutdown::Write).expect("shutdown write");
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).expect("read");
        serde_json::from_slice(&buf).expect("reply json")
    }

    fn read_token(dir: &Path) -> String {
        read_address_file(dir).expect("admin.json").token
    }

    #[test]
    fn rejects_wrong_token_non_string_args_and_oversized_payload_without_executing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);

        let server = AdminServer::new(AdminConfig::new(dir.path()));
        server.handle(
            "ping",
            Arc::new(move |_args| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!({ "pong": true }))
            }),
        );
        let mut handle = server.start_default().expect("start");
        let token = read_token(dir.path());
        assert_eq!(token.len(), 64);

        // Wrong token
        let wrong = serde_json::json!({
            "token": "0".repeat(64),
            "act": "ping"
        });
        let r1 = send_raw(
            handle.addr(),
            serde_json::to_vec(&wrong).expect("json").as_slice(),
        );
        assert!(!r1.ok);
        assert_eq!(r1.error.as_deref(), Some("refused"));

        // Non-string arg
        let bad_arg = serde_json::json!({
            "token": token,
            "act": "ping",
            "args": { "count": 42 }
        });
        let r2 = send_raw(
            handle.addr(),
            serde_json::to_vec(&bad_arg).expect("json").as_slice(),
        );
        assert!(!r2.ok);
        assert_eq!(r2.error.as_deref(), Some("the request is not valid"));

        // > 64 KiB payload
        let huge = vec![b'a'; MAX_REQUEST_BYTES + 16];
        let r3 = send_raw(handle.addr(), &huge);
        assert!(!r3.ok);
        assert_eq!(r3.error.as_deref(), Some("the request is too long"));

        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Valid call succeeds
        let ok = call(dir.path(), "ping", None).expect("call ping");
        assert_eq!(ok["pong"], true);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let addr_file = handle.address_file().to_path_buf();
        assert!(addr_file.exists());
        handle.stop();
        assert!(!addr_file.exists());
    }

    #[test]
    fn audited_act_is_fail_closed_on_audit_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let executed = Arc::new(AtomicUsize::new(0));
        let exec_ref = Arc::clone(&executed);
        let cfg = AdminConfig::new(dir.path())
            .with_audit_hook(Arc::new(|_actor, _act, _args| Err("disk full".to_owned())));
        let server = AdminServer::new(cfg);
        server.handle_audited(
            "mutate",
            Arc::new(move |_args| {
                exec_ref.fetch_add(1, Ordering::SeqCst);
                Ok(serde_json::json!("done"))
            }),
            vec!["id".to_owned()],
        );
        let mut handle = server.start_default().expect("start");
        let mut args = BTreeMap::new();
        args.insert("id".to_owned(), "42".to_owned());
        let err = call(dir.path(), "mutate", Some(&args)).expect_err("must fail closed");
        assert!(err.to_string().contains("the audit log refused the act"));
        assert_eq!(executed.load(Ordering::SeqCst), 0);
        handle.stop();
    }

    #[test]
    fn redacted_handler_strips_secrets_for_audit_but_passes_raw_to_act() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit_path = dir.path().join("audit.log");
        let log = Arc::new(AuditLog::open(&audit_path).expect("open audit"));
        let received_secret = Arc::new(Mutex::new(String::new()));
        let recv_ref = Arc::clone(&received_secret);

        let cfg = AdminConfig::new(dir.path()).with_audit_log(Arc::clone(&log));
        let server = AdminServer::new(cfg);
        server.handle_audited_redacted(
            "account.create",
            Arc::new(move |args| {
                *recv_ref.lock().unwrap_or_else(|e| e.into_inner()) =
                    args.get("token").cloned().unwrap_or_default();
                Ok(serde_json::json!({ "created": true }))
            }),
            Arc::new(|args| {
                let mut out = args.clone();
                out.remove("token");
                out.insert("note".to_owned(), "redacted".to_owned());
                out
            }),
            vec!["name".to_owned(), "note".to_owned()],
        );
        server.register_audit_acts(audit_path.clone());

        let mut handle = server.start_default().expect("start");
        let mut args = BTreeMap::new();
        args.insert("name".to_owned(), "alpha".to_owned());
        args.insert("token".to_owned(), "super-secret-value".to_owned());
        let res = call(dir.path(), "account.create", Some(&args)).expect("create");
        assert_eq!(res["created"], true);
        assert_eq!(
            *received_secret.lock().unwrap_or_else(|e| e.into_inner()),
            "super-secret-value"
        );

        let list = call(dir.path(), "audit.list", None).expect("audit.list");
        let entries = list["entries"].as_array().expect("entries array");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["act"], "account.create");
        assert_eq!(entries[0]["fields"]["name"], "alpha");
        assert_eq!(entries[0]["fields"]["note"], "redacted");
        assert!(entries[0]["fields"].get("token").is_none());

        let head = call(dir.path(), "audit.head", None).expect("audit.head");
        assert_eq!(head["seq"], 1);

        let verified = call(dir.path(), "audit.verify", None).expect("audit.verify");
        assert_eq!(verified["ok"], true);
        assert_eq!(verified["entries"], 1);

        handle.stop();
        log.close();
    }

    #[test]
    fn non_loopback_listener_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = TcpListener::bind("0.0.0.0:0").expect("bind wildcard");
        let server = AdminServer::new(AdminConfig::new(dir.path()));
        assert!(matches!(
            server.start(listener),
            Err(AdminError::NotLoopback(_))
        ));
    }

    #[test]
    fn constant_time_eq_checks_content_and_length() {
        assert!(constant_time_eq(b"abcdef", b"abcdef"));
        assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
        assert!(!constant_time_eq(b"abcdef", b"abcde"));
        assert!(constant_time_eq(b"", b""));
    }

    #[test]
    fn switch_acts_list_get_set_reset_and_audit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audit_path = dir.path().join("audit.log");
        let log = Arc::new(AuditLog::open(&audit_path).expect("open audit"));
        let switches = Arc::new(orpheus_core::SwitchSet::with_descriptors([
            orpheus_core::SwitchDescriptor::new("zeta", "last", ""),
            orpheus_core::SwitchDescriptor::new("alpha", "first", "off"),
        ]));
        let cfg = AdminConfig::new(dir.path()).with_audit_log(Arc::clone(&log));
        let server = AdminServer::new(cfg);
        server.register_switch_acts(Arc::clone(&switches));
        server.register_audit_acts(audit_path);

        let mut handle = server.start_default().expect("start");

        let list = call(dir.path(), "switch.list", None).expect("switch.list");
        let entries = list["switches"].as_array().expect("switches array");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["name"], "alpha");
        assert_eq!(entries[1]["name"], "zeta");

        let mut set_args = BTreeMap::new();
        set_args.insert("name".to_owned(), "alpha".to_owned());
        set_args.insert("value".to_owned(), "on".to_owned());
        let set_res = call(dir.path(), "switch.set", Some(&set_args)).expect("switch.set");
        assert_eq!(set_res["ok"], true);
        assert_eq!(set_res["value"], "on");

        let mut get_args = BTreeMap::new();
        get_args.insert("name".to_owned(), "alpha".to_owned());
        let get_res = call(dir.path(), "switch.get", Some(&get_args)).expect("switch.get");
        assert_eq!(get_res["set"], true);
        assert_eq!(get_res["value"], "on");

        let mut bad_args = BTreeMap::new();
        bad_args.insert("name".to_owned(), "missing".to_owned());
        bad_args.insert("value".to_owned(), "1".to_owned());
        let err = call(dir.path(), "switch.set", Some(&bad_args)).expect_err("unknown must fail");
        assert!(err.to_string().contains("no such switch"));

        let mut reset_args = BTreeMap::new();
        reset_args.insert("name".to_owned(), "alpha".to_owned());
        reset_args.insert("value".to_owned(), String::new());
        let reset_res = call(dir.path(), "switch.set", Some(&reset_args)).expect("switch.set");
        assert_eq!(reset_res["value"], "");
        assert_eq!(switches.get("alpha"), None);

        handle.stop();
        log.close();
    }
}
