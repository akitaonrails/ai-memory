# syntax=docker/dockerfile:1.7
#
# Multi-stage build for the ai-memory MCP server.
# Builder: rust:1.95-slim with the release binary cached against
#          BuildKit's cargo registry + target caches.
# Runtime: gcr.io/distroless/cc-debian12 (no shell, no package manager) with
#          tini, zlib and a non-root `ai-memory` user (UID 1000) that owns
#          /data. CA certificates included for outgoing HTTPS (LLM
#          providers). Design: docs/deploy.md#the-runtime-image.
#
# The default final target builds the binary from source. Release automation and
# CI can target the prebuilt runtime stages after downloading native release
# artifacts, avoiding duplicate Rust compiles in Docker jobs.
#
# Both base images are pinned by the digest of their multi-arch index, so a
# rebuild of the same commit gets the same OS and toolchain. Dependabot
# (`.github/dependabot.yml`, `docker`) proposes digest refreshes; the Rust
# tag follows `rust-toolchain.toml` and is bumped together with it.

FROM rust:1.95-slim-bookworm@sha256:d7482085ff5b415f84dba5647ae71606650bdef00db7aeb69f4b3d170c3e4082 AS builder
WORKDIR /work
# Optional console; default builds retain the existing feature set.
ARG AI_MEMORY_FEATURES=""
RUN apt-get update \
 && apt-get install -y --no-install-recommends pkg-config build-essential curl ca-certificates \
 && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock rust-toolchain.toml deny.toml LICENSE ./
COPY crates ./crates
# `evals/` is a workspace member (off-tree A/B harness, not shipped
# in the image — but Cargo refuses to parse the workspace manifest
# if a declared member doesn't exist on disk). Copy the dir so the
# manifest resolves; `-p ai-memory-cli` keeps the binary build narrow.
COPY evals ./evals
# `docs/logo*.png` are include_bytes!'d by ai-memory-web's static
# routes at compile time, so they must be in the build context.
COPY docs ./docs
# Product documentation embeds the current changelog into the web binary.
COPY CHANGELOG.md ./
# `ai-memory setup` renders the user service from these packaged templates,
# include_str!'d at compile time.
COPY packaging/systemd ./packaging/systemd
COPY packaging/launchd ./packaging/launchd
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/work/target \
    cargo build --locked --release -p ai-memory-cli --features "${AI_MEMORY_FEATURES}" \
 && cp target/release/ai-memory /usr/local/bin/ai-memory

# The runtime is distroless (#3124): glibc, libgcc, OpenSSL, CA certificates
# and tzdata. The shell, coreutils, apt, perl-base and the rest of Debian's
# required set, which a slim base cannot drop and scanners report CVEs
# against, are gone. `USER` below runs the server as UID 1000, not the
# variant's 65532, so existing volumes keep their ownership.
FROM gcr.io/distroless/cc-debian12:nonroot@sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f AS runtime-distroless

# Distroless has no shell, so everything the runtime needs beyond its base is
# assembled here and copied in as one tree: `tini` (the init that reaps
# orphaned helpers), zlib (the release binaries link `libz.so.1`, which
# `cc-debian12` lacks), their dpkg records in the `status.d` layout distroless
# uses so image scanners still see both packages, and the `ai-memory` user.
FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS runtime-rootfs
COPY --from=runtime-distroless /etc/passwd /etc/group /rootfs/etc/
RUN apt-get update \
 && apt-get install -y --no-install-recommends tini \
 && rm -rf /var/lib/apt/lists/* \
 && mkdir -p /rootfs/var/lib/dpkg/status.d /rootfs-data \
 && for pkg in tini zlib1g; do \
      files="$(dpkg -L "$pkg" | grep -E '^/usr/bin/tini$|/libz\.so\.1(\.[0-9.]+)?$|/copyright$')" \
      && cp -a --parents $files /rootfs/ \
      && dpkg-query -s "$pkg" > "/rootfs/var/lib/dpkg/status.d/$pkg" \
      && md5="$(ls /var/lib/dpkg/info/"$pkg".md5sums /var/lib/dpkg/info/"$pkg":*.md5sums 2>/dev/null | head -n1)" \
      && for f in $files; do awk -v p="${f#/}" '$2 == p' "$md5"; done \
           > "/rootfs/var/lib/dpkg/status.d/$pkg.md5sums" \
      || exit 1; \
    done \
 && echo 'ai-memory:x:1000:1000:ai-memory:/data:/sbin/nologin' >> /rootfs/etc/passwd \
 && echo 'ai-memory:x:1000:' >> /rootfs/etc/group

FROM runtime-distroless AS runtime-base
COPY --from=runtime-rootfs /rootfs/ /
COPY --from=runtime-rootfs --chown=1000:1000 /rootfs-data /data
# Lifecycle-hook scripts bundled into the image so docker-only users
# can `ai-memory setup-agent` without needing a repo checkout. The
# scripts live on a path scanned by `install_hooks::resolve_hooks_dir`
# (and by `setup_agent::resolve_source`).
COPY hooks /usr/local/share/ai-memory/hooks
ENV AI_MEMORY_DATA_DIR=/data
# Allow Docker Desktop's host alias by default so the macOS wrapper's
# thin-client commands — which reach the loopback-published server from a
# one-shot helper container via host.docker.internal — aren't rejected by the
# Host-header DNS-rebinding guard (issue #107). This widens only the *image*
# default; native (non-Docker) installs keep the loopback-only default, and
# exposed/homelab deployments still set their own `AI_MEMORY_ALLOWED_HOSTS`,
# which replaces this value entirely.
ENV AI_MEMORY_ALLOWED_HOSTS="localhost,127.0.0.1,::1,host.docker.internal"
# Tell the server it is containerised, so the unauthenticated-bind guard in
# `serve` knows the `0.0.0.0` bind below is a namespace requirement rather
# than evidence of network exposure (issue #407). `/.dockerenv` covers Docker
# and `/run/.containerenv` covers Podman; this makes the signal explicit and
# runtime-independent.
ENV AI_MEMORY_IN_CONTAINER=1
WORKDIR /data
EXPOSE 49374
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/ai-memory", "healthcheck", "--timeout-ms", "3000"]
# Reap orphaned grandchildren of helper processes while forwarding shutdown
# signals to the server (which handles SIGTERM and SIGINT itself).
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/ai-memory"]
CMD ["serve", "--transport", "http", "--bind", "0.0.0.0:49374", "--enable-web"]

FROM runtime-base AS runtime-prebuilt-amd64
COPY --chmod=0755 dist/docker/ai-memory-linux-x86_64/ai-memory /usr/local/bin/ai-memory
USER ai-memory

FROM runtime-base AS runtime-prebuilt-arm64
COPY --chmod=0755 dist/docker/ai-memory-linux-aarch64/ai-memory /usr/local/bin/ai-memory
USER ai-memory

FROM runtime-base AS runtime-source
COPY --from=builder /usr/local/bin/ai-memory /usr/local/bin/ai-memory
USER ai-memory
