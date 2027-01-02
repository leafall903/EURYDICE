//! Optional `ssh://` OpenSSH local port-forward tunnel parser and argv builder.
//!
//! Adapted from OpenWatch `internal/sshtunnel/sshtunnel.go`
//! (OpenWatch Snapshot License 1.0, commit `45b5c2ce`).
//! Parses `ssh://USER@HOST[:PORT]/TARGET[:PORT]` strictly and constructs an
//! OpenSSH argv directly with zero shell interpolation, pinning all forwards to
//! `127.0.0.1` and disabling config files, agent/X11 forwarding, and local
//! command execution.

use std::{
    error::Error,
    fmt,
    net::IpAddr,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
};

/// URI prefix identifying an SSH-tunneled server address.
pub const SSH_SCHEME: &str = "ssh://";

/// Default SSH server port when omitted from `HOST[:PORT]`.
pub const DEFAULT_SSH_PORT: u16 = 22;

/// Default target sign-on port when omitted from `TARGET[:PORT]`.
pub const DEFAULT_SIGNON_PORT: u16 = 3726;

/// Default lobby TCP port forwarded alongside sign-on when using `with_default_game_ports`.
pub const DEFAULT_LOBBY_PORT: u16 = 3724;

/// Default game-over-TCP port forwarded alongside sign-on when using `with_default_game_ports`.
pub const DEFAULT_GAME_TCP_PORT: u16 = 3731;

/// Maximum length for SSH login user, SSH host, or tunnel target host.
pub const MAX_SSH_NAME_LEN: usize = 253;

/// Session command that forces OpenSSH `< 10.1` sshd to set `TCP_NODELAY`.
pub const HOLD_COMMAND: &str = "sleep 2147483647";

/// Error returned when parsing an `ssh://` address or building OpenSSH arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTunnelError {
    pub message: String,
}

impl SshTunnelError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for SshTunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl Error for SshTunnelError {}

/// Parsed `ssh://USER@HOST[:PORT]/TARGET[:PORT]` tunnel address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshTunnelAddress {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub target: String,
    pub target_port: u16,
    pub forwards: Vec<u16>,
}

impl SshTunnelAddress {
    /// Parse an `ssh://USER@HOST[:PORT]/TARGET[:PORT]` string.
    ///
    /// Returns `Ok(None)` if `value` does not begin with `ssh://`.
    pub fn parse(value: &str) -> Result<Option<Self>, SshTunnelError> {
        let Some(rest) = value.strip_prefix(SSH_SCHEME) else {
            return Ok(None);
        };
        let bad = |why: &str| {
            SshTunnelError::new(format!(
                "{value:?}: {why}; expected ssh://USER@HOST[:PORT]/TARGET[:PORT]"
            ))
        };

        if rest.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(bad("contains whitespace or control characters"));
        }
        if rest.contains('?') || rest.contains('#') {
            return Err(bad("query strings and fragments are not allowed"));
        }

        let Some((login, raw_dest)) = rest.split_once('/') else {
            return Err(bad("missing TARGET after '/'"));
        };
        let dest = raw_dest.strip_suffix('/').unwrap_or(raw_dest);
        if dest.is_empty() || dest.contains('/') {
            return Err(bad("TARGET must be a single HOST[:PORT] segment"));
        }

        let Some((user, host_part)) = login.split_once('@') else {
            return Err(bad("missing USER@ before SSH host"));
        };
        if !is_safe_ssh_name(user) {
            return Err(bad(
                "USER must contain only [A-Za-z0-9._-] and not start with '-'",
            ));
        }

        let (host, port) = parse_host_port(host_part, DEFAULT_SSH_PORT)
            .map_err(|why| bad(&format!("invalid SSH server {why}")))?;
        let (target, target_port) = parse_host_port(dest, DEFAULT_SIGNON_PORT)
            .map_err(|why| bad(&format!("invalid TARGET {why}")))?;

        Ok(Some(Self {
            user: user.to_owned(),
            host,
            port,
            target,
            target_port,
            forwards: vec![target_port],
        }))
    }

    /// Replace the list of forwarded TCP ports, ignoring duplicates and zero.
    pub fn with_forwards(mut self, ports: impl IntoIterator<Item = u16>) -> Self {
        let mut unique = Vec::new();
        for port in ports {
            if port != 0 && !unique.contains(&port) {
                unique.push(port);
            }
        }
        self.forwards = unique;
        self
    }

    /// Populate default ORPHEUS TCP forwards (`target_port`, lobby, game-over-TCP).
    pub fn with_default_game_ports(self) -> Self {
        let target_port = self.target_port;
        self.with_forwards([target_port, DEFAULT_LOBBY_PORT, DEFAULT_GAME_TCP_PORT])
    }

    /// Return the local loopback sign-on address (`127.0.0.1:<target_port>`).
    pub fn sign_on_loopback(&self) -> String {
        format!("127.0.0.1:{}", self.target_port)
    }

    /// Build a hardened OpenSSH argv vector with zero shell interpolation.
    pub fn build_ssh_args(
        &self,
        options: &SshCommandOptions,
    ) -> Result<Vec<String>, SshTunnelError> {
        if !is_safe_ssh_name(&self.user)
            || !is_safe_ssh_name(&self.host)
            || !is_safe_ssh_name(&self.target)
        {
            return Err(SshTunnelError::new(
                "SSH user, host, and target must match safe [A-Za-z0-9._-] names",
            ));
        }
        if self.port == 0 || self.target_port == 0 {
            return Err(SshTunnelError::new("SSH and target ports must be non-zero"));
        }

        let known_hosts_opt = match &options.known_hosts_file {
            Some(path) => {
                let text = validate_path_option(path, "known_hosts_file")?;
                format!("\"{}\"", text.replace('%', "%%"))
            }
            None => null_device_path().to_owned(),
        };
        let host_key_policy = if options.strict_host_key {
            "yes"
        } else {
            "accept-new"
        };

        let mut args = Vec::new();
        if !options.hold_session {
            args.push("-N".to_owned());
        }
        args.extend(
            [
                "-F",
                "none",
                "-T",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                &format!("StrictHostKeyChecking={host_key_policy}"),
                "-o",
                &format!("UserKnownHostsFile={known_hosts_opt}"),
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ForwardX11=no",
                "-o",
                "PermitLocalCommand=no",
                "-o",
                "ConnectTimeout=20",
                "-p",
                &self.port.to_string(),
            ]
            .into_iter()
            .map(str::to_owned),
        );

        if let Some(ip) = options.connect_host {
            args.push("-o".to_owned());
            args.push(format!("HostName={ip}"));
            args.push("-o".to_owned());
            args.push(format!("HostKeyAlias={}", self.host));
        }
        if let Some(key_file) = &options.key_file {
            let key_text = validate_path_option(key_file, "key_file")?;
            args.push("-i".to_owned());
            args.push(key_text);
        }
        if options.batch_mode {
            args.push("-o".to_owned());
            args.push("BatchMode=yes".to_owned());
        }
        for &port in &self.forwards {
            if port != 0 {
                args.push("-L".to_owned());
                args.push(format!("127.0.0.1:{port}:{}:{port}", self.target));
            }
        }
        args.push(format!("{}@{}", self.user, self.host));
        if options.hold_session {
            args.push(HOLD_COMMAND.to_owned());
        }
        Ok(args)
    }

    /// Build a `std::process::Command` invoking OpenSSH directly (no shell).
    pub fn build_command(
        &self,
        ssh_binary: &Path,
        options: &SshCommandOptions,
    ) -> Result<Command, SshTunnelError> {
        let args = self.build_ssh_args(options)?;
        let mut cmd = Command::new(ssh_binary);
        cmd.args(args);
        Ok(cmd)
    }
}

impl fmt::Display for SshTunnelAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SSH_SCHEME}{}@{}:{}/{}:{}",
            self.user, self.host, self.port, self.target, self.target_port
        )
    }
}

/// Options controlling OpenSSH argv generation for a tunnel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshCommandOptions {
    pub key_file: Option<PathBuf>,
    pub known_hosts_file: Option<PathBuf>,
    /// Optional resolved IP literal pinned via `-o HostName=<ip>` and `HostKeyAlias`.
    pub connect_host: Option<IpAddr>,
    pub batch_mode: bool,
    /// When `true`, executes `HOLD_COMMAND` so sshd `< 10.1` enables `TCP_NODELAY`.
    pub hold_session: bool,
    /// When `true`, enforces `StrictHostKeyChecking=yes` instead of `accept-new`.
    pub strict_host_key: bool,
}

/// Handle to a running OpenSSH tunnel process that terminates cleanly on drop.
pub struct SshTunnelHandle {
    address: SshTunnelAddress,
    child: Option<Child>,
}

impl SshTunnelHandle {
    /// Wrap a spawned OpenSSH child process for lifecycle management.
    pub fn new(address: SshTunnelAddress, child: Child) -> Self {
        Self {
            address,
            child: Some(child),
        }
    }

    pub fn address(&self) -> &SshTunnelAddress {
        &self.address
    }

    /// Terminate and wait for the OpenSSH child process if it is still running.
    pub fn stop(&mut self) -> Result<Option<ExitStatus>, SshTunnelError> {
        let Some(mut child) = self.child.take() else {
            return Ok(None);
        };
        if let Some(status) = child
            .try_wait()
            .map_err(|err| SshTunnelError::new(format!("poll ssh child failed: {err}")))?
        {
            return Ok(Some(status));
        }
        if let Err(err) = child.kill() {
            if let Some(status) = child.try_wait().map_err(|poll_err| {
                SshTunnelError::new(format!("poll ssh child failed: {poll_err}"))
            })? {
                return Ok(Some(status));
            }
            return Err(SshTunnelError::new(format!("kill ssh child failed: {err}")));
        }
        child
            .wait()
            .map(Some)
            .map_err(|err| SshTunnelError::new(format!("wait ssh child failed: {err}")))
    }
}

impl Drop for SshTunnelHandle {
    fn drop(&mut self) {
        if let Err(err) = self.stop() {
            orpheus_core::log_warn!("ssh_tunnel", "failed to stop ssh tunnel on drop: {err}");
        }
    }
}

fn parse_host_port(raw: &str, default_port: u16) -> Result<(String, u16), String> {
    if raw.is_empty() {
        return Err("is empty".to_owned());
    }
    let (host, port) = if let Some((h, p)) = raw.split_once(':') {
        if p.contains(':') || p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("port {p:?} is not a valid port number"));
        }
        let parsed: u16 = p
            .parse()
            .map_err(|_| format!("port {p:?} is out of range 1..=65535"))?;
        if parsed == 0 {
            return Err("port must be within 1..=65535".to_owned());
        }
        (h, parsed)
    } else {
        (raw, default_port)
    };
    if !is_safe_ssh_name(host) {
        return Err(format!(
            "host {host:?} must contain only [A-Za-z0-9._-] and not start with '-'"
        ));
    }
    Ok((host.to_ascii_lowercase(), port))
}

fn is_safe_ssh_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_SSH_NAME_LEN || bytes[0] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'.' || *b == b'-' || *b == b'_')
}

fn validate_path_option(path: &Path, label: &str) -> Result<String, SshTunnelError> {
    let text = path
        .to_str()
        .ok_or_else(|| SshTunnelError::new(format!("{label} path is not valid UTF-8")))?;
    if text.is_empty() || text.chars().any(|c| matches!(c, '"' | '\r' | '\n' | '\0')) {
        return Err(SshTunnelError::new(format!(
            "{label} path contains invalid characters"
        )));
    }
    Ok(text.to_owned())
}

const fn null_device_path() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn parses_valid_ssh_addresses_and_ignores_non_ssh_schemes() {
        assert_eq!(SshTunnelAddress::parse("127.0.0.1:3726").unwrap(), None);

        let a = SshTunnelAddress::parse("ssh://Alice@Jump.Example.COM/127.0.0.1")
            .unwrap()
            .unwrap();
        assert_eq!(a.user, "Alice");
        assert_eq!(a.host, "jump.example.com");
        assert_eq!(a.port, DEFAULT_SSH_PORT);
        assert_eq!(a.target, "127.0.0.1");
        assert_eq!(a.target_port, DEFAULT_SIGNON_PORT);
        assert_eq!(a.forwards, vec![DEFAULT_SIGNON_PORT]);
        assert_eq!(a.sign_on_loopback(), "127.0.0.1:3726");
        assert_eq!(
            a.to_string(),
            "ssh://Alice@jump.example.com:22/127.0.0.1:3726"
        );

        let b = SshTunnelAddress::parse("ssh://bob@bastion.local:2222/10.0.0.5:4000/")
            .unwrap()
            .unwrap()
            .with_default_game_ports();
        assert_eq!(b.port, 2222);
        assert_eq!(b.target, "10.0.0.5");
        assert_eq!(b.target_port, 4000);
        assert_eq!(
            b.forwards,
            vec![4000, DEFAULT_LOBBY_PORT, DEFAULT_GAME_TCP_PORT]
        );
    }

    #[test]
    fn rejects_malformed_and_injection_ssh_addresses() {
        for bad in [
            "ssh://",
            "ssh://user@host",
            "ssh://user@host/",
            "ssh://user@host/target/extra",
            "ssh://host/target",
            "ssh://-oProxyCommand=evil@host/target",
            "ssh://user@-host/target",
            "ssh://user@host/-target",
            "ssh://user@host:0/target",
            "ssh://user@host:70000/target",
            "ssh://user@host:+22/target",
            "ssh://user@host/target:abc",
            "ssh://user@host/target?x=1",
            "ssh://user@host/target#frag",
            "ssh://user;rm@host/target",
            "ssh://user@host/target\n",
        ] {
            assert!(
                SshTunnelAddress::parse(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn builds_safe_openssh_argv_without_shell_interpolation() {
        let addr = SshTunnelAddress::parse("ssh://alice@relay.example:2222/127.0.0.1:3726")
            .unwrap()
            .unwrap()
            .with_forwards([3726, 3724, 3731]);
        let opts = SshCommandOptions {
            key_file: Some(PathBuf::from("keys/id_ed25519")),
            known_hosts_file: Some(PathBuf::from("cfg/100%/known_hosts")),
            connect_host: Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10))),
            batch_mode: true,
            hold_session: false,
            strict_host_key: true,
        };
        let args = addr.build_ssh_args(&opts).unwrap();
        assert_eq!(args[0], "-N");
        assert!(args.windows(2).any(|w| w == ["-F", "none"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "StrictHostKeyChecking=yes"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "UserKnownHostsFile=\"cfg/100%%/known_hosts\""])
        );
        assert!(args.windows(2).any(|w| w == ["-o", "IdentitiesOnly=yes"]));
        assert!(args.windows(2).any(|w| w == ["-o", "ForwardAgent=no"]));
        assert!(args.windows(2).any(|w| w == ["-o", "ForwardX11=no"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "PermitLocalCommand=no"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "HostName=203.0.113.10"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "HostKeyAlias=relay.example"])
        );
        assert!(args.windows(2).any(|w| w == ["-o", "BatchMode=yes"]));
        assert!(args.windows(2).any(|w| w == ["-i", "keys/id_ed25519"]));
        assert!(
            args.windows(2)
                .any(|w| w == ["-L", "127.0.0.1:3726:127.0.0.1:3726"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-L", "127.0.0.1:3724:127.0.0.1:3724"])
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-L", "127.0.0.1:3731:127.0.0.1:3731"])
        );
        assert_eq!(args.last().map(String::as_str), Some("alice@relay.example"));

        // hold_session omits -N and appends HOLD_COMMAND.
        let hold_opts = SshCommandOptions {
            hold_session: true,
            ..Default::default()
        };
        let hold_args = addr.build_ssh_args(&hold_opts).unwrap();
        assert!(!hold_args.iter().any(|a| a == "-N"));
        assert_eq!(hold_args.last().map(String::as_str), Some(HOLD_COMMAND));
    }
}
