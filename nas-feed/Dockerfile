# Build from the repository root (workspace layout):
#   docker build -f nas-feed/Dockerfile -t comfy-feed .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates/comfy-core crates/comfy-core
COPY crates/mobile-core crates/mobile-core
COPY nas-feed nas-feed
RUN sed -i '/"crates\/prompt-engine"/d; /"apps\/comfyview-gpui"/d; /"src-tauri"/d' Cargo.toml \
    && cargo build --release -p nas-feed

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data /cache && chmod 777 /data /cache
COPY --from=build /src/target/release/nas-feed /usr/local/bin/nas-feed
ENV FEED_ROOTS=/images \
    FEED_PORT=4882 \
    FEED_DATA=/data \
    TMPDIR=/cache \
    RUST_LOG=info
EXPOSE 4882
VOLUME ["/data", "/cache"]
ENTRYPOINT ["/usr/local/bin/nas-feed"]
