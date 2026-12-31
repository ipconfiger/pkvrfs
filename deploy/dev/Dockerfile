# Containerized local development/test/e2e environment for KVS3.
#
# ALL builds, tests, e2e runs and CI checks for KVS3 must execute inside this
# image via scripts/dev-container.sh. Never run cargo/pytest/kvs3 hold on the
# desktop host: see dev-docs/事故报告-2026-12-30-OpenCode自动恢复导致会话被杀.md
# (a host-side "kvs3 hold" SIGTERM sweep killed the whole user session).
ARG PYTHON_IMAGE=docker.m.daocloud.io/library/python:3.12-slim
FROM ${PYTHON_IMAGE}

ARG RUST_VERSION=1.98.0
ARG RUFF_VERSION=0.17.8
ARG MYPY_VERSION=2.5.0
ARG PYTEST_VERSION=9.2.0
ARG PYTEST_COV_VERSION=7.1.0
ARG NUMPY_VERSION=2.5.5
ARG MATURIN_VERSION=1.17.1
ARG NEXTEST_VERSION=0.9.154
ARG ACTIONLINT_VERSION=1.7.7
ARG SHELLCHECK_VERSION=0.10.0
ARG LLVM_COV_VERSION=0.9.4

ENV DEBIAN_FRONTEND=noninteractive \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    PIP_DISABLE_PIP_VERSION_CHECK=1 \
    RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/opt/venv/bin:/usr/local/cargo/bin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential bubblewrap ca-certificates curl git jq libssl-dev \
      pkg-config procps util-linux xz-utils \
    && rm -rf /var/lib/apt/lists/*

# Pinned Rust toolchain from rust-toolchain.toml (rustfmt + clippy).
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup-init.sh \
    && sh /tmp/rustup-init.sh -y --no-modify-path --profile minimal \
       --default-toolchain "${RUST_VERSION}" --component rustfmt --component clippy \
    && rm -f /tmp/rustup-init.sh \
    && rustc --version && cargo --version && cargo fmt --version && cargo clippy --version

# Pinned cargo-llvm-cov + llvm-tools for the EN-24 coverage ratchet.
RUN rustup component add llvm-tools-preview --toolchain "${RUST_VERSION}" \
    && curl -fsSL "https://github.com/taiki-e/cargo-llvm-cov/releases/download/v${LLVM_COV_VERSION}/cargo-llvm-cov-x86_64-unknown-linux-gnu.tar.gz" \
       | tar -xz -C /usr/local/bin cargo-llvm-cov \
    && cargo llvm-cov --version

# Pinned Python test/lint tools in an isolated venv.
RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir \
       "pytest==${PYTEST_VERSION}" "pytest-cov==${PYTEST_COV_VERSION}" "numpy==${NUMPY_VERSION}" \
       "ruff==${RUFF_VERSION}" "mypy==${MYPY_VERSION}" "maturin==${MATURIN_VERSION}" \
    && /opt/venv/bin/pytest --version && /opt/venv/bin/ruff --version \
    && /opt/venv/bin/mypy --version && /opt/venv/bin/maturin --version

# Pinned CI helper tools (same versions as ci/tool-versions.toml).
RUN set -eux; \
    curl -fsSL -o /tmp/nextest.tar.gz \
      "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-x86_64-unknown-linux-gnu.tar.gz"; \
    tar -xzf /tmp/nextest.tar.gz -C /tmp cargo-nextest; \
    install -m 0755 /tmp/cargo-nextest /usr/local/bin/cargo-nextest; \
    rm -f /tmp/nextest.tar.gz /tmp/cargo-nextest; \
    curl -fsSL -o /tmp/actionlint.tar.gz \
      "https://github.com/rhysd/actionlint/releases/download/v${ACTIONLINT_VERSION}/actionlint_${ACTIONLINT_VERSION}_linux_amd64.tar.gz"; \
    echo "023070a287cd8cccd71515fedc843f1985bf96c436b7effaecce67290e7e0757  /tmp/actionlint.tar.gz" | sha256sum -c -; \
    tar -xzf /tmp/actionlint.tar.gz -C /usr/local/bin actionlint; \
    rm -f /tmp/actionlint.tar.gz; \
    curl -fsSL -o /tmp/shellcheck.tar.xz \
      "https://github.com/koalaman/shellcheck/releases/download/v${SHELLCHECK_VERSION}/shellcheck-v${SHELLCHECK_VERSION}.linux.x86_64.tar.xz"; \
    tar -xJf /tmp/shellcheck.tar.xz -C /tmp; \
    install -m 0755 "/tmp/shellcheck-v${SHELLCHECK_VERSION}/shellcheck" /usr/local/bin/shellcheck; \
    rm -rf /tmp/shellcheck.tar.xz "/tmp/shellcheck-v${SHELLCHECK_VERSION}"; \
    cargo nextest --version; actionlint --version; shellcheck --version | head -2

# Non-root uid 1000 matches the default desktop user. /cache holds persistent
# Docker volumes (cargo registry, target dir, wheels/site-packages).
RUN (getent group 1000 >/dev/null || groupadd -g 1000 kvsdev); \
    (getent passwd 1000 >/dev/null || useradd -m -u 1000 -g 1000 -s /bin/bash kvsdev); \
    mkdir -p /cache/cargo /cache/target /cache/wheels /cache/site /cache/home /home/kvsdev; \
    chown -R 1000:1000 /cache /home/kvsdev

ENV CARGO_HOME=/cache/cargo \
    CARGO_TARGET_DIR=/cache/target \
    HOME=/cache/home \
    PYTHONDONTWRITEBYTECODE=1 \
    KVS3_DEV_CONTAINER=1

WORKDIR /work
USER 1000:1000
