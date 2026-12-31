"""Feature-detection compatibility layer between vLLM v0.35.0 and main."""
from __future__ import annotations

import dataclasses
import hashlib
import logging
import os
import re
import socket
from typing import Any, Optional

from vllm.v1.kv_offload.base import OffloadingEvent
from vllm.v1.kv_offload.tiering.base import JobResult, SecondaryTierManager

logger = logging.getLogger("kvs3.compat")

_JR = {f.name for f in dataclasses.fields(JobResult)}
_EV = {f.name for f in dataclasses.fields(OffloadingEvent)}
HAS_BG_INIT_HOOK = hasattr(SecondaryTierManager, "start_background_init")
DEFAULT_HIGH_WATER_S = 0.05
DEFAULT_LOW_WATER_S = 0.025


def _legacy(source: str, detail: str) -> None:
    logger.warning("kvs3 compat: using legacy fallback for %s: %s", source, detail)


def base_init_kwargs(primary_kv_view=None, parent_ctx=None, *,
                     locality: Any = None, enable_kv_events: Optional[bool] = None) -> dict:
    out = {"parent_ctx": parent_ctx} if parent_ctx is not None else {
        "primary_kv_view": primary_kv_view}
    try:
        import inspect
        sig = inspect.signature(SecondaryTierManager.__init__)
        names = sig.parameters
        varkw = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in names.values())
        if (varkw or "locality" in names) and locality is not None:
            out["locality"] = locality
        if (varkw or "enable_kv_events" in names) and enable_kv_events is not None:
            out["enable_kv_events"] = enable_kv_events
    except (TypeError, ValueError):
        pass
    return out


def materialize(job) -> bool:
    m = getattr(job, "materialize", None)
    return True if m is None else bool(m())


def finished_at_to_monotonic(value: Optional[float]) -> Optional[float]:
    """Engine finished_at is already CLOCK_MONOTONIC absolute seconds; pass through."""
    if value is None:
        return None
    return float(value)


def job_result(**kw) -> JobResult:
    if "finished_at" not in _JR:
        kw.pop("finished_at", None)
    elif "finished_at" in kw:
        kw["finished_at"] = finished_at_to_monotonic(kw["finished_at"])
    return JobResult(**kw)


def stored_event(keys, medium, locality, ctx) -> OffloadingEvent:
    if "req_context" in _EV:
        return OffloadingEvent(keys=keys, medium=medium, removed=False, locality=locality, req_context=ctx)
    return OffloadingEvent(
        keys=keys, medium=medium, removed=False, locality=locality,
        req_id=ctx.req_id,
        positions=[job_position(None, ctx, k) for k in keys],
    )


def prefix_keys(ctx, tokens_per_chunk: Optional[int] = None) -> list:
    f = getattr(ctx, "get_prefix_keys", None)
    if f is not None:
        raw = list(f(None))
    else:
        pos = getattr(ctx, "_offload_key_positions", None)
        raw = sorted(pos, key=pos.__getitem__) if pos else []
    if not tokens_per_chunk:
        return raw
    tpc = int(tokens_per_chunk)
    getter = getattr(ctx, "get_offload_key_position", None)
    out = []
    for k in raw:
        p = getter(k) if getter is not None else None
        if p is not None and int(p) % tpc != 0:
            continue
        out.append(k)
    return out


def none_hash() -> bytes:
    from vllm.v1.core import kv_cache_utils
    return bytes(getattr(kv_cache_utils, "NONE_HASH", b""))


def primary_view(tier) -> memoryview:
    if hasattr(tier, "_primary_kv_view"):
        return memoryview(tier._primary_kv_view)
    parent = getattr(tier, "parent_ctx", None)
    if parent is not None:
        for attr in ("primary_kv_view", "view", "kv_view"):
            v = getattr(parent, attr, None)
            if v is not None:
                return memoryview(v)
    raise RuntimeError("tier has no primary kv view")


def _spec_config(spec: Any) -> Any:
    return getattr(spec, "config", None)


def _group_attr(group: Any, name: str, default: Any = None) -> Any:
    if isinstance(group, dict):
        return group.get(name, default)
    return getattr(group, name, default)


def spec_groups(spec: Any) -> list:
    cfg = _spec_config(spec)
    groups = getattr(cfg, "groups", None) if cfg is not None else None
    if groups is None and cfg is not None:
        cache = getattr(cfg, "cache", None)
        if cache is not None:
            groups = getattr(cache, "groups", None)
    if groups is None:
        groups = getattr(spec, "kv_cache_groups", None)
    return list(groups or [])


def spec_tp_size(spec: Any) -> int:
    cfg = _spec_config(spec)
    parallel = getattr(cfg, "parallel", None) if cfg is not None else None
    if parallel is not None and getattr(parallel, "tp_size", None) is not None:
        return int(parallel.tp_size)
    legacy = getattr(spec, "tp_size", None)
    if legacy is not None:
        _legacy("spec.tp_size", "OffloadingSpec.config.parallel.tp_size is missing")
        return int(legacy)
    raise ValueError("OffloadingSpec has no config.parallel.tp_size")


def spec_mla_single_copy(spec: Any) -> bool:
    if hasattr(spec, "replicated_layout") and getattr(spec, "replicated_layout") is not None:
        return bool(spec.replicated_layout)
    cfg = _spec_config(spec)
    if cfg is not None and getattr(cfg, "replicated_layout", None) is not None:
        return bool(cfg.replicated_layout)
    legacy = getattr(spec, "mla_single_copy", None)
    if legacy is not None:
        _legacy("spec.mla_single_copy", "OffloadingSpec.replicated_layout is missing")
        return bool(legacy)
    _legacy("spec.mla_single_copy", "replicated_layout missing; assuming false")
    return False


def spec_tokens_per_chunk(spec: Any) -> int:
    groups = spec_groups(spec)
    bpc = int(getattr(spec, "blocks_per_chunk", 0) or 1)
    if groups:
        values = set()
        for g in groups:
            tpb = _group_attr(g, "tokens_per_block", None)
            if tpb is not None:
                values.add(int(tpb) * bpc)
        if len(values) == 1:
            return values.pop()
        if len(values) > 1:
            raise ValueError("KV cache groups have different tokens_per_chunk values")
    direct = getattr(spec, "tokens_per_chunk", None)
    if direct is not None:
        _legacy("spec.tokens_per_chunk", "OffloadingSpec.config.groups is missing")
        return int(direct)
    cfg = _spec_config(spec)
    cache = getattr(cfg, "cache", None) if cfg is not None else None
    tph = getattr(cache, "tokens_per_hash", None) if cache is not None else None
    if tph is not None:
        _legacy("spec.tokens_per_chunk", "using config.cache.tokens_per_hash * blocks_per_chunk")
        return int(tph) * bpc
    legacy_tph = getattr(spec, "tokens_per_hash", None)
    if legacy_tph is not None:
        _legacy("spec.tokens_per_chunk", "using legacy spec.tokens_per_hash")
        return int(legacy_tph)
    _legacy("spec.tokens_per_chunk", "no group/cache metadata; defaulting to 64")
    return 64


def spec_sliding_groups(spec: Any) -> tuple[int, ...]:
    out = []
    for g in spec_groups(spec):
        if _group_attr(g, "sliding_window_size_in_chunks", None) is not None:
            out.append(int(_group_attr(g, "group_id", 0)))
    return tuple(out)


def _systemd_unit(cgroup: str = "/proc/self/cgroup") -> Optional[str]:
    try:
        with open(cgroup, "r", encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return None
    found = None
    for line in text.splitlines():
        parts = line.rsplit(":", 1)
        rel = parts[-1] if len(parts) == 2 else line
        names = re.findall(r"([^/]+)\.service", rel)
        if names:
            found = names[-1]
    return found


def _default_prefix(env: Any = None, cgroup: str = "/proc/self/cgroup") -> str:
    """systemd unit name (without .service), else 'vllm'; GPU-limited suffix."""
    env = os.environ if env is None else env
    unit = _systemd_unit(cgroup) or "vllm"
    dev = env.get("CUDA_VISIBLE_DEVICES") or env.get("NVIDIA_VISIBLE_DEVICES") or ""
    if dev and dev not in ("all", "void", "none"):
        unit += "-g" + hashlib.sha256(dev.encode("utf-8")).hexdigest()[:4]
    return unit


def _canon_id(raw: str) -> str:
    """Normalize to [A-Za-z0-9._-]{1,64}; append original hash if changed."""
    raw_s = str(raw)
    s = re.sub(r"[^A-Za-z0-9._-]", "-", raw_s)
    if s == raw_s and 1 <= len(s) <= 64:
        return s
    return f"{s[:47]}-{hashlib.sha256(raw_s.encode('utf-8')).hexdigest()[:16]}"


def spec_instance_id(spec: Any, explicit: str = "",
                     env: Any = None) -> str:
    cfg = _spec_config(spec)
    parallel = getattr(cfg, "parallel", None) if cfg is not None else None
    dp = getattr(parallel, "data_parallel_index", None) if parallel is not None else None
    if dp is None:
        dp = getattr(parallel, "data_parallel_rank", 0) if parallel is not None else 0
    dp_i = int(dp or 0)
    if explicit:
        return _canon_id(f"{explicit}-{dp_i}" if dp_i else explicit)
    host = socket.gethostname()
    return _canon_id(f"{_default_prefix(env)}-{host}-{dp_i}")


def backpressure_config(detector: Any) -> Optional[dict]:
    if detector is None:
        return None
    high = getattr(detector, "high_water_s", None)
    low = getattr(detector, "low_water_s", None)
    if high is None or low is None:
        _legacy("backpressure_detector", "missing public high_water_s/low_water_s; using defaults")
        return None
    ft = getattr(detector, "failure_threshold", None)
    if isinstance(ft, bool) or not isinstance(ft, int) or ft < 1:
        ft = None
    return {
        "backpressure_cls": "EMABackpressureDetector",
        "policy_cls": "ThrottledDropPolicy",
        "high_water_s": float(high),
        "low_water_s": float(low),
        "failure_threshold": ft,
    }


def job_position_or_none(job, ctx, key) -> Optional[int]:
    """Resolve a key's token position from job.positions, then ctx getter."""
    positions = getattr(job, "positions", None)
    raw = None
    if isinstance(positions, dict):
        raw = positions.get(key)
    elif isinstance(positions, (list, tuple)):
        keys = getattr(job, "keys", None)
        if isinstance(keys, (list, tuple)) and key in keys:
            idx = keys.index(key)
            if idx < len(positions):
                raw = positions[idx]
    if raw is not None and not isinstance(raw, bool):
        try:
            return int(raw)
        except (TypeError, ValueError):
            pass
    getter = getattr(ctx, "get_offload_key_position", None)
    if callable(getter):
        try:
            raw = getter(key)
        except Exception:  # noqa: BLE001
            raw = None
        if raw is not None and not isinstance(raw, bool):
            try:
                return int(raw)
            except (TypeError, ValueError):
                pass
    return None


def job_position(job, ctx, key) -> int:
    pos = job_position_or_none(job, ctx, key)
    return int(pos or 0)


def job_ordered_keys(job) -> list[bytes]:
    """Return job.positions keys ordered by token position (contiguous view)."""
    posd = getattr(job, "positions", None)
    if not isinstance(posd, dict):
        return []
    pairs: list[tuple[int, bytes]] = []
    for k, raw in posd.items():
        if not isinstance(k, (bytes, bytearray, memoryview)) or isinstance(raw, bool):
            continue
        try:
            pos = int(raw)
        except (TypeError, ValueError):
            continue
        if pos <= 0:
            continue
        kb = bytes(k)
        if len(kb) == 36:
            pairs.append((pos, kb))
    pairs.sort(key=lambda item: item[0])
    out: list[bytes] = []
    seen: set[bytes] = set()
    for _pos, kb in pairs:
        if kb not in seen:
            seen.add(kb)
            out.append(kb)
    return out


class V035:
    """vLLM 0.35.0 data source: private positions map on ReqContext."""
    PUSHES_KEYS = False

    @staticmethod
    def sync_chain(st, ctx):
        positions = getattr(ctx, "_offload_key_positions", None)
        if not isinstance(positions, dict):
            return False
        return st.chain.sync(positions)

    @staticmethod
    def job_position(job, ctx, key):
        return job_position(job, ctx, key)


class VMain:
    """vLLM main data source: keys pushed via on_request_keys()."""
    PUSHES_KEYS = True

    @staticmethod
    def sync_chain(st, ctx):
        return st.chain.single_group

    @staticmethod
    def job_position(job, ctx, key):
        return job_position(job, ctx, key)


def _select_api():
    try:
        if hasattr(SecondaryTierManager, "on_request_keys"):
            return VMain
    except NameError:  # pragma: no cover
        pass
    try:
        from vllm.v1.kv_offload.tiering.base import ReqContext
        slots = getattr(ReqContext, "__slots__", ())
        if "_offload_key_positions" in slots or hasattr(ReqContext, "_offload_key_positions"):
            return V035
        if (hasattr(ReqContext, "__dataclass_fields__")
                and "_offload_key_positions" in ReqContext.__dataclass_fields__):
            return V035
    except Exception:  # noqa: BLE001
        return V035
    return None


API = _select_api()
