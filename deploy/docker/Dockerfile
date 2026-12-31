# syntax=docker/dockerfile:1.7
# EN-17 image pipeline: one artifact recipe, repo-root allowlisted context,
# production image has kvcat + wheel only; mocks3 lives only in the -test image.
ARG BUILDER_IMAGE=quay.io/pypa/manylinux_2_34_x86_64@sha256:648de44f9eb166d6289cc411c16a8a23d7d138ddafac71c1e265cd6ac6459156
ARG BASE_IMAGE=vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56
ARG RUST_VERSION=1.98.0
ARG MATURIN_VERSION=1.17.1
ARG PYTHON_ARTIFACTS=3.12
ARG SOURCE_DATE_EPOCH=315532800
ARG KVS3_VERSION
ARG KVS3_BUILD_ID
ARG KVS3_SOURCE=https://github.com/ipconfiger/pkvrfs
ARG VLLM_COMMIT=unknown

FROM ${BUILDER_IMAGE} AS builder
ARG RUST_VERSION
ARG MATURIN_VERSION
ARG PYTHON_ARTIFACTS
ARG KVS3_BUILD_ID
ARG SOURCE_DATE_EPOCH
WORKDIR /src
COPY . .
RUN set -eux; \
    [ -n "${KVS3_BUILD_ID}" ] || { echo "KVS3_BUILD_ID is required" >&2; exit 1; }; \
    KVS3_BUILD_ID="${KVS3_BUILD_ID}" RUST_VERSION="${RUST_VERSION}" \
      MATURIN_VERSION="${MATURIN_VERSION}" PYTHON_ARTIFACTS="${PYTHON_ARTIFACTS}" \
      SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH}" \
      deploy/docker/scripts/build-artifacts.sh /out

# Default artifact source: the builder stage.  Override with
# --build-context artifacts=<dir> to reuse prebuilt artifacts without building.
FROM scratch AS artifacts
COPY --from=builder /out/ /

FROM ${BASE_IMAGE} AS runtime
ARG BASE_IMAGE
ARG KVS3_VERSION
ARG KVS3_BUILD_ID
ARG KVS3_SOURCE
ARG VLLM_COMMIT
ARG RUST_VERSION
USER root
WORKDIR /vllm-workspace
COPY deploy/docker/rootfs/usr/local/bin/kvs3 /usr/local/bin/kvs3
COPY deploy/docker/rootfs/usr/local/bin/kvs3-entrypoint /usr/local/bin/kvs3-entrypoint
COPY deploy/docker/rootfs/opt/kvs3/bin/kvs3-serve /opt/kvs3/bin/kvs3-serve
COPY deploy/docker/rootfs/opt/kvs3/README.md /opt/kvs3/README.md
COPY deploy/vllm/*.json /opt/kvs3/templates/
COPY deploy/docker/fixtures/ /opt/kvs3/fixtures/
COPY deploy/docker/scripts/assert_image.sh /opt/kvs3/assert_image.sh
COPY scripts/kvs3_doctor.py /opt/kvs3/scripts/kvs3_doctor.py
LABEL org.opencontainers.image.title="kvs3-vllm" \
      org.opencontainers.image.version="${KVS3_VERSION}" \
      org.opencontainers.image.revision="${KVS3_BUILD_ID}" \
      org.opencontainers.image.source="${KVS3_SOURCE}" \
      ai.vllm.build.commit="${VLLM_COMMIT}" \
      com.kvs3.vllm.version="0.35.0" \
      com.kvs3.kvs3.version="${KVS3_VERSION}" \
      com.kvs3.base.image="${BASE_IMAGE}" \
      com.kvs3.rust.version="${RUST_VERSION}"
RUN --mount=type=bind,from=artifacts,target=/a,ro set -eux; \
    [ -n "${KVS3_BUILD_ID}" ] || { echo "KVS3_BUILD_ID is required" >&2; exit 1; }; \
    cd /a; \
    sha256sum -c SHA256SUMS; \
    mkdir -p /opt/kvs3/bin /opt/kvs3/site /opt/kvs3/provenance /etc/kvs3 /models /var/log/kvs3 /run/kvs3 /run/kvs3-serve; \
    install -D -m 0755 /a/bin/kvcat /opt/kvs3/bin/kvcat; \
    if [ -f /a/MANIFEST.json ]; then install -m 0644 /a/MANIFEST.json /opt/kvs3/provenance/manifest.json; fi; \
    if [ -f /a/SHA256SUMS ]; then install -m 0644 /a/SHA256SUMS /opt/kvs3/provenance/SHA256SUMS; fi; \
    python3 -m pip install --no-deps --no-index --no-compile --target /opt/kvs3/site /a/wheel/kvs3-*.whl; \
    chmod 0755 /usr/local/bin/kvs3 /usr/local/bin/kvs3-entrypoint /opt/kvs3/bin/kvs3-serve /opt/kvs3/bin/kvcat /opt/kvs3/assert_image.sh /opt/kvs3/scripts/kvs3_doctor.py; \
    test "$(/opt/kvs3/bin/kvcat --build-id)" = "${KVS3_BUILD_ID}" || { echo "kvcat build id mismatch" >&2; exit 1; }; \
    test "$(PYTHONPATH=/opt/kvs3/site python3 -c 'import kvs3._native as n; print(n.__build_id__())')" = "${KVS3_BUILD_ID}" || { echo "wheel build id mismatch" >&2; exit 1; }; \
    rm -rf /root/.cache/pip /opt/kvs3/site/**/__pycache__; \
    chown -R 2000:0 /opt/kvs3 /etc/kvs3 /var/log/kvs3 /run/kvs3 /run/kvs3-serve /models; \
    chmod -R g+w /etc/kvs3 /var/log/kvs3 /run/kvs3 /run/kvs3-serve; \
    PYTHONPATH=/opt/kvs3/site python3 -c 'import kvs3, kvs3._native, kvs3.tools.configure, kvs3.tools.lint, kvs3.tools.fingerprint; print("kvs3", kvs3.__version__)'; \
    PYTHONPATH=/opt/kvs3/site python3 -c 'import vllm; from kvs3 import vllm_tier; print("vllm", vllm.__version__)'; \
    PYTHONPATH=/opt/kvs3/site python3 -m kvs3.tools.configure --help >/dev/null; \
    /opt/kvs3/bin/kvcat --help >/dev/null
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
USER 2000:0
HEALTHCHECK --interval=30s --timeout=10s --start-period=60s --retries=3 \
  CMD ["/bin/sh", "-c", "kvs3 probe live; [ $? -ne 10 ]"]
ENTRYPOINT ["/usr/local/bin/kvs3-entrypoint"]
CMD ["serve"]

# Test-only image: same runtime plus mocks3; tag with -test, never publish.
FROM runtime AS runtime-test
USER root
RUN --mount=type=bind,from=artifacts,target=/a,ro set -eux; \
    install -D -m 0755 /a/bin/mocks3 /opt/kvs3/bin/mocks3
USER 2000:0

# Release is intentionally the last stage: a plain docker build without --target
# produces the clean production image (no mocks3).
FROM runtime AS release
