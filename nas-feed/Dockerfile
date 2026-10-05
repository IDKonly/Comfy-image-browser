# Build from the repository root (the server borrows modules from src-tauri/src):
#   docker build -f nas-feed/Dockerfile -t comfy-feed .
FROM rust:1-bookworm AS build
WORKDIR /src
COPY src-tauri/src/mobile_server.rs src-tauri/src/mobile_index.html src-tauri/src/metadata.rs \
     src-tauri/src/nsfw.rs src-tauri/src/thumbnails.rs src-tauri/src/
COPY nas-feed/Cargo.toml nas-feed/Cargo.lock nas-feed/build.rs nas-feed/
COPY nas-feed/src nas-feed/src
RUN cd nas-feed && cargo build --release --locked

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data /cache && chmod 777 /data /cache
COPY --from=build /src/nas-feed/target/release/nas-feed /usr/local/bin/nas-feed
ENV FEED_ROOTS=/images \
    FEED_PORT=4882 \
    FEED_DATA=/data \
    TMPDIR=/cache \
    RUST_LOG=info
EXPOSE 4882
VOLUME ["/data", "/cache"]
ENTRYPOINT ["/usr/local/bin/nas-feed"]
