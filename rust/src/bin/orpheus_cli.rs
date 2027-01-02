//! Extended ORPHEUS CLI subcommands (`host`, `join`, `script-query`, `test-affected`).

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env,
    ffi::OsString,
    fs, io,
    net::Ipv4Addr,
    path::{Component, Path, PathBuf},
    process::Command,
};

use orpheus::{
    script_graph::GraphStore,
    server::{Server, ServerConfig, bind_host, bind_host_or_wildcard, validate_game_host},
};
use orpheus_assets::{
    cache::{default_state_dir, discover_game_install, save_game_path},
    locate_client_program,
};
use orpheus_launcher::{
    LaunchOptions, MAX_174_FPS, build_client_args, detect_tank_locale, find_existing_relay_dll,
    launch_and_inject_client,
};

use crate::{
    init_server_log_file, parse_max_fps, parse_port, print_server_banner, resolve_runtime_pack,
    run_interactive_loop, usage_error, validate_inspector_flags,
};

pub(crate) const HOST_USAGE: &str =
    "Usage: orpheus host [--game <ow1-dir-or-exe>] [--runtime <dir>] [--data-dir <dir>]
       [--locale <tag>] [--host <ipv4>] [--game-host <host>] [--lobby-port <port>] [--game-port <port>]
       [--stall-port <port>] [--rpc-port <port>] [--debug-port <port>] [--debug-control] [--gm-events]
       [--log-level <level>] [--workshop-script <ow-file>] [--mod-script <lua-file>] [--dry-run]

Dedicated LAN/host server launcher. Defaults --host to 0.0.0.0 so LAN players can
connect with `orpheus join <host-ip>:<stall-port>`.";

pub(crate) const JOIN_USAGE: &str =
    "Usage: orpheus join [<host>[:<stall-port>]] [--host <ipv4>] [--stall-port <port>]
       [--rpc-port <port>] [--lobby-port <port>] [--game <ow1-dir-or-exe>] [--relay-dll <dll>]
       [--locale <tag|auto|none>] [--region <XX>] [--windowed] [--unlimited-fps]
       [--max-fps <30..=300>] [--tournament] [--dry-run]

Connects a local Overwatch 1.74 client to a local or LAN ORPHEUS server using the
pure-Rust owwfd_relay.dll. Pass --dry-run to inspect resolved launch arguments
without spawning Overwatch.exe.";

pub(crate) const SCRIPT_QUERY_USAGE: &str =
    "Usage: orpheus script-query [--runtime <dir>] [--game <ow1-dir-or-exe>]
       [--graph <id-or-0xHEX>] [--class <STU-substring>] [--hero <name-or-guid>]
       [--limit <n>]

Queries retail 104319 StateScript graphs, nodes, and hero body bindings from
data/game_graphs_174.json.gz.";

pub(crate) const TEST_AFFECTED_USAGE: &str =
    "Usage: orpheus test-affected [--base <git-ref>] [--files <path1,path2,...>] [--run]

Maps modified files across the ORPHEUS Cargo workspace DAG to the minimal set of
affected crates. Prints the resulting `cargo test` command and executes it when
--run is supplied.";

pub(crate) fn cmd_host(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut config = ServerConfig::new(
        env::var_os("ORPHEUS_RUNTIME_DIR").map_or_else(PathBuf::new, PathBuf::from),
        PathBuf::new(),
    );
    config.host = Ipv4Addr::UNSPECIFIED;
    config.allow_wildcard_bind = true;
    let mut explicit_game: Option<PathBuf> = None;
    let mut locale: Option<String> = None;
    let mut dry_run = false;

    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{HOST_USAGE}");
            return Ok(());
        }
        if arg == "--debug-control" {
            config.debug_control = true;
            continue;
        }
        if arg == "--gm-events" {
            config.gm_events = true;
            continue;
        }
        if arg == "--dry-run" {
            dry_run = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| usage_error("missing option value", HOST_USAGE))?;
        match arg.to_str() {
            Some("--runtime") => config.runtime = PathBuf::from(value),
            Some("--game") => explicit_game = Some(PathBuf::from(value)),
            Some("--data-dir") => config.data = PathBuf::from(value),
            Some("--locale") => {
                locale = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --locale", HOST_USAGE))?,
                );
            }
            Some("--host") => {
                let raw = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --host", HOST_USAGE))?;
                config.host = bind_host_or_wildcard(&raw)
                    .map_err(|err| usage_error(&err.to_string(), HOST_USAGE))?;
            }
            Some("--game-host") => {
                let raw = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --game-host", HOST_USAGE))?;
                config.game_host = Some(
                    validate_game_host(&raw)
                        .map_err(|err| usage_error(&err.to_string(), HOST_USAGE))?,
                );
            }
            Some("--lobby-port") => config.lobby_port = parse_port(value, HOST_USAGE)?,
            Some("--game-port") => config.game_port = parse_port(value, HOST_USAGE)?,
            Some("--stall-port") => config.stall_port = parse_port(value, HOST_USAGE)?,
            Some("--rpc-port") => config.rpc_port = parse_port(value, HOST_USAGE)?,
            Some("--debug-port") => {
                config.debug_port = Some(parse_port(value, HOST_USAGE)?);
            }
            Some("--log-level") => {
                let raw = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --log-level", HOST_USAGE))?;
                let level = raw
                    .parse::<orpheus_core::log::LogLevel>()
                    .map_err(|msg| usage_error(&msg, HOST_USAGE))?;
                orpheus_core::log::set_log_level(level);
            }
            Some("--workshop-script") => config.workshop_script = Some(PathBuf::from(value)),
            Some("--mod-script") => {
                if !cfg!(feature = "lua-mods") {
                    return Err(usage_error(
                        "--mod-script requires a build with --features lua-mods",
                        HOST_USAGE,
                    ));
                }
                let path = PathBuf::from(value);
                if config.mod_script.is_none() {
                    config.mod_script = Some(path.clone());
                }
                config.mod_scripts.push(path);
            }
            _ => return Err(usage_error("unknown option", HOST_USAGE)),
        }
    }

    validate_inspector_flags(&config, HOST_USAGE)?;
    if dry_run {
        println!(
            "ORPHEUS host plan: bind={} game_host={} lobby={} game={} stall={} rpc={}",
            config.host,
            config.game_host.as_deref().unwrap_or("<auto>"),
            config.lobby_port,
            config.game_port,
            config.stall_port,
            config.rpc_port
        );
        println!(
            "Clients can join via: orpheus join <your-lan-ip>:{} --rpc-port {}",
            config.stall_port, config.rpc_port
        );
        return Ok(());
    }

    let auto_derived = resolve_runtime_pack(
        &mut config.runtime,
        explicit_game.as_deref(),
        locale.as_deref(),
        HOST_USAGE,
    )?;
    if config.data.as_os_str().is_empty() {
        if let Some(state) = default_state_dir() {
            config.data = state;
        } else if !auto_derived {
            return Err(usage_error("--data-dir is required", HOST_USAGE));
        }
    }
    let ai_script_configured = config.ai_script.is_some();
    let mod_script_configured = config.mod_script.is_some();
    let debug_control_enabled = config.debug_control;
    let gm_events_enabled = config.gm_events;
    let stall_port = config.stall_port;
    let rpc_port = config.rpc_port;
    init_server_log_file();
    let mut server = Server::start(config)?;
    print_server_banner(
        &server,
        debug_control_enabled,
        gm_events_enabled,
        ai_script_configured,
    )?;
    println!("LAN join command: orpheus join <your-lan-ip>:{stall_port} --rpc-port {rpc_port}");
    run_interactive_loop(&server, ai_script_configured, mod_script_configured)?;
    server.stop()
}

pub(crate) fn cmd_join(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut host = "127.0.0.1".to_owned();
    let mut stall_port: u16 = 1119;
    let mut rpc_port: u16 = 21119;
    let mut lobby_port: u16 = 3724;
    let mut explicit_game: Option<PathBuf> = None;
    let mut relay_dll: Option<PathBuf> = None;
    let mut locale: Option<String> = None;
    let mut region: Option<String> = None;
    let mut windowed = false;
    let mut max_fps: Option<u16> = None;
    let mut tournament = false;
    let mut dry_run = false;

    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{JOIN_USAGE}");
            return Ok(());
        }
        if arg == "--windowed" {
            windowed = true;
            continue;
        }
        if arg == "--unlimited-fps" {
            max_fps = Some(MAX_174_FPS);
            continue;
        }
        if arg == "--tournament" {
            tournament = true;
            continue;
        }
        if arg == "--dry-run" {
            dry_run = true;
            continue;
        }
        if let Some(s) = arg.to_str() {
            if !s.starts_with('-') {
                let (parsed_host, parsed_port) = parse_host_port(s, stall_port, JOIN_USAGE)?;
                host = parsed_host;
                stall_port = parsed_port;
                continue;
            }
        }
        let value = args
            .next()
            .ok_or_else(|| usage_error("missing option value", JOIN_USAGE))?;
        match arg.to_str() {
            Some("--host") => {
                let raw = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --host", JOIN_USAGE))?;
                let ip = bind_host(&raw).map_err(|e| usage_error(&e.to_string(), JOIN_USAGE))?;
                host = ip.to_string();
            }
            Some("--stall-port") => stall_port = parse_port(value, JOIN_USAGE)?,
            Some("--rpc-port") => rpc_port = parse_port(value, JOIN_USAGE)?,
            Some("--lobby-port") => lobby_port = parse_port(value, JOIN_USAGE)?,
            Some("--game") => explicit_game = Some(PathBuf::from(value)),
            Some("--relay-dll") => relay_dll = Some(PathBuf::from(value)),
            Some("--locale") => {
                locale = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --locale", JOIN_USAGE))?,
                );
            }
            Some("--region") => {
                region = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --region", JOIN_USAGE))?,
                );
            }
            Some("--max-fps") => max_fps = Some(parse_max_fps(value, JOIN_USAGE)?),
            _ => return Err(usage_error("unknown option", JOIN_USAGE)),
        }
    }

    let game_install = discover_game_install(explicit_game.as_deref()).ok_or_else(|| {
        usage_error(
            "Overwatch 1.74 installation not found; pass --game <Overwatch-1.74-dir>",
            JOIN_USAGE,
        )
    })?;
    let repo_root = env::current_dir()
        .ok()
        .filter(|dir| dir.join("relay").is_dir() || dir.join("rust/crates/relay").is_dir());
    let resolved_locale = detect_tank_locale(&game_install, locale.as_deref());

    let launch_opts = LaunchOptions {
        game_install: game_install.clone(),
        relay_dll: relay_dll.clone(),
        server_host: Some(host.clone()),
        stall_port,
        rpc_port,
        lobby_port: Some(lobby_port),
        locale: locale.clone(),
        region: region.clone(),
        windowed,
        max_fps,
        tournament,
        repo_root: repo_root.clone(),
    };

    if dry_run {
        let exe = locate_client_program(&game_install);
        let relay = find_existing_relay_dll(relay_dll.as_deref(), repo_root.as_deref());
        println!("ORPHEUS join dry-run:");
        println!("  exe: {}", exe.display());
        for arg in build_client_args(&launch_opts, resolved_locale.as_deref()) {
            println!("  arg: {arg}");
        }
        if let Some(fps) = max_fps {
            println!("  max_fps: {fps}");
        }
        println!("  env: ORPHEUS_RELAY_HOST={host}");
        println!("  env: ORPHEUS_RELAY_RPC_PORT={rpc_port}");
        println!(
            "  relay_dll: {}",
            relay
                .as_deref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<will build pure-Rust orpheus-relay on launch>".into())
        );
        return Ok(());
    }

    if let Err(err) = save_game_path(&game_install) {
        orpheus_core::log_warn!("cli", "failed to save game path: {err}");
    }
    let mut child = launch_and_inject_client(&launch_opts)?;
    println!(
        "Overwatch.exe (PID {}) launched targeting {host}:{stall_port} (RPC {rpc_port}).",
        child.id()
    );
    if let Err(err) = child.wait() {
        orpheus_core::log_warn!("cli", "failed waiting for child process: {err}");
    }
    Ok(())
}

fn parse_host_port(raw: &str, default_port: u16, usage: &str) -> io::Result<(String, u16)> {
    if let Some((h, p)) = raw.rsplit_once(':') {
        let ip = bind_host(h).map_err(|e| usage_error(&e.to_string(), usage))?;
        let port: u16 = p
            .parse()
            .map_err(|_| usage_error("invalid target port", usage))?;
        Ok((ip.to_string(), port))
    } else {
        let ip = bind_host(raw).map_err(|e| usage_error(&e.to_string(), usage))?;
        Ok((ip.to_string(), default_port))
    }
}

pub(crate) fn cmd_script_query(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut runtime = env::var_os("ORPHEUS_RUNTIME_DIR").map_or_else(PathBuf::new, PathBuf::from);
    let mut explicit_game: Option<PathBuf> = None;
    let mut graph_filter: Option<u32> = None;
    let mut class_filter: Option<String> = None;
    let mut hero_filter: Option<String> = None;
    let mut limit: usize = 50;

    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{SCRIPT_QUERY_USAGE}");
            return Ok(());
        }
        let value = args
            .next()
            .ok_or_else(|| usage_error("missing option value", SCRIPT_QUERY_USAGE))?;
        match arg.to_str() {
            Some("--runtime") => runtime = PathBuf::from(value),
            Some("--game") => explicit_game = Some(PathBuf::from(value)),
            Some("--graph") => {
                let text = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --graph", SCRIPT_QUERY_USAGE))?;
                graph_filter = Some(parse_graph_id(&text).ok_or_else(|| {
                    usage_error(
                        "invalid --graph (expected decimal or 0xHEX)",
                        SCRIPT_QUERY_USAGE,
                    )
                })?);
            }
            Some("--class") => {
                class_filter = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --class", SCRIPT_QUERY_USAGE))?,
                );
            }
            Some("--hero") => {
                hero_filter = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --hero", SCRIPT_QUERY_USAGE))?,
                );
            }
            Some("--limit") => {
                let text = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --limit", SCRIPT_QUERY_USAGE))?;
                limit = text
                    .parse()
                    .map_err(|_| usage_error("invalid --limit", SCRIPT_QUERY_USAGE))?;
            }
            _ => return Err(usage_error("unknown option", SCRIPT_QUERY_USAGE)),
        }
    }

    resolve_runtime_pack(
        &mut runtime,
        explicit_game.as_deref(),
        None,
        SCRIPT_QUERY_USAGE,
    )?;
    let graphs_path = runtime.join("data/game_graphs_174.json.gz");
    let store = GraphStore::load(&graphs_path)?;

    let mut hero_graphs: Option<BTreeSet<u32>> = None;
    if let Some(hero_query) = &hero_filter {
        let needle = hero_query.to_ascii_lowercase();
        let mut matched_graphs = BTreeSet::new();
        let mut matched_bodies = 0usize;
        for (&body_guid, body) in store.bodies() {
            let hero_guid_str = body.hero.as_deref().unwrap_or("");
            if body.name.to_ascii_lowercase().contains(&needle)
                || hero_guid_str.to_ascii_lowercase().contains(&needle)
                || format!("0x{body_guid:016x}").contains(&needle)
            {
                matched_bodies += 1;
                let mut gids = Vec::new();
                for binding in body.graphs.iter().chain(body.server_graphs.iter()) {
                    if let Some(g) = binding.graph {
                        matched_graphs.insert(g);
                        gids.push(format!("{g} (0x{g:04X})"));
                    }
                }
                println!(
                    "Body 0x{body_guid:016X} name={:?} hero={} graphs=[{}]",
                    body.name,
                    hero_guid_str,
                    gids.join(", ")
                );
            }
        }
        if matched_bodies == 0 {
            println!("No hero/body matched {hero_query:?}.");
        }
        hero_graphs = Some(matched_graphs);
    }

    if let Some(graph_id) = graph_filter {
        let Some(graph) = store.graph(graph_id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("graph {graph_id} (0x{graph_id:04X}) not found in store"),
            ));
        };
        println!(
            "Graph {graph_id} (0x0580{:012X}): {} nodes",
            graph_id,
            graph.nodes.len()
        );
        let needle = class_filter.as_deref().map(str::to_ascii_lowercase);
        let mut printed = 0usize;
        for node in &graph.nodes {
            if let Some(ref c) = needle {
                if !node.class.to_ascii_lowercase().contains(c) {
                    continue;
                }
            }
            if printed >= limit {
                println!("... (truncated at --limit {limit})");
                break;
            }
            let scope = if node.client_only {
                "client"
            } else if node.server_only {
                "server"
            } else {
                "shared"
            };
            println!(
                "  node {:>4} uid=0x{:08X} state={:?} [{}] {}",
                node.pos, node.uid, node.state, scope, node.class
            );
            printed += 1;
        }
        return Ok(());
    }

    if let Some(class_query) = &class_filter {
        let needle = class_query.to_ascii_lowercase();
        let mut printed = 0usize;
        for gid in store.graph_indexes() {
            if let Some(ref allowed) = hero_graphs {
                if !allowed.contains(&gid) {
                    continue;
                }
            }
            let Some(graph) = store.graph(gid) else {
                continue;
            };
            for node in &graph.nodes {
                if node.class.to_ascii_lowercase().contains(&needle) {
                    if printed >= limit {
                        println!("... (truncated at --limit {limit})");
                        return Ok(());
                    }
                    println!(
                        "graph {:>5} (0x{:04X}) node {:>4} {}",
                        gid, gid, node.pos, node.class
                    );
                    printed += 1;
                }
            }
        }
        println!("Matched {printed} node(s) for class filter {class_query:?}.");
        return Ok(());
    }

    if hero_filter.is_none() {
        let total_graphs = store.graph_indexes().count();
        println!(
            "GraphStore {}: {} graphs, {} bodies, {} missing.",
            graphs_path.display(),
            total_graphs,
            store.bodies().len(),
            store.missing().len()
        );
    }
    Ok(())
}

fn parse_graph_id(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        let full = u64::from_str_radix(hex, 16).ok()?;
        u32::try_from(full & 0x0000_FFFF_FFFF_FFFF).ok()
    } else {
        trimmed.parse::<u32>().ok()
    }
}

pub(crate) fn cmd_test_affected(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut base_ref: Option<String> = None;
    let mut explicit_files: Option<Vec<String>> = None;
    let mut run_tests = false;

    while let Some(arg) = args.next() {
        if arg == "--help" || arg == "-h" {
            println!("{TEST_AFFECTED_USAGE}");
            return Ok(());
        }
        if arg == "--run" {
            run_tests = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| usage_error("missing option value", TEST_AFFECTED_USAGE))?;
        match arg.to_str() {
            Some("--base") => {
                base_ref = Some(
                    value
                        .into_string()
                        .map_err(|_| usage_error("invalid --base", TEST_AFFECTED_USAGE))?,
                );
            }
            Some("--files") => {
                let raw = value
                    .into_string()
                    .map_err(|_| usage_error("invalid --files", TEST_AFFECTED_USAGE))?;
                explicit_files = Some(
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect(),
                );
            }
            _ => return Err(usage_error("unknown option", TEST_AFFECTED_USAGE)),
        }
    }

    let files = match explicit_files {
        Some(list) => list,
        None => collect_git_changed_files(base_ref.as_deref())?,
    };
    let affected = affected_crates_for_paths(&files)?;
    if affected.is_empty() {
        println!(
            "No workspace Rust crates affected by {} changed file(s).",
            files.len()
        );
        return Ok(());
    }

    let mut cargo_args = vec![
        "test".to_owned(),
        "--locked".to_owned(),
        "--profile".to_owned(),
        "playtest".to_owned(),
    ];
    for crate_name in &affected {
        cargo_args.push("-p".to_owned());
        cargo_args.push(crate_name.clone());
    }
    println!(
        "Affected crates ({}): {}",
        affected.len(),
        affected
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("Command: cargo {}", cargo_args.join(" "));

    if run_tests {
        let status = Command::new("cargo").args(&cargo_args).status()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "affected test run failed (exit {:?})",
                status.code()
            )));
        }
    }
    Ok(())
}

fn collect_git_changed_files(base_ref: Option<&str>) -> io::Result<Vec<String>> {
    let mut files = BTreeSet::new();
    let mut diff_cmd = Command::new("git");
    diff_cmd.args(["diff", "--name-only"]);
    if let Some(base) = base_ref {
        diff_cmd.arg(base);
    }
    let out = diff_cmd.output()?;
    if out.status.success() {
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                files.insert(trimmed.to_owned());
            }
        }
    }
    if base_ref.is_none() {
        let status_out = Command::new("git")
            .args(["status", "--porcelain"])
            .output()?;
        if status_out.status.success() {
            for line in String::from_utf8_lossy(&status_out.stdout).lines() {
                if let Some(path) = line.get(3..) {
                    let trimmed = path.trim();
                    if !trimmed.is_empty() {
                        files.insert(trimmed.to_owned());
                    }
                }
            }
        }
    }
    Ok(files.into_iter().collect())
}

/// Reverse dependency graph derived directly from workspace `Cargo.toml` manifests.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceDepGraph {
    pub(crate) packages: BTreeSet<String>,
    pub(crate) dir_to_pkg: BTreeMap<String, String>,
    pub(crate) reverse_edges: BTreeMap<String, BTreeSet<String>>,
    pub(crate) root_pkg: Option<String>,
}

impl WorkspaceDepGraph {
    /// Load workspace members and local path dependencies (normal, optional, dev, and build)
    /// directly from `<root>/Cargo.toml` and each member's `Cargo.toml`.
    pub(crate) fn from_workspace_root(root: &Path) -> io::Result<Self> {
        let root_manifest_path = root.join("Cargo.toml");
        let root_text = fs::read_to_string(&root_manifest_path).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("failed to read {}: {err}", root_manifest_path.display()),
            )
        })?;
        let root_meta = parse_manifest_metadata(&root_text);

        let mut packages = BTreeSet::new();
        let mut dir_to_pkg = BTreeMap::new();
        let mut local_deps: Vec<(String, String)> = Vec::new();
        let root_pkg = root_meta.name.clone();

        if let Some(name) = root_meta.name {
            packages.insert(name.clone());
            dir_to_pkg.insert(String::new(), name.clone());
            for dep_rel in root_meta.local_dep_paths {
                local_deps.push((name.clone(), normalize_joined_rel("", &dep_rel)));
            }
        }

        for member in root_meta.members {
            let member_norm = normalize_rel_dir(&member);
            let manifest_path = root.join(&member_norm).join("Cargo.toml");
            let text = fs::read_to_string(&manifest_path).map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("failed to read {}: {err}", manifest_path.display()),
                )
            })?;
            let meta = parse_manifest_metadata(&text);
            let Some(name) = meta.name else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("missing [package].name in {}", manifest_path.display()),
                ));
            };
            packages.insert(name.clone());
            dir_to_pkg.insert(member_norm.clone(), name.clone());
            for dep_rel in meta.local_dep_paths {
                local_deps.push((name.clone(), normalize_joined_rel(&member_norm, &dep_rel)));
            }
        }

        let mut reverse_edges: BTreeMap<String, BTreeSet<String>> = packages
            .iter()
            .map(|pkg| (pkg.clone(), BTreeSet::new()))
            .collect();
        for (pkg, target_dir) in local_deps {
            if let Some(dep_pkg) = dir_to_pkg.get(&target_dir) {
                if dep_pkg != &pkg {
                    reverse_edges
                        .entry(dep_pkg.clone())
                        .or_default()
                        .insert(pkg.clone());
                }
            }
        }

        Ok(Self {
            packages,
            dir_to_pkg,
            reverse_edges,
            root_pkg,
        })
    }

    pub(crate) fn reverse_closure(&self, seeds: BTreeSet<String>) -> BTreeSet<String> {
        let mut visited = BTreeSet::new();
        let mut queue: VecDeque<String> = seeds.into_iter().collect();
        while let Some(current) = queue.pop_front() {
            if !visited.insert(current.clone()) {
                continue;
            }
            if let Some(dependents) = self.reverse_edges.get(&current) {
                for dep in dependents {
                    if !visited.contains(dep) {
                        queue.push_back(dep.clone());
                    }
                }
            }
        }
        visited
    }

    fn package_for_member_path(&self, norm_path: &str) -> Option<&str> {
        self.dir_to_pkg
            .iter()
            .filter(|(dir, _)| !dir.is_empty())
            .filter(|(dir, _)| {
                norm_path == dir.as_str()
                    || norm_path
                        .strip_prefix(dir.as_str())
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .max_by_key(|(dir, _)| dir.len())
            .map(|(_, pkg)| pkg.as_str())
    }
}

#[derive(Default)]
struct ManifestMetadata {
    name: Option<String>,
    members: Vec<String>,
    local_dep_paths: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TomlSection {
    Workspace,
    Package,
    Deps,
    Other,
}

fn parse_manifest_metadata(text: &str) -> ManifestMetadata {
    let mut meta = ManifestMetadata::default();
    let mut section = TomlSection::Other;
    let mut in_members_array = false;

    for raw_line in text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if in_members_array {
            collect_quoted_strings(line, &mut meta.members);
            if line.contains(']') {
                in_members_array = false;
            }
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line.starts_with("[[") {
                section = TomlSection::Other;
                continue;
            }
            let header = line[1..line.len() - 1].trim();
            section = if header == "workspace" {
                TomlSection::Workspace
            } else if header == "package" {
                TomlSection::Package
            } else if is_dependency_section(header) {
                TomlSection::Deps
            } else {
                TomlSection::Other
            };
            continue;
        }

        match section {
            TomlSection::Package => {
                if meta.name.is_none() {
                    if let Some((key, val)) = line.split_once('=') {
                        if key.trim() == "name" {
                            meta.name = parse_quoted_string(val.trim());
                        }
                    }
                }
            }
            TomlSection::Workspace => {
                if let Some((key, val)) = line.split_once('=') {
                    if key.trim() == "members" {
                        let rhs = val.trim();
                        if rhs.starts_with('[') {
                            collect_quoted_strings(rhs, &mut meta.members);
                            if !rhs.contains(']') {
                                in_members_array = true;
                            }
                        }
                    }
                }
            }
            TomlSection::Deps => {
                if let Some(dep_path) = extract_local_dep_path(line) {
                    meta.local_dep_paths.push(dep_path);
                }
            }
            TomlSection::Other => {}
        }
    }

    meta
}

fn is_dependency_section(header: &str) -> bool {
    if header.starts_with("workspace.") {
        return false;
    }
    matches!(
        header,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    ) || header.ends_with(".dependencies")
        || header.ends_with(".dev-dependencies")
        || header.ends_with(".build-dependencies")
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"' {
            in_double = true;
        } else if ch == '\'' {
            in_single = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_quoted_string(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let quote = trimmed.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &trimmed[quote.len_utf8()..];
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars() {
        if quote == '"' && escaped {
            out.push(ch);
            escaped = false;
        } else if quote == '"' && ch == '\\' {
            escaped = true;
        } else if ch == quote {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn collect_quoted_strings(fragment: &str, out: &mut Vec<String>) {
    let mut chars = fragment.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        if ch == '"' || ch == '\'' {
            if let Some(val) = parse_quoted_string(&fragment[idx..]) {
                out.push(val);
            }
            let quote = ch;
            let mut escaped = false;
            for (_, inner) in chars.by_ref() {
                if quote == '"' && escaped {
                    escaped = false;
                } else if quote == '"' && inner == '\\' {
                    escaped = true;
                } else if inner == quote {
                    break;
                }
            }
        }
    }
}

fn extract_local_dep_path(line: &str) -> Option<String> {
    let (key, val) = line.split_once('=')?;
    let key = key.trim();
    let val = val.trim();
    if key.ends_with(".path") {
        return parse_quoted_string(val);
    }
    if val.starts_with('{') && val.ends_with('}') {
        let inner = &val[1..val.len() - 1];
        for entry in split_inline_table(inner) {
            if let Some((field, fval)) = entry.split_once('=') {
                if field.trim() == "path" {
                    return parse_quoted_string(fval.trim());
                }
            }
        }
    }
    None
}

fn split_inline_table(inner: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    let mut bracket_depth: usize = 0;
    for (idx, ch) in inner.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '[' | '{' => bracket_depth += 1,
                ']' | '}' => bracket_depth = bracket_depth.saturating_sub(1),
                ',' if bracket_depth == 0 => {
                    parts.push(&inner[start..idx]);
                    start = idx + 1;
                }
                _ => {}
            }
        }
    }
    parts.push(&inner[start..]);
    parts
}

fn normalize_rel_dir(raw: &str) -> String {
    let norm = raw.replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for comp in Path::new(&norm).components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                segments.pop();
            }
            Component::Normal(s) => {
                if let Some(text) = s.to_str() {
                    segments.push(text);
                }
            }
            Component::Prefix(_) | Component::RootDir => {}
        }
    }
    segments.join("/")
}

fn normalize_joined_rel(base_dir: &str, rel: &str) -> String {
    if base_dir.is_empty() {
        normalize_rel_dir(rel)
    } else {
        normalize_rel_dir(&format!("{base_dir}/{rel}"))
    }
}

/// Map changed repository paths through the ORPHEUS Cargo workspace DAG to the
/// transitive closure of affected workspace crate names.
pub(crate) fn affected_crates_for_paths(paths: &[String]) -> io::Result<BTreeSet<String>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    affected_crates_for_paths_in(root, paths)
}

/// Map changed repository paths through the workspace DAG rooted at `root`.
pub(crate) fn affected_crates_for_paths_in(
    root: &Path,
    paths: &[String],
) -> io::Result<BTreeSet<String>> {
    let graph = WorkspaceDepGraph::from_workspace_root(root)?;
    let mut seeds = BTreeSet::new();
    for raw in paths {
        let mut norm = raw.replace('\\', "/");
        while let Some(stripped) = norm.strip_prefix("./") {
            norm = stripped.to_owned();
        }
        if norm == "Cargo.toml" || norm == "Cargo.lock" {
            seeds.extend(graph.packages.iter().cloned());
            continue;
        }
        if let Some(pkg) = graph.package_for_member_path(&norm) {
            seeds.insert(pkg.to_owned());
        } else if norm.starts_with("rust/crates/") {
            // Conservative fallback when a directory under rust/crates/ is unknown.
            seeds.extend(graph.packages.iter().cloned());
        } else if norm.starts_with("rust/") || norm.starts_with("fixtures/behavior/gallery-preview")
        {
            if norm.contains("gallery-preview-policy") {
                seeds.insert("orpheus-relay".to_owned());
            }
            if norm.starts_with("rust/") {
                if let Some(root_pkg) = &graph.root_pkg {
                    seeds.insert(root_pkg.clone());
                }
            }
        } else if Path::new(&norm).extension().is_some_and(|e| e == "rs") {
            if let Some(root_pkg) = &graph.root_pkg {
                seeds.insert(root_pkg.clone());
            }
        }
    }
    Ok(graph.reverse_closure(seeds))
}

pub(crate) fn cmd_dump_repro(args: impl IntoIterator<Item = std::ffi::OsString>) -> io::Result<()> {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let mut port: u16 = 3726;
    let mut note: Option<String> = None;
    let mut out_path: Option<String> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.to_str() {
            Some("--port") => {
                let val = iter.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --port value")
                })?;
                port = val.to_string_lossy().parse::<u16>().map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("invalid --port: {e}"))
                })?;
            }
            Some("--note") => {
                let val = iter.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --note value")
                })?;
                note = Some(val.to_string_lossy().into_owned());
            }
            Some("--out") => {
                let val = iter.next().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "missing --out value")
                })?;
                out_path = Some(val.to_string_lossy().into_owned());
            }
            Some("-h" | "--help") => {
                println!(
                    "Usage: orpheus dump-repro [--port <3726>] [--note <text>] [--out <file>]"
                );
                return Ok(());
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown dump-repro argument {other:?}"),
                ));
            }
        }
    }
    let body = match note {
        Some(n) => {
            serde_json::to_string(&serde_json::json!({ "note": n })).map_err(io::Error::other)?
        }
        None => "{}".to_owned(),
    };
    let addr = format!("127.0.0.1:{port}");
    let mut stream = TcpStream::connect(&addr)?;
    write!(
        stream,
        "POST /debug/dump-repro HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp)?;
    let (head, json_body) = resp
        .split_once("\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP response"))?;
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        let status = head.lines().next().unwrap_or("HTTP error");
        return Err(io::Error::other(format!("dump-repro failed: {status}")));
    }
    if let Some(path) = out_path {
        std::fs::write(&path, json_body)?;
        println!("Saved repro snapshot ({} bytes) to {path}", json_body.len());
    } else {
        println!("{json_body}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn affected_set(paths: &[&str]) -> BTreeSet<String> {
        let owned: Vec<String> = paths.iter().map(|s| (*s).to_owned()).collect();
        affected_crates_for_paths(&owned).unwrap()
    }

    #[test]
    fn workshop_selects_sim_and_root() {
        let set = affected_set(&["rust/crates/workshop/src/vm.rs"]);
        assert!(set.contains("orpheus-workshop"), "got {set:?}");
        assert!(set.contains("orpheus-sim"), "got {set:?}");
        assert!(set.contains("orpheus"), "got {set:?}");
        assert!(!set.contains("orpheus-relay"), "got {set:?}");
        assert!(!set.contains("orpheus-golden-trace"), "got {set:?}");
    }

    #[test]
    fn stu_propagates_to_runtime_statescript_and_consumers() {
        let set = affected_set(&["rust/crates/stu/src/lib.rs"]);
        for expected in [
            "orpheus-stu",
            "orpheus-runtime",
            "orpheus-statescript",
            "orpheus-assets",
            "orpheus-core",
            "orpheus-content",
            "orpheus-physics",
            "orpheus-sim",
            "orpheus-lobby",
            "orpheus-bnet",
            "orpheus-inspector",
            "orpheus-launcher",
            "xtask",
            "orpheus",
        ] {
            assert!(set.contains(expected), "missing {expected} in {set:?}");
        }
        for excluded in [
            "orpheus-casc",
            "orpheus-collision",
            "orpheus-golden-trace",
            "orpheus-lua-mod",
            "orpheus-macro",
            "orpheus-relay",
            "orpheus-wire",
            "orpheus-workshop",
        ] {
            assert!(!set.contains(excluded), "unexpected {excluded} in {set:?}");
        }
    }

    #[test]
    fn macro_xtask_optional_edges_fixtures_and_cargo_lock() {
        let macro_set = affected_set(&["rust/crates/macro/src/lib.rs"]);
        assert!(macro_set.contains("orpheus-macro"), "got {macro_set:?}");
        assert!(macro_set.contains("orpheus-wire"), "got {macro_set:?}");
        assert!(macro_set.contains("orpheus"), "got {macro_set:?}");

        let xtask_set = affected_set(&["rust/xtask/src/main.rs"]);
        assert_eq!(xtask_set, BTreeSet::from(["xtask".to_owned()]));

        let lua_set = affected_set(&["rust/crates/lua-mod/src/lib.rs"]);
        assert!(lua_set.contains("orpheus-lua-mod"), "got {lua_set:?}");
        assert!(lua_set.contains("orpheus-sim"), "got {lua_set:?}");
        assert!(lua_set.contains("orpheus"), "got {lua_set:?}");

        let inspector_set = affected_set(&["rust/crates/inspector/src/lib.rs"]);
        assert!(
            inspector_set.contains("orpheus-inspector"),
            "got {inspector_set:?}"
        );
        assert!(inspector_set.contains("orpheus"), "got {inspector_set:?}");

        let fixture_set = affected_set(&["fixtures/behavior/gallery-preview-policy-v1.json"]);
        assert_eq!(fixture_set, BTreeSet::from(["orpheus-relay".to_owned()]));

        let lock_set = affected_set(&["Cargo.lock"]);
        let graph =
            WorkspaceDepGraph::from_workspace_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(lock_set, graph.packages);
        assert!(lock_set.contains("orpheus-macro"));
        assert!(lock_set.contains("xtask"));
        assert!(lock_set.contains("orpheus"));
    }

    #[test]
    fn per_package_equality_with_manifest_closure() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let graph = WorkspaceDepGraph::from_workspace_root(root).unwrap();
        for (dir, pkg) in &graph.dir_to_pkg {
            if dir.is_empty() {
                continue;
            }
            let sample_path = format!("{dir}/src/lib.rs");
            let actual = affected_crates_for_paths_in(root, &[sample_path]).unwrap();
            let expected = graph.reverse_closure(BTreeSet::from([pkg.clone()]));
            assert_eq!(
                actual, expected,
                "closure mismatch for package {pkg} ({dir})"
            );
        }
    }

    #[test]
    fn negative_mutation_changing_temp_manifest_updates_closure() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("crates/a/src")).unwrap();
        fs::create_dir_all(root.join("crates/b/src")).unwrap();
        fs::create_dir_all(root.join("crates/c/src")).unwrap();

        fs::write(
            root.join("Cargo.toml"),
            r#"[workspace]
members = ["crates/a", "crates/b", "crates/c"]

[package]
name = "root-app"
version = "0.1.0"
edition = "2024"

[dependencies]
pkg-c = { path = "crates/c", optional = true }
"#,
        )
        .unwrap();
        fs::write(
            root.join("crates/a/Cargo.toml"),
            r#"[package]
name = "pkg-a"
version = "0.1.0"
edition = "2024"
"#,
        )
        .unwrap();
        fs::write(
            root.join("crates/b/Cargo.toml"),
            r#"[package]
name = "pkg-b"
version = "0.1.0"
edition = "2024"

[dev-dependencies]
pkg-a = { path = "../a" }
"#,
        )
        .unwrap();
        fs::write(
            root.join("crates/c/Cargo.toml"),
            r#"[package]
name = "pkg-c"
version = "0.1.0"
edition = "2024"

[dependencies]
pkg-b = { path = "../b" }
"#,
        )
        .unwrap();

        let before =
            affected_crates_for_paths_in(root, &["crates/a/src/lib.rs".to_owned()]).unwrap();
        assert_eq!(
            before,
            BTreeSet::from([
                "pkg-a".to_owned(),
                "pkg-b".to_owned(),
                "pkg-c".to_owned(),
                "root-app".to_owned(),
            ])
        );

        // Mutation: remove pkg-c's dependency on pkg-b; pkg-c and root-app must drop out.
        fs::write(
            root.join("crates/c/Cargo.toml"),
            r#"[package]
name = "pkg-c"
version = "0.1.0"
edition = "2024"
"#,
        )
        .unwrap();
        let after =
            affected_crates_for_paths_in(root, &["crates/a/src/lib.rs".to_owned()]).unwrap();
        assert_eq!(
            after,
            BTreeSet::from(["pkg-a".to_owned(), "pkg-b".to_owned()])
        );
    }

    #[test]
    fn unknown_docs_returns_empty_and_unknown_crate_dir_is_conservative() {
        assert!(affected_set(&["docs/README.md"]).is_empty());

        let unknown_crate = affected_set(&["rust/crates/future-crate/src/lib.rs"]);
        let graph =
            WorkspaceDepGraph::from_workspace_root(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert_eq!(unknown_crate, graph.packages);
    }
}
