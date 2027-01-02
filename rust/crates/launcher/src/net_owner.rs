//! Loopback TCP peer-process ownership lookup.
//!
//! Identifies the local process owning the remote end of an IPv4 loopback TCP
//! connection so a local server can verify which program connected to it. An
//! address alone proves nothing: any local program (or browser request to a
//! name resolving to `127.0.0.1`) can open a loopback socket.
//!
//! Provenance: `GetExtendedTcpTable` (`TCP_TABLE_OWNER_PID_ALL`) row lookup and
//! process-start disambiguation adapted from OpenWatch
//! `internal/netowner/{netowner,owner_windows,owner_other}.go` (commit
//! `45b5c2ce`, `LicenseRef-OpenWatch-Snapshot-1.0`).

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream},
    path::PathBuf,
};

const TCP_TABLE_HEADER_LEN: usize = 4;
const MIB_TCPROW_OWNER_PID_LEN: usize = 24;
/// 100-nanosecond intervals between 1601-01-01 (Windows `FILETIME` epoch) and
/// 1970-01-01 (Unix epoch).
const FILETIME_UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

/// Metadata identifying a running local process.
///
/// `started_unix_ns` disambiguates the process from a later one assigned the
/// same OS PID after exit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub image: PathBuf,
    pub started_unix_ns: i64,
}

/// Failure looking up a local TCP peer or process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetOwnerError {
    /// No matching row exists in the OS TCP table.
    NotFound,
    /// Peer-process ownership lookup is not supported on this platform.
    Unsupported,
    /// The owning process has already exited (or no process has the PID).
    Ended(u32),
    /// The TCP endpoint is not an IPv4 (or IPv4-mapped IPv6) address.
    NotIpv4(SocketAddr),
    /// The OS returned a malformed TCP table buffer.
    InvalidTable(String),
    /// Underlying OS error message.
    Os(String),
}

impl fmt::Display for NetOwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("no such connection in the system TCP table"),
            Self::Unsupported => f.write_str("net_owner lookup is not supported on this platform"),
            Self::Ended(pid) => write!(f, "process {pid} has ended"),
            Self::NotIpv4(addr) => write!(f, "{addr} is not an IPv4 address"),
            Self::InvalidTable(msg) => write!(f, "invalid TCP table: {msg}"),
            Self::Os(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for NetOwnerError {}

/// Return metadata for the currently running process with `pid`.
pub fn lookup(pid: u32) -> Result<Process, NetOwnerError> {
    platform::lookup(pid)
}

/// Return the process that owns the other end of `stream`, an IPv4 TCP
/// connection between two addresses on this host.
pub fn peer(stream: &TcpStream) -> Result<Process, NetOwnerError> {
    let local = stream
        .local_addr()
        .map_err(|err| NetOwnerError::Os(err.to_string()))?;
    let remote = stream
        .peer_addr()
        .map_err(|err| NetOwnerError::Os(err.to_string()))?;
    let local_v4 = to_ipv4_endpoint(local)?;
    let remote_v4 = to_ipv4_endpoint(remote)?;
    // The peer's socket row lists our remote endpoint as its own local endpoint.
    platform::owner(remote_v4, local_v4)
}

fn to_ipv4_endpoint(addr: SocketAddr) -> Result<SocketAddrV4, NetOwnerError> {
    match addr.ip() {
        IpAddr::V4(v4) => Ok(SocketAddrV4::new(v4, addr.port())),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map(|v4| SocketAddrV4::new(v4, addr.port()))
            .ok_or(NetOwnerError::NotIpv4(addr)),
    }
}

/// Parse an IPv4 `MIB_TCPTABLE_OWNER_PID` byte buffer and return the owning PID
/// for the row matching `(self_addr, other_addr)`.
#[cfg_attr(not(any(windows, test)), allow(unused))]
fn find_owner_pid_in_tcp_table(
    table: &[u8],
    self_addr: SocketAddrV4,
    other_addr: SocketAddrV4,
) -> Result<u32, NetOwnerError> {
    if table.len() < TCP_TABLE_HEADER_LEN {
        return Err(NetOwnerError::InvalidTable(format!(
            "buffer of {} bytes is shorter than header",
            table.len()
        )));
    }
    let rows = usize::try_from(u32::from_le_bytes([table[0], table[1], table[2], table[3]]))
        .map_err(|_| NetOwnerError::InvalidTable("row count overflow".to_owned()))?;
    let needed = rows
        .checked_mul(MIB_TCPROW_OWNER_PID_LEN)
        .and_then(|bytes| bytes.checked_add(TCP_TABLE_HEADER_LEN))
        .ok_or_else(|| NetOwnerError::InvalidTable("row byte size overflow".to_owned()))?;
    if needed > table.len() {
        return Err(NetOwnerError::InvalidTable(format!(
            "{rows} rows require {needed} bytes, got {}",
            table.len()
        )));
    }
    for i in 0..rows {
        let start = TCP_TABLE_HEADER_LEN + i * MIB_TCPROW_OWNER_PID_LEN;
        let row = &table[start..start + MIB_TCPROW_OWNER_PID_LEN];
        let local = decode_endpoint(&row[4..8], &row[8..12]);
        let remote = decode_endpoint(&row[12..16], &row[16..20]);
        if local == self_addr && remote == other_addr {
            return Ok(u32::from_le_bytes([row[20], row[21], row[22], row[23]]));
        }
    }
    Err(NetOwnerError::NotFound)
}

#[cfg_attr(not(any(windows, test)), allow(unused))]
fn decode_endpoint(addr_bytes: &[u8], port_bytes: &[u8]) -> SocketAddrV4 {
    let ip = Ipv4Addr::new(addr_bytes[0], addr_bytes[1], addr_bytes[2], addr_bytes[3]);
    let port = u16::from_be_bytes([port_bytes[0], port_bytes[1]]);
    SocketAddrV4::new(ip, port)
}

#[cfg_attr(not(any(windows, test)), allow(unused))]
fn filetime_to_unix_ns(filetime_100ns: u64) -> i64 {
    if filetime_100ns >= FILETIME_UNIX_EPOCH_TICKS {
        let delta = filetime_100ns - FILETIME_UNIX_EPOCH_TICKS;
        i64::try_from(delta.saturating_mul(100)).unwrap_or(i64::MAX)
    } else {
        let delta = FILETIME_UNIX_EPOCH_TICKS - filetime_100ns;
        let nanos = delta.saturating_mul(100);
        i64::try_from(nanos).map_or(i64::MIN, |v| -v)
    }
}

#[cfg(windows)]
mod platform {
    use super::{NetOwnerError, Process, filetime_to_unix_ns, find_owner_pid_in_tcp_table};
    use std::{ffi::c_void, io, net::SocketAddrV4, path::PathBuf};

    const AF_INET: u32 = 2;
    const TCP_TABLE_OWNER_PID_ALL: u32 = 5;
    const ERROR_SUCCESS: u32 = 0;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const INITIAL_TABLE_BYTES: usize = 16 * 1024;
    const TABLE_GROWTH_BYTES: usize = 4 * 1024;
    const MAX_TABLE_ATTEMPTS: usize = 8;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            tcp_table: *mut c_void,
            size: *mut u32,
            order: i32,
            ul_af: u32,
            table_class: u32,
            reserved: u32,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            exe_name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn GetProcessTimes(
            process: *mut c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }

    struct OwnedHandle(*mut c_void);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was returned by `OpenProcess` and is closed exactly once.
                let closed = unsafe { CloseHandle(self.0) };
                debug_assert_ne!(closed, 0, "CloseHandle failed");
            }
        }
    }

    fn fetch_tcp_table() -> Result<Vec<u8>, NetOwnerError> {
        let mut size = INITIAL_TABLE_BYTES as u32;
        for _ in 0..MAX_TABLE_ATTEMPTS {
            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` is uniquely allocated with `size` writable bytes and `size`
            // is a valid mutable `u32` pointer for the duration of the call.
            let status = unsafe {
                GetExtendedTcpTable(
                    buf.as_mut_ptr().cast::<c_void>(),
                    &mut size,
                    0,
                    AF_INET,
                    TCP_TABLE_OWNER_PID_ALL,
                    0,
                )
            };
            match status {
                ERROR_SUCCESS => {
                    buf.truncate(size as usize);
                    return Ok(buf);
                }
                ERROR_INSUFFICIENT_BUFFER => {
                    size = size.saturating_add(TABLE_GROWTH_BYTES as u32);
                }
                code => {
                    return Err(NetOwnerError::Os(format!(
                        "GetExtendedTcpTable failed: {}",
                        io::Error::from_raw_os_error(code as i32)
                    )));
                }
            }
        }
        Err(NetOwnerError::InvalidTable(
            "TCP table kept growing across retries".to_owned(),
        ))
    }

    pub(super) fn owner(
        self_addr: SocketAddrV4,
        other_addr: SocketAddrV4,
    ) -> Result<Process, NetOwnerError> {
        let table = fetch_tcp_table()?;
        let pid = find_owner_pid_in_tcp_table(&table, self_addr, other_addr)?;
        lookup(pid)
    }

    pub(super) fn lookup(pid: u32) -> Result<Process, NetOwnerError> {
        // SAFETY: `OpenProcess` takes plain integer arguments and returns a handle or null.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, 0, pid) };
        if raw.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_INVALID_PARAMETER) {
                return Err(NetOwnerError::Ended(pid));
            }
            return Err(NetOwnerError::Os(format!(
                "OpenProcess({pid}) failed: {err}"
            )));
        }
        let handle = OwnedHandle(raw);

        // SAFETY: `handle.0` is a valid process handle opened with `SYNCHRONIZE`.
        let wait = unsafe { WaitForSingleObject(handle.0, 0) };
        if wait == WAIT_OBJECT_0 {
            return Err(NetOwnerError::Ended(pid));
        }

        let mut image_buf = vec![0u16; 32_768];
        let mut image_len = image_buf.len() as u32;
        // SAFETY: `image_buf` holds `image_len` writable UTF-16 code units.
        let ok = unsafe {
            QueryFullProcessImageNameW(handle.0, 0, image_buf.as_mut_ptr(), &mut image_len)
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            return Err(NetOwnerError::Os(format!(
                "QueryFullProcessImageNameW({pid}) failed: {err}"
            )));
        }
        let image = PathBuf::from(String::from_utf16_lossy(&image_buf[..image_len as usize]));

        let mut created = FileTime::default();
        let mut exited = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: all four `FileTime` pointers refer to initialized stack locals.
        let times_ok =
            unsafe { GetProcessTimes(handle.0, &mut created, &mut exited, &mut kernel, &mut user) };
        if times_ok == 0 {
            let err = io::Error::last_os_error();
            return Err(NetOwnerError::Os(format!(
                "GetProcessTimes({pid}) failed: {err}"
            )));
        }
        let creation_ticks = (u64::from(created.high) << 32) | u64::from(created.low);
        Ok(Process {
            pid,
            image,
            started_unix_ns: filetime_to_unix_ns(creation_ticks),
        })
    }
}

#[cfg(not(windows))]
mod platform {
    use super::{NetOwnerError, Process};
    use std::net::SocketAddrV4;

    pub(super) fn owner(
        _self_addr: SocketAddrV4,
        _other_addr: SocketAddrV4,
    ) -> Result<Process, NetOwnerError> {
        Err(NetOwnerError::Unsupported)
    }

    pub(super) fn lookup(_pid: u32) -> Result<Process, NetOwnerError> {
        Err(NetOwnerError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_row(
        state: u32,
        local: SocketAddrV4,
        remote: SocketAddrV4,
        pid: u32,
    ) -> [u8; MIB_TCPROW_OWNER_PID_LEN] {
        let mut row = [0u8; MIB_TCPROW_OWNER_PID_LEN];
        row[0..4].copy_from_slice(&state.to_le_bytes());
        row[4..8].copy_from_slice(&local.ip().octets());
        let local_port = local.port().to_be_bytes();
        row[8] = local_port[0];
        row[9] = local_port[1];
        row[12..16].copy_from_slice(&remote.ip().octets());
        let remote_port = remote.port().to_be_bytes();
        row[16] = remote_port[0];
        row[17] = remote_port[1];
        row[20..24].copy_from_slice(&pid.to_le_bytes());
        row
    }

    #[test]
    fn parse_tcp_table_matches_endpoint_and_rejects_malformed_tables() {
        let self_ep = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50_000);
        let other_ep = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40_000);
        let decoy_ep = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 50_001);

        let mut table = Vec::new();
        table.extend_from_slice(&2u32.to_le_bytes());
        table.extend_from_slice(&encode_row(5, decoy_ep, other_ep, 1111));
        table.extend_from_slice(&encode_row(5, self_ep, other_ep, 4242));

        assert_eq!(
            find_owner_pid_in_tcp_table(&table, self_ep, other_ep),
            Ok(4242)
        );
        assert_eq!(
            find_owner_pid_in_tcp_table(&table, other_ep, decoy_ep),
            Err(NetOwnerError::NotFound)
        );
        assert!(matches!(
            find_owner_pid_in_tcp_table(&[0, 1], self_ep, other_ep),
            Err(NetOwnerError::InvalidTable(_))
        ));
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&1u32.to_le_bytes());
        truncated.extend_from_slice(&[0u8; MIB_TCPROW_OWNER_PID_LEN - 1]);
        assert!(matches!(
            find_owner_pid_in_tcp_table(&truncated, self_ep, other_ep),
            Err(NetOwnerError::InvalidTable(_))
        ));
    }

    #[test]
    fn filetime_to_unix_ns_converts_epoch_accurately() {
        assert_eq!(filetime_to_unix_ns(FILETIME_UNIX_EPOCH_TICKS), 0);
        assert_eq!(
            filetime_to_unix_ns(FILETIME_UNIX_EPOCH_TICKS + 10_000_000),
            1_000_000_000
        );
        assert_eq!(filetime_to_unix_ns(FILETIME_UNIX_EPOCH_TICKS - 5), -500);
    }

    #[test]
    fn to_ipv4_endpoint_accepts_ipv4_and_unmaps_v4_mapped_v6() {
        let v4: SocketAddr = "127.0.0.1:8080".parse().unwrap();
        assert_eq!(
            to_ipv4_endpoint(v4),
            Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080))
        );
        let mapped: SocketAddr = "[::ffff:127.0.0.1]:8080".parse().unwrap();
        assert_eq!(
            to_ipv4_endpoint(mapped),
            Ok(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080))
        );
        let v6: SocketAddr = "[::1]:8080".parse().unwrap();
        assert_eq!(to_ipv4_endpoint(v6), Err(NetOwnerError::NotIpv4(v6)));
    }

    #[cfg(windows)]
    #[test]
    fn peer_identifies_owning_pid_for_loopback_tcp() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (accepted, _) = listener.accept().unwrap();

        let my_pid = std::process::id();
        let accepted_peer = peer(&accepted).unwrap();
        assert_eq!(accepted_peer.pid, my_pid);
        assert!(!accepted_peer.image.as_os_str().is_empty());
        assert!(accepted_peer.started_unix_ns > 0);

        let client_peer = peer(&client).unwrap();
        assert_eq!(client_peer.pid, my_pid);
        assert_eq!(client_peer.started_unix_ns, accepted_peer.started_unix_ns);

        let self_proc = lookup(my_pid).unwrap();
        assert_eq!(self_proc, accepted_peer);
    }
}
