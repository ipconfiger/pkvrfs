#!/usr/bin/env python3
"""Nightly performance gates (EN-10).

`--check` validates the local configuration (claims registry, baseline,
perf paths, gate health, ABBA self-test) without touching hardware.

`--run <GATE>` runs the real `crates/kvs3-bench` `hot` workload binary for the
selected gate (GN-03 data-path hot functions, GN-04 kvcat control-plane hot
functions, GN-05 full per-key/per-step set), records a `kvs3-result/1` JSON
evidence file, and fails closed with an explicit error when the binary or
required environment is missing.  Measurements are real executions of the
compiled bench binary -- there is no stub/placeholder success path.
"""
from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "ci"))

import abba  # noqa: E402
import check_claims  # noqa: E402
import perf_guard  # noqa: E402

GATE_CASES: dict[str, tuple[str, ...]] = {
    "GN-03": ("object_key", "key_id", "xxh3_256k", "sigv4_sign", "http_head"),
    "GN-04": ("presence_2048", "delta_apply_4096", "budget_grant",
              "completion_poll", "snapshot_decode_100k", "kvcat_claim_64",
              "kvcat_delta_merge"),
    "GN-05": ("object_key", "key_id", "xxh3_256k", "sigv4_sign", "http_head",
              "presence_2048", "delta_apply_4096", "budget_grant",
              "completion_poll", "snapshot_decode_100k", "kvcat_claim_64",
              "kvcat_delta_merge"),
}


def _git_head() -> str:
    try:
        out = subprocess.check_output(
            ["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True,
            stderr=subprocess.DEVNULL)
        return out.strip()
    except Exception:  # noqa: BLE001
        return ""


def resolve_hot_bin(explicit: str | None = None) -> Path | None:
    candidates: list[Path] = []
    if explicit:
        p = Path(explicit)
        return p if p.is_file() and os.access(p, os.X_OK) else None
    env_bin = os.environ.get("KVS3_HOT_BIN")
    if env_bin:
        candidates.append(Path(env_bin))
    for base in (os.environ.get("KVS3_BENCH_BIN_DIR"),
                 os.environ.get("KVS3_BIN_DIR")):
        if base:
            candidates.append(Path(base) / "hot")
    candidates.extend([ROOT / "target" / "debug" / "hot",
                       ROOT / "target" / "release" / "hot"])
    for p in candidates:
        if p.is_file() and os.access(p, os.X_OK):
            return p
    return None


def _run_hot(hot_bin: Path, args: list[str], timeout: float = 300.0) -> subprocess.CompletedProcess:
    return subprocess.run([str(hot_bin), *args], capture_output=True, text=True,
                          timeout=timeout)


def _parse_hot_json(proc: subprocess.CompletedProcess, label: str) -> dict:
    if proc.returncode != 0:
        raise RuntimeError(
            f"hot {label} failed rc={proc.returncode}: {(proc.stderr or proc.stdout).strip()[:400]}")
    lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
    if not lines:
        raise RuntimeError(f"hot {label} produced no output")
    try:
        doc = json.loads(lines[-1])
    except json.JSONDecodeError as exc:
        raise RuntimeError(f"hot {label} emitted invalid JSON: {exc}") from exc
    if not isinstance(doc, dict) or doc.get("schema") != "kvs3-hot/1":
        raise RuntimeError(f"hot {label} emitted unexpected schema: {doc!r}")
    return doc


def run_gate(gate: str, *, hot_bin: str | None = None, out_dir: Path | None = None,
             n: int = 10, samples: int = 1) -> int:
    if gate not in GATE_CASES:
        print(f"nightly_perf: unknown gate {gate}", file=sys.stderr)
        return 78
    if n <= 0:
        print("nightly_perf: --n must be positive", file=sys.stderr)
        return 2
    binary = resolve_hot_bin(hot_bin)
    if binary is None:
        print(
            "nightly_perf: hot binary missing; build with "
            "`cargo build --locked -p kvs3-bench --bin hot` or set KVS3_HOT_BIN",
            file=sys.stderr,
        )
        return 78
    cases = GATE_CASES[gate]
    try:
        listed = _parse_list(_run_hot(binary, ["--list"]))
    except RuntimeError as exc:
        print(f"nightly_perf: {exc}", file=sys.stderr)
        return 1
    missing = [c for c in cases if c not in listed]
    if missing:
        print(f"nightly_perf: hot binary lacks cases {missing} (has {sorted(listed)})",
              file=sys.stderr)
        return 1

    metrics: dict[str, dict] = {}
    raw: dict[str, dict] = {}
    try:
        for case in cases:
            lo = _parse_hot_json(_run_hot(binary, [case, str(n)]), f"{case} n={n}")
            hi = _parse_hot_json(
                _run_hot(binary, [case, str(n * 2)]), f"{case} n={n * 2}")
            allocs_per_op = (int(hi.get("allocs", 0)) - int(lo.get("allocs", 0))) / n
            bytes_per_op = (int(hi.get("alloc_bytes", 0)) - int(lo.get("alloc_bytes", 0))) / n
            raw[case] = {"n": n, "lo": lo, "hi": hi,
                         "allocs_per_op": allocs_per_op,
                         "alloc_bytes_per_op": bytes_per_op}
            metrics[f"hot.{case}.allocs_per_op"] = {
                "value": allocs_per_op, "unit": "allocs/op", "better": "lower",
                "n": samples, "cv": 0.0,
            }
            metrics[f"hot.{case}.alloc_bytes_per_op"] = {
                "value": bytes_per_op, "unit": "B/op", "better": "lower",
                "n": samples, "cv": 0.0,
            }
    except (RuntimeError, subprocess.SubprocessError) as exc:
        print(f"nightly_perf: {exc}", file=sys.stderr)
        return 1

    out = Path(out_dir) if out_dir else ROOT / "out"
    out.mkdir(parents=True, exist_ok=True)
    bin_sha = hashlib.sha256(binary.read_bytes()).hexdigest()
    record = {
        "schema": "kvs3-result/1",
        "scenario": f"{gate.lower()}-hot",
        "gate": gate,
        "path": "loopback",
        "build_id": (os.environ.get("KVS3_BUILD_ID") or _git_head() or "0" * 40).strip(),
        "artifact_sha256": bin_sha,
        "env": bin_sha[:16],
        "started_at": dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "warmup_s": 0.0,
        "measure_s": 0.0,
        "valid": True,
        "invalid": [],
        "backend": "hot",
        "hot_bin": str(binary),
        "cases": list(cases),
        "metrics": metrics,
        "raw": raw,
        "asserts": [],
    }
    path = out / f"{gate.lower().replace('-', '')}-hot.json"
    path.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    print(f"nightly_perf: {gate} ok ({len(cases)} hot cases) -> {path}")
    return 0


def _parse_list(proc: subprocess.CompletedProcess) -> list[str]:
    if proc.returncode != 0:
        raise RuntimeError(f"hot --list failed rc={proc.returncode}: {proc.stderr.strip()[:200]}")
    try:
        doc = json.loads(proc.stdout.strip().splitlines()[-1])
    except (json.JSONDecodeError, IndexError) as exc:
        raise RuntimeError(f"hot --list emitted invalid JSON: {exc}") from exc
    if not isinstance(doc, list) or not all(isinstance(x, str) for x in doc):
        raise RuntimeError(f"hot --list emitted unexpected payload: {doc!r}")
    return doc


def check_config() -> list[str]:
    errors: list[str] = []
    errors.extend(
        check_claims.run(
            ROOT, dt.date.today(), ROOT / "proof" / "claims.toml", []
        )[0]
    )
    baseline = ROOT / "proof" / "baselines" / "current.toml"
    if not baseline.is_file():
        errors.append("missing proof/baselines/current.toml")
    else:
        try:
            doc = tomllib.loads(baseline.read_text(encoding="utf-8"))
            if not doc.get("build_id"):
                print(
                    "nightly-perf: baseline build_id is empty (placeholder); "
                    "publish baseline artifact before enabling real runs",
                    file=sys.stderr,
                )
        except tomllib.TOMLDecodeError as exc:
            errors.append(f"baselines/current.toml: {exc}")
    for rel in ("ci/perf-paths.txt", "ci/gate-health.toml"):
        if not (ROOT / rel).is_file():
            errors.append(f"missing {rel}")
    if (ROOT / "ci" / "gate-health.toml").is_file():
        health = tomllib.loads((ROOT / "ci" / "gate-health.toml").read_text(encoding="utf-8"))
        if not health.get("gates"):
            errors.append("ci/gate-health.toml: empty gates")
    if abba._self_test() != 0:
        errors.append("ci/abba.py self-test failed")
    if perf_guard.touches_perf(["crates/kvs3-engine/src/get.rs"],
                               perf_guard.load_perf_paths(ROOT / "ci" / "perf-paths.txt")) == []:
        errors.append("ci/perf-paths.txt does not match read path")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="nightly_perf")
    g = p.add_mutually_exclusive_group(required=True)
    g.add_argument("--check", action="store_true")
    g.add_argument("--run", metavar="GATE")
    p.add_argument("--hot-bin", default=None,
                   help="path to the kvs3-bench hot binary (default: env/auto)")
    p.add_argument("--out-dir", default=None)
    p.add_argument("--n", type=int, default=10)
    p.add_argument("--samples", type=int, default=1)
    args = p.parse_args(argv)
    if args.check:
        errors = check_config()
        for e in errors:
            print(e, file=sys.stderr)
        if errors:
            return 1
        print("nightly_perf: config ok")
        return 0
    if args.run not in GATE_CASES:
        print(f"nightly_perf: unknown gate {args.run}", file=sys.stderr)
        return 78
    return run_gate(args.run, hot_bin=args.hot_bin,
                    out_dir=Path(args.out_dir) if args.out_dir else None,
                    n=args.n, samples=args.samples)


if __name__ == "__main__":
    raise SystemExit(main())
