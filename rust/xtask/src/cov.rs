//! Static StateScript, STU field, and Workshop coverage analyzers (`cargo xtask cov ...`).
//!
//! Provenance:
//! - Design and TSV/CSV output contracts adapted from OpenWatch Snapshot License 1.0
//!   (`OpenWatch` commit `45b5c2ce`: `cmd/covdump/main.go`, `cmd/fieldcov/main.go`,
//!   `cmd/statecov/main.go`, `cmd/statecov/clientonly.go`, `cmd/wscov/main.go`).
//! - Implemented purely over generic schema/graph/text inputs with zero hero/map/mode
//!   hardcoding and zero extra workspace dependencies.
//! - EURYDICE's runtime JSON capture (`rust/crates/sim/src/scene_assets/tests/script_coverage.rs`)
//!   with `source_revision` and `graph_bundle_sha256` stamping remains untouched.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::PathBuf;

const MAX_DISTINCT_VALUES: usize = 200;
const TOP_DISTINCT_VALUES: usize = 6;
const MAX_PATH_HOPS: usize = 64;
const SHARED_GRAPH_HERO_THRESHOLD: usize = 4;

/// Entry point for `cargo xtask cov <covdump|fieldcov|statecov|wscov> [args...]`.
pub(crate) fn run(args: &[String]) -> Result<(), String> {
    let Some(sub) = args.first().map(String::as_str) else {
        print_cov_help();
        return Ok(());
    };
    match sub {
        "-h" | "--help" | "help" => {
            print_cov_help();
            Ok(())
        }
        "covdump" => run_covdump(&args[1..]),
        "fieldcov" => run_fieldcov(&args[1..]),
        "statecov" => run_statecov(&args[1..]),
        "wscov" => run_wscov(&args[1..]),
        other => Err(format!(
            "unknown cov subcommand '{other}'; expected covdump|fieldcov|statecov|wscov"
        )),
    }
}

fn print_cov_help() {
    println!(
        "ORPHEUS static coverage analyzers\n\
         \n\
         USAGE:\n\
         \tcargo xtask cov covdump [--ops|--cvars] --input <PATH>\n\
         \tcargo xtask cov fieldcov <records.tsv> [out.tsv]\n\
         \tcargo xtask cov statecov <graphs.tsv> <begun.tsv|capture.json> [out.csv]\n\
         \tcargo xtask cov wscov [--files] [--top N] [--why TEXT] [--catalogue PATH] <dir|files...>"
    );
}

// ---------------------------------------------------------------------------
// covdump
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CovNodeEntry {
    pub(crate) class: String,
    pub(crate) stub: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CovOpEntry {
    pub(crate) opcode: u32,
    pub(crate) name: String,
    pub(crate) status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CovCvarEntry {
    pub(crate) class: String,
    pub(crate) status: String,
    pub(crate) site: String,
    pub(crate) role: String,
}

/// Formats runtime node classes deterministically (sorted by class name).
/// Classes marked `stub` receive a trailing `\tstub`.
pub(crate) fn format_covdump_nodes(entries: &[CovNodeEntry]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| a.class.cmp(&b.class).then_with(|| a.stub.cmp(&b.stub)));
    sorted.dedup();
    let mut out = String::new();
    for entry in sorted {
        if entry.stub {
            out.push_str(&format!("{}\tstub\n", entry.class));
        } else {
            out.push_str(&format!("{}\n", entry.class));
        }
    }
    out
}

/// Formats expression opcodes deterministically (`opcode\tname\tstatus`).
pub(crate) fn format_covdump_ops(entries: &[CovOpEntry]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| {
        a.opcode
            .cmp(&b.opcode)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.status.cmp(&b.status))
    });
    sorted.dedup();
    let mut out = String::new();
    for entry in sorted {
        out.push_str(&format!(
            "{}\t{}\t{}\n",
            entry.opcode, entry.name, entry.status
        ));
    }
    out
}

/// Formats config var entries deterministically (`class\tstatus\tsite\trole`).
pub(crate) fn format_covdump_cvars(entries: &[CovCvarEntry]) -> String {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| {
        a.class
            .cmp(&b.class)
            .then_with(|| a.status.cmp(&b.status))
            .then_with(|| a.site.cmp(&b.site))
            .then_with(|| a.role.cmp(&b.role))
    });
    sorted.dedup();
    let mut out = String::new();
    for entry in sorted {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            entry.class, entry.status, entry.site, entry.role
        ));
    }
    out
}

fn parse_covdump_nodes(raw: &str) -> Result<Vec<CovNodeEntry>, String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let class = parts.next().unwrap_or_default().trim();
        if class.is_empty() {
            return Err(format!("covdump line {}: empty class name", idx + 1));
        }
        let stub = parts
            .next()
            .is_some_and(|tag| tag.trim().eq_ignore_ascii_case("stub"));
        out.push(CovNodeEntry {
            class: class.to_owned(),
            stub,
        });
    }
    Ok(out)
}

fn parse_covdump_ops(raw: &str) -> Result<Vec<CovOpEntry>, String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 3 {
            return Err(format!(
                "covdump -ops line {}: expected 3 tab-separated columns (opcode, name, status)",
                idx + 1
            ));
        }
        let opcode = parts[0]
            .trim()
            .parse::<u32>()
            .map_err(|err| format!("covdump -ops line {}: invalid opcode: {err}", idx + 1))?;
        out.push(CovOpEntry {
            opcode,
            name: parts[1].trim().to_owned(),
            status: parts[2].trim().to_owned(),
        });
    }
    Ok(out)
}

fn parse_covdump_cvars(raw: &str) -> Result<Vec<CovCvarEntry>, String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('\t').collect();
        if parts.len() < 4 {
            return Err(format!(
                "covdump -cvars line {}: expected 4 tab-separated columns (class, status, site, role)",
                idx + 1
            ));
        }
        out.push(CovCvarEntry {
            class: parts[0].trim().to_owned(),
            status: parts[1].trim().to_owned(),
            site: parts[2].trim().to_owned(),
            role: parts[3].trim().to_owned(),
        });
    }
    Ok(out)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CovDumpMode {
    Nodes,
    Ops,
    Cvars,
}

fn run_covdump(args: &[String]) -> Result<(), String> {
    let mut mode = CovDumpMode::Nodes;
    let mut input: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ops" | "-ops" => mode = CovDumpMode::Ops,
            "--cvars" | "-cvars" => mode = CovDumpMode::Cvars,
            "--nodes" | "-nodes" => mode = CovDumpMode::Nodes,
            "--input" | "-input" => {
                let next = args
                    .get(i + 1)
                    .ok_or_else(|| "covdump: missing path after --input".to_owned())?;
                input = Some(PathBuf::from(next));
                i += 1;
            }
            other if !other.starts_with('-') && input.is_none() => {
                input = Some(PathBuf::from(other));
            }
            other => return Err(format!("covdump: unexpected argument '{other}'")),
        }
        i += 1;
    }
    let path = input.ok_or_else(|| {
        "usage: cargo xtask cov covdump [--ops|--cvars] --input <PATH>".to_owned()
    })?;
    let raw = fs::read_to_string(&path)
        .map_err(|err| format!("covdump: failed to read '{}': {err}", path.display()))?;
    let rendered = match mode {
        CovDumpMode::Nodes => format_covdump_nodes(&parse_covdump_nodes(&raw)?),
        CovDumpMode::Ops => format_covdump_ops(&parse_covdump_ops(&raw)?),
        CovDumpMode::Cvars => format_covdump_cvars(&parse_covdump_cvars(&raw)?),
    };
    print!("{rendered}");
    Ok(())
}

// ---------------------------------------------------------------------------
// fieldcov
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FieldRecord {
    pub(crate) hero: String,
    pub(crate) asset: String,
    pub(crate) class: String,
    pub(crate) field: String,
    pub(crate) value: String,
    pub(crate) default_value: Option<String>,
    pub(crate) is_const_var: bool,
}

#[derive(Debug, Default)]
struct FieldStat {
    present: usize,
    total: usize,
    nondefault: usize,
    heroes: BTreeSet<String>,
    example: String,
    values: BTreeMap<String, usize>,
}

/// Returns true when a canonicalized textual value is non-zero / non-empty.
pub(crate) fn value_is_present(value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() || v == "nil" || v == "null" || v == "false" || v == "0" || v == "0.0" {
        return false;
    }
    if v == "arr[0]" || v == "map[0]" || v == "0x0" || v == "0X0" {
        return false;
    }
    if let Ok(n) = v.parse::<f64>() {
        return n != 0.0 && !n.is_nan();
    }
    if let Some(hex) = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return hex.bytes().any(|b| b != b'0');
        }
    }
    true
}

/// Returns true when `value` differs from `default_value` (or from zero when no default is given).
/// Constant config vars (`is_const_var`) compare their unwrapped scalar text identically.
pub(crate) fn value_is_nondefault(
    value: &str,
    default_value: Option<&str>,
    _is_const_var: bool,
) -> bool {
    let Some(def_raw) = default_value else {
        return value_is_present(value);
    };
    let v = value.trim();
    let d = def_raw.trim();
    if d.is_empty() {
        return value_is_present(v);
    }
    if let (Ok(vn), Ok(dn)) = (v.parse::<f64>(), d.parse::<f64>()) {
        return vn != dn && !vn.is_nan();
    }
    if let (Some(vh), Some(dh)) = (strip_hex_prefix(v), strip_hex_prefix(d)) {
        if vh.bytes().all(|b| b.is_ascii_hexdigit()) && dh.bytes().all(|b| b.is_ascii_hexdigit()) {
            return u64::from_str_radix(vh, 16) != u64::from_str_radix(dh, 16);
        }
    }
    v != d
}

fn strip_hex_prefix(s: &str) -> Option<&str> {
    s.strip_prefix("0x").or_else(|| s.strip_prefix("0X"))
}

fn canonical_value_key(value: &str) -> String {
    let trimmed = value.trim().replace(' ', "_");
    if trimmed.len() > 24 {
        trimmed[..24].to_owned()
    } else {
        trimmed
    }
}

/// Aggregates field coverage records into a deterministic TSV matching OpenWatch `fieldcov`.
pub(crate) fn aggregate_fieldcov(records: &[FieldRecord]) -> String {
    let mut stats: BTreeMap<(String, String), FieldStat> = BTreeMap::new();
    for rec in records {
        let stat = stats
            .entry((rec.class.clone(), rec.field.clone()))
            .or_default();
        stat.total += 1;
        if value_is_present(&rec.value) {
            stat.present += 1;
        }
        if value_is_nondefault(&rec.value, rec.default_value.as_deref(), rec.is_const_var) {
            stat.nondefault += 1;
            if !rec.hero.is_empty() {
                stat.heroes.insert(rec.hero.clone());
            }
            if stat.example.is_empty() && !rec.asset.is_empty() {
                stat.example = rec.asset.clone();
            }
            let key = canonical_value_key(&rec.value);
            if stat.values.contains_key(&key) || stat.values.len() < MAX_DISTINCT_VALUES {
                *stat.values.entry(key).or_insert(0) += 1;
            }
        }
    }
    let mut out = String::from(
        "class\tfield\tpresent\ttotal\theroes\texample\tnondefault\tdistinct\tvalues\n",
    );
    for ((class, field), stat) in stats {
        let heroes = stat.heroes.iter().cloned().collect::<Vec<_>>().join(";");
        let mut vals: Vec<(&String, &usize)> = stat.values.iter().collect();
        vals.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let top_vals = vals
            .iter()
            .take(TOP_DISTINCT_VALUES)
            .map(|(v, _)| v.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let distinct = if stat.values.len() >= MAX_DISTINCT_VALUES {
            format!("{}+", stat.values.len())
        } else {
            stat.values.len().to_string()
        };
        out.push_str(&format!(
            "{class}\t{field}\t{}\t{}\t{heroes}\t{}\t{}\t{distinct}\t{top_vals}\n",
            stat.present, stat.total, stat.example, stat.nondefault
        ));
    }
    out
}

fn parse_field_records(raw: &str) -> Result<Vec<FieldRecord>, String> {
    let mut out = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if idx == 0 && cols.first().is_some_and(|c| c.trim() == "hero") {
            continue;
        }
        if cols.len() < 5 {
            return Err(format!(
                "fieldcov line {}: expected at least 5 tab-separated columns (hero, asset, class, field, value[, default[, is_const_var]])",
                idx + 1
            ));
        }
        let default_value = cols
            .get(5)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let is_const_var = cols
            .get(6)
            .is_some_and(|s| matches!(s.trim(), "1" | "true" | "yes"));
        out.push(FieldRecord {
            hero: cols[0].trim().to_owned(),
            asset: cols[1].trim().to_owned(),
            class: cols[2].trim().to_owned(),
            field: cols[3].trim().to_owned(),
            value: cols[4].trim().to_owned(),
            default_value,
            is_const_var,
        });
    }
    Ok(out)
}

fn run_fieldcov(args: &[String]) -> Result<(), String> {
    let Some(input) = args.first() else {
        return Err("usage: cargo xtask cov fieldcov <records.tsv> [out.tsv]".to_owned());
    };
    let raw = fs::read_to_string(input)
        .map_err(|err| format!("fieldcov: failed to read '{input}': {err}"))?;
    let records = parse_field_records(&raw)?;
    let tsv = aggregate_fieldcov(&records);
    if let Some(out_path) = args.get(1) {
        fs::write(out_path, tsv)
            .map_err(|err| format!("fieldcov: failed to write '{out_path}': {err}"))?;
    } else {
        print!("{tsv}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// statecov
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CovNode {
    pub(crate) pos: i32,
    pub(crate) class: String,
    pub(crate) title: String,
    pub(crate) is_state: bool,
    pub(crate) client_only: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CovGraph {
    pub(crate) id: u32,
    pub(crate) heroes: BTreeSet<String>,
    pub(crate) entries: BTreeSet<i32>,
    pub(crate) nodes: BTreeMap<i32, CovNode>,
    pub(crate) edges: BTreeMap<i32, BTreeSet<i32>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GraphLaunch {
    /// Parent graph id, or `None` when launched by a non-graph asset (e.g., entity definition).
    pub(crate) parent: Option<u32>,
    /// Parent node positions naming the child graph (empty means graph-level reference).
    pub(crate) nodes: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReachNote {
    pub(crate) status: String,
    pub(crate) path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StateCovRow {
    pub(crate) hero: String,
    pub(crate) graph: u32,
    pub(crate) graph_heroes: usize,
    pub(crate) node: i32,
    pub(crate) class: String,
    pub(crate) title: String,
    pub(crate) reached: bool,
    pub(crate) begins: usize,
    pub(crate) reach: String,
    pub(crate) path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct HeroStateSummary {
    pub(crate) own: usize,
    pub(crate) own_reached: usize,
    pub(crate) own_plausible: usize,
    pub(crate) own_plausible_reached: usize,
    pub(crate) shared: usize,
    pub(crate) shared_reached: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct StateCovReport {
    pub(crate) rows: Vec<StateCovRow>,
    pub(crate) summaries: BTreeMap<String, HeroStateSummary>,
}

/// Heuristic mirroring OpenWatch's `needsTarget` regex: returns true when a node title or
/// class depends on another entity (enemy, ally, hit, contact, damage, etc.).
pub(crate) fn is_needs_target(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    const SUBSTRINGS: &[&str] = &[
        "target",
        "enem",
        "damag",
        "kill",
        "death",
        "died",
        "heal",
        "contact",
        "collid",
        "collision",
        "touch",
        "teammate",
        "allies",
        "nearby",
        "health pack",
        "pick up",
        "pickup",
        "impact",
        "deflect",
        "absorb",
        "player",
    ];
    if SUBSTRINGS.iter().any(|needle| lower.contains(needle)) {
        return true;
    }
    const WORD_PREFIXES: &[&str] = &["hit", "die", "ally"];
    lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| WORD_PREFIXES.iter().any(|prefix| tok.starts_with(prefix)))
}

/// Computes nodes flagged client-only or only reachable from entries through a flagged node.
pub(crate) fn client_only_nodes(graph: &CovGraph) -> BTreeSet<i32> {
    let flagged: BTreeSet<i32> = graph
        .nodes
        .values()
        .filter(|n| n.client_only)
        .map(|n| n.pos)
        .collect();
    let all = bfs_reachable(graph, |_| true);
    let server = bfs_reachable(graph, |pos| !flagged.contains(&pos));
    let mut out = flagged;
    for pos in all {
        if !server.contains(&pos) {
            out.insert(pos);
        }
    }
    out
}

fn bfs_reachable<F: Fn(i32) -> bool>(graph: &CovGraph, allow: F) -> BTreeSet<i32> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::new();
    for &entry in &graph.entries {
        if allow(entry) && seen.insert(entry) {
            queue.push_back(entry);
        }
    }
    while let Some(pos) = queue.pop_front() {
        if let Some(targets) = graph.edges.get(&pos) {
            for &t in targets {
                if allow(t) && seen.insert(t) {
                    queue.push_back(t);
                }
            }
        }
    }
    seen
}

/// Least fixpoint of graphs launched by a server-run asset or non-client-only graph node.
pub(crate) fn server_run_graphs(
    launches: &BTreeMap<u32, Vec<GraphLaunch>>,
    client_nodes: &BTreeMap<u32, BTreeSet<i32>>,
) -> BTreeSet<u32> {
    let mut run = BTreeSet::new();
    let mut changed = true;
    while changed {
        changed = false;
        for (&child, ls) in launches {
            if run.contains(&child) {
                continue;
            }
            let launched_by_server = ls.iter().any(|l| match l.parent {
                None => true,
                Some(parent) => {
                    if !run.contains(&parent) {
                        return false;
                    }
                    if l.nodes.is_empty() {
                        return true;
                    }
                    let cnodes = client_nodes.get(&parent);
                    l.nodes
                        .iter()
                        .any(|n| cnodes.is_none_or(|set| !set.contains(n)))
                }
            });
            if launched_by_server {
                run.insert(child);
                changed = true;
            }
        }
    }
    run
}

/// Computes deterministic reachability notes for every state node in `graph`.
pub(crate) fn compute_reachability(
    graph: &CovGraph,
    client_nodes: &BTreeSet<i32>,
    client_graph: bool,
) -> BTreeMap<i32, ReachNote> {
    let mut prev: BTreeMap<i32, Option<i32>> = BTreeMap::new();
    let mut queue = VecDeque::new();
    for &entry in &graph.entries {
        if let std::collections::btree_map::Entry::Vacant(slot) = prev.entry(entry) {
            slot.insert(None);
            queue.push_back(entry);
        }
    }
    while let Some(pos) = queue.pop_front() {
        if let Some(targets) = graph.edges.get(&pos) {
            for &target in targets {
                if let std::collections::btree_map::Entry::Vacant(slot) = prev.entry(target) {
                    slot.insert(Some(pos));
                    queue.push_back(target);
                }
            }
        }
    }
    let mut out = BTreeMap::new();
    for node in graph.nodes.values() {
        if !node.is_state {
            continue;
        }
        if node.client_only {
            out.insert(
                node.pos,
                ReachNote {
                    status: "CLIENT-ONLY".to_owned(),
                    path: String::new(),
                },
            );
            continue;
        }
        if client_graph {
            out.insert(
                node.pos,
                ReachNote {
                    status: "CLIENT-ONLY".to_owned(),
                    path: "launched only by client-only nodes".to_owned(),
                },
            );
            continue;
        }
        if client_nodes.contains(&node.pos) {
            out.insert(
                node.pos,
                ReachNote {
                    status: "CLIENT-ONLY".to_owned(),
                    path: "under a client-only node".to_owned(),
                },
            );
            continue;
        }
        if !prev.contains_key(&node.pos) {
            out.insert(
                node.pos,
                ReachNote {
                    status: "NO-PATH".to_owned(),
                    path: String::new(),
                },
            );
            continue;
        }
        let mut path = Vec::new();
        let mut reach = "PLAUSIBLE";
        let mut cursor = Some(node.pos);
        for _ in 0..MAX_PATH_HOPS {
            let Some(pos) = cursor else {
                break;
            };
            let Some(cur_node) = graph.nodes.get(&pos) else {
                break;
            };
            let label = if cur_node.title.is_empty() {
                cur_node.class.as_str()
            } else {
                cur_node.title.as_str()
            };
            if is_needs_target(label) {
                reach = "NEEDS-TARGET";
            }
            path.push(format!("n{pos} {label}"));
            cursor = prev.get(&pos).copied().flatten();
        }
        path.reverse();
        if path.len() > 8 {
            let mut shortened = Vec::with_capacity(8);
            shortened.extend_from_slice(&path[..3]);
            shortened.push("...".to_owned());
            shortened.extend_from_slice(&path[path.len() - 4..]);
            path = shortened;
        }
        out.insert(
            node.pos,
            ReachNote {
                status: reach.to_owned(),
                path: path.join(" > "),
            },
        );
    }
    out
}

/// Joins graph definitions, launch relationships, and begun counts into a `StateCovReport`.
pub(crate) fn analyze_statecov(
    graphs: &BTreeMap<u32, CovGraph>,
    launches: &BTreeMap<u32, Vec<GraphLaunch>>,
    begun: &BTreeMap<(u32, i32), usize>,
) -> StateCovReport {
    let client_nodes_by_graph: BTreeMap<u32, BTreeSet<i32>> = graphs
        .iter()
        .map(|(&id, g)| (id, client_only_nodes(g)))
        .collect();
    let server_run = server_run_graphs(launches, &client_nodes_by_graph);
    let mut notes_by_graph: BTreeMap<u32, BTreeMap<i32, ReachNote>> = BTreeMap::new();
    let mut hero_graphs: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
    for g in graphs.values() {
        let client_graph = launches.contains_key(&g.id) && !server_run.contains(&g.id);
        let cnodes = client_nodes_by_graph
            .get(&g.id)
            .cloned()
            .unwrap_or_default();
        notes_by_graph.insert(g.id, compute_reachability(g, &cnodes, client_graph));
        for hero in &g.heroes {
            hero_graphs.entry(hero.clone()).or_default().insert(g.id);
        }
    }

    let mut rows = Vec::new();
    let mut summaries = BTreeMap::new();
    for (hero, gids) in hero_graphs {
        let mut sum = HeroStateSummary::default();
        for gid in gids {
            let Some(g) = graphs.get(&gid) else {
                continue;
            };
            let Some(notes) = notes_by_graph.get(&gid) else {
                continue;
            };
            let n_heroes = g.heroes.len();
            for node in g.nodes.values() {
                if !node.is_state {
                    continue;
                }
                let Some(note) = notes.get(&node.pos) else {
                    continue;
                };
                let count = begun.get(&(gid, node.pos)).copied().unwrap_or(0);
                let reached = count > 0;
                if n_heroes >= SHARED_GRAPH_HERO_THRESHOLD && note.status != "CLIENT-ONLY" {
                    sum.shared += 1;
                    if reached {
                        sum.shared_reached += 1;
                    }
                } else if n_heroes < SHARED_GRAPH_HERO_THRESHOLD && note.status != "CLIENT-ONLY" {
                    sum.own += 1;
                    if reached {
                        sum.own_reached += 1;
                    }
                    if note.status == "PLAUSIBLE" {
                        sum.own_plausible += 1;
                        if reached {
                            sum.own_plausible_reached += 1;
                        }
                    }
                }
                rows.push(StateCovRow {
                    hero: hero.clone(),
                    graph: gid,
                    graph_heroes: n_heroes,
                    node: node.pos,
                    class: node.class.clone(),
                    title: node.title.clone(),
                    reached,
                    begins: count,
                    reach: note.status.clone(),
                    path: note.path.clone(),
                });
            }
        }
        summaries.insert(hero, sum);
    }
    StateCovReport { rows, summaries }
}

pub(crate) fn format_statecov_csv(report: &StateCovReport) -> String {
    let mut out =
        String::from("hero,graph,graph_heroes,node,class,title,reached,begins,reach,path\n");
    for r in &report.rows {
        let reached = if r.reached { "yes" } else { "no" };
        out.push_str(&format!(
            "{},01B:{:X},{},{},{},{},{},{},{},{}\n",
            csv_escape(&r.hero),
            r.graph,
            r.graph_heroes,
            r.node,
            csv_escape(&r.class),
            csv_escape(&r.title),
            reached,
            r.begins,
            csv_escape(&r.reach),
            csv_escape(&r.path),
        ));
    }
    out
}

fn csv_escape(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

type ParsedGraphTsv = (BTreeMap<u32, CovGraph>, BTreeMap<u32, Vec<GraphLaunch>>);

fn parse_graph_tsv(raw: &str) -> Result<ParsedGraphTsv, String> {
    let mut graphs: BTreeMap<u32, CovGraph> = BTreeMap::new();
    let mut launches: BTreeMap<u32, Vec<GraphLaunch>> = BTreeMap::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split('\t').collect();
        match cols[0] {
            "hero" if cols.len() >= 3 => {
                let gid = parse_graph_id(cols[1], idx + 1)?;
                let g = graphs.entry(gid).or_insert_with(|| CovGraph {
                    id: gid,
                    ..CovGraph::default()
                });
                g.heroes.insert(cols[2].trim().to_owned());
            }
            "entry" if cols.len() >= 3 => {
                let gid = parse_graph_id(cols[1], idx + 1)?;
                let pos = cols[2].trim().parse::<i32>().map_err(|err| {
                    format!("statecov line {}: invalid entry pos: {err}", idx + 1)
                })?;
                let g = graphs.entry(gid).or_insert_with(|| CovGraph {
                    id: gid,
                    ..CovGraph::default()
                });
                g.entries.insert(pos);
            }
            "node" if cols.len() >= 7 => {
                let gid = parse_graph_id(cols[1], idx + 1)?;
                let pos = cols[2]
                    .trim()
                    .parse::<i32>()
                    .map_err(|err| format!("statecov line {}: invalid node pos: {err}", idx + 1))?;
                let is_state = matches!(cols[5].trim(), "1" | "true" | "state");
                let client_only = matches!(cols[6].trim(), "1" | "true" | "client_only");
                let g = graphs.entry(gid).or_insert_with(|| CovGraph {
                    id: gid,
                    ..CovGraph::default()
                });
                g.nodes.insert(
                    pos,
                    CovNode {
                        pos,
                        class: cols[3].trim().to_owned(),
                        title: cols[4].trim().to_owned(),
                        is_state,
                        client_only,
                    },
                );
            }
            "edge" if cols.len() >= 4 => {
                let gid = parse_graph_id(cols[1], idx + 1)?;
                let from = cols[2].trim().parse::<i32>().map_err(|err| {
                    format!("statecov line {}: invalid edge from: {err}", idx + 1)
                })?;
                let to = cols[3]
                    .trim()
                    .parse::<i32>()
                    .map_err(|err| format!("statecov line {}: invalid edge to: {err}", idx + 1))?;
                let g = graphs.entry(gid).or_insert_with(|| CovGraph {
                    id: gid,
                    ..CovGraph::default()
                });
                g.edges.entry(from).or_default().insert(to);
            }
            "launch" if cols.len() >= 3 => {
                let child = parse_graph_id(cols[1], idx + 1)?;
                let parent = if cols[2].trim() == "-" {
                    None
                } else {
                    Some(parse_graph_id(cols[2], idx + 1)?)
                };
                let nodes = cols
                    .get(3)
                    .map(|s| {
                        s.split(',')
                            .filter_map(|p| p.trim().parse::<i32>().ok())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                launches
                    .entry(child)
                    .or_default()
                    .push(GraphLaunch { parent, nodes });
            }
            other => {
                return Err(format!(
                    "statecov line {}: unknown record kind '{other}'",
                    idx + 1
                ));
            }
        }
    }
    Ok((graphs, launches))
}

fn parse_graph_id(raw: &str, line_no: usize) -> Result<u32, String> {
    let trimmed = raw
        .trim()
        .strip_prefix("01B:")
        .or_else(|| raw.trim().strip_prefix("0x"))
        .or_else(|| raw.trim().strip_prefix("0X"))
        .unwrap_or_else(|| raw.trim());
    u32::from_str_radix(trimmed, 16)
        .map_err(|err| format!("statecov line {line_no}: invalid hex graph id '{raw}': {err}"))
}

fn parse_begun_tsv(raw: &str) -> BTreeMap<(u32, i32), usize> {
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 4 {
            continue;
        }
        let Ok(gid) = parse_graph_id(cols[0], 0) else {
            continue;
        };
        let Ok(pos) = cols[1].trim().parse::<i32>() else {
            continue;
        };
        let Ok(count) = cols[3].trim().parse::<usize>() else {
            continue;
        };
        *out.entry((gid, pos)).or_insert(0) += count;
    }
    out
}

/// Extracts `(graph, node) -> 1` observations from an EURYDICE `script_coverage.rs` JSON capture
/// without pulling in `serde_json`.
pub(crate) fn parse_capture_observations(raw: &str) -> BTreeMap<(u32, i32), usize> {
    let mut out = BTreeMap::new();
    let Some(obs_idx) = raw.find("\"observations\"") else {
        return out;
    };
    let tail = &raw[obs_idx..];
    let Some(arr_start) = tail.find('[') else {
        return out;
    };
    let Some(arr_end) = tail[arr_start..].find(']') else {
        return out;
    };
    let arr_slice = &tail[arr_start + 1..arr_start + arr_end];
    for chunk in arr_slice.split('}') {
        let Some(g) = extract_json_u64(chunk, "\"graph\"") else {
            continue;
        };
        let Some(n) = extract_json_i32(chunk, "\"node\"") else {
            continue;
        };
        *out.entry((g as u32, n)).or_insert(0) += 1;
    }
    out
}

fn extract_json_u64(chunk: &str, key: &str) -> Option<u64> {
    let idx = chunk.find(key)?;
    let rest = chunk[idx + key.len()..].trim_start();
    let after_colon = rest.strip_prefix(':')?.trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse::<u64>().ok()
}

fn extract_json_i32(chunk: &str, key: &str) -> Option<i32> {
    let idx = chunk.find(key)?;
    let rest = chunk[idx + key.len()..].trim_start();
    let after_colon = rest.strip_prefix(':')?.trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse::<i32>().ok()
}

fn run_statecov(args: &[String]) -> Result<(), String> {
    if args.len() < 2 {
        return Err(
            "usage: cargo xtask cov statecov <graphs.tsv> <begun.tsv|capture.json> [out.csv]"
                .to_owned(),
        );
    }
    let graphs_raw = fs::read_to_string(&args[0])
        .map_err(|err| format!("statecov: failed to read '{}': {err}", args[0]))?;
    let begun_raw = fs::read_to_string(&args[1])
        .map_err(|err| format!("statecov: failed to read '{}': {err}", args[1]))?;
    let (graphs, launches) = parse_graph_tsv(&graphs_raw)?;
    let begun = if begun_raw.trim_start().starts_with('{') {
        parse_capture_observations(&begun_raw)
    } else {
        parse_begun_tsv(&begun_raw)
    };
    let report = analyze_statecov(&graphs, &launches, &begun);
    let csv = format_statecov_csv(&report);
    if let Some(out_path) = args.get(2) {
        fs::write(out_path, csv)
            .map_err(|err| format!("statecov: failed to write '{out_path}': {err}"))?;
    } else {
        print!("{csv}");
    }
    println!(
        "hero\town_states\town_reached\tplausible\tplausible_reached\tpct_plausible\tshared_reached"
    );
    for (hero, s) in &report.summaries {
        let pct = if s.own_plausible == 0 {
            "-".to_owned()
        } else {
            format!(
                "{:.1}%",
                100.0 * (s.own_plausible_reached as f64) / (s.own_plausible as f64)
            )
        };
        println!(
            "{hero}\t{}\t{}\t{}\t{}\t{pct}\t{}/{}",
            s.own,
            s.own_reached,
            s.own_plausible,
            s.own_plausible_reached,
            s.shared_reached,
            s.shared
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// wscov
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct WsCatalogue {
    pub(crate) events: BTreeSet<String>,
    pub(crate) actions: BTreeSet<String>,
    pub(crate) values: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WsFileReport {
    pub(crate) file: String,
    pub(crate) parsed: bool,
    pub(crate) parse_error: Option<String>,
    pub(crate) bound_rules: usize,
    pub(crate) total_rules: usize,
    pub(crate) missing: BTreeSet<String>,
    pub(crate) not_bound: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct WsAggregateReport {
    pub(crate) scripts: usize,
    pub(crate) parsed: usize,
    pub(crate) full: usize,
    pub(crate) bound_rules: usize,
    pub(crate) total_rules: usize,
    pub(crate) files: Vec<WsFileReport>,
    pub(crate) missing_weighted: BTreeMap<String, usize>,
}

/// Evaluates a single Workshop text export against `catalogue` (or structural syntax when
/// `catalogue` is empty) to produce per-file bind and missing-construct diagnostics.
pub(crate) fn analyze_ws_script(name: &str, source: &str, catalogue: &WsCatalogue) -> WsFileReport {
    let mut brace_depth: i32 = 0;
    let mut paren_depth: i32 = 0;
    for ch in source.chars() {
        match ch {
            '{' => brace_depth += 1,
            '}' => {
                brace_depth -= 1;
                if brace_depth < 0 {
                    return WsFileReport {
                        file: name.to_owned(),
                        parsed: false,
                        parse_error: Some("unexpected closing brace '}'".to_owned()),
                        bound_rules: 0,
                        total_rules: 0,
                        missing: BTreeSet::from(["parse: unexpected closing brace '}'".to_owned()]),
                        not_bound: Vec::new(),
                    };
                }
            }
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth < 0 {
                    return WsFileReport {
                        file: name.to_owned(),
                        parsed: false,
                        parse_error: Some("unexpected closing paren ')'".to_owned()),
                        bound_rules: 0,
                        total_rules: 0,
                        missing: BTreeSet::from(["parse: unexpected closing paren ')'".to_owned()]),
                        not_bound: Vec::new(),
                    };
                }
            }
            _ => {}
        }
    }
    if brace_depth != 0 || paren_depth != 0 {
        let msg = format!("unbalanced delimiters (braces={brace_depth}, parens={paren_depth})");
        return WsFileReport {
            file: name.to_owned(),
            parsed: false,
            parse_error: Some(msg.clone()),
            bound_rules: 0,
            total_rules: 0,
            missing: BTreeSet::from([format!("parse: {msg}")]),
            not_bound: Vec::new(),
        };
    }

    let check_cat = !catalogue.events.is_empty()
        || !catalogue.actions.is_empty()
        || !catalogue.values.is_empty();
    let mut report = WsFileReport {
        file: name.to_owned(),
        parsed: true,
        parse_error: None,
        bound_rules: 0,
        total_rules: 0,
        missing: BTreeSet::new(),
        not_bound: Vec::new(),
    };

    let mut cur_rule: Option<String> = None;
    let mut cur_rule_missing: Vec<String> = Vec::new();
    let mut cur_section = "";
    let mut cur_disabled = false;
    let mut rule_depth: i32 = 0;
    let mut depth: i32 = 0;

    let flush_rule = |rep: &mut WsFileReport,
                      rule: Option<String>,
                      disabled: bool,
                      missing: &mut Vec<String>| {
        if let Some(title) = rule {
            if !disabled {
                rep.total_rules += 1;
                if missing.is_empty() {
                    rep.bound_rules += 1;
                } else {
                    let reason = missing.join("; ");
                    rep.not_bound.push((title, reason));
                }
            }
        }
        missing.clear();
    };

    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("disabled ") && (lower.contains("rule(") || lower.contains("rule (")) {
            flush_rule(
                &mut report,
                cur_rule.take(),
                cur_disabled,
                &mut cur_rule_missing,
            );
            cur_rule = Some(extract_rule_title(line));
            cur_disabled = true;
            cur_section = "";
            rule_depth = depth;
        } else if lower.starts_with("rule(") || lower.starts_with("rule (") {
            flush_rule(
                &mut report,
                cur_rule.take(),
                cur_disabled,
                &mut cur_rule_missing,
            );
            cur_rule = Some(extract_rule_title(line));
            cur_disabled = false;
            cur_section = "";
            rule_depth = depth;
        } else if lower.starts_with("event") && cur_rule.is_some() && depth == rule_depth + 1 {
            cur_section = "event";
        } else if lower.starts_with("conditions") && cur_rule.is_some() && depth == rule_depth + 1 {
            cur_section = "conditions";
        } else if lower.starts_with("actions") && cur_rule.is_some() && depth == rule_depth + 1 {
            cur_section = "actions";
        } else if check_cat && cur_rule.is_some() && !cur_disabled && line != "{" && line != "}" {
            let head = line.trim_end_matches(';').trim();
            let ident = extract_call_name(head);
            if !ident.is_empty() {
                match cur_section {
                    "event" if !catalogue.events.is_empty() => {
                        let key = ident.to_ascii_lowercase();
                        if !catalogue.events.contains(&key) {
                            let miss = format!("event: {ident}");
                            report.missing.insert(miss.clone());
                            cur_rule_missing.push(miss);
                        }
                    }
                    "actions" if !catalogue.actions.is_empty() => {
                        let key = ident.to_ascii_lowercase();
                        if !catalogue.actions.contains(&key) {
                            let miss = format!("action: {ident}");
                            report.missing.insert(miss.clone());
                            cur_rule_missing.push(miss);
                        }
                    }
                    _ => {}
                }
            }
        }
        for ch in line.chars() {
            if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if cur_rule.is_some() && depth <= rule_depth {
                    flush_rule(
                        &mut report,
                        cur_rule.take(),
                        cur_disabled,
                        &mut cur_rule_missing,
                    );
                    cur_section = "";
                }
            }
        }
    }
    flush_rule(
        &mut report,
        cur_rule.take(),
        cur_disabled,
        &mut cur_rule_missing,
    );
    report
}

fn extract_rule_title(line: &str) -> String {
    let Some(start) = line.find('"') else {
        return line.to_owned();
    };
    let rest = &line[start + 1..];
    let Some(end) = rest.find('"') else {
        return rest.to_owned();
    };
    rest[..end].to_owned()
}

fn extract_call_name(stmt: &str) -> &str {
    let trimmed = stmt.trim().trim_start_matches("disabled").trim();
    let end = trimmed.find(['(', ';', '=']).unwrap_or(trimmed.len());
    trimmed[..end].trim()
}

/// Aggregates per-file Workshop reports and weights missing constructs by script count.
pub(crate) fn aggregate_wscov(reports: Vec<WsFileReport>) -> WsAggregateReport {
    let mut agg = WsAggregateReport::default();
    for rep in reports {
        agg.scripts += 1;
        if rep.parsed {
            agg.parsed += 1;
            agg.bound_rules += rep.bound_rules;
            agg.total_rules += rep.total_rules;
            if rep.not_bound.is_empty() {
                agg.full += 1;
            }
        }
        for miss in &rep.missing {
            *agg.missing_weighted.entry(miss.clone()).or_insert(0) += 1;
        }
        agg.files.push(rep);
    }
    agg
}

pub(crate) fn format_wscov_report(
    agg: &WsAggregateReport,
    show_files: bool,
    top: usize,
    why: &str,
) -> String {
    let mut out = String::new();
    for rep in &agg.files {
        if !why.is_empty() {
            for (rule, reason) in &rep.not_bound {
                if reason.contains(why) {
                    out.push_str(&format!("{} \"{rule}\" {reason}\n", rep.file));
                }
            }
        }
        if show_files {
            if let Some(err) = &rep.parse_error {
                out.push_str(&format!("{:<12} PARSE {err}\n", rep.file));
            } else {
                out.push_str(&format!(
                    "{:<12} rules {}/{}\n",
                    rep.file, rep.bound_rules, rep.total_rules
                ));
            }
        }
    }
    let denom = agg.total_rules.max(1) as f64;
    let pct = 100.0 * (agg.bound_rules as f64) / denom;
    out.push_str(&format!(
        "scripts {}, parsed {}, bind+compile fully {}; rules bound {}/{} ({pct:.1}%)\n",
        agg.scripts, agg.parsed, agg.full, agg.bound_rules, agg.total_rules
    ));
    let mut list: Vec<(&String, &usize)> = agg.missing_weighted.iter().collect();
    list.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    for (idx, (k, n)) in list.iter().enumerate() {
        if idx >= top {
            out.push_str(&format!("... {} more\n", list.len() - idx));
            break;
        }
        out.push_str(&format!("{n:4}  {k}\n"));
    }
    out
}

fn parse_ws_catalogue(raw: &str) -> WsCatalogue {
    let mut cat = WsCatalogue::default();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split('\t');
        let Some(kind) = parts.next() else {
            continue;
        };
        let Some(name) = parts.next() else {
            continue;
        };
        let key = name.trim().to_ascii_lowercase();
        match kind.trim() {
            "event" => {
                cat.events.insert(key);
            }
            "action" => {
                cat.actions.insert(key);
            }
            "value" => {
                cat.values.insert(key);
            }
            _ => {}
        }
    }
    cat
}

fn run_wscov(args: &[String]) -> Result<(), String> {
    let mut show_files = false;
    let mut top: usize = 60;
    let mut why = String::new();
    let mut cat_path: Option<PathBuf> = None;
    let mut targets: Vec<PathBuf> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--files" | "-files" => show_files = true,
            "--top" | "-top" => {
                let next = args
                    .get(i + 1)
                    .ok_or_else(|| "wscov: missing number after --top".to_owned())?;
                top = next
                    .parse::<usize>()
                    .map_err(|err| format!("wscov: invalid --top value '{next}': {err}"))?;
                i += 1;
            }
            "--why" | "-why" => {
                let next = args
                    .get(i + 1)
                    .ok_or_else(|| "wscov: missing text after --why".to_owned())?;
                why = next.clone();
                i += 1;
            }
            "--catalogue" | "-catalogue" => {
                let next = args
                    .get(i + 1)
                    .ok_or_else(|| "wscov: missing path after --catalogue".to_owned())?;
                cat_path = Some(PathBuf::from(next));
                i += 1;
            }
            other => targets.push(PathBuf::from(other)),
        }
        i += 1;
    }
    if targets.is_empty() {
        return Err(
            "usage: cargo xtask cov wscov [--files] [--top N] [--why TEXT] [--catalogue PATH] <dir|files...>"
                .to_owned(),
        );
    }
    let catalogue = match cat_path {
        Some(p) => {
            let raw = fs::read_to_string(&p).map_err(|err| {
                format!("wscov: failed to read catalogue '{}': {err}", p.display())
            })?;
            parse_ws_catalogue(&raw)
        }
        None => WsCatalogue::default(),
    };
    let mut files = Vec::new();
    for target in &targets {
        if target.is_dir() {
            let entries = fs::read_dir(target).map_err(|err| {
                format!("wscov: failed to read dir '{}': {err}", target.display())
            })?;
            let mut dir_files = Vec::new();
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "txt") {
                    dir_files.push(path);
                }
            }
            dir_files.sort();
            files.extend(dir_files);
        } else {
            files.push(target.clone());
        }
    }
    let mut reports = Vec::with_capacity(files.len());
    for file in files {
        let raw = fs::read_to_string(&file)
            .map_err(|err| format!("wscov: failed to read '{}': {err}", file.display()))?;
        let base = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_else(|| file.to_str().unwrap_or("unknown"));
        reports.push(analyze_ws_script(base, &raw, &catalogue));
    }
    let agg = aggregate_wscov(reports);
    print!("{}", format_wscov_report(&agg, show_files, top, &why));
    Ok(())
}

#[cfg(test)]
#[path = "cov_tests.rs"]
mod tests;
