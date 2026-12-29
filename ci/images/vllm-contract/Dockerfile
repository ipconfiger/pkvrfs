ARG BASE_IMAGE=vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56
FROM ${BASE_IMAGE}
USER root

ENV VLLM_TARGET_DEVICE=cpu \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    HF_HUB_OFFLINE=1

COPY ci/requirements-contract.txt /tmp/kvs3-requirements-contract.txt
RUN python3 -m pip install --no-cache-dir --no-deps --require-hashes \
        -r /tmp/kvs3-requirements-contract.txt \
    && rm -f /tmp/kvs3-requirements-contract.txt \
    && python3 -c 'import pytest; print("pytest", pytest.__version__)'

WORKDIR /workspace
