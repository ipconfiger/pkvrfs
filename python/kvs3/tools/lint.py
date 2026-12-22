"""kvs3-lint: validate kv-transfer-config and fleet consistency."""
from __future__ import annotations

import argparse
import json
import sys
from typing import Any, Optional

from ..config import ConfigError, TierConfig

_CRED_KEYS = {"access_key_id", "secret_access_key", "session_token", "aws_access_key_id", "aws_secret_access_key"}


def _find_credential_keys(obj: Any, path: str = "") -> list[str]:
    out: list[str] = []
    if isinstance(obj, dict):
        for k, v in obj.items():
            p = f"{path}.{k}" if path else str(k)
            if k in _CRED_KEYS:
                out.append(p)
            out.extend(_find_credential_keys(v, p))
    elif isinstance(obj, list):
        for i, v in enumerate(obj):
            out.extend(_find_credential_keys(v, f"{path}[{i}]"))
    return out


def lint_config(config: dict, *, require_credentials_file: bool = True,
                check_credentials_file: bool = True) -> list[str]:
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
    for i, tier in enumerate(tiers):
        if not isinstance(tier, dict):
            errors.append(f"secondary_tiers[{i}]: expected object")
            continue
        if tier.get("type") != "RustFSKVTier":
            continue
        kvs3_found += 1
        try:
            TierConfig.parse(tier, require_credentials_file=require_credentials_file,
                             check_credentials_file=check_credentials_file)
        except ConfigError as exc:
            errors.append(f"secondary_tiers[{i}]: {exc}")
        ns_cfg = tier.get("namespace")
        if isinstance(ns_cfg, dict):
            if ns_cfg.get("weights_epoch", "static") != "static":
                if ns_cfg.get("weights_epoch") != "fenced":
                    errors.append(f"secondary_tiers[{i}].namespace.weights_epoch: unsupported value")
        else:
            errors.append(f"secondary_tiers[{i}].namespace: expected object")
    if kvs3_found == 0:
        errors.append("secondary_tiers: no RustFSKVTier configured")
    return errors


def check_fleet(configs: list[dict]) -> list[str]:
    errors: list[str] = []
    seen: Optional[tuple] = None
    for i, cfg in enumerate(configs):
        extra = cfg.get("kv_connector_extra_config", {}) if isinstance(cfg, dict) else {}
        tiers = extra.get("secondary_tiers", []) if isinstance(extra, dict) else []
        for tier in tiers:
            if not isinstance(tier, dict) or tier.get("type") != "RustFSKVTier":
                continue
            sig = (
                tuple(tier.get("endpoints", [])),
                tier.get("bucket"),
                tier.get("namespace", {}).get("model_fp") if isinstance(tier.get("namespace"), dict) else None,
            )
            if seen is None:
                seen = sig
            elif sig != seen:
                errors.append(f"instance[{i}]: endpoints/bucket/namespace.model_fp differ from shared cold tier: {sig!r} != {seen!r}")
    return errors


def main(argv: Optional[list[str]] = None) -> int:
    parser = argparse.ArgumentParser(prog="kvs3-lint")
    parser.add_argument("--config", required=True)
    parser.add_argument("--fleet", nargs="*", default=[])
    args = parser.parse_args(argv)
    try:
        with open(args.config, "r", encoding="utf-8") as fh:
            cfg = json.load(fh)
    except (OSError, json.JSONDecodeError) as exc:
        print(f"config: {exc}", file=sys.stderr)
        return 2
    errors = lint_config(cfg)
    if args.fleet:
        configs = [cfg]
        for p in args.fleet:
            try:
                with open(p, "r", encoding="utf-8") as fh:
                    configs.append(json.load(fh))
            except (OSError, json.JSONDecodeError) as exc:
                errors.append(f"{p}: {exc}")
        errors.extend(check_fleet(configs))
    for e in errors:
        print(e, file=sys.stderr)
    return 0 if not errors else 1


if __name__ == "__main__":
    raise SystemExit(main())
