//! Integration tests for the unified `orpheus` CLI
//! (`play` / `serve` / `host` / `join` / `doctor` / `check-runtime` / `script-query` / `test-affected`).

use std::process::Command;

use orpheus_casc::mini_install::MiniInstall;

fn orpheus_bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_orpheus"))
}

#[test]
fn version_flag_prints_synced_semver_and_git_build_revision() {
    let out = orpheus_bin().arg("--version").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let prefix = format!("orpheus {}", env!("ORPHEUS_BUILD_VERSION"));
    assert!(
        stdout.starts_with(&prefix),
        "expected stdout to start with `{prefix}`, got: {stdout}"
    );
    assert!(
        stdout.contains("+r"),
        "expected synchronized git build revision (`+r<count>.<sha>`), got: {stdout}"
    );
}

#[test]
fn unified_cli_help_lists_all_nine_subcommands() {
    let out = orpheus_bin().arg("--help").output().unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    for sub in [
        "play",
        "serve",
        "host",
        "join",
        "proton",
        "doctor",
        "check-runtime",
        "script-query",
        "test-affected",
    ] {
        assert!(stdout.contains(sub), "missing subcommand {sub} in --help");
        let sub_out = orpheus_bin().args([sub, "--help"]).output().unwrap();
        assert!(
            sub_out.status.success(),
            "`orpheus {sub} --help` failed: {}",
            String::from_utf8_lossy(&sub_out.stderr)
        );
    }
}

#[test]
fn check_runtime_rejects_empty_runtime_directory() {
    let empty = tempfile::tempdir().unwrap();
    let out = orpheus_bin()
        .args(["check-runtime", "--runtime"])
        .arg(empty.path())
        .env_remove("ORPHEUS_RUNTIME_DIR")
        .env_remove("ORPHEUS_GAME_DIR")
        .env_remove("ORPHEUS_GAME_EXE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("missing") || stderr.contains("runtime"),
        "unexpected stderr: {stderr}"
    );
}

#[test]
fn doctor_reports_valid_104319_install_and_missing_runtime() {
    let temp = tempfile::tempdir().unwrap();
    let install_dir = temp.path().join("Overwatch");
    let runtime_dir = temp.path().join("missing-runtime");
    MiniInstall::default().write(&install_dir);

    let out = orpheus_bin()
        .args(["doctor", "--game"])
        .arg(&install_dir)
        .arg("--runtime")
        .arg(&runtime_dir)
        .env_remove("ORPHEUS_RUNTIME_DIR")
        .env_remove("ORPHEUS_GAME_DIR")
        .env_remove("ORPHEUS_GAME_EXE")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("[OK]   Overwatch install:"),
        "expected [OK] install line, got:\n{stdout}"
    );
    assert!(
        stdout.contains("1.74.0.0.104319"),
        "expected 104319 build string, got:\n{stdout}"
    );
    assert!(
        stdout.contains("[FAIL] Runtime pack directory not found"),
        "expected missing runtime line, got:\n{stdout}"
    );
}

#[test]
fn doctor_and_play_reject_incomplete_installs_without_replacing_saved_paths() {
    let contract: serde_json::Value = serde_json::from_str(include_str!(
        "../../fixtures/behavior/retail-build-identity-v1.json"
    ))
    .unwrap();
    let input = &contract["input"];
    let temp = tempfile::tempdir().unwrap();
    let install = temp.path().join("install");
    let runtime = temp.path().join("runtime");
    let app = temp.path().join("ORPHEUS");
    std::fs::create_dir(&install).unwrap();
    std::fs::create_dir(&app).unwrap();
    let saved = app.join("game_path.txt");
    std::fs::write(&saved, "prior-install\n").unwrap();
    let info = install.join(".build.info");
    let invoke = |command: &str| {
        orpheus_bin()
            .args([command, "--game"])
            .arg(&install)
            .arg("--runtime")
            .arg(&runtime)
            .env("LOCALAPPDATA", temp.path())
            .env("XDG_DATA_HOME", temp.path())
            .env_remove("ORPHEUS_RUNTIME_DIR")
            .env_remove("ORPHEUS_GAME_DIR")
            .env_remove("ORPHEUS_GAME_EXE")
            .output()
            .unwrap()
    };
    std::fs::write(&info, input["bad_first"].as_str().unwrap()).unwrap();
    let doctor = invoke("doctor");
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("[OK]   Overwatch install:"));

    let malformed = &input["malformed_tables"][0];
    std::fs::write(&info, malformed[0].as_str().unwrap()).unwrap();
    let reason = malformed[1].as_str().unwrap();
    for command in ["doctor", "play"] {
        let out = invoke(command);
        assert!(!out.status.success());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stdout.contains(reason) || stderr.contains(reason),
            "{stdout}\n{stderr}"
        );
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "prior-install\n");
        assert!(!runtime.exists());
    }
}

#[test]
fn stage_progress_and_terminal_progress_emit_plain_lines_under_env_override() {
    use orpheus_assets::{ProgressEvent, RenderMode, StageProgress, TerminalProgress};
    assert_eq!(
        RenderMode::from_env_and_tty(Some("plain"), true),
        RenderMode::Plain
    );
    let term = TerminalProgress::with_mode(RenderMode::Plain);
    let mut out = Vec::new();
    term.render_to(
        &mut out,
        &ProgressEvent {
            step_index: 1,
            total_steps: 19,
            step_name: "client",
            sub_done: 0,
            sub_total: 1,
            detail: String::new(),
        },
    )
    .unwrap();
    term.finish_to(&mut out, "Derived 104319 runtime").unwrap();
    let stages = StageProgress::with_mode(4, RenderMode::Plain);
    stages
        .stage_to(&mut out, 1, "Checking / deriving 104319 runtime pack")
        .unwrap();
    stages
        .complete_to(&mut out, "Overwatch.exe running")
        .unwrap();
    let text = String::from_utf8(out).unwrap();
    assert!(text.contains("[1/19   0%] client"));
    assert!(text.contains("[done 100%] Derived 104319 runtime"));
    assert!(text.contains("[Stage 1/4   0%] Checking / deriving 104319 runtime pack"));
    assert!(text.contains("[Stage 4/4 100%] Overwatch.exe running"));
}

#[test]
fn host_dry_run_defaults_to_lan_unspecified_bind() {
    let out = orpheus_bin().args(["host", "--dry-run"]).output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("bind=0.0.0.0"), "stdout: {stdout}");
    assert!(stdout.contains("orpheus join"), "stdout: {stdout}");
}

#[test]
fn join_dry_run_resolves_target_host_port_and_locale() {
    let temp = tempfile::tempdir().unwrap();
    let install_dir = temp.path().join("Overwatch");
    MiniInstall::default().write(&install_dir);

    let out = orpheus_bin()
        .args(["join", "192.168.1.50:1119", "--rpc-port", "21125", "--game"])
        .arg(&install_dir)
        .args(["--locale", "zhCN", "--windowed", "--dry-run"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("--BNetServer=192.168.1.50:1119"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("--tank_Locale=zhCN"), "stdout: {stdout}");
    assert!(stdout.contains("--tank_NoFullScreen=1"), "stdout: {stdout}");
    assert!(
        stdout.contains("ORPHEUS_RELAY_HOST=192.168.1.50"),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("ORPHEUS_RELAY_RPC_PORT=21125"),
        "stdout: {stdout}"
    );
}

#[test]
fn test_affected_maps_changed_paths_through_workspace_dag() {
    let out = orpheus_bin()
        .args([
            "test-affected",
            "--files",
            "rust/crates/workshop/src/vm.rs,rust/crates/relay/src/gallery_policy.rs",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("orpheus-workshop"), "stdout: {stdout}");
    assert!(stdout.contains("orpheus-sim"), "stdout: {stdout}");
    assert!(stdout.contains("orpheus-relay"), "stdout: {stdout}");
    assert!(stdout.contains("-p orpheus"), "stdout: {stdout}");
    assert!(stdout.contains("--locked"), "stdout: {stdout}");
}

#[test]
fn test_affected_propagates_stu_macro_xtask_optional_fixture_and_lock() {
    let stu_out = orpheus_bin()
        .args(["test-affected", "--files", "rust/crates/stu/src/lib.rs"])
        .output()
        .unwrap();
    assert!(stu_out.status.success());
    let stu_stdout = String::from_utf8_lossy(&stu_out.stdout);
    for pkg in [
        "orpheus-stu",
        "orpheus-runtime",
        "orpheus-statescript",
        "orpheus-sim",
        "orpheus",
    ] {
        assert!(stu_stdout.contains(pkg), "missing {pkg} in: {stu_stdout}");
    }

    let macro_out = orpheus_bin()
        .args(["test-affected", "--files", "rust/crates/macro/src/lib.rs"])
        .output()
        .unwrap();
    assert!(macro_out.status.success());
    let macro_stdout = String::from_utf8_lossy(&macro_out.stdout);
    assert!(
        macro_stdout.contains("orpheus-macro"),
        "stdout: {macro_stdout}"
    );
    assert!(
        macro_stdout.contains("orpheus-wire"),
        "stdout: {macro_stdout}"
    );
    assert!(
        macro_stdout.contains("-p orpheus"),
        "stdout: {macro_stdout}"
    );

    let xtask_out = orpheus_bin()
        .args(["test-affected", "--files", "rust/xtask/src/main.rs"])
        .output()
        .unwrap();
    assert!(xtask_out.status.success());
    let xtask_stdout = String::from_utf8_lossy(&xtask_out.stdout);
    assert!(
        xtask_stdout.contains("Affected crates (1): xtask"),
        "stdout: {xtask_stdout}"
    );

    let lua_out = orpheus_bin()
        .args(["test-affected", "--files", "rust/crates/lua-mod/src/lib.rs"])
        .output()
        .unwrap();
    assert!(lua_out.status.success());
    let lua_stdout = String::from_utf8_lossy(&lua_out.stdout);
    assert!(
        lua_stdout.contains("orpheus-lua-mod"),
        "stdout: {lua_stdout}"
    );
    assert!(lua_stdout.contains("orpheus-sim"), "stdout: {lua_stdout}");
    assert!(lua_stdout.contains("-p orpheus"), "stdout: {lua_stdout}");

    let fixture_out = orpheus_bin()
        .args([
            "test-affected",
            "--files",
            "fixtures/behavior/gallery-preview-policy-v1.json",
        ])
        .output()
        .unwrap();
    assert!(fixture_out.status.success());
    let fixture_stdout = String::from_utf8_lossy(&fixture_out.stdout);
    assert!(
        fixture_stdout.contains("Affected crates (1): orpheus-relay"),
        "stdout: {fixture_stdout}"
    );

    let lock_out = orpheus_bin()
        .args(["test-affected", "--files", "Cargo.lock"])
        .output()
        .unwrap();
    assert!(lock_out.status.success());
    let lock_stdout = String::from_utf8_lossy(&lock_out.stdout);
    assert!(
        lock_stdout.contains("orpheus-macro"),
        "stdout: {lock_stdout}"
    );
    assert!(lock_stdout.contains("xtask"), "stdout: {lock_stdout}");
    assert!(
        lock_stdout.contains("orpheus-workshop"),
        "stdout: {lock_stdout}"
    );
}

#[test]
#[ignore = "tier:t3a-runtime: requires retail 104319 ORPHEUS_RUNTIME_DIR with data/game_graphs_174.json.gz"]
fn script_query_inspects_live_104319_graphs_and_heroes() {
    let runtime = std::env::var_os("ORPHEUS_RUNTIME_DIR")
        .expect("set ORPHEUS_RUNTIME_DIR to a derived 104319 runtime pack");
    let out = orpheus_bin()
        .args(["script-query", "--runtime"])
        .arg(&runtime)
        .args([
            "--hero",
            "Tracer",
            "--class",
            "STUStatescriptState",
            "--limit",
            "10",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Tracer"), "stdout: {stdout}");
    assert!(stdout.contains("STUStatescriptState"), "stdout: {stdout}");
}
