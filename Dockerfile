# Stage 1: builder
FROM rust:bookworm AS builder
WORKDIR /app

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev build-essential \
    && rm -rf /var/lib/apt/lists/*

# generate lock + fetch deps once (cache layer)
COPY Cargo.toml ./
RUN mkdir -p src && echo "" > src/lib.rs && echo "" > src/main.rs \
    && cargo generate-lockfile \
    && cargo fetch || true

# compile real source
COPY src ./src
# bake the git tag (e.g. v0.8) into the binary for the About panel
ARG VERSION=dev
ENV RUSTASA_VERSION=${VERSION}
RUN cargo build --release

# Stage 2: runtime
FROM debian:bookworm-slim

# Image metadata: VERSION is injected by CI (github.ref_name, e.g. v0.6) at build time,
# so `docker inspect ghcr.io/molodye/rustasa:v0.6` shows which release built this image.
ARG VERSION=dev
LABEL org.opencontainers.image.title="rustasa" \
      org.opencontainers.image.description="Lightweight CasaOS-lite NAS UI (single Rust binary)" \
      org.opencontainers.image.version=${VERSION} \
      org.opencontainers.image.source="https://github.com/molodye/rustasa"

# policy-rc.d prevents service packages from auto-starting (no init in container).
RUN echo '#!/bin/sh\nexit 101' > /usr/sbin/policy-rc.d && chmod +x /usr/sbin/policy-rc.d \
 && apt-get update \
 && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    samba samba-common-bin \
    apache2 apache2-utils \
    openssh-client sshpass ca-certificates docker.io \
 && rm -f /usr/sbin/policy-rc.d \
 && rm -rf /var/lib/apt/lists/* \
 && a2enmod dav dav_fs \
 && (a2dissite 000-default || true) \
 && echo "Listen 8081" > /etc/apache2/ports.conf

COPY --from=builder /app/target/release/rustasa /usr/local/bin/rustasa
COPY ui /ui

EXPOSE 8084 445 137/udp 138/udp 139 8081
WORKDIR /

CMD ["sh", "-c", "service smbd start; service nmbd start; service apache2 start; exec rustasa"]
