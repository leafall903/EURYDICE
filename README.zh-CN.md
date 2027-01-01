# EURYDICE

[![Build](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml/badge.svg?branch=main)](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/leafall903/EURYDICE)](https://github.com/leafall903/EURYDICE/releases)
[![License: OpenWatch Snapshot 1.0](https://img.shields.io/badge/License-OpenWatch_Snapshot_1.0-orange.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/6TjFpGxMsW)

[English](README.md) · [协作看板](https://github.com/users/leafall903/projects/4) · [Issues](https://github.com/leafall903/EURYDICE/issues) · [架构文档](docs/NATIVE_SERVER_ARCHITECTURE.md) · [贡献指南](CONTRIBUTING.md) · [CLA](CLA.md)

**EURYDICE** 是衍生自 [ORPHEUS](https://github.com/leafall903/ORPHEUS)（MIT）的非商业源码可用 Rust 服务端工作区，采用 **OpenWatch Snapshot License — Version 1.0**（`LicenseRef-OpenWatch-Snapshot-1.0`）。项目面向 `1.74.0.0.104319` 协议与运行时研究，仓库不包含任何专有文件、资源或密钥。

代码保持 `ORPHEUS -> EURYDICE` 单向同步；上游 ORPHEUS 独立维持 MIT 协议。

## 构建与校验

需要 Rust `1.85+`（Windows 完整构建使用 MSVC 工具链；Linux 支持可移植 crate 测试与 MinGW 中继交叉编译）。

```bash
git clone https://github.com/leafall903/EURYDICE.git
cd EURYDICE

cargo fmt --all -- --check
cargo test --locked --test code_quality_gates
cargo test --locked --workspace
cargo build --locked --release --features "inspector,lua-mods" --bin orpheus
```

`code_quality_gates` 自动强制执行 crate DAG 边界、非测试 `.rs` 文件 `< 1,500` 行、`launcher`/`relay` 之外禁止 `unsafe`、生产代码零 `.unwrap()` 以及相对 Markdown 链接校验。

## 架构与文档

- [架构文档](docs/NATIVE_SERVER_ARCHITECTURE.md) · [行为契约](docs/BEHAVIOR_CONTRACTS.md) · [一致性套件](docs/CONFORMANCE_SUITE.md)
- [进度状态](docs/STATE.md) · [路线图](docs/ROADMAP.md) · [贡献指南](CONTRIBUTING.md)

## 多人协作

所有任务规划与实时状态均以 [EURYDICE Collaboration Board](https://github.com/users/leafall903/projects/4) 为准（12 个子系统 Epic `#6`–`#17`，147 张去重 `F-ID` 任务卡 `#18`–`#164`）。

- **状态流转：** `READY`、`BLOCKED`、`IN_PROGRESS`、`REVIEW`、`DONE`、`DEFERRED`。
- **认领规则：** 单任务单负责人。认领前核对前置依赖全部为 `DONE`、无已有负责人、且与活跃任务或开放 PR 无 `allowed_files` 冲突。
- **合并与验收分离：** 代码合并仅进入 `REVIEW`（`evidence/live-pending`），**不解锁**下游依赖；完成全部验证并标记为 `DONE` 后才关单并解锁 `BLOCKED` 后继任务。
- **CLA：** 提交 PR 或代码被合并即视为同意 [CLA.md](CLA.md)。

## 协议

采用 [OpenWatch Snapshot License 1.0](LICENSE)（`LicenseRef-OpenWatch-Snapshot-1.0`）。保留的上游 MIT 与 OpenWatch 声明见 [NOTICE](NOTICE)，研究致谢见 [CREDITS.md](CREDITS.md)。本项目为独立社区研究项目，与暴雪娱乐无隶属关系。
