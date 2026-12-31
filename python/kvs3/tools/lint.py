"""kvs3-lint: validate kv-transfer-config and fleet consistency."""
from __future__ import annotations

import argparse
import json
import os
import sys
from typing import Any, Optional

from ..config import ConfigError, TierConfig

_CRED_KEYS = {
    "access_key", "access_key_id", "access_key_secret",
    "secret_key", "secret_access_key", "secret_key_id",
    "session_token",
    "aws_access_key", "aws_access_key_id",
    "aws_secret_key", "aws_secret_access_key", "aws_session_token",
}
_CRED_SUFFIXES = ("_access_key", "_access_key_id", "_secret_key", "_session_token")


def _is_credential_key(key: Any) -> bool:
    k = str(key).strip().lower().replace("-", "_")
    if k in _CRED_KEYS or k.endswith(_CRED_SUFFIXES):
        return True
    # Documented promise: reject plaintext aws_* credential names as well.
    return k.startswith("aws_") and any(
        tok in k for tok in ("key", "secret", "token", "credential"))


def _find_credential_keys(obj: Any, path: str = "") -> list[str]:
    out: list[str] = []
    if isinstance(obj, dict):
        for k, v in obj.items():
            p = f"{path}.{k}" if path else str(k)
            if _is_credential_key(k):
                out.append(p)
            out.extend(_find_credential_keys(v, p))
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            out.extend(_find_credential_keys(v, f"{path}[{i}]"))
    return out


def _tier_meta_identity(tier: dict) -> tuple:
    ns_cfg = tier.get("namespace") if isinstance(tier.get("namespace"), dict) else {}
    return (
        tier.get("catalog_meta_bucket", "kvcat-meta"),
        tier.get("catalog_url"),
        tier.get("bucket"),
        ns_cfg.get("model_fp"),
    )


def _check_shared_catalog(models: list[tuple[str, dict]]) -> list[str]:
    errors: list[str] = []
    seen: dict[tuple, tuple[str, tuple]] = {}
    for label, tier in models:
        meta, url, bucket, model = _tier_meta_identity(tier)
        key = (meta, url)
        ident = (bucket, model)
        prev = seen.get(key)
        if prev is not None and prev[0] != label and prev[1] != ident:
            errors.append(
                f"{label}: multiple models share catalog_meta_bucket {meta!r} and catalog_url "
                f"{url!r} without per-model distinction (R2-31)"
            )
        seen[key] = (label, ident)
    return errors


def lint_config(config: dict, *, require_credentials_file: bool = True,
                check_credentials_file: bool = True, allow_fenced: bool = False,
                strict_features: bool = False,
                warnings: Optional[list[str]] = None) -> list[str]:
    errors: list[str] = []
    if not isinstance(config, dict):
        return ["config: expected object"]
    if config.get("kv_load_failure_policy") != "recompute":
        errors.append('kv_load_failure_policy: must be "recompute"')
    for p in _find_credential_keys(config):
        errors.append(f"{p}: credentials must not appear in config JSON")
    extra = config.get("kv_connector_extra_config", {})
    if not isinstance(extra, dict):
        errors.append("kv_connector_extra_config: expected object")
        return errors
    tiers = extra.get("secondary_tiers")
    if not isinstance(tiers, list) or not tiers:
        errors.append("kv_connector_extra_config.secondary_tiers: expected non-empty list")
        return errors
    kvs3_found = 0
    model_tiers: list[tuple[str, dict]] = []
    for i, tier in enumerate(tiers):
        if not isinstance(tier, dict):
            errors.append(f"secondary_tiers[{i}]: expected object")
            continue
        if tier.get("type") != "RustFSKVTier":
            continue
        kvs3_found += 1
        model_tiers.append((f"secondary_tiers[{i}]", tier))
        try:
            parsed = TierConfig.parse(tier, require_credentials_file=require_credentials_file,
                                      check_credentials_file=check_credentials_file)
        except ConfigError as exc:
            errors.append(f"secondary_tiers[{i}]: {exc}")
            parsed = None
        else:
            for note in parsed.notes:
                msg = (f"secondary_tiers[{i}]: config note [{note.kind}] "
                       f"{note.path}: {note.detail}")
                if strict_features and note.kind == "unknown":
                    errors.append(msg)
                elif warnings is not None:
                    warnings.append(msg)
        ns_cfg = tier.get("namespace")
        if isinstance(ns_cfg, dict):
            epoch = ns_cfg.get("weights_epoch", "static")
            if epoch not in ("static", "fenced"):
                errors.append(f"secondary_tiers[{i}].namespace.weights_epoch: unsupported value")
            elif epoch == "fenced" and not allow_fenced:
                errors.append(
                    f"secondary_tiers[{i}].namespace.weights_epoch: fenced requires --allow-fenced "
                    "(known-safe deployment or tests only)"
                )
            tenant = ns_cfg.get("tenant_partition")
            if tenant is not None and parsed is not None:
                if not parsed.mac_key_file and not os.environ.get("KVS3_MAC_KEY"):
                    errors.append(
                        f"secondary_tiers[{i}].namespace.tenant_partition: multi-tenant deployment "
                        "should enable data MAC (mac_key_file or KVS3_MAC_KEY)"
                    )
        else:
            errors.append(f"secondary_tiers[{i}].namespace: expected object")
    errors.extend(_check_shared_catalog(model_tiers))
    if kvs3_found == 0:
        errors.append("secondary_tiers: no RustFSKVTier configured")
    return errors


def check_fleet(configs: list[dict]) -> list[str]:
    errors: list[str] = []
    seen: Optional[tuple] = None
    model_tiers: list[tuple[str, dict]] = []
    for i, cfg in enumerate(configs):
        extra = cfg.get("kv_connector_extra_config", {}) if isinstance(cfg, dict) else {}
        tiers = extra.get("secondary_tiers", []) if isinstance(extra, dict) else []
        for tier in tiers:
            if not isinstance(tier, dict) or tier.get("type") != "RustFSKVTier":
                continue
            model_tiers.append((f"instance[{i}]", tier))
            sig = (
                tuple(tier.get("endpoints", [])),
                tier.get("bucket"),
                tier.get("namespace", {}).get("model_fp") if isinstance(tier.get("namespace"), dict) else None,
            )
            if seen is None:
                seen = sig
            elif sig != seen:
                errors.append(f"instance[{i}]: endpoints/bucket/namespace.model_fp differ from shared cold tier: {sig!r} != {seen!r}")
    errors.extend(_check_shared_catalog(model_tiers))
    return errors


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-lint")
    parser.add_argument("--config", required=True)
    parser.add_argument("--fleet", nargs="*", default=[])
    parser.add_argument("--allow-fenced", action="store_true")
    parser.add_argument("--strict-features", action="store_true")
    args = parser.parse_args(argv)
    try:
        with open(args.config, "r", encoding="utf-8") as fh:
            cfg = json.load(fh)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"config: {exc}", file=sys.stderr)
        return 2
    warnings: list[str] = []
    errors = lint_config(cfg, allow_fenced=args.allow_fenced,
                         strict_features=args.strict_features, warnings=warnings)
    if args.fleet:
        configs = [cfg]
        for p in args.fleet:
            try:
                with open(p, "r", encoding="utf-8") as fh:
                    configs.append(json.load(fh))
            except (OSError, json.JSONDecodeError) as exc:
                errors.append(f"{p}: {exc}")
        errors.extend(check_fleet(configs))
    for w in warnings:
        print(f"warning: {w}", file=sys.stderr)
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
