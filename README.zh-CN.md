# EURYDICE

[![Build](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml/badge.svg?branch=main)](https://github.com/leafall903/EURYDICE/actions/workflows/public-checks.yml?query=branch%3Amain)
[![Release](https://img.shields.io/github/v/release/leafall903/EURYDICE)](https://github.com/leafall903/EURYDICE/releases)
[![License: OpenWatch Snapshot 1.0](https://img.shields.io/badge/License-OpenWatch_Snapshot_1.0-orange.svg)](LICENSE)
[![Discord](https://img.shields.io/badge/Discord-Join-5865F2?logo=discord&logoColor=white)](https://discord.gg/tqukqjAk7)

[English](README.md) · [协作看板](https://github.com/users/leafall903/projects/4) · [Releases](https://github.com/leafall903/EURYDICE/releases) · [架构文档](docs/NATIVE_SERVER_ARCHITECTURE.md) · [Lua Mod 文档](docs/LUA_MOD_API.md) · [进度状态](docs/STATE.md) · [路线图](docs/ROADMAP.md) · [CLA](CLA.md)

> **EURYDICE** 是从 [ORPHEUS](https://github.com/leafall903/ORPHEUS) 衍生出的独立仓库，采用 **OpenWatch Snapshot License — Version 1.0**（`LicenseRef-OpenWatch-Snapshot-1.0`），用于将 OpenWatch 的 `1.74.0.0.104319` 实现移植到 Rust。上游 ORPHEUS 继续保持 MIT 协议独立演进。

《守望先锋 1》（`1.74.0.0.104319`）非商业源码可用服务端，使用 Rust 编写。包含本地战网登录、大厅与 62.5 Hz 对局服（支持训练靶场、怪鼠复仇与自定义房间），首次启动直接从本地 1.74 客户端提取所需数据，支持创意工坊脚本（`.ow`）、Lua 5.4 Mod 与网页 3D 调试视图。

## 项目定位与多人协作

- **与 ORPHEUS / OpenWatch 的关系：** EURYDICE 衍生自 [ORPHEUS](https://github.com/leafall903/ORPHEUS)（MIT），采用 **OpenWatch Snapshot License 1.0**（`LicenseRef-OpenWatch-Snapshot-1.0`），用于快速将 OpenWatch 的 `1.74.0.0.104319` Go 实现移植到 Rust，而不影响 ORPHEUS 的 MIT 自由度。代码保持 `ORPHEUS -> EURYDICE` 单向同步。
- **唯一协作入口：** 所有任务规划与实时进度均以 [EURYDICE Collaboration Board](https://github.com/users/leafall903/projects/4) 为准，包含 **12 个子系统 Epic**（`#6`–`#17`）和 **147 张去重 F-ID 任务卡**（`#18`–`#164`）。
- **状态与认领规则：** 使用 `READY`、`BLOCKED`、`IN_PROGRESS`、`REVIEW`、`DONE`、`DEFERRED` 六种状态。
  - **单任务单负责人：** 认领前必须确认前置依赖全部为 `DONE`、无已有负责人、且与活跃任务/开放 PR 无文件冲突。
  - **代码合并与实机验收分离：** 代码合并后仅进入 `REVIEW`（`evidence/live-pending`），**不解锁**后继依赖；完成全部验收（含 `104319` 实机验收）标记为 `DONE` 后才关单并解锁 `BLOCKED` 后继任务。
  - **CLA：** 向 EURYDICE 提交 PR 或代码被合并即视为同意 [CLA.md](CLA.md)。

## 快速开始

需要 Windows 与本地 Overwatch `1.74.0.0.104319` 客户端（`_retail_\Overwatch.exe`）。

前往 [Releases](https://github.com/leafall903/EURYDICE/releases) 下载最新压缩包，解压后在目录中运行：

```powershell
.\eurydice.exe play --game "D:\Overwatch" --windowed
```

`--game` 仅首次运行需要指定，之后会自动记住路径，提取的运行数据缓存在 `%LOCALAPPDATA%\ORPHEUS\runtime-104319`。如果客户端停在登录界面，输入任意账号密码即可进入主菜单。加上 `--debug-port 3726 --debug-control` 可在 `http://127.0.0.1:3726` 打开网页 3D 视图与房间控制台。

## 创意工坊

![在 104319 客户端中运行的 VAXTA 瞄准训练模式](docs/assets/workshop-vaxta.jpg)

EURYDICE 可在自定义游戏中运行《守望先锋》创意工坊脚本（`.ow`）。试玩自带的瞄准训练模式：

1. 打开「开始游戏」>「游戏浏览器」>「创建」>「设置」
2. 点击「导入代码」，输入 `VAXTA` 并按回车
3. 返回后点击「开始」

**使用自己的模式：** 将英文脚本文本保存为 `eurydice.exe` 旁的 `assets/workshop/MYMODE.ow`（文件名最多 8 个字符，仅限 `A-Z` 与 `0-9`），然后导入 `MYMODE`。代码从该文件夹读取，不会联网下载。想把模式里的文字换成中文，请看[翻译模式（英文）](docs/WORKSHOP.md#translating-a-mode)。

**已支持：** 规则、循环、子程序、变量、机器人、HUD 文本与地图文本、基础效果。包含未知动作、值或事件的规则会被跳过，未知名称会列在服务端日志中，其余规则照常运行。

**尚未支持：** 选择地图（导入的模式固定在 Workshop Chamber 运行），机器人的即时命中、光束与大部分近战伤害，玩家移动速度，比赛时间控制，环形效果。完整列表与添加新动作的方法见 [Workshop 开发指南（英文）](docs/WORKSHOP.md)。

## 源码编译

需要 Rust `1.85+` 与 x64 MSVC Build Tools，在仓库根目录执行：

```powershell
git clone https://github.com/leafall903/EURYDICE.git
cd EURYDICE

cargo run --profile playtest --features "inspector,lua-mods" --bin orpheus -- play --windowed --debug-port 3726 --debug-control
```

加载创意工坊或 Lua Mod（对局期间在服务端终端输入 `reload` 回车可热重载）：

```powershell
.\eurydice.exe play --workshop-script assets/workshop/parkour_and_arena.ow --mod-script assets/mods/custom_skins.lua
```

## 独立开服与常用命令

```powershell
eurydice serve --host 192.168.1.10   # 仅启动服务端（默认绑定 127.0.0.1）
eurydice host                        # 监听局域网网卡开服
eurydice join 192.168.1.10:1119      # 用本机客户端连接指定服务器
eurydice doctor                      # 检查客户端路径、缓存与本地端口
cargo test --locked --workspace     # 运行测试套件（无需游戏文件）
```

Linux / Steam Proton 手动注入见 [docs/PROTON_HELPER.md](docs/PROTON_HELPER.md)。

## 文档与协议

- [架构文档](docs/NATIVE_SERVER_ARCHITECTURE.md) · [运行包指南](data/README.md) · [Lua Mod 文档](docs/LUA_MOD_API.md) · [行为契约](docs/BEHAVIOR_CONTRACTS.md) · [进度状态](docs/STATE.md) · [路线图](docs/ROADMAP.md) · [分支说明](docs/BRANCH_TRANSITION.md) · [贡献指南](CONTRIBUTING.md)
- 采用 [OpenWatch Snapshot License 1.0](LICENSE)（`LicenseRef-OpenWatch-Snapshot-1.0`；保留的上游 MIT 与 OpenWatch 声明见 [NOTICE](NOTICE)，上游研究致谢见 [CREDITS.md](CREDITS.md)）。本项目为衍生自 [ORPHEUS](https://github.com/leafall903/ORPHEUS) 的独立社区项目，与暴雪娱乐无隶属关系，仓库不包含任何游戏资源或密钥。
