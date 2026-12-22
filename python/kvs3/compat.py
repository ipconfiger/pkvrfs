"""Feature-detection compatibility layer between vLLM v0.35.0 and main."""
from __future__ import annotations

import dataclasses
from typing import Any

from vllm.v1.kv_offload.base import OffloadingEvent
from vllm.v1.kv_offload.tiering.base import JobResult, SecondaryTierManager

_JR = {f.name for f in dataclasses.fields(JobResult)}
_EV = {f.name for f in dataclasses.fields(OffloadingEvent)}
HAS_BG_INIT_HOOK = hasattr(SecondaryTierManager, "start_background_init")


def base_init_kwargs(primary_kv_view=None, parent_ctx=None) -> dict:
    return {"parent_ctx": parent_ctx} if parent_ctx is not None else {"primary_kv_view": primary_kv_view}


def materialize(job) -> bool:
    m = getattr(job, "materialize", None)
    return True if m is None else bool(m())


def job_result(**kw) -> JobResult:
    if "finished_at" not in _JR:
        kw.pop("finished_at", None)
    return JobResult(**kw)


def stored_event(keys, medium, locality, ctx) -> OffloadingEvent:
    if "req_context" in _EV:
        return OffloadingEvent(keys=keys, medium=medium, removed=False, locality=locality, req_context=ctx)
    return OffloadingEvent(
        keys=keys, medium=medium, removed=False, locality=locality,
        req_id=ctx.req_id,
        positions=[ctx.get_offload_key_position(k) for k in keys],
    )


def prefix_keys(ctx) -> list:
    f = getattr(ctx, "get_prefix_keys", None)
    if f is not None:
        return list(f(None))
    pos = getattr(ctx, "_offload_key_positions", None)
    return sorted(pos, key=pos.__getitem__) if pos else []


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
