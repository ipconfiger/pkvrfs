#!/usr/bin/env bash
# Single artifact build recipe for kvs3 (EN-17).
# Produces: bin/kvcat, bin/mocks3, wheel/kvs3-*.whl, config/..., MANIFEST.json, SHA256SUMS
# Used by the Docker builder stage and by GN-09 from a clean checkout.
set -euo pipefail

usage() {
  echo "usage: deploy/docker/scripts/build-artifacts.sh <output-dir>" >&2
  exit 2
}
[ "$#" -eq 1 ] || usage
out="$(realpath -m "$1")"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)"
cd "$root"
mkdir -p "$out/bin" "$out/wheel" "$out/config/vllm" "$out/config/kvcat"

if [ -f ci/versions.env ]; then
  set -a
  # shellcheck disable=SC1091
  . ci/versions.env
  set +a
fi
RUST_VERSION="${RUST_VERSION:-${KVS3_RUST_VERSION:-1.98.0}}"
MATURIN_VERSION="${MATURIN_VERSION:-${KVS3_MATURIN_VERSION:-1.17.1}}"
PYTHON_ARTIFACTS="${PYTHON_ARTIFACTS:-${KVS3_PYTHON_ARTIFACTS:-3.12}}"
RUSTUP_SHA="${KVS3_RUSTUP_INIT_SHA256:-dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13}"
RUSTUP_URL="${RUSTUP_INIT_URL:-https://static.rust-lang.org/rustup/dist/x86_64-unknown-linux-gnu/rustup-init}"

fail() { echo "build-artifacts: $*" >&2; exit 1; }

if [ -x /opt/python/cp312-cp312/bin/python ]; then
  py="/opt/python/cp312-cp312/bin/python"
elif [ -n "${KVS3_PYTHON:-}" ] && [ -x "${KVS3_PYTHON}" ]; then
  py="$KVS3_PYTHON"
else
  py="$(command -v python3 || true)"
fi
[ -n "$py" ] || fail "python3 not found"
echo "build-artifacts: python=$py ($("$py" --version 2>&1))" >&2

export RUSTUP_HOME="${RUSTUP_HOME:-/opt/rust/rustup}"
export CARGO_HOME="${CARGO_HOME:-/opt/rust/cargo}"
cargo_home="$CARGO_HOME"
mkdir -p "$RUSTUP_HOME" "$CARGO_HOME"
export PATH="$cargo_home/bin:$PATH"
export RUSTFLAGS="--remap-path-prefix=$root=/src ${RUSTFLAGS:-}"
export CFLAGS="-ffile-prefix-map=$root=/src ${CFLAGS:-}"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-315532800}"
need_rust=1
if command -v cargo >/dev/null 2>&1; then
  have_rust="$(cargo --version | awk '{print $2}')"
  if [ "$have_rust" = "$RUST_VERSION" ]; then need_rust=0; fi
fi
if [ "$need_rust" = "1" ]; then
  echo "build-artifacts: installing pinned Rust $RUST_VERSION with verified rustup-init" >&2
  tmp="$(mktemp "${TMPDIR:-/tmp}/rustup-init.XXXXXX")"
  trap 'rm -f "$tmp"' EXIT
  curl --proto '=https' --tlsv1.2 -fsSL "$RUSTUP_URL" -o "$tmp"
  printf '%s  %s\n' "$RUSTUP_SHA" "$tmp" | sha256sum -c -
  chmod +x "$tmp"
  "$tmp" -y --no-modify-path --profile minimal --default-toolchain "$RUST_VERSION"
  rm -f "$tmp"
  trap - EXIT
  export PATH="$cargo_home/bin:$PATH"
  have_rust="$(cargo --version | awk '{print $2}')"
fi
[ "$have_rust" = "$RUST_VERSION" ] || fail "rustc version $have_rust != $RUST_VERSION"
echo "build-artifacts: cargo=$(cargo --version) rustc=$(rustc --version)" >&2

maturin_ver="$("$py" -m maturin --version 2>/dev/null | awk '{print $2}' || true)"
if [ "$maturin_ver" != "$MATURIN_VERSION" ]; then
  "$py" -m pip install --quiet --disable-pip-version-check \
    --require-hashes -r "$root/ci/requirements-maturin.txt"
  maturin_ver="$("$py" -m maturin --version 2>/dev/null | awk '{print $2}' || true)"
  [ "$maturin_ver" = "$MATURIN_VERSION" ] || fail "maturin version $maturin_ver != $MATURIN_VERSION (ci/requirements-maturin.txt must pin it)"
fi
"$py" -m maturin --version >&2

build_id="${KVS3_BUILD_ID:-}"
[[ "$build_id" =~ ^[0-9a-f]{40}$ ]] || fail "KVS3_BUILD_ID must be a 40-char lowercase hex commit"
export KVS3_BUILD_ID="$build_id"

cargo metadata --locked --format-version 1 >/dev/null
cargo build --locked --release -p kvs3-kvcat -p kvs3-mocks3
"$py" -m maturin build --locked --release \
  --manifest-path crates/kvs3-engine/Cargo.toml --out "$out/wheel"
install -m 0755 target/release/kvcat "$out/bin/kvcat"
install -m 0755 target/release/mocks3 "$out/bin/mocks3"
wheel_raw="$(find "$out/wheel" -maxdepth 1 -type f -name 'kvs3-*.whl' | head -1)"
[ -n "$wheel_raw" ] || fail "maturin did not produce a kvs3 wheel"
python3 ci/normalize_wheel.py "$wheel_raw" "${wheel_raw}.norm" --epoch "$SOURCE_DATE_EPOCH"
mv "${wheel_raw}.norm" "$wheel_raw"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
[ -n "$version" ] || fail "workspace version not found in Cargo.toml"
wheel="$(find "$out/wheel" -maxdepth 1 -type f -name 'kvs3-*.whl' | head -1)"
[ -n "$wheel" ] || fail "maturin did not produce a kvs3 wheel"
"$py" deploy/docker/scripts/verify_wheel.py "$wheel" --version "$version" --build-id "$build_id"

got_kvcat="$("$out/bin/kvcat" --build-id)"
[ "$got_kvcat" = "$build_id" ] || fail "kvcat build id $got_kvcat != $build_id"
got_mocks3="$("$out/bin/mocks3" --build-id)"
[ "$got_mocks3" = "$build_id" ] || fail "mocks3 build id $got_mocks3 != $build_id"
readback="$(mktemp -d "${TMPDIR:-/tmp}/kvs3-wheel.XXXXXX")"
"$py" -m pip install --quiet --no-deps --disable-pip-version-check --target "$readback" "$wheel"
got_wheel="$(PYTHONPATH="$readback" "$py" -c 'import kvs3._native as n; print(n.__build_id__())')"
rm -rf "$readback"
[ "$got_wheel" = "$build_id" ] || fail "wheel build id $got_wheel != $build_id"

cp -a deploy/vllm/. "$out/config/vllm/"
cp -a deploy/kvcat/kvcat.toml "$out/config/kvcat/kvcat.toml"

"$py" - "$out" "$build_id" "$version" "$RUST_VERSION" "$PYTHON_ARTIFACTS" "$MATURIN_VERSION" "$SOURCE_DATE_EPOCH" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

out = Path(sys.argv[1])
build_id, version, rust, pyver, maturin, epoch = sys.argv[2:8]
files = {}
for p in sorted(out.rglob("*")):
    if not p.is_file() or p.name in ("MANIFEST.json", "SHA256SUMS"):
        continue
    data = p.read_bytes()
    files[p.relative_to(out).as_posix()] = {
        "sha256": hashlib.sha256(data).hexdigest(),
        "bytes": len(data),
    }
manifest = {
    "schema": "kvs3-artifacts/1",
    "build_id": build_id,
    "version": version,
    "epoch": int(epoch),
    "toolchain": {"rust": rust, "python_artifacts": pyver, "maturin": maturin},
    "files": files,
}
(out / "MANIFEST.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY
(
  cd "$out"
  find . -type f ! -name SHA256SUMS | sed 's#^\./##' | sort | xargs sha256sum > SHA256SUMS
)
echo "build-artifacts: built $out (build_id=$build_id)" >&2
