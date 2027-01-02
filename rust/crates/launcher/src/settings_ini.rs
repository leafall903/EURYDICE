//! Safe `Settings_v0.ini` `[Render.13]` sanitizer for Overwatch 1.74.
//!
//! Overwatch 2 shares `%USERPROFILE%\Documents\Overwatch\Settings\Settings_v0.ini`
//! and writes `FrameRateCap = "600"`. Overwatch 1.74 rejects values above `300`
//! on startup and silently falls back to 30 FPS. Before launching `Overwatch.exe`,
//! this module clamps any `FrameRateCap > 300` down to `300` and optionally
//! applies `--unlimited-fps` / `--max-fps <30..=300>`.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub const MIN_174_FPS: u16 = 30;
pub const MAX_174_FPS: u16 = 300;
pub const ISOLATED_SETTINGS_FILENAME: &str = "ow1Settings.ini";
pub const ISOLATED_UI_SETTINGS_FILENAME: &str = "ow1UISettings.ini";
pub const SETTINGS_REDIRECT_ENV: &str = "ORPHEUS_RELAY_SETTINGS_REDIRECT";

/// Resolve `%USERPROFILE%\Documents\Overwatch\Settings\Settings_v0.ini`.
pub fn default_settings_ini_path() -> Option<PathBuf> {
    let profile = env::var_os("USERPROFILE")?;
    if profile.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(profile)
            .join("Documents")
            .join("Overwatch")
            .join("Settings")
            .join("Settings_v0.ini"),
    )
}

/// Inspect `Settings_v0.ini` `[Render.13]` and return updated contents if any
/// setting needs clamping or overriding.
///
/// - Always clamps `FrameRateCap > 300` down to `300`.
/// - When `max_fps_override` is `Some(cap)`, sets `FrameRateCap`,
///   `UseCustomFrameRateLimit = "1"`, `LimitToRefresh = "0"`, and
///   `VerticalSyncEnabled = "0"`.
pub fn sanitize_settings_ini_text(raw: &str, max_fps_override: Option<u16>) -> Option<String> {
    let newline = if raw.contains("\r\n") { "\r\n" } else { "\n" };
    let without_bom = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut lines: Vec<String> = without_bom
        .split('\n')
        .map(|line| line.trim_end_matches('\r').to_owned())
        .collect();
    let had_trailing_newline = without_bom.ends_with('\n');
    if had_trailing_newline {
        lines.pop();
    }

    let section_start = lines.iter().position(|line| line.trim() == "[Render.13]")?;
    let section_end = lines[section_start + 1..]
        .iter()
        .position(|line| line.trim().starts_with('['))
        .map_or(lines.len(), |offset| section_start + 1 + offset);

    let mut changed = false;
    let override_cap = max_fps_override.map(|cap| cap.clamp(MIN_174_FPS, MAX_174_FPS));
    let mut saw_cap = false;
    let mut saw_custom = false;
    let mut saw_refresh = false;
    let mut saw_vsync = false;

    for line in &mut lines[section_start + 1..section_end] {
        let Some((key, val)) = parse_ini_kv(line) else {
            continue;
        };
        if key == "FrameRateCap" {
            saw_cap = true;
            if let Some(cap) = override_cap {
                let target = format!("{key} = \"{cap}\"");
                if line.trim() != target {
                    *line = target;
                    changed = true;
                }
            } else if let Ok(parsed) = val.parse::<u32>() {
                if parsed > u32::from(MAX_174_FPS) {
                    *line = format!("{key} = \"{MAX_174_FPS}\"");
                    changed = true;
                }
            }
        } else if let Some(_cap) = override_cap {
            let expected = match key {
                "UseCustomFrameRateLimit" => {
                    saw_custom = true;
                    Some("1")
                }
                "LimitToRefresh" => {
                    saw_refresh = true;
                    Some("0")
                }
                "VerticalSyncEnabled" => {
                    saw_vsync = true;
                    Some("0")
                }
                _ => None,
            };
            if let Some(want) = expected {
                let target = format!("{key} = \"{want}\"");
                if line.trim() != target {
                    *line = target;
                    changed = true;
                }
            }
        }
    }

    if let Some(cap) = override_cap {
        let mut insert_at = section_end;
        while insert_at > section_start + 1 && lines[insert_at - 1].trim().is_empty() {
            insert_at -= 1;
        }
        let mut additions = Vec::new();
        if !saw_cap {
            additions.push(format!("FrameRateCap = \"{cap}\""));
        }
        if !saw_custom {
            additions.push("UseCustomFrameRateLimit = \"1\"".to_owned());
        }
        if !saw_refresh {
            additions.push("LimitToRefresh = \"0\"".to_owned());
        }
        if !saw_vsync {
            additions.push("VerticalSyncEnabled = \"0\"".to_owned());
        }
        if !additions.is_empty() {
            lines.splice(insert_at..insert_at, additions);
            changed = true;
        }
    }

    if !changed {
        return None;
    }

    let mut out = lines.join(newline);
    if had_trailing_newline {
        out.push_str(newline);
    }
    Some(out)
}

fn parse_ini_kv(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with('#') {
        return None;
    }
    let (left, right) = trimmed.split_once('=')?;
    let key = left.trim();
    let val = right.trim().trim_matches('"');
    Some((key, val))
}

/// Read `path` if it exists, sanitize `[Render.13]`, and write back only when changed.
pub fn prepare_client_settings_ini(path: &Path, max_fps_override: Option<u16>) -> io::Result<bool> {
    if !path.is_file() {
        return Ok(false);
    }
    let bytes = fs::read(path)?;
    let raw = String::from_utf8_lossy(&bytes);
    let Some(updated) = sanitize_settings_ini_text(&raw, max_fps_override) else {
        return Ok(false);
    };
    fs::write(path, updated.as_bytes())?;
    Ok(true)
}

/// Resolve the isolated OW1 sibling path for a `.../Settings/<name>` file,
/// matching OpenWatch `dll/settings_redirect.cpp` `kRules` (`OpenWatch Snapshot
/// License 1.0`, commit `45b5c2ce`).
///
/// Returns `None` if the parent directory is not `Settings` (ASCII
/// case-insensitive) or the filename is not `Settings_v0.ini` /
/// `GUI_Settings2.ini`.
pub fn isolated_settings_ini_path(shared_path: &Path) -> Option<PathBuf> {
    let file_name = shared_path.file_name()?.to_str()?;
    let target = if file_name.eq_ignore_ascii_case("Settings_v0.ini") {
        ISOLATED_SETTINGS_FILENAME
    } else if file_name.eq_ignore_ascii_case("GUI_Settings2.ini") {
        ISOLATED_UI_SETTINGS_FILENAME
    } else {
        return None;
    };
    let parent = shared_path.parent()?;
    let parent_name = parent.file_name()?.to_str()?;
    if !parent_name.eq_ignore_ascii_case("settings") {
        return None;
    }
    Some(parent.join(target))
}

/// Resolve `%USERPROFILE%\Documents\Overwatch\Settings\ow1Settings.ini`.
pub fn default_isolated_settings_ini_path() -> Option<PathBuf> {
    let shared = default_settings_ini_path()?;
    isolated_settings_ini_path(&shared)
}

/// Return `true` when `ORPHEUS_RELAY_SETTINGS_REDIRECT` explicitly requests
/// fail-closed settings redirection.
pub fn settings_redirect_requested() -> bool {
    parse_settings_redirect_env(env::var(SETTINGS_REDIRECT_ENV).ok().as_deref())
}

/// Parse `ORPHEUS_RELAY_SETTINGS_REDIRECT` value.
pub fn parse_settings_redirect_env(raw: Option<&str>) -> bool {
    let Some(value) = raw else {
        return false;
    };
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true" | "enable" | "enabled" | "yes" | "strict" | "required"
    )
}

/// Prepare the isolated `ow1Settings.ini` copy without ever modifying the
/// shared `Settings_v0.ini` file.
///
/// - If `ow1Settings.ini` does not yet exist and `shared_path` exists, reads
///   `shared_path` read-only, runs [`sanitize_settings_ini_text`] (clamping
///   `MIN_174_FPS..=MAX_174_FPS`), and writes the result to `ow1Settings.ini`.
/// - If `ow1Settings.ini` already exists, sanitizes only `ow1Settings.ini` in
///   place without touching `shared_path`.
/// - Returns `Ok(None)` if `shared_path` is not a redirectable settings path or
///   neither file exists.
pub fn prepare_isolated_settings_ini(
    shared_path: &Path,
    max_fps_override: Option<u16>,
) -> io::Result<Option<PathBuf>> {
    let Some(isolated_path) = isolated_settings_ini_path(shared_path) else {
        return Ok(None);
    };
    if isolated_path.is_file() {
        let _changed = prepare_client_settings_ini(&isolated_path, max_fps_override)?;
        return Ok(Some(isolated_path));
    }
    if !shared_path.is_file() {
        return Ok(None);
    }
    let bytes = fs::read(shared_path)?;
    let raw = String::from_utf8_lossy(&bytes);
    if let Some(parent) = isolated_path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(updated) = sanitize_settings_ini_text(&raw, max_fps_override) {
        fs::write(&isolated_path, updated.as_bytes())?;
    } else {
        fs::write(&isolated_path, &bytes)?;
    }
    Ok(Some(isolated_path))
}

/// Prepare the isolated settings file with explicit fail-closed semantics when
/// `redirect_requested` is `true`: rejects non-redirectable paths and
/// propagates any I/O failure so the caller aborts launch cleanly.
pub fn prepare_isolated_settings_ini_fail_closed(
    shared_path: &Path,
    max_fps_override: Option<u16>,
    redirect_requested: bool,
) -> io::Result<Option<PathBuf>> {
    if !redirect_requested {
        let _changed = prepare_client_settings_ini(shared_path, max_fps_override)?;
        return Ok(None);
    }
    if isolated_settings_ini_path(shared_path).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "path is not a redirectable Overwatch settings file: {}",
                shared_path.display()
            ),
        ));
    }
    prepare_isolated_settings_ini(shared_path, max_fps_override)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamps_ow2_600_fps_cap_to_300_without_touching_valid_or_other_sections() {
        let raw = "\u{feff}[Cinematics.1]\r\nShowIntro = \"0\"\r\n\r\n[Render.13]\r\nFrameRateCap = \"600\"\r\nUseCustomFrameRateLimit = \"1\"\r\n\r\n[Sound.3]\r\nMasterVolume = \"80\"\r\n";
        let updated = sanitize_settings_ini_text(raw, None).expect("should clamp 600 -> 300");
        assert!(updated.contains("FrameRateCap = \"300\""));
        assert!(updated.contains("ShowIntro = \"0\""));
        assert!(updated.contains("MasterVolume = \"80\""));
        assert!(!updated.contains("600"));

        let valid = "[Render.13]\nFrameRateCap = \"144\"\n";
        assert!(sanitize_settings_ini_text(valid, None).is_none());
    }

    #[test]
    fn max_fps_override_updates_and_inserts_render_keys() {
        let raw = "[Render.13]\nFrameRateCap = \"60\"\nVerticalSyncEnabled = \"1\"\n\n[Sound.3]\n";
        let updated =
            sanitize_settings_ini_text(raw, Some(240)).expect("should update Render.13 keys");
        assert!(updated.contains("FrameRateCap = \"240\""));
        assert!(updated.contains("VerticalSyncEnabled = \"0\""));
        assert!(updated.contains("UseCustomFrameRateLimit = \"1\""));
        assert!(updated.contains("LimitToRefresh = \"0\""));
    }

    #[test]
    fn prepare_client_settings_ini_writes_file_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let ini = dir.path().join("Settings_v0.ini");
        assert!(!prepare_client_settings_ini(&ini, None).unwrap());

        fs::write(&ini, "[Render.13]\nFrameRateCap = \"600\"\n").unwrap();
        assert!(prepare_client_settings_ini(&ini, None).unwrap());
        let saved = fs::read_to_string(&ini).unwrap();
        assert_eq!(saved, "[Render.13]\nFrameRateCap = \"300\"\n");
        assert!(!prepare_client_settings_ini(&ini, None).unwrap());
    }

    fn sha256_hex(data: &[u8]) -> String {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut msg = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        msg.push(0x80);
        while (msg.len() % 64) != 56 {
            msg.push(0);
        }
        msg.extend_from_slice(&bit_len.to_be_bytes());
        for chunk in msg.chunks_exact(64) {
            let mut w = [0u32; 64];
            for (i, word) in chunk.chunks_exact(4).enumerate() {
                w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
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
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let temp1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let temp2 = s0.wrapping_add(maj);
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
        let mut out = String::with_capacity(64);
        for word in h {
            out.push_str(&format!("{word:08x}"));
        }
        out
    }

    #[test]
    fn shared_settings_ini_sha256_is_unchanged_after_isolated_copy_creation() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let dir = tempfile::tempdir().unwrap();
        let settings_dir = dir.path().join("Settings");
        fs::create_dir_all(&settings_dir).unwrap();
        let shared = settings_dir.join("Settings_v0.ini");
        let original = "[Render.13]\r\nFrameRateCap = \"600\"\r\n";
        fs::write(&shared, original).unwrap();
        let before_hash = sha256_hex(&fs::read(&shared).unwrap());

        let isolated = prepare_isolated_settings_ini(&shared, None)
            .unwrap()
            .expect("should create ow1Settings.ini");
        assert_eq!(isolated, settings_dir.join("ow1Settings.ini"));
        assert_eq!(
            fs::read_to_string(&isolated).unwrap(),
            "[Render.13]\r\nFrameRateCap = \"300\"\r\n"
        );

        let after_hash = sha256_hex(&fs::read(&shared).unwrap());
        assert_eq!(before_hash, after_hash);
    }

    #[test]
    fn isolated_settings_ini_path_and_fail_closed_guard() {
        assert_eq!(
            isolated_settings_ini_path(Path::new("/docs/Overwatch/SETTINGS/settings_v0.ini")),
            Some(PathBuf::from("/docs/Overwatch/SETTINGS/ow1Settings.ini"))
        );
        assert_eq!(
            isolated_settings_ini_path(Path::new("/docs/Overwatch/Settings/GUI_Settings2.ini")),
            Some(PathBuf::from("/docs/Overwatch/Settings/ow1UISettings.ini"))
        );
        assert_eq!(
            isolated_settings_ini_path(Path::new("/docs/Overwatch/Logs/Settings_v0.ini")),
            None
        );

        let err = prepare_isolated_settings_ini_fail_closed(
            Path::new("/docs/Overwatch/Logs/Settings_v0.ini"),
            None,
            true,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!parse_settings_redirect_env(None));
        assert!(parse_settings_redirect_env(Some("1")));
    }
}
