# omniroute-rust — Podman image (also builds with Docker).
#
#   podman build -t omniroute-rust .
#   podman run -d --name omniroute -p 127.0.0.1:20129:20129 \
#     -v omniroute-data:/data omniroute-rust
#
# WARNING: publish on 127.0.0.1 as above. A bare `-p 20129:20129`
# exposes the gateway on every host interface: inside the container
# HOST=0.0.0.0, the first-login CHANGEME password is loopback-only
# (so LAN first login is refused, not granted), and inference is
# refused until an API key is created or OMNIROUTE_API_KEY is set
# (16+ random chars). Set a real
# OMNIROUTE_ADMIN_PASSWORD + OMNIROUTE_API_KEY before any LAN
# exposure. (Pasta/slirp loopback publishing is the supported
# first-login path; verify it on your Podman version.)
#
# Or just: podman compose up -d --build   (see compose.yaml)
#
# Bind-mounting a host directory over /data instead of a named
# volume: it must be writable by uid 10001 (the container user),
# e.g. `chown 10001:10001 ./data`, or first start fails to write
# state. Named volumes inherit the image's ownership.

# ---- build stage -----------------------------------------------------------
# Bookworm slim: the runtime stage below is the same Debian release, so the
# binary's glibc requirement always matches. TLS is rustls (bundled roots),
# so no OpenSSL is needed at build or run time; a C compiler is still
# required for ring and mimalloc.
# Pinned toolchain (matches CI); bump deliberately, not by drift.
FROM docker.io/library/rust:1.100.1-slim-bookworm AS build

RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /build

# Only the manifest and sources are needed: dashboard assets live under
# src/server/dashboard_assets/ and are embedded with include_str!.
# build.rs bakes the build identity into --version; pass
# --build-arg OMNIROUTE_BUILD_ID=<commit> to identify the image build
# (defaults to "unknown" without a git checkout in context).
COPY Cargo.toml Cargo.lock LICENSE THIRD-PARTY-NOTICES.md build.rs ./
COPY src ./src

ARG OMNIROUTE_BUILD_ID=
RUN OMNIROUTE_BUILD_ID="$OMNIROUTE_BUILD_ID" cargo build --release --locked --bin omniroute \
 && install -m 0755 target/release/omniroute /usr/local/bin/omniroute

# ---- runtime stage ---------------------------------------------------------
# Tag-pinned to the bookworm release line; a digest pin belongs here
# once recorded from a verified pull (never invent one).
FROM docker.io/library/debian:bookworm-slim

# ca-certificates for any system-store TLS users. No curl: the healthcheck
# uses the gateway's own `status` subcommand.
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /data --shell /usr/sbin/nologin omniroute \
 && mkdir -p /data \
 && chown omniroute:omniroute /data

COPY --from=build /usr/local/bin/omniroute /usr/local/bin/omniroute
COPY --from=build /build/LICENSE /build/THIRD-PARTY-NOTICES.md /usr/share/doc/omniroute-rust/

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
  CMD-SHELL omniroute status --port "${PORT:-20129}" >/dev/null 2>&1 || exit 1

ENTRYPOINT ["omniroute"]
CMD ["serve"]
