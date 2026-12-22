"""kvs3-fingerprint: deterministic 16-hex model fingerprint."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from typing import Any, Optional


def _sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def compute_fingerprint(model_dir: str, revision: str, quant: str,
                        hf_overrides: Any, attn_backend: str,
                        full_hash: bool = False) -> str:
    index_path = os.path.join(model_dir, "model.safetensors.index.json")
    shards: list[dict] = []
    index_sha: Optional[str] = None
    if os.path.isfile(index_path):
        index_sha = _sha256_file(index_path)
        with open(index_path, "r", encoding="utf-8") as fh:
            idx = json.load(fh)
        names = sorted(set(idx.get("weight_map", {}).values()))
        for name in names:
            p = os.path.join(model_dir, name)
            size = os.path.getsize(p) if os.path.exists(p) else 0
            entry = {"name": name, "size": size}
            if full_hash and os.path.exists(p):
                entry["sha256"] = _sha256_file(p)
            shards.append(entry)
    else:
        # Fallback: list local safetensors shards.
        try:
            files = sorted(f for f in os.listdir(model_dir) if f.endswith(".safetensors"))
        except OSError:
            files = []
        for name in files:
            p = os.path.join(model_dir, name)
            entry = {"name": name, "size": os.path.getsize(p)}
            if full_hash:
                entry["sha256"] = _sha256_file(p)
            shards.append(entry)
    config: dict = {}
    config_path = os.path.join(model_dir, "config.json")
    if os.path.isfile(config_path):
        with open(config_path, "r", encoding="utf-8") as fh:
            try:
                config = json.load(fh)
            except json.JSONDecodeError:
                config = {}
    if isinstance(hf_overrides, str):
        try:
            overrides: Any = json.loads(hf_overrides)
        except json.JSONDecodeError:
            overrides = hf_overrides
    else:
        overrides = hf_overrides
    payload = {
        "revision": revision,
        "weight_manifest": {"index_sha256": index_sha, "shards": shards},
        "quant": quant,
        "hf_overrides": overrides,
        "rope": {
            "rope_theta": config.get("rope_theta"),
            "rope_scaling": config.get("rope_scaling"),
        },
        "kv_scale_source": config.get("kv_cache_dtype"),
        "attn_backend": attn_backend,
    }
    canonical = json.dumps(payload, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()[:16]


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-fingerprint")
    parser.add_argument("--model", required=True)
    parser.add_argument("--revision", required=True)
    parser.add_argument("--quant", required=True)
    parser.add_argument("--hf-overrides", default="{}")
    parser.add_argument("--attn-backend", default="FLASH_ATTN")
    parser.add_argument("--full-hash", action="store_true")
    args = parser.parse_args(argv)
    print(compute_fingerprint(args.model, args.revision, args.quant, args.hf_overrides, args.attn_backend, args.full_hash))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
