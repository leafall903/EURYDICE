//! SRP-6a password authentication (3072-bit safe prime, g=5, SHA-256,
//! PBKDF2-HMAC-SHA256), fake-verifier anti-enumeration, signup-code gate, and
//! rotating ticket handoff.
//!
//! Provenance: adapted from OpenWatch Snapshot License 1.0, commit `45b5c2ce`
//! (`internal/srp/{srp,client,server,session,verifier}.go`,
//! `internal/passwords/passwords.go`, `internal/signon/signup.go`).
//!
//! Implemented with zero extra Cargo dependencies: fixed-width 3072-bit
//! Montgomery modular arithmetic, PBKDF2-HMAC-SHA256 (RFC 8018), and
//! constant-time proof/tag verification via `subtle` and `hmac`.
//! `Debug` and `Display` implementations never print passwords, salts,
//! verifiers, exponents, secrets, or session keys.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::sealed_channel::{ChannelKeys, derive_channel_keys};
use crate::signon_limits::{SignonLimits, failure_delay};
use crate::srp_math::{
    FAKE_BLOCKS, GENERATOR, GROUP_N, GROUP_N_MINUS_ONE, U3072, mont_ctx, mul_add_256,
};
use crate::ticket_store::{IssuedTicket, TicketStore};

type HmacSha256 = Hmac<Sha256>;

pub const GROUP_LEN: usize = crate::srp_math::GROUP_LEN;
pub const EXPONENT_LEN: usize = 32;
pub const SALT_LEN: usize = 16;
pub const MIN_SALT_LEN: usize = 8;
pub const MAX_SALT_LEN: usize = 64;
pub const MIN_SECRET_LEN: usize = 32;
pub const PROOF_LEN: usize = 32;
pub const KEY_LEN: usize = 32;
pub const TRANSCRIPT_LEN: usize = 32;

pub const DEFAULT_ITERATIONS: u32 = 600_000;
pub const ABSOLUTE_MIN_ITERATIONS: u32 = 1_000;
pub const MAX_ITERATIONS: u32 = 10_000_000;
pub const DEFAULT_MIN_ITERATIONS: u32 = 100_000;

pub const MAX_IDENTITY_LEN: usize = 255;
pub const MAX_PASSWORD_LEN: usize = 1024;

const MAX_SERVER_TRIES: usize = 8;
const X_LABEL: &[u8] = b"orpheus-srp-x-v1";
const SIGNUP_TAG_LABEL: &[u8] = b"orpheus signon v1 signup\0";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrpError {
    BadIdentity,
    BadPassword,
    BadSecret,
    BadVerifier,
    Stretch,
    WeakParameters,
    BadPublicValue,
    BadProof,
    Random,
    State,
}

impl fmt::Display for SrpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadIdentity => f.write_str("srp: invalid identity"),
            Self::BadPassword => f.write_str("srp: invalid password"),
            Self::BadSecret => f.write_str("srp: secret must be at least 32 bytes"),
            Self::BadVerifier => f.write_str("srp: malformed verifier record"),
            Self::Stretch => f.write_str("srp: password stretch failed"),
            Self::WeakParameters => {
                f.write_str("srp: iteration count or salt outside accepted range")
            }
            Self::BadPublicValue => f.write_str("srp: invalid public value"),
            Self::BadProof => f.write_str("srp: proof does not match"),
            Self::Random => f.write_str("srp: random source failed or returned degenerate value"),
            Self::State => f.write_str("srp: exchange already used or out of order"),
        }
    }
}

impl std::error::Error for SrpError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignUpError {
    /// Closed sign-ups, wrong code, or invalid verifier/tag.
    Refused,
    /// Account name already exists (only revealed after valid signup code).
    NameTaken,
    /// Account name failed policy (only revealed after valid signup code).
    NameNotAllowed,
}

impl fmt::Display for SignUpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused => f.write_str("signon: sign-up refused"),
            Self::NameTaken => f.write_str("signon: account name already exists"),
            Self::NameNotAllowed => f.write_str("signon: account name is not allowed"),
        }
    }
}

impl std::error::Error for SignUpError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginError {
    /// Generic refusal that never leaks whether the account exists.
    Refused { retry_after: Duration },
    /// Rate limiter refused the attempt before proof verification.
    RateLimited { retry_after: Duration },
    /// Ticket or channel key handoff failed after proof verification.
    HandoffFailed,
}

impl fmt::Display for LoginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused { .. } => f.write_str("signon: login refused"),
            Self::RateLimited { .. } => f.write_str("signon: login rate limited"),
            Self::HandoffFailed => f.write_str("signon: session handoff failed"),
        }
    }
}

impl std::error::Error for LoginError {}

/// Stored account password verifier (`V = PAD(g^x mod N)`).
#[derive(Clone, PartialEq, Eq)]
pub struct Verifier {
    pub salt: Vec<u8>,
    pub v: [u8; GROUP_LEN],
    pub iterations: u32,
}

impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Verifier{{salt: {} bytes, v: {} bytes, iterations: {}}}",
            self.salt.len(),
            self.v.len(),
            self.iterations
        )
    }
}

impl fmt::Display for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Completed SRP-6a session output: 32-byte session key and 32-byte transcript.
#[derive(Clone)]
pub struct SrpSession {
    key: [u8; KEY_LEN],
    transcript: [u8; TRANSCRIPT_LEN],
}

impl SrpSession {
    pub fn key(&self) -> &[u8; KEY_LEN] {
        &self.key
    }

    pub fn transcript(&self) -> &[u8; TRANSCRIPT_LEN] {
        &self.transcript
    }
}

impl fmt::Debug for SrpSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SrpSession{key: 32 bytes, transcript: 32 bytes}")
    }
}

impl fmt::Display for SrpSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ServerState {
    New,
    Used,
}

/// Server half of a single SRP-6a exchange. Single-use only.
pub struct SrpServer {
    state: ServerState,
    identity: String,
    salt: Vec<u8>,
    v: U3072,
    b: [u8; EXPONENT_LEN],
    pub_b: U3072,
}

impl fmt::Debug for SrpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.state {
            ServerState::New => "new",
            ServerState::Used => "used",
        };
        write!(f, "SrpServer{{{state}}}")
    }
}

impl fmt::Display for SrpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl SrpServer {
    pub fn new(identity: &str, verifier: &Verifier) -> Result<(Self, [u8; GROUP_LEN]), SrpError> {
        Self::new_with_rng(identity, verifier, os_random)
    }

    pub fn new_with_rng(
        identity: &str,
        verifier: &Verifier,
        mut rng: impl FnMut(&mut [u8]) -> io::Result<()>,
    ) -> Result<(Self, [u8; GROUP_LEN]), SrpError> {
        check_identity(identity)?;
        let v = check_verifier(verifier)?;
        let ctx = mont_ctx();
        let mult_k = mult_k();
        let kv = ctx.mul_mod(&mult_k, &v);
        let g = U3072::from_u64(GENERATOR);

        for _ in 0..MAX_SERVER_TRIES {
            let b = random_exponent(&mut rng)?;
            let gb = ctx.pow_mod(&g, &b);
            let pub_b = gb.add_mod(&kv, &GROUP_N);
            if pub_b.is_zero() {
                continue;
            }
            let b_bytes = pub_b.to_be_bytes();
            let server = Self {
                state: ServerState::New,
                identity: identity.to_owned(),
                salt: verifier.salt.clone(),
                v,
                b,
                pub_b,
            };
            return Ok((server, b_bytes));
        }
        Err(SrpError::Random)
    }

    /// Verify client `A` and `M1`, returning `(M2, SrpSession)`.
    ///
    /// Transitions to `Used` before any check so replaying `A`/`M1` always fails
    /// with [`SrpError::State`].
    pub fn finish(
        &mut self,
        a_bytes: &[u8],
        m1: &[u8],
    ) -> Result<([u8; PROOF_LEN], SrpSession), SrpError> {
        if self.state != ServerState::New {
            return Err(SrpError::State);
        }
        self.state = ServerState::Used;

        let pub_a = parse_public(a_bytes)?;
        let u_bytes = compute_u_bytes(&pub_a, &self.pub_b);
        if is_all_zero(&u_bytes) {
            return Err(SrpError::BadPublicValue);
        }
        let ctx = mont_ctx();
        let vu = ctx.pow_mod(&self.v, &u_bytes);
        let base = pub_a.mul_mod_with(&vu, ctx);
        let secret = ctx.pow_mod(&base, &self.b);
        if secret.is_zero() {
            return Err(SrpError::BadPublicValue);
        }
        let key = session_key(&secret);
        let want_m1 = client_proof(&self.identity, &self.salt, &pub_a, &self.pub_b, &key);
        if m1.len() != PROOF_LEN || !bool::from(m1.ct_eq(&want_m1)) {
            return Err(SrpError::BadProof);
        }
        let t = transcript(&self.identity, &self.salt, &pub_a, &self.pub_b);
        let m2 = server_proof(&pub_a, &want_m1, &key);
        Ok((m2, SrpSession { key, transcript: t }))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClientState {
    New,
    Used,
    Proved,
    Done,
}

/// Client half of a single SRP-6a exchange. Single-use only.
pub struct SrpClient {
    state: ClientState,
    identity: String,
    min_iterations: u32,
    a: [u8; EXPONENT_LEN],
    pub_a: U3072,
    want_m2: [u8; PROOF_LEN],
    session: Option<SrpSession>,
}

impl fmt::Debug for SrpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = match self.state {
            ClientState::New => "new",
            ClientState::Used => "used",
            ClientState::Proved => "proved",
            ClientState::Done => "done",
        };
        write!(f, "SrpClient{{{state}}}")
    }
}

impl fmt::Display for SrpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl SrpClient {
    pub fn new(identity: &str) -> Result<(Self, [u8; GROUP_LEN]), SrpError> {
        Self::new_with_options(identity, DEFAULT_MIN_ITERATIONS, os_random)
    }

    pub fn new_with_options(
        identity: &str,
        min_iterations: u32,
        mut rng: impl FnMut(&mut [u8]) -> io::Result<()>,
    ) -> Result<(Self, [u8; GROUP_LEN]), SrpError> {
        check_identity(identity)?;
        if !iterations_in_range(min_iterations, ABSOLUTE_MIN_ITERATIONS) {
            return Err(SrpError::WeakParameters);
        }
        let a = random_exponent(&mut rng)?;
        let g = U3072::from_u64(GENERATOR);
        let pub_a = mont_ctx().pow_mod(&g, &a);
        let a_bytes = pub_a.to_be_bytes();
        let client = Self {
            state: ClientState::New,
            identity: identity.to_owned(),
            min_iterations,
            a,
            pub_a,
            want_m2: [0u8; PROOF_LEN],
            session: None,
        };
        Ok((client, a_bytes))
    }

    /// Process server `(salt, iterations, B)` and compute client proof `M1`.
    pub fn finish(
        &mut self,
        password: &[u8],
        salt: &[u8],
        iterations: u32,
        b_bytes: &[u8],
    ) -> Result<[u8; PROOF_LEN], SrpError> {
        if self.state != ClientState::New {
            return Err(SrpError::State);
        }
        self.state = ClientState::Used;

        let pub_b = parse_public(b_bytes)?;
        if !iterations_in_range(iterations, self.min_iterations) || !salt_in_range(salt) {
            return Err(SrpError::WeakParameters);
        }
        check_password(password)?;
        let u_bytes = compute_u_bytes(&self.pub_a, &pub_b);
        if is_all_zero(&u_bytes) {
            return Err(SrpError::BadPublicValue);
        }
        let x_bytes = derive_x_bytes(&self.identity, password, salt, iterations)?;
        let ctx = mont_ctx();
        let g = U3072::from_u64(GENERATOR);
        let gx = ctx.pow_mod(&g, &x_bytes);
        let kgx = ctx.mul_mod(&mult_k(), &gx);
        let base = pub_b.sub_mod(&kgx, &GROUP_N);
        if base.is_zero() {
            return Err(SrpError::BadPublicValue);
        }
        let exp_be = mul_add_256(&u_bytes, &x_bytes, &self.a);
        let secret = ctx.pow_mod(&base, &exp_be);
        let key = session_key(&secret);
        let m1 = client_proof(&self.identity, salt, &self.pub_a, &pub_b, &key);
        self.want_m2 = server_proof(&self.pub_a, &m1, &key);
        let t = transcript(&self.identity, salt, &self.pub_a, &pub_b);
        self.session = Some(SrpSession { key, transcript: t });
        self.state = ClientState::Proved;
        Ok(m1)
    }

    /// Verify server proof `M2` and return the established session.
    pub fn verify(&mut self, m2: &[u8]) -> Result<SrpSession, SrpError> {
        if self.state != ClientState::Proved {
            return Err(SrpError::State);
        }
        self.state = ClientState::Done;
        let session = self.session.take().ok_or(SrpError::State)?;
        if m2.len() != PROOF_LEN || !bool::from(m2.ct_eq(&self.want_m2)) {
            return Err(SrpError::BadProof);
        }
        Ok(session)
    }
}

/// Create a new account verifier with a fresh random 16-byte salt.
pub fn new_verifier(
    identity: &str,
    password: &[u8],
    iterations: u32,
) -> Result<Verifier, SrpError> {
    new_verifier_with_rng(identity, password, iterations, os_random)
}

pub fn new_verifier_with_rng(
    identity: &str,
    password: &[u8],
    iterations: u32,
    mut rng: impl FnMut(&mut [u8]) -> io::Result<()>,
) -> Result<Verifier, SrpError> {
    check_identity(identity)?;
    check_password(password)?;
    if !iterations_in_range(iterations, ABSOLUTE_MIN_ITERATIONS) {
        return Err(SrpError::WeakParameters);
    }
    let mut salt = vec![0u8; SALT_LEN];
    rng(&mut salt).map_err(|_| SrpError::Random)?;
    if is_all_zero(&salt) {
        return Err(SrpError::Random);
    }
    let x_bytes = derive_x_bytes(identity, password, &salt, iterations)?;
    let g = U3072::from_u64(GENERATOR);
    let v = mont_ctx().pow_mod(&g, &x_bytes);
    Ok(Verifier {
        salt,
        v: v.to_be_bytes(),
        iterations,
    })
}

/// Deterministic fake verifier for unknown identities so challenge generation
/// matches the shape and cost of real accounts.
pub fn fake_verifier(secret: &[u8], identity: &str, iterations: u32) -> Result<Verifier, SrpError> {
    if secret.len() < MIN_SECRET_LEN {
        return Err(SrpError::BadSecret);
    }
    if !iterations_in_range(iterations, ABSOLUTE_MIN_ITERATIONS) {
        return Err(SrpError::WeakParameters);
    }
    let mut salt_mac = HmacSha256::new_from_slice(secret).map_err(|_| SrpError::BadSecret)?;
    salt_mac.update(b"salt");
    salt_mac.update(identity.as_bytes());
    let salt_digest = salt_mac.finalize().into_bytes();
    let salt = salt_digest[..SALT_LEN].to_vec();

    let mut blocks = [0u8; FAKE_BLOCKS * 32];
    for i in 1..=FAKE_BLOCKS {
        let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| SrpError::BadSecret)?;
        mac.update(&[b'v', i as u8]);
        mac.update(identity.as_bytes());
        let digest = mac.finalize().into_bytes();
        let start = (i - 1) * 32;
        blocks[start..start + 32].copy_from_slice(&digest);
    }
    let mut v = mont_ctx().reduce_416(&blocks);
    if v.cmp(&U3072::ONE) != Ordering::Greater || v.cmp(&GROUP_N_MINUS_ONE) != Ordering::Less {
        v = U3072::from_u64(2);
    }
    Ok(Verifier {
        salt,
        v: v.to_be_bytes(),
        iterations,
    })
}

/// Compute the canonical body covered by a sign-up code HMAC tag.
pub fn signup_body(identity: &str, verifier: &Verifier) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + identity.len() + 1 + verifier.salt.len() + 4 + GROUP_LEN);
    out.push(identity.len() as u8);
    out.extend_from_slice(identity.as_bytes());
    out.push(verifier.salt.len() as u8);
    out.extend_from_slice(&verifier.salt);
    out.extend_from_slice(&verifier.iterations.to_be_bytes());
    out.extend_from_slice(&verifier.v);
    out
}

/// Compute the HMAC-SHA256 signup tag proving possession of `code`.
pub fn signup_tag(code: &str, body: &[u8]) -> Result<[u8; PROOF_LEN], SignUpError> {
    if code.is_empty() {
        return Err(SignUpError::Refused);
    }
    let mut mac = HmacSha256::new_from_slice(code.as_bytes()).map_err(|_| SignUpError::Refused)?;
    mac.update(SIGNUP_TAG_LABEL);
    mac.update(body);
    let mut out = [0u8; PROOF_LEN];
    out.copy_from_slice(&mac.finalize().into_bytes());
    Ok(out)
}

/// Verify a signup tag in constant time. Empty `code` means sign-ups are closed.
pub fn verify_signup_tag(code: &str, body: &[u8], tag: &[u8]) -> bool {
    if code.is_empty() || tag.len() != PROOF_LEN {
        return false;
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(code.as_bytes()) else {
        return false;
    };
    mac.update(SIGNUP_TAG_LABEL);
    mac.update(body);
    mac.verify_slice(tag).is_ok()
}

struct AccountRecord {
    verifier: Verifier,
    banned: bool,
}

/// Thread-safe in-memory verifier store with fake-verifier anti-enumeration
/// and signup-code gating.
pub struct PasswordStore {
    secret: [u8; MIN_SECRET_LEN],
    default_iterations: u32,
    records: Mutex<HashMap<String, AccountRecord>>,
}

impl fmt::Debug for PasswordStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.lock_records().len();
        write!(f, "PasswordStore{{accounts: {count}}}")
    }
}

impl fmt::Display for PasswordStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

impl PasswordStore {
    pub fn new(default_iterations: u32) -> Result<Self, SrpError> {
        let mut secret = [0u8; MIN_SECRET_LEN];
        os_random(&mut secret).map_err(|_| SrpError::Random)?;
        Self::with_secret(secret, default_iterations)
    }

    pub fn with_secret(
        secret: [u8; MIN_SECRET_LEN],
        default_iterations: u32,
    ) -> Result<Self, SrpError> {
        if is_all_zero(&secret) {
            return Err(SrpError::Random);
        }
        if !iterations_in_range(default_iterations, ABSOLUTE_MIN_ITERATIONS) {
            return Err(SrpError::WeakParameters);
        }
        Ok(Self {
            secret,
            default_iterations,
            records: Mutex::new(HashMap::new()),
        })
    }

    fn lock_records(&self) -> MutexGuard<'_, HashMap<String, AccountRecord>> {
        self.records
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set_verifier(&self, name: &str, verifier: Verifier) -> Result<(), SrpError> {
        check_identity(name)?;
        check_verifier(&verifier)?;
        let mut records = self.lock_records();
        let banned = records.get(name).is_some_and(|r| r.banned);
        records.insert(name.to_owned(), AccountRecord { verifier, banned });
        Ok(())
    }

    pub fn set_banned(&self, name: &str, banned: bool) -> bool {
        let mut records = self.lock_records();
        let Some(record) = records.get_mut(name) else {
            return false;
        };
        record.banned = banned;
        true
    }

    pub fn is_banned(&self, name: &str) -> bool {
        self.lock_records().get(name).is_some_and(|r| r.banned)
    }

    pub fn known(&self, name: &str) -> bool {
        self.lock_records().contains_key(name)
    }

    /// Return the account's verifier, or a deterministic fake verifier if unknown.
    ///
    /// Always computes the fake verifier first so both known and unknown paths
    /// execute the same work before proof verification.
    pub fn first_reply(&self, name: &str) -> Result<Verifier, SrpError> {
        check_identity(name)?;
        let records = self.lock_records();
        let fake_iters =
            pick_fake_iterations(&records, &self.secret, name, self.default_iterations);
        let fake = fake_verifier(&self.secret, name, fake_iters)?;
        if let Some(record) = records.get(name) {
            return Ok(record.verifier.clone());
        }
        Ok(fake)
    }

    /// Register a new account only when the caller proves the active signup code.
    ///
    /// Wrong codes, closed sign-ups (`code == ""`), and invalid tags all return
    /// [`SignUpError::Refused`] so unauthenticated callers cannot probe names.
    pub fn create_with_signup_code(
        &self,
        code: &str,
        provided_tag: &[u8],
        name: &str,
        verifier: Verifier,
    ) -> Result<(), SignUpError> {
        if name.is_empty() || name.len() > MAX_IDENTITY_LEN || verifier.salt.len() > MAX_SALT_LEN {
            return Err(SignUpError::Refused);
        }
        let body = signup_body(name, &verifier);
        if !verify_signup_tag(code, &body, provided_tag) {
            return Err(SignUpError::Refused);
        }
        if check_identity(name).is_err() {
            return Err(SignUpError::NameNotAllowed);
        }
        if check_verifier(&verifier).is_err() {
            return Err(SignUpError::Refused);
        }
        let mut records = self.lock_records();
        let needle = name.trim().to_ascii_lowercase();
        if records
            .keys()
            .any(|existing| existing.trim().to_ascii_lowercase() == needle)
        {
            return Err(SignUpError::NameTaken);
        }
        records.insert(
            name.to_owned(),
            AccountRecord {
                verifier,
                banned: false,
            },
        );
        Ok(())
    }
}

pub struct LoginChallenge {
    pub salt: Vec<u8>,
    pub iterations: u32,
    pub server_public_b: [u8; GROUP_LEN],
    pub server: SrpServer,
}

pub struct LoginSuccess {
    pub server_proof_m2: [u8; PROOF_LEN],
    pub ticket: IssuedTicket,
    pub channel_keys: ChannelKeys,
}

/// Orchestrates SRP-6a login verification, rate limiting, and rotating ticket
/// handoff into `orpheus-bnet`'s `TicketStore` + `SealedChannel`.
pub struct SrpLoginService {
    passwords: Arc<PasswordStore>,
    limits: Arc<SignonLimits>,
    tickets: Arc<TicketStore>,
}

impl SrpLoginService {
    pub fn new(
        passwords: Arc<PasswordStore>,
        limits: Arc<SignonLimits>,
        tickets: Arc<TicketStore>,
    ) -> Self {
        Self {
            passwords,
            limits,
            tickets,
        }
    }

    pub fn begin_login(&self, source: &str, identity: &str) -> Result<LoginChallenge, LoginError> {
        let permit = self.limits.try_start(source, identity).map_err(|_| {
            let failures = self.limits.record_failure(source, identity);
            LoginError::RateLimited {
                retry_after: failure_delay(failures),
            }
        })?;
        let verifier = match self.passwords.first_reply(identity) {
            Ok(v) => v,
            Err(_) => {
                drop(permit);
                let failures = self.limits.record_failure(source, identity);
                return Err(LoginError::Refused {
                    retry_after: failure_delay(failures),
                });
            }
        };
        let (server, server_public_b) = match SrpServer::new(identity, &verifier) {
            Ok(pair) => pair,
            Err(_) => {
                drop(permit);
                let failures = self.limits.record_failure(source, identity);
                return Err(LoginError::Refused {
                    retry_after: failure_delay(failures),
                });
            }
        };
        drop(permit);
        Ok(LoginChallenge {
            salt: verifier.salt,
            iterations: verifier.iterations,
            server_public_b,
            server,
        })
    }

    pub fn finish_login(
        &self,
        source: &str,
        identity: &str,
        server: &mut SrpServer,
        a_bytes: &[u8],
        m1: &[u8],
        referral_host: &str,
    ) -> Result<LoginSuccess, LoginError> {
        let (m2, session) = match server.finish(a_bytes, m1) {
            Ok(result) => result,
            Err(_) => {
                let failures = self.limits.record_failure(source, identity);
                return Err(LoginError::Refused {
                    retry_after: failure_delay(failures),
                });
            }
        };
        self.limits.record_success(identity);
        let ticket = self
            .tickets
            .issue(identity, referral_host)
            .map_err(|_| LoginError::HandoffFailed)?;
        let channel_keys = derive_channel_keys(session.key(), session.transcript(), 0)
            .map_err(|_| LoginError::HandoffFailed)?;
        Ok(LoginSuccess {
            server_proof_m2: m2,
            ticket,
            channel_keys,
        })
    }
}

fn pick_fake_iterations(
    records: &HashMap<String, AccountRecord>,
    secret: &[u8],
    name: &str,
    default_iters: u32,
) -> u32 {
    if records.is_empty() {
        return default_iters;
    }
    let mut counts: HashMap<u32, u64> = HashMap::new();
    for record in records.values() {
        *counts.entry(record.verifier.iterations).or_insert(0) += 1;
    }
    if counts.len() == 1 {
        return counts.keys().next().copied().unwrap_or(default_iters);
    }
    let mut sorted: Vec<u32> = counts.keys().copied().collect();
    sorted.sort_unstable();
    let Ok(mut mac) = HmacSha256::new_from_slice(secret) else {
        return default_iters;
    };
    mac.update(b"iterations");
    mac.update(name.as_bytes());
    let digest = mac.finalize().into_bytes();
    let mut pick = u64::from_be_bytes([
        digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
    ]) % (records.len() as u64);
    for count in sorted {
        let weight = counts.get(&count).copied().unwrap_or(0);
        if pick < weight {
            return count;
        }
        pick -= weight;
    }
    default_iters
}

fn check_identity(identity: &str) -> Result<(), SrpError> {
    if identity.is_empty() || identity.len() > MAX_IDENTITY_LEN {
        return Err(SrpError::BadIdentity);
    }
    for ch in identity.chars() {
        if ch.is_control()
            || matches!(
                ch,
                '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{2800}'
                    | '\u{FE00}'..='\u{FE0F}'
                    | '\u{FEFF}'
                    | '\u{16FE4}'
                    | '\u{E0100}'..='\u{E01EF}'
            )
            || (ch.is_whitespace() && ch != ' ')
        {
            return Err(SrpError::BadIdentity);
        }
    }
    Ok(())
}

fn check_password(password: &[u8]) -> Result<(), SrpError> {
    if password.is_empty()
        || password.len() > MAX_PASSWORD_LEN
        || password.contains(&0)
        || std::str::from_utf8(password).is_err()
    {
        return Err(SrpError::BadPassword);
    }
    Ok(())
}

fn salt_in_range(salt: &[u8]) -> bool {
    (MIN_SALT_LEN..=MAX_SALT_LEN).contains(&salt.len())
}

fn iterations_in_range(n: u32, floor: u32) -> bool {
    (floor..=MAX_ITERATIONS).contains(&n)
}

fn check_verifier(verifier: &Verifier) -> Result<U3072, SrpError> {
    if !salt_in_range(&verifier.salt)
        || !iterations_in_range(verifier.iterations, ABSOLUTE_MIN_ITERATIONS)
    {
        return Err(SrpError::BadVerifier);
    }
    let v = U3072::from_be_bytes(&verifier.v);
    if v.cmp(&U3072::ONE) != Ordering::Greater || v.cmp(&GROUP_N_MINUS_ONE) != Ordering::Less {
        return Err(SrpError::BadVerifier);
    }
    Ok(v)
}

fn parse_public(bytes: &[u8]) -> Result<U3072, SrpError> {
    if bytes.len() != GROUP_LEN {
        return Err(SrpError::BadPublicValue);
    }
    let mut arr = [0u8; GROUP_LEN];
    arr.copy_from_slice(bytes);
    let value = U3072::from_be_bytes(&arr);
    if value.is_zero() || value.cmp(&GROUP_N) != Ordering::Less {
        return Err(SrpError::BadPublicValue);
    }
    Ok(value)
}

fn derive_x_bytes(
    identity: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<[u8; KEY_LEN], SrpError> {
    let mut input = Vec::with_capacity(X_LABEL.len() + 3 + identity.len() + salt.len());
    input.extend_from_slice(X_LABEL);
    input.push(0);
    input.extend_from_slice(&(identity.len() as u16).to_be_bytes());
    input.extend_from_slice(identity.as_bytes());
    input.extend_from_slice(salt);
    pbkdf2_hmac_sha256_32(password, &input, iterations)
}

/// RFC 8018 PBKDF2-HMAC-SHA256 for a 32-byte (single-block) derived key.
fn pbkdf2_hmac_sha256_32(
    password: &[u8],
    salt: &[u8],
    iterations: u32,
) -> Result<[u8; KEY_LEN], SrpError> {
    if iterations == 0 {
        return Err(SrpError::WeakParameters);
    }
    let mut mac = HmacSha256::new_from_slice(password).map_err(|_| SrpError::Stretch)?;
    mac.update(salt);
    mac.update(&1u32.to_be_bytes());
    let first = mac.finalize().into_bytes();
    let mut u = [0u8; KEY_LEN];
    u.copy_from_slice(&first);
    let mut out = u;
    for _ in 1..iterations {
        let mut iter_mac = HmacSha256::new_from_slice(password).map_err(|_| SrpError::Stretch)?;
        iter_mac.update(&u);
        let next = iter_mac.finalize().into_bytes();
        for (dst, &src) in out.iter_mut().zip(next.iter()) {
            *dst ^= src;
        }
        u.copy_from_slice(&next);
    }
    Ok(out)
}

fn sha256_parts(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn compute_u_bytes(pub_a: &U3072, pub_b: &U3072) -> [u8; 32] {
    sha256_parts(&[&pub_a.to_be_bytes(), &pub_b.to_be_bytes()])
}

fn session_key(secret: &U3072) -> [u8; KEY_LEN] {
    sha256_parts(&[&secret.to_be_bytes()])
}

fn proof_prefix() -> [u8; 32] {
    let n_hash = sha256_parts(&[&GROUP_N.to_be_bytes()]);
    let g_hash = sha256_parts(&[&[GENERATOR as u8]]);
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = n_hash[i] ^ g_hash[i];
    }
    out
}

fn mult_k() -> U3072 {
    let g_pad = U3072::from_u64(GENERATOR).to_be_bytes();
    let hash = sha256_parts(&[&GROUP_N.to_be_bytes(), &g_pad]);
    U3072::from_be_slice(&hash)
}

fn client_proof(
    identity: &str,
    salt: &[u8],
    pub_a: &U3072,
    pub_b: &U3072,
    key: &[u8; KEY_LEN],
) -> [u8; PROOF_LEN] {
    let prefix = proof_prefix();
    let id_hash = sha256_parts(&[identity.as_bytes()]);
    sha256_parts(&[
        &prefix,
        &id_hash,
        salt,
        &pub_a.to_be_bytes(),
        &pub_b.to_be_bytes(),
        key,
    ])
}

fn server_proof(pub_a: &U3072, m1: &[u8; PROOF_LEN], key: &[u8; KEY_LEN]) -> [u8; PROOF_LEN] {
    sha256_parts(&[&pub_a.to_be_bytes(), m1, key])
}

fn transcript(identity: &str, salt: &[u8], pub_a: &U3072, pub_b: &U3072) -> [u8; TRANSCRIPT_LEN] {
    let id_hash = sha256_parts(&[identity.as_bytes()]);
    sha256_parts(&[&id_hash, salt, &pub_a.to_be_bytes(), &pub_b.to_be_bytes()])
}

fn os_random(buf: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buf).map_err(|e| io::Error::other(e.to_string()))
}

fn random_exponent(
    rng: &mut impl FnMut(&mut [u8]) -> io::Result<()>,
) -> Result<[u8; EXPONENT_LEN], SrpError> {
    let mut buf = [0u8; EXPONENT_LEN];
    rng(&mut buf).map_err(|_| SrpError::Random)?;
    if is_all_zero(&buf) {
        return Err(SrpError::Random);
    }
    Ok(buf)
}

fn is_all_zero(bytes: &[u8]) -> bool {
    bytes.iter().all(|&b| b == 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sealed_channel::{ChannelRole, OPENING_SIZE, SealedChannel};
    use crate::signon_limits::LimitsConfig;

    const TEST_ITERS: u32 = ABSOLUTE_MIN_ITERATIONS;

    fn seeded_rng(seed: u8) -> impl FnMut(&mut [u8]) -> io::Result<()> {
        let mut state = seed.wrapping_add(1);
        move |buf: &mut [u8]| {
            for byte in buf.iter_mut() {
                state = state.wrapping_mul(17).wrapping_add(31);
                *byte = state;
            }
            Ok(())
        }
    }

    #[test]
    fn valid_srp6a_login_and_unique_rotating_key_handoff() {
        let passwords = Arc::new(PasswordStore::new(TEST_ITERS).unwrap());
        let limits = Arc::new(SignonLimits::new(LimitsConfig::default()));
        let tickets = Arc::new(TicketStore::new());
        let verifier = new_verifier("alice", b"correct-horse-battery", TEST_ITERS).unwrap();
        passwords.set_verifier("alice", verifier).unwrap();

        let service = SrpLoginService::new(passwords, limits, tickets);

        // First login succeeds and yields a rotating ticket + sealed channel keys.
        let mut ch1 = service.begin_login("127.0.0.1", "alice").unwrap();
        let (mut c1, a1) = SrpClient::new_with_options("alice", TEST_ITERS, seeded_rng(1)).unwrap();
        let m1_1 = c1
            .finish(
                b"correct-horse-battery",
                &ch1.salt,
                ch1.iterations,
                &ch1.server_public_b,
            )
            .unwrap();
        let s1 = service
            .finish_login(
                "127.0.0.1",
                "alice",
                &mut ch1.server,
                &a1,
                &m1_1,
                "127.0.0.1:3724",
            )
            .unwrap();
        let client_sess1 = c1.verify(&s1.server_proof_m2).unwrap();

        // Sealed channel derived from SRP session works end to end.
        let c_keys = derive_channel_keys(client_sess1.key(), client_sess1.transcript(), 0).unwrap();
        let open_c = [0x12u8; OPENING_SIZE];
        let open_s = [0x34u8; OPENING_SIZE];
        let mut client_ch =
            SealedChannel::open(&c_keys, ChannelRole::Client, &open_c, &open_s).unwrap();
        let mut server_ch =
            SealedChannel::open(&s1.channel_keys, ChannelRole::Server, &open_c, &open_s).unwrap();
        let sealed = client_ch.seal_frame(b"ticket-handoff-ok").unwrap();
        assert_eq!(server_ch.open_frame(&sealed).unwrap(), b"ticket-handoff-ok");

        // Second login produces a distinct rotating ticket and session key.
        let mut ch2 = service.begin_login("127.0.0.1", "alice").unwrap();
        let (mut c2, a2) = SrpClient::new_with_options("alice", TEST_ITERS, seeded_rng(2)).unwrap();
        let m1_2 = c2
            .finish(
                b"correct-horse-battery",
                &ch2.salt,
                ch2.iterations,
                &ch2.server_public_b,
            )
            .unwrap();
        let s2 = service
            .finish_login(
                "127.0.0.1",
                "alice",
                &mut ch2.server,
                &a2,
                &m1_2,
                "127.0.0.1:3724",
            )
            .unwrap();
        assert_ne!(s1.ticket.cid, s2.ticket.cid);
        assert_ne!(s1.ticket.session_key, s2.ticket.session_key);
    }

    #[test]
    fn wrong_password_replay_and_unknown_account_share_refusal_and_backoff() {
        let passwords = Arc::new(PasswordStore::new(TEST_ITERS).unwrap());
        let limits = Arc::new(SignonLimits::new(LimitsConfig::default()));
        let tickets = Arc::new(TicketStore::new());
        let verifier = new_verifier("alice", b"real-password", TEST_ITERS).unwrap();
        passwords.set_verifier("alice", verifier).unwrap();

        let service = SrpLoginService::new(passwords, limits, tickets);

        // Wrong password for known account.
        let mut ch_known = service.begin_login("10.0.0.1", "alice").unwrap();
        let (mut c_bad, a_bad) =
            SrpClient::new_with_options("alice", TEST_ITERS, seeded_rng(3)).unwrap();
        let m1_bad = c_bad
            .finish(
                b"wrong-password",
                &ch_known.salt,
                ch_known.iterations,
                &ch_known.server_public_b,
            )
            .unwrap();
        let err_known = service
            .finish_login(
                "10.0.0.1",
                "alice",
                &mut ch_known.server,
                &a_bad,
                &m1_bad,
                "127.0.0.1:3724",
            )
            .err();
        assert_eq!(
            err_known,
            Some(LoginError::Refused {
                retry_after: Duration::from_millis(250)
            })
        );

        // Replaying A/M1 on the same server exchange is refused with incremented backoff.
        let err_replay = service
            .finish_login(
                "10.0.0.1",
                "alice",
                &mut ch_known.server,
                &a_bad,
                &m1_bad,
                "127.0.0.1:3724",
            )
            .err();
        assert_eq!(
            err_replay,
            Some(LoginError::Refused {
                retry_after: Duration::from_millis(500)
            })
        );

        // Unknown account produces the exact same error variant and challenge shape.
        let mut ch_unknown = service.begin_login("10.0.0.2", "nobody").unwrap();
        assert_eq!(ch_unknown.salt.len(), SALT_LEN);
        assert_eq!(ch_unknown.iterations, TEST_ITERS);
        let (mut c_unk, a_unk) =
            SrpClient::new_with_options("nobody", TEST_ITERS, seeded_rng(4)).unwrap();
        let m1_unk = c_unk
            .finish(
                b"any-password",
                &ch_unknown.salt,
                ch_unknown.iterations,
                &ch_unknown.server_public_b,
            )
            .unwrap();
        let err_unknown = service
            .finish_login(
                "10.0.0.2",
                "nobody",
                &mut ch_unknown.server,
                &a_unk,
                &m1_unk,
                "127.0.0.1:3724",
            )
            .err();
        assert_eq!(
            err_unknown,
            Some(LoginError::Refused {
                retry_after: Duration::from_millis(250)
            })
        );
    }

    #[test]
    fn bad_verifier_and_debug_redaction_are_enforced() {
        let mut bad = Verifier {
            salt: vec![0xAA; SALT_LEN],
            v: [0u8; GROUP_LEN],
            iterations: TEST_ITERS,
        };
        assert_eq!(
            SrpServer::new("alice", &bad).err(),
            Some(SrpError::BadVerifier)
        );
        bad.v[GROUP_LEN - 1] = 1;
        assert_eq!(
            SrpServer::new("alice", &bad).err(),
            Some(SrpError::BadVerifier)
        );
        bad.v = GROUP_N_MINUS_ONE.to_be_bytes();
        assert_eq!(
            SrpServer::new("alice", &bad).err(),
            Some(SrpError::BadVerifier)
        );

        let real = new_verifier("alice", b"super-secret-pw", TEST_ITERS).unwrap();
        let dbg_v = format!("{real:?}");
        assert!(dbg_v.contains("Verifier{salt: 16 bytes, v: 384 bytes"));
        assert!(!dbg_v.contains("super-secret-pw"));

        let store = PasswordStore::new(TEST_ITERS).unwrap();
        store.set_verifier("alice", real).unwrap();
        assert_eq!(format!("{store:?}"), "PasswordStore{accounts: 1}");
    }

    #[test]
    fn signup_code_gate_blocks_closed_and_wrong_code_without_oracle() {
        let store = PasswordStore::new(TEST_ITERS).unwrap();
        let v_alice = new_verifier("alice", b"pw-one", TEST_ITERS).unwrap();
        let body_alice = signup_body("alice", &v_alice);
        let good_tag = signup_tag("invite-2026", &body_alice).unwrap();
        let bad_tag = [0xFFu8; PROOF_LEN];

        // Closed sign-ups refuse even with a syntactically valid tag.
        assert_eq!(
            store
                .create_with_signup_code("", &good_tag, "alice", v_alice.clone())
                .err(),
            Some(SignUpError::Refused)
        );
        // Wrong code refuses with generic Refused.
        assert_eq!(
            store
                .create_with_signup_code("invite-2026", &bad_tag, "alice", v_alice.clone())
                .err(),
            Some(SignUpError::Refused)
        );
        // Valid code creates the account.
        assert!(
            store
                .create_with_signup_code("invite-2026", &good_tag, "alice", v_alice)
                .is_ok()
        );
        assert!(store.known("alice"));

        // Duplicate name (case-insensitive) is only revealed after valid code.
        let v_dup = new_verifier("ALICE", b"pw-two", TEST_ITERS).unwrap();
        let dup_body = signup_body("ALICE", &v_dup);
        let dup_tag = signup_tag("invite-2026", &dup_body).unwrap();
        assert_eq!(
            store
                .create_with_signup_code("invite-2026", &bad_tag, "ALICE", v_dup.clone())
                .err(),
            Some(SignUpError::Refused)
        );
        assert_eq!(
            store
                .create_with_signup_code("invite-2026", &dup_tag, "ALICE", v_dup)
                .err(),
            Some(SignUpError::NameTaken)
        );
    }
}
