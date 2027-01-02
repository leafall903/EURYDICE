//! Portable, unit-testable fail-closed network policy rules and launch-gate
//! self-test contract for `owwfd_relay.dll`.
//!
//! # Provenance & Comparison with OpenWatch
//!
//! Designs and rule invariants are adapted from OpenWatch (`OpenWatch Snapshot
//! License 1.0`, commit `45b5c2ce`):
//! - `dll/net_rules.cpp` / `dll/net_rules.h`: canonical 16-byte address
//!   representation (`::ffff:a.b.c.d` for IPv4), loopback detection,
//!   `EndpointFromSockaddr` bounds validation, CIDR prefix masking with
//!   loopback / self-test overlap rejection, deny-before-allow evaluation,
//!   hostname normalization, and own-loopback-port tracking.
//! - `dll/policy_sockets.cpp` (`kSocketHooks`): connect/send/bind/listen/accept
//!   and `WSAIoctl` extension gating (`ConnectEx`, `WSASendMsg`, blocking
//!   `WSAConnectByName*`, `WSAConnectByList`, and Registered I/O).
//! - `dll/policy_names.cpp` (`kNameHooks`): hostname allowlisting for DNS/name
//!   resolution and unconditional refusal of proxy discovery, ICMP echo,
//!   DNS-SD/mDNS/raw DNS, and NetBIOS.
//! - `dll/policy_proc.cpp` (`kProcessHooks`): child-process refusal and
//!   privacy-preserving basename extraction (never logging folders or args).
//! - `dll/policy.cpp` (`SelfTest`, `RateLogger`) and `dll/openwatch.cpp:110-125`:
//!   fail-closed launch gate requiring both complete hook installation and a
//!   passing self-test before the game is allowed to proceed.
//!
//! EURYDICE keeps its `unsafe` quarantine inside `orpheus-relay` /
//! `orpheus-launcher` and preserves the existing WFD relay and client-guard
//! logic untouched; this module is pure safe Rust (`#[forbid(unsafe_code)]`).

#![forbid(unsafe_code)]

use std::{
    collections::HashMap,
    error::Error,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::atomic::{AtomicU32, Ordering},
    time::Duration,
};

/// IPv4-mapped IPv6 prefix (`::ffff:0:0/96`).
const MAPPED_V4_PREFIX: [u8; 12] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF];

/// RFC 5737 TEST-NET-1 address used by the fail-closed self-test.
/// No CIDR allowlist rule may permit this address (matching OpenWatch `kSelfTestV4`).
pub const SELF_TEST_IPV4: [u8; 4] = [192, 0, 2, 1];

/// Non-loopback IPv4 probe address used when wildcard binds are allowed.
pub const SELF_TEST_NON_LOOPBACK_BIND_IPV4: [u8; 4] = [10, 255, 255, 254];

/// RFC 2606 `.invalid` hostname used by the self-test name check.
pub const SELF_TEST_HOSTNAME: &str = "policy-self-test.invalid";

/// Process basename probed by the self-test process-policy check.
pub const SELF_TEST_PROCESS_NAME: &str = "werfault.exe";

/// Default upper bounds matching OpenWatch `NetRules`.
pub const MAX_ALLOW_RULES: usize = 64;
pub const MAX_DENY_RULES: usize = 16;
pub const MAX_CIDR_RULES: usize = 32;
pub const MAX_HOSTNAMES: usize = 32;
pub const MAX_HOSTNAME_LEN: usize = 253;
pub const MAX_OWN_PORTS: usize = 512;

/// Standard `AF_INET` address family value across platforms.
pub const AF_INET_FAMILY: u16 = 2;
/// Windows `AF_INET6` address family value.
pub const AF_INET6_WINDOWS: u16 = 23;

/// Default crash-reporter / error-reporting executable basenames (lowercase).
pub const DEFAULT_CRASH_REPORTER_BLOCKLIST: &[&str] = &[
    "blizzarderror.exe",
    "crashmailer.exe",
    "crashmailer_64.exe",
    "crashhandler.exe",
    "crashhandler64.exe",
    "crashreporter.exe",
    "werfault.exe",
    "werfaultsecure.exe",
    "wermgr.exe",
];

/// Canonical 16-byte address. IPv4 addresses are stored as `::ffff:a.b.c.d`
/// so one representation handles both families consistently.
#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct PolicyAddr([u8; 16]);

impl PolicyAddr {
    /// Construct a canonical address from four IPv4 octets.
    pub const fn from_ipv4_octets(a: u8, b: u8, c: u8, d: u8) -> Self {
        Self([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, a, b, c, d])
    }

    /// Construct a canonical address from an [`Ipv4Addr`].
    pub const fn from_ipv4(ip: Ipv4Addr) -> Self {
        let [a, b, c, d] = ip.octets();
        Self::from_ipv4_octets(a, b, c, d)
    }

    /// Construct a canonical address from an [`Ipv6Addr`].
    pub const fn from_ipv6(ip: Ipv6Addr) -> Self {
        Self(ip.octets())
    }

    /// Construct a canonical address from a [`std::net::IpAddr`].
    pub const fn from_ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => Self::from_ipv4(v4),
            IpAddr::V6(v6) => Self::from_ipv6(v6),
        }
    }

    /// Return the IPv4 loopback address (`127.0.0.1`).
    pub const fn loopback_v4() -> Self {
        Self::from_ipv4_octets(127, 0, 0, 1)
    }

    /// Return the IPv6 loopback address (`::1`).
    pub const fn loopback_v6() -> Self {
        Self([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1])
    }

    /// Return the raw 16 canonical bytes.
    pub const fn octets(&self) -> [u8; 16] {
        self.0
    }

    /// Return `true` if this address is an IPv4-mapped IPv6 address (`::ffff:a.b.c.d`).
    pub fn is_mapped_v4(&self) -> bool {
        self.0[..12] == MAPPED_V4_PREFIX
    }

    /// Extract the embedded IPv4 address when this is an IPv4-mapped address.
    pub fn as_ipv4(&self) -> Option<Ipv4Addr> {
        if self.is_mapped_v4() {
            Some(Ipv4Addr::new(
                self.0[12], self.0[13], self.0[14], self.0[15],
            ))
        } else {
            None
        }
    }

    /// Return `true` for `127.0.0.0/8` (including `::ffff:127.x.y.z`) and `::1`.
    pub fn is_loopback(&self) -> bool {
        if self.is_mapped_v4() {
            self.0[12] == 127
        } else {
            *self == Self::loopback_v6()
        }
    }

    /// Return `true` for `0.0.0.0` (mapped) or `::`.
    pub fn is_unspecified(&self) -> bool {
        if self.is_mapped_v4() {
            self.0[12..16] == [0, 0, 0, 0]
        } else {
            self.0 == [0u8; 16]
        }
    }

    /// Return `true` if this address and `other` agree on their first `bits` bits.
    pub fn same_prefix(&self, other: &Self, bits: u8) -> bool {
        let clamped = bits.min(128);
        let whole = (clamped / 8) as usize;
        if self.0[..whole] != other.0[..whole] {
            return false;
        }
        let rest = clamped % 8;
        if rest == 0 {
            return true;
        }
        let mask = 0xFFu8 << (8 - rest);
        (self.0[whole] & mask) == (other.0[whole] & mask)
    }

    /// Mask all host bits beyond `bits` to zero.
    fn masked(&self, bits: u8) -> Self {
        let clamped = bits.min(128);
        let mut out = [0u8; 16];
        let whole = (clamped / 8) as usize;
        out[..whole].copy_from_slice(&self.0[..whole]);
        let rest = clamped % 8;
        if rest != 0 {
            let mask = 0xFFu8 << (8 - rest);
            out[whole] = self.0[whole] & mask;
        }
        Self(out)
    }
}

impl fmt::Debug for PolicyAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl fmt::Display for PolicyAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v4) = self.as_ipv4() {
            write!(f, "{v4}")
        } else {
            write!(f, "{}", Ipv6Addr::from(self.0))
        }
    }
}

/// Address + host-byte-order port.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct PolicyEndpoint {
    pub addr: PolicyAddr,
    pub port: u16,
}

impl PolicyEndpoint {
    pub const fn new(addr: PolicyAddr, port: u16) -> Self {
        Self { addr, port }
    }

    pub const fn from_socket_addr(sa: SocketAddr) -> Self {
        Self {
            addr: PolicyAddr::from_ip(sa.ip()),
            port: sa.port(),
        }
    }

    /// Portable equivalent of OpenWatch's `EndpointFromSockaddr`.
    ///
    /// Parses a raw little-endian-family `sockaddr_in` (16+ bytes) or
    /// `sockaddr_in6` (28+ bytes) buffer using caller-supplied family IDs so
    /// the parser works identically in Windows hooks and offline unit tests.
    pub fn from_raw_sockaddr_bytes(bytes: &[u8], af_inet: u16, af_inet6: u16) -> Option<Self> {
        if bytes.len() < 2 {
            return None;
        }
        let family = u16::from_ne_bytes([bytes[0], bytes[1]]);
        if family == af_inet {
            if bytes.len() < 16 {
                return None;
            }
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let addr = PolicyAddr::from_ipv4_octets(bytes[4], bytes[5], bytes[6], bytes[7]);
            return Some(Self { addr, port });
        }
        if family == af_inet6 {
            if bytes.len() < 28 {
                return None;
            }
            let port = u16::from_be_bytes([bytes[2], bytes[3]]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&bytes[8..24]);
            let addr = PolicyAddr(octets);
            return Some(Self { addr, port });
        }
        None
    }
}

impl fmt::Display for PolicyEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v4) = self.addr.as_ipv4() {
            write!(f, "{v4}:{}", self.port)
        } else {
            write!(f, "[{}]:{}", Ipv6Addr::from(self.addr.0), self.port)
        }
    }
}

/// Transport protocol scope for deny rules.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum PolicyProto {
    Any,
    Tcp,
    Udp,
}

/// Verdict returned by endpoint checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyVerdict {
    Allow,
    Deny(&'static str),
}

impl PolicyVerdict {
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allow)
    }
}

/// Verdict returned by bind checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindDecision {
    Allow,
    Redirect(PolicyAddr),
}

/// Allowlist slot matching an exact address and inclusive port range
/// (`[0, 0]` permits any non-zero port).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct AllowRule {
    addr: PolicyAddr,
    port_start: u16,
    port_end: u16,
}

/// Explicit deny rule evaluated before allowlist, CIDR, and own-port checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DenyRule {
    addr: PolicyAddr,
    port: u16,
    proto: PolicyProto,
}

/// Masked CIDR allowlist entry stored in canonical 128-bit prefix width.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CidrRule {
    base: PolicyAddr,
    bits: u8,
    port: u16,
}

/// Policy for child process creation attempts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ProcessPolicy {
    /// Unconditionally refuse all child processes (OpenWatch `policy_proc.cpp` default).
    #[default]
    DenyAll,
    /// Refuse only basenames present in the lowercase blocklist.
    DenyBlocklist(Vec<String>),
}

impl ProcessPolicy {
    /// Build a blocklist policy pre-populated with common crash-reporter executables.
    pub fn crash_reporter_blocklist() -> Self {
        Self::DenyBlocklist(
            DEFAULT_CRASH_REPORTER_BLOCKLIST
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        )
    }

    /// Return `true` if creating the process identified by `program` / `command_line`
    /// is denied by this policy.
    pub fn is_blocked(&self, program: &str, command_line: &str) -> bool {
        let basename = extract_program_basename(program, command_line).to_ascii_lowercase();
        match self {
            Self::DenyAll => true,
            Self::DenyBlocklist(entries) => {
                if basename.is_empty() {
                    return true;
                }
                entries.iter().any(|blocked| blocked == &basename)
            }
        }
    }
}

/// Strict numeric host parser: dotted-quad IPv4 or bare IPv6 literal.
/// Rejects zone IDs, brackets, whitespace, and short forms.
pub fn parse_numeric_host(text: &str) -> Option<PolicyAddr> {
    if text.is_empty() {
        return None;
    }
    if let Ok(v4) = text.parse::<Ipv4Addr>() {
        return Some(PolicyAddr::from_ipv4(v4));
    }
    if let Ok(v6) = text.parse::<Ipv6Addr>() {
        return Some(PolicyAddr::from_ipv6(v6));
    }
    None
}

/// Normalize an ASCII hostname (lowercased, single trailing dot removed).
/// Returns `None` for empty strings, overlong names, leading/consecutive dots,
/// or characters outside `[a-z0-9-_.]`.
pub fn normalize_hostname(input: &str) -> Option<String> {
    if input.is_empty() {
        return None;
    }
    let trimmed = input.strip_suffix('.').unwrap_or(input);
    if trimmed.is_empty() || trimmed.len() > MAX_HOSTNAME_LEN || trimmed.ends_with('.') {
        return None;
    }
    let mut out = String::with_capacity(trimmed.len());
    let mut prev = '.';
    for byte in trimmed.bytes() {
        let lower = byte.to_ascii_lowercase();
        let valid = lower.is_ascii_lowercase()
            || lower.is_ascii_digit()
            || matches!(lower, b'-' | b'_' | b'.');
        if !valid || (lower == b'.' && prev == '.') {
            return None;
        }
        out.push(lower as char);
        prev = lower as char;
    }
    Some(out)
}

/// Extract only the executable basename from `program` or `command_line`,
/// matching OpenWatch `RefusedProcess` so directories and CLI arguments (which
/// may contain usernames or tokens) are never logged.
pub fn extract_program_basename(program: &str, command_line: &str) -> String {
    let source = if !program.trim().is_empty() {
        program.trim()
    } else {
        first_command_token(command_line)
    };
    let mut basename = source;
    for (idx, ch) in source.char_indices() {
        if matches!(ch, '\\' | '/' | ':') {
            basename = &source[idx + ch.len_utf8()..];
        }
    }
    basename.to_owned()
}

fn first_command_token(command_line: &str) -> &str {
    let trimmed = command_line.trim_start();
    if let Some(rest) = trimmed.strip_prefix('"') {
        return rest.split('"').next().unwrap_or("");
    }
    if let Some(end) = find_exe_word_end(trimmed) {
        return &trimmed[..end];
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

fn find_exe_word_end(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    for i in 0..=bytes.len() - 4 {
        let is_exe = bytes[i] == b'.'
            && (bytes[i + 1] | 0x20) == b'e'
            && (bytes[i + 2] | 0x20) == b'x'
            && (bytes[i + 3] | 0x20) == b'e';
        let boundary = i + 4 == bytes.len() || bytes[i + 4] == b' ';
        if is_exe && boundary {
            return Some(i + 4);
        }
    }
    None
}

/// Portable, fail-closed network policy rule table.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetPolicy {
    allows: Vec<AllowRule>,
    denies: Vec<DenyRule>,
    cidrs: Vec<CidrRule>,
    names: Vec<String>,
    own_ports: Vec<u16>,
    udp_bind: Option<PolicyAddr>,
    http_sessions: bool,
    wildcard_binds: bool,
    process_policy: ProcessPolicy,
}

impl Default for NetPolicy {
    fn default() -> Self {
        Self::new()
    }
}

impl NetPolicy {
    /// Construct an empty fail-closed policy (denies all non-own destinations,
    /// all unlisted hostnames, and all child processes).
    pub fn new() -> Self {
        Self {
            allows: Vec::new(),
            denies: Vec::new(),
            cidrs: Vec::new(),
            names: Vec::new(),
            own_ports: Vec::new(),
            udp_bind: None,
            http_sessions: false,
            wildcard_binds: false,
            process_policy: ProcessPolicy::DenyAll,
        }
    }

    /// Replace the child-process policy (defaults to [`ProcessPolicy::DenyAll`]).
    pub fn set_process_policy(&mut self, policy: ProcessPolicy) {
        self.process_policy = policy;
    }

    pub fn process_policy(&self) -> &ProcessPolicy {
        &self.process_policy
    }

    /// Allow a single destination `(addr, port)` (`port == 0` allows every port).
    pub fn add_allow(&mut self, addr: PolicyAddr, port: u16) -> bool {
        self.add_allow_range(addr, port, port)
    }

    /// Allow an inclusive port range `[port_start, port_end]` on `addr`.
    /// Passing `(0, 0)` permits every non-zero port on `addr`.
    pub fn add_allow_range(&mut self, addr: PolicyAddr, port_start: u16, port_end: u16) -> bool {
        if port_start == 0 {
            if port_end != 0 {
                return false;
            }
        } else if port_end < port_start {
            return false;
        }
        if self
            .allows
            .iter()
            .any(|r| r.addr == addr && r.port_start == port_start && r.port_end == port_end)
        {
            return true;
        }
        if self.allows.len() >= MAX_ALLOW_RULES {
            return false;
        }
        self.allows.push(AllowRule {
            addr,
            port_start,
            port_end,
        });
        true
    }

    /// Explicitly deny `(addr, port)` for `proto` BEFORE allow/CIDR/own-port checks.
    pub fn add_deny(&mut self, addr: PolicyAddr, port: u16, proto: PolicyProto) -> bool {
        if self
            .denies
            .iter()
            .any(|r| r.addr == addr && r.port == port && r.proto == proto)
        {
            return true;
        }
        if self.denies.len() >= MAX_DENY_RULES {
            return false;
        }
        self.denies.push(DenyRule { addr, port, proto });
        true
    }

    /// Add a CIDR allowlist rule (`prefix_len` is `8..=32` for IPv4, `32..=128`
    /// for IPv6). Rejects ranges that overlap loopback or [`SELF_TEST_IPV4`].
    pub fn add_cidr(&mut self, base: PolicyAddr, prefix_len: u8, port: u16) -> bool {
        let total_bits = if base.is_mapped_v4() {
            if !(8..=32).contains(&prefix_len) {
                return false;
            }
            96 + prefix_len
        } else {
            if !(32..=128).contains(&prefix_len) {
                return false;
            }
            prefix_len
        };
        let masked = base.masked(total_bits);
        let v4_loopback = PolicyAddr::from_ipv4_octets(127, 0, 0, 0);
        let v4_unspec = PolicyAddr::from_ipv4_octets(0, 0, 0, 0);
        let v6_loopback = PolicyAddr::loopback_v6();
        let self_test = PolicyAddr::from_ipv4_octets(
            SELF_TEST_IPV4[0],
            SELF_TEST_IPV4[1],
            SELF_TEST_IPV4[2],
            SELF_TEST_IPV4[3],
        );
        if masked.same_prefix(&v4_loopback, total_bits.min(104))
            || masked.same_prefix(&v4_unspec, total_bits.min(104))
            || masked.same_prefix(&v6_loopback, total_bits)
            || masked.same_prefix(&self_test, total_bits)
        {
            return false;
        }
        if self
            .cidrs
            .iter()
            .any(|r| r.base == masked && r.bits == total_bits && r.port == port)
        {
            return true;
        }
        if self.cidrs.len() >= MAX_CIDR_RULES {
            return false;
        }
        self.cidrs.push(CidrRule {
            base: masked,
            bits: total_bits,
            port,
        });
        true
    }

    /// Allow an ASCII hostname (normalized to lowercase without trailing dot).
    pub fn add_hostname(&mut self, name: &str) -> bool {
        let Some(normalized) = normalize_hostname(name) else {
            return false;
        };
        if self.names.iter().any(|existing| existing == &normalized) {
            return true;
        }
        if self.names.len() >= MAX_HOSTNAMES {
            return false;
        }
        self.names.push(normalized);
        true
    }

    /// Configure a single local IPv4 unicast bind target for redirected UDP sockets.
    pub fn set_udp_bind(&mut self, addr: PolicyAddr) -> bool {
        let Some(v4) = addr.as_ipv4() else {
            return false;
        };
        let octets = v4.octets();
        if self.udp_bind.is_some()
            || octets[0] == 0
            || octets[0] == 127
            || octets[0] >= 224
            || (octets[0] == 169 && octets[1] == 254)
        {
            return false;
        }
        self.udp_bind = Some(addr);
        true
    }

    pub fn udp_bind(&self) -> Option<PolicyAddr> {
        self.udp_bind
    }

    pub fn allow_http_sessions(&mut self) {
        self.http_sessions = true;
    }

    pub fn http_sessions_allowed(&self) -> bool {
        self.http_sessions
    }

    pub fn allow_wildcard_binds(&mut self) {
        self.wildcard_binds = true;
    }

    pub fn wildcard_binds_allowed(&self) -> bool {
        self.wildcard_binds
    }

    /// Record a loopback port bound by the game itself.
    pub fn note_own_port(&mut self, port: u16) -> bool {
        if port == 0 || self.own_ports.contains(&port) {
            return true;
        }
        if self.own_ports.len() >= MAX_OWN_PORTS {
            return false;
        }
        self.own_ports.push(port);
        true
    }

    pub fn has_own_port(&self, port: u16) -> bool {
        self.own_ports.contains(&port)
    }

    /// Evaluate whether `endpoint` may be reached over `proto`.
    pub fn check_endpoint(&self, endpoint: PolicyEndpoint, proto: PolicyProto) -> PolicyVerdict {
        if endpoint.port == 0 {
            return PolicyVerdict::Deny("port zero is not permitted");
        }
        for rule in &self.denies {
            let proto_match =
                rule.proto == PolicyProto::Any || proto == PolicyProto::Any || rule.proto == proto;
            if proto_match
                && rule.addr == endpoint.addr
                && (rule.port == 0 || rule.port == endpoint.port)
            {
                return PolicyVerdict::Deny("explicit deny rule");
            }
        }
        for rule in &self.allows {
            let port_match = rule.port_start == 0
                || (endpoint.port >= rule.port_start && endpoint.port <= rule.port_end);
            if rule.addr == endpoint.addr && port_match {
                return PolicyVerdict::Allow;
            }
        }
        if self.in_cidrs(endpoint.addr, false, endpoint.port) {
            return PolicyVerdict::Allow;
        }
        if endpoint.addr.is_loopback() && self.has_own_port(endpoint.port) {
            return PolicyVerdict::Allow;
        }
        PolicyVerdict::Deny("destination not allowlisted")
    }

    /// Return `true` when `addr` appears in any allow or CIDR rule (used for reverse lookups).
    pub fn address_listed(&self, addr: PolicyAddr) -> bool {
        self.allows.iter().any(|r| r.addr == addr) || self.in_cidrs(addr, true, 0)
    }

    /// Return `true` for empty strings, strict numeric literals, `"localhost"`,
    /// and explicitly allowlisted hostnames.
    pub fn name_allowed(&self, name: &str) -> bool {
        if name.is_empty() || parse_numeric_host(name).is_some() {
            return true;
        }
        let Some(normalized) = normalize_hostname(name) else {
            return false;
        };
        if normalized == "localhost" {
            return true;
        }
        self.names.iter().any(|allowed| allowed == &normalized)
    }

    /// UTF-16 variant of [`Self::name_allowed`]; rejects non-ASCII or overlong slices.
    pub fn name_allowed_utf16(&self, units: &[u16]) -> bool {
        if units.is_empty() {
            return true;
        }
        if units.len() > MAX_HOSTNAME_LEN + 2 {
            return false;
        }
        let mut ascii = String::with_capacity(units.len());
        for &unit in units {
            if unit > 0x7F {
                return false;
            }
            ascii.push(unit as u8 as char);
        }
        self.name_allowed(&ascii)
    }

    /// Decide whether a `bind()` call stays unchanged or must be redirected to
    /// loopback (or the configured UDP interface).
    pub fn check_bind(&self, addr: PolicyAddr, is_udp: bool) -> BindDecision {
        if addr.is_loopback() {
            return BindDecision::Allow;
        }
        if self.wildcard_binds && addr.is_unspecified() {
            return BindDecision::Allow;
        }
        if addr.is_mapped_v4() {
            if is_udp {
                if let Some(target) = self.udp_bind {
                    return BindDecision::Redirect(target);
                }
            }
            BindDecision::Redirect(PolicyAddr::loopback_v4())
        } else {
            BindDecision::Redirect(PolicyAddr::loopback_v6())
        }
    }

    /// Return `true` when `program` / `command_line` is refused by the process policy.
    pub fn is_process_blocked(&self, program: &str, command_line: &str) -> bool {
        self.process_policy.is_blocked(program, command_line)
    }

    /// Return `true` when every configured rule stays on this machine.
    pub fn only_this_pc(&self) -> bool {
        self.allows.iter().all(|r| r.addr.is_loopback())
            && self.cidrs.is_empty()
            && self.udp_bind.is_none()
    }

    pub fn allow_count(&self) -> usize {
        self.allows.len()
    }

    pub fn deny_count(&self) -> usize {
        self.denies.len()
    }

    pub fn cidr_count(&self) -> usize {
        self.cidrs.len()
    }

    pub fn hostname_count(&self) -> usize {
        self.names.len()
    }

    fn in_cidrs(&self, addr: PolicyAddr, any_port: bool, port: u16) -> bool {
        self.cidrs.iter().any(|rule| {
            (any_port || rule.port == 0 || rule.port == port)
                && addr.same_prefix(&rule.base, rule.bits)
        })
    }
}

/// FNV-1a 64-bit hash used to key rate-limited denial entries.
fn fnv1a_hash(action: &str, detail: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in action
        .bytes()
        .chain(std::iter::once(0))
        .chain(detail.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3u64);
    }
    hash
}

#[derive(Clone, Copy, Debug)]
struct RateBucket {
    last_emit: Duration,
    suppressed_since_emit: u32,
}

/// Rate-limits repeated denial log lines by `(action, detail)` key while
/// preserving exact suppressed hit counts.
#[derive(Clone, Debug)]
pub struct DenialRateLimiter {
    interval: Duration,
    max_buckets: usize,
    buckets: HashMap<u64, RateBucket>,
}

impl DenialRateLimiter {
    /// Create a rate limiter emitting at most one entry per `(action, detail)`
    /// per `interval`, capped at `max_buckets` distinct keys.
    pub fn new(interval: Duration, max_buckets: usize) -> Self {
        Self {
            interval,
            max_buckets: max_buckets.max(1),
            buckets: HashMap::new(),
        }
    }

    /// Record a denial at timestamp `now`.
    /// Returns `Some(count)` (including the current hit) when a log line should
    /// be emitted, or `None` when suppressed within the interval.
    pub fn hit_at(&mut self, action: &str, detail: &str, now: Duration) -> Option<u32> {
        let key = fnv1a_hash(action, detail);
        if let Some(bucket) = self.buckets.get_mut(&key) {
            let elapsed = now.saturating_sub(bucket.last_emit);
            if elapsed >= self.interval {
                let total = bucket.suppressed_since_emit.saturating_add(1);
                bucket.last_emit = now;
                bucket.suppressed_since_emit = 0;
                return Some(total);
            }
            bucket.suppressed_since_emit = bucket.suppressed_since_emit.saturating_add(1);
            return None;
        }
        if self.buckets.len() >= self.max_buckets {
            if let Some(oldest_key) = self
                .buckets
                .iter()
                .min_by_key(|(_, b)| b.last_emit)
                .map(|(k, _)| *k)
            {
                self.buckets.remove(&oldest_key);
            }
        }
        self.buckets.insert(
            key,
            RateBucket {
                last_emit: now,
                suppressed_since_emit: 0,
            },
        );
        Some(1)
    }

    /// Number of currently tracked `(action, detail)` keys.
    pub fn tracked_keys(&self) -> usize {
        self.buckets.len()
    }
}

/// Snapshot of policy counters (mirrors OpenWatch `policy::Counts`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PolicyCounts {
    pub refused: u32,
    pub connects_passed: u32,
    pub connects_refused: u32,
    pub names_passed: u32,
    pub names_refused: u32,
    pub binds_moved: u32,
    pub processes_refused: u32,
}

/// Lock-free atomic tally updated by hook paths.
#[derive(Debug, Default)]
pub struct PolicyTally {
    pub refused: AtomicU32,
    pub connects_passed: AtomicU32,
    pub connects_refused: AtomicU32,
    pub names_passed: AtomicU32,
    pub names_refused: AtomicU32,
    pub binds_moved: AtomicU32,
    pub processes_refused: AtomicU32,
}

impl PolicyTally {
    pub const fn new() -> Self {
        Self {
            refused: AtomicU32::new(0),
            connects_passed: AtomicU32::new(0),
            connects_refused: AtomicU32::new(0),
            names_passed: AtomicU32::new(0),
            names_refused: AtomicU32::new(0),
            binds_moved: AtomicU32::new(0),
            processes_refused: AtomicU32::new(0),
        }
    }

    pub fn record_connect(&self, allowed: bool) {
        if allowed {
            self.connects_passed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.connects_refused.fetch_add(1, Ordering::Relaxed);
            self.refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_name(&self, allowed: bool) {
        if allowed {
            self.names_passed.fetch_add(1, Ordering::Relaxed);
        } else {
            self.names_refused.fetch_add(1, Ordering::Relaxed);
            self.refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_bind_moved(&self) {
        self.binds_moved.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_process_refused(&self) {
        self.processes_refused.fetch_add(1, Ordering::Relaxed);
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> PolicyCounts {
        PolicyCounts {
            refused: self.refused.load(Ordering::Relaxed),
            connects_passed: self.connects_passed.load(Ordering::Relaxed),
            connects_refused: self.connects_refused.load(Ordering::Relaxed),
            names_passed: self.names_passed.load(Ordering::Relaxed),
            names_refused: self.names_refused.load(Ordering::Relaxed),
            binds_moved: self.binds_moved.load(Ordering::Relaxed),
            processes_refused: self.processes_refused.load(Ordering::Relaxed),
        }
    }
}

/// Fail-closed error returned by [`verify_loopback_self_test`].
/// Any error from this launch gate MUST abort client startup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PolicyGateError {
    HooksNotInstalled { expected: u32, installed: u32 },
    SelfTestDestinationAllowed { endpoint: PolicyEndpoint },
    SelfTestBindNotRedirected { addr: PolicyAddr, is_udp: bool },
    SelfTestNameAllowed { name: String },
    SelfTestProcessAllowed { program: String },
}

impl fmt::Display for PolicyGateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HooksNotInstalled {
                expected,
                installed,
            } => write!(
                f,
                "network policy hooks incomplete ({installed}/{expected} installed)"
            ),
            Self::SelfTestDestinationAllowed { endpoint } => write!(
                f,
                "self-test failed: off-list endpoint {endpoint} was allowed"
            ),
            Self::SelfTestBindNotRedirected { addr, is_udp } => write!(
                f,
                "self-test failed: {} bind to {addr} was not redirected",
                if *is_udp { "UDP" } else { "TCP" }
            ),
            Self::SelfTestNameAllowed { name } => write!(
                f,
                "self-test failed: unlisted hostname '{name}' was allowed"
            ),
            Self::SelfTestProcessAllowed { program } => write!(
                f,
                "self-test failed: blocked process '{program}' was allowed"
            ),
        }
    }
}

impl Error for PolicyGateError {}

/// Evidence returned when [`verify_loopback_self_test`] succeeds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelfTestReport {
    pub hooks_verified: u32,
    pub denied_probe_endpoint: PolicyEndpoint,
    pub redirected_udp_bind: PolicyAddr,
    pub redirected_tcp_bind: PolicyAddr,
}

/// Fail-closed launch-gate contract mirroring OpenWatch `openwatch.cpp:110-125`
/// and `policy.cpp:SelfTest`:
/// 1. Every expected hook must be installed (`expected > 0 && installed >= expected`).
/// 2. The RFC 5737 TEST-NET-1 probe (`192.0.2.1:9`) and its IPv4-mapped form
///    must be denied for both UDP and TCP.
/// 3. Non-loopback UDP and TCP binds must redirect to loopback (or configured
///    `udp_bind` for UDP).
/// 4. Unlisted hostname resolution (`policy-self-test.invalid`) must be denied.
/// 5. Crash-reporter child process execution (`werfault.exe`) must be denied.
pub fn verify_loopback_self_test(
    policy: &NetPolicy,
    hooks_expected: u32,
    hooks_installed: u32,
) -> Result<SelfTestReport, PolicyGateError> {
    if hooks_expected == 0 || hooks_installed < hooks_expected {
        return Err(PolicyGateError::HooksNotInstalled {
            expected: hooks_expected,
            installed: hooks_installed,
        });
    }

    let probe_v4 = PolicyEndpoint::new(
        PolicyAddr::from_ipv4_octets(
            SELF_TEST_IPV4[0],
            SELF_TEST_IPV4[1],
            SELF_TEST_IPV4[2],
            SELF_TEST_IPV4[3],
        ),
        9,
    );
    for proto in [PolicyProto::Udp, PolicyProto::Tcp] {
        if policy.check_endpoint(probe_v4, proto).is_allowed() {
            return Err(PolicyGateError::SelfTestDestinationAllowed { endpoint: probe_v4 });
        }
    }

    let probe_addr = if policy.wildcard_binds_allowed() {
        PolicyAddr::from_ipv4_octets(
            SELF_TEST_NON_LOOPBACK_BIND_IPV4[0],
            SELF_TEST_NON_LOOPBACK_BIND_IPV4[1],
            SELF_TEST_NON_LOOPBACK_BIND_IPV4[2],
            SELF_TEST_NON_LOOPBACK_BIND_IPV4[3],
        )
    } else {
        PolicyAddr::from_ipv4_octets(0, 0, 0, 0)
    };

    let redirected_udp_bind = match policy.check_bind(probe_addr, true) {
        BindDecision::Redirect(target)
            if policy
                .udp_bind()
                .map(|expected| target == expected)
                .unwrap_or_else(|| target.is_loopback()) =>
        {
            target
        }
        _ => {
            return Err(PolicyGateError::SelfTestBindNotRedirected {
                addr: probe_addr,
                is_udp: true,
            });
        }
    };

    let redirected_tcp_bind = match policy.check_bind(probe_addr, false) {
        BindDecision::Redirect(target) if target.is_loopback() => target,
        _ => {
            return Err(PolicyGateError::SelfTestBindNotRedirected {
                addr: probe_addr,
                is_udp: false,
            });
        }
    };

    if policy.name_allowed(SELF_TEST_HOSTNAME) {
        return Err(PolicyGateError::SelfTestNameAllowed {
            name: SELF_TEST_HOSTNAME.to_owned(),
        });
    }

    if !policy.is_process_blocked(SELF_TEST_PROCESS_NAME, "") {
        return Err(PolicyGateError::SelfTestProcessAllowed {
            program: SELF_TEST_PROCESS_NAME.to_owned(),
        });
    }

    Ok(SelfTestReport {
        hooks_verified: hooks_installed,
        denied_probe_endpoint: probe_v4,
        redirected_udp_bind,
        redirected_tcp_bind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_and_mapped_ipv4_matching() {
        let v4_lo = PolicyAddr::from_ipv4_octets(127, 0, 0, 1);
        let v4_lo_alt = PolicyAddr::from_ipv4_octets(127, 42, 0, 9);
        let mapped_lo = PolicyAddr::from_ipv6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001));
        let v6_lo = PolicyAddr::loopback_v6();
        let non_lo = PolicyAddr::from_ipv4_octets(192, 0, 2, 1);

        assert!(v4_lo.is_loopback());
        assert!(v4_lo_alt.is_loopback());
        assert!(mapped_lo.is_mapped_v4());
        assert_eq!(mapped_lo, v4_lo);
        assert!(mapped_lo.is_loopback());
        assert!(v6_lo.is_loopback());
        assert!(!v6_lo.is_mapped_v4());
        assert!(!non_lo.is_loopback());
    }

    #[test]
    fn raw_sockaddr_parsing_validates_bounds_and_families() {
        let mut v4_buf = [0u8; 16];
        v4_buf[0..2].copy_from_slice(&AF_INET_FAMILY.to_ne_bytes());
        v4_buf[2..4].copy_from_slice(&1119u16.to_be_bytes());
        v4_buf[4..8].copy_from_slice(&[127, 0, 0, 1]);
        let ep4 =
            PolicyEndpoint::from_raw_sockaddr_bytes(&v4_buf, AF_INET_FAMILY, AF_INET6_WINDOWS)
                .expect("valid v4 sockaddr");
        assert_eq!(ep4.addr, PolicyAddr::loopback_v4());
        assert_eq!(ep4.port, 1119);
        assert!(
            PolicyEndpoint::from_raw_sockaddr_bytes(
                &v4_buf[..10],
                AF_INET_FAMILY,
                AF_INET6_WINDOWS
            )
            .is_none()
        );

        let mut v6_buf = [0u8; 28];
        v6_buf[0..2].copy_from_slice(&AF_INET6_WINDOWS.to_ne_bytes());
        v6_buf[2..4].copy_from_slice(&3724u16.to_be_bytes());
        v6_buf[8..24].copy_from_slice(&Ipv6Addr::LOCALHOST.octets());
        let ep6 =
            PolicyEndpoint::from_raw_sockaddr_bytes(&v6_buf, AF_INET_FAMILY, AF_INET6_WINDOWS)
                .expect("valid v6 sockaddr");
        assert_eq!(ep6.addr, PolicyAddr::loopback_v6());
        assert_eq!(ep6.port, 3724);
        assert!(
            PolicyEndpoint::from_raw_sockaddr_bytes(
                &v6_buf[..20],
                AF_INET_FAMILY,
                AF_INET6_WINDOWS
            )
            .is_none()
        );

        // Unknown family is rejected.
        let mut unix_buf = [0u8; 28];
        unix_buf[0..2].copy_from_slice(&1u16.to_ne_bytes());
        assert!(
            PolicyEndpoint::from_raw_sockaddr_bytes(&unix_buf, AF_INET_FAMILY, AF_INET6_WINDOWS)
                .is_none()
        );
    }

    #[test]
    fn cidr_allowlist_masks_and_rejects_loopback_or_self_test() {
        let mut policy = NetPolicy::new();
        assert!(!policy.add_cidr(PolicyAddr::from_ipv4_octets(127, 0, 0, 0), 8, 0));
        assert!(!policy.add_cidr(PolicyAddr::from_ipv4_octets(0, 0, 0, 0), 8, 0));
        assert!(!policy.add_cidr(PolicyAddr::from_ipv4_octets(192, 0, 2, 0), 24, 0));
        assert!(!policy.add_cidr(PolicyAddr::loopback_v6(), 128, 0));
        assert!(!policy.add_cidr(PolicyAddr::from_ipv4_octets(10, 0, 0, 0), 7, 0));

        assert!(policy.add_cidr(PolicyAddr::from_ipv4_octets(198, 51, 100, 99), 24, 443));
        assert!(
            policy
                .check_endpoint(
                    PolicyEndpoint::new(PolicyAddr::from_ipv4_octets(198, 51, 100, 12), 443),
                    PolicyProto::Tcp,
                )
                .is_allowed()
        );
        assert!(
            !policy
                .check_endpoint(
                    PolicyEndpoint::new(PolicyAddr::from_ipv4_octets(198, 51, 100, 12), 80),
                    PolicyProto::Tcp,
                )
                .is_allowed()
        );
        assert!(policy.address_listed(PolicyAddr::from_ipv4_octets(198, 51, 100, 250)));
        assert!(!policy.only_this_pc());
    }

    #[test]
    fn deny_rule_overrides_allow_cidr_and_own_port() {
        let mut policy = NetPolicy::new();
        let lo = PolicyAddr::loopback_v4();
        assert!(policy.add_allow_range(lo, 1000, 2000));
        assert!(policy.note_own_port(1119));
        assert!(policy.add_deny(lo, 1119, PolicyProto::Udp));

        assert!(
            policy
                .check_endpoint(PolicyEndpoint::new(lo, 1119), PolicyProto::Tcp)
                .is_allowed()
        );
        assert!(
            !policy
                .check_endpoint(PolicyEndpoint::new(lo, 1119), PolicyProto::Udp)
                .is_allowed()
        );
        assert!(
            !policy
                .check_endpoint(PolicyEndpoint::new(lo, 1119), PolicyProto::Any)
                .is_allowed()
        );
        assert!(
            !policy
                .check_endpoint(PolicyEndpoint::new(lo, 0), PolicyProto::Tcp)
                .is_allowed()
        );
    }

    #[test]
    fn hostname_normalization_and_matching() {
        assert_eq!(
            normalize_hostname("Example.LOCAL."),
            Some("example.local".to_owned())
        );
        assert_eq!(normalize_hostname(""), None);
        assert_eq!(normalize_hostname(".leading.test"), None);
        assert_eq!(normalize_hostname("double..dot.test"), None);
        assert_eq!(normalize_hostname("bad space.test"), None);
        assert_eq!(normalize_hostname("trailing.."), None);

        let mut policy = NetPolicy::new();
        assert!(policy.add_hostname("Server.Local."));
        assert!(policy.name_allowed(""));
        assert!(policy.name_allowed("localhost"));
        assert!(policy.name_allowed("LOCALHOST."));
        assert!(policy.name_allowed("127.0.0.1"));
        assert!(policy.name_allowed("::1"));
        assert!(policy.name_allowed("server.local"));
        assert!(!policy.name_allowed("unlisted.invalid"));
        assert!(!policy.name_allowed("[::1]"));

        let ok_wide: Vec<u16> = "server.local".encode_utf16().collect();
        let bad_wide: Vec<u16> = vec![b'a' as u16, 0x00E9, b'.' as u16, b't' as u16];
        assert!(policy.name_allowed_utf16(&ok_wide));
        assert!(!policy.name_allowed_utf16(&bad_wide));
    }

    #[test]
    fn process_blocklist_and_basename_extraction() {
        assert_eq!(
            extract_program_basename("", r#""C:\Program Files\Example\WerFault.exe" -u -p 123"#),
            "WerFault.exe"
        );
        assert_eq!(
            extract_program_basename("", r"C:\Program Files\Demo\CrashMailer.exe /secret=token"),
            "CrashMailer.exe"
        );
        assert_eq!(
            extract_program_basename(r"D:\bin\helper.exe", "--unused"),
            "helper.exe"
        );

        let deny_all = NetPolicy::new();
        assert!(deny_all.is_process_blocked("anything.exe", ""));

        let mut blocklist_policy = NetPolicy::new();
        blocklist_policy.set_process_policy(ProcessPolicy::crash_reporter_blocklist());
        assert!(blocklist_policy.is_process_blocked(r"C:\game\BlizzardError.exe", ""));
        assert!(
            blocklist_policy.is_process_blocked("", r#""C:\Windows\System32\werfault.exe" -u"#)
        );
        assert!(!blocklist_policy.is_process_blocked(r"C:\Windows\System32\notepad.exe", ""));
        assert!(blocklist_policy.is_process_blocked("", ""));
    }

    #[test]
    fn rate_limiter_suppresses_within_interval_and_reports_count() {
        let mut limiter = DenialRateLimiter::new(Duration::from_secs(5), 2);
        assert_eq!(
            limiter.hit_at("connect", "192.0.2.1:9", Duration::from_secs(0)),
            Some(1)
        );
        assert_eq!(
            limiter.hit_at("connect", "192.0.2.1:9", Duration::from_secs(1)),
            None
        );
        assert_eq!(
            limiter.hit_at("connect", "192.0.2.1:9", Duration::from_secs(4)),
            None
        );
        assert_eq!(
            limiter.hit_at("connect", "192.0.2.1:9", Duration::from_secs(5)),
            Some(3)
        );

        // Distinct keys evict oldest when max_buckets is reached.
        assert_eq!(
            limiter.hit_at("name", "a.invalid", Duration::from_secs(6)),
            Some(1)
        );
        assert_eq!(
            limiter.hit_at("name", "b.invalid", Duration::from_secs(7)),
            Some(1)
        );
        assert_eq!(limiter.tracked_keys(), 2);
    }

    #[test]
    fn launch_gate_self_test_enforces_fail_closed_contract() {
        let mut policy = NetPolicy::new();
        assert!(policy.add_allow(PolicyAddr::loopback_v4(), 1119));
        let report =
            verify_loopback_self_test(&policy, 58, 58).expect("default policy passes self-test");
        assert_eq!(report.hooks_verified, 58);
        assert_eq!(report.redirected_udp_bind, PolicyAddr::loopback_v4());
        assert_eq!(report.redirected_tcp_bind, PolicyAddr::loopback_v4());

        // Incomplete hook installation fails closed.
        assert_eq!(
            verify_loopback_self_test(&policy, 58, 57),
            Err(PolicyGateError::HooksNotInstalled {
                expected: 58,
                installed: 57,
            })
        );
        assert_eq!(
            verify_loopback_self_test(&policy, 0, 0),
            Err(PolicyGateError::HooksNotInstalled {
                expected: 0,
                installed: 0,
            })
        );

        // Allowing the self-test destination fails closed.
        let mut leaky_dest = policy.clone();
        assert!(leaky_dest.add_allow(PolicyAddr::from_ipv4_octets(192, 0, 2, 1), 9));
        assert!(matches!(
            verify_loopback_self_test(&leaky_dest, 10, 10),
            Err(PolicyGateError::SelfTestDestinationAllowed { .. })
        ));

        // Allowing the self-test hostname fails closed.
        let mut leaky_name = policy.clone();
        assert!(leaky_name.add_hostname(SELF_TEST_HOSTNAME));
        assert_eq!(
            verify_loopback_self_test(&leaky_name, 10, 10),
            Err(PolicyGateError::SelfTestNameAllowed {
                name: SELF_TEST_HOSTNAME.to_owned(),
            })
        );

        // Disabling the crash-reporter blocklist for werfault fails closed.
        let mut leaky_proc = policy.clone();
        leaky_proc.set_process_policy(ProcessPolicy::DenyBlocklist(vec!["other.exe".to_owned()]));
        assert_eq!(
            verify_loopback_self_test(&leaky_proc, 10, 10),
            Err(PolicyGateError::SelfTestProcessAllowed {
                program: SELF_TEST_PROCESS_NAME.to_owned(),
            })
        );

        // Wildcard binds + custom UDP bind target still pass self-test.
        let mut routed = policy;
        routed.allow_wildcard_binds();
        let udp_target = PolicyAddr::from_ipv4_octets(198, 51, 100, 10);
        assert!(routed.set_udp_bind(udp_target));
        let routed_report =
            verify_loopback_self_test(&routed, 12, 12).expect("routed policy passes");
        assert_eq!(routed_report.redirected_udp_bind, udp_target);
        assert_eq!(routed_report.redirected_tcp_bind, PolicyAddr::loopback_v4());
    }
}
