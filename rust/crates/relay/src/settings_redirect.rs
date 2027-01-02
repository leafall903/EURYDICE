//! Pure-Rust Win32 API settings redirection matcher and fail-closed launch gate
//! (`ow1Settings.ini` / `ow1UISettings.ini`).
//!
//! # Provenance & Comparison with OpenWatch
//!
//! Path-matching rules and API hook specifications are adapted from OpenWatch
//! (`OpenWatch Snapshot License 1.0`, commit `45b5c2ce`):
//! - `dll/settings_redirect.cpp`:
//!   - `kRules`: maps `Settings_v0.ini` -> `ow1Settings.ini` and
//!     `GUI_Settings2.ini` -> `ow1UISettings.ini` inside a `Settings` parent
//!     directory (matched ASCII case-insensitively with either `\` or `/`
//!     separators, preserving the caller's prefix and separator).
//!   - `MatchAndRewrite`: suffix-based rewrite requiring
//!     `<sep> "settings" <sep> <filename>` within `kPathCap` (1024) characters.
//!   - `MaybeRedirect` & `kSettingsHooks`: intercepts `CreateFileW`,
//!     `GetFileAttributesW`, `GetFileAttributesExW`, `MoveFileExW`, and
//!     `DeleteFileW` in `kernel32.dll`, leaving unrelated paths untouched.
//!   - `Install`: refuses duplicate installation and reports hook installation
//!     failures explicitly.
//!
//! EURYDICE comparison:
//! - `rust/crates/launcher/src/settings_ini.rs` currently sanitizes
//!   `Settings_v0.ini` `[Render.13]` via `sanitize_settings_ini_text`
//!   (`MIN_174_FPS = 30`, `MAX_174_FPS = 300`). That clamping remains the
//!   authoritative sanitizer and is applied to the isolated `ow1Settings.ini`
//!   copy so the shared `Settings_v0.ini` is left byte-for-byte unchanged.
//! - `rust/crates/relay/src/win_relay.rs` stays near the 1,500-line ceiling and
//!   contains only the Windows DLL/Win32 hook boundary; this module holds the
//!   portable, unit-testable matching logic and fail-closed redirect gate under
//!   `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

/// Parent directory segment required immediately before a redirected settings file.
pub const SETTINGS_PARENT_DIR: &str = "settings";

/// Maximum path length (in UTF-16 code units, including NUL terminator)
/// matching OpenWatch `kPathCap`.
pub const MAX_REDIRECT_PATH_UNITS: usize = 1024;

/// Environment variable that opts into fail-closed settings redirection.
pub const SETTINGS_REDIRECT_ENV: &str = "ORPHEUS_RELAY_SETTINGS_REDIRECT";

/// Win32 APIs intercepted by OpenWatch `kSettingsHooks`.
pub const REDIRECT_HOOK_APIS: [&str; 5] = [
    "CreateFileW",
    "GetFileAttributesW",
    "GetFileAttributesExW",
    "MoveFileExW",
    "DeleteFileW",
];

/// One filename redirection rule inside a `Settings` directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RedirectRule {
    pub from: &'static str,
    pub to: &'static str,
    pub label: &'static str,
}

/// Ordered redirection rules matching OpenWatch `kRules`.
pub const RULES: [RedirectRule; 2] = [
    RedirectRule {
        from: "Settings_v0.ini",
        to: "ow1Settings.ini",
        label: "ow1Settings.ini",
    },
    RedirectRule {
        from: "GUI_Settings2.ini",
        to: "ow1UISettings.ini",
        label: "ow1UISettings.ini",
    },
];

/// Result of matching and rewriting a settings path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RedirectMatch {
    pub rewritten: String,
    pub label: &'static str,
    pub rule: RedirectRule,
}

/// Whether Win32 settings redirection is explicitly requested for a launch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RedirectMode {
    Disabled,
    Enabled,
}

/// Parse `ORPHEUS_RELAY_SETTINGS_REDIRECT`.
///
/// Unset, empty, and unrecognized values default to [`RedirectMode::Disabled`]
/// so existing launches are unaffected until explicitly opted in.
pub fn parse_redirect_mode(raw: Option<&str>) -> RedirectMode {
    let Some(value) = raw else {
        return RedirectMode::Disabled;
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "enable" | "enabled" | "yes" | "strict" | "required" => {
            RedirectMode::Enabled
        }
        "" | "0" | "off" | "false" | "disable" | "disabled" | "no" | "none" => {
            RedirectMode::Disabled
        }
        _ => RedirectMode::Disabled,
    }
}

/// Failure modes for installing settings redirection hooks or running the
/// launch-time self-test.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RedirectError {
    AlreadyInstalled,
    HookInstallFailed { api: &'static str, code: u32 },
    SelfTestFailed { detail: &'static str },
}

impl fmt::Display for RedirectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyInstalled => f.write_str("settings redirection is already installed"),
            Self::HookInstallFailed { api, code } => {
                write!(
                    f,
                    "failed to install settings redirect hook {api} (error {code})"
                )
            }
            Self::SelfTestFailed { detail } => {
                write!(f, "settings redirection self-test failed: {detail}")
            }
        }
    }
}

impl Error for RedirectError {}

/// Outcome returned after all settings redirect hooks are installed and the
/// in-memory self-test passes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RedirectInstallReport {
    pub hooks_installed: usize,
    pub self_test_passed: bool,
}

#[inline]
const fn is_sep_byte(b: u8) -> bool {
    b == b'\\' || b == b'/'
}

#[inline]
const fn is_sep_u16(c: u16) -> bool {
    c == b'\\' as u16 || c == b'/' as u16
}

#[inline]
const fn ascii_lower_u16(c: u16) -> u16 {
    if c >= b'A' as u16 && c <= b'Z' as u16 {
        c - b'A' as u16 + b'a' as u16
    } else {
        c
    }
}

fn eq_ignore_ascii_case_u16(slice: &[u16], ascii_needle: &str) -> bool {
    let needle = ascii_needle.as_bytes();
    if slice.len() != needle.len() {
        return false;
    }
    slice
        .iter()
        .zip(needle.iter())
        .all(|(&a, &b)| ascii_lower_u16(a) == u16::from(b.to_ascii_lowercase()))
}

/// Match a UTF-8 path against [`RULES`] using OpenWatch's suffix contract
/// (`<sep> "settings" <sep> <filename>`, ASCII case-insensitive, `\` or `/`
/// separators) and rewrite only the final filename while preserving the caller
/// prefix and separator.
pub fn match_and_rewrite(path: &str) -> Option<RedirectMatch> {
    match_and_rewrite_with_cap(path, MAX_REDIRECT_PATH_UNITS)
}

/// Like [`match_and_rewrite`], enforcing a caller-supplied UTF-16 buffer cap
/// (including trailing NUL terminator) matching OpenWatch `cap`.
pub fn match_and_rewrite_with_cap(path: &str, max_units: usize) -> Option<RedirectMatch> {
    if max_units == 0 {
        return None;
    }
    let bytes = path.as_bytes();
    let parent_len = SETTINGS_PARENT_DIR.len();

    for rule in RULES {
        let from_len = rule.from.len();
        let need = 1 + parent_len + 1 + from_len;
        if bytes.len() < need {
            continue;
        }
        let name_pos = bytes.len() - from_len;
        if !path.is_char_boundary(name_pos) {
            continue;
        }
        if !bytes[name_pos..].eq_ignore_ascii_case(rule.from.as_bytes()) {
            continue;
        }
        if !is_sep_byte(bytes[name_pos - 1]) {
            continue;
        }
        let dir_pos = name_pos - 1 - parent_len;
        if !path.is_char_boundary(dir_pos) {
            continue;
        }
        if !bytes[dir_pos..name_pos - 1].eq_ignore_ascii_case(SETTINGS_PARENT_DIR.as_bytes()) {
            continue;
        }
        if !is_sep_byte(bytes[dir_pos - 1]) {
            continue;
        }
        let prefix = &path[..name_pos];
        let out_units = prefix.encode_utf16().count() + rule.to.encode_utf16().count();
        if out_units + 1 > max_units {
            return None;
        }
        let mut rewritten = String::with_capacity(name_pos + rule.to.len());
        rewritten.push_str(prefix);
        rewritten.push_str(rule.to);
        return Some(RedirectMatch {
            rewritten,
            label: rule.label,
            rule,
        });
    }
    None
}

/// UTF-16 code-unit variant mirroring OpenWatch `MatchAndRewrite` for Win32
/// `*W` API hooks, preserving arbitrary UTF-16 prefixes (including unpaired
/// surrogates) without modifying unrelated paths.
pub fn match_and_rewrite_utf16(path: &[u16], max_units: usize) -> Option<(Vec<u16>, &'static str)> {
    if max_units == 0 {
        return None;
    }
    let parent_len = SETTINGS_PARENT_DIR.len();
    for rule in RULES {
        let from_len = rule.from.len();
        let need = 1 + parent_len + 1 + from_len;
        if path.len() < need {
            continue;
        }
        let name_pos = path.len() - from_len;
        if !eq_ignore_ascii_case_u16(&path[name_pos..], rule.from) {
            continue;
        }
        if !is_sep_u16(path[name_pos - 1]) {
            continue;
        }
        let dir_pos = name_pos - 1 - parent_len;
        if !eq_ignore_ascii_case_u16(&path[dir_pos..name_pos - 1], SETTINGS_PARENT_DIR) {
            continue;
        }
        if !is_sep_u16(path[dir_pos - 1]) {
            continue;
        }
        let out_len = name_pos + rule.to.len();
        if out_len + 1 > max_units {
            return None;
        }
        let mut out = Vec::with_capacity(out_len);
        out.extend_from_slice(&path[..name_pos]);
        out.extend(rule.to.bytes().map(u16::from));
        return Some((out, rule.label));
    }
    None
}

/// Rewrite a settings path to its isolated OW1 sibling, returning `None` for
/// unrelated paths.
pub fn redirect_settings_path(path: &str) -> Option<String> {
    match_and_rewrite(path).map(|m| m.rewritten)
}

/// Return the isolated filename for a known settings basename, matched ASCII
/// case-insensitively.
pub fn isolated_settings_filename(original_name: &str) -> Option<&'static str> {
    RULES
        .iter()
        .find(|rule| rule.from.eq_ignore_ascii_case(original_name))
        .map(|rule| rule.to)
}

/// Compute the isolated sibling path for a `.../Settings/<name>` [`Path`],
/// returning `None` if the parent directory is not `Settings` (case-insensitive)
/// or the filename is not in [`RULES`].
pub fn isolated_settings_path(source: &Path) -> Option<PathBuf> {
    let file_name = source.file_name()?.to_str()?;
    let target_name = isolated_settings_filename(file_name)?;
    let parent = source.parent()?;
    let parent_name = parent.file_name()?.to_str()?;
    if !parent_name.eq_ignore_ascii_case(SETTINGS_PARENT_DIR) {
        return None;
    }
    Some(parent.join(target_name))
}

/// Verify all built-in rewrite rules behave deterministically and leave
/// unrelated paths untouched.
pub fn run_redirect_self_test() -> Result<(), RedirectError> {
    let v0_win = r"\Overwatch\Settings\Settings_v0.ini";
    let v0_expected = r"\Overwatch\Settings\ow1Settings.ini";
    let v0_actual = redirect_settings_path(v0_win);
    if v0_actual.as_deref() != Some(v0_expected) {
        return Err(RedirectError::SelfTestFailed {
            detail: "Settings_v0.ini rewrite mismatch",
        });
    }

    let ui_posix = "/Overwatch/settings/GUI_Settings2.ini";
    let ui_expected = "/Overwatch/settings/ow1UISettings.ini";
    let ui_actual = redirect_settings_path(ui_posix);
    if ui_actual.as_deref() != Some(ui_expected) {
        return Err(RedirectError::SelfTestFailed {
            detail: "GUI_Settings2.ini rewrite mismatch",
        });
    }

    let unrelated = r"\Overwatch\Logs\Overwatch.log";
    if redirect_settings_path(unrelated).is_some() {
        return Err(RedirectError::SelfTestFailed {
            detail: "unrelated path was unexpectedly redirected",
        });
    }
    Ok(())
}

/// Install all Win32 settings redirection hooks via `install_api` and run the
/// deterministic self-test. Fails closed on duplicate installation, any hook
/// error, or self-test failure.
pub fn install_settings_redirect_with<F>(
    already_installed: bool,
    mut install_api: F,
) -> Result<RedirectInstallReport, RedirectError>
where
    F: FnMut(&'static str) -> Result<(), u32>,
{
    if already_installed {
        return Err(RedirectError::AlreadyInstalled);
    }
    let mut installed = 0usize;
    for api in REDIRECT_HOOK_APIS {
        if let Err(code) = install_api(api) {
            return Err(RedirectError::HookInstallFailed { api, code });
        }
        installed += 1;
    }
    run_redirect_self_test()?;
    Ok(RedirectInstallReport {
        hooks_installed: installed,
        self_test_passed: true,
    })
}

/// Decide whether a launch must abort given the requested [`RedirectMode`] and
/// hook installation outcome.
pub fn evaluate_launch_gate(
    mode: RedirectMode,
    result: Result<RedirectInstallReport, RedirectError>,
) -> Result<Option<RedirectInstallReport>, RedirectError> {
    match mode {
        RedirectMode::Disabled => Ok(None),
        RedirectMode::Enabled => result.map(Some),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_case_insensitively_for_backslash_and_slash_separators() {
        let win = match_and_rewrite(r"D:\Docs\Overwatch\SETTINGS\sEtTiNgS_V0.INI")
            .expect("should match Windows mixed-case path");
        assert_eq!(win.rewritten, r"D:\Docs\Overwatch\SETTINGS\ow1Settings.ini");
        assert_eq!(win.label, "ow1Settings.ini");

        let posix =
            match_and_rewrite("/home/player/Documents/Overwatch/settings/gui_settings2.ini")
                .expect("should match POSIX lowercase path");
        assert_eq!(
            posix.rewritten,
            "/home/player/Documents/Overwatch/settings/ow1UISettings.ini"
        );
        assert_eq!(posix.label, "ow1UISettings.ini");

        let mixed = match_and_rewrite(r"D:\Docs\Overwatch/Settings\Settings_v0.ini")
            .expect("should match mixed separators");
        assert_eq!(
            mixed.rewritten,
            r"D:\Docs\Overwatch/Settings\ow1Settings.ini"
        );
    }

    #[test]
    fn ignores_unrelated_and_malformed_paths() {
        for path in [
            "",
            "Settings_v0.ini",
            r"Settings\Settings_v0.ini", // missing leading separator
            r"D:\Docs\Overwatch\OtherSettings\Settings_v0.ini",
            r"D:\Docs\Overwatch\Settings\Settings_v0.ini.bak",
            r"D:\Docs\Overwatch\Settings\ow1Settings.ini",
            r"D:\Docs\Overwatch\Logs\Overwatch.log",
            "/tmp/Settings/GUI_Settings.ini",
        ] {
            assert!(
                match_and_rewrite(path).is_none(),
                "expected no redirect for {path:?}"
            );
        }
    }

    #[test]
    fn enforces_utf16_buffer_cap_and_handles_utf16_slices() {
        let src = r"\Overwatch\Settings\Settings_v0.ini";
        let units: Vec<u16> = src.encode_utf16().collect();
        // Exact cap including NUL succeeds.
        let (out, label) =
            match_and_rewrite_utf16(&units, units.len() + 1).expect("exact cap should succeed");
        assert_eq!(label, "ow1Settings.ini");
        assert_eq!(
            String::from_utf16_lossy(&out),
            r"\Overwatch\Settings\ow1Settings.ini"
        );

        // One unit short fails cleanly without rewriting.
        assert!(match_and_rewrite_utf16(&units, units.len()).is_none());
        assert!(match_and_rewrite_with_cap(src, units.len()).is_none());
        assert!(match_and_rewrite_with_cap(src, 0).is_none());
    }

    #[test]
    fn isolated_settings_path_validates_parent_dir_and_filename() {
        let src = Path::new("/docs/Overwatch/Settings/Settings_v0.ini");
        assert_eq!(
            isolated_settings_path(src),
            Some(PathBuf::from("/docs/Overwatch/Settings/ow1Settings.ini"))
        );
        assert_eq!(
            isolated_settings_path(Path::new("/docs/Overwatch/settings/gui_settings2.ini")),
            Some(PathBuf::from("/docs/Overwatch/settings/ow1UISettings.ini"))
        );
        assert_eq!(
            isolated_settings_path(Path::new("/docs/Overwatch/Other/Settings_v0.ini")),
            None
        );
        assert_eq!(
            isolated_settings_path(Path::new("/docs/Overwatch/Settings/other.ini")),
            None
        );
    }

    #[test]
    fn hook_install_and_launch_gate_fail_closed_when_requested() {
        let mut seen = Vec::new();
        let ok = install_settings_redirect_with(false, |api| {
            seen.push(api);
            Ok(())
        });
        assert_eq!(
            ok,
            Ok(RedirectInstallReport {
                hooks_installed: 5,
                self_test_passed: true,
            })
        );
        assert_eq!(seen, REDIRECT_HOOK_APIS);

        let dup = install_settings_redirect_with(true, |_| Ok(()));
        assert_eq!(dup, Err(RedirectError::AlreadyInstalled));

        let failed = install_settings_redirect_with(false, |api| {
            if api == "MoveFileExW" { Err(5) } else { Ok(()) }
        });
        assert_eq!(
            failed,
            Err(RedirectError::HookInstallFailed {
                api: "MoveFileExW",
                code: 5,
            })
        );

        // Fail-closed when redirection is explicitly requested.
        assert!(evaluate_launch_gate(RedirectMode::Enabled, failed.clone()).is_err());
        assert!(evaluate_launch_gate(RedirectMode::Enabled, ok.clone()).is_ok());
        // Disabled mode does not abort launch.
        assert_eq!(
            evaluate_launch_gate(RedirectMode::Disabled, failed),
            Ok(None)
        );

        assert_eq!(parse_redirect_mode(None), RedirectMode::Disabled);
        assert_eq!(parse_redirect_mode(Some("0")), RedirectMode::Disabled);
        assert_eq!(parse_redirect_mode(Some("1")), RedirectMode::Enabled);
        assert_eq!(parse_redirect_mode(Some("strict")), RedirectMode::Enabled);
    }
}
