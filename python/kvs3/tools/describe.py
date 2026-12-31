"""kvs3 describe: self-describing JSON for config, metrics, events and keyspace (EN-25)."""
from __future__ import annotations

import argparse
import json
import os
import sys
import tomllib
from pathlib import Path
from typing import Any, Optional

from .. import _schema_gen, metrics, obslog
from .._paths import find_repo_root

ROOT = find_repo_root("ci/keyspace.toml")
PACKAGE_KEYSPACE = Path(__file__).resolve().parent.parent / "data" / "keyspace.toml"


def _resolve_default_keyspace() -> Path:
    explicit = os.environ.get("KVS3_KEYSPACE_TOML")
    if explicit:
        return Path(explicit)
    candidate = ROOT / "ci" / "keyspace.toml"
    if candidate.is_file():
        return candidate
    if PACKAGE_KEYSPACE.is_file():
        return PACKAGE_KEYSPACE
    return candidate


DEFAULT_KEYSPACE = _resolve_default_keyspace()

EXIT_CODES = {
    "ok": 0,
    "error": 1,
    "usage": 2,
    "writer_identity_lost": 3,
    "write_gate_degraded": 4,
    "internal_error": 70,
    "temporary_failure": 75,
    "bad_config": 78,
}


def load_keyspace(path: Path) -> dict[str, Any]:
    with open(path, "rb") as fh:
        data = tomllib.load(fh)
    if not isinstance(data, dict) or "family" not in data:
        raise ValueError(f"{path}: missing [[family]] entries")
    return data


def describe(keyspace_path: Path = DEFAULT_KEYSPACE) -> dict[str, Any]:
    ks = load_keyspace(Path(keyspace_path))
    config = [
        {
            "path": e["path"],
            "type": e.get("type", "str"),
            "default": e.get("default"),
            "required": bool(e.get("required", False)),
            "consumer": e.get("consumer", "tier"),
            "since": e.get("since", "HEAD"),
        }
        for e in _schema_gen.KEYS
    ]
    metric_defs = [
        {
            "name": d.name,
            "full_name": d.full_name,
            "type": d.type,
            "labels": list(d.labels),
            "buckets": list(d.buckets),
        }
        for d in metrics.build_metric_definitions()
    ]
    keyspace = {
        "schema": ks.get("schema"),
        "bucket": ks.get("bucket", {}),
        "ports": ks.get("ports", {}),
        "families": [
            {
                "id": f.get("id"),
                "bucket": f.get("bucket"),
                "pattern": f.get("pattern"),
                "grant": f.get("grant"),
                "engine": list(f.get("engine", [])),
                "kvcat": list(f.get("kvcat", [])),
                "since": f.get("since", "HEAD"),
            }
            for f in ks.get("family", [])
        ],
    }
    return {
        "schema": 1,
        "config": config,
        "features": [
            {"name": name, "kind": spec.kind, "default": spec.default,
             "consumer": spec.consumer, "choices": list(spec.choices)}
            for name, spec in __import__("kvs3.features", fromlist=["REGISTRY"]).REGISTRY.items()
        ],
        "metrics": metric_defs,
        "log_events": sorted(obslog.ALL_EVENTS),
        "exit_codes": dict(EXIT_CODES),
        "keyspace": keyspace,
        "key_layout": keyspace,
    }


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="python -m kvs3.tools.describe")
    parser.add_argument("--keyspace", default=str(DEFAULT_KEYSPACE))
    parser.add_argument("--pretty", action="store_true")
    args = parser.parse_args(argv)
    try:
        data = describe(Path(args.keyspace))
    except (OSError, ValueError, tomllib.TOMLDecodeError) as exc:
        print(f"describe: {exc}", file=sys.stderr)
        return EXIT_CODES["bad_config"]
    if args.pretty:
        print(json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False))
    else:
        print(json.dumps(data, sort_keys=True, separators=(",", ":"), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())