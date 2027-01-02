//! Live-configurable chat wordlist filter and account-name screening.
//!
//! Algorithm and switch semantics adapted from OpenWatch
//! `internal/lobby/handlers/chatwords.go`, `chatwordlist.go`, and `badnames.go`
//! (`LicenseRef-OpenWatch-Snapshot-1.0`, commit `45b5c2ce`).
//!
//! Operators adjust the block and profanity-star lists at runtime via
//! [`CHAT_BLOCK_SWITCH`] (`OW174_CHAT_BLOCK`) and [`CHAT_STAR_SWITCH`]
//! (`OW174_CHAT_STAR`) using comma- or whitespace-separated entries; prefixing
//! an entry with `-` removes the matching base entry. Updates take effect on
//! the next call without restarting the server.

use std::sync::RwLock;

/// Live switch that adds or removes (`-word`) entries from the blocked-word list.
pub const CHAT_BLOCK_SWITCH: &str = "OW174_CHAT_BLOCK";

/// Live switch that adds or removes (`-word`) entries from the starred-word list.
pub const CHAT_STAR_SWITCH: &str = "OW174_CHAT_STAR";

/// Notice sent privately to the sender when a line hits a blocked word.
pub const WORD_REFUSED_MSG: &str =
    "Your message was not sent: it contains a word that is not allowed on this server.";

/// Upper bound on runes processed by [`WordlistFilter::mask_text`] for room metadata.
pub const MAX_MASKED_RUNES: usize = 1024;

/// Retail `PPlayerProfanitySettingChoice::On` value (`0`).
/// `1` = HateSpeechOnly, `2` = Off.
pub const PROFANITY_CHOICE_ON: u64 = 0;

/// Mild base entries exempted from account-name rejection.
const NAME_EXEMPT_WORDS: &[&str] = &["hell", "damn*", "israel*", "isis", "loli"];

/// Styled Greek capitals permitted alongside Latin characters in display names.
const STYLED_GREEK: &str = "ΔΘΛΞΠΣΦΨΩ";

/// Base blocked entries (lines containing these are refused outright).
/// Operators extend or override entries live via [`CHAT_BLOCK_SWITCH`].
const BASE_BLOCKED_TEXT: &str = "\
    kys kill_yourself kill_urself neck_yourself hang_yourself end_yourself \
    drink_bleach go_kill_yourself slit_your_wrist* \
    sieg_heil* siegheil* mein_kampf meinkampf holohoax* \
    child_porn* childporn* csam kid_diddler* child_molest*";

/// Base starred entries (replaced with `*` for recipients with profanity filter On).
/// Operators extend or override entries live via [`CHAT_STAR_SWITCH`].
const BASE_STARRED_TEXT: &str = "\
    *fuck* fck* fuk* fuking* fvck* fcuk* motherf* mofo* stfu gtfo \
    *shit shits shitty shitter* shitting* shithead* bullshit* dipshit* \
    *bitch* biatch* asshol* asshat* asswipe* dumbass* jackass* \
    damn* dammit* goddam* hell crap craps crappy bullcrap \
    piss* douche* scumbag* turd turds";

/// Ordinary words spared when they overlap a blocked or starred entry.
const BASE_FINE_TEXT: &str = "\
    assess assessed assesses assessing assessment* \
    shell shellshello hello help helper* helps helped \
    misshit* scunthorpe* therapist*";

/// Entries matched anywhere inside an account name (substrings).
const BASE_INSIDE_TEXT: &str = "\
    *killyourself* *killurself* *hangyourself* *endyourself* *slityour* \
    *siegheil* *meinkampf* *childporn* *childmolest* \
    *shithead* *bullshit* *asshole* *motherf*";

/// Ordinary substrings spared from inside-name rejection.
const BASE_INSIDE_FINE_TEXT: &str = "\
    *scunthorpe* *therapist* *trappist*";

/// Result of filtering a single chat or whisper message line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FilterResult {
    /// The message may be delivered. `starred` has matched curse words replaced
    /// with `*`; `was_starred` is `true` if at least one character was masked.
    Allowed { starred: String, was_starred: bool },
    /// The message contains a blocked entry and must not be delivered.
    Blocked,
}

/// Live switch state for [`CHAT_BLOCK_SWITCH`] and [`CHAT_STAR_SWITCH`].
#[derive(Default)]
struct SwitchState {
    block: String,
    star: String,
}

/// Thread-safe store for runtime wordlist switches.
#[derive(Default)]
pub struct WordlistSwitches {
    state: RwLock<SwitchState>,
}

impl WordlistSwitches {
    /// Creates an empty switch store (base wordlists apply unchanged).
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads the current raw switch value for `name`.
    pub fn get(&self, name: &str) -> String {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        match name {
            CHAT_BLOCK_SWITCH => guard.block.clone(),
            CHAT_STAR_SWITCH => guard.star.clone(),
            _ => String::new(),
        }
    }

    /// Updates `name` immediately; takes effect on the next filter check.
    /// Returns `true` if `name` is a recognized wordlist switch.
    pub fn set(&self, name: &str, value: impl Into<String>) -> bool {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        match name {
            CHAT_BLOCK_SWITCH => {
                guard.block = value.into();
                true
            }
            CHAT_STAR_SWITCH => {
                guard.star = value.into();
                true
            }
            _ => false,
        }
    }

    /// Clears `name` back to the empty string (restoring the base list).
    /// Returns `true` if `name` is a recognized wordlist switch.
    pub fn clear(&self, name: &str) -> bool {
        self.set(name, String::new())
    }
}

/// Compiled pattern entry consisting of one or more phrase parts separated by `_`.
#[derive(Clone, Debug)]
struct WordEntry {
    text: String,
    parts: Vec<WordPart>,
}

#[derive(Clone, Debug)]
struct WordPart {
    letters: Vec<char>,
    any_front: bool,
    any_end: bool,
}

#[derive(Clone, Debug)]
struct ChatWord {
    letters: Vec<char>,
    from: usize,
    to: usize,
    run: isize,
}

/// Chat profanity filter and account-name screener with live switch overrides.
pub struct WordlistFilter {
    blocked: Vec<WordEntry>,
    starred: Vec<WordEntry>,
    fine: Vec<WordEntry>,
    inside: Vec<WordEntry>,
    inside_fine: Vec<WordEntry>,
    folded: Vec<WordEntry>,
    folded_fine: Vec<WordEntry>,
    switches: WordlistSwitches,
}

impl Default for WordlistFilter {
    fn default() -> Self {
        Self::new()
    }
}

impl WordlistFilter {
    /// Creates a filter loaded with the built-in base lists and empty live switches.
    pub fn new() -> Self {
        Self::with_lists(BASE_BLOCKED_TEXT, BASE_STARRED_TEXT, BASE_FINE_TEXT)
    }

    /// Creates a filter with explicit base lists (useful for tests and custom deployments).
    pub fn with_lists(blocked: &str, starred: &str, fine: &str) -> Self {
        let inside = parse_entries(BASE_INSIDE_TEXT);
        let inside_fine = parse_entries(BASE_INSIDE_FINE_TEXT);
        let folded = parse_entries(&fold_l(BASE_INSIDE_TEXT))
            .into_iter()
            .filter(|e| e.parts.first().is_some_and(|p| p.letters.len() >= 6))
            .collect();
        let folded_fine = parse_entries(&fold_l(BASE_INSIDE_FINE_TEXT));
        Self {
            blocked: parse_entries(blocked),
            starred: parse_entries(starred),
            fine: parse_entries(fine),
            inside,
            inside_fine,
            folded,
            folded_fine,
            switches: WordlistSwitches::new(),
        }
    }

    /// Updates a live switch (`OW174_CHAT_BLOCK` or `OW174_CHAT_STAR`).
    /// Changes apply immediately to subsequent calls without restart.
    pub fn set_switch(&self, name: &str, value: impl Into<String>) -> bool {
        self.switches.set(name, value)
    }

    /// Clears a live switch back to the base list.
    pub fn clear_switch(&self, name: &str) -> bool {
        self.switches.clear(name)
    }

    /// Returns the current value of a live switch.
    pub fn switch_value(&self, name: &str) -> String {
        self.switches.get(name)
    }

    /// Returns `true` if a player's profanity option value masks starred words.
    pub fn should_star_for_setting(choice: u64) -> bool {
        choice == PROFANITY_CHOICE_ON
    }

    /// Checks a chat or whisper line against the live blocked and starred lists.
    pub fn filter_line(&self, text: &str) -> FilterResult {
        let line: Vec<char> = text.chars().collect();
        let words = words_of(&line);
        let block = self.effective_list(&self.blocked, CHAT_BLOCK_SWITCH);
        let star = self.effective_list(&self.starred, CHAT_STAR_SWITCH);
        let mut shown = line.clone();
        let fine = ordinary_mask(&words, &self.fine);

        for (i, is_fine) in fine.iter().enumerate() {
            if *is_fine {
                continue;
            }
            if holds_word(&words, i, &block) {
                return FilterResult::Blocked;
            }
            star_word(&mut shown, &words, i, &star);
        }

        let was_starred = shown != line;
        FilterResult::Allowed {
            starred: shown.into_iter().collect(),
            was_starred,
        }
    }

    /// Masks both blocked and starred entries with `*` for room titles and descriptions.
    /// Input is truncated to [`MAX_MASKED_RUNES`] Unicode scalar values.
    pub fn mask_text(&self, text: &str) -> String {
        let mut shown: Vec<char> = text.chars().take(MAX_MASKED_RUNES).collect();
        let words = words_of(&shown);
        let fine = ordinary_mask(&words, &self.fine);
        let mut combined = self.effective_list(&self.blocked, CHAT_BLOCK_SWITCH);
        combined.extend(self.effective_list(&self.starred, CHAT_STAR_SWITCH));

        for (i, is_fine) in fine.iter().enumerate() {
            if !*is_fine {
                star_word(&mut shown, &words, i, &combined);
            }
        }
        shown.into_iter().collect()
    }

    /// Reports whether an account or display name mixes confusable scripts or
    /// contains a disallowed word from the live lists or inside-word list.
    pub fn is_bad_name(&self, name: &str) -> bool {
        if mixes_alphabets(name) {
            return true;
        }
        let plain = replace_plain_letters(name);
        if self.holds_inside(&replace_disguised(&plain), &self.inside, &self.inside_fine)
            || self.holds_inside(
                &fold_l(&plain.to_lowercase()),
                &self.folded,
                &self.folded_fine,
            )
        {
            return true;
        }

        let runes: Vec<char> = plain.chars().collect();
        let mut split = Vec::with_capacity(runes.len());
        let mut letters_only = Vec::with_capacity(runes.len());
        for (i, &r) in runes.iter().enumerate() {
            if i > 0
                && (r.is_ascii_digit() != runes[i - 1].is_ascii_digit()
                    || (r.is_uppercase() && runes[i - 1].is_lowercase()))
            {
                split.push(' ');
            }
            split.push(r);
            if !r.is_ascii_digit() {
                letters_only.push(r);
            }
        }

        let cap_words: Vec<ChatWord> = words_of(&capitals_apart(&runes))
            .into_iter()
            .filter(|w| w.letters.len() >= 3)
            .collect();
        let readings = [
            words_of(&runes),
            words_of(&split),
            words_of(&letters_only),
            cap_words,
        ];

        let mut lists = self.effective_list(&self.blocked, CHAT_BLOCK_SWITCH);
        lists.extend(self.effective_list(&self.starred, CHAT_STAR_SWITCH));
        lists.extend(self.inside.iter().cloned());
        lists.retain(|entry| !NAME_EXEMPT_WORDS.contains(&entry.text.as_str()));

        for words in &readings {
            let fine = ordinary_mask(words, &self.fine);
            let fine_inside = ordinary_mask(words, &self.inside_fine);
            for i in 0..words.len() {
                if !fine[i] && !fine_inside[i] && holds_word(words, i, &lists) {
                    return true;
                }
            }
        }
        false
    }

    fn effective_list(&self, base: &[WordEntry], switch_name: &str) -> Vec<WordEntry> {
        let raw = self.switches.get(switch_name);
        if raw.trim().is_empty() {
            return base.to_vec();
        }
        let mut list = base.to_vec();
        for entry in parse_entries(&raw) {
            if let Some(removed) = entry.text.strip_prefix('-') {
                let target = removed.trim_matches('*');
                list.retain(|have| have.text.trim_matches('*') != target);
            } else {
                list.push(entry);
            }
        }
        list
    }

    fn holds_inside(&self, name: &str, list: &[WordEntry], fine: &[WordEntry]) -> bool {
        let runes: Vec<char> = name.chars().collect();
        let words = words_of(&runes);
        let spared = ordinary_mask(&words, fine);
        let spared_chat = ordinary_mask(&words, &self.fine);
        for i in 0..words.len() {
            if !spared[i] && !spared_chat[i] && holds_word(&words, i, list) {
                return true;
            }
        }
        false
    }
}

fn lookalike_of(c: char) -> Option<char> {
    let mapped = match c {
        '@' | '4' | 'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'а' | 'α' => 'a',
        '8' | 'в' => 'b',
        'ç' | 'ć' | 'č' | 'с' => 'c',
        '3' | 'è' | 'é' | 'ê' | 'ë' | 'ē' | 'е' | 'ε' => 'e',
        '9' | 'ğ' => 'g',
        'н' => 'h',
        '1' | '!' | '|' | 'ì' | 'í' | 'î' | 'ï' | 'ī' | 'і' | 'ι' => 'i',
        'к' | 'κ' => 'k',
        'ł' | 'ľ' | 'ĺ' => 'l',
        'ñ' | 'ń' | 'η' => 'n',
        '0' | 'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'о' | 'ο' => 'o',
        'р' => 'p',
        '5' | '$' | 'ś' | 'š' | 'ş' | 'ѕ' | 'ß' => 's',
        '7' | '+' | 'т' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'υ' => 'u',
        'х' => 'x',
        'ý' | 'ÿ' | 'у' => 'y',
        'ż' | 'ź' | 'ž' => 'z',
        _ => return None,
    };
    Some(mapped)
}

/// Maps a character to its canonical lowercase letter (folding lookalikes and
/// full-width ASCII forms). Returns `(None, false)` for non-letter characters
/// that do not stand for a letter; `plain` is `true` for genuine Unicode letters.
fn letter_of(raw: char) -> (Option<char>, bool) {
    let code = raw as u32;
    let normalized = if code > 0xFF00 && code < 0xFF5F {
        char::from_u32(code - 0xFEE0).unwrap_or(raw)
    } else {
        raw
    };
    let lower = normalized.to_lowercase().next().unwrap_or(normalized);
    let plain = lower.is_alphabetic();
    if let Some(mapped) = lookalike_of(lower) {
        return (Some(mapped), plain);
    }
    if plain {
        (Some(lower), true)
    } else {
        (None, false)
    }
}

fn is_combining_or_format(c: char) -> bool {
    matches!(
        c,
        '\u{0300}'..='\u{036F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
    )
}

fn parse_entries(text: &str) -> Vec<WordEntry> {
    let mut out = Vec::new();
    for field in text.split(|c: char| c == ',' || c.is_whitespace()) {
        if field.is_empty() {
            continue;
        }
        let lower = field.to_lowercase();
        let mut parts = Vec::new();
        for raw_word in lower.split('_') {
            let (word, any_end) = match raw_word.strip_suffix('*') {
                Some(w) => (w, true),
                None => (raw_word, false),
            };
            let (word, any_front) = match word.strip_prefix('*') {
                Some(w) => (w, true),
                None => (word, false),
            };
            let mut letters = Vec::new();
            for c in word.chars() {
                if let (Some(letter), _) = letter_of(c) {
                    letters.push(letter);
                }
            }
            if !letters.is_empty() {
                parts.push(WordPart {
                    letters,
                    any_front,
                    any_end,
                });
            }
        }
        if !parts.is_empty() {
            out.push(WordEntry { text: lower, parts });
        }
    }
    out
}

fn is_number(word: &[char]) -> bool {
    let mut digits = 0usize;
    let mut letters = 0usize;
    for &c in word {
        if c.is_ascii_digit() && letters > 0 {
            return false;
        } else if c.is_ascii_digit() {
            digits += 1;
        } else if c.is_alphabetic() {
            letters += 1;
        }
    }
    (letters == 0 && digits > 0) || (letters <= 2 && digits > 1)
}

fn words_of(line: &[char]) -> Vec<ChatWord> {
    let mut out = Vec::new();
    let mut spaced = ChatWord {
        letters: Vec::new(),
        from: 0,
        to: 0,
        run: -1,
    };
    let mut spaced_text: Vec<char> = Vec::new();
    let mut runs = 0isize;

    let end_spaced = |out: &mut Vec<ChatWord>, spaced: &mut ChatWord, text: &mut Vec<char>| {
        if spaced.letters.len() > 2 && !is_number(text) {
            out.push(spaced.clone());
        }
        spaced.letters.clear();
        spaced.from = 0;
        spaced.to = 0;
        spaced.run = -1;
        text.clear();
    };

    let mut i = 0usize;
    while i < line.len() {
        if letter_of(line[i]).0.is_none() {
            i += 1;
            continue;
        }
        let from = i;
        let run_id = runs;
        runs += 1;
        let mut letters = Vec::new();
        let mut first: Option<(usize, usize)> = None;
        let mut last: Option<(usize, usize)> = None;

        while i < line.len() {
            let (maybe_letter, plain) = letter_of(line[i]);
            let Some(letter) = maybe_letter else {
                if is_combining_or_format(line[i]) {
                    i += 1;
                    continue;
                }
                break;
            };
            if plain {
                if first.is_none() {
                    first = Some((letters.len(), i));
                }
                last = Some((letters.len(), i));
            }
            letters.push(letter);
            i += 1;
        }

        let to = i;
        let number = is_number(&line[from..to]);
        let run_letters = if number { Vec::new() } else { letters.clone() };
        out.push(ChatWord {
            letters: run_letters,
            from,
            to,
            run: run_id,
        });

        if !number {
            if let (Some((f_idx, f_at)), Some((l_idx, l_at))) = (first, last) {
                if l_idx - f_idx + 1 < letters.len() {
                    out.push(ChatWord {
                        letters: letters[f_idx..=l_idx].to_vec(),
                        from: f_at,
                        to: l_at + 1,
                        run: run_id,
                    });
                }
            }
        }

        if letters.len() > 1 {
            end_spaced(&mut out, &mut spaced, &mut spaced_text);
            continue;
        }
        if spaced.letters.is_empty() {
            spaced.from = from;
        } else if from.saturating_sub(spaced.to) > 3 {
            end_spaced(&mut out, &mut spaced, &mut spaced_text);
            spaced.from = from;
        }
        spaced.letters.extend(letters);
        spaced_text.extend_from_slice(&line[from..to]);
        spaced.to = to;
        spaced.run = -1;
    }

    end_spaced(&mut out, &mut spaced, &mut spaced_text);
    out
}

impl WordPart {
    fn matches(&self, letters: &[char]) -> bool {
        for from in 0..letters.len() {
            if let Some(len) = self.length_in(&letters[from..]) {
                if self.any_end || from + len == letters.len() {
                    return true;
                }
            }
            if !self.any_front {
                break;
            }
        }
        false
    }

    fn length_in(&self, letters: &[char]) -> Option<usize> {
        let mut i = 0usize;
        let mut at = 0usize;
        while i < self.letters.len() {
            let letter = self.letters[i];
            let mut want = 1usize;
            while i + want < self.letters.len() && self.letters[i + want] == letter {
                want += 1;
            }
            let mut have = 0usize;
            while at + have < letters.len() && letters[at + have] == letter {
                have += 1;
            }
            if have < want {
                return None;
            }
            i += want;
            at += have;
        }
        Some(at)
    }
}

impl WordEntry {
    fn find(&self, words: &[ChatWord], start_idx: usize) -> Option<(usize, usize)> {
        let first = self.parts.first()?;
        let start = words.get(start_idx)?;
        if !first.matches(&start.letters) {
            return None;
        }
        let from = start.from;
        let mut to = start.to;
        if self.parts.len() > 1 && start.run < 0 {
            return None;
        }
        for (offset, part) in self.parts[1..].iter().enumerate() {
            let run = start.run + offset as isize + 1;
            let next = words
                .iter()
                .find(|w| w.run == run && part.matches(&w.letters))?;
            to = next.to;
        }
        Some((from, to))
    }
}

fn holds_word(words: &[ChatWord], idx: usize, list: &[WordEntry]) -> bool {
    list.iter().any(|entry| entry.find(words, idx).is_some())
}

fn ordinary_mask(words: &[ChatWord], fine: &[WordEntry]) -> Vec<bool> {
    let mut out = vec![false; words.len()];
    for i in 0..words.len() {
        for entry in fine {
            if let Some((from, to)) = entry.find(words, i) {
                for (k, word) in words.iter().enumerate() {
                    if word.from >= from && word.to <= to {
                        out[k] = true;
                    }
                }
            }
        }
    }
    out
}

fn star_word(shown: &mut [char], words: &[ChatWord], idx: usize, list: &[WordEntry]) {
    for entry in list {
        if let Some((from, to)) = entry.find(words, idx) {
            let end = to.min(shown.len());
            for slot in shown.iter_mut().take(end).skip(from) {
                *slot = '*';
            }
        }
    }
}

fn fold_l(text: &str) -> String {
    text.replace('l', "i")
}

fn replace_disguised(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'v' => 'u',
            'V' => 'U',
            '6' => 'g',
            other => other,
        })
        .collect()
}

fn replace_plain_letters(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            'Δ' | 'Λ' => 'A',
            'Σ' | 'Ξ' => 'E',
            'Θ' | 'Φ' | 'Ω' => 'O',
            'Π' => 'P',
            'Ψ' => 'Y',
            'ă' | 'ą' | 'ǎ' | 'ǟ' | 'ǡ' | 'ǻ' | 'ȁ' | 'ȃ' | 'ȧ' | 'ɑ' | 'ạ' | 'ả' | 'ấ' | 'ầ'
            | 'ẩ' | 'ẫ' | 'ậ' | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ' => 'a',
            'ĉ' | 'ċ' | 'ƈ' => 'c',
            'ď' | 'đ' | 'ɗ' | 'ɖ' | 'ḍ' => 'd',
            'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ɛ' | 'ǝ' | 'ə' | 'ẹ' | 'ẻ' | 'ẽ' | 'ế' | 'ề'
            | 'ể' | 'ễ' | 'ệ' => 'e',
            'ğ' | 'ĝ' | 'ġ' | 'ģ' | 'ǥ' | 'ǧ' | 'ǵ' | 'ɠ' | 'ɡ' | 'ḡ' => 'g',
            'ĥ' | 'ħ' | 'ȟ' | 'ḥ' => 'h',
            'ĩ' | 'ĭ' | 'į' | 'ǐ' | 'ǃ' | 'ǀ' | 'ɩ' | 'ɨ' | 'ỉ' | 'ị' => 'i',
            'ĵ' | 'ǰ' => 'j',
            'ķ' | 'ƙ' | 'ǩ' | 'ḳ' => 'k',
            'ļ' | 'ŀ' | 'Ɩ' => 'l',
            'ņ' | 'ň' | 'ŋ' | 'ǹ' | 'ɲ' | 'ƞ' | 'ṇ' => 'n',
            'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ǫ' | 'ǭ' | 'ǿ' | 'ȍ' | 'ȏ' | 'ȯ' | 'ọ' | 'ỏ' | 'ố' | 'ồ'
            | 'ổ' | 'ỗ' | 'ộ' | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ' => 'o',
            'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' | 'ṛ' => 'r',
            'ŝ' | 'ș' | 'ʂ' | 'ṣ' => 's',
            'ţ' | 'ť' | 'ŧ' | 'ƫ' | 'ƭ' | 'ț' | 'ṭ' => 't',
            'ũ' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ȕ' | 'ȗ' | 'ʉ' | 'ụ' | 'ủ' | 'ứ' | 'ừ'
            | 'ử' | 'ữ' | 'ự' => 'u',
            'ŵ' => 'w',
            'ŷ' | 'ƴ' | 'ȳ' | 'ỳ' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
            'ƶ' | 'ȥ' | 'ẓ' => 'z',
            other => other,
        })
        .collect()
}

fn is_cyrillic(c: char) -> bool {
    matches!(c, '\u{0400}'..='\u{052F}')
}

fn is_greek(c: char) -> bool {
    matches!(c, '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}')
}

fn mixes_alphabets(name: &str) -> bool {
    let has_latin = name.chars().any(|c| c.is_ascii_alphabetic());
    if !has_latin {
        return false;
    }
    name.chars()
        .any(|c| !STYLED_GREEK.contains(c) && (is_cyrillic(c) || is_greek(c)))
}

fn capitals_apart(name: &[char]) -> Vec<char> {
    let mut out = Vec::with_capacity(name.len());
    for (i, &r) in name.iter().enumerate() {
        if i > 0
            && r.is_uppercase()
            && (name[i - 1].is_lowercase() || (i + 1 < name.len() && name[i + 1].is_lowercase()))
        {
            out.push(' ');
        }
        out.push(r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_base_slurs_and_stars_profanity_with_lookalikes_and_spacing() {
        let filter = WordlistFilter::new();

        assert_eq!(
            filter.filter_line("gg wp everyone"),
            FilterResult::Allowed {
                starred: "gg wp everyone".to_owned(),
                was_starred: false,
            }
        );
        assert_eq!(
            filter.filter_line("go kill yourself"),
            FilterResult::Blocked
        );
        assert_eq!(filter.filter_line("k y s"), FilterResult::Blocked);

        let starred = filter.filter_line("what the fvck was that");
        assert_eq!(
            starred,
            FilterResult::Allowed {
                starred: "what the **** was that".to_owned(),
                was_starred: true,
            }
        );

        let repeated = filter.filter_line("shiiiit!");
        assert_eq!(
            repeated,
            FilterResult::Allowed {
                starred: "*******!".to_owned(),
                was_starred: true,
            }
        );
    }

    #[test]
    fn ordinary_allowlist_spares_benign_words() {
        let filter = WordlistFilter::new();
        assert_eq!(
            filter.filter_line("please assess the hello shell"),
            FilterResult::Allowed {
                starred: "please assess the hello shell".to_owned(),
                was_starred: false,
            }
        );
    }

    #[test]
    fn live_switches_update_block_and_star_lists_without_restart() {
        let filter = WordlistFilter::new();
        let sentinel = "bananabomb";

        // Initially allowed.
        assert_eq!(
            filter.filter_line(sentinel),
            FilterResult::Allowed {
                starred: sentinel.to_owned(),
                was_starred: false,
            }
        );

        // Live block switch takes effect immediately.
        assert!(filter.set_switch(CHAT_BLOCK_SWITCH, "bananabomb, lemon*"));
        assert_eq!(filter.filter_line("bananabomb"), FilterResult::Blocked);
        assert_eq!(filter.filter_line("lemonade"), FilterResult::Blocked);

        // Removing via `-word` lifts the block immediately.
        assert!(filter.set_switch(CHAT_BLOCK_SWITCH, "-kys, -lemon*"));
        assert_eq!(
            filter.filter_line("kys"),
            FilterResult::Allowed {
                starred: "kys".to_owned(),
                was_starred: false,
            }
        );
        assert_eq!(
            filter.filter_line("lemonade"),
            FilterResult::Allowed {
                starred: "lemonade".to_owned(),
                was_starred: false,
            }
        );

        // Live star switch adds and removes entries immediately.
        assert!(filter.set_switch(CHAT_STAR_SWITCH, "pineapple, -damn*"));
        assert_eq!(
            filter.filter_line("damn pineapple"),
            FilterResult::Allowed {
                starred: "damn *********".to_owned(),
                was_starred: true,
            }
        );

        // Clearing restores base behavior.
        assert!(filter.clear_switch(CHAT_BLOCK_SWITCH));
        assert!(filter.clear_switch(CHAT_STAR_SWITCH));
        assert_eq!(filter.filter_line("kys"), FilterResult::Blocked);
        assert!(!filter.set_switch("UNKNOWN_SWITCH", "foo"));
    }

    #[test]
    fn mask_text_masks_both_lists_and_bounds_length() {
        let filter = WordlistFilter::new();
        filter.set_switch(CHAT_BLOCK_SWITCH, "forbidden");
        assert_eq!(
            filter.mask_text("forbidden shit room"),
            "********* **** room"
        );

        let long = "a".repeat(MAX_MASKED_RUNES + 50);
        assert_eq!(filter.mask_text(&long).chars().count(), MAX_MASKED_RUNES);
    }

    #[test]
    fn bad_name_rejects_mixed_scripts_and_inside_words_but_allows_styled_greek() {
        let filter = WordlistFilter::new();

        assert!(filter.is_bad_name("Plаyer")); // Cyrillic 'а'
        assert!(filter.is_bad_name("xXshitheadXx"));
        assert!(filter.is_bad_name("BIGShitPlayer99"));
        assert!(!filter.is_bad_name("TeamΔ"));
        assert!(!filter.is_bad_name("Ωmega"));
        assert!(!filter.is_bad_name("HellFire")); // exempt mild word
        assert!(!filter.is_bad_name("Tracer99"));
    }

    #[test]
    fn profanity_choice_only_stars_when_on() {
        assert!(WordlistFilter::should_star_for_setting(0));
        assert!(!WordlistFilter::should_star_for_setting(1));
        assert!(!WordlistFilter::should_star_for_setting(2));
    }
}
