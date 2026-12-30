# kvs3 + vLLM 0.35.0 Docker image

Build one image containing the official `vllm/vllm-openai:v0.35.0` runtime plus
kvs3 (`kvs3._native`, `configure`/`lint`/`fingerprint` tools, `kvcat`, `mocks3`,
templates, and thin CLI wrappers). Deploy by pulling/loading the image; operate
every model with direct `docker exec <container> kvs3 ...` commands.

## 1. Build/pack (one command)

```bash
# Default: builder stage runs inside the digest-pinned vLLM 0.35.0 image,
# builds kvs3 wheel + kvcat/mocks3, validates wheel contents, builds runtime image,
# smoke-tests it, and writes dist/kvs3-<版本>-vllm0.35.0-linux-amd64.tar.gz + .sha256.
deploy/docker/build-image.sh

# Optional: prebuilt artifacts (no builder network needed)
deploy/docker/build-image.sh --prebuilt --offline \
  --wheel dist/kvs3-<版本>-cp312-abi3-manylinux_2_34_x86_64.whl \
  --kvcat target/release/kvcat --mocks3 target/release/mocks3 \
  --no-save

# Optional: push to a registry instead of (or in addition to) saving tar
deploy/docker/build-image.sh --tag registry.example/kvs3:<版本>-vllm0.35.0 --push
```

Requirements: x86_64 Linux build host, Docker + buildx, network access for the
default in-image builder path (apt/rustup/cargo/pip), `python3` for wheel
validation and manifest output. If your Docker client uses a custom context
(e.g. a non-default runtime), select the normal daemon/buildx builder via env
`DOCKER_HOST=unix:///var/run/docker.sock BUILDX_BUILDER=default`.

Default base is pinned:
`vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56`
(mirror override: `--base-image docker.m.daocloud.io/vllm/vllm-openai:v0.35.0@sha256:...`).
The build fails if the wheel lacks `kvs3/tools/configure.py` or contains
`__pycache__`, and records wheel/kvcat/mocks3 sha256 values in image labels,
`/opt/kvs3/provenance/`, and `dist/kvs3-image-manifest.json`.

## 2. Deploy on two GPU hosts

Each host needs NVIDIA container toolkit and enough RAM/shm for
`cpu_bytes_to_use` (use `--ipc=host`, default Docker 64 MiB shm is too small).
Both hosts use the same image digest/model path/bucket/namespace; shared
RustFS and kvcat remain external services (kvcat/mocks3 are bundled for optional
colocated/test use).

### Host directories and credentials (both hosts)

```bash
sudo mkdir -p /srv/models /srv/kvs3/<model>/etc /srv/kvs3/<model>/logs
sudo install -m 0600 -o 2000 -g 0 creds.json /srv/kvs3/<model>/etc/creds.json
sudo install -m 0600 -o 2000 -g 0 kvcat.token /srv/kvs3/<model>/etc/kvcat.token
# creds.json: {"access_key_id":"...","secret_access_key":"...","session_token":null}
# kvcat.token: the kvcat data-plane bearer token (generate on the kvcat host with
#   umask 077; openssl rand -hex 32 > kvcat.token), identical on hosts A and B and
#   matching the kvcat server auth_token_file. The vLLM config's catalog_token_file
#   must point to /etc/kvs3/kvcat.token inside the container (0600).
# The image runs as UID 2000 (group 0), so bind-mounted credentials/tokens must be
# owned by 2000:0 with mode 0600 (a root-owned 0600 file is unreadable by the runtime user).
```

Load image on GPU hosts from the saved tar (air-gap friendly):

```bash
docker load -i kvs3-<版本>-vllm0.35.0-linux-amd64.tar.gz
# or: docker pull <registry>/kvs3@sha256:<digest>
```

### Start idle toolbox container on A and B

```bash
# A (HTTP port 8001; on B use --name kvs3-b and --port 8002 in serve)
docker run -d --name kvs3-a --restart unless-stopped \
  --gpus all --ipc=host --network host \
  -v /srv/models:/models:ro \
  -v /srv/kvs3/<model>/etc:/etc/kvs3 \
  -v /srv/kvs3/<model>/logs:/var/log/kvs3 \
  -e KVS3_MODEL_DIR=/models/<model> \
  -e KVS3_REVISION=local -e KVS3_QUANT=bf16 \
  kvs3:<版本>-vllm0.35.0 kvs3 hold
```

`--network host` keeps existing RustFS/kvcat/SSH-relay addresses and vLLM
ports directly reachable; `--ipc=host` supplies the shared memory vLLM/kvs3
needs. On SELinux-enforcing hosts add `:z` to bind mounts if access is denied
(e.g. `-v /srv/models:/models:ro,z`). For bridge networking replace `127.0.0.1` addresses and publish
`-p 8001:8001` + `--shm-size=...`.

### 1) plan (read-only)

```bash
docker exec kvs3-a kvs3 configure plan \
  --base /opt/kvs3/templates/llama31-8b.json \
  --model-dir /models/<model> --revision local --quant bf16 \
  --prefill-cost 5e-5,5e-10 \
  --bucket kv-<model> --endpoint http://rustfs:9000 \
  --catalog-url http://kvcat:7070 --credentials-file /etc/kvs3/creds.json \
  --fleet-size 2 --json
```

### 2) generate vllm-config.json

```bash
docker exec kvs3-a kvs3 configure generate \
  --base /opt/kvs3/templates/llama31-8b.json \
  --model-dir /models/<model> --revision local --quant bf16 \
  --prefill-cost 5e-5,5e-10 \
  --bucket kv-<model> --endpoint http://rustfs:9000 \
  --catalog-url http://kvcat:7070 --credentials-file /etc/kvs3/creds.json \
  --fleet-size 2 \
  --out /etc/kvs3/vllm-config.json \
  --report /etc/kvs3/generate-report.json --force
```

`kvs3 serve` automatically runs `lint` and injects `--kv-transfer-config`
plus `--enable-prefix-caching --prefix-caching-hash-algo sha256_cbor` unless
already supplied. It truncates `/var/log/kvs3/vllm.log` at each start for clean
runtime-log checks. For a calibration file use `--calibration /etc/kvs3/calibration.json`.

### 3) start vLLM (all normal vllm serve flags pass through)

```bash
docker exec -d kvs3-a kvs3 serve \
  --model /models/<model> --served-model-name qwen-kvs3 \
  --host 0.0.0.0 --port 8001 --max-model-len 4096 --block-size 16 \
  --gpu-memory-utilization 0.90 --enforce-eager --trust-remote-code
# add model-specific flags if needed, e.g. Qwen3.5-35B GPTQ:
#   --language-model-only --quantization moe_wna16 --cpu-offload-gb 4
# follow startup:
docker exec kvs3-a tail -n 100 /var/log/kvs3/vllm.log
```

### 4) post-start configure check

```bash
# Transparent configure check (exact kvs3.tools.configure check flags):
docker exec kvs3-a kvs3 configure check \
  --config /etc/kvs3/vllm-config.json \
  --model-dir /models/<model> --revision local --quant bf16 \
  --runtime-log /var/log/kvs3/vllm.log --json

# Convenience post-start check: waits for /health on the recorded port, then
# runs configure check with image defaults and tails the log on failure:
docker exec kvs3-a kvs3 check \
  --config /etc/kvs3/vllm-config.json \
  --model-dir /models/<model> --revision local --quant bf16 --json
```

### Lifecycle / other commands

```bash
docker exec kvs3-a kvs3 version
docker exec kvs3-a kvs3 lint --config /etc/kvs3/vllm-config.json
docker exec kvs3-a kvs3 kvcat --config /etc/kvs3/kvcat.toml   # optional colocated kvcat
docker exec kvs3-a kvs3 mocks3 --listen 127.0.0.1:9100        # tier-1 test only
docker stop kvs3-a   # kvs3 hold forwards SIGTERM to background vLLM processes
```

On B, repeat `plan/generate/serve/check` with port 8002 and B's reachable
`catalog_url`; keep `bucket`, `namespace.model_fp`, `endpoint`,
`catalog_meta_bucket`, `catalog_token_file`, and `namespace.hash_algo` identical to A,
and make sure `/srv/kvs3/<model>/etc/kvcat.token` (0600) matches the kvcat server's
`auth_token_file`.

## Upgrade / rollback

Pull/load the new image digest, `docker stop kvs3-a && docker rm kvs3-a`, and
run the new image with the same `/srv/models`, `/srv/kvs3/<model>/{etc,logs}`
volumes; config/creds/logs survive. Rollback by recreating with the previous
image digest. Upgrade kvcat before vLLM when the kvs3 engine/kvcat protocol changes.

## Non-root runtime and image variants (SE-04 / EN-17)

The production image runs as UID 2000 (group 0) and does not contain `mocks3`;
the test-only image is tagged with the `-test` suffix and adds `mocks3`.
Credentials and tokens mounted into the container must be mode `0600` and owned
by `2000:0`; a root-owned 0600 file is not readable by the non-root runtime user. Run with:

    docker run --user 2000:0 --cap-drop ALL --cap-add SYS_NICE \
      --security-opt no-new-privileges:true --ulimit memlock=-1:-1 ...

`/opt/kvs3/assert_image.sh --expect-user 2000` verifies production contents.
`kvs3 doctor` runs the read-only deployment self-check without starting vLLM.
