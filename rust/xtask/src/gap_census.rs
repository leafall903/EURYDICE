//! Log-based gap census aggregator and per-hero/graph prediction floor validator.
//!
//! Provenance:
//! - Adapted from OpenWatch (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`):
//!   - `tools/gapcensus.py` (`PATTERNS`, `parse_line`, `norm`, rate-limited `(N so far)` folding,
//!     and ranked `census.csv` / `census_top.md` outputs).
//!   - `docs/PROOF.md` (`P7`: 86.0% offline prediction floor concept pinned per hero and graph).
//! - EURYDICE keeps its existing offline prediction harness (`CMP-T02`, `KEEP`) and adds this
//!   standalone CLI submodule under `cargo xtask gap-census` with zero extra Cargo dependencies
//!   and zero hardcoded hero/map/mode display names.

mod floors;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use self::floors::{
    check_no_downward_ratchet, parse_floor_manifest, parse_prediction_report,
    validate_prediction_floors,
};

/// One aggregated gap entry across all scanned log files and optional static hooks CSV.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CensusRow {
    pub kind: String,
    pub key: String,
    pub count: u64,
    pub matches: BTreeSet<(String, String)>,
    pub modes: BTreeSet<String>,
    pub maps: BTreeSet<String>,
    pub heroes: BTreeSet<String>,
    pub graphs: BTreeSet<String>,
    pub entities: BTreeSet<String>,
    pub who: BTreeSet<String>,
    pub sources: BTreeSet<String>,
    pub first: String,
    pub last: String,
    pub sample: String,
}

impl CensusRow {
    fn new(kind: &str, key: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            key: key.to_owned(),
            count: 0,
            matches: BTreeSet::new(),
            modes: BTreeSet::new(),
            maps: BTreeSet::new(),
            heroes: BTreeSet::new(),
            graphs: BTreeSet::new(),
            entities: BTreeSet::new(),
            who: BTreeSet::new(),
            sources: BTreeSet::new(),
            first: String::new(),
            last: String::new(),
            sample: String::new(),
        }
    }
}

/// Extracted gap metadata from a single log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedGap {
    pub kind: &'static str,
    pub key: String,
    pub entity: Option<String>,
    pub graph: Option<String>,
    pub who: Option<String>,
    pub so_far: u64,
}

struct CliArgs {
    out_dir: PathBuf,
    hooks: Option<PathBuf>,
    floors: Option<PathBuf>,
    actual: Option<PathBuf>,
    check_ratchet: Option<PathBuf>,
    inputs: Vec<PathBuf>,
}

/// Entry point for `cargo xtask gap-census ...`.
pub fn run(args: &[String]) -> Result<(), String> {
    let parsed = parse_cli(args)?;

    let ran_floor_check = if let Some(floors_path) = &parsed.floors {
        let pinned_src = fs::read_to_string(floors_path)
            .map_err(|err| format!("failed to read floors '{}': {err}", floors_path.display()))?;
        let pinned = parse_floor_manifest(&pinned_src)?;

        let mut violations = Vec::new();
        let mut did_check = false;

        if let Some(actual_path) = &parsed.actual {
            let actual_src = fs::read_to_string(actual_path).map_err(|err| {
                format!("failed to read actual '{}': {err}", actual_path.display())
            })?;
            let actual = parse_prediction_report(&actual_src)?;
            violations.extend(validate_prediction_floors(&pinned, &actual));
            did_check = true;
        }

        if let Some(candidate_path) = &parsed.check_ratchet {
            let cand_src = fs::read_to_string(candidate_path).map_err(|err| {
                format!(
                    "failed to read candidate floors '{}': {err}",
                    candidate_path.display()
                )
            })?;
            let candidate = parse_floor_manifest(&cand_src)?;
            violations.extend(check_no_downward_ratchet(&pinned, &candidate));
            did_check = true;
        }

        if !did_check {
            return Err(
                "--floors requires --actual <report.json> and/or --check-ratchet <candidate.json>"
                    .to_owned(),
            );
        }

        if !violations.is_empty() {
            let mut msg = format!(
                "prediction floor check failed ({} violation(s)):",
                violations.len()
            );
            for v in &violations {
                msg.push_str(&format!("\n  - [{}] {}: {}", v.scope, v.id, v.message));
            }
            return Err(msg);
        }
        println!(
            "gap-census floors ok: {} hero(es), {} graph(s) checked against {}",
            pinned.heroes.len(),
            pinned.graphs.len(),
            floors_path.display()
        );
        true
    } else {
        if parsed.actual.is_some() || parsed.check_ratchet.is_some() {
            return Err("--actual and --check-ratchet require --floors <pinned.json>".to_owned());
        }
        false
    };

    if parsed.inputs.is_empty() && parsed.hooks.is_none() {
        if ran_floor_check {
            return Ok(());
        }
        return Err(
            "usage: cargo xtask gap-census [--out DIR] [--hooks hooks.csv] [LOG|DIR ...]\n\
             \tcargo xtask gap-census --floors PINNED.json [--actual ACTUAL.json] [--check-ratchet CANDIDATE.json]"
                .to_owned(),
        );
    }

    let files = expand_inputs(&parsed.inputs)?;
    let mut rows = census_files(&files)?;
    if let Some(hooks_path) = &parsed.hooks {
        add_hooks_csv(&mut rows, hooks_path)?;
    }
    let ranked = write_outputs(&rows, &parsed.out_dir)?;
    println!(
        "gap-census: {} log(s), {} row(s) -> {}/census.csv, {}/census_top.md",
        files.len(),
        ranked.len(),
        parsed.out_dir.display(),
        parsed.out_dir.display()
    );
    Ok(())
}

fn parse_cli(args: &[String]) -> Result<CliArgs, String> {
    let mut out_dir = PathBuf::from("target/gap-census");
    let mut hooks = None;
    let mut floors = None;
    let mut actual = None;
    let mut check_ratchet = None;
    let mut inputs = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                let val = next_arg(args, &mut i, "--out")?;
                out_dir = PathBuf::from(val);
            }
            "--hooks" => {
                let val = next_arg(args, &mut i, "--hooks")?;
                hooks = Some(PathBuf::from(val));
            }
            "--floors" => {
                let val = next_arg(args, &mut i, "--floors")?;
                floors = Some(PathBuf::from(val));
            }
            "--actual" => {
                let val = next_arg(args, &mut i, "--actual")?;
                actual = Some(PathBuf::from(val));
            }
            "--check-ratchet" => {
                let val = next_arg(args, &mut i, "--check-ratchet")?;
                check_ratchet = Some(PathBuf::from(val));
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown gap-census flag '{other}'"));
            }
            path => inputs.push(PathBuf::from(path)),
        }
        i += 1;
    }
    Ok(CliArgs {
        out_dir,
        hooks,
        floors,
        actual,
        check_ratchet,
        inputs,
    })
}

fn next_arg<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, String> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

fn expand_inputs(inputs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = BTreeSet::new();
    for path in inputs {
        if path.is_dir() {
            collect_logs_recursive(path, &mut out)?;
        } else if path.is_file() {
            out.insert(path.clone());
        } else {
            return Err(format!("input path does not exist: '{}'", path.display()));
        }
    }
    Ok(out.into_iter().collect())
}

fn collect_logs_recursive(dir: &Path, out: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|err| format!("failed to read directory '{}': {err}", dir.display()))?;
    for entry in entries {
        let entry =
            entry.map_err(|err| format!("failed to read entry in '{}': {err}", dir.display()))?;
        let path = entry.path();
        if path.is_dir() {
            collect_logs_recursive(&path, out)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("log" | "err")
        ) {
            out.insert(path);
        }
    }
    Ok(())
}

/// Aggregates gap rows across a slice of log files, folding rate-limited `(N so far)` counters.
pub fn census_files(paths: &[PathBuf]) -> Result<BTreeMap<(String, String), CensusRow>, String> {
    let mut rows: BTreeMap<(String, String), CensusRow> = BTreeMap::new();
    for path in paths {
        let content = fs::read_to_string(path)
            .map_err(|err| format!("failed to read log '{}': {err}", path.display()))?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        let src = source_of(path);
        census_text(&mut rows, &path.to_string_lossy(), name, &src, &content);
    }
    Ok(rows)
}

/// Parses one log stream into `rows`, folding rate-limited counts per
/// `(match, kind, key, who, graph)` via `max(line_count, max_so_far)`.
pub fn census_text(
    rows: &mut BTreeMap<(String, String), CensusRow>,
    path_id: &str,
    file_name: &str,
    source_tag: &str,
    content: &str,
) {
    type CounterKey = (String, String, String, String, String);
    let mut matches: BTreeMap<String, (String, String, BTreeSet<String>)> = BTreeMap::new();
    let mut cur_match: Option<String> = None;
    let mut per: BTreeMap<CounterKey, (u64, u64)> = BTreeMap::new();
    let src_kind = source_tag.split(':').next().unwrap_or("log").to_owned();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((mid, map, mode, heroes)) = parse_match_on(line) {
            cur_match = Some(mid.clone());
            matches.insert(mid, (map, mode, heroes));
            continue;
        }
        let Some(hit) = parse_line(line) else {
            if let Some(mid) = extract_match_id(line) {
                cur_match = Some(mid);
            }
            continue;
        };
        let found_mid = extract_match_id(line);
        let mid = found_mid.clone().or_else(|| cur_match.clone());
        if let Some(m) = found_mid {
            cur_match = Some(m);
        }
        let stamp = match extract_timestamp(line) {
            Some(ts) => format!("{file_name} {ts}"),
            None => file_name.to_owned(),
        };
        let row_key = (hit.kind.to_owned(), hit.key.clone());
        let row = rows.entry(row_key).or_insert_with(|| {
            let mut r = CensusRow::new(hit.kind, &hit.key);
            r.first = stamp.clone();
            r.sample = truncate_chars(line.trim(), 300);
            r
        });
        row.last = stamp;

        let mid_key = mid.clone().unwrap_or_default();
        let who_key = hit.who.clone().unwrap_or_default();
        let graph_key = hit.graph.clone().unwrap_or_default();
        let counter = per
            .entry((
                mid_key,
                hit.kind.to_owned(),
                hit.key.clone(),
                who_key,
                graph_key,
            ))
            .or_insert((0, 0));
        counter.0 += 1;
        counter.1 = counter.1.max(hit.so_far);

        if let Some(mid_str) = mid {
            row.matches.insert((path_id.to_owned(), mid_str.clone()));
            if let Some((mp, md, hs)) = matches.get(&mid_str) {
                row.maps.insert(mp.clone());
                row.modes.insert(md.clone());
                for h in hs {
                    row.heroes.insert(h.clone());
                }
            }
        }
        if let Some(g) = hit.graph {
            row.graphs.insert(g);
        }
        if let Some(e) = hit.entity {
            row.entities.insert(e);
        }
        if let Some(w) = hit.who {
            row.who.insert(w);
        }
        row.sources.insert(src_kind.clone());
    }

    for ((_, kind, key, _, _), (lines, max_so_far)) in per {
        if let Some(row) = rows.get_mut(&(kind, key)) {
            row.count += lines.max(max_so_far);
        }
    }
}

/// Normalizes a refusal line key by folding `0x...` hex literals and uppercase hex IDs (`>=4`
/// chars) to `H`, folding decimal runs to `N`, and truncating to 120 characters.
pub fn normalize_refusal_key(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut hex_folded = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        // Fold explicit 0x/0X hex literals.
        if bytes[i] == b'0'
            && i + 2 < bytes.len()
            && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X')
            && bytes[i + 2].is_ascii_hexdigit()
        {
            let prev_is_word = i > 0 && is_word_byte(bytes[i - 1]);
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            let next_is_word = j < bytes.len() && is_word_byte(bytes[j]);
            if !prev_is_word && !next_is_word {
                hex_folded.push('H');
                i = j;
                continue;
            }
        }
        // Fold bare uppercase hex words of length >= 4 (matches OpenWatch `\b[0-9A-F]{4,}\b`).
        if is_word_byte(bytes[i]) {
            let start = i;
            while i < bytes.len() && is_word_byte(bytes[i]) {
                i += 1;
            }
            let word = &bytes[start..i];
            if word.len() >= 4
                && word
                    .iter()
                    .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(b))
            {
                hex_folded.push('H');
            } else {
                hex_folded.push_str(&s[start..i]);
            }
            continue;
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        hex_folded.push(ch);
        i += ch.len_utf8();
    }

    let mut out = String::with_capacity(hex_folded.len());
    let mut in_digits = false;
    for ch in hex_folded.chars() {
        if ch.is_ascii_digit() {
            if !in_digits {
                out.push('N');
                in_digits = true;
            }
        } else {
            in_digits = false;
            out.push(ch);
        }
    }
    truncate_chars(&out, 120).trim().to_owned()
}

/// Parses a single server log line against OpenWatch's 6 `PATTERNS`.
pub fn parse_line(line: &str) -> Option<ParsedGap> {
    let (kind, key, extra_entity) = match_gap_pattern(line)?;
    let (at_entity, graph) = extract_at_location(line);
    Some(ParsedGap {
        kind,
        key,
        entity: at_entity.or(extra_entity),
        graph,
        who: extract_who(line),
        so_far: extract_so_far(line),
    })
}

fn match_gap_pattern(line: &str) -> Option<(&'static str, String, Option<String>)> {
    // 1. no-answer: "a graph reads <key>: the server has no answer"
    if let Some(pos) = line.find("a graph reads ") {
        let rest = &line[pos + "a graph reads ".len()..];
        if let Some(end) = rest.find(": the server has no answer") {
            let key = rest[..end].trim();
            if !key.is_empty() && !key.chars().any(char::is_whitespace) {
                return Some(("no-answer", key.to_owned(), None));
            }
        }
    }
    // 2. not-computed: "config var <key> is not computed on the server"
    if let Some(pos) = line.find("config var ") {
        let rest = &line[pos + "config var ".len()..];
        if let Some(end) = rest.find(" is not computed on the server") {
            let key = rest[..end].trim();
            if !key.is_empty() && !key.chars().any(char::is_whitespace) {
                return Some(("not-computed", key.to_owned(), None));
            }
        }
    }
    // 3. no-model: "node class <key> has no model in this world"
    if let Some(pos) = line.find("node class ") {
        let rest = &line[pos + "node class ".len()..];
        if let Some(end) = rest.find(" has no model in this world") {
            let key = rest[..end].trim();
            if !key.is_empty() && !key.chars().any(char::is_whitespace) {
                return Some(("no-model", key.to_owned(), None));
            }
        }
    }
    // 4. engine-order: "engine order <key> from <entity> (kept; no engine acts on it)"
    if let Some(pos) = line.find("engine order ") {
        let rest = &line[pos + "engine order ".len()..];
        if let Some(from_pos) = rest.find(" from ") {
            let key = rest[..from_pos].trim();
            let after_from = &rest[from_pos + " from ".len()..];
            if let Some(end) = after_from.find(" (kept; no engine acts on it)") {
                let entity = after_from[..end].trim();
                if !key.is_empty()
                    && !key.chars().any(char::is_whitespace)
                    && !entity.is_empty()
                    && entity.bytes().all(is_word_byte)
                {
                    return Some(("engine-order", key.to_owned(), Some(entity.to_owned())));
                }
            }
        }
    }
    // 5. not-handled: "[<<<] <key> (wire <digits>)...not handled"
    if let Some(pos) = line.find("[<<<] ") {
        let rest = &line[pos + "[<<<] ".len()..];
        if let Some(wire_pos) = rest.find(" (wire ") {
            let key = rest[..wire_pos].trim();
            let after_wire = &rest[wire_pos + " (wire ".len()..];
            if let Some(close_pos) = after_wire.find(')') {
                let wire_digits = &after_wire[..close_pos];
                let tail = &after_wire[close_pos + 1..];
                if !key.is_empty()
                    && !key.chars().any(char::is_whitespace)
                    && !wire_digits.is_empty()
                    && wire_digits.bytes().all(|b| b.is_ascii_digit())
                    && tail.contains("not handled")
                {
                    return Some(("not-handled", key.to_owned(), None));
                }
            }
        }
    }
    // 6. refusal: "(?:\w+ ){0,3}refused\b.* | bad input record.* | \bassert(?:ion)?\b.*" (case-insensitive)
    if let Some(snippet) = find_refusal_snippet(line) {
        let key = normalize_refusal_key(snippet);
        if !key.is_empty() {
            return Some(("refusal", key, None));
        }
    }
    None
}

fn find_refusal_snippet(line: &str) -> Option<&str> {
    let lower = line.to_ascii_lowercase();
    if let Some(pos) = find_word_boundary(&lower, "refused") {
        let start = back_up_words(&lower, pos, 3);
        return Some(&line[start..]);
    }
    if let Some(pos) = lower.find("bad input record") {
        return Some(&line[pos..]);
    }
    if let Some(pos) = find_word_boundary(&lower, "assertion") {
        return Some(&line[pos..]);
    }
    if let Some(pos) = find_word_boundary(&lower, "assert") {
        return Some(&line[pos..]);
    }
    None
}

fn find_word_boundary(haystack: &str, needle: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_ok = start == 0 || !is_word_byte(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_word_byte(bytes[end]);
        if left_ok && right_ok {
            return Some(start);
        }
        offset = start + 1;
    }
    None
}

fn back_up_words(lower: &str, pos: usize, max_words: usize) -> usize {
    let bytes = lower.as_bytes();
    let mut idx = pos;
    let mut words = 0;
    while words < max_words && idx > 0 && bytes[idx - 1] == b' ' {
        let space_pos = idx - 1;
        let mut word_start = space_pos;
        while word_start > 0 && is_word_byte(bytes[word_start - 1]) {
            word_start -= 1;
        }
        if word_start == space_pos {
            break;
        }
        idx = word_start;
        words += 1;
    }
    idx
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_upper_hex4(s: &str) -> bool {
    s.len() == 4
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

fn extract_timestamp(line: &str) -> Option<&str> {
    let b = line.as_bytes();
    if b.len() < 9 {
        return None;
    }
    if !(b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b':'
        && b[3].is_ascii_digit()
        && b[4].is_ascii_digit()
        && b[5] == b':'
        && b[6].is_ascii_digit()
        && b[7].is_ascii_digit())
    {
        return None;
    }
    let mut end = 8;
    if end < b.len() && b[end] == b'.' {
        let dot = end;
        end += 1;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        if end == dot + 1 {
            return None;
        }
    }
    if end < b.len() && b[end].is_ascii_whitespace() {
        Some(&line[..end])
    } else {
        None
    }
}

fn extract_match_id(line: &str) -> Option<String> {
    let mut offset = 0;
    while let Some(rel) = line[offset..].find("match ") {
        let start = offset + rel + "match ".len();
        if start + 5 <= line.len() {
            let id = &line[start..start + 4];
            let sep = line.as_bytes()[start + 4];
            if is_upper_hex4(id) && (sep == b':' || sep == b' ') {
                return Some(id.to_owned());
            }
        }
        offset = start;
    }
    None
}

fn parse_match_on(line: &str) -> Option<(String, String, String, BTreeSet<String>)> {
    let pos = line.find("match ")?;
    let rest = &line[pos + "match ".len()..];
    if rest.len() < 8 {
        return None;
    }
    let mid = &rest[..4];
    if !is_upper_hex4(mid) || !rest[4..].starts_with(" on ") {
        return None;
    }
    let after_on = &rest[8..];
    let colon_pos = after_on.find("): ")?;
    let map_and_mode = &after_on[..colon_pos];
    let open_paren = map_and_mode.rfind(" (")?;
    let map = map_and_mode[..open_paren].to_owned();
    let mode = map_and_mode[open_paren + 2..].to_owned();
    let tail = &after_on[colon_pos + 3..];
    let heroes = extract_heroes_from_roster(tail);
    Some((mid.to_owned(), map, mode, heroes))
}

fn extract_heroes_from_roster(text: &str) -> BTreeSet<String> {
    let mut heroes = BTreeSet::new();
    let mut offset = 0;
    while let Some(rel) = text[offset..].find('(') {
        let start = offset + rel + 1;
        let Some(end_rel) = text[start..].find(')') else {
            break;
        };
        let inside = &text[start..start + end_rel];
        if let Some(comma_pos) = inside.find(", team ") {
            let team_digits = &inside[comma_pos + ", team ".len()..];
            if !team_digits.is_empty() && team_digits.bytes().all(|b| b.is_ascii_digit()) {
                let hero = &inside[..comma_pos];
                if !hero.is_empty() {
                    heroes.insert(hero.to_owned());
                }
            }
        }
        offset = start + end_rel + 1;
    }
    heroes
}

fn extract_so_far(line: &str) -> u64 {
    let mut best = 0u64;
    let mut offset = 0;
    while let Some(rel) = line[offset..].find(" so far)") {
        let end = offset + rel;
        let mut start = end;
        let bytes = line.as_bytes();
        while start > 0 && bytes[start - 1].is_ascii_digit() {
            start -= 1;
        }
        if start > 0 && bytes[start - 1] == b'(' && start < end {
            if let Ok(val) = line[start..end].parse::<u64>() {
                best = best.max(val);
            }
        }
        offset = end + " so far)".len();
    }
    best
}

fn extract_at_location(line: &str) -> (Option<String>, Option<String>) {
    let Some(pos) = line.find("(at entity ") else {
        return (None, None);
    };
    let rest = &line[pos + "(at entity ".len()..];
    let Some(graph_sep) = rest.find(", graph ") else {
        return (None, None);
    };
    let entity = &rest[..graph_sep];
    if entity.is_empty()
        || !entity
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
    {
        return (None, None);
    }
    let after_graph = &rest[graph_sep + ", graph ".len()..];
    let graph_end = after_graph.find([',', ')']).unwrap_or(after_graph.len());
    let graph = &after_graph[..graph_end];
    if graph.is_empty() || !graph.bytes().all(|b| b.is_ascii_hexdigit()) {
        return (None, None);
    }
    (Some(entity.to_owned()), Some(graph.to_owned()))
}

fn extract_who(line: &str) -> Option<String> {
    let mid_pos = line.find("match ")?;
    let rest = &line[mid_pos + "match ".len()..];
    if rest.len() < 6 || !is_upper_hex4(&rest[..4]) || !rest[4..].starts_with(": ") {
        return None;
    }
    let after_mid = &rest[6..];
    let script_pos = after_mid.find(": [script]")?;
    Some(after_mid[..script_pos].to_owned())
}

fn source_of(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let file = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unknown");
    if p.contains("/local/e2e/") || file.contains("e2e") {
        format!("e2e:{file}")
    } else if p.ends_with(".err") || p.contains("/logs/") {
        format!("live:{file}")
    } else {
        format!("log:{file}")
    }
}

fn add_hooks_csv(
    rows: &mut BTreeMap<(String, String), CensusRow>,
    path: &Path,
) -> Result<(), String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read hooks CSV '{}': {err}", path.display()))?;
    let mut lines = content.lines();
    let Some(header_line) = lines.next() else {
        return Ok(());
    };
    let headers = parse_csv_line(header_line);
    let idx = |name: &str| headers.iter().position(|h| h == name);
    let (Some(i_kind), Some(i_hook)) = (idx("kind"), idx("hook")) else {
        return Err("hooks CSV missing required 'kind' or 'hook' columns".to_owned());
    };
    let i_asked = idx("asked_for");
    let i_sites = idx("sites");
    let i_world = idx("world");

    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let cols = parse_csv_line(line);
        let (Some(kind), Some(hook)) = (cols.get(i_kind), cols.get(i_hook)) else {
            continue;
        };
        let row = rows.entry((kind.clone(), hook.clone())).or_insert_with(|| {
            let mut r = CensusRow::new(kind, hook);
            let asked = i_asked.and_then(|i| cols.get(i)).map_or("", String::as_str);
            let sites = i_sites.and_then(|i| cols.get(i)).map_or("", String::as_str);
            r.sample = format!("asked for on {asked} at {sites}");
            r.sources.insert("static".to_owned());
            r
        });
        if let Some(world) = i_world.and_then(|i| cols.get(i)) {
            if !world.is_empty() {
                row.entities.insert(world.clone());
            }
        }
    }
    Ok(())
}

/// Renders ranked `census.csv` and `census_top.md` into `out_dir`.
pub fn write_outputs(
    rows: &BTreeMap<(String, String), CensusRow>,
    out_dir: &Path,
) -> Result<Vec<CensusRow>, String> {
    fs::create_dir_all(out_dir)
        .map_err(|err| format!("failed to create output dir '{}': {err}", out_dir.display()))?;
    let mut ranked: Vec<CensusRow> = rows.values().cloned().collect();
    ranked.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.matches.len().cmp(&a.matches.len()))
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.key.cmp(&b.key))
    });

    let csv_path = out_dir.join("census.csv");
    fs::write(&csv_path, render_csv(&ranked))
        .map_err(|err| format!("failed to write '{}': {err}", csv_path.display()))?;

    let md_path = out_dir.join("census_top.md");
    fs::write(&md_path, render_markdown_top(&ranked))
        .map_err(|err| format!("failed to write '{}': {err}", md_path.display()))?;

    Ok(ranked)
}

/// Formats ranked census rows as RFC-4180 CSV.
pub fn render_csv(ranked: &[CensusRow]) -> String {
    let mut out = String::from(
        "rank,kind,class_or_id,count,matches,modes,maps,heroes,graphs,entities_or_worlds,who,sources,first,last,sample\n",
    );
    for (i, r) in ranked.iter().enumerate() {
        let fields = [
            (i + 1).to_string(),
            r.kind.clone(),
            r.key.clone(),
            r.count.to_string(),
            r.matches.len().to_string(),
            join_set(&r.modes, 99, "; "),
            join_set(&r.maps, 99, "; "),
            join_set(&r.heroes, 99, "; "),
            join_set(&r.graphs, 99, " "),
            join_set(&r.entities, 99, " "),
            join_set(&r.who, 20, "; "),
            join_set(&r.sources, 8, " "),
            r.first.clone(),
            r.last.clone(),
            r.sample.clone(),
        ];
        for (idx, field) in fields.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&csv_escape(field));
        }
        out.push('\n');
    }
    out
}

/// Formats the top 40 ranked census rows as a Markdown summary table.
pub fn render_markdown_top(ranked: &[CensusRow]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in ranked {
        *counts.entry(r.kind.as_str()).or_insert(0) += 1;
    }
    let mut out = String::from("# Gap census (top 40)\n\nRows per kind: ");
    let summary: Vec<String> = counts.iter().map(|(k, n)| format!("{k} {n}")).collect();
    out.push_str(&summary.join(", "));
    out.push_str(
        "\n\n| # | kind | class/id | count | matches | modes | graphs | who / worlds |\n\
         |---|---|---|---|---|---|---|---|\n",
    );
    for (i, r) in ranked.iter().take(40).enumerate() {
        let who = if !r.who.is_empty() {
            join_set(&r.who, 3, "; ")
        } else {
            join_set(&r.entities, 4, " ")
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            i + 1,
            r.kind,
            r.key.replace('|', "\\|"),
            r.count,
            r.matches.len(),
            join_set(&r.modes, 4, "; "),
            join_set(&r.graphs, 4, " "),
            who.replace('|', "\\|"),
        ));
    }
    out
}

fn join_set(set: &BTreeSet<String>, limit: usize, sep: &str) -> String {
    let items: Vec<&str> = set.iter().take(limit).map(String::as_str).collect();
    let mut out = items.join(sep);
    if set.len() > limit {
        out.push_str(&format!(" (+{})", set.len() - limit));
    }
    out
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _next = chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    out.push(cur);
    out
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_rate_limited_counters_and_normalizes_hex_and_decimal_ids() {
        let log = "\
12:00:01.250 match A1B2 on MapAlpha (Skirmish): (ActorOne, team 1) (ActorTwo, team 2)\n\
12:00:02.000 match A1B2: graph 0E8E: [script] a graph reads FooVar: the server has no answer (at entity 001A, graph 0E8E, node 7) (12 so far)\n\
12:00:03.000 match A1B2: graph 0E8E: [script] a graph reads FooVar: the server has no answer (at entity 001A, graph 0E8E, node 7) (45 so far)\n\
12:00:04.000 match A1B2: config var SomeCfg is not computed on the server (3 so far)\n\
12:00:05.000 match A1B2: node class MissingNode has no model in this world\n\
12:00:06.000 match A1B2: engine order DoMove from Ent9 (kept; no engine acts on it)\n\
12:00:07.000 match A1B2: [<<<] MsgFoo (wire 1234) not handled\n\
12:00:08.000 match A1B2: policy refused connect 0x1A2B3C port 1119 entity DEADBEEF tick 42\n\
12:00:09.000 match A1B2: policy refused connect 0x99FF port 2220 entity CAFEBABE tick 99\n";

        let mut rows = BTreeMap::new();
        census_text(&mut rows, "run1.log", "run1.log", "live:run1.log", log);

        let no_ans = rows
            .get(&("no-answer".to_owned(), "FooVar".to_owned()))
            .expect("no-answer row");
        assert_eq!(no_ans.count, 45);
        assert_eq!(no_ans.matches.len(), 1);
        assert!(no_ans.maps.contains("MapAlpha"));
        assert!(no_ans.modes.contains("Skirmish"));
        assert!(no_ans.heroes.contains("ActorOne"));
        assert!(no_ans.graphs.contains("0E8E"));
        assert!(no_ans.entities.contains("001A"));
        assert!(no_ans.who.contains("graph 0E8E"));

        assert_eq!(
            rows.get(&("not-computed".to_owned(), "SomeCfg".to_owned()))
                .expect("not-computed")
                .count,
            3
        );
        assert_eq!(
            rows.get(&("no-model".to_owned(), "MissingNode".to_owned()))
                .expect("no-model")
                .count,
            1
        );
        let order = rows
            .get(&("engine-order".to_owned(), "DoMove".to_owned()))
            .expect("engine-order");
        assert_eq!(order.count, 1);
        assert!(order.entities.contains("Ent9"));
        assert_eq!(
            rows.get(&("not-handled".to_owned(), "MsgFoo".to_owned()))
                .expect("not-handled")
                .count,
            1
        );

        // Both refusal lines normalize to the exact same key and fold to count=2.
        let expected_key = "policy refused connect H port H entity H tick N";
        let refusal = rows
            .get(&("refusal".to_owned(), expected_key.to_owned()))
            .expect("folded refusal");
        assert_eq!(refusal.count, 2);

        let ranked: Vec<CensusRow> = {
            let mut v: Vec<_> = rows.values().cloned().collect();
            v.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));
            v
        };
        let csv = render_csv(&ranked);
        assert!(csv.starts_with("rank,kind,class_or_id,count,matches,"));
        assert!(csv.contains("no-answer,FooVar,45,1,"));

        let md = render_markdown_top(&ranked);
        assert!(md.starts_with("# Gap census (top 40)"));
        assert!(md.contains("| 1 | no-answer | FooVar | 45 | 1 |"));
    }

    #[test]
    fn line_count_wins_when_larger_than_so_far() {
        let log = "\
00:00:01 match 0001: a graph reads Bar: the server has no answer (1 so far)\n\
00:00:02 match 0001: a graph reads Bar: the server has no answer (1 so far)\n\
00:00:03 match 0001: a graph reads Bar: the server has no answer (1 so far)\n";
        let mut rows = BTreeMap::new();
        census_text(&mut rows, "a.log", "a.log", "log:a.log", log);
        assert_eq!(
            rows.get(&("no-answer".to_owned(), "Bar".to_owned()))
                .expect("row")
                .count,
            3
        );
    }
}
