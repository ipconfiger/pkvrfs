#!/usr/bin/env python3
"""Template validation (EN-25): deploy/vllm/*.json via TierConfig.parse and
deploy/kvcat/kvcat.toml via TOML structural checks, plus cross-file checks."""
from __future__ import annotations

import argparse
import json
import os
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
_USE_INSTALLED = os.environ.get("KVS3_USE_INSTALLED", "").strip().lower() in ("1", "true", "yes", "on")
_SOURCE_NATIVE = ROOT / "python" / "kvs3" / "_native.abi3.so"
if (not _USE_INSTALLED and _SOURCE_NATIVE.exists()) and str(ROOT / "python") not in sys.path:
    sys.path.insert(0, str(ROOT / "python"))


def _loopback(hostport: str) -> bool:
    host = hostport.split("://", 1)[-1].split("/", 1)[0]
    if host.startswith("["):
        host = host[1:].split("]", 1)[0]
    else:
        host = host.split(":", 1)[0]
    return host in ("127.0.0.1", "localhost", "::1")


def pair_conflicts(vllm_doc: dict, kvcat: dict) -> list[str]:
    issues = []
    listen = str(kvcat.get("listen", ""))
    for tier in (vllm_doc.get("kv_connector_extra_config", {}) or {}).get("secondary_tiers", []):
        if not isinstance(tier, dict) or tier.get("type") != "RustFSKVTier":
            continue
        catalog = str(tier.get("catalog_url", ""))
        if catalog and not _loopback(catalog) and _loopback(listen):
            issues.append("catalog_url is remote but kvcat listen is loopback")
    return issues


def check(root: Path, strict_pairs: bool = False) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []
    src = root / "python" / "kvs3" / "_native.abi3.so"
    if (not _USE_INSTALLED and src.exists()) and str(root / "python") not in sys.path:
        sys.path.insert(0, str(root / "python"))
    try:
        from kvs3.config import TierConfig
    except Exception as exc:  # noqa: BLE001
        errors.append(f"cannot import kvs3.config.TierConfig: {exc}")
        return errors, warnings
    kvcat_path = root / "deploy" / "kvcat" / "kvcat.toml"
    try:
        kvcat = tomllib.loads(kvcat_path.read_text(encoding="utf-8"))
    except (OSError, tomllib.TOMLDecodeError) as exc:
        errors.append(f"kvcat.toml: {exc}")
        kvcat = {}
    for key in ("listen", "auth_token_file", "admin_token_file", "s3_bucket",
                "kvcat_meta_bucket", "insecure"):
        if key not in kvcat:
            errors.append(f"kvcat.toml: missing {key}")
    if kvcat.get("insecure") is not False:
        errors.append("kvcat.toml: insecure must be false in production template")
    if kvcat.get("auth_token_file") == kvcat.get("admin_token_file"):
        errors.append("kvcat.toml: data/admin token files must differ")
    for path in sorted((root / "deploy" / "vllm").glob("*.json")):
        try:
            doc = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            errors.append(f"{path.name}: {exc}")
            continue
        if not isinstance(doc, dict) or "kv_connector_extra_config" not in doc:
            continue
        tiers = doc["kv_connector_extra_config"].get("secondary_tiers", [])
        for tier in tiers:
            if not isinstance(tier, dict) or tier.get("type") != "RustFSKVTier":
                continue
            normalized = json.loads(json.dumps(tier))
            namespace = normalized.get("namespace")
            if isinstance(namespace, dict) and namespace.get("model_fp") == "REPLACE_WITH_KVS3_FINGERPRINT":
                namespace["model_fp"] = "9f8e7d6c5b4a3210"
            try:
                TierConfig.parse(normalized, require_credentials_file=False,
                                 check_credentials_file=False)
            except Exception as exc:  # noqa: BLE001
                errors.append(f"{path.name}: TierConfig.parse failed: {exc}")
            meta_bucket = normalized.get("catalog_meta_bucket")
            if kvcat.get("kvcat_meta_bucket") and meta_bucket != kvcat.get("kvcat_meta_bucket"):
                errors.append(
                    f"{path.name}: catalog_meta_bucket {meta_bucket!r} != "
                    f"kvcat kvcat_meta_bucket {kvcat.get('kvcat_meta_bucket')!r}"
                )
            issues = pair_conflicts(doc, kvcat)
            for issue in issues:
                msg = f"{path.name}: {issue}"
                (errors if strict_pairs else warnings).append(msg)
    return errors, warnings


def check_keyspace_docs(root: Path) -> list[str]:
    sys.path.insert(0, str(root / "ci"))
    import gen_iam
    reg = gen_iam.load_registry(root / "ci" / "keyspace.toml")
    doc = (root / "docs" / "protocol.md").read_text(encoding="utf-8")
    errors = []
    for fam in reg.get("family", []):
        if fam["id"] not in doc:
            errors.append(f"docs/protocol.md missing key family {fam['id']}")
    for port, value in (reg.get("ports") or {}).items():
        if str(value) not in doc:
            errors.append(f"docs/protocol.md missing port {port}={value}")
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser(prog="check_templates")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--strict-pairs", action="store_true")
    args = p.parse_args(argv)
    root = Path(args.root).resolve()
    errors, warnings = check(root, args.strict_pairs)
    errors.extend(check_keyspace_docs(root))
    for w in warnings:
        print(f"warning: {w}", file=sys.stderr)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
