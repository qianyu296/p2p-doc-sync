# syntax=docker/dockerfile:1
# Same Rust version as the tested Linux candidate.
FROM rust:1.101.0-slim-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends build-essential pkg-config libssl-dev ca-certificates cmake clang && rm -rf /var/lib/apt/lists/*
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
# Cargo resolves all workspace manifests, but does not build the desktop package.
COPY pc-client/src-tauri/ ./pc-client/src-tauri/
ARG CARGO_BUILD_JOBS=1
RUN cargo build --locked --release -p archive-server --jobs "$CARGO_BUILD_JOBS"

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates libssl3 libgcc-s1 libstdc++6 python3 && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 10001 archive && useradd -u 10001 -g 10001 -M -s /usr/sbin/nologin archive \
    && mkdir -p /app/target/release /app/deploy/archive /data/archive /data/private-state
WORKDIR /app
COPY --from=builder /build/target/release/archive-server /app/target/release/archive-server
COPY deploy/archive/preflight.py deploy/archive/run-source.sh /app/deploy/archive/
USER 10001:10001
ENTRYPOINT ["/bin/sh", "/app/deploy/archive/run-source.sh"]
