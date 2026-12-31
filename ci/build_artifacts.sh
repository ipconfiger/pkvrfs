#!/usr/bin/env bash
# Build the shared PR artifact bundle (EN-01 / GP-03).
#
# Usage: ci/build_artifacts.sh <source-dir> <output-tar>
#
# Produces a tar containing:
#   bin/kvcat, bin/mocks3, wheel/kvs3-*.whl, config/..., MANIFEST.json
#
# Inputs are enforced clean and the release build id is read back from kvcat,
# mocks3 and the installed wheel. The script itself is self-contained so it can
# also build historical commits from baseline.yml.
set -euo pipefail

usage() {
  echo "usage: ci/build_artifacts.sh <source-dir> <output-tar>" >&2
}

if [ "$#" -ne 2 ]; then
  usage
  exit 2
fi

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
src="$(realpath "$1")"
out="$(realpath -m "$2")"
[ -d "$src" ] || { echo "source directory not found: $src" >&2; exit 2; }
mkdir -p "$(dirname "$out")"

# Tool versions are pinned in ci/versions.env (mirrored by tool-versions.toml).
set -a
# shellcheck disable=SC1091
. "$here/versions.env"
set +a

fail() {
  echo "build_artifacts: $*" >&2
  exit 1
}

# Containers checkout the repo as a different uid; git otherwise refuses to
# read HEAD and the build id silently degrades to unknown.
git config --global --add safe.directory "$src" >/dev/null 2>&1 || true

# Resolve and enforce the build id. Historical baseline builds pass
# KVS3_BUILD_ID=<40hex>; PR builds set it to github.sha (the merge commit).
is_git_repo=0
if git -C "$src" rev-parse --show-toplevel >/dev/null 2>&1; then
  top="$(git -C "$src" rev-parse --show-toplevel)"
  if [ "$(realpath "$top")" = "$src" ]; then
    is_git_repo=1
  fi
fi

if [ "$is_git_repo" -eq 1 ]; then
  head="$(git -C "$src" rev-parse HEAD)"
  dirty="$(git -C "$src" status --porcelain --     Cargo.toml Cargo.lock rust-toolchain.toml pyproject.toml     crates python deploy/vllm deploy/kvcat)"
  if [ -n "$dirty" ]; then
    echo "build_artifacts: artifact inputs are dirty:" >&2
    printf '%s\n' "$dirty" >&2
    exit 1
  fi
  if [ -n "${KVS3_BUILD_ID:-}" ]; then
    [ "$KVS3_BUILD_ID" = "$head" ] || \
      fail "KVS3_BUILD_ID=$KVS3_BUILD_ID does not match checked-out HEAD $head"
    build_id="$KVS3_BUILD_ID"
  else
    build_id="$head"
  fi
else
  [ -n "${KVS3_BUILD_ID:-}" ] || \
    fail "not a git workspace and KVS3_BUILD_ID is not set"
  build_id="$KVS3_BUILD_ID"
fi
[[ "$build_id" =~ ^[0-9a-f]{40}$ ]] || \
  fail "KVS3_BUILD_ID must be a 40-char lowercase hex commit, got: $build_id"
export KVS3_BUILD_ID="$build_id"

# Select the container's CPython 3.12 (manylinux) or a local python3.
if [ -x /opt/python/cp312-cp312/bin/python ]; then
  py="/opt/python/cp312-cp312/bin/python"
elif [ -n "${KVS3_PYTHON:-}" ] && [ -x "${KVS3_PYTHON}" ]; then
  py="$KVS3_PYTHON"
else
  py="$(command -v python3 || true)"
fi
[ -n "$py" ] || fail "python3 not found"
echo "build_artifacts: build_id=$build_id python=$py" >&2

maturin_version="$("$py" -m maturin --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$maturin_version" != "$KVS3_MATURIN_VERSION" ]; then
  "$py" -m pip install --quiet --disable-pip-version-check \
    --require-hashes -r "$here/requirements-maturin.txt"
  maturin_version="$("$py" -m maturin --version 2>/dev/null | awk '{print $2}' || true)"
  [ "$maturin_version" = "$KVS3_MATURIN_VERSION" ] || \
    fail "maturin version $maturin_version != $KVS3_MATURIN_VERSION (ci/requirements-maturin.txt must pin it)"
fi
"$py" -m maturin --version >&2

cd "$src"
cargo metadata --locked --format-version 1 > /dev/null
cargo build --locked --release -p kvs3-kvcat -p kvs3-mocks3

stage="$(mktemp -d "${TMPDIR:-/tmp}/kvs3-artifacts.XXXXXX")"
tmp_out="${out}.tmp.$$"
cleanup() {
  rm -rf "$stage"
  rm -f "$tmp_out"
}
trap cleanup EXIT

mkdir -p "$stage/bin" "$stage/wheel" "$stage/config"
"$py" -m maturin build --locked --release \
  --manifest-path crates/kvs3-engine/Cargo.toml --out "$stage/wheel"
install -m 0755 target/release/kvcat "$stage/bin/kvcat"
install -m 0755 target/release/mocks3 "$stage/bin/mocks3"

# Read back the build id from every deliverable.
got_kvcat="$("$stage/bin/kvcat" --build-id)"
[ "$got_kvcat" = "$build_id" ] || \
  fail "kvcat build id $got_kvcat != $build_id"
got_mocks3="$("$stage/bin/mocks3" --build-id)"
[ "$got_mocks3" = "$build_id" ] || \
  fail "mocks3 build id $got_mocks3 != $build_id"

wheel="$(find "$stage/wheel" -maxdepth 1 -type f -name 'kvs3-*.whl' | head -1)"
[ -n "$wheel" ] || fail "maturin did not produce a kvs3 wheel"
readback_dir="$(mktemp -d "${TMPDIR:-/tmp}/kvs3-wheel-readback.XXXXXX")"
"$py" -m pip install --quiet --no-deps --disable-pip-version-check \
  --target "$readback_dir" "$wheel"
got_wheel="$(PYTHONPATH="$readback_dir" "$py" -c \
  'import kvs3._native as n; print(n.__build_id__())')"
rm -rf "$readback_dir"
[ "$got_wheel" = "$build_id" ] || \
  fail "wheel build id $got_wheel != $build_id"

# Package this commit's own configuration templates for baseline comparisons.
config_copied=0
if [ -d "$src/deploy/vllm" ]; then
  mkdir -p "$stage/config/vllm"
  cp -a "$src/deploy/vllm/." "$stage/config/vllm/"
  config_copied=1
fi
if [ -f "$src/deploy/kvcat/kvcat.toml" ]; then
  mkdir -p "$stage/config/kvcat"
  cp -a "$src/deploy/kvcat/kvcat.toml" "$stage/config/kvcat/kvcat.toml"
  config_copied=1
fi
[ "$config_copied" -eq 1 ] || fail "no deploy/vllm or deploy/kvcat templates found in $src"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
[ -n "$version" ] || fail "workspace version not found in Cargo.toml"

"$py" - "$stage" "$build_id" "$version" \
  "$KVS3_RUST_VERSION" "$KVS3_PYTHON_ARTIFACTS" "$KVS3_MATURIN_VERSION" \
  "${SOURCE_DATE_EPOCH:-315532800}" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

stage = Path(sys.argv[1])
build_id, version, rust, python, maturin, epoch = sys.argv[2:8]
files = {}
for p in sorted(stage.rglob("*")):
    if not p.is_file() or p.name == "MANIFEST.json":
        continue
    rel = p.relative_to(stage).as_posix()
    data = p.read_bytes()
    files[rel] = {
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
    }
manifest = {
    "schema": "kvs3-artifacts/1",
    "build_id": build_id,
    "version": version,
    "epoch": int(epoch),
    "toolchain": {
        "rust": rust,
        "python": python,
        "maturin": maturin,
    },
    "files": files,
}
(stage / "MANIFEST.json").write_text(
    json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
print(f"MANIFEST.json: {len(files)} files, build_id={build_id}", file=sys.stderr)
PY

tar --sort=name --mtime='UTC 1970-01-01' --owner=0 --group=0 --numeric-owner \
  -C "$stage" -cf "$tmp_out" bin wheel config MANIFEST.json
mv "$tmp_out" "$out"
echo "built $out ($(sha256sum "$out" | awk '{print $1}'))" >&2
