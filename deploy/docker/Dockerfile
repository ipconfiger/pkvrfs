ARG BASE_IMAGE=vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56
ARG RUST_VERSION=1.98.0
ARG KVS3_VERSION
ARG KVS3_BUILD_ID
ARG KVS3_SOURCE=https://github.com/ipconfiger/pkvrfs
ARG VLLM_COMMIT=unknown
ARG APT_MIRROR=
ARG RUSTUP_DIST_SERVER=https://static.rust-lang.org
ARG RUSTUP_UPDATE_ROOT=https://static.rust-lang.org/rustup

# -------- builder: builds kvs3 inside the exact vLLM base (ABI/glibc match) --------
FROM ${BASE_IMAGE} AS builder
ARG BASE_IMAGE
ARG RUST_VERSION
ARG KVS3_VERSION
ARG KVS3_BUILD_ID
ARG KVS3_SOURCE
ARG VLLM_COMMIT
ARG PIP_INDEX_URL=https://pypi.org/simple
ARG APT_MIRROR
ARG RUSTUP_DIST_SERVER
ARG RUSTUP_UPDATE_ROOT
ARG CARGO_REGISTRIES_CRATES_IO_INDEX=
USER root
ENV RUSTUP_HOME=/opt/rust/rustup \
    CARGO_HOME=/opt/rust/cargo \
    PATH=/opt/rust/cargo/bin:/root/.local/bin:${PATH}
RUN set -eux; \
    if [ -n "${APT_MIRROR}" ]; then \
      for f in /etc/apt/sources.list /etc/apt/sources.list.d/*; do \
        [ -f "$f" ] || continue; \
        sed -i -E "s#https?://(archive\.ubuntu\.com|security\.ubuntu\.com|deb\.debian\.org)/[^ ]*#${APT_MIRROR}#g" "$f" || true; \
      done; \
    fi; \
    apt-get update; \
    apt-get install -y --no-install-recommends build-essential curl ca-certificates python3-dev python3-venv python3-pip; \
    rm -rf /var/lib/apt/lists/*; \
    RUSTUP_DIST_SERVER="${RUSTUP_DIST_SERVER}" RUSTUP_UPDATE_ROOT="${RUSTUP_UPDATE_ROOT}" \
      curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs \
      | RUSTUP_DIST_SERVER="${RUSTUP_DIST_SERVER}" RUSTUP_UPDATE_ROOT="${RUSTUP_UPDATE_ROOT}" sh -s -- -y --no-modify-path --profile minimal --default-toolchain "${RUST_VERSION}"; \
    rustc --version; cargo --version
RUN set -eux; \
    python3 --version; \
    if [ -x /usr/bin/python3 ]; then /usr/bin/python3 --version; fi; \
    if [ ! -x /opt/build-venv/bin/python ]; then \
      if [ -x /usr/bin/python3 ]; then /usr/bin/python3 -m venv /opt/build-venv; \
      else python3 -m venv /opt/build-venv; fi; \
    fi; \
    PIP_INDEX_URL="${PIP_INDEX_URL}" /opt/build-venv/bin/pip install --no-cache-dir 'maturin>=1,<2'; \
    /opt/build-venv/bin/python --version; /opt/build-venv/bin/maturin --version
WORKDIR /src
COPY scripts/ /tmp/scripts/
COPY src/ ./
RUN set -eux; \
    [ -n "${KVS3_BUILD_ID}" ] || { echo "KVS3_BUILD_ID is required" >&2; exit 1; }; \
    export KVS3_BUILD_ID; \
    if [ -z "${KVS3_VERSION}" ]; then \
      KVS3_VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"; \
    fi; \
    [ -n "${KVS3_VERSION}" ] || { echo "KVS3_VERSION is required" >&2; exit 1; }; \
    if [ -n "${CARGO_REGISTRIES_CRATES_IO_INDEX}" ]; then export CARGO_REGISTRIES_CRATES_IO_INDEX; fi; \
    cargo build --release --locked -p kvs3-kvcat -p kvs3-mocks3; \
    mkdir -p /out/wheels; \
    /opt/build-venv/bin/maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out /out/wheels; \
    python3 /tmp/scripts/verify_wheel.py /out/wheels/kvs3-*.whl --version "${KVS3_VERSION}" --build-id "${KVS3_BUILD_ID}"; \
    install -m 0755 target/release/kvcat /out/kvcat; \
    install -m 0755 target/release/mocks3 /out/mocks3; \
    sha256sum /out/wheels/kvs3-*.whl /out/kvcat /out/mocks3 > /out/SHA256SUMS

FROM scratch AS export
COPY --from=builder /out/ /

# -------- artifacts: staged prebuilt inputs or exported builder output --------
FROM scratch AS artifacts
COPY artifacts/ /artifacts/

# -------- runtime: upstream vLLM 0.35.0 + tiny kvs3 layer --------
FROM ${BASE_IMAGE} AS runtime
ARG BASE_IMAGE
ARG TARGETARCH=amd64
ARG KVS3_VERSION
ARG KVS3_BUILD_ID
ARG KVS3_SOURCE
ARG VLLM_COMMIT
ARG WHEEL_SHA256=unknown
ARG KVCAT_SHA256=unknown
ARG MOCKS3_SHA256=unknown
USER root
WORKDIR /vllm-workspace
COPY --from=artifacts /artifacts/ /tmp/kvs3-artifacts/
COPY rootfs/usr/local/bin/kvs3 /usr/local/bin/kvs3
COPY rootfs/usr/local/bin/kvs3-entrypoint /usr/local/bin/kvs3-entrypoint
COPY rootfs/opt/kvs3/bin/kvs3-serve /opt/kvs3/bin/kvs3-serve
COPY rootfs/opt/kvs3/templates/ /opt/kvs3/templates/
COPY rootfs/opt/kvs3/README.md /opt/kvs3/README.md
COPY rootfs/opt/kvs3/fixtures/ /opt/kvs3/fixtures/
LABEL org.opencontainers.image.title="kvs3-vllm" \
      org.opencontainers.image.version="${KVS3_VERSION}" \
      org.opencontainers.image.revision="${KVS3_BUILD_ID}" \
      org.opencontainers.image.source="${KVS3_SOURCE}" \
      ai.vllm.build.commit="${VLLM_COMMIT}" \
      com.kvs3.vllm.version="0.35.0" \
      com.kvs3.kvs3.version="${KVS3_VERSION}" \
      com.kvs3.base.image="${BASE_IMAGE}" \
      com.kvs3.wheel.sha256="${WHEEL_SHA256}" \
      com.kvs3.kvcat.sha256="${KVCAT_SHA256}" \
      com.kvs3.mocks3.sha256="${MOCKS3_SHA256}"
RUN set -eux; \
    [ "${TARGETARCH}" = "amd64" ] || { echo "kvs3 image supports linux/amd64 only (got ${TARGETARCH})" >&2; exit 1; }; \
    [ -n "${KVS3_BUILD_ID}" ] || { echo "KVS3_BUILD_ID is required" >&2; exit 1; }; \
    mkdir -p /opt/kvs3/bin /opt/kvs3/site /opt/kvs3/wheel /opt/kvs3/provenance /opt/kvs3/templates /etc/kvs3 /models /var/log/kvs3 /run/kvs3; \
    install -m 0755 /tmp/kvs3-artifacts/kvcat /opt/kvs3/bin/kvcat; \
    install -m 0755 /tmp/kvs3-artifacts/mocks3 /opt/kvs3/bin/mocks3; \
    install -m 0644 /tmp/kvs3-artifacts/wheels/kvs3-*.whl /opt/kvs3/wheel/; \
    if [ -d /tmp/kvs3-artifacts/provenance ]; then cp -a /tmp/kvs3-artifacts/provenance/. /opt/kvs3/provenance/; fi; \
    python3 -c 'import glob,zipfile; zipfile.ZipFile(glob.glob("/opt/kvs3/wheel/kvs3-*.whl")[0]).extractall("/opt/kvs3/site")'; \
    chmod 0755 /usr/local/bin/kvs3 /usr/local/bin/kvs3-entrypoint /opt/kvs3/bin/kvs3-serve /opt/kvs3/bin/kvcat /opt/kvs3/bin/mocks3; \
    test "$(/opt/kvs3/bin/kvcat --build-id)" = "${KVS3_BUILD_ID}" || { echo "kvcat build id mismatch" >&2; exit 1; }; \
    test "$(/opt/kvs3/bin/mocks3 --build-id)" = "${KVS3_BUILD_ID}" || { echo "mocks3 build id mismatch" >&2; exit 1; }; \
    test "$(PYTHONPATH=/opt/kvs3/site python3 -c 'import kvs3._native as n; print(n.__build_id__())')" = "${KVS3_BUILD_ID}" || { echo "wheel build id mismatch" >&2; exit 1; }; \
    rm -rf /tmp/kvs3-artifacts /root/.cache/pip; \
    python3 --version; \
    PYTHONPATH=/opt/kvs3/site python3 -c 'import kvs3, kvs3._native, kvs3.tools.configure, kvs3.tools.lint, kvs3.tools.fingerprint; print("kvs3", kvs3.__version__)'; \
    PYTHONPATH=/opt/kvs3/site python3 -c 'import vllm; from kvs3 import vllm_tier; print("vllm", vllm.__version__)'; \
    PYTHONPATH=/opt/kvs3/site python3 -m kvs3.tools.configure --help >/dev/null; \
    /opt/kvs3/bin/kvcat --help >/dev/null; \
    /opt/kvs3/bin/mocks3 --help >/dev/null
ENV PATH="/opt/kvs3/bin:${PATH}" \
    PYTHONPATH="/opt/kvs3/site" \
    PYTHONDONTWRITEBYTECODE=1 \
    KVS3_HOME=/opt/kvs3 \
    KVS3_SITE=/opt/kvs3/site \
    KVS3_CONFIG_DIR=/etc/kvs3 \
    KVS3_MODEL_DIR=/models \
    KVS3_VLLM_CONFIG=/etc/kvs3/vllm-config.json \
    KVS3_VLLM_LOG=/var/log/kvs3/vllm.log \
    KVS3_AUTO_KV_CONFIG=1 \
    KVS3_PREFLIGHT_LINT=1 \
    KVS3_CHECK_TIMEOUT=30 \
    VLLM_USE_MODELSCOPE=false \
    HF_HUB_OFFLINE=1 \
    PYTHONUNBUFFERED=1
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/kvs3-entrypoint"]
CMD ["hold"]
