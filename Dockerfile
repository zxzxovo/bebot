# syntax=docker/dockerfile:1

FROM oven/bun:1-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/bun.lock ./
RUN bun install --frozen-lockfile
COPY web/ ./
RUN bun run build

FROM rust:1-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY .cargo ./.cargo
COPY src ./src
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates tzdata curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /data
COPY --from=rust-builder /app/target/release/be_bot /usr/local/bin/bebot

ENV BEBOT_HOST=0.0.0.0 \
    BEBOT_PORT=3000 \
    BEBOT_DB_PATH=/data/bebot.db \
    BEBOT_IN_DOCKER=1 \
    RUST_LOG=info,be_bot=info

EXPOSE 3000
VOLUME ["/data"]

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${BEBOT_PORT:-3000}/api/auth/me" >/dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/bebot"]
