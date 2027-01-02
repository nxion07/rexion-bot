# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS builder
WORKDIR /build

RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake build-essential \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock build.rs ./
COPY migrations ./migrations
COPY src ./src

RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --create-home --home-dir /home/rexion rexion \
    && mkdir -p /data \
    && chown -R rexion:rexion /data

COPY --from=builder /build/target/release/rexion-bot /usr/local/bin/rexion-bot

USER rexion

ENV DATABASE_PATH=/data/rexion.db \
    RUST_LOG=rexion_bot=info,poise=info,serenity=warn

VOLUME ["/data"]
EXPOSE 8080

ENTRYPOINT ["/usr/local/bin/rexion-bot"]
