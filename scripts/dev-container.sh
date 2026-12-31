#!/usr/bin/env bash
# Containerized local run/test/e2e wrapper for KVS3.
#
# ALL local builds, tests, e2e runs and CI checks MUST go through this script
# so they execute inside Docker's PID/mount namespaces instead of on the host.
# Background: dev-docs/事故报告-2026-12-30-OpenCode自动恢复导致会话被杀.md.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
IMAGE="${KVS3_DEV_IMAGE:-kvs3-dev:local}"
DOCKERFILE="${ROOT}/deploy/dev/Dockerfile"
DOCKER_CONTEXT="${KVS3_DOCKER_CONTEXT:-default}"
DOCKER=(docker --context "$DOCKER_CONTEXT")
NETWORK="${KVS3_DEV_NETWORK:-bridge}"
USER_SPEC="${KVS3_DEV_USER:-1000:1000}"
VOL_CARGO="${KVS3_DEV_VOL_CARGO:-kvs3-dev-cargo}"
VOL_TARGET="${KVS3_DEV_VOL_TARGET:-kvs3-dev-target}"
VOL_WHEELS="${KVS3_DEV_VOL_WHEELS:-kvs3-dev-wheels}"
VOL_SITE="${KVS3_DEV_VOL_SITE:-kvs3-dev-site}"
VOL_HOME="${KVS3_DEV_VOL_HOME:-kvs3-dev-home}"

die() { echo "dev-container: error: $*" >&2; exit 2; }
log() { echo "==> $*" >&2; }

usage() {
  cat <<'EOF'
Usage: scripts/dev-container.sh <command> [args...]

All commands execute inside the kvs3-dev Docker image with the repository
mounted at /work. The host desktop session is never used to run project code.

Commands:
  build                 Build/refresh the kvs3-dev:local image
  shell                 Interactive bash inside the container
  exec CMD [ARGS...]    Run an arbitrary command inside the container
  cargo ARGS...         Run cargo inside the container
  prepare               Build debug bins (kvcat/mocks3) and the release wheel
  test-rust [ARGS...]   cargo test --workspace (default) in the container
  test-python [ARGS...] pytest tests/unit (default) against the installed wheel
  test-integration [ARGS...]
                        pytest tests/contract tests/engine tests/mocks3
  test-e2e [ARGS...]    pytest tests/e2e
  gate                  Run the local CI/static gate checks in the container
  clean-cache           Remove persistent container cache volumes

Environment:
  KVS3_DEV_IMAGE        Image tag (default kvs3-dev:local)
  KVS3_DOCKER_CONTEXT   Docker context (default: default)
  KVS3_DEV_NETWORK      Docker network (default bridge; use host for remote e2e)
  KVS3_DEV_USER         Container uid:gid (default 1000:1000)
  KVS3_BUILD_PROXY      HTTP(S) proxy used only while building the image
EOF
}

proxy_from_env() {
  printf '%s' "${KVS3_BUILD_PROXY:-${HTTPS_PROXY:-${https_proxy:-${HTTP_PROXY:-${http_proxy:-}}}}}"
}

build_image() {
  local proxy noproxy
  proxy="$(proxy_from_env)"
  noproxy="${NO_PROXY:-${no_proxy:-127.0.0.1,localhost,::1}}"
  local builder="${KVS3_DOCKER_BUILDER:-default}"
  local args=(buildx build --builder "$builder" --load --network host -t "$IMAGE" -f "$DOCKERFILE")
  if [ -n "$proxy" ]; then
    args+=(--build-arg "HTTP_PROXY=$proxy" --build-arg "HTTPS_PROXY=$proxy"
           --build-arg "http_proxy=$proxy" --build-arg "https_proxy=$proxy"
           --build-arg "NO_PROXY=$noproxy" --build-arg "no_proxy=$noproxy")
  fi
  args+=("$ROOT")
  log "building $IMAGE (context=$DOCKER_CONTEXT builder=$builder proxy=${proxy:-none})"
  "${DOCKER[@]}" "${args[@]}"
}

ensure_image() {
  if ! "${DOCKER[@]}" image inspect "$IMAGE" >/dev/null 2>&1; then
    build_image
  fi
}

run_in_container() {
  local -a tty=()
  if [ -t 0 ] && [ -t 1 ]; then tty=(-it); fi
  local -a proxy_env=()
  local proxy noproxy
  proxy="$(proxy_from_env)"
  if [ -n "$proxy" ]; then
    noproxy="${NO_PROXY:-${no_proxy:-127.0.0.1,localhost,::1}}"
    proxy_env=(-e "HTTP_PROXY=$proxy" -e "HTTPS_PROXY=$proxy"
               -e "http_proxy=$proxy" -e "https_proxy=$proxy"
               -e "NO_PROXY=$noproxy" -e "no_proxy=$noproxy")
  fi
  "${DOCKER[@]}" run --rm "${tty[@]}" \
    --user "$USER_SPEC" \
    --network "$NETWORK" \
    --security-opt label=disable \
    -v "$ROOT:/work" \
    -v "${VOL_CARGO}:/cache/cargo" \
    -v "${VOL_TARGET}:/cache/target" \
    -v "${VOL_WHEELS}:/cache/wheels" \
    -v "${VOL_SITE}:/cache/site" \
    -v "${VOL_HOME}:/cache/home" \
    "${proxy_env[@]}" \
    -e KVS3_DEV_CONTAINER=1 \
    -w /work \
    "$IMAGE" "$@"
}

# In-container helper text shared by Python test commands.
PREP_WHEEL='set -euo pipefail
mkdir -p /cache/wheels /cache/site
rm -f /cache/wheels/kvs3-*.whl
maturin build --release --manifest-path crates/kvs3-engine/Cargo.toml --out /cache/wheels
wheel=$(find /cache/wheels -maxdepth 1 -name "kvs3-*.whl" | head -1)
[ -n "$wheel" ] || { echo "dev-container: wheel build produced no wheel" >&2; exit 1; }
rm -rf /cache/site/*
/opt/venv/bin/pip install --no-deps --no-index --no-compile --target /cache/site "$wheel" >/dev/null
'
PREP_BINS='set -euo pipefail
cargo build --workspace --bins
'
PY_ENV='export KVS3_USE_INSTALLED=1 PYTHONPATH=/cache/site KVS3_BIN_DIR=/cache/target/debug PYTHONDONTWRITEBYTECODE=1'

cmd="${1:-}"
[ -n "$cmd" ] || { usage; exit 2; }
shift || true

case "$cmd" in
  build) build_image ;;
  shell) ensure_image; run_in_container bash ;;
  exec|run)
    [ "$#" -gt 0 ] || die "exec requires a command"
    ensure_image; run_in_container "$@" ;;
  cargo)
    [ "$#" -gt 0 ] || die "cargo requires arguments"
    ensure_image; run_in_container cargo "$@" ;;
  prepare)
    ensure_image
    run_in_container bash -c "$PREP_BINS$PREP_WHEEL" ;;
  test-rust)
    ensure_image
    if [ "$#" -eq 0 ]; then set -- --workspace; fi
    run_in_container cargo test "$@" ;;
  test-python)
    ensure_image
    if [ "$#" -eq 0 ]; then set -- tests/unit; fi
    run_in_container bash -c "$PREP_WHEEL$PY_ENV; exec pytest \"\$@\"" _ "$@" ;;
  test-integration)
    ensure_image
    if [ "$#" -eq 0 ]; then set -- tests/contract tests/engine tests/mocks3; fi
    run_in_container bash -c "$PREP_BINS$PREP_WHEEL$PY_ENV; exec pytest \"\$@\"" _ "$@" ;;
  test-e2e)
    ensure_image
    if [ "$#" -eq 0 ]; then set -- tests/e2e; fi
    run_in_container bash -c "$PREP_BINS$PREP_WHEEL$PY_ENV; exec pytest \"\$@\"" _ "$@" ;;
  gate)
    ensure_image
    run_in_container bash -c 'set -euo pipefail
for c in ci/*.py; do python3 -m py_compile "$c"; done
python3 ci/check_docs.py
python3 ci/check_claims.py
python3 ci/check_features.py
python3 ci/check_monitoring.py
python3 ci/check_file_size.py
python3 ci/unused_pub.py
python3 ci/gate.py --check-config
python3 ci/gate.py --self-test
python3 ci/abba.py --self-test
python3 ci/perf_guard.py --test
python3 ci/nightly_perf.py --check
python3 ci/gen_exceptions.py --check
python3 ci/vllm_symbols.py --check-used
python3 ci/gen_slo_rules.py --check
python3 ci/hot_icount.py --check-exempt
python3 ci/gen_iam.py --release R5.0 --check
python3 ci/gen_config.py --check
python3 ci/gen_support_matrix.py
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
' ;;
  clean-cache)
    "${DOCKER[@]}" volume rm "$VOL_CARGO" "$VOL_TARGET" "$VOL_WHEELS" "$VOL_SITE" "$VOL_HOME" >/dev/null 2>&1 || true ;;
  -h|--help|help) usage ;;
  *) die "unknown command: $cmd (try --help)" ;;
esac
