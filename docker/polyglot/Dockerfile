# Toolchains and respondami for agent and scoring runs.
# Multi-stage: the builder stage compiles respondami on the same
# glibc as the final stage, so the binary runs inside the
# container regardless of the host's toolchain. The harness
# (polyglot-bench) itself runs on the host and is built there.
# Build context is the repository root:
#   podman build -t respondami-polyglot:1 -f docker/polyglot/Dockerfile .
# Base image pinned by digest (buildpack-deps:jammy).
ARG BASE_IMAGE=buildpack-deps:jammy@sha256:222f1e60e65364f1cc494aedd1dee4ae0cf065d158d9f5e7aca0e72d1be82f2d

# Rust 1.95.0 pinned: newer than the 1.85 edition-2024 floor, and
# verified to build the locked workspace. cmake/perl/python3 feed
# the aws-lc-sys C build; buildpack-deps already ships gcc/make.
FROM ${BASE_IMAGE} AS builder
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      cmake perl python3 curl ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
      | sh -s -- -y --default-toolchain 1.95.0 --profile minimal \
    && rm -rf /root/.rustup/downloads
ENV PATH=/root/.cargo/bin:$PATH
COPY . /src
WORKDIR /src
RUN cargo build --release --locked -p respondami

FROM ${BASE_IMAGE}

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      cmake python3 python3-pip openjdk-21-jdk-headless unzip git \
      libboost-date-time-dev libtbb-dev \
    && rm -rf /var/lib/apt/lists/*
# pytest 8.3.4 plus its pinned dependency closure, installed with
# --require-hashes so a tampered wheel fails the build instead of
# silently changing the test runner (hashes from PyPI, 2026-12-24).
RUN printf '%s\n' \
        'pytest==8.3.4 --hash=sha256:50e16d954148559c9a74109af1eaf0c945ba2d8f30f0a3d3335edde19788b6f6' \
        'pluggy==1.6.0 --hash=sha256:e920276dd6813095e9377c0bc5566d94c932c33b27a3e3945d8389c374dd4746' \
        'iniconfig==2.0.0 --hash=sha256:b6a85871a79d2e3b22d2d1b94ac2824226a63c6b741c88f7ae975f18b6778374' \
        'packaging==25.0 --hash=sha256:29572ef2b1f17581046b3a2227d5c611fb25ec70ca1ba8554b24b0e69331a484' \
        'exceptiongroup==1.3.1 --hash=sha256:a7a39a3bd276781e98394987d3a5701d0c4edffb633bb7a5144577f82c773598' \
        'tomli==2.4.1 --hash=sha256:0d85819802132122da43cb86656f8d1f8c6587d54ae7dcaf30e90533028b49fe' \
        'typing-extensions==4.16.0 --hash=sha256:481caa481374e813c1b176ada14e97f1f67a4539ce9cfeb3f350d78d6370c2e8' \
        > /tmp/pytest-requirements.txt \
    && pip3 install --no-cache-dir --require-hashes -r /tmp/pytest-requirements.txt \
    && rm /tmp/pytest-requirements.txt

# Go 1.22.10, verified against the official .sha256 published by go.dev.
# Resolve the tarball architecture from the build host's uname -m.
RUN set -eux; \
    case "$(uname -m)" in \
        x86_64) GOARCH=amd64 ;; \
        aarch64|arm64) GOARCH=arm64 ;; \
        *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/go.tar.gz "https://go.dev/dl/go1.22.10.linux-${GOARCH}.tar.gz" \
    && curl -fsSL "https://dl.google.com/go/go1.22.10.linux-${GOARCH}.tar.gz.sha256" -o /tmp/go.sha256 \
    && echo "$(cat /tmp/go.sha256)  /tmp/go.tar.gz" | sha256sum -c - \
    && tar -C /usr/local -xzf /tmp/go.tar.gz && rm /tmp/go.tar.gz /tmp/go.sha256
ENV PATH=/usr/local/go/bin:$PATH GOTOOLCHAIN=local

# Rust 1.100.1 (pinned; the rustup bootstrap script is downloaded
# and hash-verified before execution — refresh RUSTUP_SCRIPT_SHA256
# when the upstream script changes, and re-pin the toolchain).
ENV RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo PATH=/usr/local/cargo/bin:$PATH
ARG RUSTUP_SCRIPT_SHA256=ebecdaf415e016c8f33721c5f8fddcd6bfb50e35a571113ff581baa9de4283a1
RUN set -eux; \
    curl -fsSL -o /tmp/rustup-init.sh https://sh.rustup.rs \
    && echo "$RUSTUP_SCRIPT_SHA256  /tmp/rustup-init.sh" | sha256sum -c - \
    && sh /tmp/rustup-init.sh -y --profile minimal --default-toolchain 1.100.1 \
    && rm /tmp/rustup-init.sh

# Node 20.20.2, verified against the official SHASUMS256.txt from
# nodejs.org (the 20.x line is what every JavaScript exercise's
# package.json asks for) and the jest toolchain every JavaScript
# exercise's package.json asks for. Architecture is resolved from
# `uname -m` like the Go install, and the hash comes from the
# published checksum file rather than a hard-coded x64 value.
RUN set -eux; \
    case "$(uname -m)" in \
        x86_64) NODEARCH=x64 ;; \
        aarch64|arm64) NODEARCH=arm64 ;; \
        *) echo "unsupported architecture: $(uname -m)" >&2; exit 1 ;; \
    esac; \
    curl -fsSL -o /tmp/node.tar.xz "https://nodejs.org/dist/v20.20.2/node-v20.20.2-linux-${NODEARCH}.tar.xz" \
    && curl -fsSL https://nodejs.org/dist/v20.20.2/SHASUMS256.txt -o /tmp/SHASUMS256.txt \
    && expected="$(awk -v f="node-v20.20.2-linux-${NODEARCH}.tar.xz" '$2 == f { print $1 }' /tmp/SHASUMS256.txt)" \
    && [ -n "$expected" ] \
    && echo "$expected  /tmp/node.tar.xz" | sha256sum -c - \
    && tar -C /usr/local --strip-components=1 -xf /tmp/node.tar.xz && rm /tmp/node.tar.xz /tmp/SHASUMS256.txt
COPY docker/polyglot/npm-install/package.json docker/polyglot/npm-install/package-lock.json /npm-install/
RUN cd /npm-install && npm ci --no-audit --no-fund

# Gradle 8.7, verified against the official .sha256 published by
# services.gradle.org.
RUN curl -fsSL -o /tmp/gradle.zip https://services.gradle.org/distributions/gradle-8.7-bin.zip \
    && curl -fsSL https://services.gradle.org/distributions/gradle-8.7-bin.zip.sha256 -o /tmp/gradle.sha256 \
    && echo "$(cat /tmp/gradle.sha256)  /tmp/gradle.zip" | sha256sum -c - \
    && unzip -q /tmp/gradle.zip -d /opt && mv /opt/gradle-8.7 /opt/gradle && rm /tmp/gradle.zip /tmp/gradle.sha256
ENV PATH=/opt/gradle/bin:$PATH

# Fill the dependency caches so the --offline cargo/gradle runs below
# and at scoring time hit warm caches instead of the network. The warm
# fixtures cover only the dependencies of the warm/{java,rust,go} sample
# projects (plus the npm-install manifest); exercises needing other
# dependencies still fail under --offline, which is expected.
COPY docker/polyglot/warm /warm
RUN cd /warm/java && gradle test --no-daemon --console=plain && rm -rf build .gradle
RUN cd /warm/rust && cargo fetch && cargo test && rm -rf target
RUN cd /warm/go && go test ./...
ENV CARGO_NET_OFFLINE=true

# Binary built in the builder stage (same glibc as this stage).
COPY --from=builder /src/target/release/respondami /usr/local/bin/
RUN rm -rf /warm
