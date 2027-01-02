//! Private actor voice selection data. Audio delivery stays in the room queue.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, Read},
    path::Path,
};

use crate::runtime::format::parse_guid;
use serde::{Deserialize, Deserializer, de::Error};

const MAX_CATALOG_BYTES: u64 = 16 * 1024 * 1024;
const DEFAULT_VOICE_DURATION_SECS: f64 = 1.8;

// Named .078 stimuli and .0D8 criteria from the 104319 voice catalog.
pub const STIMULUS_HERO_SELECT: u64 = 0x0ee0_0000_0000_002b;
pub const STIMULUS_RESPAWN: u64 = 0x0ee0_0000_0000_002c;
pub const STIMULUS_BATTLE_OPENING: u64 = 0x0ee0_0000_0000_0013;
pub const STIMULUS_HELLO: u64 = 0x0ee0_0000_0000_01cf;
pub const STIMULUS_THANKS: u64 = 0x0ee0_0000_0000_01d0;
pub const STIMULUS_FALL_SCREAM: u64 = 0x0ee0_0000_0000_001e;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Guid(u64);

impl<'de> Deserialize<'de> for Guid {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let text = String::deserialize(input)?;
        parse_guid(&text)
            .filter(|&id| id != 0)
            .map(Self)
            .ok_or_else(|| D::Error::custom("invalid actor voice GUID"))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct VoiceConditions {
    #[serde(default)]
    pub map: Option<u64>,
    #[serde(default)]
    pub target_hero: Option<u64>,
    #[serde(default)]
    pub required_ally_hero: Option<u64>,
    #[serde(default)]
    pub gender: Option<u8>,
    #[serde(default)]
    pub deprecated: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct VoiceLineMeta {
    guid: Guid,
    #[serde(default = "default_weight")]
    weight: f64,
    #[serde(default)]
    duration_secs: Option<f64>,
    #[serde(default)]
    conditions: VoiceConditions,
}

fn default_weight() -> f64 {
    1.0
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum RawVoiceLine {
    Simple(Guid),
    Rich(VoiceLineMeta),
}

impl RawVoiceLine {
    fn guid(&self) -> Guid {
        match self {
            Self::Simple(g) => *g,
            Self::Rich(m) => m.guid,
        }
    }

    fn weight(&self) -> f64 {
        match self {
            Self::Simple(_) => 1.0,
            Self::Rich(m) => {
                if m.weight.is_finite() && m.weight > 0.0 {
                    m.weight
                } else {
                    0.0
                }
            }
        }
    }

    fn duration_secs(&self) -> Option<f64> {
        match self {
            Self::Simple(_) => None,
            Self::Rich(m) => m.duration_secs.filter(|d| d.is_finite() && *d > 0.0),
        }
    }

    fn has_specific_condition(&self) -> bool {
        let Self::Rich(meta) = self else {
            return false;
        };
        meta.conditions.map.is_some()
            || meta.conditions.target_hero.is_some()
            || meta.conditions.required_ally_hero.is_some()
            || meta.conditions.gender.is_some()
    }

    fn matches(&self, ctx: &VoiceContext<'_>, deprecated: &BTreeSet<Guid>) -> bool {
        if deprecated.contains(&self.guid()) {
            return false;
        }
        let Self::Rich(meta) = self else {
            return true;
        };
        if meta.conditions.deprecated || self.weight() <= 0.0 {
            return false;
        }
        if let Some(req_map) = meta.conditions.map {
            if ctx.map != Some(req_map) {
                return false;
            }
        }
        if let Some(req_target) = meta.conditions.target_hero {
            if ctx.target_hero != Some(req_target) {
                return false;
            }
        }
        if let Some(req_ally) = meta.conditions.required_ally_hero {
            if !ctx.ally_heroes.contains(&req_ally) {
                return false;
            }
        }
        if let Some(req_gender) = meta.conditions.gender {
            if ctx.gender != Some(req_gender) {
                return false;
            }
        }
        true
    }
}

/// Runtime evaluation context for conditional & easter-egg voice selection.
#[derive(Clone, Copy, Debug, Default)]
pub struct VoiceContext<'a> {
    pub map: Option<u64>,
    pub target_hero: Option<u64>,
    pub ally_heroes: &'a [u64],
    pub gender: Option<u8>,
    pub last_variant: Option<u64>,
    pub previous_variant: Option<u64>,
    pub active_statescript_criteria: &'a [u64],
}

/// Filters recently spoken lines out of `pool` when enough distinct alternatives exist:
/// - excludes `last` when there are `>= 2` distinct line GUIDs;
/// - also excludes `previous` when there are `>= 4` distinct line GUIDs.
///
/// Adapted from OpenWatch `internal/game/comms/voice.go` (`history.fresh`).
/// Source license: `LicenseRef-OpenWatch-Snapshot-1.0`.
fn filter_fresh_guids<T>(
    pool: Vec<T>,
    last: Option<u64>,
    previous: Option<u64>,
    guid_of: impl Fn(&T) -> u64,
) -> Vec<T> {
    if last.is_none() && previous.is_none() {
        return pool;
    }
    let mut distinct = [0u64; 4];
    let mut distinct_len = 0usize;
    for item in &pool {
        let id = guid_of(item);
        if !distinct[..distinct_len].contains(&id) {
            distinct[distinct_len] = id;
            distinct_len += 1;
            if distinct_len == 4 {
                break;
            }
        }
    }
    let skip_last = distinct_len >= 2;
    let skip_prev = distinct_len >= 4;
    if !skip_last && !skip_prev {
        return pool;
    }
    pool.into_iter()
        .filter(|item| {
            let id = guid_of(item);
            !(skip_last && last == Some(id)) && !(skip_prev && previous == Some(id))
        })
        .collect()
}

/// Per-stimulus speaking probability, cooldown range, and scoping policy.
///
/// Adapted from OpenWatch `internal/game/comms/tables.go` (`Stimulus`) and
/// `internal/game/comms/voice.go` (`Voice.Say`).
/// Source license: `LicenseRef-OpenWatch-Snapshot-1.0`.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq)]
pub struct StimulusPolicy {
    /// Probability in `[0.0, 1.0]` that the stimulus speaks when eligible.
    /// Values `>= 1.0` always speak and consume no RNG draw.
    #[serde(default = "default_chance")]
    pub chance: f64,
    /// `[min_secs, max_secs]` cooldown window after the stimulus speaks.
    /// When `cooldown[1] <= 0.0`, no cooldown wait is recorded.
    #[serde(default)]
    pub cooldown: [f64; 2],
    /// When `true` and the speaker has a known team (`Some(team)`), the
    /// cooldown blocks all speakers on that team instead of only the speaker.
    #[serde(default)]
    pub per_team: bool,
}

fn default_chance() -> f64 {
    1.0
}

impl Default for StimulusPolicy {
    fn default() -> Self {
        Self {
            chance: 1.0,
            cooldown: [0.0, 0.0],
            per_team: false,
        }
    }
}

impl StimulusPolicy {
    /// Normalizes invalid or non-finite values so malformed policy fields
    /// never poison cooldown maps with `NaN`.
    fn normalized(self) -> Self {
        let chance = if self.chance.is_finite() {
            self.chance.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let lo = if self.cooldown[0].is_finite() && self.cooldown[0] > 0.0 {
            self.cooldown[0]
        } else {
            0.0
        };
        let hi = if self.cooldown[1].is_finite() && self.cooldown[1] > 0.0 {
            self.cooldown[1].max(lo)
        } else {
            0.0
        };
        Self {
            chance,
            cooldown: [lo, hi],
            per_team: self.per_team,
        }
    }
}

/// Random source for voice chance rolls, candidate selection, and cooldown sampling.
///
/// Mirrors OpenWatch's `expr.Rand` draw order in `internal/game/comms/voice.go`:
/// 1. chance roll (`float_range(0.0, 1.0)`) only when `policy.chance < 1.0`;
/// 2. candidate pick (`int_range(0, len - 1)`);
/// 3. cooldown sample (`float_range(lo, hi)`) only when `policy.cooldown[1] > 0.0`.
pub trait VoiceRng {
    fn float_range(&mut self, lo: f64, hi: f64) -> f64;
    fn int_range(&mut self, lo: usize, hi: usize) -> usize;
}

/// Deterministic SplitMix64 RNG for repeatable voice selection and testing.
#[derive(Clone, Debug)]
pub struct SeededVoiceRng(u64);

impl SeededVoiceRng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn next_unit_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

impl VoiceRng for SeededVoiceRng {
    fn float_range(&mut self, lo: f64, hi: f64) -> f64 {
        if hi <= lo {
            return lo;
        }
        lo + self.next_unit_f64() * (hi - lo)
    }

    fn int_range(&mut self, lo: usize, hi: usize) -> usize {
        if hi <= lo {
            return lo;
        }
        let span = (hi - lo).saturating_add(1) as u64;
        lo + (self.next_u64() % span) as usize
    }
}

#[derive(Clone, Debug, Default)]
struct StimulusHistory {
    last: Option<u64>,
    previous: Option<u64>,
    speaker_until: BTreeMap<u32, f64>,
    team_until: BTreeMap<u8, f64>,
}

impl StimulusHistory {
    fn is_cooling_down(&self, speaker: u32, team: Option<u8>, now: f64) -> bool {
        let team_wait = team
            .and_then(|t| self.team_until.get(&t))
            .is_some_and(|&until| until > now);
        let speaker_wait = self
            .speaker_until
            .get(&speaker)
            .is_some_and(|&until| until > now);
        team_wait || speaker_wait
    }

    fn record_line(&mut self, line: u64) {
        self.previous = self.last;
        self.last = Some(line);
    }

    fn set_speaker_wait(&mut self, speaker: u32, now: f64, until: f64) {
        // Prune expired waits as match time advances so the map holds only
        // active cooldowns rather than every entity that ever spoke.
        self.speaker_until.retain(|_, &mut u| u > now);
        self.speaker_until.insert(speaker, until);
    }

    fn set_team_wait(&mut self, team: u8, now: f64, until: f64) {
        self.team_until.retain(|_, &mut u| u > now);
        self.team_until.insert(team, until);
    }
}

/// Per-match voice anti-repeat history and cooldown tracker keyed by stimulus GUID.
///
/// Mirrors OpenWatch `internal/game/comms/voice.go` (`Voice` + `history`):
/// - retains the last two spoken lines per stimulus (`last`, `previous`);
/// - tracks per-speaker and per-team cooldown expiry timestamps in seconds;
/// - applies per-stimulus `chance` before selecting a line;
/// - samples `[cooldown[0], cooldown[1]]` after speaking and scopes the wait
///   to `team` when `StimulusPolicy::per_team` is true and `team` is `Some(_)`.
///
/// Source license: `LicenseRef-OpenWatch-Snapshot-1.0`.
#[derive(Clone, Debug, Default)]
pub struct VoiceHistory {
    by_stimulus: BTreeMap<u64, StimulusHistory>,
}

/// ECS resource owning the room's per-match [`VoiceHistory`].
#[derive(bevy_ecs::resource::Resource, Clone, Debug, Default)]
pub(crate) struct VoiceHistoryResource(pub(crate) VoiceHistory);

impl VoiceHistory {
    #[cfg(test)]
    pub fn recent_lines(&self, stimulus: u64) -> (Option<u64>, Option<u64>) {
        self.by_stimulus
            .get(&stimulus)
            .map_or((None, None), |h| (h.last, h.previous))
    }

    #[cfg(test)]
    pub fn is_cooling_down(&self, stimulus: u64, speaker: u32, team: Option<u8>, now: f64) -> bool {
        self.by_stimulus
            .get(&stimulus)
            .is_some_and(|h| h.is_cooling_down(speaker, team, now))
    }

    /// Selects a line from `options` using `policy` and `ctx`, enforcing cooldowns,
    /// `policy.chance`, and 2-deep anti-repeat history.
    #[allow(clippy::too_many_arguments)]
    pub fn select_line(
        &mut self,
        options: &VoiceOptions<'_>,
        policy: StimulusPolicy,
        speaker: u32,
        team: Option<u8>,
        now: f64,
        ctx: &VoiceContext<'_>,
        rng: &mut dyn VoiceRng,
    ) -> Option<(u64, u64)> {
        let policy = policy.normalized();
        let stimulus = options.stimulus.0;
        let history = self.by_stimulus.entry(stimulus).or_default();
        if history.is_cooling_down(speaker, team, now) {
            return None;
        }
        if policy.chance < 1.0 {
            let roll = rng.float_range(0.0, 1.0);
            if policy.chance <= 0.0 || roll > policy.chance {
                return None;
            }
        }
        let mut scoped_ctx = *ctx;
        scoped_ctx.last_variant = history.last;
        scoped_ctx.previous_variant = history.previous;
        let (resolved_stimulus, line) = options.choose_with_context(&scoped_ctx, &mut |count| {
            if count <= 1 {
                0
            } else {
                rng.int_range(0, count - 1)
            }
        })?;
        history.record_line(line);
        let [shortest, longest] = policy.cooldown;
        if longest > 0.0 {
            let wait = rng.float_range(shortest, longest);
            if policy.per_team {
                if let Some(team_id) = team {
                    history.set_team_wait(team_id, now, now + wait);
                } else {
                    history.set_speaker_wait(speaker, now, now + wait);
                }
            } else {
                history.set_speaker_wait(speaker, now, now + wait);
            }
        }
        Some((resolved_stimulus, line))
    }

    /// Selects a line using the catalog's configured [`StimulusPolicy`].
    #[allow(clippy::too_many_arguments)]
    pub fn select_for_catalog(
        &mut self,
        catalog: &ActorVoiceCatalog,
        options: &VoiceOptions<'_>,
        speaker: u32,
        team: Option<u8>,
        now: f64,
        ctx: &VoiceContext<'_>,
        rng: &mut dyn VoiceRng,
    ) -> Option<(u64, u64)> {
        let policy = catalog.stimulus_policy(options.stimulus.0);
        self.select_line(options, policy, speaker, team, now, ctx, rng)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct StateConditionedVoiceEntry {
    guid: Guid,
    #[serde(default = "default_weight")]
    weight: f64,
    criterion: Guid,
}

#[derive(Clone, Debug, Deserialize)]
pub struct VoiceConversationTurn {
    pub hero: u64,
    pub stimulus: u64,
    pub line: u64,
    #[serde(default)]
    pub delay_after_secs: f64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct VoiceConversation {
    #[serde(default)]
    pub map: Option<u64>,
    pub turns: Vec<VoiceConversationTurn>,
}

type VoiceSet = BTreeMap<Guid, Vec<RawVoiceLine>>;

pub struct VoiceOptions<'a> {
    stimulus: Guid,
    lines: &'a [RawVoiceLine],
    state_conditioned: &'a [StateConditionedVoiceEntry],
    deprecated: &'a BTreeSet<Guid>,
}

impl VoiceOptions<'_> {
    pub fn choose(&self, choose: &mut dyn FnMut(usize) -> usize) -> Option<(u64, u64)> {
        self.choose_with_context(&VoiceContext::default(), choose)
    }

    pub fn choose_with_context(
        &self,
        ctx: &VoiceContext<'_>,
        choose: &mut dyn FnMut(usize) -> usize,
    ) -> Option<(u64, u64)> {
        if !ctx.active_statescript_criteria.is_empty() && !self.state_conditioned.is_empty() {
            let mut conditioned: Vec<&StateConditionedVoiceEntry> = self
                .state_conditioned
                .iter()
                .filter(|entry| {
                    !self.deprecated.contains(&entry.guid)
                        && entry.weight.is_finite()
                        && entry.weight > 0.0
                        && ctx.active_statescript_criteria.contains(&entry.criterion.0)
                })
                .collect();
            if !conditioned.is_empty() {
                conditioned = filter_fresh_guids(
                    conditioned,
                    ctx.last_variant,
                    ctx.previous_variant,
                    |entry| entry.guid.0,
                );
                let total_weight: f64 = conditioned.iter().map(|entry| entry.weight).sum();
                if total_weight > 0.0 && total_weight.is_finite() {
                    let chosen_idx = choose(conditioned.len());
                    let fallback = conditioned[chosen_idx.min(conditioned.len() - 1)];
                    let unit = (chosen_idx as f64 + 0.5) / conditioned.len() as f64;
                    let mut target = unit * total_weight;
                    for entry in &conditioned {
                        target -= entry.weight;
                        if target <= 0.0 {
                            return Some((self.stimulus.0, entry.guid.0));
                        }
                    }
                    return Some((self.stimulus.0, fallback.guid.0));
                }
            }
        }
        let eligible: Vec<&RawVoiceLine> = self
            .lines
            .iter()
            .filter(|entry| entry.matches(ctx, self.deprecated))
            .collect();
        if eligible.is_empty() {
            return None;
        }
        // Prefer conditional easter-egg lines when their specific map/target/ally/gender
        // condition matched, while preserving weighted selection across candidates.
        let specific: Vec<&RawVoiceLine> = eligible
            .iter()
            .copied()
            .filter(|entry| entry.has_specific_condition())
            .collect();
        let pool: Vec<&RawVoiceLine> = if !specific.is_empty() {
            specific
        } else {
            eligible
        };
        let pool = filter_fresh_guids(pool, ctx.last_variant, ctx.previous_variant, |entry| {
            entry.guid().0
        });
        self.pick_weighted(&pool, choose)
    }

    fn pick_weighted(
        &self,
        eligible: &[&RawVoiceLine],
        choose: &mut dyn FnMut(usize) -> usize,
    ) -> Option<(u64, u64)> {
        let total_weight: f64 = eligible.iter().map(|entry| entry.weight()).sum();
        if eligible.len() == 1 || total_weight <= 0.0 {
            return Some((self.stimulus.0, eligible[0].guid().0));
        }
        let uniform = eligible
            .iter()
            .all(|entry| (entry.weight() - 1.0).abs() <= 1e-6);
        if uniform {
            let index = choose(eligible.len());
            return Some((self.stimulus.0, eligible.get(index)?.guid().0));
        }
        let buckets = 1000usize;
        let roll = (choose(buckets) as f64 / buckets as f64) * total_weight;
        let mut acc = 0.0;
        for entry in eligible {
            acc += entry.weight();
            if roll <= acc {
                return Some((self.stimulus.0, entry.guid().0));
            }
        }
        Some((self.stimulus.0, eligible.last()?.guid().0))
    }
}

#[derive(Deserialize)]
pub struct ActorVoiceCatalog {
    criteria: BTreeMap<Guid, Vec<Guid>>,
    heroes: BTreeMap<Guid, Guid>,
    #[serde(default)]
    skins: BTreeMap<Guid, BTreeMap<Guid, Guid>>,
    sets: BTreeMap<Guid, VoiceSet>,
    #[serde(default)]
    state_conditioned_sets: BTreeMap<Guid, BTreeMap<Guid, Vec<StateConditionedVoiceEntry>>>,
    #[serde(default)]
    equipped: BTreeMap<Guid, Guid>,
    #[serde(default)]
    durations: BTreeMap<Guid, f64>,
    #[serde(default)]
    deprecated_lines: BTreeSet<Guid>,
    #[serde(default)]
    conversations: Vec<VoiceConversation>,
    #[serde(default)]
    stimuli: BTreeMap<Guid, StimulusPolicy>,
}

impl ActorVoiceCatalog {
    /// Returns the normalized speaking policy (`chance`, `cooldown`, `per_team`)
    /// configured for `stimulus`, or the default always-speak, no-cooldown policy.
    pub fn stimulus_policy(&self, stimulus: u64) -> StimulusPolicy {
        self.stimuli
            .get(&Guid(stimulus))
            .copied()
            .map(StimulusPolicy::normalized)
            .unwrap_or_default()
    }

    pub fn load(path: &Path) -> io::Result<Option<Self>> {
        let file = File::open(path)?;
        let mut bytes = Vec::new();
        file.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_CATALOG_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "actor voice catalog exceeds the size limit",
            ));
        }
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    pub fn line_duration(&self, line: u64) -> f64 {
        if let Some(&secs) = self.durations.get(&Guid(line)) {
            if secs.is_finite() && secs > 0.0 {
                return secs;
            }
        }
        for set in self.sets.values() {
            for entries in set.values() {
                for entry in entries {
                    if entry.guid().0 == line {
                        if let Some(secs) = entry.duration_secs() {
                            return secs;
                        }
                    }
                }
            }
        }
        DEFAULT_VOICE_DURATION_SECS
    }

    pub(crate) fn has_voice_set(&self, set: u64) -> bool {
        self.sets
            .get(&Guid(set))
            .is_some_and(|stimuli| stimuli.values().any(|lines| !lines.is_empty()))
    }

    pub(crate) fn set_stimulus_options(&self, set: u64, stimulus: u64) -> Option<VoiceOptions<'_>> {
        self.options_in_set(&Guid(set), &[Guid(stimulus)])
    }

    pub fn matching_conversation(
        &self,
        map: Option<u64>,
        active_heroes: &[u64],
    ) -> Option<&VoiceConversation> {
        self.conversations.iter().find(|conv| {
            conv.map.is_none_or(|m| map == Some(m))
                && !conv.turns.is_empty()
                && conv
                    .turns
                    .iter()
                    .all(|turn| active_heroes.contains(&turn.hero))
        })
    }

    pub fn options(&self, hero: u64, skin: u64, criterion: u64) -> Option<VoiceOptions<'_>> {
        self.options_for(hero, skin, self.criteria.get(&Guid(criterion))?)
    }

    pub fn stimulus_options(
        &self,
        hero: u64,
        skin: u64,
        stimulus: u64,
    ) -> Option<VoiceOptions<'_>> {
        self.options_for(hero, skin, &[Guid(stimulus)])
    }

    pub fn equipped_options(&self, hero: u64, skin: u64, effect: u64) -> Option<VoiceOptions<'_>> {
        self.options_for(
            hero,
            skin,
            std::slice::from_ref(self.equipped.get(&Guid(effect))?),
        )
    }

    fn options_for(&self, hero: u64, skin: u64, requested: &[Guid]) -> Option<VoiceOptions<'_>> {
        let base = self.heroes.get(&Guid(hero))?;
        let selected = self
            .skins
            .get(&Guid(skin))
            .and_then(|map| map.get(base))
            .unwrap_or(base);
        self.options_in_set(selected, requested)
    }

    fn options_in_set(&self, set: &Guid, requested: &[Guid]) -> Option<VoiceOptions<'_>> {
        let lines_by_stimulus = self.sets.get(set);
        let state_by_stimulus = self.state_conditioned_sets.get(set);
        requested.iter().find_map(|&stimulus| {
            let lines = lines_by_stimulus
                .and_then(|map| map.get(&stimulus))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let state_conditioned = state_by_stimulus
                .and_then(|map| map.get(&stimulus))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            (!lines.is_empty() || !state_conditioned.is_empty()).then_some(VoiceOptions {
                stimulus,
                lines,
                state_conditioned,
                deprecated: &self.deprecated_lines,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_skin_voice_set_ordered_stimuli_and_variant() {
        use serde_json::{Value, json};

        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/player-voice-v1.json"
        ))
        .unwrap();
        let selection = &fixture["rust_selection"];
        let input = &fixture["input"];
        let mut data = input["fixtures"].clone();
        let text = |key| selection[key].as_str().unwrap();
        let key = text("criterion");
        let hero = input["hero"].as_str().unwrap();
        let skin = input["skin"].as_str().unwrap();
        let base = data["heroes"][hero].as_str().unwrap().to_owned();
        let selected = data["skins"][skin][&base].as_str().unwrap().to_owned();
        let stimulus = data["criteria"][key][0].as_str().unwrap().to_owned();
        data["criteria"][key]
            .as_array_mut()
            .unwrap()
            .insert(0, json!(text("unavailable_stimulus")));
        data["sets"][&selected][&stimulus]
            .as_array_mut()
            .unwrap()
            .push(json!(text("alternate_line")));
        data["sets"][&base] = json!({(stimulus.clone()): [text("stock_line")]});
        data["equipped"] = json!({(text("equipped_effect")): stimulus});
        let catalog: ActorVoiceCatalog = serde_json::from_value(data).unwrap();
        let guid = |value| parse_guid(value).unwrap();
        assert_eq!(
            catalog
                .options(guid(hero), guid(skin), guid(key))
                .unwrap()
                .choose(&mut |count| {
                    assert_eq!(count, 2);
                    1
                }),
            Some((guid(&stimulus), guid(text("alternate_line"))))
        );
        assert_eq!(
            catalog
                .options(guid(hero), 0, guid(key))
                .unwrap()
                .choose(&mut |_| panic!("one line needs no draw")),
            Some((guid(&stimulus), guid(text("stock_line"))))
        );
        assert!(catalog.options(1, guid(skin), guid(key)).is_none());
        assert_eq!(
            catalog
                .equipped_options(guid(hero), guid(skin), guid(text("equipped_effect")))
                .unwrap()
                .choose(&mut |_| 1),
            Some((guid(&stimulus), guid(text("alternate_line"))))
        );
        assert!(
            catalog
                .equipped_options(guid(hero), guid(skin), 1)
                .is_none()
        );
        assert_eq!(
            catalog
                .stimulus_options(guid(hero), guid(skin), guid(&stimulus))
                .unwrap()
                .choose(&mut |_| 1),
            Some((guid(&stimulus), guid(text("alternate_line"))))
        );
        assert!(
            catalog
                .stimulus_options(guid(hero), guid(skin), 1)
                .is_none()
        );
    }

    #[test]
    #[ignore = "tier:t3a-runtime: requires the private 104319 actor voice catalog"]
    fn prepared_actor_voice_catalog_contains_playable_actor_criteria() {
        let root = crate::test_support::runtime::shared_runtime_104319()
            .root_dir()
            .to_path_buf();
        let catalog = ActorVoiceCatalog::load(&root.join(crate::runtime::ACTOR_VOICE_CATALOG))
            .unwrap()
            .unwrap();
        let playable = |hero: Guid| {
            catalog
                .criteria
                .keys()
                .any(|criterion| catalog.options(hero.0, 0, criterion.0).is_some())
        };
        assert!(
            catalog
                .heroes
                .keys()
                .copied()
                .filter(|&hero| playable(hero))
                .count()
                > 1
        );
    }

    #[test]
    fn prefers_contextual_map_and_rival_easter_eggs_and_reads_durations() {
        let data = serde_json::json!({
            "criteria": {},
            "heroes": { "0x02E0000000000029": "0x07A0000000000054" },
            "sets": {
                "0x07A0000000000054": {
                    "0x0EE000000000000B": [
                        "0x0760000000000001",
                        {
                            "guid": "0x0760000000000002",
                            "weight": 1.0,
                            "conditions": { "target_hero": 0x02E0000000000005_u64 }
                        },
                        {
                            "guid": "0x0760000000000003",
                            "weight": 1.0,
                            "conditions": { "map": 0x08000000000000D4_u64 }
                        }
                    ]
                }
            },
            "durations": {
                "0x0760000000000002": 2.415
            }
        });
        let catalog: ActorVoiceCatalog = serde_json::from_value(data).unwrap();
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0029, 0, 0x0EE0_0000_0000_000B)
            .unwrap();
        // Generic context falls back to unconditional line.
        let generic = opts.choose_with_context(&VoiceContext::default(), &mut |_| 0);
        assert_eq!(
            generic,
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0001))
        );
        // Rival target_hero matches easter egg specifically.
        let rival_ctx = VoiceContext {
            target_hero: Some(0x02E0_0000_0000_0005),
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&rival_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0002))
        );
        // Map context prefers the King's Row line over the generic line.
        let map_ctx = VoiceContext {
            map: Some(0x0800_0000_0000_00D4),
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&map_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0003))
        );
        assert!((catalog.line_duration(0x0760_0000_0000_0002) - 2.415).abs() < 1e-9);
    }

    #[test]
    fn last_variant_gender_and_state_conditioned_191e_selection() {
        let json = r#"{
            "criteria": {},
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        { "guid": "0x0760000000000010", "weight": 1.0 },
                        { "guid": "0x0760000000000011", "weight": 1.0 },
                        { "guid": "0x0760000000000012", "weight": 1.0, "conditions": { "gender": 2 } }
                    ],
                    "0x0EE000000000000C": [
                        { "guid": "0x0760000000000020", "weight": 1.0 }
                    ]
                }
            },
            "state_conditioned_sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        {
                            "guid": "0x0760000000000030",
                            "weight": 1.0,
                            "criterion": "0x191E000000000001"
                        }
                    ]
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, 0x0EE0_0000_0000_000B)
            .unwrap();

        // Gender condition selects gender=2 line when ctx.gender == Some(2).
        let gender_ctx = VoiceContext {
            gender: Some(2),
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&gender_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0012))
        );

        // last_variant skips 0760...0010 when pool has multiple lines.
        let anti_repeat_ctx = VoiceContext {
            last_variant: Some(0x0760_0000_0000_0010),
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&anti_repeat_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0011))
        );

        // Sole variant is still returned even if it matches last_variant.
        let sole_opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, 0x0EE0_0000_0000_000C)
            .unwrap();
        let sole_ctx = VoiceContext {
            last_variant: Some(0x0760_0000_0000_0020),
            ..VoiceContext::default()
        };
        assert_eq!(
            sole_opts.choose_with_context(&sole_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000C, 0x0760_0000_0000_0020))
        );

        // Active 191E state-conditioned criterion prefers state_conditioned_sets line.
        let state_ctx = VoiceContext {
            active_statescript_criteria: &[0x191E_0000_0000_0001],
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&state_ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0030))
        );
    }

    #[test]
    fn resolves_fall_scream_and_state_conditioned_only_stimulus() {
        assert_eq!(STIMULUS_FALL_SCREAM, 0x0ee0_0000_0000_001e);
        let json = r#"{
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "skins": {},
            "criteria": {},
            "sets": {},
            "state_conditioned_sets": {
                "0x0750000000000001": {
                    "0x0EE000000000001E": [
                        {
                            "guid": "0x0760000000000099",
                            "weight": 1.0,
                            "criterion": "0x0D800000000005FC"
                        }
                    ]
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, STIMULUS_FALL_SCREAM)
            .expect("state_conditioned_sets-only stimulus must resolve");
        let fall_ctx = VoiceContext {
            active_statescript_criteria: &[0x0D80_0000_0000_05FC],
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&fall_ctx, &mut |_| 0),
            Some((STIMULUS_FALL_SCREAM, 0x0760_0000_0000_0099))
        );
    }

    struct RecordingRng {
        float_roll: f64,
        int_pick: usize,
        draws: Vec<String>,
    }

    impl RecordingRng {
        fn new(float_roll: f64, int_pick: usize) -> Self {
            Self {
                float_roll,
                int_pick,
                draws: Vec::new(),
            }
        }
    }

    impl VoiceRng for RecordingRng {
        fn float_range(&mut self, lo: f64, hi: f64) -> f64 {
            self.draws.push(format!("float {lo} {hi}"));
            lo + self.float_roll * (hi - lo)
        }

        fn int_range(&mut self, lo: usize, hi: usize) -> usize {
            self.draws.push(format!("int {lo} {hi}"));
            self.int_pick.clamp(lo, hi)
        }
    }

    #[test]
    fn anti_repeat_two_deep_rule_matches_openwatch_thresholds() {
        // Mirrors OpenWatch `TestTheLastLinesAreLeftOutWhenEnoughOthersAreThere`:
        // 1 line -> keep all; 2-3 -> drop `last` only; 4+ -> drop `last` and `previous`.
        let cases: &[(usize, &[u64])] = &[
            (1, &[1]),
            (2, &[2]),
            (3, &[2, 3]),
            (4, &[3, 4]),
            (5, &[3, 4, 5]),
        ];
        for &(distinct, expected) in cases {
            let mut pool = Vec::new();
            let mut all = Vec::new();
            for key in 1..=distinct as u64 {
                pool.push(key);
                pool.push(key);
                all.push(key);
            }
            let got = filter_fresh_guids(pool.clone(), Some(1), Some(2), |&k| k);
            let mut deduped = got;
            deduped.dedup();
            assert_eq!(deduped, expected, "distinct={distinct}");

            let unmatched = filter_fresh_guids(pool, Some(99), Some(98), |&k| k);
            let mut unmatched_deduped = unmatched;
            unmatched_deduped.dedup();
            assert_eq!(unmatched_deduped, all, "unmatched distinct={distinct}");
        }

        // With 4 distinct lines, 20 consecutive draws never repeat either of the previous 2 lines.
        let json = r#"{
            "criteria": {},
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        "0x0760000000000001",
                        "0x0760000000000002",
                        "0x0760000000000003",
                        "0x0760000000000004"
                    ]
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let stimulus = 0x0EE0_0000_0000_000B;
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, stimulus)
            .unwrap();
        let mut history = VoiceHistory::default();
        let mut rng = SeededVoiceRng::new(0xF018_2027);
        let ctx = VoiceContext::default();
        let mut spoken = Vec::new();
        for tick in 0..20 {
            let (_, line) = history
                .select_for_catalog(&catalog, &opts, 7, Some(0), tick as f64, &ctx, &mut rng)
                .unwrap();
            if let Some(&last) = spoken.last() {
                assert_ne!(line, last, "repeated last line at draw {tick}");
            }
            if spoken.len() >= 2 {
                assert_ne!(
                    line,
                    spoken[spoken.len() - 2],
                    "repeated previous line at draw {tick}"
                );
            }
            spoken.push(line);
        }
        assert_eq!(
            history.recent_lines(stimulus),
            (Some(spoken[19]), Some(spoken[18]))
        );
    }

    #[test]
    fn rapid_calls_obey_cooldown_range_chance_and_draw_order() {
        let json = r#"{
            "criteria": {},
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        "0x0760000000000001",
                        "0x0760000000000002"
                    ]
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let stimulus = 0x0EE0_0000_0000_000B;
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, stimulus)
            .unwrap();
        let ctx = VoiceContext::default();

        // Chance = 0.4 with roll = 0.5 fails, draws only the chance float, and records no history/cooldown.
        let mut history = VoiceHistory::default();
        let mut rng = RecordingRng::new(0.5, 0);
        let policy = StimulusPolicy {
            chance: 0.4,
            cooldown: [2.0, 4.0],
            per_team: false,
        };
        assert_eq!(
            history.select_line(&opts, policy, 7, Some(0), 10.0, &ctx, &mut rng),
            None
        );
        assert_eq!(rng.draws, vec!["float 0 1"]);
        assert_eq!(history.recent_lines(stimulus), (None, None));
        assert!(!history.is_cooling_down(stimulus, 7, Some(0), 10.0));

        // Chance = 0.0 never speaks even when roll = 0.0.
        let mut zero_rng = RecordingRng::new(0.0, 0);
        assert_eq!(
            history.select_line(
                &opts,
                StimulusPolicy {
                    chance: 0.0,
                    ..Default::default()
                },
                7,
                Some(0),
                10.0,
                &ctx,
                &mut zero_rng,
            ),
            None
        );

        // Chance = 0.5 with roll = 0.5 succeeds: draw order is chance, pick, cooldown.
        rng.draws.clear();
        let won_policy = StimulusPolicy {
            chance: 0.5,
            cooldown: [2.0, 4.0],
            per_team: false,
        };
        assert_eq!(
            history.select_line(&opts, won_policy, 7, Some(0), 10.0, &ctx, &mut rng),
            Some((stimulus, 0x0760_0000_0000_0001))
        );
        assert_eq!(rng.draws, vec!["float 0 1", "int 0 1", "float 2 4"]);

        // Sampled wait is 2.0 + 0.5 * (4.0 - 2.0) = 3.0s -> blocked at 12.99s with zero draws.
        rng.draws.clear();
        assert_eq!(
            history.select_line(&opts, won_policy, 7, Some(0), 12.99, &ctx, &mut rng),
            None
        );
        assert!(rng.draws.is_empty());

        // At 13.0s cooldown expires and line 1 is skipped due to anti-repeat.
        assert_eq!(
            history.select_line(&opts, won_policy, 7, Some(0), 13.0, &ctx, &mut rng),
            Some((stimulus, 0x0760_0000_0000_0002))
        );

        // Chance >= 1.0 consumes no chance roll draw.
        let mut no_chance_rng = RecordingRng::new(0.5, 0);
        let mut fresh_history = VoiceHistory::default();
        assert_eq!(
            fresh_history.select_line(
                &opts,
                StimulusPolicy::default(),
                7,
                Some(0),
                1.0,
                &ctx,
                &mut no_chance_rng,
            ),
            Some((stimulus, 0x0760_0000_0000_0001))
        );
        assert_eq!(no_chance_rng.draws, vec!["int 0 1"]);

        // Malformed policy values normalize safely (inverted range & NaN).
        let normalized = StimulusPolicy {
            chance: f64::NAN,
            cooldown: [5.0, 2.0],
            per_team: true,
        }
        .normalized();
        assert_eq!(normalized.chance, 1.0);
        assert_eq!(normalized.cooldown, [5.0, 5.0]);
        assert!(normalized.per_team);
    }

    #[test]
    fn per_team_cooldown_suppresses_concurrent_speakers_and_scopes_by_team() {
        let json = r#"{
            "criteria": {},
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        "0x0760000000000001",
                        "0x0760000000000002"
                    ]
                }
            },
            "stimuli": {
                "0x0EE000000000000B": {
                    "chance": 1.0,
                    "cooldown": [3.0, 5.0],
                    "per_team": true
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let stimulus = 0x0EE0_0000_0000_000B;
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, stimulus)
            .unwrap();
        let ctx = VoiceContext::default();
        let mut history = VoiceHistory::default();
        let mut rng = RecordingRng::new(0.5, 0); // wait = 4.0s

        // Team 0 speaker 10 triggers the callout at t = 10.0.
        assert!(
            history
                .select_for_catalog(&catalog, &opts, 10, Some(0), 10.0, &ctx, &mut rng)
                .is_some()
        );
        // Concurrent speaker 11 on team 0 is suppressed until t = 14.0.
        assert!(
            history
                .select_for_catalog(&catalog, &opts, 11, Some(0), 12.0, &ctx, &mut rng)
                .is_none()
        );
        // Speaker 20 on team 1 is NOT suppressed by team 0's cooldown.
        assert!(
            history
                .select_for_catalog(&catalog, &opts, 20, Some(1), 12.0, &ctx, &mut rng)
                .is_some()
        );
        // At t = 14.0 team 0 can speak again.
        assert!(
            history
                .select_for_catalog(&catalog, &opts, 11, Some(0), 14.0, &ctx, &mut rng)
                .is_some()
        );

        // Per-team policy with `team: None` falls back to per-speaker scoping.
        let mut unteamed = VoiceHistory::default();
        assert!(
            unteamed
                .select_for_catalog(&catalog, &opts, 30, None, 1.0, &ctx, &mut rng)
                .is_some()
        );
        assert!(
            unteamed
                .select_for_catalog(&catalog, &opts, 30, None, 2.0, &ctx, &mut rng)
                .is_none()
        );
        assert!(
            unteamed
                .select_for_catalog(&catalog, &opts, 31, None, 2.0, &ctx, &mut rng)
                .is_some()
        );
    }

    #[test]
    fn seeded_voice_rng_is_deterministic_and_policy_defaults_when_missing() {
        let mut a = SeededVoiceRng::new(42);
        let mut b = SeededVoiceRng::new(42);
        let mut c = SeededVoiceRng::new(43);
        let seq_a: Vec<(f64, usize)> = (0..10)
            .map(|_| (a.float_range(1.0, 5.0), a.int_range(0, 7)))
            .collect();
        let seq_b: Vec<(f64, usize)> = (0..10)
            .map(|_| (b.float_range(1.0, 5.0), b.int_range(0, 7)))
            .collect();
        let seq_c: Vec<(f64, usize)> = (0..10)
            .map(|_| (c.float_range(1.0, 5.0), c.int_range(0, 7)))
            .collect();
        assert_eq!(seq_a, seq_b);
        assert_ne!(seq_a, seq_c);

        let catalog: ActorVoiceCatalog = serde_json::from_str(
            r#"{
                "criteria": {},
                "heroes": {},
                "sets": {},
                "stimuli": {
                    "0x0EE000000000000B": { "chance": 0.25, "cooldown": [1.5, 3.0], "per_team": true }
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            catalog.stimulus_policy(0x0EE0_0000_0000_000B),
            StimulusPolicy {
                chance: 0.25,
                cooldown: [1.5, 3.0],
                per_team: true,
            }
        );
        assert_eq!(
            catalog.stimulus_policy(0x0EE0_0000_0000_0099),
            StimulusPolicy::default()
        );
    }

    #[test]
    fn two_deep_anti_repeat_applies_to_state_conditioned_lines() {
        let json = r#"{
            "criteria": {},
            "heroes": { "0x02E0000000000002": "0x0750000000000001" },
            "sets": {},
            "state_conditioned_sets": {
                "0x0750000000000001": {
                    "0x0EE000000000000B": [
                        { "guid": "0x0760000000000011", "weight": 1.0, "criterion": "0x191E000000000001" },
                        { "guid": "0x0760000000000012", "weight": 1.0, "criterion": "0x191E000000000001" },
                        { "guid": "0x0760000000000013", "weight": 1.0, "criterion": "0x191E000000000001" },
                        { "guid": "0x0760000000000014", "weight": 1.0, "criterion": "0x191E000000000001" }
                    ]
                }
            }
        }"#;
        let catalog: ActorVoiceCatalog = serde_json::from_str(json).unwrap();
        let opts = catalog
            .stimulus_options(0x02E0_0000_0000_0002, 0, 0x0EE0_0000_0000_000B)
            .unwrap();
        let ctx = VoiceContext {
            active_statescript_criteria: &[0x191E_0000_0000_0001],
            last_variant: Some(0x0760_0000_0000_0011),
            previous_variant: Some(0x0760_0000_0000_0012),
            ..VoiceContext::default()
        };
        assert_eq!(
            opts.choose_with_context(&ctx, &mut |_| 0),
            Some((0x0EE0_0000_0000_000B, 0x0760_0000_0000_0013))
        );
    }
}
