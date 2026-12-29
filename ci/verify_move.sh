#!/usr/bin/env bash
# Verify the EN-02 pure test-module move against a base commit.
#
# Usage: ci/verify_move.sh [base]
#   base defaults to HEAD (the pre-move commit while the move is uncommitted).
#
# Checks:
#   1. Every module body moved out of a source file equals the new
#      crates/<crate>/src/tests/*.rs file after standalone rustfmt.
#   2. Production code before the first #[cfg(test)] module is byte-identical
#      to base, and each expected #[cfg(test)] declaration is present.
#   3. The workspace test-name set from cargo nextest (or cargo test --list)
#      is identical between base and the working tree.
set -euo pipefail

base="${1:-HEAD}"
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

if ! git rev-parse --verify "${base}^{commit}" >/dev/null 2>&1; then
  echo "verify_move: unknown base commit: ${base}" >&2
  exit 2
fi

tmp_dir="$(mktemp -d "${TMPDIR:-/tmp}/kvs3-verify-move.XXXXXX")"
cleanup() {
  git worktree remove --force "$tmp_dir/base" >/dev/null 2>&1 || true
  rm -rf "$tmp_dir"
}
trap cleanup EXIT

git worktree add --detach "$tmp_dir/base" "$base" >/dev/null 2>&1

python3 - "$tmp_dir/base" "$repo_root" <<'PY'
import re
import subprocess
import sys
from pathlib import Path

base_dir = Path(sys.argv[1])
root = Path(sys.argv[2])

# (source file relative to repo, module name, new relative file)
MOVES = []

for name in [
    "presence", "config", "get", "kvcat_client", "budget", "breaker",
    "metrics", "verify", "slots", "numa", "rdma", "sched", "flags", "frontier",
]:
    MOVES.append((
        f"crates/kvs3-engine/src/{name}.rs",
        "tests",
        f"crates/kvs3-engine/src/tests/{name}.rs",
    ))
MOVES.append((
    "crates/kvs3-engine/src/lib.rs",
    "tests",
    "crates/kvs3-engine/src/tests/mod.rs",
))

for name in [
    "state", "snapshot", "gc", "api", "config", "dwpd", "shares", "admin",
    "features", "metrics", "frontier", "deleter",
]:
    MOVES.append((
        f"crates/kvs3-kvcat/src/{name}.rs",
        "tests",
        f"crates/kvs3-kvcat/src/tests/{name}.rs",
    ))
MOVES.extend([
    ("crates/kvs3-kvcat/src/reconcile.rs", "tests",
     "crates/kvs3-kvcat/src/tests/reconcile.rs"),
    ("crates/kvs3-kvcat/src/reconcile.rs", "discovery_tests",
     "crates/kvs3-kvcat/src/tests/reconcile_discovery.rs"),
    ("crates/kvs3-kvcat/src/reconcile.rs", "durability_tests",
     "crates/kvs3-kvcat/src/tests/reconcile_durability.rs"),
])

for name in ["key", "ns", "fuse16", "proto", "snapfmt", "xxh3"]:
    MOVES.append((
        f"crates/kvs3-common/src/{name}.rs",
        "tests",
        f"crates/kvs3-common/src/tests/{name}.rs",
    ))
for name in ["http1", "sigv4", "memory"]:
    MOVES.append((
        f"crates/kvs3-common/src/s3/{name}.rs",
        "tests",
        f"crates/kvs3-common/src/tests/s3_{name}.rs",
    ))


def find_matching_brace(text: str, open_idx: int) -> int:
    i = open_idx + 1
    n = len(text)
    depth = 1
    while i < n:
        c = text[i]
        if c == "/" and i + 1 < n and text[i + 1] == "/":
            j = text.find("\n", i)
            i = n if j < 0 else j + 1
            continue
        if c == "/" and i + 1 < n and text[i + 1] == "*":
            d = 1
            i += 2
            while i < n and d:
                if text[i] == "/" and i + 1 < n and text[i + 1] == "*":
                    d += 1
                    i += 2
                elif text[i] == "*" and i + 1 < n and text[i + 1] == "/":
                    d -= 1
                    i += 2
                else:
                    i += 1
            continue
        if c in "rbc":
            j = i
            if c in "bc" and i + 1 < n and text[i + 1] == "r":
                j = i + 1
            if j == i or (j < n and text[j] == "r"):
                k = j + 1
                hashes = 0
                while k < n and text[k] == "#":
                    hashes += 1
                    k += 1
                if k < n and text[k] == '"':
                    prev = text[i - 1] if i > 0 else ""
                    if not (prev.isalnum() or prev == "_"):
                        endseq = '"' + "#" * hashes
                        end = text.find(endseq, k + 1)
                        if end < 0:
                            raise RuntimeError("unterminated raw string")
                        i = end + len(endseq)
                        continue
        if c == '"':
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                elif text[i] == '"':
                    i += 1
                    break
                else:
                    i += 1
            continue
        if c == "'":
            if i + 1 < n and text[i + 1] == "\\":
                i += 2
                while i < n and text[i] != "'":
                    i += 1
                i += 1
                continue
            if i + 2 < n and text[i + 2] == "'":
                i += 3
                continue
            i += 1
            continue
        if c == "{":
            depth += 1
            i += 1
            continue
        if c == "}":
            depth -= 1
            if depth == 0:
                return i
            i += 1
            continue
        i += 1
    raise RuntimeError("unmatched brace")


def module_body(text: str, source: str, module: str) -> str:
    pattern = re.compile(
        r"#\[cfg\(test\)\]\nmod " + re.escape(module) + r" \{",
        re.M,
    )
    match = pattern.search(text)
    if match is None:
        raise RuntimeError(f"{source}: module {module} not found")
    open_idx = match.end() - 1
    close_idx = find_matching_brace(text, open_idx)
    body_start = open_idx + 1
    if body_start < len(text) and text[body_start] == "\n":
        body_start += 1
    return text[body_start:close_idx]


errors = []
base_sources = {}
for source, module, new_file in MOVES:
    if source not in base_sources:
        base_sources[source] = (
            base_dir / source
        ).read_text()
    body = module_body(base_sources[source], source, module)
    formatted = subprocess.run(
        ["rustfmt", "--edition", "2021", "--emit", "stdout"],
        input=body,
        text=True,
        capture_output=True,
    )
    if formatted.returncode != 0:
        errors.append(f"{source}::{module}: rustfmt failed: {formatted.stderr.strip()}")
        continue
    new_path = root / new_file
    if not new_path.exists():
        errors.append(f"{new_file}: missing")
        continue
    if new_path.read_text() != formatted.stdout:
        errors.append(f"{source}::{module}: body differs from {new_file} after rustfmt")

# Production prefix and declarations must match expectations.
by_source = {}
for source, module, new_file in MOVES:
    by_source.setdefault(source, []).append((module, new_file))

for source, modules in by_source.items():
    base_text = base_sources[source]
    cur_text = (root / source).read_text()
    if "#[cfg(test)]" not in base_text or "#[cfg(test)]" not in cur_text:
        errors.append(f"{source}: missing #[cfg(test)] declaration")
        continue
    if base_text.split("#[cfg(test)]", 1)[0] != cur_text.split("#[cfg(test)]", 1)[0]:
        errors.append(f"{source}: production code before #[cfg(test)] differs from base")
    tail = cur_text.split("#[cfg(test)]", 1)[1]
    for module, new_file in modules:
        if source == "crates/kvs3-engine/src/lib.rs" and module == "tests":
            expected = "#[cfg(test)]\nmod tests;\n"
        else:
            rel = new_file.split("/src/", 1)[1]
            if "/s3/" in source:
                rel = "../" + rel
            expected = (
                '#[cfg(test)]\n#[path = "' + rel + '"]\nmod ' + module + ";\n"
            )
        if expected.split("\n", 1)[1] not in cur_text:
            errors.append(
                f"{source}::{module}: expected declaration missing: {expected!r}"
            )

if errors:
    for error in errors:
        print(f"verify_move: ERROR: {error}", file=sys.stderr)
    sys.exit(1)

print(f"verify_move: {len(MOVES)} module bodies match base after rustfmt")
print(f"verify_move: production code outside tests matches base in {len(by_source)} source files")
PY

collect_tests() {
  local dir="$1"
  local target_dir="$2"
  local out="$3"
  if command -v cargo-nextest >/dev/null 2>&1; then
    (
      cd "$dir"
      CARGO_TARGET_DIR="$target_dir" cargo nextest list --workspace \
        --message-format json 2>/dev/null \
        | python3 -c 'import json, sys; payload = json.load(sys.stdin); print("\n".join(sorted({t["name"] for t in payload["tests"]})))' \
        > "$out"
    )
  else
    (
      cd "$dir"
      CARGO_TARGET_DIR="$target_dir" cargo test --workspace -- --list 2>/dev/null \
        | grep ': test$' \
        | sed 's/: test$//' \
        | sort -u > "$out"
    )
  fi
}

current_target="${CARGO_TARGET_DIR:-$repo_root/target}"
collect_tests "$repo_root" "$current_target" "$tmp_dir/current_tests.txt"
collect_tests "$tmp_dir/base" "$tmp_dir/base-target" "$tmp_dir/base_tests.txt"

if ! diff -u "$tmp_dir/base_tests.txt" "$tmp_dir/current_tests.txt"; then
  echo "verify_move: ERROR: test name sets differ between base and working tree" >&2
  exit 1
fi

test_count="$(wc -l < "$tmp_dir/current_tests.txt" | tr -d ' ')"
echo "verify_move: test name sets match (${test_count} tests)"
