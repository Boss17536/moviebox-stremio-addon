# Stage 1: Build static release binary
FROM rust:1.85-bookworm AS builder

WORKDIR /app
COPY Cargo.toml Cargo.lock* ./

# Pre-cache dependencies cleanly
RUN mkdir -p src && echo "fn main() {}" > src/main.rs && echo "" > src/lib.rs \
    && cargo build --release || true \
    && rm -rf src

COPY src ./src
COPY tests ./tests
RUN cargo build --release --bin moviebox-stremio-addon

# Stage 2: Minimal hardened runtime image
FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -r -u 10001 -m -d /app addon

WORKDIR /app
COPY --from=builder /app/target/release/moviebox-stremio-addon /usr/local/bin/moviebox-stremio-addon

RUN mkdir -p /app/data && chown -R addon:addon /app
USER addon

ENV BIND_ADDR=0.0.0.0
ENV PORT=7000
ENV SQLITE_PATH=/app/data/moviebox_addon.db
ENV RUST_LOG=info

EXPOSE 7000

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${PORT}/${SECRET_KEY}/health" > /dev/null || exit 1

ENTRYPOINT ["/usr/local/bin/moviebox-stremio-addon"]
