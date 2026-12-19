# omniroute-rust — Podman image (also builds with Docker).
#
#   podman build -t omniroute-rust .
#   podman run -d --name omniroute -p 127.0.0.1:20129:20129 \
#     -v omniroute-data:/data omniroute-rust
#
# Or just: podman compose up -d --build   (see compose.yaml)

# ---- build stage -----------------------------------------------------------
# Bookworm slim: the runtime stage below is the same Debian release, so the
# binary's glibc requirement always matches. TLS is rustls (bundled roots),
# so no OpenSSL is needed at build or run time; a C compiler is still
# required for ring and mimalloc.
FROM docker.io/library/rust:1-slim-bookworm AS build

RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# Only the manifest and sources are needed: dashboard assets live under
# src/server/dashboard_assets/ and are embedded with include_str!, and
# there is no build.rs. Copying just these keeps the build context small
# (see .containerignore) and the layer cache useful.
COPY Cargo.toml Cargo.lock ./
COPY src ./src

RUN cargo build --release --locked --bin omniroute \
 && install -m 0755 target/release/omniroute /usr/local/bin/omniroute

# ---- runtime stage ---------------------------------------------------------
FROM docker.io/library/debian:bookworm-slim

# ca-certificates for any system-store TLS users; curl only for HEALTHCHECK.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin omniroute \
 && mkdir -p /data \
 && chown omniroute:omniroute /data

COPY --from=build /usr/local/bin/omniroute /usr/local/bin/omniroute

# HOST=0.0.0.0 inside the container (the binary defaults to 127.0.0.1);
# publish the port on 127.0.0.1 on the host unless LAN access is wanted —
# see compose.yaml. All state (credentials, config, usage) lives in /data.
ENV HOST=0.0.0.0 \
    PORT=20129 \
    OMNIROUTE_DATA_DIR=/data \
    HOME=/data

USER omniroute
WORKDIR /data
VOLUME ["/data"]
EXPOSE 20129

# The gateway handles SIGTERM gracefully, so it can run as PID 1 directly.
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
  CMD-SHELL curl -fsS "http://127.0.0.1:${PORT:-20129}/healthz" || exit 1

ENTRYPOINT ["omniroute"]
CMD ["serve"]
