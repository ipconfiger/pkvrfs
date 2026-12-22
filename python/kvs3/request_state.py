"""Per-request state stored by the tier keyed by req_id."""
from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Optional

from .config import TierConfig

VALID_CLASSES = {"auto", "session", "shared", "never", "prefetch"}


@dataclass
class ReqState:
    req_id: str
    cls: str = "auto"
    tenant: Optional[str] = None
    persist: bool = False
    load_enabled: bool = True
    store_enabled: bool = True
    num_prompt_tokens: Optional[int] = None
    decided: dict[bytes, bool] = field(default_factory=dict)
    cut_pos: Optional[int] = None
    admitted: Optional[bool] = None
    admit_reason: Optional[str] = None
    remaining_bytes: int = 0
    deadline_s: float = 0.0
    frontier_key: Optional[bytes] = None
    frontier_admitted: bool = False
    store_frontier_ok: bool = True
    max_offload_tokens: Optional[int] = None

    @classmethod
    def parse(cls, ctx: Any, cfg: TierConfig, metrics: Any = None) -> "ReqState":
        req_id = ctx.req_id
        params = getattr(ctx, "kv_transfer_params", None)
        raw = params.get("kvs3") if isinstance(params, dict) else None
        default = {"cls": "auto", "tenant": None, "persist": False}
        invalid = False
        if raw is None:
            data = default
        elif not isinstance(raw, dict):
            invalid = True
            data = default
        else:
            dcls = raw.get("class", "auto")
            dtenant = raw.get("tenant", None)
            dpersist = raw.get("persist", False)
            if (not isinstance(dcls, str) or dcls not in VALID_CLASSES
                    or (dtenant is not None and not isinstance(dtenant, str))
                    or not isinstance(dpersist, bool)):
                invalid = True
                data = default
            else:
                data = {"cls": dcls, "tenant": dtenant, "persist": dpersist}
        if invalid and metrics is not None:
            metrics.inc("requests_total", {"op": "parse", "result": "invalid"})
        npt = getattr(ctx, "num_prompt_tokens", None)
        if isinstance(npt, bool) or (npt is not None and not isinstance(npt, int)):
            npt = None
        cls_name = data["cls"]
        store_enabled = cls_name not in ("never", "prefetch")
        if store_enabled and npt is not None and npt < cfg.write_policy.min_store_prompt_tokens:
            store_enabled = False
        if cfg.access_mode == "read":
            store_enabled = False
        max_load = getattr(ctx, "max_load_tokens", None)
        load_enabled = not (isinstance(max_load, int) and not isinstance(max_load, bool) and max_load == 0)
        max_off = None
        if isinstance(params, dict):
            v = params.get("max_offload_tokens")
            if isinstance(v, int) and not isinstance(v, bool) and v >= 0:
                max_off = v
        if max_off is None:
            v = getattr(ctx, "max_offload_tokens", None)
            if isinstance(v, int) and not isinstance(v, bool) and v >= 0:
                max_off = v
        return cls(
            req_id=req_id,
            cls=cls_name,
            tenant=data["tenant"],
            persist=data["persist"],
            load_enabled=load_enabled,
            store_enabled=store_enabled,
            num_prompt_tokens=npt,
            max_offload_tokens=max_off,
        )
