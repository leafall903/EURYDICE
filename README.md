# EURYDICE

[![Build](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml/badge.svg?branch=main)](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml?query=branch%3Amain)
[![License: OpenWatch Snapshot 1.0](https://img.shields.io/badge/License-OpenWatch_Snapshot_1.0-orange.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/6TjFpGxMsW)

---

* [Introduction](#introduction)
* [Requirements](#requirements)
* [Building & Testing](#building--testing)
* [Collaboration](#collaboration)
* [Submitting Fixes](#submitting-fixes)
* [License](#license)
* [Links](#links)

## Introduction

EURYDICE is a non-commercial, source-available multiplayer server framework written in Rust, derived from [ORPHEUS](https://github.com/leafall903/ORPHEUS) (MIT) and distributed under the **OpenWatch Snapshot License — Version 1.0** (`LicenseRef-OpenWatch-Snapshot-1.0`).

Code flows one-way from `ORPHEUS -> EURYDICE`. Upstream ORPHEUS remains independent under MIT.

## Requirements

- Rust `1.85+`
- x64 MSVC Build Tools on Windows for full native builds (Linux supports portable crates and cross-compilation)

## Building & Testing

```bash
git clone https://github.com/leafall903/EURYDICE.git
cd EURYDICE

cargo fmt --all -- --check
cargo test --locked --test code_quality_gates
cargo test --locked --workspace
```

See [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md) and [Runtime Data](data/README.md) for workspace layout and runtime details.

## Collaboration

Active tasks are tracked on the [EURYDICE Collaboration Board](https://github.com/users/leafall903/projects/4) (12 Subsystem Epics `#6`–`#17`, 147 `F-ID` task cards `#18`–`#164`). Mechanism decisions are recorded in [docs/fusion/README.md](docs/fusion/README.md).

## Submitting Fixes

Fixes and improvements are submitted as pull requests via GitHub. Please read [CONTRIBUTING.md](CONTRIBUTING.md), [CODE_STYLE.md](CODE_STYLE.md), and [CLA.md](CLA.md) before submitting a pull request. Submitting a pull request or having code merged into EURYDICE constitutes agreement to [CLA.md](CLA.md).

## License

License: OpenWatch Snapshot License 1.0 (`LicenseRef-OpenWatch-Snapshot-1.0`)

Read [LICENSE](LICENSE), [NOTICE](NOTICE), and [CREDITS.md](CREDITS.md).

## Links

* [ORPHEUS (Upstream MIT)](https://github.com/leafall903/ORPHEUS)
* [Project Board](https://github.com/users/leafall903/projects/4)
* [Issues](https://github.com/leafall903/EURYDICE/issues)
* [CMP Register](docs/fusion/README.md)
* [Architecture](docs/NATIVE_SERVER_ARCHITECTURE.md)
* [Discord](https://discord.gg/6TjFpGxMsW)
