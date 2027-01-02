//! Privacy redaction boundary for public structured logs (`F-X03` / `CMP-X03`).
//!
//! Adapted from OpenWatch (`internal/logx/addresses.go`, `hideAddresses`),
//! `LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`:
//! - Preserves private/loopback/link-local addresses, build versions, frame numbers,
//!   and error kinds.
//! - Uses a process-scoped random keyed hash (no persisted key, zero extra crates)
//!   to emit deterministic correlation tags (`ip-<8hex>`, `acct-<8hex>`).
//! - Extends OpenWatch's IPv4-only rule to also cover global unicast IPv6,
//!   IPv4-mapped IPv6, email addresses, and account/secret key-value fields.

use std::{
    collections::hash_map::RandomState,
    hash::{BuildHasher, Hasher},
    net::{Ipv4Addr, Ipv6Addr},
    sync::OnceLock,
};

const IP_TAG_PREFIX: &str = "ip-";
const ACCT_TAG_PREFIX: &str = "acct-";
const REDACTED_SECRET: &str = "[REDACTED]";
const HEX_TAG_LEN: usize = 8;

static PROCESS_HASH_STATE: OnceLock<RandomState> = OnceLock::new();

fn process_hash_state() -> &'static RandomState {
    PROCESS_HASH_STATE.get_or_init(RandomState::new)
}

fn tagged_hash(domain: u8, prefix: &str, bytes: &[u8]) -> String {
    let mut hasher = process_hash_state().build_hasher();
    hasher.write_u8(domain);
    hasher.write(bytes);
    let tag = hasher.finish() as u32;
    format!("{prefix}{tag:08x}")
}

fn tag_ipv4(ip: Ipv4Addr) -> String {
    tagged_hash(0x04, IP_TAG_PREFIX, &ip.octets())
}

fn tag_ipv6(ip: Ipv6Addr) -> String {
    tagged_hash(0x06, IP_TAG_PREFIX, &ip.octets())
}

fn tag_account(raw: &str) -> String {
    let normalized = raw.to_ascii_lowercase();
    tagged_hash(0x0a, ACCT_TAG_PREFIX, normalized.as_bytes())
}

/// Apply the unified privacy redaction boundary to a single log line.
///
/// The result is idempotent and safe to write identically to both `stderr`
/// and rotated log files.
pub fn redact_line(line: &str) -> String {
    let fields_redacted = redact_sensitive_fields(line);
    let emails_redacted = redact_emails(&fields_redacted);
    let ipv6_redacted = redact_ipv6(&emails_redacted);
    redact_ipv4(&ipv6_redacted)
}

#[derive(Clone, Copy)]
enum FieldPolicy {
    AccountTag,
    SecretLiteral,
}

fn sensitive_field_policy(key: &str) -> Option<FieldPolicy> {
    match key.to_ascii_lowercase().as_str() {
        "account" | "account_id" | "account_name" | "battletag" | "email" | "session_id" => {
            Some(FieldPolicy::AccountTag)
        }
        "password" | "passwd" | "token" | "auth_token" | "access_token" | "refresh_token"
        | "session_token" | "secret" | "api_key" | "cookie" | "authorization" => {
            Some(FieldPolicy::SecretLiteral)
        }
        _ => None,
    }
}

fn is_already_redacted(value: &str) -> bool {
    value == REDACTED_SECRET
        || is_hex_tag(value, IP_TAG_PREFIX)
        || is_hex_tag(value, ACCT_TAG_PREFIX)
}

fn is_hex_tag(value: &str, prefix: &str) -> bool {
    match value.strip_prefix(prefix) {
        Some(rest) => rest.len() == HEX_TAG_LEN && rest.bytes().all(|b| b.is_ascii_hexdigit()),
        None => false,
    }
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn redact_sensitive_fields(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if is_ident_byte(bytes[i]) {
            let key_start = i;
            while i < bytes.len() && is_ident_byte(bytes[i]) {
                i += 1;
            }
            let key = &input[key_start..i];
            if let Some(policy) = sensitive_field_policy(key) {
                if let Some((delim_end, val_start, val_end)) = scan_field_value(input, i) {
                    let raw_value = &input[val_start..val_end];
                    if !raw_value.is_empty() && !is_already_redacted(raw_value) {
                        out.push_str(&input[key_start..delim_end]);
                        match policy {
                            FieldPolicy::AccountTag => out.push_str(&tag_account(raw_value)),
                            FieldPolicy::SecretLiteral => out.push_str(REDACTED_SECRET),
                        }
                        i = val_end;
                        continue;
                    }
                }
            }
            out.push_str(key);
            continue;
        }
        let ch = match input[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// After a key identifier at `after_key`, match `=` or `:` (with optional space)
/// and locate the value span `(value_start_with_quote_end, val_start, val_end)`.
fn scan_field_value(input: &str, after_key: usize) -> Option<(usize, usize, usize)> {
    let bytes = input.as_bytes();
    let mut pos = after_key;
    if pos >= bytes.len() || (bytes[pos] != b'=' && bytes[pos] != b':') {
        return None;
    }
    pos += 1;
    while pos < bytes.len() && bytes[pos] == b' ' {
        pos += 1;
    }
    if pos >= bytes.len() {
        return None;
    }

    if bytes[pos] == b'"' || bytes[pos] == b'\'' {
        let quote = bytes[pos];
        let val_start = pos + 1;
        let rel_end = input[val_start..].find(quote as char)?;
        return Some((val_start, val_start, val_start + rel_end));
    }
    if input[pos..].starts_with(REDACTED_SECRET) {
        return Some((pos, pos, pos + REDACTED_SECRET.len()));
    }

    let val_start = pos;
    let mut val_end = pos;
    while val_end < bytes.len() && !is_value_terminator(bytes[val_end]) {
        val_end += 1;
    }
    // Preserve sentence punctuation immediately after an unquoted value.
    while val_end > val_start && matches!(bytes[val_end - 1], b'.' | b':') {
        val_end -= 1;
    }
    Some((val_start, val_start, val_end))
}

fn is_value_terminator(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b',' | b';' | b')' | b']' | b'}' | b'"' | b'\'')
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b'%')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn is_valid_email_domain(domain: &str) -> bool {
    let Some((_host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
        && tld.len() >= 2
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

fn redact_emails(input: &str) -> String {
    if !input.contains('@') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut last_copied = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut local_start = i;
            while local_start > last_copied && is_email_local_byte(bytes[local_start - 1]) {
                local_start -= 1;
            }
            let mut domain_end = i + 1;
            while domain_end < bytes.len() && is_email_domain_byte(bytes[domain_end]) {
                domain_end += 1;
            }
            while domain_end > i + 1 && bytes[domain_end - 1] == b'.' {
                domain_end -= 1;
            }
            let local = &input[local_start..i];
            let domain = &input[i + 1..domain_end];
            if !local.is_empty() && !domain.is_empty() && is_valid_email_domain(domain) {
                out.push_str(&input[last_copied..local_start]);
                out.push_str(&tag_account(&input[local_start..domain_end]));
                last_copied = domain_end;
                i = domain_end;
                continue;
            }
        }
        i += 1;
    }

    out.push_str(&input[last_copied..]);
    out
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_private()
        && !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_broadcast()
        && !ip.is_unspecified()
        && !ip.is_multicast()
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let first = ip.segments()[0];
    let is_unique_local = (first & 0xfe00) == 0xfc00;
    let is_link_local = (first & 0xffc0) == 0xfe80;
    !is_unique_local && !is_link_local
}

fn is_ipv6_candidate_byte(b: u8) -> bool {
    b.is_ascii_hexdigit() || b == b':' || b == b'.'
}

fn redact_ipv6(input: &str) -> String {
    if !input.contains(':') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if is_ipv6_candidate_byte(bytes[i]) {
            let run_start = i;
            while i < bytes.len() && is_ipv6_candidate_byte(bytes[i]) {
                i += 1;
            }
            let run = &input[run_start..i];
            let prev_is_ident = run_start > 0
                && (bytes[run_start - 1].is_ascii_alphabetic() || bytes[run_start - 1] == b'_');
            let next_is_ident =
                i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_');
            let is_rust_path =
                (run.starts_with("::") && prev_is_ident) || (run.ends_with("::") && next_is_ident);
            let is_already_tagged_mapped =
                run.ends_with(':') && input[i..].starts_with(IP_TAG_PREFIX);
            if !is_rust_path && !is_already_tagged_mapped {
                if let Some(replaced) = try_redact_ipv6_run(run) {
                    out.push_str(&replaced);
                    continue;
                }
            }
            out.push_str(run);
            continue;
        }
        let ch = match input[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn try_redact_ipv6_run(run: &str) -> Option<String> {
    let mut start = 0;
    if run.starts_with(':') && !run.starts_with("::") {
        start = 1;
    }
    let mut end = run.len();
    while end > start && run.as_bytes()[end - 1] == b'.' {
        end -= 1;
    }
    let colon_count = run[start..end].bytes().filter(|&b| b == b':').count();
    if colon_count < 2 {
        return None;
    }
    if end > start && run.as_bytes()[end - 1] == b':' && !run[start..end].ends_with("::") {
        end -= 1;
    }

    let candidate = &run[start..end];
    let ip = candidate.parse::<Ipv6Addr>().ok()?;

    // For IPv4-mapped IPv6 (`::ffff:203.0.113.7`), mask only the embedded IPv4
    // using the IPv4 tag so bare and mapped forms share one correlation tag.
    if let Some(v4) = ip.to_ipv4_mapped() {
        if !is_public_ipv4(v4) {
            return None;
        }
        let v4_text = v4.to_string();
        let masked_body = candidate
            .strip_suffix(&v4_text)
            .map(|prefix| format!("{prefix}{}", tag_ipv4(v4)))
            .unwrap_or_else(|| tag_ipv4(v4));
        return Some(format!("{}{masked_body}{}", &run[..start], &run[end..]));
    }

    if !is_public_ipv6(ip) {
        return None;
    }
    Some(format!("{}{}{}", &run[..start], tag_ipv6(ip), &run[end..]))
}

fn redact_ipv4(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let run_start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            let run = &input[run_start..i];
            let trimmed = run.trim_end_matches('.');
            let suffix = &run[trimmed.len()..];
            if trimmed.contains('.') {
                if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
                    if is_public_ipv4(ip) {
                        out.push_str(&tag_ipv4(ip));
                        out.push_str(suffix);
                        continue;
                    }
                }
            }
            out.push_str(run);
            continue;
        }
        let ch = match input[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}
