"""TierConfig schema parsing and construction-time validation (zero network I/O)."""
from __future__ import annotations

import json
import math
import os
import re
import stat
from dataclasses import dataclass, field
from typing import Any, Optional

from .errors import ConfigError
from .features import Features, Note, evaluate_dependencies, parse_features

_BUCKET_RE = re.compile(r"^[a-z0-9][a-z0-9-]{1,61}[a-z0-9]$")
_ENDPOINT_RE = re.compile(r"^http://[^/\s]+$")
_CATALOG_RE = re.compile(r"^http://[^/\s]+:\d+$")
_HEX16_RE = re.compile(r"^[0-9a-fA-F]{16}$")
PLACEHOLDER_FPS = {"0123456789abcdef"}

_TOP_KEYS = {
    "type", "module_path", "locality", "access_mode", "enable_kv_events",
    "backpressure", "endpoints", "bucket", "region", "credentials_file",
    "catalog_url", "startup_probe", "namespace", "io", "breaker",
    "read_policy", "write_policy", "catalog_token_file", "catalog_meta_bucket",
    "instance_id", "trust_client_hints", "gateway_hmac_key_file",
    "allow_hybrid", "mac_key_file", "rdma", "features",
}
_BP_REQUIRED_KEYS = {"backpressure_cls", "policy_cls", "high_water_s", "low_water_s"}
_BP_KEYS = _BP_REQUIRED_KEYS | {"failure_threshold"}
_NS_KEYS = {"model_fp", "hash_algo", "weights_epoch", "weights_version_file", "tenant_partition"}
_IO_KEYS = {
    "threads", "cpu_list", "connections", "max_inflight_reads", "max_inflight_puts",
    "get_timeout_ms", "put_timeout_ms", "link_bytes_per_s", "fleet_size",
    "segment_max_chunks", "segment_max_bytes", "segment_gap_max_rows",
}
_BREAKER_KEYS = {"error_rate", "p99_s", "open_s"}
_READ_KEYS = {
    "mode", "gamma", "min_load_tokens", "deadline_beta", "deadline_floor_ms",
    "deadline_cap_ms", "ttft_budget_s", "t_fixed_s", "h2d_bytes_per_s_per_gpu",
    "prefill_cost", "prefetch_window",
}
_PREFILL_KEYS = {"a_s_per_tok", "b_s_per_tok2"}
_WRITE_KEYS = {
    "admission", "min_store_prompt_tokens", "frontier_window_tokens",
    "session_decode_blocks", "prefix_closed", "static_rate_bytes_s",
    "max_pending_bytes", "allow_unclaimed_writes",
    "enforce_write_budget", "claim_mode",
    "durability", "durability_by_class", "temp_bucket", "write_burst_bytes",
}
_DURABILITY_CLASSES = ("auto", "session", "shared")
_DURABILITY_VALUES = ("durable", "temp")
_DEFAULT_DURABILITY_BY_CLASS = {"auto": "temp", "session": "temp", "shared": "durable"}
_RDMA_KEYS = {
    "enabled", "put_enabled", "mode", "agent_name", "transfer_timeout_ms",
    "release_margin_ms", "require", "adaptive_fallback", "decline_threshold",
    "fallback_cooldown_ms",
}


def _fail(key: str, msg: str, value: Any = None) -> None:
    if value is None:
        raise ConfigError(f"{key}: {msg}")
    raise ConfigError(f"{key}: {msg} (got {value!r})")


def _check_unknown(obj: Any, allowed: set[str], prefix: str) -> dict:
    if not isinstance(obj, dict):
        _fail(prefix, "expected object", obj)
    for k in obj:
        if k not in allowed:
            _fail(f"{prefix}.{k}" if prefix else str(k), "unknown key", obj[k])
    return obj


def _get_int(obj: dict, key: str, default: int, lo: int, hi: Optional[int], prefix: str) -> int:
    val = obj.get(key, default)
    full = f"{prefix}.{key}" if prefix else key
    if isinstance(val, bool) or not isinstance(val, int):
        _fail(full, "expected int", val)
    if val < lo or (hi is not None and val > hi):
        rng = f"[{lo}, {hi}]" if hi is not None else f">= {lo}"
        _fail(full, f"out of range {rng}", val)
    return val


def _get_float(obj: dict, key: str, default: float, lo: float, hi: Optional[float], prefix: str) -> float:
    val = obj.get(key, default)
    full = f"{prefix}.{key}" if prefix else key
    if isinstance(val, bool) or not isinstance(val, (int, float)):
        _fail(full, "expected number", val)
    val = float(val)
    if not math.isfinite(val):
        _fail(full, "must be finite", val)
    if val < lo or (hi is not None and val > hi):
        rng = f"[{lo}, {hi}]" if hi is not None else f">= {lo}"
        _fail(full, f"out of range {rng}", val)
    return val


def _get_bool(obj: dict, key: str, default: bool, prefix: str) -> bool:
    val = obj.get(key, default)
    if not isinstance(val, bool):
        _fail(f"{prefix}.{key}" if prefix else key, "expected bool", val)
    return val


def _get_str(obj: dict, key: str, default: Optional[str], prefix: str) -> Optional[str]:
    val = obj.get(key, default)
    if val is not None and not isinstance(val, str):
        _fail(f"{prefix}.{key}" if prefix else key, "expected string", val)
    return val


def _backpressure_dict(bp: BackpressureConfig) -> dict:
    out = {
        "backpressure_cls": bp.backpressure_cls,
        "policy_cls": bp.policy_cls,
        "high_water_s": bp.high_water_s,
        "low_water_s": bp.low_water_s,
    }
    if bp.failure_threshold is not None:
        out["failure_threshold"] = bp.failure_threshold
    return out


def parse_cpu_list(spec: str) -> list[int]:
    """Parse a Linux cpu list such as '32-41' or '0-3,8,10-11'."""
    if not isinstance(spec, str) or not spec.strip():
        raise ConfigError(f"io.cpu_list: invalid cpu list (got {spec!r})")
    cpus: list[int] = []
    seen: set[int] = set()
    for part in spec.split(","):
        part = part.strip()
        if not part:
            raise ConfigError(f"io.cpu_list: invalid cpu list (got {spec!r})")
        if "-" in part:
            bits = part.split("-")
            if len(bits) != 2 or not bits[0].isdigit() or not bits[1].isdigit():
                raise ConfigError(f"io.cpu_list: invalid range {part!r} (got {spec!r})")
            a, b = int(bits[0]), int(bits[1])
            if a > b:
                raise ConfigError(f"io.cpu_list: descending range {part!r} (got {spec!r})")
            values = range(a, b + 1)
        elif part.isdigit():
            values = [int(part)]
        else:
            raise ConfigError(f"io.cpu_list: invalid entry {part!r} (got {spec!r})")
        for c in values:
            if c not in seen:
                seen.add(c)
                cpus.append(c)
    return cpus


@dataclass
class BackpressureConfig:
    backpressure_cls: str
    policy_cls: str
    high_water_s: float
    low_water_s: float
    failure_threshold: Optional[int] = None


@dataclass
class NamespaceConfig:
    model_fp: str
    hash_algo: str
    weights_epoch: str = "static"
    tenant_partition: Optional[str] = None
    weights_version_file: Optional[str] = None


@dataclass
class IoConfig:
    threads: int = 10
    cpu_list: Optional[str] = None
    connections: int = 48
    max_inflight_reads: int = 32
    max_inflight_puts: int = 3
    get_timeout_ms: int = 5000
    put_timeout_ms: int = 20000
    link_bytes_per_s: int = 11500000000
    fleet_size: int = 1
    segment_max_chunks: int = 0
    segment_max_bytes: int = 268435456
    segment_gap_max_rows: int = 4


@dataclass
class BreakerConfig:
    error_rate: float = 0.05
    p99_s: float = 2.0
    open_s: float = 30.0


@dataclass
class PrefillCost:
    a_s_per_tok: float
    b_s_per_tok2: float


@dataclass
class ReadPolicyConfig:
    mode: str = "ttft"
    gamma: float = 0.85
    min_load_tokens: int = 2048
    deadline_beta: float = 1.0
    deadline_floor_ms: int = 300
    deadline_cap_ms: int = 20000
    ttft_budget_s: float = 10.0
    t_fixed_s: float = 0.05
    h2d_bytes_per_s_per_gpu: int = 25000000000
    prefill_cost: PrefillCost = field(default_factory=lambda: PrefillCost(0.0, 0.0))
    prefetch_window: int = 0


@dataclass
class WritePolicyConfig:
    admission: str = "second_hit"
    min_store_prompt_tokens: int = 2048
    frontier_window_tokens: int = 32768
    session_decode_blocks: bool = False
    prefix_closed: bool = True
    static_rate_bytes_s: int = 125000000
    max_pending_bytes: int = 8589934592
    allow_unclaimed_writes: bool = False
    enforce_write_budget: bool = True
    claim_mode: str = "sync"
    durability: str = "durable"
    durability_by_class: dict[str, str] = field(
        default_factory=lambda: dict(_DEFAULT_DURABILITY_BY_CLASS)
    )
    temp_bucket: Optional[str] = None
    write_burst_bytes: int = 0


@dataclass
class RdmaConfig:
    enabled: bool = False
    put_enabled: bool = True
    mode: str = "http"
    agent_name: Optional[str] = None
    transfer_timeout_ms: int = 60000
    release_margin_ms: int = 5000
    require: bool = False
    adaptive_fallback: bool = True
    decline_threshold: int = 5
    fallback_cooldown_ms: int = 30000


def _parse_transport_mode(
    value: Any, *, source: str, allow_switch_aliases: bool = False
) -> str:
    if not isinstance(value, str):
        _fail(source, "must be a string", value)
    v = value.strip().lower()
    if v == "http" or (allow_switch_aliases and v == "off"):
        return "http"
    if v == "get":
        return "get"
    if v in ("rdma", "all") or (allow_switch_aliases and v == "on"):
        return "rdma"
    _fail(source, "must be http, get or rdma", value)


def _printable_ascii(name: str) -> bool:
    return all(0x20 <= ord(ch) <= 0x7E for ch in name)


@dataclass
class TierConfig:
    type: str
    module_path: str
    locality: str
    access_mode: str
    enable_kv_events: bool
    backpressure: BackpressureConfig
    endpoints: list[str]
    bucket: str
    region: str
    credentials_file: Optional[str]
    catalog_url: str
    startup_probe: str
    catalog_token_file: Optional[str]
    catalog_meta_bucket: str
    namespace: NamespaceConfig
    io: IoConfig
    breaker: BreakerConfig
    read_policy: ReadPolicyConfig
    write_policy: WritePolicyConfig
    mac_key_file: Optional[str] = None
    trust_client_hints: str = "signed"
    gateway_hmac_key_file: Optional[str] = None
    allow_hybrid: bool = False
    rdma: RdmaConfig = field(default_factory=lambda: RdmaConfig())
    # Runtime fields injected by RustFSKVTier (not part of config validation).
    tokens_per_chunk: int = 0
    tp_size: int = 1
    instance_id: str = ""
    row_bytes: int = 0
    mla_single_copy: bool = False
    sliding_groups: tuple[int, ...] = ()
    features: Features = field(default_factory=lambda: parse_features(None, []))
    notes: list[Note] = field(default_factory=list)

    @property
    def deadline_cap_s(self) -> float:
        return self.read_policy.deadline_cap_ms / 1000.0

    def to_json(self) -> str:
        data = {
            "type": self.type,
            "module_path": self.module_path,
            "locality": self.locality,
            "access_mode": self.access_mode,
            "enable_kv_events": self.enable_kv_events,
            "backpressure": _backpressure_dict(self.backpressure),
            "endpoints": list(self.endpoints),
            "bucket": self.bucket,
            "region": self.region,
            "credentials_file": self.credentials_file,
            "catalog_url": self.catalog_url,
            "startup_probe": self.startup_probe,
            "catalog_token_file": self.catalog_token_file,
            "catalog_meta_bucket": self.catalog_meta_bucket,
            "namespace": {
                "model_fp": self.namespace.model_fp,
                "hash_algo": self.namespace.hash_algo,
                "weights_epoch": self.namespace.weights_epoch,
                "weights_version_file": self.namespace.weights_version_file,
                "tenant_partition": self.namespace.tenant_partition,
            },
            "io": {
                "threads": self.io.threads,
                "cpu_list": self.io.cpu_list,
                "connections": self.io.connections,
                "max_inflight_reads": self.io.max_inflight_reads,
                "max_inflight_puts": self.io.max_inflight_puts,
                "get_timeout_ms": self.io.get_timeout_ms,
                "put_timeout_ms": self.io.put_timeout_ms,
                "link_bytes_per_s": self.io.link_bytes_per_s,
                "fleet_size": self.io.fleet_size,
                "segment_max_chunks": self.io.segment_max_chunks,
                "segment_max_bytes": self.io.segment_max_bytes,
                "segment_gap_max_rows": self.io.segment_gap_max_rows,
            },
            "breaker": {
                "error_rate": self.breaker.error_rate,
                "p99_s": self.breaker.p99_s,
                "open_s": self.breaker.open_s,
            },
            "read_policy": {
                "mode": self.read_policy.mode,
                "gamma": self.read_policy.gamma,
                "min_load_tokens": self.read_policy.min_load_tokens,
                "deadline_beta": self.read_policy.deadline_beta,
                "deadline_floor_ms": self.read_policy.deadline_floor_ms,
                "deadline_cap_ms": self.read_policy.deadline_cap_ms,
                "ttft_budget_s": self.read_policy.ttft_budget_s,
                "t_fixed_s": self.read_policy.t_fixed_s,
                "h2d_bytes_per_s_per_gpu": self.read_policy.h2d_bytes_per_s_per_gpu,
                "prefetch_window": self.read_policy.prefetch_window,
                "prefill_cost": {
                    "a_s_per_tok": self.read_policy.prefill_cost.a_s_per_tok,
                    "b_s_per_tok2": self.read_policy.prefill_cost.b_s_per_tok2,
                },
            },
            "write_policy": {
                "admission": self.write_policy.admission,
                "min_store_prompt_tokens": self.write_policy.min_store_prompt_tokens,
                "frontier_window_tokens": self.write_policy.frontier_window_tokens,
                "session_decode_blocks": self.write_policy.session_decode_blocks,
                "prefix_closed": self.write_policy.prefix_closed,
                "static_rate_bytes_s": self.write_policy.static_rate_bytes_s,
                "max_pending_bytes": self.write_policy.max_pending_bytes,
                "allow_unclaimed_writes": self.write_policy.allow_unclaimed_writes,
                "enforce_write_budget": self.write_policy.enforce_write_budget,
                "claim_mode": self.write_policy.claim_mode,
                "durability": self.write_policy.durability,
                "durability_by_class": dict(self.write_policy.durability_by_class),
                "temp_bucket": self.write_policy.temp_bucket,
                "write_burst_bytes": self.write_policy.write_burst_bytes,
            },
            "mac_key_file": self.mac_key_file,
            "rdma": {
                "enabled": self.rdma.enabled,
                "put_enabled": self.rdma.put_enabled,
                "mode": self.rdma.mode,
                "agent_name": self.rdma.agent_name,
                "transfer_timeout_ms": self.rdma.transfer_timeout_ms,
                "release_margin_ms": self.rdma.release_margin_ms,
                "require": self.rdma.require,
                "adaptive_fallback": self.rdma.adaptive_fallback,
                "decline_threshold": self.rdma.decline_threshold,
                "fallback_cooldown_ms": self.rdma.fallback_cooldown_ms,
            },
            "tokens_per_chunk": self.tokens_per_chunk,
            "tp_size": self.tp_size,
            "instance_id": self.instance_id,
            "row_bytes": self.row_bytes,
            "mla_single_copy": self.mla_single_copy,
            "features": self.features.engine_values(),
        }
        return json.dumps(data, sort_keys=True, allow_nan=False)

    @staticmethod
    def parse(cfg: dict, *, require_credentials_file: bool = True,
              check_credentials_file: bool = True) -> "TierConfig":
        if not isinstance(cfg, dict):
            _fail("config", "expected object", cfg)
        # 1. Unknown keys first.
        _check_unknown(cfg, _TOP_KEYS, "")
        notes: list[Note] = []
        features = parse_features(cfg.get("features"), notes)

        ctype = cfg.get("type", "RustFSKVTier")
        if ctype != "RustFSKVTier":
            _fail("type", "must be RustFSKVTier", ctype)
        module_path = cfg.get("module_path", "kvs3.vllm_tier")
        if module_path != "kvs3.vllm_tier":
            _fail("module_path", "must be kvs3.vllm_tier", module_path)
        locality = cfg.get("locality", "REMOTE")
        if locality not in ("LOCAL", "REMOTE"):
            _fail("locality", "must be LOCAL or REMOTE", locality)
        access_mode = cfg.get("access_mode", "readwrite")
        if access_mode not in ("read", "write", "readwrite"):
            _fail("access_mode", "must be read, write or readwrite", access_mode)
        enable_kv_events = _get_bool(cfg, "enable_kv_events", False, "")

        # backpressure
        if "backpressure" not in cfg:
            _fail("backpressure", "is required")
        bp_raw = _check_unknown(cfg["backpressure"], _BP_KEYS, "backpressure")
        for k in sorted(_BP_REQUIRED_KEYS):
            if k not in bp_raw:
                _fail(f"backpressure.{k}", "is required")
        bp_cls = _get_str(bp_raw, "backpressure_cls", None, "backpressure")
        if bp_cls != "EMABackpressureDetector":
            _fail("backpressure.backpressure_cls", "must be EMABackpressureDetector", bp_cls)
        pol_cls = _get_str(bp_raw, "policy_cls", None, "backpressure")
        if pol_cls != "ThrottledDropPolicy":
            _fail("backpressure.policy_cls", "must be ThrottledDropPolicy", pol_cls)
        high = _get_float(bp_raw, "high_water_s", 0.0, 0.0, None, "backpressure")
        if high <= 0:
            _fail("backpressure.high_water_s", "must be > 0", high)
        low = _get_float(bp_raw, "low_water_s", 0.0, 0.0, None, "backpressure")
        ft = None
        if "failure_threshold" in bp_raw and bp_raw["failure_threshold"] is not None:
            ft = _get_int(bp_raw, "failure_threshold", 1, 1, None, "backpressure")
        if low > high:
            _fail("backpressure.low_water_s", "must be <= high_water_s", low)
        bp = BackpressureConfig(bp_cls, pol_cls, high, low, ft)

        # endpoints
        endpoints = cfg.get("endpoints")
        if not isinstance(endpoints, list) or not endpoints:
            _fail("endpoints", "must be a non-empty list", endpoints)
        for i, ep in enumerate(endpoints):
            if not isinstance(ep, str) or not _ENDPOINT_RE.match(ep):
                _fail(f"endpoints[{i}]", "must look like http://host[:port] without path (TLS/https is not supported)", ep)
        bucket = cfg.get("bucket")
        if not isinstance(bucket, str) or not _BUCKET_RE.match(bucket):
            _fail("bucket", "invalid S3 bucket name", bucket)
        region = cfg.get("region", "us-east-1")
        if not isinstance(region, str) or not region:
            _fail("region", "must be a non-empty string", region)
        credentials_file = cfg.get("credentials_file")
        if credentials_file is not None and (not isinstance(credentials_file, str) or not credentials_file):
            _fail("credentials_file", "must be a non-empty string or null", credentials_file)
        catalog_url = cfg.get("catalog_url")
        if not isinstance(catalog_url, str) or not _CATALOG_RE.match(catalog_url):
            _fail("catalog_url", "must look like http://host:port without trailing slash (TLS/https is not supported)", catalog_url)
        startup_probe = cfg.get("startup_probe", "warn")
        if startup_probe not in ("warn", "fail"):
            _fail("startup_probe", "must be warn or fail", startup_probe)
        catalog_token_file = cfg.get("catalog_token_file")
        if catalog_token_file is not None:
            if not isinstance(catalog_token_file, str) or not catalog_token_file:
                _fail("catalog_token_file", "must be a non-empty string or null", catalog_token_file)
            if check_credentials_file:
                _validate_secret_file(catalog_token_file, "catalog_token_file")
        catalog_meta_bucket = cfg.get("catalog_meta_bucket", "kvcat-meta")
        if not isinstance(catalog_meta_bucket, str) or not _BUCKET_RE.match(catalog_meta_bucket):
            _fail("catalog_meta_bucket", "invalid S3 bucket name", catalog_meta_bucket)

        # namespace
        ns_raw = _check_unknown(cfg.get("namespace"), _NS_KEYS, "namespace")
        if "model_fp" not in ns_raw:
            _fail("namespace.model_fp", "is required")
        model_fp = ns_raw["model_fp"]
        if not isinstance(model_fp, str) or not _HEX16_RE.match(model_fp):
            _fail("namespace.model_fp", "must be 16 hex characters", model_fp)
        if model_fp.lower() in PLACEHOLDER_FPS:
            raise ConfigError(
                "namespace.model_fp: placeholder fingerprint must be replaced "
                "(compute with: kvs3-fingerprint --model <model-dir> --extras '<json>')"
            )
        hash_algo = ns_raw.get("hash_algo")
        if hash_algo != "sha256_cbor":
            _fail("namespace.hash_algo", "must be sha256_cbor", hash_algo)
        weights_epoch = ns_raw.get("weights_epoch", "static")
        if weights_epoch not in ("static", "fenced"):
            _fail("namespace.weights_epoch", "must be static or fenced", weights_epoch)
        tenant_partition = ns_raw.get("tenant_partition", None)
        if tenant_partition is not None and not isinstance(tenant_partition, str):
            _fail("namespace.tenant_partition", "must be string or null", tenant_partition)
        weights_version_file = ns_raw.get("weights_version_file", None)
        if weights_version_file is not None and (
                not isinstance(weights_version_file, str) or not weights_version_file):
            _fail("namespace.weights_version_file", "must be a non-empty string or null", weights_version_file)
        ns = NamespaceConfig(model_fp, hash_algo, weights_epoch, tenant_partition, weights_version_file)

        # io
        io_raw = _check_unknown(cfg.get("io", {}), _IO_KEYS, "io")
        io = IoConfig(
            threads=_get_int(io_raw, "threads", 10, 1, 64, "io"),
            cpu_list=_get_str(io_raw, "cpu_list", None, "io"),
            connections=_get_int(io_raw, "connections", 48, 1, 4096, "io"),
            max_inflight_reads=_get_int(io_raw, "max_inflight_reads", 32, 1, 256, "io"),
            max_inflight_puts=_get_int(io_raw, "max_inflight_puts", 3, 1, None, "io"),
            get_timeout_ms=_get_int(io_raw, "get_timeout_ms", 5000, 100, 60000, "io"),
            put_timeout_ms=_get_int(io_raw, "put_timeout_ms", 20000, 100, 120000, "io"),
            link_bytes_per_s=_get_int(io_raw, "link_bytes_per_s", 11500000000, 1, None, "io"),
            fleet_size=_get_int(io_raw, "fleet_size", 1, 1, None, "io"),
            segment_max_chunks=_get_int(io_raw, "segment_max_chunks", 0, 0, None, "io"),
            segment_max_bytes=_get_int(io_raw, "segment_max_bytes", 268435456, 0, None, "io"),
            segment_gap_max_rows=_get_int(io_raw, "segment_gap_max_rows", 4, 0, None, "io"),
        )
        puts_limit = max(1, min(io.max_inflight_puts, 28 // io.fleet_size))
        if puts_limit != io.max_inflight_puts:
            notes.append(Note(
                "clamped",
                "io.max_inflight_puts",
                f"{io.max_inflight_puts} -> {puts_limit} (fleet_size={io.fleet_size})",
            ))
            io.max_inflight_puts = puts_limit

        # breaker
        br_raw = _check_unknown(cfg.get("breaker", {}), _BREAKER_KEYS, "breaker")
        breaker = BreakerConfig(
            error_rate=_get_float(br_raw, "error_rate", 0.05, 0.0, 1.0, "breaker"),
            p99_s=_get_float(br_raw, "p99_s", 2.0, 0.0, None, "breaker"),
            open_s=_get_float(br_raw, "open_s", 30.0, 0.0, None, "breaker"),
        )
        if breaker.p99_s <= 0 or breaker.open_s <= 0:
            _fail("breaker", "p99_s and open_s must be > 0")

        # read_policy
        rp_raw = _check_unknown(cfg.get("read_policy", {}), _READ_KEYS, "read_policy")
        mode = rp_raw.get("mode", "ttft")
        if mode not in ("ttft", "throughput"):
            _fail("read_policy.mode", "must be ttft or throughput", mode)
        gamma = _get_float(rp_raw, "gamma", 0.85, 0.8, None, "read_policy")
        min_load = _get_int(rp_raw, "min_load_tokens", 2048, 0, None, "read_policy")
        beta = _get_float(rp_raw, "deadline_beta", 1.0, 0.0, None, "read_policy")
        if beta <= 0:
            _fail("read_policy.deadline_beta", "must be > 0", beta)
        gamma_cap = 0.95 * beta
        if gamma > gamma_cap:
            notes.append(Note("clamped", "read_policy.gamma", f"{gamma} -> {gamma_cap}"))
            gamma = gamma_cap
        floor_ms = _get_int(rp_raw, "deadline_floor_ms", 300, 0, None, "read_policy")
        cap_ms = _get_int(rp_raw, "deadline_cap_ms", 20000, 1, None, "read_policy")
        if cap_ms > 50000:
            _fail("read_policy.deadline_cap_ms", "must be <= 50000", cap_ms)
        if floor_ms > cap_ms:
            _fail("read_policy.deadline_floor_ms", "must be <= deadline_cap_ms", floor_ms)
        budget = _get_float(rp_raw, "ttft_budget_s", 10.0, 0.0, None, "read_policy")
        if budget <= 0:
            _fail("read_policy.ttft_budget_s", "must be > 0", budget)
        t_fixed = _get_float(rp_raw, "t_fixed_s", 0.05, 0.0, None, "read_policy")
        h2d = _get_int(rp_raw, "h2d_bytes_per_s_per_gpu", 25000000000, 1, None, "read_policy")
        prefetch_window = _get_int(rp_raw, "prefetch_window", 0, 0, None, "read_policy")
        if "prefill_cost" not in rp_raw:
            _fail("read_policy.prefill_cost", "is required")
        pc_raw = _check_unknown(rp_raw["prefill_cost"], _PREFILL_KEYS, "read_policy.prefill_cost")
        for k in _PREFILL_KEYS:
            if k not in pc_raw:
                _fail(f"read_policy.prefill_cost.{k}", "is required")
        pc = PrefillCost(
            a_s_per_tok=_get_float(pc_raw, "a_s_per_tok", 0.0, 0.0, None, "read_policy.prefill_cost"),
            b_s_per_tok2=_get_float(pc_raw, "b_s_per_tok2", 0.0, 0.0, None, "read_policy.prefill_cost"),
        )
        read_policy = ReadPolicyConfig(
            mode, gamma, min_load, beta, floor_ms, cap_ms, budget, t_fixed, h2d, pc,
            prefetch_window=prefetch_window,
        )

        # write_policy
        wp_raw = _check_unknown(cfg.get("write_policy", {}), _WRITE_KEYS, "write_policy")
        admission = wp_raw.get("admission", "second_hit")
        if admission not in ("second_hit", "always"):
            _fail("write_policy.admission", "must be second_hit or always", admission)
        claim_mode = wp_raw.get("claim_mode", "sync")
        if not isinstance(claim_mode, str) or claim_mode not in ("sync", "advisory"):
            _fail("write_policy.claim_mode", "must be sync or advisory", claim_mode)
        durability = wp_raw.get("durability", "durable")
        if not isinstance(durability, str) or durability not in ("durable", "temp"):
            _fail("write_policy.durability", "must be durable or temp", durability)
        if "durability_by_class" in wp_raw:
            raw_map = wp_raw["durability_by_class"]
            if not isinstance(raw_map, dict):
                _fail(
                    "write_policy.durability_by_class",
                    "must be an object mapping class to durability",
                    raw_map,
                )
            durability_by_class: dict[str, str] = {}
            for cls, dur in raw_map.items():
                if not isinstance(cls, str) or cls not in _DURABILITY_CLASSES:
                    _fail(
                        "write_policy.durability_by_class",
                        "keys must be auto, session or shared",
                        cls,
                    )
                if not isinstance(dur, str) or dur not in _DURABILITY_VALUES:
                    _fail(
                        f"write_policy.durability_by_class.{cls}",
                        "must be durable or temp",
                        dur,
                    )
                durability_by_class[cls] = dur
        else:
            durability_by_class = dict(_DEFAULT_DURABILITY_BY_CLASS)
        temp_bucket = wp_raw.get("temp_bucket", None)
        if temp_bucket is not None:
            if not isinstance(temp_bucket, str) or not temp_bucket.strip():
                _fail(
                    "write_policy.temp_bucket",
                    "must be a non-empty string or null",
                    temp_bucket,
                )
            temp_bucket = temp_bucket.strip()
        write_policy = WritePolicyConfig(
            admission=admission,
            min_store_prompt_tokens=_get_int(wp_raw, "min_store_prompt_tokens", 2048, 0, None, "write_policy"),
            frontier_window_tokens=_get_int(wp_raw, "frontier_window_tokens", 32768, 0, None, "write_policy"),
            session_decode_blocks=_get_bool(wp_raw, "session_decode_blocks", False, "write_policy"),
            prefix_closed=_get_bool(wp_raw, "prefix_closed", True, "write_policy"),
            static_rate_bytes_s=_get_int(wp_raw, "static_rate_bytes_s", 125000000, 1, None, "write_policy"),
            max_pending_bytes=_get_int(wp_raw, "max_pending_bytes", 8589934592, 0, None, "write_policy"),
            allow_unclaimed_writes=_get_bool(wp_raw, "allow_unclaimed_writes", False, "write_policy"),
            enforce_write_budget=_get_bool(wp_raw, "enforce_write_budget", True, "write_policy"),
            claim_mode=claim_mode,
            durability=durability,
            durability_by_class=durability_by_class,
            temp_bucket=temp_bucket,
            write_burst_bytes=_get_int(wp_raw, "write_burst_bytes", 0, 0, None, "write_policy"),
        )

        # rdma (optional; disabled by default so existing configs keep HTTP)
        rdma_raw = _check_unknown(cfg.get("rdma", {}), _RDMA_KEYS, "rdma")
        rdma_enabled = _get_bool(rdma_raw, "enabled", False, "rdma")
        rdma_put_enabled = _get_bool(rdma_raw, "put_enabled", True, "rdma")
        rdma_mode = None
        if "mode" in rdma_raw:
            rdma_mode = _parse_transport_mode(rdma_raw["mode"], source="rdma.mode")
        if rdma_mode is None:
            if not rdma_enabled:
                rdma_mode = "http"
            elif rdma_put_enabled:
                rdma_mode = "rdma"
            else:
                rdma_mode = "get"
        env_mode = os.environ.get("KVS3_TRANSPORT_MODE")
        if env_mode is not None:
            rdma_mode = _parse_transport_mode(
                env_mode,
                source="KVS3_TRANSPORT_MODE",
                allow_switch_aliases=True,
            )
        rdma_agent_name = rdma_raw.get("agent_name", None)
        if rdma_agent_name is not None:
            if (not isinstance(rdma_agent_name, str) or not rdma_agent_name
                    or len(rdma_agent_name) > 128 or not rdma_agent_name.isascii()
                    or not _printable_ascii(rdma_agent_name)):
                _fail(
                    "rdma.agent_name",
                    "must be a non-empty printable ASCII string of at most 128 bytes",
                    rdma_agent_name,
                )
        rdma = RdmaConfig(
            enabled=rdma_enabled,
            put_enabled=rdma_put_enabled,
            mode=rdma_mode,
            agent_name=rdma_agent_name,
            transfer_timeout_ms=_get_int(
                rdma_raw, "transfer_timeout_ms", 60000, 1, None, "rdma"),
            release_margin_ms=_get_int(
                rdma_raw, "release_margin_ms", 5000, 0, None, "rdma"),
            require=_get_bool(rdma_raw, "require", False, "rdma"),
            adaptive_fallback=_get_bool(
                rdma_raw, "adaptive_fallback", True, "rdma"),
            decline_threshold=_get_int(
                rdma_raw, "decline_threshold", 5, 0, None, "rdma"),
            fallback_cooldown_ms=_get_int(
                rdma_raw, "fallback_cooldown_ms", 30000, 0, None, "rdma"),
        )

        # Python-only trust/gateway compatibility settings.
        trust_client_hints = cfg.get("trust_client_hints", "signed")
        if trust_client_hints not in ("signed", "all", "none"):
            _fail("trust_client_hints", "must be signed, all or none", trust_client_hints)
        gateway_hmac_key_file = cfg.get("gateway_hmac_key_file", None)
        if gateway_hmac_key_file is not None:
            if not isinstance(gateway_hmac_key_file, str) or not gateway_hmac_key_file:
                _fail("gateway_hmac_key_file", "must be a non-empty string or null", gateway_hmac_key_file)
            if check_credentials_file:
                _validate_secret_file(gateway_hmac_key_file, "gateway_hmac_key_file")
        allow_hybrid = _get_bool(cfg, "allow_hybrid", False, "")
        instance_id_cfg = _get_str(cfg, "instance_id", "", "") or ""
        mac_key_file = cfg.get("mac_key_file", None)
        if mac_key_file is not None:
            if not isinstance(mac_key_file, str) or not mac_key_file:
                _fail("mac_key_file", "must be a non-empty string or null", mac_key_file)
            if check_credentials_file:
                _validate_secret_file(mac_key_file, "mac_key_file")

        # 6. credentials: file or environment variables.
        env_ok = bool(os.environ.get("AWS_ACCESS_KEY_ID") and os.environ.get("AWS_SECRET_ACCESS_KEY"))
        if credentials_file is None and not (env_ok or not require_credentials_file):
            _fail("credentials_file", "credentials_file or AWS credential environment variables required")
        if credentials_file is not None and check_credentials_file:
            _validate_credentials_file(credentials_file)

        # 8. cpu_list parse and core count.
        if io.cpu_list is not None:
            cpus = parse_cpu_list(io.cpu_list)
            if len(cpus) < io.threads:
                _fail("io.cpu_list", "must contain at least io.threads cores", io.cpu_list)

        # Feature dependency evaluation and four danger interlocks.
        has_mac_key = bool(mac_key_file or os.environ.get("KVS3_MAC_KEY"))
        features = evaluate_dependencies(
            features, notes,
            rdma_mode=rdma.mode,
            segment_max_chunks=io.segment_max_chunks,
            has_mac_key=has_mac_key,
        )
        if io.segment_max_chunks >= 2 and not features.segment_v1_unsafe:
            raise ConfigError(
                "features.segment_v1_unsafe: segment_max_chunks >= 2 can delete healthy segments "
                "when directory state is lost or switches differ (RC-67/RC-68/RC-69); "
                "set features.segment_v1_unsafe=true to acknowledge"
            )
        if rdma.mode != "http" and not features.rdma_unsafe:
            raise ConfigError(
                "features.rdma_unsafe: rdma transport is not verified on real hardware and "
                "the isolation window is insufficient (RC-17); "
                "set features.rdma_unsafe=true to acknowledge"
            )
        if read_policy.prefetch_window > 0 and not features.prefetch_unsafe:
            raise ConfigError(
                "features.prefetch_unsafe: prefetch duplicates downloads and bypasses budget "
                "(RC-21); set features.prefetch_unsafe=true to acknowledge"
            )
        if (ns.weights_epoch == "fenced" and not ns.weights_version_file
                and not features.fenced_unversioned_unsafe):
            raise ConfigError(
                "features.fenced_unversioned_unsafe: fenced mode without weights_version_file "
                "allows any drain to release old weights (RC-65); "
                "set features.fenced_unversioned_unsafe=true to acknowledge"
            )

        return TierConfig(
            type=ctype, module_path=module_path, locality=locality,
            access_mode=access_mode, enable_kv_events=enable_kv_events,
            backpressure=bp, endpoints=list(endpoints), bucket=bucket,
            region=region, credentials_file=credentials_file,
            catalog_url=catalog_url, startup_probe=startup_probe,
            catalog_token_file=catalog_token_file,
            catalog_meta_bucket=catalog_meta_bucket,
            namespace=ns, io=io, breaker=breaker,
            read_policy=read_policy, write_policy=write_policy,
            mac_key_file=mac_key_file, trust_client_hints=trust_client_hints,
            gateway_hmac_key_file=gateway_hmac_key_file, allow_hybrid=allow_hybrid,
            rdma=rdma, instance_id=instance_id_cfg,
            features=features, notes=notes,
        )


def _validate_secret_file(path: str, label: str) -> None:
    try:
        st = os.stat(path)
    except OSError as exc:
        raise ConfigError(f"{label}: cannot stat {path!r}: {exc}") from exc
    if not stat.S_ISREG(st.st_mode):
        _fail(label, "must be a regular file", path)
    if stat.S_IMODE(st.st_mode) != 0o600:
        _fail(label, "permissions must be 0600", oct(st.st_mode & 0o777))
    if st.st_uid != os.getuid():
        _fail(label, "must be owned by the running user", st.st_uid)


def _validate_credentials_file(path: str) -> None:
    try:
        st = os.stat(path)
    except OSError as exc:
        raise ConfigError(f"credentials_file: cannot stat {path!r}: {exc}") from exc
    if not stat.S_ISREG(st.st_mode):
        _fail("credentials_file", "must be a regular file", path)
    if (st.st_mode & 0o777) != 0o600:
        _fail("credentials_file", "permissions must be 0600", oct(st.st_mode & 0o777))
    if st.st_uid != os.geteuid():
        _fail("credentials_file", "must be owned by the running user", st.st_uid)


def load_credentials(cfg: TierConfig) -> dict:
    """Load credentials: credentials_file takes priority over environment variables."""
    if cfg.credentials_file is not None:
        with open(cfg.credentials_file, "r", encoding="utf-8") as fh:
            data = json.load(fh)
        return {
            "access_key_id": data["access_key_id"],
            "secret_access_key": data["secret_access_key"],
            "session_token": data.get("session_token"),
        }
    ak = os.environ.get("AWS_ACCESS_KEY_ID")
    sk = os.environ.get("AWS_SECRET_ACCESS_KEY")
    if not ak or not sk:
        raise ConfigError("credentials_file: no credentials available")
    return {"access_key_id": ak, "secret_access_key": sk, "session_token": os.environ.get("AWS_SESSION_TOKEN")}
