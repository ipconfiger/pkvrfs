"""Feature-detection compatibility layer between vLLM v0.35.0 and main."""
from __future__ import annotations

import dataclasses
import logging
import os
import socket
import time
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


def base_init_kwargs(primary_kv_view=None, parent_ctx=None) -> dict:
    return {"parent_ctx": parent_ctx} if parent_ctx is not None else {"primary_kv_view": primary_kv_view}


def materialize(job) -> bool:
    m = getattr(job, "materialize", None)
    return True if m is None else bool(m())


def finished_at_to_monotonic(value: Optional[float]) -> Optional[float]:
    """Convert an engine completion timestamp to the monotonic clock domain.

    vLLM main compares finished_at against time.monotonic()-based submit_time.
    Older engines reported UNIX epoch seconds; newer ones report monotonic
    seconds.  Values > 1e9 are treated as epoch seconds and converted.
    """
    if value is None:
        return None
    value = float(value)
    if value > 1e9:
        return time.monotonic() - (time.time() - value)
    return value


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
        positions=[ctx.get_offload_key_position(k) for k in keys],
    )


def prefix_keys(ctx, tokens_per_chunk: Optional[int] = None) -> list:
    f = getattr(ctx, "get_prefix_keys", None)
    if f is not None:
        raw = list(f(None))
    else:
        pos = getattr(ctx, "_offload_key_positions", None)
        raw = sorted(pos, key=pos.__getitem__) if pos else []
    if tokens_per_chunk:
        out = []
        for k in raw:
            getter = getattr(ctx, "get_offload_key_position", None)
            p = getter(k) if getter is not None else None
            if p is not None and int(p) % int(tokens_per_chunk) != 0:
                continue
            out.append(k)
        return out
    return raw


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


def spec_instance_id(spec: Any, explicit: str = "") -> str:
    if explicit:
        return explicit
    cfg = _spec_config(spec)
    engine_id = getattr(cfg, "engine_id", None) if cfg is not None else None
    if engine_id:
        return str(engine_id)
    parallel = getattr(cfg, "parallel", None) if cfg is not None else None
    dp_rank = getattr(parallel, "data_parallel_rank", 0) if parallel is not None else 0
    return f"{socket.gethostname()}:{os.getpid()}:{int(dp_rank or 0)}"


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
