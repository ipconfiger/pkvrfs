#!/usr/bin/env python3
"""Red-assertion registry helper for kvs3.

The index lives in proof/red/index.toml (format: design/verification.md §2.3).
`archive` writes a kvs3-result/1 record capturing test node, actual value,
operator, threshold and pass/fail for a HEAD-artifact red run.
"""
from __future__ import annotations

import argparse
import datetime as _dt
import json
import operator as _op
import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
INDEX = ROOT / "proof" / "red" / "index.toml"

_OPS = {
    "==": _op.eq,
    "!=": _op.ne,
    "<=": _op.le,
    ">=": _op.ge,
    "<": _op.lt,
    ">": _op.gt,
}


def load_index(path: Path | None = None) -> list[dict]:
    p = path or INDEX
    if not p.is_file():
        return []
    with p.open("rb") as fh:
        return [dict(x) for x in tomllib.load(fh).get("red", [])]


def find_entry(rc: str, path: Path | None = None) -> dict:
    for e in load_index(path):
        if e.get("rc") == rc:
            return e
    raise SystemExit(f"rc {rc!r} not found in {path or INDEX}")


def _parse_scalar(text: str):
    try:
        return int(text)
    except ValueError:
        pass
    try:
        return float(text)
    except ValueError:
        return text


def _default_build_id() -> str:
    env = os.environ.get("KVS3_BUILD_ID")
    if env:
        return env.strip()
    try:
        out = subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", "HEAD"], stderr=subprocess.DEVNULL)
        return out.decode().strip()
    except Exception:  # noqa: BLE001
        return ""


def _git_full_commit(short: str) -> str:
    try:
        out = subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", short], stderr=subprocess.DEVNULL)
        return out.decode().strip()
    except Exception:  # noqa: BLE001
        return short


def _git_head() -> str:
    try:
        out = subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", "HEAD"], stderr=subprocess.DEVNULL)
        return out.decode().strip()
    except Exception:  # noqa: BLE001
        return ""


def _write_record(path: Path, record: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    text = json.dumps(record, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    if len(text.encode("utf-8")) > 64 * 1024:
        raise SystemExit(f"result record exceeds 64 KiB: {path}")
    path.write_text(json.dumps(record, sort_keys=True, indent=2, ensure_ascii=False) + "\n",
                    encoding="utf-8")


def cmd_archive(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="ci/red.py archive")
    ap.add_argument("--rc", required=True, help="RC id, e.g. RC-64")
    ap.add_argument("--test", default=None, help="full pytest node name")
    ap.add_argument("--metric", default=None, help="metric/observation name")
    ap.add_argument("--actual", required=True, help="observed value")
    ap.add_argument("--op", default="==", choices=sorted(_OPS))
    ap.add_argument("--limit", required=True, help="threshold/limit value")
    ap.add_argument("--build-id", default=None, help="artifact build id (must be HEAD)")
    ap.add_argument("--artifact-sha256", default=None)
    ap.add_argument("--env", default="0" * 16)
    ap.add_argument("--started-at", default=None)
    ap.add_argument("--note", default="")
    ap.add_argument("--out", default=None)
    ap.add_argument("--index", default=None)
    args = ap.parse_args(argv)

    index_path = Path(args.index) if args.index else INDEX
    entry = find_entry(args.rc, index_path)
    actual = _parse_scalar(args.actual)
    limit = _parse_scalar(args.limit)
    if (not isinstance(actual, (int, float)) or isinstance(actual, bool)
            or not isinstance(limit, (int, float)) or isinstance(limit, bool)):
        print("red archive: --actual and --limit must be numeric", file=sys.stderr)
        return 2
    passed = bool(_OPS[args.op](actual, limit))
    if passed:
        print(
            f"red archive: assertion {actual} {args.op} {limit} passed; "
            "a red archive must capture a failing assertion",
            file=sys.stderr,
        )
        return 2
    build_id = args.build_id or _default_build_id()
    if build_id and len(build_id) < 40:
        build_id = _git_full_commit(build_id)
    head = _git_head()
    if not re.fullmatch(r"[0-9a-f]{40}", build_id or ""):
        print(f"red archive: build id must be a 40-char commit, got {build_id!r}",
              file=sys.stderr)
        return 2
    if head and build_id != head:
        print(f"red archive: build id {build_id} != HEAD {head}", file=sys.stderr)
        return 2
    if not head:
        print("red archive: cannot determine git HEAD for build id check", file=sys.stderr)
        return 2
    started = args.started_at or _dt.datetime.now(_dt.timezone.utc).strftime(
        "%Y-%m-%dT%H:%M:%SZ")
    out_path = Path(args.out) if args.out else ROOT / entry["archive"]
    test_node = args.test or entry.get("test", "")
    metric_name = args.metric or f"{args.rc.lower().replace('-', '_')}_observed"
    record = {
        "schema": "kvs3-result/1",
        "scenario": f"red-{args.rc.lower()}",
        "gate": entry.get("gate", ""),
        "path": "loopback",
        "build_id": build_id,
        "artifact_sha256": args.artifact_sha256 or "0" * 64,
        "env": args.env,
        "started_at": started,
        "warmup_s": 0.0,
        "measure_s": 0.0,
        "valid": True,
        "invalid": [],
        "metrics": {
            metric_name: {
                "value": actual,
                "unit": "",
                "better": "lower",
                "n": 1,
                "cv": 0.0,
            }
        },
        "asserts": [{
            "id": args.rc,
            "op": args.op,
            "limit": limit,
            "pass": passed,
            "test": test_node,
            "actual": actual,
        }],
        "test": test_node,
        "state": entry.get("state", ""),
        "fixed_by": entry.get("fixed_by", ""),
    }
    if args.note:
        record["note"] = args.note
    _write_record(out_path, record)
    print(out_path)
    return 0


def cmd_interpret(argv: list[str]) -> int:
    """Translate an assertion/process failure for a registered perf/chaos red entry.

    Exit 0 when the failure matches the registered red expectation, 3 when the
    entry unexpectedly passed (must be re-registered as green), 1 otherwise.
    """
    ap = argparse.ArgumentParser(prog="ci/red.py interpret")
    ap.add_argument("--rc", required=True)
    ap.add_argument("--failed", type=int, default=1,
                    help="nonzero means the underlying assertion failed")
    ap.add_argument("--index", default=None)
    args = ap.parse_args(argv)
    entry = find_entry(args.rc, Path(args.index) if args.index else INDEX)
    state = str(entry.get("state", "")).lower()
    if state == "red":
        if args.failed:
            print(f"{args.rc}: failed as expected (state=red)")
            return 0
        print(f"{args.rc}: unexpectedly passed; change proof/red/index.toml state to green")
        return 3
    if args.failed:
        print(f"{args.rc}: failed while state={state}")
        return 1
    print(f"{args.rc}: passed (state={state})")
    return 0


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if not args or args[0] in ("-h", "--help"):
        print("usage: ci/red.py {archive,interpret} ...")
        return 0 if args else 2
    cmd, rest = args[0], args[1:]
    if cmd == "archive":
        return cmd_archive(rest)
    if cmd == "interpret":
        return cmd_interpret(rest)
    print(f"unknown subcommand: {cmd}", file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
