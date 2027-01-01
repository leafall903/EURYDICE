//! Cached derived asset pack with automatic code-hash (`DERIVATIONS_KEY`)
//! invalidation and cross-process atomic lockfile coordination (MSRV 1.85 safe).

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

use orpheus_casc::{BuildInfo, install_root};

use crate::{
    DERIVATIONS, Install, MANIFEST, NoopProgress, ProgressSink, Result, asset_error,
    build_incremental_with_progress,
    install::detect_preferred_locales,
    locate_client_program,
    state::{self, DerivedState},
};

/// Target retail build number.
pub const BUILD: &str = "104319";
/// Monotonic format version for documentation/changelogs.
pub const DERIVATIONS_VERSION: u32 = 5;
/// SHA-256 prefix over the library sources of `assets`, `casc`, and `stu`.
pub const DERIVATIONS_KEY: &str = env!("ORPHEUS_DERIVATIONS_KEY");
pub const STAMP: &str = "derived.txt";
const STALE_LOCK_AGE: Duration = Duration::from_secs(30 * 60);
const LOCK_ATTEMPTS: u32 = 600;
const LOCK_POLL: Duration = Duration::from_millis(100);

/// Result of ensuring a derived 104319 runtime pack is present and up to date.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackStatus {
    pub pack: PathBuf,
    pub locale: String,
    pub speech_locale: String,
    pub rebuilt: bool,
    pub updated_derivations: usize,
    pub total_derivations: usize,
}

/// Default per-user ORPHEUS data root (`%LOCALAPPDATA%\ORPHEUS` on Windows,
/// `$XDG_DATA_HOME/ORPHEUS` or `$HOME/.local/share/ORPHEUS` on Unix).
pub fn default_app_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            if !local.is_empty() {
                return Some(PathBuf::from(local).join("ORPHEUS"));
            }
        }
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("AppData")
                    .join("Local")
                    .join("ORPHEUS")
            })
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("ORPHEUS"));
            }
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("ORPHEUS")
            })
    }
}

/// Default cached 104319 runtime pack directory (`<app_dir>/runtime-104319`).
pub fn default_runtime_dir() -> Option<PathBuf> {
    default_app_dir().map(|dir| dir.join(format!("runtime-{BUILD}")))
}

/// Default persistent server state directory (`<app_dir>/state`).
pub fn default_state_dir() -> Option<PathBuf> {
    default_app_dir().map(|dir| dir.join("state"))
}

/// Resolve an Overwatch 1.74 installation root from an explicit path, environment
/// variables (`ORPHEUS_GAME_DIR`, `ORPHEUS_GAME_EXE`), or `<app_dir>/game_path.txt`.
pub fn discover_game_install(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        return normalize_install_candidate(path);
    }
    for key in ["ORPHEUS_GAME_DIR", "ORPHEUS_GAME_EXE"] {
        if let Some(val) = std::env::var_os(key) {
            if !val.is_empty() {
                if let Some(root) = normalize_install_candidate(Path::new(&val)) {
                    return Some(root);
                }
            }
        }
    }
    let saved = default_app_dir()?.join("game_path.txt");
    let raw = fs::read_to_string(saved).ok()?;
    let trimmed = raw.trim().trim_start_matches('\u{feff}').trim_matches('"');
    if trimmed.is_empty() {
        return None;
    }
    normalize_install_candidate(Path::new(trimmed))
}

/// Persist the resolved Overwatch executable path to `<app_dir>/game_path.txt`.
pub fn save_game_path(install_or_exe: &Path) -> io::Result<()> {
    let Some(app_dir) = default_app_dir() else {
        return Ok(());
    };
    fs::create_dir_all(&app_dir)?;
    let exe = locate_client_program(install_or_exe);
    let to_save = if exe.is_file() {
        exe
    } else {
        install_or_exe.to_path_buf()
    };
    fs::write(
        app_dir.join("game_path.txt"),
        format!("{}\n", to_save.display()),
    )
}

fn normalize_install_candidate(candidate: &Path) -> Option<PathBuf> {
    let base = if candidate.is_file() {
        candidate.parent()?
    } else {
        candidate
    };
    let root = install_root(base);
    if root.join(".build.info").is_file() || locate_client_program(root).is_file() {
        Some(root.to_path_buf())
    } else {
        None
    }
}

/// Ensure `<cache_root>/104319` is derived and up to date for `install`.
pub fn ensure(install: &Path, locale: &str, cache_root: &Path) -> Result<PathBuf> {
    let pack = cache_root.join(BUILD);
    ensure_pack(install, locale, &pack)?;
    Ok(pack)
}

/// Ensure `pack` is derived and matches the current install + code stamp.
pub fn ensure_pack(install: &Path, locale: &str, pack: &Path) -> Result<()> {
    ensure_pack_with_progress(install, locale, pack, &NoopProgress)
}

/// Ensure `pack` is derived with live progress reporting to `sink`.
pub fn ensure_pack_with_progress(
    install: &Path,
    locale: &str,
    pack: &Path,
    sink: &dyn ProgressSink,
) -> Result<()> {
    let normalized = normalize_install_candidate(install).unwrap_or_else(|| install.to_path_buf());
    let install = normalized.as_path();
    let expected = stamp(install, locale)?;
    let is_current = |dir: &Path, expected: &str| {
        dir.join(MANIFEST).is_file()
            && fs::read_to_string(dir.join(STAMP)).is_ok_and(|found| found == expected)
    };
    if is_current(pack, &expected) {
        return Ok(());
    }
    let (Some(parent), Some(name)) = (pack.parent(), pack.file_name()) else {
        return Err(asset_error(format!(
            "{} can't hold a derived pack",
            pack.display()
        )));
    };
    let name = name.to_string_lossy();
    fs::create_dir_all(parent)?;
    let _lock = LockGuard::acquire(parent.join(format!("{name}.lock")))?;
    let _ = recover_interrupted_cutover(parent, &name, pack)?;
    // The active installation can change while another process derives a pack.
    let expected = stamp(install, locale)?;
    if is_current(pack, &expected) {
        return Ok(());
    }
    let opened = Install::open(install, locale)?;
    let (version, key) = opened_build_identity(&opened)?;
    let expected = format_stamp(&version, &key, locale, locale);
    if let Some(prev_state) = state::load(pack).filter(|s| {
        s.is_compatible(
            &version,
            &key,
            opened.locale(),
            opened.speech_locale(),
            DERIVATIONS_VERSION,
        )
    }) {
        update_pack_incremental(&opened, pack, &version, &key, &prev_state, &expected, sink)?;
        return Ok(());
    }
    write_fresh_pack(
        &opened, parent, &name, pack, &version, &key, &expected, sink,
    )?;
    Ok(())
}

/// Ensure `pack` is derived and up to date for `install`, automatically resolving
/// readable text/speech locales and invalidating whenever `ORPHEUS_DERIVATIONS_KEY`
/// or the install's `.build.info` BuildKey changes.
pub fn ensure_pack_auto(
    install: &Path,
    preferred_locale: Option<&str>,
    pack: &Path,
) -> Result<PackStatus> {
    ensure_pack_auto_with_progress(install, preferred_locale, pack, &NoopProgress)
}

/// Same as [`ensure_pack_auto`], streaming live derivation progress to `sink`
/// whenever a rebuild is required.
pub fn ensure_pack_auto_with_progress(
    install: &Path,
    preferred_locale: Option<&str>,
    pack: &Path,
    sink: &dyn ProgressSink,
) -> Result<PackStatus> {
    let normalized = normalize_install_candidate(install).unwrap_or_else(|| install.to_path_buf());
    let install = normalized.as_path();
    let (version, key) = read_build_identity(install)?;
    if let Some((locale, speech_locale)) =
        matches_current_stamp(pack, &version, &key, preferred_locale)
    {
        return Ok(PackStatus {
            pack: pack.to_path_buf(),
            locale,
            speech_locale,
            rebuilt: false,
            updated_derivations: 0,
            total_derivations: DERIVATIONS.len(),
        });
    }
    let (Some(parent), Some(name)) = (pack.parent(), pack.file_name()) else {
        return Err(asset_error(format!(
            "{} can't hold a derived pack",
            pack.display()
        )));
    };
    let name = name.to_string_lossy();
    fs::create_dir_all(parent)?;
    let _lock = LockGuard::acquire(parent.join(format!("{name}.lock")))?;
    let _ = recover_interrupted_cutover(parent, &name, pack)?;
    let (version, key) = read_build_identity(install)?;
    if let Some((locale, speech_locale)) =
        matches_current_stamp(pack, &version, &key, preferred_locale)
    {
        return Ok(PackStatus {
            pack: pack.to_path_buf(),
            locale,
            speech_locale,
            rebuilt: false,
            updated_derivations: 0,
            total_derivations: DERIVATIONS.len(),
        });
    }
    let opened = match preferred_locale {
        Some(loc) => Install::open_resolved(install, loc, loc)?,
        None => {
            let (text, speech) = detect_preferred_locales();
            Install::open_resolved(install, &text, &speech)?
        }
    };
    let (version, key) = opened_build_identity(&opened)?;
    let expected = format_stamp(&version, &key, opened.locale(), opened.speech_locale());
    let updated_derivations = if let Some(prev_state) = state::load(pack).filter(|s| {
        s.is_compatible(
            &version,
            &key,
            opened.locale(),
            opened.speech_locale(),
            DERIVATIONS_VERSION,
        )
    }) {
        update_pack_incremental(&opened, pack, &version, &key, &prev_state, &expected, sink)?
    } else {
        write_fresh_pack(
            &opened, parent, &name, pack, &version, &key, &expected, sink,
        )?
    };
    Ok(PackStatus {
        pack: pack.to_path_buf(),
        locale: opened.locale().to_owned(),
        speech_locale: opened.speech_locale().to_owned(),
        rebuilt: true,
        updated_derivations,
        total_derivations: DERIVATIONS.len(),
    })
}

fn update_pack_incremental(
    opened: &Install,
    pack: &Path,
    version: &str,
    build_config: &str,
    prev_state: &DerivedState,
    expected_stamp: &str,
    sink: &dyn ProgressSink,
) -> Result<usize> {
    let summary = build_incremental_with_progress(opened, pack, Some(prev_state), false, sink)?;
    let new_state = DerivedState::new(
        version,
        build_config,
        opened.locale(),
        opened.speech_locale(),
        DERIVATIONS_VERSION,
        summary.derivation_records,
    );
    state::save_atomic(pack, &new_state)?;
    state::write_atomic_bytes(&pack.join(STAMP), expected_stamp.as_bytes())?;
    Ok(summary.updated_derivations.len())
}

#[allow(clippy::too_many_arguments)]
fn write_fresh_pack(
    opened: &Install,
    parent: &Path,
    name: &str,
    pack: &Path,
    version: &str,
    build_config: &str,
    expected_stamp: &str,
    sink: &dyn ProgressSink,
) -> Result<usize> {
    let prefix = format!("{name}.new.");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            remove_folder(&entry.path())?;
        }
    }
    let fresh = parent.join(format!("{prefix}{}", std::process::id()));
    fs::create_dir_all(&fresh)?;
    let summary = build_incremental_with_progress(opened, &fresh, None, true, sink)?;
    let new_state = DerivedState::new(
        version,
        build_config,
        opened.locale(),
        opened.speech_locale(),
        DERIVATIONS_VERSION,
        summary.derivation_records,
    );
    state::save_atomic(&fresh, &new_state)?;
    state::write_atomic_bytes(&fresh.join(STAMP), expected_stamp.as_bytes())?;
    commit_generation(parent, name, pack, &fresh, expected_stamp)?;
    Ok(summary.updated_derivations.len())
}

fn validate_staged_generation(staged: &Path, expected_stamp: &str) -> Result<()> {
    if state::load(staged).is_none() {
        return Err(asset_error(format!(
            "staged pack {} is missing a valid manifest",
            staged.display()
        )));
    }
    let found = fs::read_to_string(staged.join(STAMP)).map_err(|err| {
        asset_error(format!(
            "staged pack {} is missing {STAMP}: {err}",
            staged.display()
        ))
    })?;
    if found != expected_stamp {
        return Err(asset_error(format!(
            "staged pack {} stamp mismatch before cutover",
            staged.display()
        )));
    }
    Ok(())
}

fn recover_interrupted_cutover(parent: &Path, name: &str, pack: &Path) -> Result<bool> {
    if pack.exists() {
        return Ok(false);
    }
    let prefix = format!("{name}.prev.");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let candidate = entry.path();
        if candidate.is_dir()
            && state::load(&candidate).is_some()
            && candidate.join(STAMP).is_file()
        {
            fs::rename(&candidate, pack)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn commit_generation(
    parent: &Path,
    name: &str,
    pack: &Path,
    staged: &Path,
    expected_stamp: &str,
) -> Result<()> {
    commit_generation_with(parent, name, pack, staged, expected_stamp, |from, to| {
        fs::rename(from, to)
    })
}

fn commit_generation_with<F>(
    parent: &Path,
    name: &str,
    pack: &Path,
    staged: &Path,
    expected_stamp: &str,
    mut rename_fn: F,
) -> Result<()>
where
    F: FnMut(&Path, &Path) -> io::Result<()>,
{
    validate_staged_generation(staged, expected_stamp)?;
    let prev_prefix = format!("{name}.prev.");
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(&prev_prefix)
            && pack.exists()
        {
            remove_folder(&entry.path())?;
        }
    }
    let backup = if pack.exists() {
        let path = parent.join(format!("{prev_prefix}{}", std::process::id()));
        fs::rename(pack, &path)?;
        Some(path)
    } else {
        None
    };
    if let Err(err) = rename_fn(staged, pack) {
        if let Some(backup_path) = backup {
            if let Err(rollback_err) = fs::rename(&backup_path, pack) {
                return Err(asset_error(format!(
                    "pack cutover failed ({err}) and rollback failed ({rollback_err})"
                )));
            }
        }
        return Err(asset_error(format!(
            "pack cutover failed and previous generation was restored: {err}"
        )));
    }
    if let Some(backup_path) = backup {
        remove_folder(&backup_path)?;
    }
    Ok(())
}

/// Issue reported by the read-only pre-launch client identity check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ClientPreflightIssue {
    MissingExecutable,
    InvalidBuildIdentity(String),
    ArchitectureMismatch { machine: u16 },
}

/// Read-only report produced before launching a local client install.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientPreflightReport {
    pub executable: PathBuf,
    pub version: Option<String>,
    pub build_key: Option<String>,
    pub pe_machine: Option<u16>,
    pub issues: Vec<ClientPreflightIssue>,
}

impl ClientPreflightReport {
    /// Returns `true` when the executable, build identity, and architecture checks all pass.
    pub fn is_ok(&self) -> bool {
        self.issues.is_empty()
    }
}

fn read_pe_machine(path: &Path) -> Option<u16> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 0x40 || &bytes[0..2] != b"MZ" {
        return None;
    }
    let pe_offset = u32::from_le_bytes(bytes[0x3c..0x40].try_into().ok()?) as usize;
    let end = pe_offset.checked_add(6)?;
    if end > bytes.len() || &bytes[pe_offset..pe_offset + 4] != b"PE\0\0" {
        return None;
    }
    Some(u16::from_le_bytes(
        bytes[pe_offset + 4..pe_offset + 6].try_into().ok()?,
    ))
}

/// Run read-only path, build identity, and PE architecture checks on `install` without writing to disk.
pub fn check_client_preflight(install: &Path) -> ClientPreflightReport {
    const PE_MACHINE_AMD64: u16 = 0x8664;
    let executable = locate_client_program(install);
    let mut issues = Vec::new();
    let pe_machine = if executable.is_file() {
        let machine = read_pe_machine(&executable);
        if let Some(m) = machine {
            if m != PE_MACHINE_AMD64 {
                issues.push(ClientPreflightIssue::ArchitectureMismatch { machine: m });
            }
        }
        machine
    } else {
        issues.push(ClientPreflightIssue::MissingExecutable);
        None
    };
    let (version, build_key) = match read_build_identity(install) {
        Ok((v, k)) => (Some(v), Some(k)),
        Err(err) => {
            issues.push(ClientPreflightIssue::InvalidBuildIdentity(err.to_string()));
            (None, None)
        }
    };
    ClientPreflightReport {
        executable,
        version,
        build_key,
        pe_machine,
        issues,
    }
}

/// Check whether `pack/derived.txt` and `pack/manifest.json` already match the
/// current install and `ORPHEUS_DERIVATIONS_KEY`.
pub fn is_pack_current(
    install: &Path,
    preferred_locale: Option<&str>,
    pack: &Path,
) -> Result<bool> {
    let (version, key) = read_build_identity(install)?;
    Ok(matches_current_stamp(pack, &version, &key, preferred_locale).is_some())
}

/// Check whether an existing derived pack's `derived.txt` stamp matches the
/// current `DERIVATIONS_VERSION` and `DERIVATIONS_KEY`.
///
/// Returns `None` if `derived.txt` does not exist (e.g. hand-crafted synthetic
/// runtime fixtures), `Some(true)` if current, or `Some(false)` if stale.
pub fn check_derived_stamp_current(pack: &Path) -> Option<bool> {
    let found = fs::read_to_string(pack.join(STAMP)).ok()?;
    let mut found_derivations = None;
    let mut found_code = None;
    for line in found.lines() {
        if let Some(v) = line.strip_prefix("derivations ") {
            found_derivations = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("code ") {
            found_code = Some(v.trim());
        }
    }
    let expected_ver = DERIVATIONS_VERSION.to_string();
    Some(found_derivations == Some(expected_ver.as_str()) && found_code == Some(DERIVATIONS_KEY))
}

fn matches_current_stamp(
    pack: &Path,
    version: &str,
    key: &str,
    preferred_locale: Option<&str>,
) -> Option<(String, String)> {
    if !pack.join(MANIFEST).is_file() {
        return None;
    }
    let found = fs::read_to_string(pack.join(STAMP)).ok()?;
    let mut found_build = None;
    let mut found_config = None;
    let mut found_locale = None;
    let mut found_speech = None;
    let mut found_derivations = None;
    let mut found_code = None;
    for line in found.lines() {
        if let Some(v) = line.strip_prefix("build ") {
            if let Some(cfg) = v.strip_prefix("config ") {
                found_config = Some(cfg);
            } else {
                found_build = Some(v);
            }
        } else if let Some(v) = line.strip_prefix("locale ") {
            found_locale = Some(v);
        } else if let Some(v) = line.strip_prefix("speech_locale ") {
            found_speech = Some(v);
        } else if let Some(v) = line.strip_prefix("derivations ") {
            found_derivations = Some(v);
        } else if let Some(v) = line.strip_prefix("code ") {
            found_code = Some(v);
        }
    }
    let locale = found_locale?;
    let speech = found_speech.unwrap_or(locale);
    if found_build != Some(version)
        || found_config != Some(key)
        || found_derivations != Some(DERIVATIONS_VERSION.to_string().as_str())
        || found_code != Some(DERIVATIONS_KEY)
    {
        return None;
    }
    if let Some(wanted) = preferred_locale {
        if !locale.eq_ignore_ascii_case(wanted) {
            return None;
        }
    }
    Some((locale.to_owned(), speech.to_owned()))
}

/// Read the `(version, build_config_key)` identity from `<install>/.build.info`.
pub fn read_build_identity(install: &Path) -> Result<(String, String)> {
    let root = install_root(install);
    let info = BuildInfo::read(root)
        .map_err(|error| asset_error(format!("{}: {error}", root.display())))?;
    build_identity(&info)
}

/// Stamp the same row that supplied the opened CASC storage, even if an
/// installer has subsequently replaced the table on disk.
pub fn opened_build_identity(install: &Install) -> Result<(String, String)> {
    build_identity(install.game().storage().info())
}

fn build_identity(info: &BuildInfo) -> Result<(String, String)> {
    let key = info
        .get("BuildKey")
        .ok_or_else(|| asset_error(".build.info has no build key"))?;
    let version = info
        .get("Version")
        .ok_or_else(|| asset_error(".build.info has no version"))?;
    Ok((version.to_owned(), key.to_owned()))
}

/// Format the `derived.txt` stamp contents.
pub fn format_stamp(version: &str, key: &str, locale: &str, speech_locale: &str) -> String {
    if speech_locale == locale {
        format!(
            "build {version}\nbuild config {key}\nlocale {locale}\nderivations {DERIVATIONS_VERSION}\ncode {DERIVATIONS_KEY}\n"
        )
    } else {
        format!(
            "build {version}\nbuild config {key}\nlocale {locale}\nspeech_locale {speech_locale}\nderivations {DERIVATIONS_VERSION}\ncode {DERIVATIONS_KEY}\n"
        )
    }
}

/// Compute the stamp string tying a derived pack to the install build, locale,
/// and derivation library source hash.
pub fn stamp(install: &Path, locale: &str) -> Result<String> {
    let (version, key) = read_build_identity(install)?;
    Ok(format_stamp(&version, &key, locale, locale))
}

struct LockGuard {
    path: PathBuf,
}

impl LockGuard {
    fn acquire(path: PathBuf) -> Result<Self> {
        for _ in 0..LOCK_ATTEMPTS {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(mut file) => {
                    drop(writeln!(file, "pid={}", std::process::id()));
                    return Ok(Self { path });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if is_stale(&path) {
                        drop(fs::remove_file(&path));
                        continue;
                    }
                    thread::sleep(LOCK_POLL);
                }
                Err(error) => return Err(error.into()),
            }
        }
        Err(asset_error(format!(
            "timed out waiting for derivation lock {}",
            path.display()
        )))
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.path));
    }
}

fn is_stale(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    let Ok(modified) = metadata.modified() else {
        return false;
    };
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > STALE_LOCK_AGE)
}

fn remove_folder(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orpheus_casc::mini_install::MiniInstall;

    #[test]
    fn pack_identity_requires_retail_rows_and_the_complete_target_version() {
        let contract: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/retail-build-identity-v1.json"
        ))
        .unwrap();
        assert_eq!(contract["schema_version"], 1);
        assert_eq!(contract["case_id"], "retail-build-identity-v1");
        let input = &contract["input"];
        let expected = &contract["expected"];
        let version = expected["version"].as_str().unwrap();
        let key = expected["build_config"].as_str().unwrap();
        let root = tempfile::tempdir().unwrap();
        let retail = root.path().join("_retail_");
        let info = root.path().join(".build.info");
        let pack = root.path().join("pack");
        fs::create_dir(&pack).unwrap();
        fs::write(pack.join(MANIFEST), "{}").unwrap();
        let wanted = format_stamp(version, key, "zhCN", "zhCN");
        fs::write(pack.join(STAMP), &wanted).unwrap();

        for table in ["mixed", "legacy", "bad_first", "trailing_column"] {
            fs::write(&info, input[table].as_str().unwrap()).unwrap();
            assert_eq!(stamp(&retail, "zhCN").unwrap(), wanted);
            let status = ensure_pack_auto(&retail, Some("zhCN"), &pack).unwrap();
            assert!(!status.rebuilt);
            assert_eq!(status.locale, "zhCN");
            assert!(is_pack_current(&retail, Some("zhCN"), &pack).unwrap());
            assert!(!is_pack_current(&retail, Some("enUS"), &pack).unwrap());
        }

        let header = input["header"].as_str().unwrap();
        for row in input["rejected_rows"].as_array().unwrap() {
            let row = row.as_str().unwrap();
            fs::write(&info, format!("{header}\n{row}\n")).unwrap();
            let error = is_pack_current(&retail, None, &pack).unwrap_err();
            assert!(
                error.to_string().contains("no active retail build"),
                "{row}"
            );
        }
        let missing_key = input["missing_key"].as_str().unwrap();
        fs::write(&info, format!("{header}\n{missing_key}\n")).unwrap();
        let error = read_build_identity(&retail).unwrap_err();
        assert!(error.to_string().contains("no build key"));

        for other in input["rejected_versions"].as_array().unwrap() {
            let other = other.as_str().unwrap();
            fs::write(&info, format!("{header}\n1|{other}|{key}|pro\n")).unwrap();
            // Even a stamp matching the foreign installation cannot admit it.
            fs::write(pack.join(STAMP), format_stamp(other, key, "zhCN", "zhCN")).unwrap();
            let error = ensure_pack_auto(&retail, Some("zhCN"), &pack).unwrap_err();
            assert!(
                error.to_string().contains(&format!("requires {version}")),
                "{other}"
            );
            assert!(stamp(&retail, "zhCN").is_err());
        }
        for table in input["malformed_tables"].as_array().unwrap() {
            let raw = table[0].as_str().unwrap();
            fs::write(&info, raw).unwrap();
            fs::write(pack.join(STAMP), &wanted).unwrap();
            let error = ensure_pack_auto(&retail, None, &pack).unwrap_err();
            assert!(
                error.to_string().contains(table[1].as_str().unwrap()),
                "{error}"
            );
            assert!(ensure_pack(&retail, "zhCN", &pack).is_err());
            assert_eq!(fs::read_to_string(pack.join(STAMP)).unwrap(), wanted);
            assert!(!root.path().join("pack.lock").exists());
        }
    }

    #[test]
    fn opened_pack_identity_follows_the_selected_storage_row() {
        let root = tempfile::tempdir().unwrap();
        MiniInstall::default().write(root.path());
        let info = root.path().join(".build.info");
        let initial = read_build_identity(root.path()).unwrap();
        let table = fs::read_to_string(&info).unwrap();
        let (header, row) = table.split_once('\n').unwrap();
        let wrong = row.replace("1.74.0.0.104319", "2.0.0.0.104319");
        let missing = row.replace(&initial.1, "");
        fs::write(&info, format!("{header}\n{wrong}{missing}{row}")).unwrap();
        let opened = Install::open(root.path(), "enUS").unwrap();
        assert_eq!(opened_build_identity(&opened).unwrap(), initial);
        fs::write(&info, format!("{header}\n{wrong}")).unwrap();
        assert!(read_build_identity(root.path()).is_err());
        assert!(Install::open(root.path(), "enUS").is_err());
        assert_eq!(opened_build_identity(&opened).unwrap(), initial);
    }

    #[test]
    fn stamp_includes_build_key_locale_and_code_hash() {
        let root = tempfile::tempdir().unwrap();
        MiniInstall::default().write(root.path());
        let text = stamp(root.path(), "enUS").unwrap();
        assert!(text.contains("build 1.74.0.0.104319\n"));
        assert!(text.contains("locale enUS\n"));
        assert!(text.contains(&format!("code {DERIVATIONS_KEY}\n")));
        assert_eq!(DERIVATIONS_KEY.len(), 16);
    }

    #[test]
    fn lock_guard_creates_and_cleans_up_lockfile() {
        let root = tempfile::tempdir().unwrap();
        let lock_path = root.path().join("pack.lock");
        {
            let _guard = LockGuard::acquire(lock_path.clone()).unwrap();
            assert!(lock_path.is_file());
        }
        assert!(!lock_path.exists());
    }

    #[test]
    fn pack_stamp_validates_manifest_and_code_hash() {
        let root = tempfile::tempdir().unwrap();
        let install = root.path().join("ow");
        let pack = root.path().join("runtime-104319");
        MiniInstall::default().write(&install);
        fs::create_dir_all(&pack).unwrap();

        let expected = stamp(&install, "zhCN").unwrap();
        fs::write(pack.join(STAMP), &expected).unwrap();
        // Missing manifest.json must not count as current.
        assert!(!is_pack_current(&install, None, &pack).unwrap());

        fs::write(pack.join(MANIFEST), "{}").unwrap();
        assert!(is_pack_current(&install, None, &pack).unwrap());
        assert!(is_pack_current(&install, Some("zhCN"), &pack).unwrap());
        assert!(!is_pack_current(&install, Some("enUS"), &pack).unwrap());

        // Stale ORPHEUS_DERIVATIONS_KEY must invalidate the cached pack.
        let stale = expected.replace(DERIVATIONS_KEY, "0000000000000000");
        fs::write(pack.join(STAMP), stale).unwrap();
        assert!(!is_pack_current(&install, None, &pack).unwrap());
    }

    #[test]
    fn check_derived_stamp_current_handles_missing_stale_and_current() {
        let root = tempfile::tempdir().unwrap();
        let pack = root.path().join("runtime-104319");
        fs::create_dir_all(&pack).unwrap();

        // No derived.txt (synthetic/hand-crafted pack) -> None.
        assert_eq!(check_derived_stamp_current(&pack), None);

        // Stale derivations version -> Some(false).
        fs::write(
            pack.join(STAMP),
            format!("derivations 3\ncode {DERIVATIONS_KEY}\n"),
        )
        .unwrap();
        assert_eq!(check_derived_stamp_current(&pack), Some(false));

        // Stale code hash -> Some(false).
        fs::write(
            pack.join(STAMP),
            format!("derivations {DERIVATIONS_VERSION}\ncode 0000000000000000\n"),
        )
        .unwrap();
        assert_eq!(check_derived_stamp_current(&pack), Some(false));

        // Matching version and code hash -> Some(true).
        fs::write(
            pack.join(STAMP),
            format!("derivations {DERIVATIONS_VERSION}\ncode {DERIVATIONS_KEY}\n"),
        )
        .unwrap();
        assert_eq!(check_derived_stamp_current(&pack), Some(true));
    }

    #[test]
    fn pack_publish_fixture_validates_rolls_back_and_recovers_cutovers() {
        #[derive(serde::Deserialize)]
        struct Scenario {
            id: String,
            expect: String,
            live_version: Option<String>,
            staged_version: Option<String>,
            staged_stamp_mismatch: Option<bool>,
            inject_rename_error: Option<bool>,
            backup_version: Option<String>,
            backup_suffix: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            schema_version: u8,
            scenarios: Vec<Scenario>,
        }
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/pack-publish-v1.json"
        ))
        .expect("pack publish fixture");
        assert_eq!(fixture.schema_version, 1);

        let stamp_for = |ver: &str| {
            format!("version {ver}\ncode {DERIVATIONS_KEY}\nderivations {DERIVATIONS_VERSION}\n")
        };
        let write_gen = |dir: &Path, ver: &str, stamp: &str| {
            fs::create_dir_all(dir).unwrap();
            let st = DerivedState::new(
                ver,
                "0123456789abcdef0123456789abcdef",
                "enUS",
                "enUS",
                DERIVATIONS_VERSION,
                Default::default(),
            );
            state::save_atomic(dir, &st).unwrap();
            state::write_atomic_bytes(&dir.join(STAMP), stamp.as_bytes()).unwrap();
        };

        for scenario in fixture.scenarios {
            let root = tempfile::tempdir().unwrap();
            let name = "runtime-pack";
            let pack = root.path().join(name);
            let staged = root.path().join(format!("{name}.new.1"));
            match scenario.expect.as_str() {
                "committed" => {
                    let live = scenario.live_version.as_deref().unwrap();
                    let next = scenario.staged_version.as_deref().unwrap();
                    let next_stamp = stamp_for(next);
                    write_gen(&pack, live, &stamp_for(live));
                    write_gen(&staged, next, &next_stamp);
                    commit_generation(root.path(), name, &pack, &staged, &next_stamp)
                        .expect("normal cutover succeeds");
                    assert_eq!(fs::read_to_string(pack.join(STAMP)).unwrap(), next_stamp);
                    assert!(!staged.exists());
                }
                "kept_live" => {
                    let live = scenario.live_version.as_deref().unwrap();
                    let live_stamp = stamp_for(live);
                    write_gen(&pack, live, &live_stamp);
                    let bad_stamp = if scenario.staged_stamp_mismatch.unwrap_or(false) {
                        "version bad\n"
                    } else {
                        &live_stamp
                    };
                    write_gen(&staged, "bad", bad_stamp);
                    assert!(
                        commit_generation(root.path(), name, &pack, &staged, &stamp_for("gen2"))
                            .is_err(),
                        "{}",
                        scenario.id
                    );
                    assert_eq!(fs::read_to_string(pack.join(STAMP)).unwrap(), live_stamp);
                }
                "rolled_back" => {
                    let live = scenario.live_version.as_deref().unwrap();
                    let next = scenario.staged_version.as_deref().unwrap();
                    let live_stamp = stamp_for(live);
                    let next_stamp = stamp_for(next);
                    write_gen(&pack, live, &live_stamp);
                    write_gen(&staged, next, &next_stamp);
                    let fail = scenario.inject_rename_error.unwrap_or(false);
                    let res = commit_generation_with(
                        root.path(),
                        name,
                        &pack,
                        &staged,
                        &next_stamp,
                        |_, _| {
                            if fail {
                                Err(io::Error::other("simulated rename failure"))
                            } else {
                                Ok(())
                            }
                        },
                    );
                    assert!(res.is_err(), "{}", scenario.id);
                    assert!(pack.exists(), "live pack must be rolled back");
                    assert_eq!(fs::read_to_string(pack.join(STAMP)).unwrap(), live_stamp);
                }
                "recovered" => {
                    let backup_ver = scenario.backup_version.as_deref().unwrap();
                    let backup_stamp = stamp_for(backup_ver);
                    let backup = root.path().join(format!(
                        "{name}.{}",
                        scenario.backup_suffix.as_deref().unwrap()
                    ));
                    write_gen(&backup, backup_ver, &backup_stamp);
                    assert!(!pack.exists());
                    let recovered = recover_interrupted_cutover(root.path(), name, &pack).unwrap();
                    assert!(recovered, "{}", scenario.id);
                    assert_eq!(fs::read_to_string(pack.join(STAMP)).unwrap(), backup_stamp);
                }
                other => panic!("unexpected scenario expectation {other}"),
            }
        }
    }

    #[test]
    fn client_preflight_fixture_classifies_path_identity_and_architecture() {
        #[derive(serde::Deserialize)]
        struct Case {
            id: String,
            write_exe: bool,
            pe_machine: Option<u16>,
            version: String,
            build_key: String,
            expect_ok: bool,
            expect_issue: Option<String>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            schema_version: u8,
            cases: Vec<Case>,
        }
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../../../fixtures/behavior/client-preflight-v1.json"
        ))
        .expect("client preflight fixture");
        assert_eq!(fixture.schema_version, 1);

        let make_pe = |machine: u16| {
            let mut buf = vec![0u8; 0x50];
            buf[0..2].copy_from_slice(b"MZ");
            buf[0x3c..0x40].copy_from_slice(&0x40u32.to_le_bytes());
            buf[0x40..0x44].copy_from_slice(b"PE\0\0");
            buf[0x44..0x46].copy_from_slice(&machine.to_le_bytes());
            buf
        };

        for case in fixture.cases {
            let root = tempfile::tempdir().unwrap();
            let retail = root.path().join("_retail_");
            fs::create_dir_all(&retail).unwrap();
            let build_info = format!(
                "Branch!STRING:0|Active!DEC:1|Build Key!HEX:16|Version!STRING:0\n\
                 us|1|{}|{}\n",
                case.build_key, case.version
            );
            fs::write(root.path().join(".build.info"), build_info).unwrap();
            if case.write_exe {
                let machine = case.pe_machine.unwrap_or(0x8664);
                fs::write(retail.join("Overwatch.exe"), make_pe(machine)).unwrap();
            }
            let report = check_client_preflight(root.path());
            assert_eq!(report.is_ok(), case.expect_ok, "case {}", case.id);
            match case.expect_issue.as_deref() {
                None => assert!(report.issues.is_empty(), "case {}", case.id),
                Some("missing_executable") => assert!(
                    report
                        .issues
                        .contains(&ClientPreflightIssue::MissingExecutable),
                    "case {}: {:?}",
                    case.id,
                    report.issues
                ),
                Some("invalid_build_identity") => assert!(
                    report
                        .issues
                        .iter()
                        .any(|i| matches!(i, ClientPreflightIssue::InvalidBuildIdentity(_))),
                    "case {}: {:?}",
                    case.id,
                    report.issues
                ),
                Some("architecture_mismatch") => assert!(
                    report.issues.iter().any(|i| matches!(
                        i,
                        ClientPreflightIssue::ArchitectureMismatch { machine }
                            if Some(*machine) == case.pe_machine
                    )),
                    "case {}: {:?}",
                    case.id,
                    report.issues
                ),
                Some(other) => panic!("unexpected issue expectation {other}"),
            }
        }
    }
}
