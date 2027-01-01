# EURYDICE

[![Build](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml/badge.svg?branch=main)](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/leafall903/EURYDICE)](https://github.com/leafall903/EURYDICE/releases)
[![License: OpenWatch Snapshot 1.0](https://img.shields.io/badge/License-OpenWatch_Snapshot_1.0-orange.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/6TjFpGxMsW)

[简体中文](README.zh-CN.md) · [Project Board](https://github.com/users/leafall903/projects/4) · [Issues](https://github.com/leafall903/EURYDICE/issues) · [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md) · [Contributing](CONTRIBUTING.md) · [CLA](CLA.md)

**EURYDICE** is a non-commercial, source-available Rust server workspace derived from [ORPHEUS](https://github.com/leafall903/ORPHEUS) (MIT) and distributed under the **OpenWatch Snapshot License — Version 1.0** (`LicenseRef-OpenWatch-Snapshot-1.0`). It targets protocol and runtime research for build `1.74.0.0.104319` and ships no proprietary files, assets, or keys.

Code flows one-way from `ORPHEUS -> EURYDICE`. Upstream ORPHEUS remains independent under MIT.

## Build & Verification

Requires Rust `1.85+` (MSVC toolchain on Windows for full binaries; Linux supports portable crates and MinGW relay cross-builds).

```bash
git clone https://github.com/leafall903/EURYDICE.git
cd EURYDICE

cargo fmt --all -- --check
cargo test --locked --test code_quality_gates
cargo test --locked --workspace
cargo build --locked --release --features "inspector,lua-mods" --bin orpheus
```

`code_quality_gates` enforces workspace DAG boundaries, `< 1,500`-line non-test `.rs` files, `#![forbid(unsafe_code)]` outside `launcher`/`relay`, zero production `.unwrap()`, and valid relative Markdown links.

## Workspace & Documentation

- [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md) · [Behavior Contracts](docs/BEHAVIOR_CONTRACTS.md) · [Conformance Suite](docs/CONFORMANCE_SUITE.md)
- [State](docs/STATE.md) · [Roadmap](docs/ROADMAP.md) · [Contributing](CONTRIBUTING.md)

## Collaboration

All active work is tracked on the [EURYDICE Collaboration Board](https://github.com/users/leafall903/projects/4) (12 Subsystem Epics `#6`–`#17`, 147 deduplicated `F-ID` task cards `#18`–`#164`).

- **Statuses:** `READY`, `BLOCKED`, `IN_PROGRESS`, `REVIEW`, `DONE`, `DEFERRED`.
- **Claiming:** One task, one assignee. Verify all `depends_on` items are `DONE`, the issue is unassigned, and no active task or open PR overlaps `allowed_files`.
- **Completion:** Code merge moves a task to `REVIEW` (`evidence/live-pending`) without unlocking dependents. Only full verification (`DONE`) closes the issue and unlocks `BLOCKED` downstream tasks.
- **CLA:** Submitting a pull request or having code merged into EURYDICE constitutes agreement to [CLA.md](CLA.md).

## License

Licensed under [OpenWatch Snapshot License 1.0](LICENSE) (`LicenseRef-OpenWatch-Snapshot-1.0`). Preserved upstream MIT and OpenWatch notices are in [NOTICE](NOTICE); research credits are in [CREDITS.md](CREDITS.md). This is an independent community research project with no affiliation to Blizzard Entertainment.
