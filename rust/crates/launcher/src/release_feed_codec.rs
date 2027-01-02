// SPDX-License-Identifier: LicenseRef-OpenWatch-Snapshot-1.0
//! Pure-`std` JSON, RFC 4648 base64, hex, and FIPS 180-4 SHA-256 helpers
//! backing [`crate::release_feed`] without modifying `Cargo.toml` or `Cargo.lock`.

use crate::release_feed::{Envelope, FeedError, ReleaseManifest, SavedFeed, ServerEntry};

// ---------------------------------------------------------------------------
// Wire-compatible JSON encoder/decoder (zero external dependencies)
// ---------------------------------------------------------------------------

/// Serialize an [`Envelope`] to JSON matching OpenWatch's `latest.json`.
pub fn encode_envelope_json(envelope: &Envelope) -> String {
    let mut out = String::from("{\"release\":");
    push_json_string(&mut out, &encode_base64(&envelope.release));
    out.push_str(",\"signature\":");
    push_json_string(&mut out, &encode_base64(&envelope.signature));
    out.push('}');
    out
}

/// Serialize a [`ReleaseManifest`] to compact JSON.
pub fn encode_release_manifest_json(manifest: &ReleaseManifest) -> String {
    let mut out = String::from("{");
    let mut first = true;
    let push_sep = |buf: &mut String, is_first: &mut bool| {
        if !*is_first {
            buf.push(',');
        }
        *is_first = false;
    };
    if !manifest.version.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"version\":");
        push_json_string(&mut out, &manifest.version);
    }
    if !manifest.zip.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"zip\":");
        push_json_string(&mut out, &manifest.zip);
    }
    if manifest.size != 0 {
        push_sep(&mut out, &mut first);
        out.push_str("\"size\":");
        out.push_str(&manifest.size.to_string());
    }
    if !manifest.sha256.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"sha256\":");
        push_json_string(&mut out, &manifest.sha256);
    }
    if !manifest.feed_url.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"feed_url\":");
        push_json_string(&mut out, &manifest.feed_url);
    }
    if !manifest.min_server_version.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"min_server_version\":");
        push_json_string(&mut out, &manifest.min_server_version);
    }
    if !manifest.servers.is_empty() {
        push_sep(&mut out, &mut first);
        out.push_str("\"servers\":[");
        for (idx, server) in manifest.servers.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("{\"address\":");
            push_json_string(&mut out, &server.address);
            if !server.label.is_empty() {
                out.push_str(",\"label\":");
                push_json_string(&mut out, &server.label);
            }
            out.push('}');
        }
        out.push(']');
    }
    if manifest.clear_servers {
        push_sep(&mut out, &mut first);
        out.push_str("\"clear_servers\":true");
    }
    out.push('}');
    out
}

pub(crate) fn encode_saved_feed_json(saved: &SavedFeed) -> String {
    let mut out = String::from("{\"origin\":");
    push_json_string(&mut out, &saved.origin);
    out.push_str(",\"envelope\":");
    push_json_string(&mut out, &encode_base64(&saved.envelope));
    out.push('}');
    out
}

fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if c.is_control() => {
                let code = c as u32;
                out.push_str(&format!("\\u{code:04x}"));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

enum JsonValue {
    Null,
    Bool(bool),
    Number(u64),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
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

    fn parse_root(mut self) -> Result<JsonValue, FeedError> {
        let value = self.parse_value()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(FeedError::InvalidManifest(
                "trailing characters after JSON document".to_owned(),
            ));
        }
        Ok(value)
    }

    fn skip_ws(&mut self) {
        while let Some(&b) = self.bytes.get(self.pos) {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, FeedError> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(FeedError::InvalidManifest(
                "unexpected end of JSON".to_owned(),
            ));
        };
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_lit(b"true").map(|()| JsonValue::Bool(true)),
            b'f' => self.expect_lit(b"false").map(|()| JsonValue::Bool(false)),
            b'n' => self.expect_lit(b"null").map(|()| JsonValue::Null),
            b'0'..=b'9' => self.parse_u64().map(JsonValue::Number),
            _ => Err(FeedError::InvalidManifest(
                "unexpected JSON token".to_owned(),
            )),
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<(), FeedError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(FeedError::InvalidManifest(
                "invalid JSON literal".to_owned(),
            ))
        }
    }

    fn parse_u64(&mut self) -> Result<u64, FeedError> {
        let start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| FeedError::InvalidManifest("invalid integer".to_owned()))?;
        s.parse::<u64>()
            .map_err(|_| FeedError::InvalidManifest("integer out of range".to_owned()))
    }

    fn parse_object(&mut self) -> Result<JsonValue, FeedError> {
        self.pos += 1; // '{'
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(fields));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(FeedError::InvalidManifest(
                    "expected ':' in object".to_owned(),
                ));
            }
            self.pos += 1;
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(fields));
                }
                _ => {
                    return Err(FeedError::InvalidManifest(
                        "expected ',' or '}' in object".to_owned(),
                    ));
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, FeedError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(FeedError::InvalidManifest(
                        "expected ',' or ']' in array".to_owned(),
                    ));
                }
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, FeedError> {
        if self.peek() != Some(b'"') {
            return Err(FeedError::InvalidManifest(
                "expected JSON string".to_owned(),
            ));
        }
        self.pos += 1;
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while let Some(&b) = self.bytes.get(self.pos) {
            if b == b'"' {
                let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| FeedError::InvalidManifest("invalid UTF-8 string".to_owned()))?;
                out.push_str(slice);
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                let slice = std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                    .map_err(|_| FeedError::InvalidManifest("invalid UTF-8 string".to_owned()))?;
                out.push_str(slice);
                self.pos += 1;
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| FeedError::InvalidManifest("unterminated escape".to_owned()))?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{08}'),
                    b'f' => out.push('\u{0C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        let ch = if (0xD800..=0xDBFF).contains(&code) {
                            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                                return Err(FeedError::InvalidManifest(
                                    "unpaired UTF-16 high surrogate".to_owned(),
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(FeedError::InvalidManifest(
                                    "invalid UTF-16 low surrogate".to_owned(),
                                ));
                            }
                            let combined = 0x1_0000
                                + ((u32::from(code - 0xD800)) << 10)
                                + u32::from(low - 0xDC00);
                            char::from_u32(combined).ok_or_else(|| {
                                FeedError::InvalidManifest("invalid Unicode scalar".to_owned())
                            })?
                        } else {
                            char::from_u32(u32::from(code)).ok_or_else(|| {
                                FeedError::InvalidManifest("invalid Unicode scalar".to_owned())
                            })?
                        };
                        out.push(ch);
                    }
                    _ => {
                        return Err(FeedError::InvalidManifest(
                            "unsupported JSON escape".to_owned(),
                        ));
                    }
                }
                chunk_start = self.pos;
                continue;
            }
            if b < 0x20 {
                return Err(FeedError::InvalidManifest(
                    "unescaped control character in JSON string".to_owned(),
                ));
            }
            self.pos += 1;
        }
        Err(FeedError::InvalidManifest(
            "unterminated JSON string".to_owned(),
        ))
    }

    fn parse_hex4(&mut self) -> Result<u16, FeedError> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| FeedError::InvalidManifest("short \\u escape".to_owned()))?;
        let s = std::str::from_utf8(slice)
            .map_err(|_| FeedError::InvalidManifest("invalid \\u escape".to_owned()))?;
        let val = u16::from_str_radix(s, 16)
            .map_err(|_| FeedError::InvalidManifest("invalid hex in \\u escape".to_owned()))?;
        self.pos += 4;
        Ok(val)
    }
}

pub(crate) fn parse_envelope_json(input: &str) -> Result<Envelope, FeedError> {
    let JsonValue::Object(fields) = JsonParser::new(input).parse_root()? else {
        return Err(FeedError::InvalidManifest(
            "envelope must be a JSON object".to_owned(),
        ));
    };
    let mut env = Envelope::default();
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("release", JsonValue::String(s)) => env.release = decode_base64(&s)?,
            ("signature", JsonValue::String(s)) => env.signature = decode_base64(&s)?,
            ("release" | "signature", JsonValue::Null) => {}
            ("release" | "signature", _) => {
                return Err(FeedError::InvalidManifest(
                    "envelope field must be base64 string".to_owned(),
                ));
            }
            _ => {}
        }
    }
    Ok(env)
}

pub(crate) fn parse_saved_feed_json(input: &str) -> Result<SavedFeed, FeedError> {
    let JsonValue::Object(fields) = JsonParser::new(input).parse_root()? else {
        return Err(FeedError::InvalidManifest(
            "saved feed must be a JSON object".to_owned(),
        ));
    };
    let mut saved = SavedFeed::default();
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("origin", JsonValue::String(s)) => saved.origin = s,
            ("envelope", JsonValue::String(s)) => saved.envelope = decode_base64(&s)?,
            _ => {}
        }
    }
    Ok(saved)
}

pub(crate) fn parse_release_manifest_json(input: &str) -> Result<ReleaseManifest, FeedError> {
    let JsonValue::Object(fields) = JsonParser::new(input).parse_root()? else {
        return Err(FeedError::InvalidManifest(
            "release must be a JSON object".to_owned(),
        ));
    };
    let mut m = ReleaseManifest::default();
    for (k, v) in fields {
        match (k.as_str(), v) {
            ("version", JsonValue::String(s)) => m.version = s,
            ("zip", JsonValue::String(s)) => m.zip = s,
            ("size", JsonValue::Number(n)) => m.size = n,
            ("sha256", JsonValue::String(s)) => m.sha256 = s,
            ("feed_url", JsonValue::String(s)) => m.feed_url = s,
            ("min_server_version", JsonValue::String(s)) => m.min_server_version = s,
            ("clear_servers", JsonValue::Bool(b)) => m.clear_servers = b,
            ("servers", JsonValue::Array(items)) => {
                for item in items {
                    let JsonValue::Object(sfields) = item else {
                        return Err(FeedError::InvalidManifest(
                            "server entry must be a JSON object".to_owned(),
                        ));
                    };
                    let mut entry = ServerEntry::default();
                    for (sk, sv) in sfields {
                        match (sk.as_str(), sv) {
                            ("address", JsonValue::String(s)) => entry.address = s,
                            ("label", JsonValue::String(s)) => entry.label = s,
                            _ => {}
                        }
                    }
                    m.servers.push(entry);
                }
            }
            ("servers", JsonValue::Null) => {}
            _ => {}
        }
    }
    Ok(m)
}

// ---------------------------------------------------------------------------
// Pure-Rust Base64, Hex, Constant-Time Eq, and FIPS 180-4 SHA-256
// ---------------------------------------------------------------------------

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode bytes with standard RFC 4648 base64 (`=` padded).
pub fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(B64_TABLE[((triple >> 18) & 0x3F) as usize]));
        out.push(char::from(B64_TABLE[((triple >> 12) & 0x3F) as usize]));
        if chunk.len() > 1 {
            out.push(char::from(B64_TABLE[((triple >> 6) & 0x3F) as usize]));
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(char::from(B64_TABLE[(triple & 0x3F) as usize]));
        } else {
            out.push('=');
        }
    }
    out
}

/// Decode standard RFC 4648 base64, ignoring ASCII whitespace.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, FeedError> {
    let filtered: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if filtered.is_empty() {
        return Ok(Vec::new());
    }
    if filtered.len() % 4 != 0 {
        return Err(FeedError::InvalidManifest(
            "invalid base64 length".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity((filtered.len() / 4) * 3);
    for (idx, quad) in filtered.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == filtered.len() / 4;
        let pad_len = match (quad[2], quad[3]) {
            (b'=', b'=') if is_last => 2,
            (_, b'=') if is_last => 1,
            (b'=', _) => {
                return Err(FeedError::InvalidManifest(
                    "invalid base64 padding".to_owned(),
                ));
            }
            _ => 0,
        };
        let v0 = b64_val(quad[0])?;
        let v1 = b64_val(quad[1])?;
        let v2 = if pad_len == 2 { 0 } else { b64_val(quad[2])? };
        let v3 = if pad_len >= 1 { 0 } else { b64_val(quad[3])? };
        let triple =
            (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6) | u32::from(v3);
        out.push(((triple >> 16) & 0xFF) as u8);
        if pad_len < 2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if pad_len == 0 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Result<u8, FeedError> {
    match b {
        b'A'..=b'Z' => Ok(b - b'A'),
        b'a'..=b'z' => Ok(b - b'a' + 26),
        b'0'..=b'9' => Ok(b - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(FeedError::InvalidManifest(
            "invalid base64 character".to_owned(),
        )),
    }
}

/// Encode bytes as lowercase hexadecimal.
pub fn encode_hex(input: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(input.len() * 2);
    for &b in input {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0F)]));
    }
    out
}

/// Decode hexadecimal text into bytes.
pub fn decode_hex(input: &str) -> Result<Vec<u8>, FeedError> {
    if input.len() % 2 != 0 {
        return Err(FeedError::InvalidManifest(
            "hex string has odd length".to_owned(),
        ));
    }
    let mut out = Vec::with_capacity(input.len() / 2);
    for pair in input.as_bytes().chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, FeedError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(FeedError::InvalidManifest(
            "invalid hex character".to_owned(),
        )),
    }
}

pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

const SHA256_H0: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

/// Compute the FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 9 + (64 - (data.len() + 9) % 64) % 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut h = SHA256_H0;
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let offset = i * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let big_s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(big_s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let big_s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = big_s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        let bytes = word.to_be_bytes();
        out[i * 4..i * 4 + 4].copy_from_slice(&bytes);
    }
    out
}

/// Compute the lowercase hex FIPS 180-4 SHA-256 digest of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    encode_hex(&sha256_bytes(data))
}
