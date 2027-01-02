//! In-process crash dump and hang watchdog for `owwfd_relay.dll` (F-X09).
//!
//! # Provenance
//! Adapted from OpenWatch `dll/crashdump.cpp` (`Arm`, `InstallFilter`,
//! `StartWatchdog`, `Keep`, `LogKept`, `TagPath`, `DumpPath`, `Watchdog`,
//! `Filter`) under **OpenWatch Snapshot License 1.0**, commit `45b5c2ce`.
//!
//! # Storage & Privacy Policy
//! All minidumps are written strictly **locally** beside the session log file
//! (e.g., `wfd.log` -> `wfd-crash-fatal.dmp`, `wfd-hang.dmp`,
//! `wfd-crash-1.dmp`). Zero remote uploads are performed, and
//! `MiniDumpWithFullMemory` is intentionally excluded so dumps remain compact
//! (threads, stacks, modules, data segments, handles, and indirectly
//! referenced memory — never the full game heap).
//!
//! # Portability
//! Policy constants, exception classification, dump path formatting, the
//! lock-free exception ring, and the hang-watchdog state machine are 100% safe
//! Rust and unit-testable on all targets. The Win32 / `dbghelp.dll`
//! `MiniDumpWriteDump` backend is quarantined in `#[cfg(windows)] mod win32`.

use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

/// SetThreadName exception raised during normal execution.
pub const EXCEPTION_SET_THREAD_NAME: u32 = 0x406D_1388;
/// `DBG_PRINTEXCEPTION_C` raised by `OutputDebugStringA`.
pub const EXCEPTION_DBG_PRINT_C: u32 = 0x4001_0006;
/// `DBG_PRINTEXCEPTION_WIDE_C` raised by `OutputDebugStringW`.
pub const EXCEPTION_DBG_PRINT_WIDE_C: u32 = 0x4001_000A;
/// `DBG_CONTROL_C` console control signal.
pub const EXCEPTION_DBG_CONTROL_C: u32 = 0x4001_0005;
/// `EXCEPTION_ACCESS_VIOLATION` NTSTATUS code.
pub const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;

/// NTSTATUS error severity mask (`(code & 0xC000_0000) == 0xC000_0000`).
pub const NTSTATUS_ERROR_MASK: u32 = 0xC000_0000;

/// Maximum number of recent non-informational exceptions retained in the ring.
pub const KEPT_EXCEPTIONS: usize = 8;

/// Maximum number of manual / on-demand minidumps written per process.
pub const MAX_MANUAL_DUMPS: u32 = 4;

/// Compact `MINIDUMP_TYPE` bitmask matching OpenWatch `kDumpType`.
///
/// Includes threads, stacks, modules, module data segments, handles, and
/// indirectly referenced memory. Deliberately omits `MiniDumpWithFullMemory`
/// (`0x0002`) so dumps stay well under a gigabyte and never capture full heap.
pub const MINIDUMP_TYPE_WITH_DATA_SEGS: u32 = 0x0000_0001;
pub const MINIDUMP_TYPE_WITH_FULL_MEMORY: u32 = 0x0000_0002;
pub const MINIDUMP_TYPE_WITH_HANDLE_DATA: u32 = 0x0000_0004;
pub const MINIDUMP_TYPE_WITH_UNLOADED_MODULES: u32 = 0x0000_0020;
pub const MINIDUMP_TYPE_WITH_INDIRECTLY_REFERENCED_MEMORY: u32 = 0x0000_0040;
pub const MINIDUMP_TYPE_WITH_PROCESS_THREAD_DATA: u32 = 0x0000_0100;
pub const MINIDUMP_TYPE_WITH_FULL_MEMORY_INFO: u32 = 0x0000_0800;
pub const MINIDUMP_TYPE_WITH_THREAD_INFO: u32 = 0x0000_1000;

/// Composite compact dump type flags passed to `MiniDumpWriteDump`.
pub const COMPACT_MINIDUMP_TYPE: u32 = MINIDUMP_TYPE_WITH_DATA_SEGS
    | MINIDUMP_TYPE_WITH_INDIRECTLY_REFERENCED_MEMORY
    | MINIDUMP_TYPE_WITH_THREAD_INFO
    | MINIDUMP_TYPE_WITH_UNLOADED_MODULES
    | MINIDUMP_TYPE_WITH_PROCESS_THREAD_DATA
    | MINIDUMP_TYPE_WITH_HANDLE_DATA
    | MINIDUMP_TYPE_WITH_FULL_MEMORY_INFO;

/// Default hang-watchdog poll interval in milliseconds.
pub const WATCHDOG_POLL_INTERVAL_MS: u32 = 1_000;

/// Tag used for fatal unhandled-exception minidumps (`...-crash-fatal.dmp`).
pub const FATAL_DUMP_TAG: &str = "crash-fatal";
/// Tag used for hang-watchdog minidumps (`...-hang.dmp`).
pub const HANG_DUMP_TAG: &str = "hang";

/// Returns `true` for informational exception codes raised during normal
/// execution (thread naming, debug output strings, Ctrl+C) that should be
/// ignored by the first-chance exception ring.
pub const fn is_informational_exception(code: u32) -> bool {
    matches!(
        code,
        EXCEPTION_SET_THREAD_NAME
            | EXCEPTION_DBG_PRINT_C
            | EXCEPTION_DBG_PRINT_WIDE_C
            | EXCEPTION_DBG_CONTROL_C
    )
}

/// Returns `true` when `code` has NTSTATUS error severity
/// (`(code & 0xC000_0000) == 0xC000_0000`).
pub const fn is_error_severity_exception(code: u32) -> bool {
    (code & NTSTATUS_ERROR_MASK) == NTSTATUS_ERROR_MASK
}

/// Strip a trailing `.log` extension (ASCII case-insensitive) from the file
/// name of `log_path` and append `-{tag}.dmp` in the same directory.
///
/// Returns `None` if `log_path` has no file name or `tag` is empty / contains
/// path separators.
pub fn dump_path_with_tag(log_path: &Path, tag: &str) -> Option<PathBuf> {
    if tag.is_empty() || tag.contains(['/', '\\']) {
        return None;
    }
    let file_name = log_path.file_name()?.to_str()?;
    if file_name.is_empty() {
        return None;
    }
    let stem = strip_log_ext_ci(file_name);
    if stem.is_empty() {
        return None;
    }
    let dump_name = format!("{stem}-{tag}.dmp");
    match log_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Some(parent.join(dump_name)),
        _ => Some(PathBuf::from(dump_name)),
    }
}

/// Format the local fatal crash dump path (`<log-stem>-crash-fatal.dmp`).
pub fn fatal_dump_path(log_path: &Path) -> Option<PathBuf> {
    dump_path_with_tag(log_path, FATAL_DUMP_TAG)
}

/// Format the local hang watchdog dump path (`<log-stem>-hang.dmp`).
pub fn hang_dump_path(log_path: &Path) -> Option<PathBuf> {
    dump_path_with_tag(log_path, HANG_DUMP_TAG)
}

/// Format a numbered local crash dump path (`<log-stem>-crash-{n}.dmp`).
pub fn numbered_dump_path(log_path: &Path, n: u32) -> Option<PathBuf> {
    dump_path_with_tag(log_path, &format!("crash-{n}"))
}

fn strip_log_ext_ci(name: &str) -> &str {
    if name.len() > 4 && name[name.len() - 4..].eq_ignore_ascii_case(".log") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

/// Portable summary of a single captured exception record.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExceptionRecordSummary {
    pub code: u32,
    pub address: u64,
    pub thread_id: u32,
    pub access_kind: u64,
    pub access_address: u64,
    pub num_params: u32,
}

/// Format an exception summary line, matching OpenWatch's access-violation
/// detail layout (`read` / `write` / `execute` / `access`).
pub fn format_exception_summary(rec: &ExceptionRecordSummary, location: &str) -> String {
    if rec.code == EXCEPTION_ACCESS_VIOLATION && rec.num_params >= 2 {
        let kind = match rec.access_kind {
            0 => "read",
            1 => "write",
            8 => "execute",
            _ => "access",
        };
        format!(
            "0x{:08X} at {location}, thread {}, {kind} of 0x{:x}",
            rec.code, rec.thread_id, rec.access_address
        )
    } else {
        format!("0x{:08X} at {location}, thread {}", rec.code, rec.thread_id)
    }
}

struct KeptSlot {
    /// Sequence number (`n + 1`) when populated; `0` while empty or writing.
    seq: AtomicU32,
    code: AtomicU32,
    thread_id: AtomicU32,
    address: AtomicU64,
    access_kind: AtomicU64,
    access_address: AtomicU64,
    num_params: AtomicU32,
}

impl KeptSlot {
    const fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            code: AtomicU32::new(0),
            thread_id: AtomicU32::new(0),
            address: AtomicU64::new(0),
            access_kind: AtomicU64::new(0),
            access_address: AtomicU64::new(0),
            num_params: AtomicU32::new(0),
        }
    }
}

/// Lock-free fixed-size ring retaining the last [`KEPT_EXCEPTIONS`]
/// non-informational first-chance exceptions.
///
/// Uses sequence re-verification so concurrent VEH writers and dump readers
/// cannot observe torn records, matching OpenWatch's `Keep` / `LogKept`
/// protocol in pure safe Rust.
pub struct ExceptionRing {
    next: AtomicU32,
    slots: [KeptSlot; KEPT_EXCEPTIONS],
}

impl ExceptionRing {
    pub const fn new() -> Self {
        Self {
            next: AtomicU32::new(0),
            slots: [
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
                KeptSlot::new(),
            ],
        }
    }

    /// Record an exception if it is not informational. Returns `true` when
    /// stored, `false` when filtered out.
    pub fn record(&self, rec: ExceptionRecordSummary) -> bool {
        if is_informational_exception(rec.code) {
            return false;
        }
        let n = self.next.fetch_add(1, Ordering::AcqRel);
        let slot = &self.slots[(n as usize) % KEPT_EXCEPTIONS];
        slot.seq.store(0, Ordering::Release);
        slot.code.store(rec.code, Ordering::Relaxed);
        slot.thread_id.store(rec.thread_id, Ordering::Relaxed);
        slot.address.store(rec.address, Ordering::Relaxed);
        slot.access_kind.store(rec.access_kind, Ordering::Relaxed);
        slot.access_address
            .store(rec.access_address, Ordering::Relaxed);
        slot.num_params.store(rec.num_params, Ordering::Relaxed);
        slot.seq.store(n.wrapping_add(1), Ordering::Release);
        true
    }

    /// Snapshot retained exceptions from newest to oldest, skipping any slot
    /// invalidated by a concurrent writer.
    pub fn snapshot_recent(&self) -> Vec<ExceptionRecordSummary> {
        let last = self.next.load(Ordering::Acquire);
        let mut out = Vec::with_capacity(KEPT_EXCEPTIONS);
        for i in 0..KEPT_EXCEPTIONS {
            let offset = i as u32;
            if last <= offset {
                break;
            }
            let want = last - offset;
            let slot = &self.slots[((want - 1) as usize) % KEPT_EXCEPTIONS];
            if slot.seq.load(Ordering::Acquire) != want {
                continue;
            }
            let snap = ExceptionRecordSummary {
                code: slot.code.load(Ordering::Relaxed),
                thread_id: slot.thread_id.load(Ordering::Relaxed),
                address: slot.address.load(Ordering::Relaxed),
                access_kind: slot.access_kind.load(Ordering::Relaxed),
                access_address: slot.access_address.load(Ordering::Relaxed),
                num_params: slot.num_params.load(Ordering::Relaxed),
            };
            if slot.seq.load(Ordering::Acquire) != want {
                continue;
            }
            out.push(snap);
        }
        out
    }

    /// Return the newest retained exception with NTSTATUS error severity.
    pub fn newest_error(&self) -> Option<ExceptionRecordSummary> {
        self.snapshot_recent()
            .into_iter()
            .find(|rec| is_error_severity_exception(rec.code))
    }
}

impl Default for ExceptionRing {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of a single hang-watchdog probe against the game's top-level window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowProbe {
    /// No visible unowned window belongs to the current process yet.
    NoWindow,
    /// `SendMessageTimeoutW(WM_NULL)` succeeded within the configured timeout.
    Responsive,
    /// `SendMessageTimeoutW` failed with `ERROR_TIMEOUT`.
    TimedOut,
    /// `SendMessageTimeoutW` failed and `IsHungAppWindow` returned `true`.
    Hung,
    /// `SendMessageTimeoutW` failed for a non-hang error.
    OtherError,
}

/// Action taken by the hang watchdog after observing a [`WindowProbe`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchdogAction {
    /// Keep polling on the next tick.
    Continue,
    /// Write exactly one hang minidump and stop the watchdog thread.
    DumpAndStop,
}

/// Portable one-shot hang-watchdog state machine matching OpenWatch `Watchdog`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HangWatchdogState {
    timeout_ms: u32,
    dumped: bool,
}

impl HangWatchdogState {
    /// Create a new watchdog state for `timeout_ms`. Returns `None` if zero.
    pub const fn new(timeout_ms: u32) -> Option<Self> {
        if timeout_ms == 0 {
            return None;
        }
        Some(Self {
            timeout_ms,
            dumped: false,
        })
    }

    /// Configured responsiveness timeout in milliseconds.
    pub const fn timeout_ms(&self) -> u32 {
        self.timeout_ms
    }

    /// Whether the watchdog has already triggered its single hang dump.
    pub const fn has_dumped(&self) -> bool {
        self.dumped
    }

    /// Advance the state machine with the latest window probe result.
    pub fn on_probe(&mut self, probe: WindowProbe) -> WatchdogAction {
        if self.dumped {
            return WatchdogAction::Continue;
        }
        match probe {
            WindowProbe::TimedOut | WindowProbe::Hung => {
                self.dumped = true;
                WatchdogAction::DumpAndStop
            }
            WindowProbe::NoWindow | WindowProbe::Responsive | WindowProbe::OtherError => {
                WatchdogAction::Continue
            }
        }
    }
}

#[cfg(windows)]
pub use win32::{arm, install_filter, is_armed, start_watchdog, write_manual_dump};

#[cfg(windows)]
#[allow(unsafe_code)]
mod win32 {
    use std::{
        ffi::c_void,
        mem,
        os::windows::ffi::OsStrExt,
        path::{Path, PathBuf},
        ptr,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
        },
    };

    use super::{
        COMPACT_MINIDUMP_TYPE, ExceptionRecordSummary, HangWatchdogState, MAX_MANUAL_DUMPS,
        WATCHDOG_POLL_INTERVAL_MS, WatchdogAction, WindowProbe, fatal_dump_path, hang_dump_path,
        numbered_dump_path,
    };

    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const CREATE_ALWAYS: u32 = 2;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const INVALID_HANDLE_VALUE: *mut c_void = !0usize as *mut c_void;

    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const EXCEPTION_EXECUTE_HANDLER: i32 = 1;

    const WM_NULL: u32 = 0x0000;
    const SMTO_BLOCK: u32 = 0x0001;
    const SMTO_ABORTIFHUNG: u32 = 0x0002;
    const ERROR_TIMEOUT: u32 = 1460;
    const GW_OWNER: u32 = 4;

    #[repr(C)]
    struct ExceptionRecord {
        exception_code: u32,
        _exception_flags: u32,
        _exception_record: *mut ExceptionRecord,
        exception_address: *mut c_void,
        number_parameters: u32,
        exception_information: [usize; 15],
    }

    #[repr(C)]
    struct ExceptionPointers {
        exception_record: *mut ExceptionRecord,
        _context_record: *mut c_void,
    }

    // dbghelp.h packs MINIDUMP_EXCEPTION_INFORMATION at 4-byte alignment.
    #[repr(C, packed(4))]
    struct MiniDumpExceptionInformation {
        thread_id: u32,
        exception_pointers: *mut ExceptionPointers,
        client_pointers: i32,
    }

    type MiniDumpWriteDumpFn = unsafe extern "system" fn(
        h_process: *mut c_void,
        process_id: u32,
        h_file: *mut c_void,
        dump_type: u32,
        exception_param: *const MiniDumpExceptionInformation,
        user_stream_param: *const c_void,
        callback_param: *const c_void,
    ) -> i32;

    type VectoredExceptionHandler =
        Option<unsafe extern "system" fn(info: *mut ExceptionPointers) -> i32>;
    type TopLevelExceptionFilter =
        Option<unsafe extern "system" fn(info: *mut ExceptionPointers) -> i32>;

    #[repr(C)]
    struct FindWindowArg {
        pid: u32,
        found: *mut c_void,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn AddVectoredExceptionHandler(
            first: u32,
            handler: VectoredExceptionHandler,
        ) -> *mut c_void;
        fn SetUnhandledExceptionFilter(filter: TopLevelExceptionFilter) -> TopLevelExceptionFilter;
        fn CreateFileW(
            name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security: *mut c_void,
            creation_disposition: u32,
            flags_and_attributes: u32,
            template_file: *mut c_void,
        ) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetCurrentProcessId() -> u32;
        fn GetCurrentThreadId() -> u32;
        fn GetLastError() -> u32;
        fn SetLastError(err: u32);
        fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
        fn CreateThread(
            attrs: *mut c_void,
            stack_size: usize,
            start: unsafe extern "system" fn(*mut c_void) -> u32,
            param: *mut c_void,
            flags: u32,
            thread_id: *mut u32,
        ) -> *mut c_void;
        fn Sleep(ms: u32);
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn EnumWindows(
            cb: unsafe extern "system" fn(hwnd: *mut c_void, lparam: isize) -> i32,
            lparam: isize,
        ) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
        fn IsWindowVisible(hwnd: *mut c_void) -> i32;
        fn GetWindow(hwnd: *mut c_void, cmd: u32) -> *mut c_void;
        fn SendMessageTimeoutW(
            hwnd: *mut c_void,
            msg: u32,
            wparam: usize,
            lparam: isize,
            flags: u32,
            timeout: u32,
            result: *mut usize,
        ) -> isize;
        fn IsHungAppWindow(hwnd: *mut c_void) -> i32;
    }

    static ARMED: AtomicBool = AtomicBool::new(false);
    static FATAL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
    static DUMP_COUNT: AtomicU32 = AtomicU32::new(0);
    static WATCHDOG_TIMEOUT_MS: AtomicU32 = AtomicU32::new(0);
    static MINIDUMP_WRITE_FN: AtomicUsize = AtomicUsize::new(0);
    static LOG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
    static EXCEPTIONS: super::ExceptionRing = super::ExceptionRing::new();

    fn to_wide_null(path: &Path) -> Vec<u16> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide
    }

    fn current_log_path() -> Option<PathBuf> {
        LOG_PATH.lock().ok()?.clone()
    }

    fn load_minidump_fn() -> Option<MiniDumpWriteDumpFn> {
        let addr = MINIDUMP_WRITE_FN.load(Ordering::Acquire);
        if addr == 0 {
            return None;
        }
        // SAFETY: `MINIDUMP_WRITE_FN` is only populated from
        // `GetProcAddress(dbghelp, "MiniDumpWriteDump")` with matching ABI.
        let func: MiniDumpWriteDumpFn = unsafe { mem::transmute(addr) };
        Some(func)
    }

    unsafe fn write_minidump_file(
        file_path: &Path,
        exception_pointers: *mut ExceptionPointers,
        thread_id: u32,
    ) -> bool {
        let Some(write_fn) = load_minidump_fn() else {
            return false;
        };
        let wide = to_wide_null(file_path);
        let file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_WRITE,
                0,
                ptr::null_mut(),
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if file.is_null() || file == INVALID_HANDLE_VALUE {
            return false;
        }
        let info = MiniDumpExceptionInformation {
            thread_id,
            exception_pointers,
            client_pointers: 0,
        };
        let info_ptr = if exception_pointers.is_null() {
            ptr::null()
        } else {
            &info
        };
        let ok = unsafe {
            write_fn(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                file,
                COMPACT_MINIDUMP_TYPE,
                info_ptr,
                ptr::null(),
                ptr::null(),
            )
        };
        drop(unsafe { CloseHandle(file) });
        ok != 0
    }

    unsafe extern "system" fn keep_exception_veh(info: *mut ExceptionPointers) -> i32 {
        if info.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let record = unsafe { (*info).exception_record };
        if record.is_null() {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let r = unsafe { &*record };
        let summary = ExceptionRecordSummary {
            code: r.exception_code,
            address: r.exception_address as u64,
            thread_id: unsafe { GetCurrentThreadId() },
            access_kind: r.exception_information[0] as u64,
            access_address: r.exception_information[1] as u64,
            num_params: r.number_parameters,
        };
        drop(EXCEPTIONS.record(summary));
        EXCEPTION_CONTINUE_SEARCH
    }

    unsafe extern "system" fn unhandled_exception_filter(info: *mut ExceptionPointers) -> i32 {
        let code = if !info.is_null() {
            let record = unsafe { (*info).exception_record };
            if !record.is_null() {
                unsafe { (*record).exception_code }
            } else {
                0
            }
        } else {
            0
        };
        if ARMED.load(Ordering::Acquire) && !FATAL_IN_PROGRESS.swap(true, Ordering::AcqRel) {
            if let Some(log_path) = current_log_path() {
                if let Some(dump_path) = fatal_dump_path(&log_path) {
                    let tid = unsafe { GetCurrentThreadId() };
                    drop(unsafe { write_minidump_file(&dump_path, info, tid) });
                }
            }
        }
        let exit_code = if code == 0 { 1 } else { code };
        drop(unsafe { TerminateProcess(GetCurrentProcess(), exit_code) });
        EXCEPTION_EXECUTE_HANDLER
    }

    unsafe extern "system" fn find_game_window(hwnd: *mut c_void, lparam: isize) -> i32 {
        let arg = unsafe { &mut *(lparam as *mut FindWindowArg) };
        let mut pid = 0u32;
        drop(unsafe { GetWindowThreadProcessId(hwnd, &mut pid) });
        if pid != arg.pid
            || unsafe { IsWindowVisible(hwnd) } == 0
            || !unsafe { GetWindow(hwnd, GW_OWNER) }.is_null()
        {
            return 1;
        }
        arg.found = hwnd;
        0
    }

    unsafe extern "system" fn watchdog_thread(_param: *mut c_void) -> u32 {
        let timeout_ms = WATCHDOG_TIMEOUT_MS.load(Ordering::Acquire);
        let Some(mut state) = HangWatchdogState::new(timeout_ms) else {
            return 0;
        };
        loop {
            unsafe { Sleep(WATCHDOG_POLL_INTERVAL_MS) };
            let mut find = FindWindowArg {
                pid: unsafe { GetCurrentProcessId() },
                found: ptr::null_mut(),
            };
            drop(unsafe {
                EnumWindows(find_game_window, (&mut find as *mut FindWindowArg) as isize)
            });
            let probe = if find.found.is_null() {
                WindowProbe::NoWindow
            } else {
                let mut answer = 0usize;
                unsafe { SetLastError(0) };
                let ok = unsafe {
                    SendMessageTimeoutW(
                        find.found,
                        WM_NULL,
                        0,
                        0,
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        state.timeout_ms(),
                        &mut answer,
                    )
                };
                if ok != 0 {
                    WindowProbe::Responsive
                } else if unsafe { GetLastError() } == ERROR_TIMEOUT {
                    WindowProbe::TimedOut
                } else if unsafe { IsHungAppWindow(find.found) } != 0 {
                    WindowProbe::Hung
                } else {
                    WindowProbe::OtherError
                }
            };
            if state.on_probe(probe) == WatchdogAction::DumpAndStop {
                if let Some(log_path) = current_log_path() {
                    if let Some(dump_path) = hang_dump_path(&log_path) {
                        drop(unsafe { write_minidump_file(&dump_path, ptr::null_mut(), 0) });
                    }
                }
                return 0;
            }
        }
    }

    /// Returns `true` once [`arm`] has loaded `dbghelp.dll` and registered the
    /// first-chance vectored exception handler.
    pub fn is_armed() -> bool {
        ARMED.load(Ordering::Acquire)
    }

    /// Load `dbghelp.dll` from `System32`, resolve `MiniDumpWriteDump`, store
    /// `log_path` for strictly local dump placement, and register the
    /// first-chance VEH ring handler.
    pub fn arm(log_path: &Path) -> Result<(), String> {
        if log_path.as_os_str().is_empty() {
            return Err("crashdump log_path is empty".to_owned());
        }
        let dbghelp_w: Vec<u16> = "dbghelp.dll\0".encode_utf16().collect();
        let dbghelp = unsafe {
            LoadLibraryExW(
                dbghelp_w.as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if dbghelp.is_null() {
            return Err("failed to load dbghelp.dll from System32".to_owned());
        }
        let proc = unsafe { GetProcAddress(dbghelp, c"MiniDumpWriteDump".as_ptr().cast()) };
        if proc.is_null() {
            return Err("MiniDumpWriteDump export not found in dbghelp.dll".to_owned());
        }
        MINIDUMP_WRITE_FN.store(proc as usize, Ordering::Release);
        let mut guard = LOG_PATH
            .lock()
            .map_err(|_| "crashdump LOG_PATH mutex poisoned".to_owned())?;
        *guard = Some(log_path.to_path_buf());
        drop(guard);

        if ARMED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let handle = unsafe { AddVectoredExceptionHandler(0, Some(keep_exception_veh)) };
            if handle.is_null() {
                ARMED.store(false, Ordering::Release);
                return Err("AddVectoredExceptionHandler failed".to_owned());
            }
        }
        Ok(())
    }

    /// Install the process top-level unhandled exception filter so fatal
    /// crashes write `<log-stem>-crash-fatal.dmp` locally instead of waiting
    /// on a refused crash reporter.
    ///
    /// Note: unlike OpenWatch's MinHook-based `SetUnhandledExceptionFilter`
    /// detour, `orpheus-relay` has no inline-hooking dependency, so callers
    /// may invoke this after arming (and re-invoke if needed).
    pub fn install_filter() -> Result<(), String> {
        if !is_armed() {
            return Err("crashdump is not armed".to_owned());
        }
        drop(unsafe { SetUnhandledExceptionFilter(Some(unhandled_exception_filter)) });
        Ok(())
    }

    /// Start the one-shot hang watchdog thread polling the process's visible
    /// unowned window once per second with `timeout_ms`.
    pub fn start_watchdog(timeout_ms: u32) -> Result<(), String> {
        if !is_armed() {
            return Err("crashdump is not armed".to_owned());
        }
        if timeout_ms == 0 {
            return Err("hang watchdog timeout_ms must be > 0".to_owned());
        }
        if WATCHDOG_TIMEOUT_MS
            .compare_exchange(0, timeout_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err("hang watchdog is already started".to_owned());
        }
        let thread = unsafe {
            CreateThread(
                ptr::null_mut(),
                0,
                watchdog_thread,
                ptr::null_mut(),
                0,
                ptr::null_mut(),
            )
        };
        if thread.is_null() {
            WATCHDOG_TIMEOUT_MS.store(0, Ordering::Release);
            return Err("CreateThread for hang watchdog failed".to_owned());
        }
        drop(unsafe { CloseHandle(thread) });
        Ok(())
    }

    /// Write a numbered on-demand minidump (`<log-stem>-crash-{n}.dmp`),
    /// capped at [`MAX_MANUAL_DUMPS`] per process. Returns the written path.
    pub fn write_manual_dump(_reason: &str) -> Option<PathBuf> {
        if !is_armed() {
            return None;
        }
        let n = DUMP_COUNT.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        if n > MAX_MANUAL_DUMPS {
            return None;
        }
        let log_path = current_log_path()?;
        let dump_path = numbered_dump_path(&log_path, n)?;
        let ok = unsafe { write_minidump_file(&dump_path, ptr::null_mut(), 0) };
        if ok { Some(dump_path) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn informational_exception_classification() {
        assert!(is_informational_exception(0x406D_1388));
        assert!(is_informational_exception(0x4001_0006));
        assert!(is_informational_exception(0x4001_000A));
        assert!(is_informational_exception(0x4001_0005));

        assert!(!is_informational_exception(EXCEPTION_ACCESS_VIOLATION));
        assert!(!is_informational_exception(0xC000_00FD)); // stack overflow
        assert!(!is_informational_exception(0x8000_0003)); // breakpoint
        assert!(!is_informational_exception(0));
    }

    #[test]
    fn error_severity_classification() {
        assert!(is_error_severity_exception(EXCEPTION_ACCESS_VIOLATION));
        assert!(is_error_severity_exception(0xC000_001D));
        assert!(is_error_severity_exception(0xFFFF_FFFF));

        assert!(!is_error_severity_exception(0x406D_1388));
        assert!(!is_error_severity_exception(0x8000_0003));
        assert!(!is_error_severity_exception(0x0000_0000));
    }

    #[test]
    fn compact_minidump_type_excludes_full_memory() {
        assert_eq!(COMPACT_MINIDUMP_TYPE & MINIDUMP_TYPE_WITH_FULL_MEMORY, 0);
        assert_ne!(COMPACT_MINIDUMP_TYPE & MINIDUMP_TYPE_WITH_DATA_SEGS, 0);
        assert_ne!(COMPACT_MINIDUMP_TYPE & MINIDUMP_TYPE_WITH_THREAD_INFO, 0);
        assert_ne!(COMPACT_MINIDUMP_TYPE & MINIDUMP_TYPE_WITH_HANDLE_DATA, 0);
        assert_ne!(
            COMPACT_MINIDUMP_TYPE & MINIDUMP_TYPE_WITH_INDIRECTLY_REFERENCED_MEMORY,
            0
        );
    }

    #[test]
    fn local_dump_path_formatting_strips_log_ext_ci() {
        let log = Path::new("log/wfd.log");
        assert_eq!(
            fatal_dump_path(log),
            Some(PathBuf::from("log/wfd-crash-fatal.dmp"))
        );
        assert_eq!(hang_dump_path(log), Some(PathBuf::from("log/wfd-hang.dmp")));
        assert_eq!(
            numbered_dump_path(log, 2),
            Some(PathBuf::from("log/wfd-crash-2.dmp"))
        );

        let upper = Path::new("log/session.LOG");
        assert_eq!(
            fatal_dump_path(upper),
            Some(PathBuf::from("log/session-crash-fatal.dmp"))
        );

        let no_ext = Path::new("log/relay");
        assert_eq!(
            hang_dump_path(no_ext),
            Some(PathBuf::from("log/relay-hang.dmp"))
        );

        let bare = Path::new("wfd.log");
        assert_eq!(
            fatal_dump_path(bare),
            Some(PathBuf::from("wfd-crash-fatal.dmp"))
        );
    }

    #[test]
    fn local_dump_path_rejects_invalid_inputs() {
        assert_eq!(dump_path_with_tag(Path::new(""), "hang"), None);
        assert_eq!(dump_path_with_tag(Path::new("wfd.log"), ""), None);
        assert_eq!(dump_path_with_tag(Path::new("wfd.log"), "../evil"), None);
        assert_eq!(dump_path_with_tag(Path::new("wfd.log"), "a\\b"), None);
        assert_eq!(dump_path_with_tag(Path::new(".log"), "hang"), None);
    }

    #[test]
    fn exception_ring_filters_informational_and_wraps_newest_first() {
        let ring = ExceptionRing::new();
        assert!(ring.snapshot_recent().is_empty());
        assert_eq!(ring.newest_error(), None);

        assert!(!ring.record(ExceptionRecordSummary {
            code: EXCEPTION_SET_THREAD_NAME,
            ..ExceptionRecordSummary::default()
        }));
        assert!(ring.snapshot_recent().is_empty());

        for i in 1..=(KEPT_EXCEPTIONS as u32 + 3) {
            assert!(ring.record(ExceptionRecordSummary {
                code: 0x8000_0000 + i,
                address: u64::from(i),
                thread_id: i,
                ..ExceptionRecordSummary::default()
            }));
        }

        let recent = ring.snapshot_recent();
        assert_eq!(recent.len(), KEPT_EXCEPTIONS);
        assert_eq!(recent[0].thread_id, (KEPT_EXCEPTIONS as u32) + 3);
        assert_eq!(recent[KEPT_EXCEPTIONS - 1].thread_id, 4);
        assert_eq!(ring.newest_error(), None);

        let err = ExceptionRecordSummary {
            code: EXCEPTION_ACCESS_VIOLATION,
            address: 0x1234,
            thread_id: 99,
            access_kind: 1,
            access_address: 0xDEAD,
            num_params: 2,
        };
        assert!(ring.record(err));
        assert_eq!(ring.newest_error(), Some(err));
    }

    #[test]
    fn format_exception_summary_handles_av_and_other_codes() {
        let av_write = ExceptionRecordSummary {
            code: EXCEPTION_ACCESS_VIOLATION,
            address: 0x1000,
            thread_id: 7,
            access_kind: 1,
            access_address: 0x20,
            num_params: 2,
        };
        assert_eq!(
            format_exception_summary(&av_write, "game.exe+0x1000"),
            "0xC0000005 at game.exe+0x1000, thread 7, write of 0x20"
        );

        let av_exec = ExceptionRecordSummary {
            access_kind: 8,
            ..av_write
        };
        assert!(format_exception_summary(&av_exec, "0x1000").contains("execute of 0x20"));

        let other = ExceptionRecordSummary {
            code: 0xC000_00FD,
            thread_id: 3,
            ..ExceptionRecordSummary::default()
        };
        assert_eq!(
            format_exception_summary(&other, "mod.dll+0x42"),
            "0xC00000FD at mod.dll+0x42, thread 3"
        );
    }

    #[test]
    fn hang_watchdog_state_machine_one_shot_and_boundaries() {
        assert_eq!(HangWatchdogState::new(0), None);

        let mut wd = HangWatchdogState::new(5_000).expect("non-zero timeout");
        assert_eq!(wd.timeout_ms(), 5_000);
        assert!(!wd.has_dumped());

        assert_eq!(wd.on_probe(WindowProbe::NoWindow), WatchdogAction::Continue);
        assert_eq!(
            wd.on_probe(WindowProbe::Responsive),
            WatchdogAction::Continue
        );
        assert_eq!(
            wd.on_probe(WindowProbe::OtherError),
            WatchdogAction::Continue
        );
        assert!(!wd.has_dumped());

        assert_eq!(
            wd.on_probe(WindowProbe::TimedOut),
            WatchdogAction::DumpAndStop
        );
        assert!(wd.has_dumped());
        assert_eq!(wd.on_probe(WindowProbe::Hung), WatchdogAction::Continue);

        let mut wd_hung = HangWatchdogState::new(1_500).expect("non-zero timeout");
        assert_eq!(
            wd_hung.on_probe(WindowProbe::Hung),
            WatchdogAction::DumpAndStop
        );
        assert!(wd_hung.has_dumped());
    }
}
