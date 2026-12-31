#!/usr/bin/env bash
# EN-17 image pipeline: repo-root context, shared artifact recipe, clean
# production image (mocks3 only in the -test image).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$ROOT"

tv() { sed -n "s/^$1[[:space:]]*=[[:space:]]*\"\([^\"]*\)\"/\1/p" ci/tool-versions.toml | head -1; }
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
[ -n "$VERSION" ] || { echo "build-image: error: cannot read workspace version from Cargo.toml" >&2; exit 1; }
KVS3_VERSION="$VERSION"
DEFAULT_TAG="kvs3:${VERSION}-vllm0.35.0"
DEFAULT_SAVE_TAR="dist/kvs3-${VERSION}-vllm0.35.0-linux-amd64.tar.gz"
BASE_IMAGE="${BASE_IMAGE:-vllm/vllm-openai:v0.35.0@sha256:626d4b152473e627bf5e90e91e4e37a654e9e3701c27926e89acec55a6cc3c56}"
BUILDER_IMAGE="${BUILDER_IMAGE:-$(tv manylinux_image)@$(tv manylinux_digest)}"
RUST_VERSION="${RUST_VERSION:-$(tv rust)}"
MATURIN_VERSION="${MATURIN_VERSION:-$(tv maturin)}"
PYTHON_ARTIFACTS="${PYTHON_ARTIFACTS:-$(tv python_artifacts)}"
TAG="${TAG:-$DEFAULT_TAG}"
TEST_TAG="${TEST_TAG:-$TAG-test}"
PLATFORM="${PLATFORM:-linux/amd64}"
KVS3_SOURCE="${KVS3_SOURCE:-https://github.com/ipconfiger/pkvrfs}"
SAVE_TAR="${SAVE_TAR:-$DEFAULT_SAVE_TAR}"
MANIFEST="${MANIFEST:-dist/kvs3-image-manifest.json}"
SAVE=1
PUSH=0
OFFLINE=0
NO_CACHE=0
PREBUILT=0
PREBUILT_DIR=""
SMOKE=1
GPU_SMOKE=0
DRY_RUN=0
ALLOW_TAG_BASE=0
WITH_TEST_IMAGE=0
WHEEL=""
KVCAT=""
MOCKS3=""

die() { echo "build-image: error: $*" >&2; exit 1; }
log() { echo "==> $*"; }
usage() {
  cat <<EOF
Usage: deploy/docker/build-image.sh [options]

Builds the kvs3 + vLLM 0.35.0 production image from a repo-root allowlisted
context. Artifacts come from deploy/docker/scripts/build-artifacts.sh inside the
pinned manylinux builder, or from --prebuilt/--wheel/--kvcat/--mocks3.

Options:
  --tag REF              production image tag (default kvs3:<版本>-vllm0.35.0)
  --base-image REF       pinned vLLM base (default vllm/vllm-openai:v0.35.0@sha256:...)
  --builder-image REF    pinned manylinux builder image
  --platform linux/amd64 only supported platform
  --rust-version VER     Rust toolchain installed in builder
  --maturin-version VER  maturin version installed in builder
  --python-artifacts VER manylinux CPython version (3.12)
  --prebuilt [DIR]       use a verified artifact directory (SHA256SUMS+MANIFEST.json)
  --wheel PATH           prebuilt kvs3 cp312-abi3 manylinux_2_34 wheel
  --kvcat PATH           prebuilt kvcat binary
  --mocks3 PATH          prebuilt mocks3 binary (test image only)
  --offline              require local base image; only valid with --prebuilt/artifact flags
  --no-cache             pass --no-cache to buildx
  --no-smoke             skip image smoke checks
  --gpu-smoke            also run a torch CUDA available check (needs --gpus all)
  --test-image           also build the -test image and verify mocks3 separation
  --no-save              do not write the docker-save tar
  --save PATH            tar.gz output path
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
    --builder-image) BUILDER_IMAGE="$2"; shift 2 ;;
    --builder-image=*) BUILDER_IMAGE="${1#*=}"; shift ;;
    --platform) PLATFORM="$2"; shift 2 ;;
    --platform=*) PLATFORM="${1#*=}"; shift ;;
    --rust-version) RUST_VERSION="$2"; shift 2 ;;
    --rust-version=*) RUST_VERSION="${1#*=}"; shift ;;
    --maturin-version) MATURIN_VERSION="$2"; shift 2 ;;
    --maturin-version=*) MATURIN_VERSION="${1#*=}"; shift ;;
    --python-artifacts) PYTHON_ARTIFACTS="$2"; shift 2 ;;
    --python-artifacts=*) PYTHON_ARTIFACTS="${1#*=}"; shift ;;
    --prebuilt)
      PREBUILT=1
      if [ "$#" -ge 2 ] && [[ "$2" != -* ]]; then PREBUILT_DIR="$2"; shift 2; else shift; fi ;;
    --prebuilt=*) PREBUILT=1; PREBUILT_DIR="${1#*=}"; shift ;;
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
    --test-image) WITH_TEST_IMAGE=1; shift ;;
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
command -v python3 >/dev/null 2>&1 || die "python3 is required for wheel verification/manifest"

INPUTS=(Cargo.toml Cargo.lock rust-toolchain.toml pyproject.toml crates python deploy/vllm deploy/kvcat deploy/docker scripts/kvs3_doctor.py)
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
  if [ -n "$PREBUILT_DIR" ]; then
    python3 ci/check_prebuilt.py --dir "$PREBUILT_DIR" --build-id "$BUILD_ID"       --version "$KVS3_VERSION" || die "prebuilt artifact directory rejected: $PREBUILT_DIR"
    [ -z "$WHEEL" ] && WHEEL="$(find "$PREBUILT_DIR/wheel" -maxdepth 1 -type f -name 'kvs3-*.whl' | head -1)"
    [ -z "$KVCAT" ] && KVCAT="$PREBUILT_DIR/bin/kvcat"
    [ -z "$MOCKS3" ] && MOCKS3="$PREBUILT_DIR/bin/mocks3"
  else
    [ -n "$WHEEL" ] && [ -n "$KVCAT" ] && [ -n "$MOCKS3" ] ||       die "--prebuilt requires an artifact directory argument or explicit --wheel/--kvcat/--mocks3"
  fi
  [ -f "$WHEEL" ] || die "wheel not found: $WHEEL"
  [ -x "$KVCAT" ] || die "kvcat not executable: $KVCAT"
  [ -x "$MOCKS3" ] || die "mocks3 not executable: $MOCKS3"
else
  [ "$OFFLINE" = "0" ] || die "--offline requires --prebuilt (and explicit artifacts)"
fi

if [ "$DRY_RUN" = "1" ]; then
  echo "DRY RUN"
  echo "TAG=$TAG TEST_TAG=$TEST_TAG"
  echo "KVS3_VERSION=$KVS3_VERSION"
  echo "BUILD_ID=$BUILD_ID"
  echo "KVS3_SOURCE=$KVS3_SOURCE"
  echo "BASE_IMAGE=$BASE_IMAGE"
  echo "BASE_DIGEST=$BASE_DIGEST"
  echo "BUILDER_IMAGE=$BUILDER_IMAGE"
  echo "RUST_VERSION=$RUST_VERSION MATURIN_VERSION=$MATURIN_VERSION PYTHON_ARTIFACTS=$PYTHON_ARTIFACTS"
  echo "PLATFORM=$PLATFORM"
  echo "PREBUILT=$PREBUILT"
  echo "OFFLINE=$OFFLINE"
  echo "SAVE=$SAVE SAVE_TAR=$SAVE_TAR"
  echo "PUSH=$PUSH SMOKE=$SMOKE GPU_SMOKE=$GPU_SMOKE WITH_TEST_IMAGE=$WITH_TEST_IMAGE"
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

BUILD_DIR="$ROOT/.build/docker"
rm -rf "$BUILD_DIR"
ARTIFACTS_DIR="$BUILD_DIR/artifacts"
mkdir -p "$ARTIFACTS_DIR/bin" "$ARTIFACTS_DIR/wheel" "$ARTIFACTS_DIR/config/vllm" "$ARTIFACTS_DIR/config/kvcat"

if [ "$PREBUILT" = "1" ]; then
  log "using prebuilt artifacts"
  cp "$WHEEL" "$ARTIFACTS_DIR/wheel/"
  install -m 0755 "$KVCAT" "$ARTIFACTS_DIR/bin/kvcat"
  install -m 0755 "$MOCKS3" "$ARTIFACTS_DIR/bin/mocks3"
  cp -a deploy/vllm/. "$ARTIFACTS_DIR/config/vllm/"
  cp -a deploy/kvcat/kvcat.toml "$ARTIFACTS_DIR/config/kvcat/kvcat.toml"
else
  log "building artifacts in pinned manylinux builder"
  SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$ROOT" show -s --format=%ct HEAD 2>/dev/null || echo 315532800)}"
  b_args=(--build-arg "BUILDER_IMAGE=$BUILDER_IMAGE"
          --build-arg "RUST_VERSION=$RUST_VERSION"
          --build-arg "MATURIN_VERSION=$MATURIN_VERSION"
          --build-arg "PYTHON_ARTIFACTS=$PYTHON_ARTIFACTS"
          --build-arg "KVS3_BUILD_ID=$BUILD_ID"
          --build-arg "KVS3_VERSION=$KVS3_VERSION"
          --build-arg "SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH")
  nc_args=()
  [ "$NO_CACHE" = "1" ] && nc_args=(--no-cache)
  docker buildx build --platform "$PLATFORM" --target artifacts \
    --output "type=local,dest=$ARTIFACTS_DIR" \
    "${b_args[@]}" "${nc_args[@]}" \
    -f deploy/docker/Dockerfile "$ROOT"
fi

wheel_files=("$ARTIFACTS_DIR/wheel"/kvs3-*.whl)
[ "${#wheel_files[@]}" -eq 1 ] || die "expected exactly one kvs3 wheel, found ${wheel_files[*]:-none}"
WHEEL_FILE="${wheel_files[0]}"
python3 deploy/docker/scripts/verify_wheel.py "$WHEEL_FILE" \
  --version "$KVS3_VERSION" --build-id "$BUILD_ID"
"$ARTIFACTS_DIR/bin/kvcat" --help >/dev/null || die "kvcat --help failed"
"$ARTIFACTS_DIR/bin/mocks3" --help >/dev/null || die "mocks3 --help failed"
KVCAT_BUILD_ID="$("$ARTIFACTS_DIR/bin/kvcat" --build-id 2>/dev/null)" || die "kvcat --build-id failed"
[ "$KVCAT_BUILD_ID" = "$BUILD_ID" ] || die "kvcat build id mismatch: $KVCAT_BUILD_ID != $BUILD_ID"
MOCKS3_BUILD_ID="$("$ARTIFACTS_DIR/bin/mocks3" --build-id 2>/dev/null)" || die "mocks3 --build-id failed"
[ "$MOCKS3_BUILD_ID" = "$BUILD_ID" ] || die "mocks3 build id mismatch: $MOCKS3_BUILD_ID != $BUILD_ID"
if [ ! -f "$ARTIFACTS_DIR/SHA256SUMS" ]; then
  python3 - "$ARTIFACTS_DIR" "$BUILD_ID" "$KVS3_VERSION" "$RUST_VERSION" "$PYTHON_ARTIFACTS" "$MATURIN_VERSION" <<'PY'
import hashlib, json, sys
from pathlib import Path
out = Path(sys.argv[1]); build_id, version, rust, pyver, maturin = sys.argv[2:7]
files = {}
for p in sorted(out.rglob("*")):
    if not p.is_file() or p.name in ("MANIFEST.json", "SHA256SUMS"):
        continue
    data = p.read_bytes()
    files[p.relative_to(out).as_posix()] = {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data)}
(out / "MANIFEST.json").write_text(json.dumps({
    "schema": "kvs3-artifacts/1", "build_id": build_id, "version": version,
    "toolchain": {"rust": rust, "python_artifacts": pyver, "maturin": maturin},
    "files": files,
}, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
  (cd "$ARTIFACTS_DIR" && find . -type f ! -name SHA256SUMS | sed 's#^\./##' | sort | xargs sha256sum > SHA256SUMS)
fi
(cd "$ARTIFACTS_DIR" && sha256sum -c SHA256SUMS >/dev/null) || die "artifact SHA256SUMS verification failed"

WHEEL_SHA="$(sha256sum "$WHEEL_FILE" | awk '{print $1}')"
KVCAT_SHA="$(sha256sum "$ARTIFACTS_DIR/bin/kvcat" | awk '{print $1}')"
MOCKS3_SHA="$(sha256sum "$ARTIFACTS_DIR/bin/mocks3" | awk '{print $1}')"
WHEEL_NAME="$(basename "$WHEEL_FILE")"

log "building production image $TAG (no mocks3)"
common_args=(--build-arg "BASE_IMAGE=$BASE_IMAGE" --build-arg "BUILDER_IMAGE=$BUILDER_IMAGE"
             --build-arg "KVS3_VERSION=$KVS3_VERSION" --build-arg "KVS3_BUILD_ID=$BUILD_ID"
             --build-arg "KVS3_SOURCE=$KVS3_SOURCE" --build-arg "VLLM_COMMIT=$VLLM_COMMIT"
             --build-arg "RUST_VERSION=$RUST_VERSION")
label_args=(--label "org.opencontainers.image.title=kvs3-vllm"
            --label "org.opencontainers.image.version=$KVS3_VERSION"
            --label "org.opencontainers.image.revision=$BUILD_ID"
            --label "org.opencontainers.image.source=$KVS3_SOURCE"
            --label "ai.vllm.build.commit=$VLLM_COMMIT"
            --label "com.kvs3.base.image=$BASE_IMAGE"
            --label "com.kvs3.base.digest=$BASE_DIGEST"
            --label "com.kvs3.wheel.sha256=$WHEEL_SHA"
            --label "com.kvs3.kvcat.sha256=$KVCAT_SHA")
nc_args=()
[ "$NO_CACHE" = "1" ] && nc_args=(--no-cache)
docker buildx build --platform "$PLATFORM" --load \
  --build-context "artifacts=$ARTIFACTS_DIR" \
  "${common_args[@]}" "${label_args[@]}" "${nc_args[@]}" \
  -t "$TAG" -f deploy/docker/Dockerfile "$ROOT"

IMAGE_ID="$(docker image inspect --format '{{.Id}}' "$TAG")"
[ "$(docker image inspect --format '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$TAG")" = "$BUILD_ID" ] || die "镜像标签不符"

in_img() { local ep="$1"; shift; docker run --rm --network none --entrypoint "$ep" "$TAG" "$@"; }
[ "$(in_img python3 -c 'import kvs3._native as n; print(n.__build_id__())')" = "$BUILD_ID" ] || die "wheel 标识不符"
[ "$(in_img /opt/kvs3/bin/kvcat --build-id)" = "$BUILD_ID" ] || die "kvcat 标识不符"
in_img sh -c 'test ! -e /opt/kvs3/bin/mocks3' || die "production image contains mocks3"
in_img /opt/kvs3/assert_image.sh --expect-user 2000 || die "production image content assertion failed"

if [ "$WITH_TEST_IMAGE" = "1" ]; then
  log "building test image $TEST_TAG (mocks3 enabled)"
  docker buildx build --platform "$PLATFORM" --load --target runtime-test \
    --build-context "artifacts=$ARTIFACTS_DIR" \
    "${common_args[@]}" "${label_args[@]}" "${nc_args[@]}" \
    -t "$TEST_TAG" -f deploy/docker/Dockerfile "$ROOT"
  docker run --rm --network none --entrypoint /opt/kvs3/bin/mocks3 "$TEST_TAG" --build-id | grep -qx "$BUILD_ID" \
    || die "test image mocks3 build id mismatch"
  if docker run --rm --network none --entrypoint /opt/kvs3/assert_image.sh "$TEST_TAG" >/dev/null 2>&1; then
    die "production content assertion unexpectedly passed on test image"
  fi
fi

if [ "$SMOKE" = "1" ]; then
  log "running image smoke checks"
  docker run --rm --entrypoint python3 "$TAG" -c 'import kvs3, kvs3._native, kvs3.tools.configure, kvs3.tools.lint, kvs3.tools.fingerprint; print("kvs3", kvs3.__version__)'
  docker run --rm --entrypoint python3 "$TAG" -c 'import vllm; from kvs3 import vllm_tier; print("vllm", vllm.__version__)'
  docker run --rm "$TAG" kvs3 version
  docker run --rm "$TAG" kvs3 configure --help >/dev/null
  if docker run --rm "$TAG" kvs3 mocks3 --help >/dev/null 2>&1; then
    die "kvs3 mocks3 must not run in production image"
  fi
  docker run --rm "$TAG" \
    kvs3 configure plan --model-dir /opt/kvs3/fixtures/smoke-model --revision smoke --quant bf16 \
    --base /opt/kvs3/templates/llama31-8b.json --prefill-cost 5e-5,5e-10 --json \
    > "$BUILD_DIR/smoke-plan.json"
  grep -q '"status"' "$BUILD_DIR/smoke-plan.json" || die "configure plan smoke output invalid"
  if [ "$GPU_SMOKE" = "1" ]; then
    docker run --rm --gpus all --entrypoint python3 "$TAG" -c 'import torch; assert torch.cuda.is_available(); print(torch.cuda.get_device_name(0))'
  fi
fi

PUSH_DIGEST=""
IMAGE_DIGEST="$IMAGE_ID"
if [ "$PUSH" = "1" ]; then
  log "pushing $TAG"
  docker push "$TAG"
  repo_digest="$(docker image inspect --format '{{index .RepoDigests 0}}' "$TAG")"
  PUSH_DIGEST="${repo_digest##*@}"
  [[ "$PUSH_DIGEST" =~ ^sha256:[0-9a-f]{64}$ ]] || die "unexpected pushed digest for $TAG: $repo_digest"
  # Prefer the registry digest once pushed; keep image_id as the local image id.
  IMAGE_DIGEST="$PUSH_DIGEST"
fi

SAVE_SHA=""
if [ "$SAVE" = "1" ]; then
  mkdir -p "$(dirname "$SAVE_TAR")"
  log "saving $TAG to $SAVE_TAR"
  docker save "$TAG" | gzip -c > "$SAVE_TAR"
  SAVE_SHA="$(sha256sum "$SAVE_TAR" | awk '{print $1}')"
  echo "$SAVE_SHA  $(basename "$SAVE_TAR")" > "${SAVE_TAR}.sha256"
fi

mkdir -p "$(dirname "$MANIFEST")"
cat > "$MANIFEST" <<EOF
{
  "image": "$TAG",
  "image_id": "$IMAGE_ID",
  "image_digest": "$IMAGE_DIGEST",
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
  "test_image": $([ "$WITH_TEST_IMAGE" = "1" ] && echo "\"$TEST_TAG\"" || echo null),
  "save": {"enabled": $([ "$SAVE" = "1" ] && echo true || echo false), "path": "$SAVE_TAR", "sha256": "$SAVE_SHA"},
  "push_digest": "$PUSH_DIGEST",
  "smoke": $([ "$SMOKE" = "1" ] && echo true || echo false)
}
EOF

log "done: $TAG (image id $IMAGE_ID)"
log "manifest: $MANIFEST"
if [ "$SAVE" = "1" ]; then log "load on GPU hosts: docker load -i $SAVE_TAR"; fi
[ -n "$PUSH_DIGEST" ] && log "pull on GPU hosts: docker pull $PUSH_DIGEST"
