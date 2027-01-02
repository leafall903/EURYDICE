# syntax=docker/dockerfile:1
# SPDX-License-Identifier: LicenseRef-OpenWatch-Snapshot-1.0
# Adapted from OpenWatch docker/Dockerfile (commit 45b5c2ce, OpenWatch Snapshot License 1.0).

# EURYDICE / ORPHEUS Linux dedicated server image (`FROM scratch`).
# Builds a fully static musl Rust binary with zero GPL base userspace (no Alpine/BusyBox).
# Mount a prepared 104319 runtime pack read-only at /game and persistent state/profiles at /config.
# No game assets, private profiles, or keys are bundled into this image.

FROM rust:1.85-bookworm AS build

RUN apt-get update \
    && apt-get install -y --no-install-recommends musl-tools ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && rustup target add x86_64-unknown-linux-musl

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY rust ./rust

ARG ORPHEUS_FEATURES=""
ARG RUSTFLAGS="-C target-feature=+crt-static"
ENV RUSTFLAGS="${RUSTFLAGS}"

RUN if [ -n "${ORPHEUS_FEATURES}" ]; then \
        cargo build --locked --release --target x86_64-unknown-linux-musl --features "${ORPHEUS_FEATURES}" --bin orpheus; \
    else \
        cargo build --locked --release --target x86_64-unknown-linux-musl --bin orpheus; \
    fi \
    && mkdir -p /out/app /out/config/data /out/config/state /out/config/logs \
    && cp target/x86_64-unknown-linux-musl/release/orpheus /out/app/orpheus \
    && chown -R 65532:65532 /out/app /out/config

FROM scratch
ARG ORPHEUS_COMMIT=docker
ARG ORPHEUS_SOURCE_URL=""

COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build --chown=65532:65532 /out/app /app
COPY --from=build --chown=65532:65532 /out/config /config
COPY LICENSE NOTICE CREDITS.md /app/
COPY LICENSES /app/LICENSES

WORKDIR /app
USER 65532:65532
VOLUME ["/config"]

# Default ORPHEUS dedicated server ports (rust/src/server.rs & rust/crates/bnet/src/bnet_service.rs):
#   1119/tcp  - Battle.net stall port (STALL_PORT)
#   3724/tcp  - Lobby TCP port
#   3730/udp  - Game simulation UDP port
#   21119/tcp - Battle.net RPC port (RPC_PORT)
EXPOSE 1119/tcp 3724/tcp 3730/udp 21119/tcp

ENV TZ=Etc/UTC \
    HOME=/config \
    XDG_DATA_HOME=/config/data \
    ORPHEUS_RUNTIME_DIR=/game

LABEL org.opencontainers.image.title="ORPHEUS dedicated server" \
    org.opencontainers.image.description="Static Linux dedicated server image; mount prepared runtime pack at /game:ro and persistent state at /config" \
    org.opencontainers.image.licenses="LicenseRef-OpenWatch-Snapshot-1.0" \
    org.opencontainers.image.source="${ORPHEUS_SOURCE_URL}" \
    org.opencontainers.image.revision="${ORPHEUS_COMMIT}"

ENTRYPOINT ["/app/orpheus"]
CMD ["host", "--host", "0.0.0.0", "--runtime", "/game", "--data-dir", "/config/state"]
