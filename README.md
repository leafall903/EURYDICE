# EURYDICE

[![Build](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml/badge.svg?branch=main)](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/leafall903/EURYDICE)](https://github.com/leafall903/EURYDICE/releases)
[![License: OpenWatch Snapshot 1.0](https://img.shields.io/badge/License-OpenWatch_Snapshot_1.0-orange.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/6TjFpGxMsW)

[简体中文](README.zh-CN.md) · [Collaboration Board](https://github.com/users/leafall903/projects/4) · [Releases](https://github.com/leafall903/EURYDICE/releases) · [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md) · [Lua Mod API](docs/LUA_MOD_API.md) · [Status](docs/STATE.md) · [Roadmap](docs/ROADMAP.md) · [CLA](CLA.md)

> **EURYDICE** is a separate **ORPHEUS-derived** project licensed under the **OpenWatch Snapshot License — Version 1.0** (`LicenseRef-OpenWatch-Snapshot-1.0`) to port OpenWatch's `1.74.0.0.104319` implementations to Rust. Upstream [ORPHEUS](https://github.com/leafall903/ORPHEUS) remains independent under the MIT License.

Source-available (non-commercial) dedicated server for **Overwatch 1** (`1.74.0.0.104319`), written in Rust. It runs local Battle.net auth, lobby, and 62.5 Hz match servers (Practice Range, Junkenstein's Revenge, and Custom Games), reading the required game data directly from a local 1.74 client install. Supports Workshop scripts (`.ow`), Lua 5.4 mods, and a local web 3D inspector.

## What EURYDICE Is & How We Collaborate

- **Relationship with ORPHEUS & OpenWatch:** EURYDICE is derived from [ORPHEUS](https://github.com/leafall903/ORPHEUS) (MIT) and uses the **OpenWatch Snapshot License 1.0** (`LicenseRef-OpenWatch-Snapshot-1.0`) so OpenWatch's `1.74.0.0.104319` Go implementations can be ported quickly to Rust without affecting ORPHEUS's MIT license. Code flows **one-way** from `ORPHEUS -> EURYDICE`; ORPHEUS stays independent under MIT.
- **Single Source of Truth:** All planning and active work live on the [EURYDICE Collaboration Board](https://github.com/users/leafall903/projects/4) — **12 Subsystem Epics** (`#6`–`#17`) and **147 deduplicated F-ID task cards** (`#18`–`#164`).
- **Workflow & Statuses:** Tasks move across `READY`, `BLOCKED`, `IN_PROGRESS`, `REVIEW`, `DONE`, and `DEFERRED`.
  - **One task, one assignee.** Before claiming, verify all `depends_on` prerequisites are `DONE`, the card has no existing assignee, and there are no active file conflicts or overlapping open PRs.
  - **Code merge != live acceptance.** Merging code moves a task to `REVIEW` (`evidence/live-pending`) without unlocking dependents; only full verification (`DONE`, including build `104319` live acceptance where required) closes the issue and unlocks `BLOCKED` downstream tasks.
  - **CLA:** Submitting a pull request or having code merged into EURYDICE constitutes agreement to [CLA.md](CLA.md).

## Quick Start

Requires Windows and a local Overwatch `1.74.0.0.104319` client (`_retail_\Overwatch.exe`).

Download the latest archive from [Releases](https://github.com/leafall903/EURYDICE/releases), extract it, and run:

```powershell
.\eurydice.exe play --game "D:\Overwatch" --windowed
```

`--game` is only needed on the first run — the path is saved afterwards, and extracted runtime data is cached in `%LOCALAPPDATA%\ORPHEUS\runtime-104319`. If the client shows a login screen, enter any username and password to reach the main menu. Add `--debug-port 3726 --debug-control` to enable the web 3D inspector at `http://127.0.0.1:3726`.

## Workshop

![The VAXTA aim trainer running in the 104319 client](docs/assets/workshop-vaxta.jpg)

EURYDICE runs Overwatch Workshop scripts (`.ow`) in custom games. To play the bundled aim trainer:

1. `PLAY` > `GAME BROWSER` > `+ CREATE` > `SETTINGS`
2. Click `Import Code`, type `VAXTA` and press Enter
3. Go back and press `START`

**Your own mode:** save its script text, in English, as `assets/workshop/MYMODE.ow` next to `eurydice.exe` (up to eight characters, `A-Z` and `0-9`) and import `MYMODE`. Codes are read from this folder, not from the internet. To play a mode in your own language, see [Translating a mode](docs/WORKSHOP.md#translating-a-mode).

**Works:** rules, loops, subroutines, variables, dummy bots, HUD and in-world texts, basic effects. A rule with an unknown action, value or event is skipped, the unknown names are listed in the server log, and the other rules still run.

**Not yet:** choosing the map (imported modes play in the Workshop Chamber), hitscan, beam and most melee damage from dummy bots, player move speed, match time control, ring effects. The full list and how to add an action are in [Workshop development](docs/WORKSHOP.md).

## Building from Source

Requires Rust `1.85+` and x64 MSVC Build Tools. Run Cargo from the repository root:

```powershell
git clone https://github.com/leafall903/EURYDICE.git
cd EURYDICE

cargo run --profile playtest --features "inspector,lua-mods" --bin orpheus -- play --windowed --debug-port 3726 --debug-control
```

To load Workshop rules or Lua mods (type `reload` in the server console to hot-reload):

```powershell
.\eurydice.exe play --workshop-script assets/workshop/parkour_and_arena.ow --mod-script assets/mods/custom_skins.lua
```

## Dedicated Server & CLI

```powershell
eurydice serve --host 192.168.1.10   # Dedicated server (defaults to 127.0.0.1)
eurydice host                        # Host on all LAN interfaces
eurydice join 192.168.1.10:1119      # Connect local client to a server
eurydice doctor                      # Check client install, cache, and ports
cargo test --locked --workspace     # Run test suite (no game files required)
```

For Linux / Steam Proton manual injection, see [docs/PROTON_HELPER.md](docs/PROTON_HELPER.md).

## Documentation & License

- [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md) · [Runtime Data](data/README.md) · [Lua Mod API](docs/LUA_MOD_API.md) · [Behavior Contracts](docs/BEHAVIOR_CONTRACTS.md) · [Status](docs/STATE.md) · [Roadmap](docs/ROADMAP.md) · [Branch Guide](docs/BRANCH_TRANSITION.md) · [Contributing](CONTRIBUTING.md)
- Licensed under [OpenWatch Snapshot License 1.0](LICENSE) (`LicenseRef-OpenWatch-Snapshot-1.0`; see [NOTICE](NOTICE) for preserved upstream MIT and OpenWatch notices and [CREDITS.md](CREDITS.md) for upstream research credits). EURYDICE is an independent community project derived from [ORPHEUS](https://github.com/leafall903/ORPHEUS) and is not affiliated with Blizzard Entertainment; no game assets or keys are distributed here.
