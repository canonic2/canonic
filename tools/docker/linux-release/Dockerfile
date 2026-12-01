# Pinned GNU/Linux release environment: Ubuntu 22.04 (glibc 2.35) with a
# `verifier` stage that checks packaged archives and a `builder` stage that
# compiles them. See README.md for how to build and run each stage.
ARG BASE_IMAGE

# Node 24, checked against the SHA-256 that nodejs.org publishes for it.
FROM ${BASE_IMAGE} AS node
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && version=24.23.0 \
    && case "${TARGETARCH}" in \
        amd64) node_arch=x64 sha256=87245483164e626bcc267117435d5642609c53df37a26cc51d9545cc9956b49a ;; \
        arm64) node_arch=arm64 sha256=bf65da170e4379961830989f2ae8e56cc537797ff836568da955ea66a267a7fd ;; \
        *) exit 1 ;; \
    esac \
    && curl --fail --silent --show-error --location \
        "https://nodejs.org/dist/v${version}/node-v${version}-linux-${node_arch}.tar.gz" -o /tmp/node.tar.gz \
    && echo "${sha256}  /tmp/node.tar.gz" | sha256sum --check \
    && mkdir /opt/node \
    && tar -xzf /tmp/node.tar.gz -C /opt/node --strip-components=1 \
    && rm /tmp/node.tar.gz

FROM ${BASE_IMAGE} AS verifier
ARG BASE_IMAGE
RUN apt-get update \
    && apt-get install -y --no-install-recommends binutils libstdc++6 libatomic1 \
    && rm -rf /var/lib/apt/lists/*
COPY --from=node /opt/node/bin/node /usr/local/bin/node
COPY --from=node /opt/node/LICENSE /usr/local/share/doc/node/LICENSE
COPY package.json verify.ts elf.ts archive.ts smoke.ts /opt/canonic/linux-release/
ENV CANONIC_LINUX_BASE_IMAGE=${BASE_IMAGE}
ENV XDG_CACHE_HOME=/tmp/cache XDG_CONFIG_HOME=/tmp/config XDG_DATA_HOME=/tmp/data XDG_STATE_HOME=/tmp/state

FROM verifier AS builder
ARG TARGETARCH
RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates curl pkg-config perl \
        gcc-x86-64-linux-gnu g++-x86-64-linux-gnu gcc-aarch64-linux-gnu g++-aarch64-linux-gnu \
        openjdk-17-jdk-headless \
    && rm -rf /var/lib/apt/lists/* \
    && case "${TARGETARCH}" in amd64) rust_host=x86_64 ;; arm64) rust_host=aarch64 ;; *) exit 1 ;; esac \
    && url="https://static.rust-lang.org/rustup/archive/1.28.2/${rust_host}-unknown-linux-gnu/rustup-init" \
    && curl --fail --silent --show-error --location "$url" -o /usr/local/bin/rustup-init \
    && curl --fail --silent --show-error --location "$url.sha256" -o /tmp/rustup-init.sha256 \
    && cd /usr/local/bin && sha256sum --check /tmp/rustup-init.sha256 \
    && chmod 0755 rustup-init
ENV CARGO_HOME=/cache/cargo RUSTUP_HOME=/cache/rustup CARGO_TARGET_DIR=/cache/target
ENV PATH=/cache/cargo/bin:$PATH
