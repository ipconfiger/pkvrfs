"""Per-request state stored by the tier keyed by req_id."""
from __future__ import annotations

import os
from dataclasses import dataclass, field
from typing import Any, Optional

from . import compat, hints, packed
from .config import TierConfig
from .namespace import group_parent_map, key_to_kid

VALID_CLASSES = {"auto", "session", "shared", "never", "prefetch"}


def _default_hint() -> dict:
    return {"cls": "auto", "tenant": None, "persist": False}


def _validate_hint_fields(raw: Any) -> tuple[dict, bool]:
    if not isinstance(raw, dict):
        return _default_hint(), True
    dcls = raw.get("class", "auto")
    dtenant = raw.get("tenant", None)
    dpersist = raw.get("persist", False)
    if (not isinstance(dcls, str) or dcls not in VALID_CLASSES
            or (dtenant is not None and not isinstance(dtenant, str))
            or not isinstance(dpersist, bool)):
        return _default_hint(), True
    return {"cls": dcls, "tenant": dtenant, "persist": dpersist}, False


def _load_hmac_key(cfg: Any) -> Optional[bytes]:
    env = os.environ.get("KVS3_GATEWAY_HMAC_KEY")
    if env:
        return env.encode("utf-8")
    path = getattr(cfg, "gateway_hmac_key_file", None)
    if path is None:
        return None
    try:
        with open(path, "r", encoding="utf-8") as fh:
            key = fh.read().strip()
    except OSError:
        return None
    return key.encode("utf-8") if key else None


def _valid_max_off(value: Any) -> Optional[int]:
    if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
        return value
    return None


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
    present_batch: Optional[dict[bytes, bool]] = field(default=None, repr=False, compare=False)
    _prefix_cache: Optional[tuple] = field(default=None, repr=False, compare=False)
    _prefix_sig: Any = field(default=None, repr=False, compare=False)
    _prefix_packed: Optional[tuple[bytes, list[int]]] = field(default=None, repr=False, compare=False)
    kid_cache: dict[bytes, str] = field(default_factory=dict, repr=False, compare=False)

    def prefix_info(self, ctx: Any, cfg: TierConfig) -> tuple:
        positions = getattr(ctx, "_offload_key_positions", None)
        sig = (id(positions), len(positions)) if isinstance(positions, dict) else ("ctx", id(ctx))
        if self._prefix_cache is not None and self._prefix_sig == sig:
            return self._prefix_cache
        ordered = tuple(compat.prefix_keys(ctx, cfg.tokens_per_chunk))
        pos_map = {k: int(ctx.get_offload_key_position(k) or 0) for k in ordered}
        prev_map = group_parent_map(list(ordered), cfg.sliding_groups)
        index_map = {k: i for i, k in enumerate(ordered)}
        self._prefix_cache = (ordered, pos_map, prev_map, index_map)
        self._prefix_packed = packed.encode_keys(list(ordered))
        self._prefix_sig = sig
        return self._prefix_cache

    def prefix_packed(self, ctx: Any, cfg: TierConfig) -> tuple[bytes, list[int]]:
        """Return cached packed (blob, offsets) for the ordered prefix keys."""
        self.prefix_info(ctx, cfg)
        return self._prefix_packed  # type: ignore[return-value]

    def kid(self, key: bytes) -> str:
        cached = self.kid_cache.get(key)
        if cached is None:
            cached = key_to_kid(key)
            self.kid_cache[key] = cached
        return cached

    @classmethod
    def parse(cls, ctx: Any, cfg: TierConfig, metrics: Any = None) -> "ReqState":
        req_id = ctx.req_id
        params = getattr(ctx, "kv_transfer_params", None)
        raw = params.get("kvs3") if isinstance(params, dict) else None
        mode = getattr(cfg, "trust_client_hints", "signed")
        invalid = False
        rejected = False
        signed_max_off: Optional[int] = None
        data = _default_hint()
        if raw is not None:
            if mode == "none":
                rejected = True
                if metrics is not None:
                    metrics.inc("hints_rejected_total", {"reason": "disabled"})
            elif mode == "all":
                data, invalid = _validate_hint_fields(raw)
            else:
                ok, reason = hints.verify_hint(raw, _load_hmac_key(cfg))
                if not ok:
                    rejected = True
                    if metrics is not None:
                        metrics.inc("hints_rejected_total", {"reason": reason})
                elif raw.get("class") not in VALID_CLASSES:
                    rejected = True
                    if metrics is not None:
                        metrics.inc("hints_rejected_total", {"reason": "bad_fields"})
                else:
                    data = {"cls": raw["class"], "tenant": raw.get("tenant"), "persist": raw["persist"]}
                    signed_max_off = raw.get("max_offload_tokens")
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
        if mode == "signed" and not rejected and signed_max_off is not None:
            max_off = _valid_max_off(signed_max_off)
        elif mode == "all" and not rejected and isinstance(params, dict):
            max_off = _valid_max_off(params.get("max_offload_tokens"))
        if max_off is None and not rejected:
            max_off = _valid_max_off(getattr(ctx, "max_offload_tokens", None))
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
