//! Cast filter assets (`STURayCastType`) and ray-cast receiver answers
//! (`STURayCastReceiver`).
//!
//! Provenance: ported from OpenWatch `internal/game/rayfilter/rayfilter.go`
//! and `internal/game/rayfilter/receivers.go` (after commit `c6a7e5c6`).
//!
//! Map-geometry sweeps test the thin ray only; projectile radius stages keep
//! a hit only when an entity accepts. Per-volley sweep categories combine the
//! asset's folded `m_category` with its `m_excludeMask` hull layers via
//! `hull_categories(category) & layer_categories(layers)`.

use std::collections::BTreeMap;

use serde::Deserialize;

/// Entry result (`STURayCastGameplayFilterResult`): entity counts for the cast.
pub const COUNTS: i32 = 0;
/// Entry result (`STURayCastGameplayFilterResult`): cast ignores the entity.
pub const IGNORES: i32 = 1;
/// Entry result (`STURayCastGameplayFilterResult`): continue to next entry/receiver.
pub const NEXT: i32 = 2;

/// Shape bit: test a met entity's animated hit volumes before physics proxies.
pub const SHAPES_HIT_VOLUMES: u64 = 1;
/// Shape bit: skip entity scene-flag bit 48 check during shape walk.
pub const SHAPES_ANY_SCENE: u64 = 2;

/// Folded class default for an omitted `STUDominoFlags` struct.
pub const DEFAULT_FLAGS: u16 = 0x1FDF;

/// Bits carried by detailed-hull triangles beside or with `SHOTS_MASK` (`0x40`).
pub const SHOTS_HULL_BITS: u16 = 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | 0x1000;

/// Detailed hull layer bit in a filter's `m_excludeMask` (`layers`) word.
pub const LAYER_SHOTS: u64 = 0x04;
/// Team proxy hull layer bit in a filter's `m_excludeMask` (`layers`) word.
pub const LAYER_PROXIES: u64 = 0x01;

/// Team proxy triangle category bits kept in the collision cache (`0x08 | 0x10`).
pub const TEAM_PROXY_MASK: u16 = 0x18;
/// Detailed shot triangle category bit kept in the collision cache.
pub const SHOTS_MASK: u16 = 0x40;
/// Union of detailed shot and team proxy cache category bits (`0x58`).
pub const ALL_HULL_MASK: u16 = TEAM_PROXY_MASK | SHOTS_MASK;

/// Receiver result returned to a hostile caster when an entity has no receiver.
pub const NO_RECEIVER_HOSTILE: i32 = 13;

/// One entity rule inside a filter asset's `m_gameplayFilters`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize)]
pub struct Entry {
    #[serde(default)]
    pub a: u64,
    #[serde(default)]
    pub b: u64,
    #[serde(default)]
    pub m10: u64,
    #[serde(default)]
    pub m18: u64,
    #[serde(default)]
    pub held: i32,
    #[serde(default, rename = "else")]
    pub otherwise: i32,
}

/// One `STURayCastType` cast filter asset.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Filter {
    /// `m_excludeMask`: hull layer mask word copied into the cast query.
    pub layers: u64,
    /// `m_category` folded into a `u16`; `None` when omitted by the asset.
    pub category: Option<u16>,
    /// `m_collideWith` folded into a `u16`; `None` when omitted by the asset.
    pub include: Option<u16>,
    /// `m_includeMask`: scene-flag word for entities offered by the broad phase.
    pub entities: u64,
    /// `m_gameplayFilters`: ordered entity filter rules.
    pub entries: Vec<Entry>,
    /// `m_tankMask`: shape selection bits for met entities.
    pub shapes: u64,
}

/// Broad-phase physics proxy filter pair (`u16` category and mask).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Proxy {
    pub category: u16,
    pub mask: u16,
}

/// Fold a 13-byte `STUDominoFlags` struct into its `u16` category mask.
///
/// Matches OpenWatch `rayfilter.fold` using wrapping `u16` arithmetic.
pub fn fold(fields: &[u64]) -> Result<u16, String> {
    if fields.len() != 13 {
        return Err(format!(
            "rayfilter: expected a flag struct of 13 fields, not {}",
            fields.len()
        ));
    }
    let b = |i: usize| fields[i] as u16;
    let v = b(2).wrapping_add(2u16.wrapping_mul(b(5)));
    let v = b(12).wrapping_add(2u16.wrapping_mul(v));
    let v = b(11).wrapping_add(2u16.wrapping_mul(v));
    let v = b(7).wrapping_add(2u16.wrapping_mul(v));
    let v = b(1).wrapping_add(2u16.wrapping_mul(v));
    let v = b(3).wrapping_add(2u16.wrapping_mul(v));
    let v = b(4).wrapping_add(2u16.wrapping_mul(v));
    let v = b(10).wrapping_add(4u16.wrapping_mul(v));
    let v = b(9).wrapping_add(2u16.wrapping_mul(v));
    let v = b(0).wrapping_add(2u16.wrapping_mul(v));
    let v = b(8).wrapping_add(2u16.wrapping_mul(v));
    Ok(b(6).wrapping_add(2u16.wrapping_mul(v)))
}

/// Cache categories (`0x58`) a full cast category meets.
///
/// Preserves the team proxy bits (`0x18`) and sets the detailed Shots bit
/// (`0x40`) whenever the category shares any bit with `SHOTS_HULL_BITS`.
pub const fn hull_categories(category: u16) -> u16 {
    let mut mask = category & TEAM_PROXY_MASK;
    if category & SHOTS_HULL_BITS != 0 {
        mask |= SHOTS_MASK;
    }
    mask
}

/// Map categories permitted by a filter's `layers` (`m_excludeMask`) word.
///
/// A word of `0` leaves no hull out (`0x58`). Otherwise bit `LAYER_SHOTS`
/// (`0x04`) enables `0x40` and bit `LAYER_PROXIES` (`0x01`) enables `0x18`.
pub const fn layer_categories(layers: u64) -> u16 {
    if layers == 0 {
        return ALL_HULL_MASK;
    }
    let mut mask = 0;
    if layers & LAYER_SHOTS != 0 {
        mask |= SHOTS_MASK;
    }
    if layers & LAYER_PROXIES != 0 {
        mask |= TEAM_PROXY_MASK;
    }
    mask
}

/// Parse an unsigned 64-bit asset identifier in decimal or `0x`-prefixed hex.
fn parse_guid(text: &str) -> Result<u64, String> {
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16).map_err(|err| format!("invalid hex asset id {text:?}: {err}"))
    } else if let Some(oct) = text.strip_prefix("0o").or_else(|| text.strip_prefix("0O")) {
        u64::from_str_radix(oct, 8).map_err(|err| format!("invalid octal asset id {text:?}: {err}"))
    } else {
        text.parse::<u64>()
            .map_err(|err| format!("invalid asset id {text:?}: {err}"))
    }
}

#[derive(Deserialize)]
struct RawFilterRecord {
    #[serde(default)]
    entities: u64,
    #[serde(default)]
    layers: u64,
    #[serde(default)]
    shapes: u64,
    #[serde(default)]
    include: Option<Vec<u64>>,
    #[serde(default)]
    category: Option<Vec<u64>>,
    #[serde(default)]
    entries: Vec<Entry>,
}

/// Table of `STURayCastType` filter assets keyed by GUID.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct FilterTable {
    filters: BTreeMap<u64, Filter>,
}

impl FilterTable {
    /// Create an empty filter table.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Create a table from an iterator of `(asset_guid, Filter)` entries.
    pub fn from_entries(entries: impl IntoIterator<Item = (u64, Filter)>) -> Self {
        Self {
            filters: entries.into_iter().collect(),
        }
    }

    /// Parse the graph data's `"rayFilters"` JSON section.
    /// An empty or `null` section produces an empty table.
    pub fn parse(raw: &[u8]) -> Result<Self, String> {
        let trimmed = raw.trim_ascii();
        if trimmed.is_empty() || trimmed == b"null" {
            return Ok(Self::empty());
        }
        let file: BTreeMap<String, RawFilterRecord> =
            serde_json::from_slice(trimmed).map_err(|err| format!("rayfilter: {err}"))?;
        let mut filters = BTreeMap::new();
        for (key, record) in file {
            let guid =
                parse_guid(&key).map_err(|err| format!("rayfilter: asset {key:?}: {err}"))?;
            let category = record
                .category
                .as_deref()
                .map(fold)
                .transpose()
                .map_err(|err| format!("rayfilter: asset {key:?}: {err}"))?;
            let include = record
                .include
                .as_deref()
                .map(fold)
                .transpose()
                .map_err(|err| format!("rayfilter: asset {key:?}: {err}"))?;
            filters.insert(
                guid,
                Filter {
                    layers: record.layers,
                    category,
                    include,
                    entities: record.entities,
                    entries: record.entries,
                    shapes: record.shapes,
                },
            );
        }
        Ok(Self { filters })
    }

    /// Look up a filter asset by GUID.
    pub fn filter(&self, asset: u64) -> Option<&Filter> {
        self.filters.get(&asset)
    }

    /// Folded `m_category` of a filter asset, if held and present.
    pub fn category(&self, asset: u64) -> Option<u16> {
        self.filter(asset).and_then(|f| f.category)
    }

    /// Map sweep category for a projectile volley casting with `asset`.
    ///
    /// Uses `DEFAULT_FLAGS` when the asset is absent or leaves `m_category`
    /// out. When held in the table, masks the category with
    /// `hull_categories(category) & layer_categories(filter.layers)`.
    pub fn sweep_category(&self, asset: u64) -> u16 {
        let category = self.category(asset).unwrap_or(DEFAULT_FLAGS);
        match self.filter(asset) {
            Some(filter) => hull_categories(category) & layer_categories(filter.layers),
            None => category,
        }
    }

    /// Whether a cast with `asset` counts an entity with `flags` and component
    /// `0x8D` word `word`. Unknown assets count every entity.
    pub fn meets(&self, asset: u64, flags: u64, word: u64) -> bool {
        self.decide(asset, flags, word) != IGNORES
    }

    /// First decision of `asset`'s entries on an entity with scene `flags` and
    /// component `0x8D` word `word`: `COUNTS`, `IGNORES`, or `NEXT`.
    pub fn decide(&self, asset: u64, flags: u64, word: u64) -> i32 {
        let Some(filter) = self.filter(asset) else {
            return NEXT;
        };
        if filter.entities & flags == 0 {
            return IGNORES;
        }
        for entry in &filter.entries {
            if entry.a & flags == 0 || entry.b & flags != 0 {
                continue;
            }
            let result = if (entry.m10 == 0 || entry.m10 & word != 0) && entry.m18 & word == 0 {
                entry.held
            } else {
                entry.otherwise
            };
            if result != NEXT {
                return result;
            }
        }
        NEXT
    }

    /// Whether a cast with `asset` and `category` meets one of an entity's
    /// hit volumes or physics proxies.
    pub fn meets_shapes(&self, asset: u64, category: u16, proxies: &[Proxy]) -> bool {
        self.meets_volumes(asset) || self.meets_proxies(asset, category, proxies)
    }

    /// Whether a cast with `asset` tests a met entity's animated hit volumes.
    pub fn meets_volumes(&self, asset: u64) -> bool {
        self.filter(asset)
            .is_some_and(|f| f.shapes & SHAPES_HIT_VOLUMES != 0)
    }

    /// Whether a cast with `asset` and `category` pairs with any proxy.
    /// Unknown assets meet every proxy.
    pub fn meets_proxies(&self, asset: u64, category: u16, proxies: &[Proxy]) -> bool {
        let Some(filter) = self.filter(asset) else {
            return true;
        };
        let include = filter.include.unwrap_or(u16::MAX);
        proxies
            .iter()
            .any(|p| p.category & include != 0 && category & p.mask != 0)
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
struct ReceiverPair {
    #[serde(default)]
    friend: i32,
    #[serde(default)]
    foe: i32,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RawReceiverOverride {
    #[serde(default)]
    filters: Vec<String>,
    #[serde(flatten)]
    pair: ReceiverPair,
}

#[derive(Clone, Debug, Default, Deserialize)]
struct RawReceiver {
    #[serde(flatten)]
    pair: ReceiverPair,
    #[serde(default)]
    overrides: Vec<RawReceiverOverride>,
}

#[derive(Clone, Debug)]
struct ReceiverOverride {
    filters: Vec<u64>,
    pair: ReceiverPair,
}

#[derive(Clone, Debug)]
struct Receiver {
    pair: ReceiverPair,
    overrides: Vec<ReceiverOverride>,
}

/// Ray-cast receiver assets and the entity definitions that carry them.
///
/// Provenance: ported from OpenWatch `internal/game/rayfilter/receivers.go`.
#[derive(Clone, Debug, Default)]
pub struct ReceiverTable {
    receivers: BTreeMap<u64, Receiver>,
    definitions: BTreeMap<u64, u64>,
}

impl ReceiverTable {
    /// Create an empty receiver table.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parse the graph data's `"rayReceivers"` JSON section.
    pub fn parse(raw: &[u8]) -> Result<Self, String> {
        let trimmed = raw.trim_ascii();
        if trimmed.is_empty() || trimmed == b"null" {
            return Ok(Self::empty());
        }
        #[derive(Deserialize)]
        struct RawFile {
            #[serde(default)]
            receivers: BTreeMap<String, RawReceiver>,
            #[serde(default)]
            definitions: BTreeMap<String, String>,
        }
        let file: RawFile = serde_json::from_slice(trimmed)
            .map_err(|err| format!("rayfilter: receivers: {err}"))?;
        let mut receivers = BTreeMap::new();
        for (key, raw_rc) in file.receivers {
            let id =
                parse_guid(&key).map_err(|err| format!("rayfilter: receiver {key:?}: {err}"))?;
            let mut overrides = Vec::with_capacity(raw_rc.overrides.len());
            for ov in raw_rc.overrides {
                let mut filters = Vec::with_capacity(ov.filters.len());
                for f in ov.filters {
                    let asset = parse_guid(&f).map_err(|err| {
                        format!("rayfilter: receiver {key:?} filter {f:?}: {err}")
                    })?;
                    filters.push(asset);
                }
                overrides.push(ReceiverOverride {
                    filters,
                    pair: ov.pair,
                });
            }
            receivers.insert(
                id,
                Receiver {
                    pair: raw_rc.pair,
                    overrides,
                },
            );
        }
        let mut definitions = BTreeMap::new();
        for (key, value) in file.definitions {
            let def =
                parse_guid(&key).map_err(|err| format!("rayfilter: definition {key:?}: {err}"))?;
            let rc = parse_guid(&value).map_err(|err| {
                format!("rayfilter: definition {key:?} receiver {value:?}: {err}")
            })?;
            definitions.insert(def, rc);
        }
        Ok(Self {
            receivers,
            definitions,
        })
    }

    /// Receiver answer for an entity definition against a cast filter asset.
    ///
    /// A result of `0` drops the entity from the cast; any non-zero value keeps
    /// it for shape testing. Entities without a receiver answer `13` to a
    /// hostile caster (or absent caster) and `0` to a friendly caster.
    pub fn result(&self, definition: u64, filter: u64, hostile: bool) -> i32 {
        let pick = |pair: ReceiverPair| if hostile { pair.foe } else { pair.friend };
        let Some(rc_id) = self.definitions.get(&definition) else {
            return if hostile { NO_RECEIVER_HOSTILE } else { 0 };
        };
        let Some(rc) = self.receivers.get(rc_id) else {
            return if hostile { NO_RECEIVER_HOSTILE } else { 0 };
        };
        for ov in &rc.overrides {
            if ov.filters.contains(&filter) {
                return pick(ov.pair);
            }
        }
        pick(rc.pair)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_shots_without_proxies_ignores_team_proxy_faces_and_meets_shots() {
        let mask = layer_categories(LAYER_SHOTS);
        assert_eq!(mask, SHOTS_MASK);
        assert_eq!(mask & TEAM_PROXY_MASK, 0);
        assert_ne!(mask & 0x40, 0);

        let table = FilterTable::from_entries([(
            0x0690_0000_0000_0002,
            Filter {
                layers: LAYER_SHOTS,
                category: Some(DEFAULT_FLAGS),
                include: Some(u16::MAX),
                entities: u64::MAX,
                entries: Vec::new(),
                shapes: SHAPES_HIT_VOLUMES,
            },
        )]);
        let sweep = table.sweep_category(0x0690_0000_0000_0002);
        assert_eq!(sweep, SHOTS_MASK);
        assert_eq!(sweep & TEAM_PROXY_MASK, 0);

        // Layers 0 leaves no hull out (0x58).
        assert_eq!(layer_categories(0), ALL_HULL_MASK);
        // Layers with both bits meet both hulls.
        assert_eq!(layer_categories(LAYER_SHOTS | LAYER_PROXIES), ALL_HULL_MASK);
        // Proxies only omits the detailed shots hull.
        assert_eq!(layer_categories(LAYER_PROXIES), TEAM_PROXY_MASK);
    }

    #[test]
    fn hull_categories_maps_extra_shots_bits_to_cache_shots_bit() {
        assert_eq!(hull_categories(0x1F9F), ALL_HULL_MASK);
        assert_eq!(hull_categories(0x80), SHOTS_MASK);
        assert_eq!(hull_categories(0x1000), SHOTS_MASK);
        assert_eq!(hull_categories(0x08), 0x08);
        assert_eq!(hull_categories(0x10), 0x10);
        assert_eq!(hull_categories(0x01), 0);
    }

    #[test]
    fn decide_and_shape_matching_follow_filter_rules() {
        let raw = br#"{
            "0x0690000000000010": {
                "entities": 3,
                "layers": 4,
                "shapes": 0,
                "include": [1,1,0,1,1,0,1,1,1,1,1,1,1],
                "category": [1,1,0,1,1,0,1,1,1,1,1,1,1],
                "entries": [
                    {"a": 1, "b": 2, "m10": 4, "m18": 8, "held": 0, "else": 1}
                ]
            }
        }"#;
        let table = FilterTable::parse(raw).unwrap();
        let asset = 0x0690_0000_0000_0010;
        assert_eq!(table.decide(asset, 0, 0), IGNORES);
        assert_eq!(table.decide(asset, 1, 4), COUNTS);
        assert_eq!(table.decide(asset, 1, 4 | 8), IGNORES);
        assert_eq!(table.decide(asset, 3, 4), NEXT);
        assert_eq!(table.decide(0x9999, 0, 0), NEXT);
        assert!(table.meets(0x9999, 0, 0));

        assert!(!table.meets_volumes(asset));
        assert!(table.meets_proxies(
            asset,
            DEFAULT_FLAGS,
            &[Proxy {
                category: 0x01,
                mask: 0x01,
            }]
        ));
        assert!(!table.meets_proxies(
            asset,
            0x01,
            &[Proxy {
                category: 0x01,
                mask: 0x02,
            }]
        ));
    }

    #[test]
    fn parse_empty_and_invalid_inputs() {
        assert_eq!(FilterTable::parse(b"").unwrap(), FilterTable::empty());
        assert_eq!(FilterTable::parse(b"null").unwrap(), FilterTable::empty());
        assert!(fold(&[0; 12]).is_err());

        let receivers = ReceiverTable::parse(
            br#"{
                "receivers": {
                    "0x2A": {
                        "friend": 0,
                        "foe": 7,
                        "overrides": [{"filters": ["0x2B"], "friend": 0, "foe": 0}]
                    }
                },
                "definitions": {"0x100": "0x2A"}
            }"#,
        )
        .unwrap();
        assert_eq!(receivers.result(0x100, 0x99, true), 7);
        assert_eq!(receivers.result(0x100, 0x99, false), 0);
        assert_eq!(receivers.result(0x100, 0x2B, true), 0);
        assert_eq!(receivers.result(0x200, 0x99, true), NO_RECEIVER_HOSTILE);
        assert_eq!(receivers.result(0x200, 0x99, false), 0);
    }
}
