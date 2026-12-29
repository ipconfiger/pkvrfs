#!/usr/bin/env bash
set -euo pipefail
shopt -s nullglob

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$ROOT"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
[ -n "$VERSION" ] || { echo "build-image: error: cannot read workspace version from Cargo.toml" >&2; exit 1; }
KVS3_VERSION="$VERSION"
DEFAULT_TAG="kvs3:${VERSION}-vllm0.35.0"
DEFAULT_SAVE_TAR="dist/kvs3-${VERSION}-vllm0.35.0-linux-amd64.tar.gz"
TAG="${TAG:-$DEFAULT_TAG}"
BASE_IMAGE="${BASE_IMAGE:-vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56}"
PLATFORM="${PLATFORM:-linux/amd64}"
RUST_VERSION="${RUST_VERSION:-1.98.0}"
KVS3_SOURCE="${KVS3_SOURCE:-https://github.com/ipconfiger/pkvrfs}"
PIP_INDEX_URL="${PIP_INDEX_URL:-https://pypi.org/simple}"
APT_MIRROR="${APT_MIRROR:-}"
RUSTUP_DIST_SERVER="${RUSTUP_DIST_SERVER:-https://static.rust-lang.org}"
RUSTUP_UPDATE_ROOT="${RUSTUP_UPDATE_ROOT:-https://static.rust-lang.org/rustup}"
CARGO_REGISTRIES_CRATES_IO_INDEX="${CARGO_REGISTRIES_CRATES_IO_INDEX:-}"
SAVE_TAR="${SAVE_TAR:-$DEFAULT_SAVE_TAR}"
MANIFEST="${MANIFEST:-dist/kvs3-image-manifest.json}"
SAVE=1
PUSH=0
OFFLINE=0
NO_CACHE=0
PREBUILT=0
SMOKE=1
GPU_SMOKE=0
DRY_RUN=0
ALLOW_TAG_BASE=0
WHEEL=""
KVCAT=""
MOCKS3=""

die() { echo "build-image: error: $*" >&2; exit 1; }
log() { echo "==> $*"; }
usage() {
  cat <<EOF
Usage: deploy/docker/build-image.sh [options]

Builds the kvs3 + vLLM 0.35.0 image. Default path requires only Docker/buildx and
network: a builder stage inside the pinned vLLM base compiles kvs3 wheel +
kvcat/mocks3, validates the wheel, then the runtime stage copies only artifacts.
A compressed docker-save tar and sha256 are written by default for two-host deploy.

Options:
  --tag REF              image tag (default $DEFAULT_TAG)
  --base-image REF       pinned base (default vllm/vllm-openai:v0.35.0@sha256:626d4b...)
  --platform linux/amd64 only supported platform
  --rust-version VER     Rust toolchain installed in builder stage (default 1.98.0)
  --apt-mirror URL       optional apt mirror base URL for builder stage (e.g. http://mirrors.aliyun.com/ubuntu)
  --pip-index-url URL    PyPI index for maturin install (default https://pypi.org/simple)
  --rustup-dist-server URL   rustup distribution mirror (default https://static.rust-lang.org)
  --rustup-update-root URL   rustup update mirror (default https://static.rust-lang.org/rustup)
  --cargo-index URL      optional sparse crates.io index mirror for builder
  --prebuilt             use local artifacts instead of the in-image builder stage
  --wheel PATH           prebuilt kvs3 cp312-abi3 manylinux_2_34 wheel
  --kvcat PATH           prebuilt kvcat binary
  --mocks3 PATH          prebuilt mocks3 binary
  --offline              require local base image; only valid with --prebuilt/artifact flags
  --no-cache             pass --no-cache to buildx
  --no-smoke             skip image smoke checks
  --gpu-smoke            also run a torch CUDA available check (needs --gpus all)
  --no-save              do not write the docker-save tar
  --save PATH            tar.gz output path (default $DEFAULT_SAVE_TAR)
  --push                 docker push TAG after smoke tests
  --allow-tag-base       allow a base image tag without @sha256 (not recommended)
  --dry-run              print resolved inputs and exit
  -h, --help             show this help
EOF
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --tag) TAG="$2"; shift 2 ;;
    --tag=*) TAG="${1#*=}"; shift ;;
    --base-image) BASE_IMAGE="$2"; shift 2 ;;
    --base-image=*) BASE_IMAGE="${1#*=}"; shift ;;
    --platform) PLATFORM="$2"; shift 2 ;;
    --platform=*) PLATFORM="${1#*=}"; shift ;;
    --rust-version) RUST_VERSION="$2"; shift 2 ;;
    --rust-version=*) RUST_VERSION="${1#*=}"; shift ;;
    --apt-mirror) APT_MIRROR="$2"; shift 2 ;;
    --apt-mirror=*) APT_MIRROR="${1#*=}"; shift ;;
    --pip-index-url) PIP_INDEX_URL="$2"; shift 2 ;;
    --pip-index-url=*) PIP_INDEX_URL="${1#*=}"; shift ;;
    --rustup-dist-server) RUSTUP_DIST_SERVER="$2"; shift 2 ;;
    --rustup-dist-server=*) RUSTUP_DIST_SERVER="${1#*=}"; shift ;;
    --rustup-update-root) RUSTUP_UPDATE_ROOT="$2"; shift 2 ;;
    --rustup-update-root=*) RUSTUP_UPDATE_ROOT="${1#*=}"; shift ;;
    --cargo-index) CARGO_REGISTRIES_CRATES_IO_INDEX="$2"; shift 2 ;;
    --cargo-index=*) CARGO_REGISTRIES_CRATES_IO_INDEX="${1#*=}"; shift ;;
    --prebuilt) PREBUILT=1; shift ;;
    --wheel) WHEEL="$2"; shift 2 ;;
    --wheel=*) WHEEL="${1#*=}"; shift ;;
    --kvcat) KVCAT="$2"; shift 2 ;;
    --kvcat=*) KVCAT="${1#*=}"; shift ;;
    --mocks3) MOCKS3="$2"; shift 2 ;;
    --mocks3=*) MOCKS3="${1#*=}"; shift ;;
    --offline) OFFLINE=1; shift ;;
    --no-cache) NO_CACHE=1; shift ;;
    --no-smoke) SMOKE=0; shift ;;
    --gpu-smoke) GPU_SMOKE=1; shift ;;
    --no-save) SAVE=0; shift ;;
    --save) SAVE=1; SAVE_TAR="$2"; shift 2 ;;
    --save=*) SAVE=1; SAVE_TAR="${1#*=}"; shift ;;
    --push) PUSH=1; shift ;;
    --allow-tag-base) ALLOW_TAG_BASE=1; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown option $1 (try --help)" ;;
  esac
done

[ "$PLATFORM" = "linux/amd64" ] || die "only linux/amd64 is supported (got $PLATFORM)"
[ "$(uname -m)" = "x86_64" ] || die "build host must be x86_64"
command -v docker >/dev/null 2>&1 || die "docker CLI not found"
docker buildx version >/dev/null 2>&1 || die "docker buildx is required"

INPUTS=(Cargo.toml Cargo.lock rust-toolchain.toml pyproject.toml crates python deploy)
HEAD_ID=""
if [ "$(git -C "$ROOT" rev-parse --show-toplevel 2>/dev/null || true)" = "$ROOT" ]; then
  HEAD_ID="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || true)"
fi
BUILD_ID="${KVS3_BUILD_ID:-$HEAD_ID}"
[[ "$BUILD_ID" =~ ^[0-9a-f]{40}$ ]] || die "缺少构建标识：在 git 工作区运行，或设置 KVS3_BUILD_ID"
if [ -n "$HEAD_ID" ]; then
  [ "$BUILD_ID" = "$HEAD_ID" ] || die "KVS3_BUILD_ID 与工作区提交不一致"
  [ -z "$(git -C "$ROOT" status --porcelain -- "${INPUTS[@]}")" ] || die "构建输入有未提交或未跟踪的文件，拒绝构建"
fi

BASE_DIGEST=""
if [[ "$BASE_IMAGE" =~ @sha256:([0-9a-f]{64})$ ]]; then
  BASE_DIGEST="${BASH_REMATCH[1]}"
elif [ "$ALLOW_TAG_BASE" != "1" ]; then
  die "BASE_IMAGE must be pinned as repo@sha256:<64hex> (or pass --allow-tag-base): $BASE_IMAGE"
fi

if [ -n "$WHEEL" ] || [ -n "$KVCAT" ] || [ -n "$MOCKS3" ]; then
  PREBUILT=1
fi
if [ "$PREBUILT" = "1" ]; then
  if [ -z "$WHEEL" ]; then
    wheels=(dist/kvs3-*.whl)
    [ "${#wheels[@]}" -gt 0 ] || die "--prebuilt needs --wheel or dist/kvs3-*.whl"
    WHEEL="${wheels[-1]}"
  fi
  [ -n "$KVCAT" ] || KVCAT="$ROOT/target/release/kvcat"
  [ -n "$MOCKS3" ] || MOCKS3="$ROOT/target/release/mocks3"
  [ -f "$WHEEL" ] || die "wheel not found: $WHEEL"
  [ -x "$KVCAT" ] || die "kvcat not executable: $KVCAT"
  [ -x "$MOCKS3" ] || die "mocks3 not executable: $MOCKS3"
else
  [ "$OFFLINE" = "0" ] || die "--offline requires --prebuilt (and explicit artifacts)"
fi

if [ "$DRY_RUN" = "1" ]; then
  echo "DRY RUN"
  echo "TAG=$TAG"
  echo "KVS3_VERSION=$KVS3_VERSION"
  echo "BUILD_ID=$BUILD_ID"
  echo "KVS3_SOURCE=$KVS3_SOURCE"
  echo "BASE_IMAGE=$BASE_IMAGE"
  echo "BASE_DIGEST=$BASE_DIGEST"
  echo "PLATFORM=$PLATFORM"
  echo "PREBUILT=$PREBUILT"
  echo "OFFLINE=$OFFLINE"
  echo "SAVE=$SAVE SAVE_TAR=$SAVE_TAR"
  echo "PUSH=$PUSH SMOKE=$SMOKE GPU_SMOKE=$GPU_SMOKE"
  exit 0
fi

if [ "$OFFLINE" = "1" ]; then
  docker image inspect "$BASE_IMAGE" >/dev/null 2>&1 || die "offline: base image not present locally: $BASE_IMAGE"
else
  log "pulling base image $BASE_IMAGE"
  docker pull --platform "$PLATFORM" "$BASE_IMAGE"
fi

VLLM_COMMIT="${VLLM_COMMIT:-}"
if [ -z "$VLLM_COMMIT" ]; then
  VLLM_COMMIT="$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$BASE_IMAGE" 2>/dev/null || true)"
fi
case "$VLLM_COMMIT" in ''|'<no value>') VLLM_COMMIT="unknown" ;; esac

include_repo_files=1
command -v python3 >/dev/null 2>&1 || die "python3 is required on the build host for wheel verification/manifest"

BUILD_DIR="$ROOT/.build/docker"
rm -rf "$BUILD_DIR"
CTX="$BUILD_DIR/context"
mkdir -p "$CTX/rootfs" "$CTX/scripts" "$CTX/src" "$CTX/artifacts" "$BUILD_DIR/artifacts/wheels"
cp -a deploy/docker/rootfs/. "$CTX/rootfs/"
mkdir -p "$CTX/rootfs/opt/kvs3/templates" "$CTX/rootfs/opt/kvs3/fixtures"
cp deploy/vllm/*.json "$CTX/rootfs/opt/kvs3/templates/"
cp -a deploy/docker/fixtures/. "$CTX/rootfs/opt/kvs3/fixtures/"
cp deploy/docker/scripts/*.py "$CTX/scripts/"
cp deploy/docker/Dockerfile "$CTX/Dockerfile"
cp Cargo.toml Cargo.lock pyproject.toml "$CTX/src/"
tar -C "$ROOT" --exclude='__pycache__' --exclude='*.pyc' --exclude='*.so' --exclude='dist' --exclude='target' -cf - crates python | tar -C "$CTX/src" -xf -
find "$CTX" -type d -name __pycache__ -prune -exec rm -rf {} +
find "$CTX" -name '*.pyc' -delete

if [ "$PREBUILT" = "1" ]; then
  log "using prebuilt artifacts"
  cp "$WHEEL" "$BUILD_DIR/artifacts/wheels/"
  install -m 0755 "$KVCAT" "$BUILD_DIR/artifacts/kvcat"
  install -m 0755 "$MOCKS3" "$BUILD_DIR/artifacts/mocks3"
else
  log "building kvs3 artifacts inside pinned base (builder stage)"
  build_args=(--build-arg "BASE_IMAGE=$BASE_IMAGE" --build-arg "RUST_VERSION=$RUST_VERSION"
              --build-arg "KVS3_VERSION=$KVS3_VERSION" --build-arg "KVS3_BUILD_ID=$BUILD_ID"
              --build-arg "KVS3_SOURCE=$KVS3_SOURCE" --build-arg "VLLM_COMMIT=$VLLM_COMMIT"
              --build-arg "PIP_INDEX_URL=$PIP_INDEX_URL"
              --build-arg "APT_MIRROR=$APT_MIRROR"
              --build-arg "RUSTUP_DIST_SERVER=$RUSTUP_DIST_SERVER"
              --build-arg "RUSTUP_UPDATE_ROOT=$RUSTUP_UPDATE_ROOT"
              --build-arg "CARGO_REGISTRIES_CRATES_IO_INDEX=$CARGO_REGISTRIES_CRATES_IO_INDEX")
  nc_args=()
  [ "$NO_CACHE" = "1" ] && nc_args=(--no-cache)
  docker buildx build --platform "$PLATFORM" --target export \
    --output "type=local,dest=$BUILD_DIR/export" \
    "${build_args[@]}" "${nc_args[@]}" \
    -f "$CTX/Dockerfile" "$CTX"
  [ -d "$BUILD_DIR/export/wheels" ] || die "builder export missing wheels directory"
  cp "$BUILD_DIR/export"/wheels/kvs3-*.whl "$BUILD_DIR/artifacts/wheels/"
  install -m 0755 "$BUILD_DIR/export/kvcat" "$BUILD_DIR/artifacts/kvcat"
  install -m 0755 "$BUILD_DIR/export/mocks3" "$BUILD_DIR/artifacts/mocks3"
fi

wheel_files=("$BUILD_DIR/artifacts/wheels"/kvs3-*.whl)
[ "${#wheel_files[@]}" -eq 1 ] || die "expected exactly one kvs3 wheel, found ${wheel_files[*]:-none}"
WHEEL_FILE="${wheel_files[0]}"
python3 "$ROOT/deploy/docker/scripts/verify_wheel.py" "$WHEEL_FILE" \
  --version "$KVS3_VERSION" --build-id "$BUILD_ID"
"$BUILD_DIR/artifacts/kvcat" --help >/dev/null || die "kvcat --help failed"
"$BUILD_DIR/artifacts/mocks3" --help >/dev/null || die "mocks3 --help failed"
KVCAT_BUILD_ID="$("$BUILD_DIR/artifacts/kvcat" --build-id 2>/dev/null)" || die "kvcat --build-id failed"
[ "$KVCAT_BUILD_ID" = "$BUILD_ID" ] || die "kvcat build id mismatch: $KVCAT_BUILD_ID != $BUILD_ID"
MOCKS3_BUILD_ID="$("$BUILD_DIR/artifacts/mocks3" --build-id 2>/dev/null)" || die "mocks3 --build-id failed"
[ "$MOCKS3_BUILD_ID" = "$BUILD_ID" ] || die "mocks3 build id mismatch: $MOCKS3_BUILD_ID != $BUILD_ID"
WHEEL_SHA="$(sha256sum "$WHEEL_FILE" | awk '{print $1}')"
KVCAT_SHA="$(sha256sum "$BUILD_DIR/artifacts/kvcat" | awk '{print $1}')"
MOCKS3_SHA="$(sha256sum "$BUILD_DIR/artifacts/mocks3" | awk '{print $1}')"
WHEEL_NAME="$(basename "$WHEEL_FILE")"

mkdir -p "$BUILD_DIR/artifacts/provenance"
cat > "$BUILD_DIR/artifacts/provenance/SHA256SUMS" <<EOF
$WHEEL_SHA  wheels/$WHEEL_NAME
$KVCAT_SHA  kvcat
$MOCKS3_SHA  mocks3
EOF
BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
cat > "$BUILD_DIR/artifacts/provenance/manifest.json" <<EOF
{
  "kvs3_version": "$KVS3_VERSION",
  "build_id": "$BUILD_ID",
  "source": "$KVS3_SOURCE",
  "vllm_version": "0.35.0",
  "vllm_commit": "$VLLM_COMMIT",
  "rust_version": "$RUST_VERSION",
  "base_image": "$BASE_IMAGE",
  "base_digest": "$BASE_DIGEST",
  "platform": "$PLATFORM",
  "built_at": "$BUILT_AT",
  "artifacts": {
    "wheel": {"name": "$WHEEL_NAME", "sha256": "$WHEEL_SHA"},
    "kvcat": {"sha256": "$KVCAT_SHA"},
    "mocks3": {"sha256": "$MOCKS3_SHA"}
  }
}
EOF
cp -a "$BUILD_DIR/artifacts/." "$CTX/artifacts/"

log "building runtime image $TAG"
runtime_args=(--build-arg "BASE_IMAGE=$BASE_IMAGE" --build-arg "KVS3_VERSION=$KVS3_VERSION"
              --build-arg "KVS3_BUILD_ID=$BUILD_ID" --build-arg "KVS3_SOURCE=$KVS3_SOURCE"
              --build-arg "VLLM_COMMIT=$VLLM_COMMIT"
              --build-arg "WHEEL_SHA256=$WHEEL_SHA" --build-arg "KVCAT_SHA256=$KVCAT_SHA"
              --build-arg "MOCKS3_SHA256=$MOCKS3_SHA")
label_args=(--label "org.opencontainers.image.title=kvs3-vllm"
            --label "org.opencontainers.image.version=$KVS3_VERSION"
            --label "org.opencontainers.image.revision=$BUILD_ID"
            --label "org.opencontainers.image.source=$KVS3_SOURCE"
            --label "ai.vllm.build.commit=$VLLM_COMMIT"
            --label "com.kvs3.base.image=$BASE_IMAGE"
            --label "com.kvs3.base.digest=$BASE_DIGEST"
            --label "com.kvs3.wheel.sha256=$WHEEL_SHA"
            --label "com.kvs3.kvcat.sha256=$KVCAT_SHA"
            --label "com.kvs3.mocks3.sha256=$MOCKS3_SHA")
nc_args=()
[ "$NO_CACHE" = "1" ] && nc_args=(--no-cache)
docker buildx build --platform "$PLATFORM" --target runtime --load \
  "${runtime_args[@]}" "${label_args[@]}" "${nc_args[@]}" \
  -t "$TAG" -f "$CTX/Dockerfile" "$CTX"

in_img() { local ep="$1"; shift; docker run --rm --network none --entrypoint "$ep" "$TAG" "$@"; }
[ "$(in_img python3 -c 'import kvs3._native as n; print(n.__build_id__())')" = "$BUILD_ID" ] || die "wheel 标识不符"
[ "$(in_img /opt/kvs3/bin/kvcat --build-id)" = "$BUILD_ID" ] || die "kvcat 标识不符"
[ "$(in_img /opt/kvs3/bin/mocks3 --build-id)" = "$BUILD_ID" ] || die "mocks3 标识不符"
[ "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$TAG")" = "$BUILD_ID" ] || die "镜像标签不符"

if [ "$SMOKE" = "1" ]; then
  log "running image smoke checks"
  docker run --rm --entrypoint python3 "$TAG" -c 'import kvs3, kvs3._native, kvs3.tools.configure, kvs3.tools.lint, kvs3.tools.fingerprint; print("kvs3", kvs3.__version__)'
  docker run --rm --entrypoint python3 "$TAG" -c 'import vllm; from kvs3 import vllm_tier; print("vllm", vllm.__version__)'
  docker run --rm "$TAG" kvs3 version
  docker run --rm "$TAG" kvs3 configure --help >/dev/null
  docker run --rm "$TAG" \
    kvs3 configure plan --model-dir /opt/kvs3/fixtures/smoke-model --revision smoke --quant bf16 \
    --base /opt/kvs3/templates/llama31-8b.json --prefill-cost 5e-5,5e-10 --json \
    > "$BUILD_DIR/smoke-plan.json"
  grep -q '"status"' "$BUILD_DIR/smoke-plan.json" || die "configure plan smoke output invalid"
  if [ "$GPU_SMOKE" = "1" ]; then
    docker run --rm --gpus all --entrypoint python3 "$TAG" -c 'import torch; assert torch.cuda.is_available(); print(torch.cuda.get_device_name(0))'
  fi
fi

IMAGE_ID="$(docker image inspect --format '{{.Id}}' "$TAG")"
SAVE_SHA=""
if [ "$SAVE" = "1" ]; then
  log "saving image tar $SAVE_TAR"
  mkdir -p "$(dirname "$SAVE_TAR")"
  tmp="$SAVE_TAR.tmp.$$"
  docker save "$TAG" | gzip -1 > "$tmp"
  mv "$tmp" "$SAVE_TAR"
  sha256sum "$SAVE_TAR" > "$SAVE_TAR.sha256"
  SAVE_SHA="$(awk '{print $1}' "$SAVE_TAR.sha256")"
fi

PUSH_DIGEST=""
if [ "$PUSH" = "1" ]; then
  log "pushing $TAG"
  docker push "$TAG"
  PUSH_DIGEST="$(docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$TAG" | head -1 || true)"
fi

mkdir -p "$(dirname "$MANIFEST")"
cat > "$MANIFEST" <<EOF
{
  "image": "$TAG",
  "image_id": "$IMAGE_ID",
  "base_image": "$BASE_IMAGE",
  "base_digest": "$BASE_DIGEST",
  "platform": "$PLATFORM",
  "kvs3_version": "$KVS3_VERSION",
  "build_id": "$BUILD_ID",
  "source": "$KVS3_SOURCE",
  "vllm_commit": "$VLLM_COMMIT",
  "rust_version": "$RUST_VERSION",
  "artifacts": {
    "wheel": {"name": "$WHEEL_NAME", "sha256": "$WHEEL_SHA"},
    "kvcat": {"sha256": "$KVCAT_SHA"},
    "mocks3": {"sha256": "$MOCKS3_SHA"}
  },
  "save": {"enabled": $([ "$SAVE" = "1" ] && echo true || echo false), "path": "$SAVE_TAR", "sha256": "$SAVE_SHA"},
  "push_digest": "$PUSH_DIGEST",
  "smoke": $([ "$SMOKE" = "1" ] && echo true || echo false)
}
EOF

log "done: $TAG (image id $IMAGE_ID)"
log "manifest: $MANIFEST"
if [ "$SAVE" = "1" ]; then log "load on GPU hosts: docker load -i $SAVE_TAR"; fi
[ -n "$PUSH_DIGEST" ] && log "pull on GPU hosts: docker pull $PUSH_DIGEST"
