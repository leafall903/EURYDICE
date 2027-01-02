//! Per-hero and per-graph prediction floor validation and anti-ratchet checks.
//!
//! Provenance:
//! - Floor concept adapted from OpenWatch (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`):
//!   `docs/PROOF.md` (`P7`: 86.0% offline prediction floor pinned per hero and graph).
//! - Uses a minimal strict JSON parser so `xtask` adds zero new `Cargo.lock` edges.

use std::collections::BTreeMap;

/// A single pinned prediction accuracy floor for one hero, one graph, or overall.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorSpec {
    pub min_ratio: f64,
    pub min_total: Option<u64>,
}

/// Pinned per-hero and per-graph prediction floor manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct FloorManifest {
    pub overall: Option<FloorSpec>,
    pub heroes: BTreeMap<String, FloorSpec>,
    pub graphs: BTreeMap<String, FloorSpec>,
}

/// Observed prediction outcome for one hero, one graph, or overall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionOutcome {
    pub reproduced: u64,
    pub total: u64,
}

impl PredictionOutcome {
    /// Returns reproduced / total, or 0.0 when total is zero.
    pub fn ratio(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.reproduced as f64 / self.total as f64
        }
    }
}

/// Observed offline prediction report keyed by opaque hero/graph identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredictionReport {
    pub overall: Option<PredictionOutcome>,
    pub heroes: BTreeMap<String, PredictionOutcome>,
    pub graphs: BTreeMap<String, PredictionOutcome>,
}

/// One floor or ratchet violation found during validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FloorViolation {
    pub scope: String,
    pub id: String,
    pub message: String,
}

/// Validates every pinned hero, graph, and optional overall floor against `actual`.
/// Fails if any single pinned hero or graph drops below its `min_ratio` or is missing.
pub fn validate_prediction_floors(
    pinned: &FloorManifest,
    actual: &PredictionReport,
) -> Vec<FloorViolation> {
    let mut violations = Vec::new();
    if let Some(floor) = &pinned.overall {
        let outcome = actual
            .overall
            .clone()
            .unwrap_or_else(|| aggregate_overall(&actual.heroes));
        check_outcome(&mut violations, "overall", "total", floor, &outcome);
    }
    for (hero, floor) in &pinned.heroes {
        match actual.heroes.get(hero) {
            Some(outcome) => check_outcome(&mut violations, "hero", hero, floor, outcome),
            None => violations.push(FloorViolation {
                scope: "hero".to_owned(),
                id: hero.clone(),
                message: "missing from actual prediction report".to_owned(),
            }),
        }
    }
    for (graph, floor) in &pinned.graphs {
        match actual.graphs.get(graph) {
            Some(outcome) => check_outcome(&mut violations, "graph", graph, floor, outcome),
            None => violations.push(FloorViolation {
                scope: "graph".to_owned(),
                id: graph.clone(),
                message: "missing from actual prediction report".to_owned(),
            }),
        }
    }
    violations
}

/// Ensures a candidate floor manifest never auto-ratchets downward or removes any pinned entry.
pub fn check_no_downward_ratchet(
    pinned: &FloorManifest,
    candidate: &FloorManifest,
) -> Vec<FloorViolation> {
    let mut violations = Vec::new();
    if let Some(old_overall) = &pinned.overall {
        match &candidate.overall {
            Some(new_overall) => {
                check_ratchet_pair(
                    &mut violations,
                    "overall",
                    "total",
                    old_overall,
                    new_overall,
                );
            }
            None => violations.push(FloorViolation {
                scope: "overall".to_owned(),
                id: "total".to_owned(),
                message: "pinned overall floor was removed".to_owned(),
            }),
        }
    }
    check_ratchet_map(&mut violations, "hero", &pinned.heroes, &candidate.heroes);
    check_ratchet_map(&mut violations, "graph", &pinned.graphs, &candidate.graphs);
    violations
}

fn aggregate_overall(heroes: &BTreeMap<String, PredictionOutcome>) -> PredictionOutcome {
    let mut reproduced = 0u64;
    let mut total = 0u64;
    for outcome in heroes.values() {
        reproduced += outcome.reproduced;
        total += outcome.total;
    }
    PredictionOutcome { reproduced, total }
}

fn check_outcome(
    out: &mut Vec<FloorViolation>,
    scope: &str,
    id: &str,
    floor: &FloorSpec,
    outcome: &PredictionOutcome,
) {
    if let Some(min_total) = floor.min_total {
        if outcome.total < min_total {
            out.push(FloorViolation {
                scope: scope.to_owned(),
                id: id.to_owned(),
                message: format!(
                    "sample count {} dropped below pinned min_total {}",
                    outcome.total, min_total
                ),
            });
        }
    }
    let ratio = outcome.ratio();
    if outcome.total == 0 || ratio + f64::EPSILON < floor.min_ratio {
        out.push(FloorViolation {
            scope: scope.to_owned(),
            id: id.to_owned(),
            message: format!(
                "{}/{} ({:.2}%) dropped below pinned floor {:.2}%",
                outcome.reproduced,
                outcome.total,
                ratio * 100.0,
                floor.min_ratio * 100.0
            ),
        });
    }
}

fn check_ratchet_map(
    out: &mut Vec<FloorViolation>,
    scope: &str,
    pinned: &BTreeMap<String, FloorSpec>,
    candidate: &BTreeMap<String, FloorSpec>,
) {
    for (id, old) in pinned {
        match candidate.get(id) {
            Some(new) => check_ratchet_pair(out, scope, id, old, new),
            None => out.push(FloorViolation {
                scope: scope.to_owned(),
                id: id.clone(),
                message: "pinned floor entry was removed".to_owned(),
            }),
        }
    }
}

fn check_ratchet_pair(
    out: &mut Vec<FloorViolation>,
    scope: &str,
    id: &str,
    old: &FloorSpec,
    new: &FloorSpec,
) {
    if new.min_ratio + f64::EPSILON < old.min_ratio {
        out.push(FloorViolation {
            scope: scope.to_owned(),
            id: id.to_owned(),
            message: format!(
                "min_ratio ratcheted downward from {:.2}% to {:.2}%",
                old.min_ratio * 100.0,
                new.min_ratio * 100.0
            ),
        });
    }
    if let (Some(old_t), Some(new_t)) = (old.min_total, new.min_total) {
        if new_t < old_t {
            out.push(FloorViolation {
                scope: scope.to_owned(),
                id: id.to_owned(),
                message: format!("min_total ratcheted downward from {old_t} to {new_t}"),
            });
        }
    } else if old.min_total.is_some() && new.min_total.is_none() {
        out.push(FloorViolation {
            scope: scope.to_owned(),
            id: id.to_owned(),
            message: "pinned min_total constraint was removed".to_owned(),
        });
    }
}

// --- Minimal strict JSON parser (keeps xtask free of extra Cargo.lock edges) ---

enum JsonVal {
    Num(f64),
    Obj(BTreeMap<String, JsonVal>),
    Other,
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn parse(mut self) -> Result<JsonVal, String> {
        let val = self.parse_val()?;
        self.skip_ws();
        if self.pos != self.bytes.len() {
            return Err(format!("trailing JSON bytes at offset {}", self.pos));
        }
        Ok(val)
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn parse_val(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("unexpected end of JSON".to_owned());
        };
        match b {
            b'{' => self.parse_obj(),
            b'[' => self.skip_arr().map(|()| JsonVal::Other),
            b'"' => self.parse_str().map(|_| JsonVal::Other),
            b't' => self.expect_lit(b"true"),
            b'f' => self.expect_lit(b"false"),
            b'n' => self.expect_lit(b"null"),
            b'-' | b'0'..=b'9' => self.parse_num(),
            other => Err(format!(
                "unexpected JSON byte '{}' at offset {}",
                other as char, self.pos
            )),
        }
    }

    fn expect_lit(&mut self, lit: &[u8]) -> Result<JsonVal, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(JsonVal::Other)
        } else {
            Err(format!("invalid JSON literal at offset {}", self.pos))
        }
    }

    fn parse_obj(&mut self) -> Result<JsonVal, String> {
        self.pos += 1;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_str()?;
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(format!("expected ':' at offset {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_val()?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(map));
                }
                _ => return Err(format!("expected ',' or '}}' at offset {}", self.pos)),
            }
        }
    }

    fn skip_arr(&mut self) -> Result<(), String> {
        self.pos += 1;
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            let _val = self.parse_val()?;
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(format!("expected ',' or ']' at offset {}", self.pos)),
            }
        }
    }

    fn parse_str(&mut self) -> Result<String, String> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err(format!("expected '\"' at offset {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                let Some(&esc) = self.bytes.get(self.pos) else {
                    return Err("unterminated escape sequence".to_owned());
                };
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let end = self.pos + 4;
                        let hex = self
                            .bytes
                            .get(self.pos..end)
                            .ok_or_else(|| "truncated \\u escape".to_owned())?;
                        let hex_str = std::str::from_utf8(hex)
                            .map_err(|_| "invalid \\u escape".to_owned())?;
                        let code = u32::from_str_radix(hex_str, 16)
                            .map_err(|_| "invalid \\u hex digits".to_owned())?;
                        let ch = char::from_u32(code)
                            .ok_or_else(|| "invalid unicode scalar".to_owned())?;
                        out.push(ch);
                        self.pos = end;
                    }
                    other => return Err(format!("invalid escape '\\{}'", other as char)),
                }
            } else {
                let start = self.pos - 1;
                let rest = std::str::from_utf8(&self.bytes[start..])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                let Some(ch) = rest.chars().next() else {
                    return Err("unexpected end of JSON string".to_owned());
                };
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        Err("unterminated JSON string".to_owned())
    }

    fn parse_num(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid number encoding".to_owned())?;
        let num: f64 = s
            .parse()
            .map_err(|_| format!("invalid JSON number '{s}' at offset {start}"))?;
        if !num.is_finite() {
            return Err(format!("non-finite JSON number '{s}'"));
        }
        Ok(JsonVal::Num(num))
    }
}

/// Parses a pinned prediction floor manifest JSON document.
pub fn parse_floor_manifest(src: &str) -> Result<FloorManifest, String> {
    let JsonVal::Obj(root) = JsonParser::new(src).parse()? else {
        return Err("floor manifest root must be a JSON object".to_owned());
    };
    let overall = match root.get("overall") {
        Some(v) => Some(parse_floor_spec(v, "overall")?),
        None => None,
    };
    let heroes = parse_floor_map(root.get("heroes"), "heroes")?;
    let graphs = parse_floor_map(root.get("graphs"), "graphs")?;
    if overall.is_none() && heroes.is_empty() && graphs.is_empty() {
        return Err(
            "floor manifest must define at least one of 'overall', 'heroes', or 'graphs'"
                .to_owned(),
        );
    }
    Ok(FloorManifest {
        overall,
        heroes,
        graphs,
    })
}

fn parse_floor_map(
    val: Option<&JsonVal>,
    section: &str,
) -> Result<BTreeMap<String, FloorSpec>, String> {
    let Some(val) = val else {
        return Ok(BTreeMap::new());
    };
    let JsonVal::Obj(obj) = val else {
        return Err(format!("'{section}' must be a JSON object"));
    };
    let mut out = BTreeMap::new();
    for (id, entry) in obj {
        out.insert(
            id.clone(),
            parse_floor_spec(entry, &format!("{section}.{id}"))?,
        );
    }
    Ok(out)
}

fn parse_floor_spec(val: &JsonVal, label: &str) -> Result<FloorSpec, String> {
    match val {
        JsonVal::Num(ratio) => Ok(FloorSpec {
            min_ratio: validate_ratio(*ratio, label)?,
            min_total: None,
        }),
        JsonVal::Obj(obj) => {
            let ratio_val = obj
                .get("min_ratio")
                .ok_or_else(|| format!("'{label}' missing 'min_ratio'"))?;
            let JsonVal::Num(ratio) = ratio_val else {
                return Err(format!("'{label}.min_ratio' must be a number"));
            };
            let min_total = match obj.get("min_total") {
                Some(JsonVal::Num(n)) => Some(as_u64(*n, &format!("{label}.min_total"))?),
                Some(_) => {
                    return Err(format!(
                        "'{label}.min_total' must be a non-negative integer"
                    ));
                }
                None => None,
            };
            Ok(FloorSpec {
                min_ratio: validate_ratio(*ratio, label)?,
                min_total,
            })
        }
        JsonVal::Other => Err(format!(
            "'{label}' must be a number or an object with 'min_ratio'"
        )),
    }
}

/// Parses an actual prediction report JSON document.
pub fn parse_prediction_report(src: &str) -> Result<PredictionReport, String> {
    let JsonVal::Obj(root) = JsonParser::new(src).parse()? else {
        return Err("prediction report root must be a JSON object".to_owned());
    };
    let overall = match root.get("overall") {
        Some(v) => Some(parse_outcome(v, "overall")?),
        None => None,
    };
    let heroes = parse_outcome_map(root.get("heroes"), "heroes")?;
    let graphs = parse_outcome_map(root.get("graphs"), "graphs")?;
    Ok(PredictionReport {
        overall,
        heroes,
        graphs,
    })
}

fn parse_outcome_map(
    val: Option<&JsonVal>,
    section: &str,
) -> Result<BTreeMap<String, PredictionOutcome>, String> {
    let Some(val) = val else {
        return Ok(BTreeMap::new());
    };
    let JsonVal::Obj(obj) = val else {
        return Err(format!("'{section}' must be a JSON object"));
    };
    let mut out = BTreeMap::new();
    for (id, entry) in obj {
        out.insert(
            id.clone(),
            parse_outcome(entry, &format!("{section}.{id}"))?,
        );
    }
    Ok(out)
}

fn parse_outcome(val: &JsonVal, label: &str) -> Result<PredictionOutcome, String> {
    let JsonVal::Obj(obj) = val else {
        return Err(format!(
            "'{label}' must be an object with 'reproduced' and 'total'"
        ));
    };
    let Some(JsonVal::Num(rep)) = obj.get("reproduced") else {
        return Err(format!(
            "'{label}.reproduced' must be a non-negative integer"
        ));
    };
    let Some(JsonVal::Num(tot)) = obj.get("total") else {
        return Err(format!("'{label}.total' must be a non-negative integer"));
    };
    let reproduced = as_u64(*rep, &format!("{label}.reproduced"))?;
    let total = as_u64(*tot, &format!("{label}.total"))?;
    if reproduced > total {
        return Err(format!(
            "'{label}' has reproduced ({reproduced}) > total ({total})"
        ));
    }
    Ok(PredictionOutcome { reproduced, total })
}

fn validate_ratio(ratio: f64, label: &str) -> Result<f64, String> {
    if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
        return Err(format!(
            "'{label}.min_ratio' must be finite and within [0.0, 1.0], got {ratio}"
        ));
    }
    Ok(ratio)
}

fn as_u64(n: f64, label: &str) -> Result<u64, String> {
    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > u64::MAX as f64 {
        return Err(format!("'{label}' must be a non-negative integer, got {n}"));
    }
    Ok(n as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_validator_passes_when_all_heroes_and_graphs_meet_thresholds() {
        let pinned = parse_floor_manifest(
            r#"{
                "overall": { "min_ratio": 0.86, "min_total": 100 },
                "heroes": {
                    "hero_a": { "min_ratio": 0.90, "min_total": 50 },
                    "hero_b": 0.80
                },
                "graphs": {
                    "0x100": { "min_ratio": 0.85, "min_total": 20 }
                }
            }"#,
        )
        .expect("valid manifest");
        let actual = parse_prediction_report(
            r#"{
                "heroes": {
                    "hero_a": { "reproduced": 45, "total": 50 },
                    "hero_b": { "reproduced": 42, "total": 50 }
                },
                "graphs": {
                    "0x100": { "reproduced": 17, "total": 20 }
                }
            }"#,
        )
        .expect("valid report");

        let violations = validate_prediction_floors(&pinned, &actual);
        assert!(
            violations.is_empty(),
            "unexpected violations: {violations:?}"
        );
    }

    #[test]
    fn floor_validator_fails_when_single_hero_or_graph_drops_below_floor() {
        let pinned = parse_floor_manifest(
            r#"{
                "overall": 0.80,
                "heroes": {
                    "hero_a": 0.95,
                    "hero_b": 0.80
                },
                "graphs": {
                    "0x100": 0.90,
                    "0x200": 0.75
                }
            }"#,
        )
        .expect("valid manifest");
        // Overall is 89/100 (89% >= 80%), yet hero_b (78%) and graph 0x100 (85%) regress.
        let actual = parse_prediction_report(
            r#"{
                "heroes": {
                    "hero_a": { "reproduced": 50, "total": 50 },
                    "hero_b": { "reproduced": 39, "total": 50 }
                },
                "graphs": {
                    "0x100": { "reproduced": 17, "total": 20 },
                    "0x200": { "reproduced": 18, "total": 20 }
                }
            }"#,
        )
        .expect("valid report");

        let violations = validate_prediction_floors(&pinned, &actual);
        assert_eq!(violations.len(), 2);
        assert!(
            violations
                .iter()
                .any(|v| v.scope == "hero" && v.id == "hero_b")
        );
        assert!(
            violations
                .iter()
                .any(|v| v.scope == "graph" && v.id == "0x100")
        );
    }

    #[test]
    fn floor_validator_rejects_missing_entries_and_downward_ratchet() {
        let pinned = parse_floor_manifest(
            r#"{
                "overall": { "min_ratio": 0.86, "min_total": 100 },
                "heroes": { "hero_a": { "min_ratio": 0.90, "min_total": 50 } },
                "graphs": { "0x100": 0.85 }
            }"#,
        )
        .expect("valid pinned");

        // Downward ratchet candidate lowers hero_a, removes graph 0x100, and lowers overall min_total.
        let lowered = parse_floor_manifest(
            r#"{
                "overall": { "min_ratio": 0.86, "min_total": 80 },
                "heroes": { "hero_a": { "min_ratio": 0.88, "min_total": 50 } },
                "graphs": {}
            }"#,
        )
        .expect("valid candidate");

        let ratchet_violations = check_no_downward_ratchet(&pinned, &lowered);
        assert_eq!(ratchet_violations.len(), 3);
        assert!(ratchet_violations.iter().any(|v| v.scope == "overall"));
        assert!(
            ratchet_violations
                .iter()
                .any(|v| v.scope == "hero" && v.id == "hero_a")
        );
        assert!(
            ratchet_violations
                .iter()
                .any(|v| v.scope == "graph" && v.id == "0x100")
        );

        // Upward ratchet is allowed.
        let raised = parse_floor_manifest(
            r#"{
                "overall": { "min_ratio": 0.88, "min_total": 120 },
                "heroes": { "hero_a": { "min_ratio": 0.92, "min_total": 50 } },
                "graphs": { "0x100": 0.85, "0x200": 0.90 }
            }"#,
        )
        .expect("valid raised");
        assert!(check_no_downward_ratchet(&pinned, &raised).is_empty());

        // Invalid JSON bounds are rejected.
        assert!(parse_floor_manifest(r#"{ "heroes": { "h": 1.25 } }"#).is_err());
        assert!(
            parse_prediction_report(r#"{ "heroes": { "h": { "reproduced": 6, "total": 5 } } }"#)
                .is_err()
        );
    }
}
