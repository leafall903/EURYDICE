# Linux Dedicated Server & Container Guide

> This is an independent community project. Blizzard Entertainment and Microsoft do not sponsor or endorse it. All third-party trademarks belong to their owners. You need your own lawfully obtained compatible game client.

For running the Windows client relay under Steam/Proton on Linux, see [PROTON_HELPER.md](PROTON_HELPER.md).

## Scratch Docker Image & Compose Stack

EURYDICE provides a minimal Linux dedicated server image built into `FROM scratch` with a static `x86_64-unknown-linux-musl` Rust binary:

- [docker/Dockerfile](../docker/Dockerfile): multi-stage static build (`rust:1.85-bookworm` -> `scratch`), zero GPL base userspace (no Alpine/BusyBox), non-root `USER 65532:65532`, no bundled game files or private profiles.
- [docker/compose.yml](../docker/compose.yml): hardened Compose service with `read_only: true`, `no-new-privileges:true`, `cap_drop: [ALL]`, non-root `65532:65532`, `/game:ro` read-only runtime pack mount, and writable `/config` volume for local state/profiles.

### Default Ports

| Port | Protocol | Env Override | Server Constant |
| --- | --- | --- | --- |
| `1119` | TCP | `ORPHEUS_STALL_PORT` | `bnet_service::STALL_PORT` |
| `3724` | TCP | `ORPHEUS_LOBBY_PORT` | `ServerConfig::lobby_port` |
| `21119` | TCP | `ORPHEUS_RPC_PORT` | `bnet_service::RPC_PORT` |
| `3730` | UDP | `ORPHEUS_GAME_PORT` | `ServerConfig::game_port` |

### Quick Start

1. Prepare your 104319 runtime pack locally (outside the container image):

   ```sh
   orpheus check-runtime --game /path/to/game --runtime /path/to/runtime-104319
   ```

2. Build and start the server with Docker Compose:

   ```sh
   ORPHEUS_RUNTIME_DIR=/path/to/runtime-104319 \
     docker compose -f docker/compose.yml up -d --build
   ```

3. Optional build features (for example `lua-mods`):

   ```sh
   ORPHEUS_FEATURES=lua-mods \
   ORPHEUS_RUNTIME_DIR=/path/to/runtime-104319 \
     docker compose -f docker/compose.yml up -d --build
   ```

To advertise a specific LAN or public address to clients, override `command` in Compose to pass `--game-host <host>`.

### Design Comparison & Provenance

The container layout is adapted from OpenWatch (`docker/Dockerfile`, `docker/compose.yml`, `docs/LINUX.md` at commit `45b5c2ce`, `OpenWatch Snapshot License 1.0`):

- **Adopted:** `FROM scratch` final stage with zero GPL base userspace, `ca-certificates.crt`, non-root UID/GID `65532:65532`, `/game:ro` read-only mount, and `/config` writable volume.
- **Adapted for EURYDICE:** static `x86_64-unknown-linux-musl` Rust build of `orpheus` (instead of `CGO_ENABLED=0` Go `OpenWatchServer`), EURYDICE default ports (`1119/tcp`, `3724/tcp`, `21119/tcp`, `3730/udp` instead of `13724`/`13726`/`13728`/`13730`), direct `orpheus host --host 0.0.0.0 --runtime /game --data-dir /config/state` CLI entrypoint, and Compose hardening (`read_only: true`, `cap_drop: [ALL]`, `no-new-privileges:true`).
