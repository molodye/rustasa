# Stage 1: builder
# NOTE: rust:bookworm has NO riscv64 build; trixie is the first Debian whose
# rust image covers riscv64 — required for the RISC-V platform in CI.
FROM rust:trixie AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev build-essential \
    && rm -rf /var/lib/apt/lists/*

# generate lock + fetch deps once (cache layer).
# Cargo.lock is NOT committed to the repo; it is generated here at build time
# (from Cargo.toml, against the stub src) and reused for the real build below.
COPY Cargo.toml Cargo.lock* ./
RUN mkdir -p src && echo "" > src/lib.rs && echo "" > src/main.rs \
    && cargo generate-lockfile \
    && cargo fetch || true

# compile real source
COPY src ./src
COPY Cargo.lock* ./
# bake the build identity into the binary for the About panel: the git tag
# (e.g. v0.10.2) on tag builds, 'latest' on branch builds (binary then reports
# its Cargo package version instead).
ARG VERSION=dev
ENV RUSTASA_VERSION=${VERSION}
RUN cargo build --release --locked || cargo build --release

# Stage 2: runtime — MUST be the same Debian generation as the builder
# (rust:trixie above): the Rust binary dynamically links glibc, and a binary
# built against trixie's glibc 2.4x fails on bookworm's 2.36 with
# "GLIBC_2.xx not found". Same-release builder+runtime keeps them in step.
FROM debian:trixie-slim

# Debian slim images ship no locales: perl (samba/apache2 package config
# scripts) prints a "Setting locale failed" warning for every package.
# A fixed UTF-8 locale silences that build-time noise; nothing else needs it.
ENV LANG=C.UTF-8 LC_ALL=C.UTF-8

# Image metadata: VERSION is injected by CI at build time — the git tag
# (e.g. v0.10.2) on tag builds, 'latest' on branch builds — so
# `docker inspect ghcr.io/molodye/rustasa:v0.10.2` shows which release built this image.
ARG VERSION=dev
LABEL org.opencontainers.image.title="rustasa" \
      org.opencontainers.image.description="Lightweight CasaOS-lite NAS UI (single Rust binary)" \
      org.opencontainers.image.version=${VERSION} \
      org.opencontainers.image.source="https://github.com/molodye/rustasa"

# policy-rc.d prevents service packages from auto-starting (no init in container).
RUN echo '#!/bin/sh\nexit 101' > /usr/sbin/policy-rc.d && chmod +x /usr/sbin/policy-rc.d \
 && apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    samba samba-common-bin samba-vfs-modules \
    apache2 apache2-utils \
    smartmontools \
    openssh-client sshpass ca-certificates docker.io \
 && rm -f /usr/sbin/policy-rc.d \
 && rm -rf /var/lib/apt/lists/* \
 && groupadd -g 1001 data \
 && useradd -u 1000 -M -s /usr/sbin/nologin nas \
 && usermod -aG data www-data \
 && a2enmod dav dav_fs authn_file authz_user \
 && (a2dissite 000-default || true) \
 && echo "Listen 8081" > /etc/apache2/ports.conf \
 && printf '\n# rustasa-umask: group-writable WebDAV uploads\numask 0002\n' >> /etc/apache2/envvars

COPY --from=builder /app/target/release/rustasa /usr/local/bin/rustasa
COPY ui /ui

EXPOSE 8084 445 137/udp 138/udp 139 8081
WORKDIR /

# `rustasa version` prints the baked version — CI smoke test target and
# a quick sanity check on any machine (`docker run --rm img rustasa version`).
CMD ["sh", "-c", "service smbd start; service nmbd start; service apache2 start; exec rustasa"]
