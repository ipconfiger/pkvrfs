#!/usr/bin/env python3
"""Performance-path PR rule (EN-10 design 5).

Offline checker: reads changed file list and GitHub commit statuses JSON
produced by CI.  A PR touching ci/perf-paths.txt (excluding test directories)
requires a successful `perf/abba` status written by github-actions[bot] whose
description contains the current PR's perf-path patch-id.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path
from typing import Any, Iterable

ROOT = Path(__file__).resolve().parents[1]
BOT_LOGIN = "github-actions[bot]"
CONTEXT = "perf/abba"


def load_perf_paths(path: Path) -> list[str]:
    out = []
    for line in path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        out.append(line)
    return out


def _is_test_path(path: str) -> bool:
    p = path.replace("\\", "/")
    return p.startswith("tests/") or "/tests/" in p or p.endswith("_test.py") or "/test_" in p


def touches_perf(changed: Iterable[str], patterns: Iterable[str]) -> list[str]:
    pats = [p for p in patterns if p]
    hits = []
    for raw in changed:
        path = raw.strip().replace("\\", "/")
        if not path or _is_test_path(path):
            continue
        for pat in pats:
            if pat.endswith("/"):
                if path.startswith(pat):
                    hits.append(path)
                    break
            elif path == pat or path.startswith(pat + "/"):
                hits.append(path)
                break
            elif "*" in pat:
                rx = "^" + re.escape(pat).replace(r"\*", ".*") + "$"
                if re.match(rx, path):
                    hits.append(path)
                    break
    return sorted(set(hits))


def has_valid_status(
    statuses: list[dict[str, Any]],
    patch_id: str,
    *,
    context: str = CONTEXT,
    bot: str = BOT_LOGIN,
) -> list[dict[str, Any]]:
    matches = []
    for st in statuses:
        if not isinstance(st, dict):
            continue
        if st.get("context") != context or st.get("state") != "success":
            continue
        creator = (
            (st.get("creator") or {}).get("login")
            if isinstance(st.get("creator"), dict)
            else st.get("creator_login")
        )
        if creator != bot:
            continue
        desc = str(st.get("description") or "")
        if patch_id and patch_id in desc:
            matches.append(st)
    return matches


def check(
    changed: list[str],
    patterns: list[str],
    statuses: list[dict[str, Any]],
    patch_id: str,
    labels: Iterable[str] = (),
    freshness_stale: Iterable[str] = (),
) -> tuple[bool, str]:
    hits = touches_perf(changed, patterns)
    if not hits:
        return True, "not a perf-path PR"
    if "perf-exempt" in set(labels):
        return True, "perf-exempt label present (requires code-owner approval in review)"
    stale = [str(x) for x in freshness_stale if str(x).strip()]
    if stale:
        return False, "nightly gate freshness stale: " + "; ".join(stale[:5])
    if not patch_id:
        return False, "missing perf-path patch-id for " + ", ".join(hits[:5])
    matches = has_valid_status(statuses, patch_id)
    if matches:
        return True, f"perf/abba success status matches patch-id {patch_id[:12]}"
    return False, (
        "PR touches performance paths without a matching perf/abba success status: "
        + ", ".join(hits[:8])
    )


def _self_test() -> int:
    errors: list[str] = []
    patterns = ["crates/kvs3-engine/src/"]
    read_path = ["crates/kvs3-engine/src/get.rs"]
    status = [{
        "context": "perf/abba",
        "state": "success",
        "creator": {"login": BOT_LOGIN},
        "description": "patch-id abc123",
    }]
    ok, msg = check(read_path, patterns, [], "abc123")
    if ok:
        errors.append(f"perf path without status unexpectedly passed: {msg}")
    ok, msg = check(read_path, patterns, status, "abc123")
    if not ok:
        errors.append(f"matching perf/abba status unexpectedly failed: {msg}")
    ok, msg = check(["docs/install-deploy.md"], patterns, [], "abc123")
    if not ok:
        errors.append(f"non-perf path unexpectedly failed: {msg}")
    ok, msg = check(read_path, patterns, status, "def456")
    if ok:
        errors.append(f"mismatched patch-id unexpectedly passed: {msg}")
    forged = [dict(status[0], creator={"login": "someone"})]
    ok, msg = check(read_path, patterns, forged, "abc123")
    if ok:
        errors.append(f"forged status creator unexpectedly passed: {msg}")
    ok, msg = check(read_path, patterns, status, "abc123",
                    freshness_stale=["GN-03: stale 100h > 48h"])
    if ok:
        errors.append(f"stale nightly freshness unexpectedly passed: {msg}")
    if errors:
        for e in errors:
            print(f"perf_guard self-test: {e}", file=sys.stderr)
        return 1
    print("perf_guard self-test: ok")
    return 0


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="perf_guard")
    p.add_argument("--paths", default=str(ROOT / "ci" / "perf-paths.txt"))
    p.add_argument("--changed-files",
                   help="JSON list or newline-separated file of changed paths")
    p.add_argument("--statuses", help="JSON list of commit statuses")
    p.add_argument("--patch-id", default="")
    p.add_argument("--labels", default="", help="comma-separated PR labels")
    p.add_argument("--freshness", default=None,
                   help="JSON status file from nightly_freshness.py (stale list)")
    p.add_argument("--out-json", default=None,
                   help="write machine-readable perf gate verdict")
    p.add_argument("--not-pr", action="store_true", help="record a non-PR run")
    p.add_argument("--test", action="store_true")
    args = p.parse_args(argv)
    if args.test:
        return _self_test()
    if args.not_pr:
        meta = {"schema": "kvs3-perf-gate/1", "applicable": False,
                "ok": True, "message": "not a pull_request", "hits": []}
        if args.out_json:
            out = Path(args.out_json)
            out.parent.mkdir(parents=True, exist_ok=True)
            out.write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
        print(meta["message"])
        return 0
    if not args.changed_files or not args.statuses:
        p.error("--changed-files and --statuses are required unless --test/--not-pr is set")
    changed_path = Path(args.changed_files)
    raw = changed_path.read_text(encoding="utf-8") if changed_path.is_file() else args.changed_files
    try:
        parsed = json.loads(raw)
        changed = parsed if isinstance(parsed, list) else [str(parsed)]
    except json.JSONDecodeError:
        changed = [ln.strip() for ln in raw.splitlines() if ln.strip()]
    statuses = json.loads(Path(args.statuses).read_text(encoding="utf-8"))
    labels = [x.strip() for x in args.labels.split(",") if x.strip()]
    stale: list[str] = []
    if args.freshness and Path(args.freshness).is_file():
        try:
            fdoc = json.loads(Path(args.freshness).read_text(encoding="utf-8"))
            stale = [str(x) for x in (fdoc.get("stale") or [])]
        except json.JSONDecodeError:
            stale = ["freshness status unreadable"]
    patterns = load_perf_paths(Path(args.paths))
    ok, msg = check(changed, patterns, statuses, args.patch_id, labels, stale)
    if args.out_json:
        meta = {
            "schema": "kvs3-perf-gate/1",
            "applicable": bool(touches_perf(changed, patterns)),
            "ok": bool(ok),
            "message": msg,
            "hits": touches_perf(changed, patterns),
        }
        out = Path(args.out_json)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(meta, indent=2) + "\n", encoding="utf-8")
    print(msg)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
