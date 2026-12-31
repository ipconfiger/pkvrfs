#!/usr/bin/env bash
# Fetch the kvs3 artifact bundle used by nightly component gates.
#
# Default: take the artifacts of the latest successful ci.yml push on main,
# verify MANIFEST.json, export KVS3_BUILD_ID and check out the test code at the
# same commit (main may be newer than the last successful build).
#
# --baseline <commit>: download the prerelease baseline-<first12> asset,
# verify its hashes, keep the current test code and use the packaged config/.
#
# Callers need permissions: contents: read, actions: read (gh artifact API
# answers 403 without actions: read).
set -euo pipefail

usage() {
  cat <<'EOF'
Usage: ci/fetch_artifacts.sh [DEST] [--baseline <commit>] [--no-checkout]
  DEST           extraction directory (default: dist)
  --baseline C   use prerelease baseline-<first12(C)> instead of latest ci run
  --no-checkout  do not switch the repo to the built commit (default mode only)
EOF
}

DEST="dist"
BASELINE=""
CHECKOUT=1
ARGS=()
while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --baseline)
      [ $# -ge 2 ] || { echo "--baseline needs a commit" >&2; exit 2; }
      BASELINE="$2"; shift 2 ;;
    --baseline=*)
      BASELINE="${1#*=}"; shift ;;
    --no-checkout) CHECKOUT=0; shift ;;
    --) shift; while [ $# -gt 0 ]; do ARGS+=("$1"); shift; done ;;
    -*) echo "unknown option: $1" >&2; exit 2 ;;
    *) ARGS+=("$1"); shift ;;
  esac
done
if [ ${#ARGS[@]} -gt 0 ]; then DEST="${ARGS[0]}"; fi

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$DEST"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/kvs3-fetch.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

RUN_ID=""
BUILD_ID=""
if [ -n "$BASELINE" ]; then
  if ! [[ "$BASELINE" =~ ^[0-9a-f]{40}$ ]]; then
    echo "--baseline requires a full 40-char lowercase commit: $BASELINE" >&2
    exit 2
  fi
  SHORT="$(printf '%s' "$BASELINE" | cut -c1-12)"
  TAG="baseline-$SHORT"
  echo "fetching baseline release $TAG" >&2
  gh release download "$TAG" --pattern 'kvs3-artifacts.tar' --dir "$TMP"
  gh release download "$TAG" --pattern 'ARTIFACTS.toml' --dir "$TMP"
  [ -f "$TMP/ARTIFACTS.toml" ] || {
    echo "baseline release $TAG is missing ARTIFACTS.toml; refusing to use it" >&2
    exit 1
  }
  BUILD_ID="$BASELINE"
else
  read -r RUN_ID BUILD_ID < <(gh run list \
      --workflow ci.yml --branch main --event push --status success --limit 1 \
      --json databaseId,headSha \
      --jq '.[0] | "\(.databaseId) \(.headSha)"') || true
  if [ -z "${RUN_ID:-}" ] || [ -z "${BUILD_ID:-}" ]; then
    echo "no successful ci.yml push run found on main" >&2
    exit 1
  fi
  echo "downloading kvs3-artifacts from ci run $RUN_ID (commit $BUILD_ID)" >&2
  gh run download "$RUN_ID" -n kvs3-artifacts -D "$TMP"
fi

TAR="$(find "$TMP" -maxdepth 2 -type f -name 'kvs3-artifacts.tar' | head -1)"
if [ -z "$TAR" ]; then
  echo "kvs3-artifacts.tar not found in downloaded artifacts" >&2
  find "$TMP" -maxdepth 3 -type f >&2 || true
  exit 1
fi
if [ -n "$BASELINE" ]; then
  python3 - "$TMP/ARTIFACTS.toml" "$TAR" "$BASELINE" <<'PY'
import hashlib, re, sys, tomllib
from pathlib import Path
doc = tomllib.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
tar_sha = hashlib.sha256(Path(sys.argv[2]).read_bytes()).hexdigest()
expected_build = sys.argv[3]
build_id = doc.get("build_id")
if not isinstance(build_id, str) or build_id != expected_build:
    sys.exit(f"ARTIFACTS.toml build_id {build_id!r} != requested baseline {expected_build!r}")
tar_key = doc.get("tarball_sha256")
if not isinstance(tar_key, str) or not re.fullmatch(r"[0-9a-fA-F]{64}", tar_key):
    sys.exit("ARTIFACTS.toml missing valid tarball_sha256")
if tar_key.lower() != tar_sha:
    sys.exit(f"artifact sha256 {tar_sha} != ARTIFACTS.toml tarball_sha256 {tar_key}")
asset = doc.get("asset")
if asset is not None and asset != "kvs3-artifacts.tar":
    sys.exit(f"ARTIFACTS.toml asset {asset!r} is not kvs3-artifacts.tar")
PY
fi

rm -rf "$DEST"/bin "$DEST"/wheel "$DEST"/config "$DEST"/MANIFEST.json
tar -xf "$TAR" -C "$DEST"
mkdir -p "$DEST"

if [ ! -f "$DEST/MANIFEST.json" ]; then
  echo "MANIFEST.json missing from kvs3 artifact bundle" >&2
  exit 1
fi
if [ -z "$BUILD_ID" ]; then
  BUILD_ID="$(python3 - "$DEST/MANIFEST.json" <<'PY'
import json, sys
doc = json.load(open(sys.argv[1]))
print(doc.get("build_id") or doc.get("build", {}).get("id") or "")
PY
)"
fi
python3 - "$DEST" "$BUILD_ID" <<'PY'
import hashlib, json, sys
from pathlib import Path
dest = Path(sys.argv[1])
expected_build = sys.argv[2].strip()
doc = json.loads((dest / "MANIFEST.json").read_text(encoding="utf-8"))
found_build = str(doc.get("build_id") or doc.get("build", {}).get("id") or "")
if expected_build and found_build and found_build != expected_build:
    sys.exit(f"MANIFEST build_id {found_build!r} != expected {expected_build!r}")
if expected_build and not found_build:
    sys.exit("MANIFEST.json has no build_id")
files = doc.get("files") or doc.get("artifacts") or {}
checks = []
if isinstance(files, dict):
    for name, meta in files.items():
        if isinstance(meta, str):
            sha = meta if len(meta) == 64 else None
        elif isinstance(meta, dict):
            sha = meta.get("sha256") or meta.get("hash")
        else:
            sha = None
        checks.append((name, sha))
elif isinstance(files, list):
    for item in files:
        if not isinstance(item, dict):
            continue
        name = item.get("path") or item.get("name")
        sha = item.get("sha256") or item.get("hash")
        if name:
            checks.append((name, sha))
for name, sha in checks:
    if not sha or len(sha) != 64:
        sys.exit(f"MANIFEST entry {name!r} has no sha256")
    p = dest / name
    if not p.is_file():
        p2 = dest / Path(name).name
        if p2.is_file():
            p = p2
        else:
            sys.exit(f"artifact file missing: {name}")
    got = hashlib.sha256(p.read_bytes()).hexdigest()
    if got != sha.lower():
        sys.exit(f"sha256 mismatch for {name}: {got} != {sha}")
for need in ("bin/kvcat", "bin/mocks3"):
    if not (dest / need).is_file():
        sys.exit(f"missing {need} in artifact bundle")
if not list((dest / "wheel").glob("kvs3-*.whl")):
    sys.exit("missing wheel/kvs3-*.whl in artifact bundle")
PY

if [ -z "$BUILD_ID" ]; then
  echo "artifact build_id is empty" >&2
  exit 1
fi
if [ -n "$BASELINE" ]; then
  echo "baseline artifact build_id=$BUILD_ID (test code stays at current checkout)" >&2
else
  echo "artifact build_id=$BUILD_ID" >&2
  if [ "$CHECKOUT" -eq 1 ] && [ -d "$ROOT/.git" ]; then
    git -C "$ROOT" fetch --depth 1 origin "$BUILD_ID" >/dev/null 2>&1 || git -C "$ROOT" fetch origin "$BUILD_ID" >/dev/null 2>&1 || true
    git -C "$ROOT" checkout --detach "$BUILD_ID"
  fi
fi

cat > "$DEST/fetch-env.sh" <<EOF
export KVS3_BUILD_ID="$BUILD_ID"
export KVS3_ARTIFACTS_DIR="$DEST"
EOF
if [ -n "${GITHUB_ENV:-}" ]; then
  {
    echo "KVS3_BUILD_ID=$BUILD_ID"
    echo "KVS3_ARTIFACTS_DIR=$DEST"
  } >> "$GITHUB_ENV"
fi
cat "$DEST/fetch-env.sh"
