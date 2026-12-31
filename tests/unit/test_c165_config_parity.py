"""C165 differential config validation: Python TierConfig vs installed _native."""
from __future__ import annotations

import copy
import json
import random

from conftest import tier_cfg_dict
from kvs3 import _native
from kvs3.config import ConfigError, TierConfig


def _set(cfg: dict, path: str, value) -> dict:
    out = copy.deepcopy(cfg)
    parts = path.split(".")
    node = out
    for part in parts[:-1]:
        if not isinstance(node.get(part), dict):
            node[part] = {}
        node = node[part]
    node[parts[-1]] = value
    return out


def _del(cfg: dict, path: str) -> dict:
    out = copy.deepcopy(cfg)
    parts = path.split(".")
    node = out
    for part in parts[:-1]:
        node = node[part]
    node.pop(parts[-1], None)
    return out


def _py_ok(cfg: dict) -> bool:
    try:
        TierConfig.parse(
            copy.deepcopy(cfg),
            require_credentials_file=False,
            check_credentials_file=False,
        )
        return True
    except (ConfigError, ValueError):
        return False


def _rust_ok(cfg: dict) -> bool:
    try:
        _native.validate_config(json.dumps(cfg))
        return True
    except Exception:  # noqa: BLE001
        return False


def _cases(creds_file):
    base = tier_cfg_dict(creds_file)
    valid_mutations = [
        ("bucket", "kv-tier1"), ("bucket", "kv-a1"),
        ("region", "us-east-1"), ("region", "eu-west-1"),
        ("endpoints", ["http://127.0.0.1:9100"]),
        ("endpoints", ["http://s3.local:9000", "http://s3b.local:9000"]),
        ("startup_probe", "warn"), ("startup_probe", "fail"),
        ("catalog_url", "http://127.0.0.1:7070"),
        ("catalog_url", "http://kvcat.local:7070"),
        ("io.threads", 1), ("io.threads", 32), ("io.threads", 64),
        ("io.connections", 1), ("io.connections", 128),
        ("io.max_inflight_reads", 1), ("io.max_inflight_reads", 64),
        ("io.max_inflight_puts", 1), ("io.max_inflight_puts", 4),
        ("io.get_timeout_ms", 100), ("io.get_timeout_ms", 60000),
        ("io.put_timeout_ms", 100), ("io.put_timeout_ms", 60000),
        ("io.link_bytes_per_s", 1), ("io.link_bytes_per_s", 11500000000),
        ("io.fleet_size", 1), ("io.fleet_size", 4),
        ("io.segment_max_chunks", 0), ("io.segment_max_chunks", 1),
        ("io.segment_max_bytes", 0), ("io.segment_max_bytes", 1048576),
        ("io.segment_gap_max_rows", 0), ("io.segment_gap_max_rows", 8),
        ("read_policy.mode", "ttft"), ("read_policy.mode", "throughput"),
        ("read_policy.gamma", 0.8), ("read_policy.gamma", 0.9),
        ("read_policy.min_load_tokens", 0), ("read_policy.min_load_tokens", 8),
        ("read_policy.min_load_tokens", 8192),
        ("read_policy.deadline_beta", 0.5), ("read_policy.deadline_beta", 2.0),
        ("read_policy.deadline_floor_ms", 100),
        ("read_policy.deadline_cap_ms", 50000),
        ("read_policy.ttft_budget_s", 0.5), ("read_policy.ttft_budget_s", 100.0),
        ("read_policy.t_fixed_s", 0.0), ("read_policy.t_fixed_s", 0.5),
        ("read_policy.h2d_bytes_per_s_per_gpu", 1),
        ("read_policy.prefill_cost.a_s_per_tok", 0.0),
        ("read_policy.prefill_cost.b_s_per_tok2", 1e-5),
        ("write_policy.admission", "second_hit"),
        ("write_policy.admission", "always"),
        ("write_policy.min_store_prompt_tokens", 0),
        ("write_policy.frontier_window_tokens", 64),
        ("write_policy.static_rate_bytes_s", 1),
        ("write_policy.max_pending_bytes", 0),
        ("write_policy.durability", "durable"),
        ("write_policy.durability", "temp"),
        ("write_policy.durability_by_class",
         {"auto": "temp", "session": "durable", "shared": "durable"}),
        ("write_policy.claim_mode", "sync"),
        ("write_policy.claim_mode", "advisory"),
        ("write_policy.enforce_write_budget", False),
        ("features.log_level", "debug"), ("features.log_level", "info"),
        ("features.log_level", "warn"), ("features.log_level", "error"),
        ("features.log_level", "bogus"),
        ("features.fp_verify", "on"), ("features.fp_verify", "strict"),
        ("features.fp_verify", "off"),
        ("features.tentative_wait_ms", 0), ("features.tentative_wait_ms", 2000),
        ("features.catalog_urls", ["http://a:7070"]),
        ("features.catalog_urls", ["http://a:7070", "http://b:7070"]),
        ("features.segment_v1_unsafe", False),
        ("namespace.model_fp", "0011223344556677"),
        ("type", "RustFSKVTier"),
        ("module_path", "kvs3.vllm_tier"),
        ("locality", "REMOTE"), ("access_mode", "readwrite"),
    ]
    rnd = random.Random(165)
    cases: list[tuple[str, str, dict, bool]] = []
    for i in range(150):
        picks = rnd.sample(valid_mutations, 2)
        cfg = copy.deepcopy(base)
        for path, value in picks:
            cfg = _set(cfg, path, value)
        cases.append((f"valid-{i}", "valid", cfg, True))

    invalids: list[tuple[str, str, dict]] = []
    for i in range(20):
        invalids.append((f"unknown-top-{i}", "unknown_key",
                         _set(base, f"bogus_{i}", i)))
    for i, path in enumerate(("io.bogus", "read_policy.bogus", "write_policy.bogus",
                              "breaker.bogus", "namespace.bogus", "backpressure.bogus")):
        for j in range(3):
            invalids.append((f"unknown-nested-{i}-{j}", "unknown_key",
                             _set(base, f"{path}_{j}", j)))
    for i, val in enumerate(([], [""], None, "http://x:1")):
        invalids.append((f"bad-endpoints-{i}", "empty_or_bad_endpoints",
                         _set(base, "endpoints", val)))
    for i in range(4):
        invalids.append((f"missing-endpoints-{i}", "empty_or_bad_endpoints",
                         _del(base, "endpoints")))
    for i, val in enumerate((1, 2, 5, 10, 100, 2000)):
        invalids.append((f"prefetch-window-{i}", "prefetch_window",
                         _set(base, "read_policy.prefetch_window", val)))
    zero_paths = ("io.threads", "io.connections", "io.max_inflight_reads",
                  "io.max_inflight_puts", "io.get_timeout_ms", "io.put_timeout_ms",
                  "io.link_bytes_per_s", "io.fleet_size",
                  "breaker.p99_s", "breaker.open_s", "read_policy.ttft_budget_s",
                  "write_policy.static_rate_bytes_s", "read_policy.deadline_cap_ms")
    for i, path in enumerate(zero_paths):
        invalids.append((f"zero-{i}", "zero_or_default",
                         _set(base, path, 0)))
    invalids.extend([
        ("bad-bucket", "pattern", _set(base, "bucket", "BAD")),
        ("bad-endpoint-https", "pattern", _set(base, "endpoints", ["https://x:1"])),
        ("bad-catalog-https", "tls", _set(base, "catalog_url", "https://x:7070")),
        ("bad-catalog-ftps", "pattern", _set(base, "catalog_url", "ftp://x:7070")),
        ("placeholder-fp", "pattern", _set(base, "namespace.model_fp", "0123456789abcdef")),
        ("short-fp", "pattern", _set(base, "namespace.model_fp", "abc")),
        ("bad-type", "pattern", _set(base, "type", "Other")),
        ("bad-mode", "pattern", _set(base, "read_policy.mode", "bogus")),
        ("bad-gamma", "pattern", _set(base, "read_policy.gamma", 0.1)),
        ("bad-durability", "pattern", _set(base, "write_policy.durability", "bogus")),
        ("missing-backpressure", "pattern", _del(base, "backpressure")),
        ("bad-ns-hash", "pattern", _set(base, "namespace.hash_algo", "md5")),
    ])
    for name, cat, cfg in invalids:
        cases.append((name, cat, cfg, False))
    # Duplicate valid zeros normalization is asserted explicitly below.
    segzero = _set(base, "io.segment_max_bytes", 0)
    cases.append(("segment-max-bytes-zero", "valid", segzero, True))
    assert len(cases) >= 200
    return cases


def test_c165_differential_validation_matrix(creds_file):
    cases = _cases(creds_file)
    assert len(cases) >= 200
    mismatches = []
    for name, category, cfg, expected_ok in cases:
        py_ok = _py_ok(cfg)
        rs_ok = _rust_ok(cfg)
        assert py_ok is expected_ok, (name, category, py_ok, expected_ok)
        # Python must never be laxer than the engine's validator.
        if py_ok and not rs_ok:
            mismatches.append((name, category, "python_accept_rust_reject"))
        elif rs_ok and not py_ok:
            mismatches.append((name, category, "rust_accept_python_reject"))
    # Mismatches are only the documented Rust-lax validation gap (C165 Rust
    # side); Python must not accept anything the engine rejects.
    unexpected = [m for m in mismatches
                  if m[2] != "rust_accept_python_reject"
                  or m[1] not in {
                      "unknown_key", "empty_or_bad_endpoints", "prefetch_window",
                      "zero_or_default", "pattern", "tls",
                  }]
    assert not unexpected, unexpected


def test_c165_segment_max_bytes_zero_normalization(creds_file):
    cfg = _set(tier_cfg_dict(creds_file), "io.segment_max_bytes", 0)
    parsed = TierConfig.parse(cfg, require_credentials_file=False,
                              check_credentials_file=False)
    assert parsed.io.segment_max_bytes == 268435456
    assert json.loads(parsed.to_json())["io"]["segment_max_bytes"] == 268435456
    assert _rust_ok(cfg) is True
