"""Per-request state stored by the tier keyed by req_id."""
from __future__ import annotations

import itertools
import os
from dataclasses import dataclass, field
from typing import Any, Optional

from . import compat, hints, packed
from .config import TierConfig
from .namespace import group_parent_map, key_to_kid

VALID_CLASSES = {"auto", "session", "shared", "never", "prefetch"}
STRIDE = 36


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
    if isinstance(dtenant, str):
        try:
            dtenant.encode("utf-8")
        except UnicodeError:
            return _default_hint(), True
    return {"cls": dcls, "tenant": dtenant, "persist": dpersist}, False


def _load_hmac_key(cfg: Any) -> Optional[bytes]:
    env = os.environ.get("KVS3_GATEWAY_HMAC_KEY")
    if env and env.strip():
        return env.strip().encode("utf-8")
    path = getattr(cfg, "gateway_hmac_key_file", None)
    if path is None:
        return None
    try:
        with open(path, "r", encoding="utf-8") as fh:
            key = fh.read().strip()
    except (OSError, UnicodeError):
        return None
    return key.encode("utf-8") if key else None


def _valid_max_off(value: Any) -> Optional[int]:
    if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
        return value
    return None


@dataclass(slots=True)
class ReadPlan:
    step: int = -1
    lo: int = 0
    hi: int = 0
    retry: int = -1
    admit_lo: int = 0
    admit_hi: int = 0
    deny_idx: int = -1
    deny_until: float = 0.0
    cut: int = 1 << 30
    loads: int = 0
    q: int = 0
    bw: float = 0.0
    wait_t0: float = 0.0
    wait_used: float = 0.0
    wait_over: bool = False
    # True while a tentative wait is active (possibly paused during loads).
    waiting: bool = False
    wait_paused: bool = False
    # Counters for deduplicated admission / wait metrics.
    last_admit: str = ""
    last_reason: str = ""
    wait_reported: set = field(default_factory=set)
    # SLO tracking (EN-14 cold_hit_requests_total).
    first_hit_at: float = 0.0
    hit_c: int = -1
    hit_L: int = 0
    loaded_to: int = 0
    last_load_at: float = 0.0
    settled: bool = False


class PrefixChain:
    """Append-only single-group key chain for a request (DP-16)."""

    __slots__ = ("tpc", "keys", "index", "blob", "seen", "group", "single_group",
                 "revision")

    def __init__(self, tpc: int, group: bytes = b"\x00\x00\x00\x00"):
        self.tpc = max(1, int(tpc))
        self.keys: list[bytes] = []
        self.index: dict[bytes, int] = {}
        self.blob = bytearray()
        self.seen = 0
        self.group = group
        self.single_group = True
        self.revision = 0

    def _clear(self) -> None:
        self.keys = []
        self.index = {}
        self.blob = bytearray()
        self.seen = 0
        self.single_group = True
        self.revision += 1

    def truncate_at(self, pos_idx: int) -> None:
        if pos_idx < 0:
            pos_idx = 0
        if pos_idx >= len(self.keys):
            return
        del self.keys[pos_idx:]
        self.blob = bytearray(b"".join(self.keys))
        self.index = {k: i for i, k in enumerate(self.keys)}
        self.seen = len(self.index)
        self.revision += 1

    def extend(self, keys: list[bytes], positions: Optional[dict] = None) -> bool:
        """Push keys in order; raises/returns False for multi-group requests."""
        changed = False
        for k in keys:
            if not isinstance(k, (bytes, bytearray, memoryview)):
                return False
            kb = bytes(k)
            if len(kb) != STRIDE:
                return False
            group = kb[-4:]
            if not self.keys:
                self.group = group
            elif group != self.group:
                self.single_group = False
                return False
            if kb in self.index:
                continue
            self.index[kb] = len(self.keys)
            self.keys.append(kb)
            self.blob += kb
            changed = True
        if changed:
            self.revision += 1
        return True

    def sync(self, positions: dict) -> bool:
        """Append keys added to the source positions map (vLLM 0.35)."""
        if not isinstance(positions, dict):
            return False
        new = len(positions) - self.seen
        if new == 0:
            if not positions or not self.keys:
                return True
            try:
                first_k, first_pos = next(iter(positions.items()))
                last_k, last_pos = next(reversed(positions.items()))
                first_pos = int(first_pos)
                last_pos = int(last_pos)
            except (StopIteration, TypeError, ValueError):
                return True
            # Same-length in-place rewrite: compare both ends cheaply, then
            # rebuild from the authoritative positions map when they differ.
            if (bytes(first_k) != self.keys[0]
                    or first_pos != self.tpc
                    or bytes(last_k) != self.keys[-1]
                    or last_pos != len(self.keys) * self.tpc):
                return self._rebuild(positions)
            if len(self.keys) <= 64:
                current = set()
                try:
                    for k, pos in positions.items():
                        kb = bytes(k)
                        p = int(pos)
                        if p % self.tpc:
                            continue
                        current.add((kb, p))
                except (TypeError, ValueError):
                    return self._rebuild(positions)
                expected = {(k, (i + 1) * self.tpc)
                            for i, k in enumerate(self.keys)}
                if current != expected:
                    return self._rebuild(positions)
            return True
        added = False
        if new < 0:
            self._clear()
            new = len(positions)
        tail = list(itertools.islice(reversed(list(positions.items())), new))
        tail.reverse()
        want = (len(self.keys) + 1) * self.tpc
        for k, pos in tail:
            if not isinstance(k, (bytes, bytearray, memoryview)):
                return False
            kb = bytes(k)
            try:
                pos = int(pos)
            except (TypeError, ValueError):
                return False
            if pos % self.tpc:
                continue
            if pos != want or len(kb) != STRIDE or kb[-4:] != self.group:
                return self._rebuild(positions)
            if kb not in self.index:
                if not self.keys:
                    self.group = kb[-4:]
                    self.single_group = True
                self.index[kb] = len(self.keys)
                self.keys.append(kb)
                self.blob += kb
                added = True
            want += self.tpc
        self.seen = len(positions)
        if added:
            self.revision += 1
        return True

    def _rebuild(self, positions: dict) -> bool:
        items = []
        for k, pos in positions.items():
            if not isinstance(k, (bytes, bytearray, memoryview)):
                return False
            kb = bytes(k)
            if len(kb) != STRIDE:
                return False
            try:
                pos = int(pos)
            except (TypeError, ValueError):
                return False
            if pos % self.tpc:
                continue
            items.append((pos, kb))
        if not items:
            self._clear()
            return True
        items.sort(key=lambda t: t[0])
        group = items[0][1][-4:]
        for _pos, kb in items:
            if kb[-4:] != group:
                self._clear()
                self.single_group = False
                return False
        # Same position: later entry wins.
        dedup: dict[int, bytes] = {}
        for pos, kb in items:
            dedup[pos] = kb
        ordered = [dedup[pos] for pos in sorted(dedup)]
        self._clear()
        self.single_group = True
        self.group = group
        for kb in ordered:
            if kb in self.index:
                continue
            self.index[kb] = len(self.keys)
            self.keys.append(kb)
            self.blob += kb
        self.seen = len(positions)
        return True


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
    max_load_tokens: Optional[int] = None
    present_batch: Optional[dict[bytes, bool]] = field(default=None, repr=False, compare=False)
    _prefix_cache: Optional[tuple] = field(default=None, repr=False, compare=False)
    _prefix_sig: Any = field(default=None, repr=False, compare=False)
    _prefix_packed: Optional[tuple[bytes, list[int]]] = field(default=None, repr=False, compare=False)
    kid_cache: dict[bytes, str] = field(default_factory=dict, repr=False, compare=False)
    plan: ReadPlan = field(default_factory=ReadPlan, repr=False, compare=False)
    chain: PrefixChain = field(default_factory=lambda: PrefixChain(1), repr=False, compare=False)
    chain_synced: bool = field(default=False, repr=False, compare=False)
    chain_seen_len: int = field(default=-1, repr=False, compare=False)
    v1_step: int = field(default=-1, repr=False, compare=False)
    v1_retry: bool = field(default=False, repr=False, compare=False)
    disc_step: int = field(default=-1, repr=False, compare=False)
    disc_ok: bool = field(default=False, repr=False, compare=False)
    hints_checked: bool = field(default=False, repr=False, compare=False)
    ctx: Any = field(default=None, repr=False, compare=False)

    @property
    def max_load_rows(self) -> Optional[int]:
        if self.max_load_tokens is None:
            return None
        tpc = self.chain.tpc
        if tpc <= 0:
            return None
        return max(0, self.max_load_tokens // tpc)

    def prefix_info(self, ctx: Any, cfg: TierConfig) -> tuple:
        positions = getattr(ctx, "_offload_key_positions", None)
        use_chain = False
        ordered0: tuple[bytes, ...] = ()
        if isinstance(positions, dict):
            # Sync the append-only chain first; its revision then identifies
            # any key/position change (including same-length rewrites).
            self.sync_chain(ctx, cfg)
            try:
                pos_sig: Any = (len(positions), hash(tuple(positions.items())))
            except TypeError:
                pos_sig = (len(positions), tuple(positions.items()))
            sig: Any = ("positions", self.chain.revision, pos_sig)
        elif self.chain.keys and self.chain.single_group:
            use_chain = True
            sig = ("chain", self.req_id, self.chain.revision, len(self.chain.keys))
        else:
            ordered0 = tuple(compat.prefix_keys(ctx, cfg.tokens_per_chunk))
            sig = ("keys", self.req_id, ordered0)
        if self._prefix_cache is not None and self._prefix_sig == sig:
            return self._prefix_cache
        if isinstance(positions, dict):
            ordered = tuple(compat.prefix_keys(ctx, cfg.tokens_per_chunk))
        elif use_chain:
            ordered = tuple(self.chain.keys)
        else:
            ordered = ordered0
        tpc = max(1, int(cfg.tokens_per_chunk))
        getter = getattr(ctx, "get_offload_key_position", None)
        pos_map: dict[bytes, int] = {}
        for i, k in enumerate(ordered):
            p = getter(k) if getter is not None else None
            if p is None and k in self.chain.index:
                p = (self.chain.index[k] + 1) * self.chain.tpc
            if p is None:
                p = (i + 1) * tpc
            pos_map[k] = int(p)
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

    def packed_bytes(self, ctx: Any, cfg: TierConfig) -> tuple[bytes, bytes]:
        blob, offsets = self.prefix_packed(ctx, cfg)
        return blob, packed.offsets_bytes(offsets)

    def index_of(self, ctx: Any, key: bytes, cfg: TierConfig) -> Optional[int]:
        if cfg.sliding_groups:
            return None
        if self.chain.keys and self.chain.single_group:
            idx = self.chain.index.get(key)
            if idx is not None:
                return idx
        ordered, _pos, _prev, index_map = self.prefix_info(ctx, cfg)
        if not ordered:
            return None
        group = ordered[0][-4:]
        for k in ordered:
            if k[-4:] != group:
                return None
        return index_map.get(key)

    def sync_chain(self, ctx: Any, cfg: TierConfig) -> PrefixChain:
        if self.chain.tpc != max(1, int(cfg.tokens_per_chunk)):
            self.chain = PrefixChain(cfg.tokens_per_chunk)
            self.chain_synced = False
            self.chain_seen_len = -1
        positions = getattr(ctx, "_offload_key_positions", None)
        cur_len = len(positions) if isinstance(positions, dict) else -1
        # Always run the cheap sync check: PrefixChain.sync detects same-length
        # in-place rewrites via its tail/head comparison and rebuilds.
        try:
            ok = compat.API.sync_chain(self, ctx)
        except (AttributeError, TypeError):
            ok = False
        self.chain_synced = bool(ok)
        self.chain_seen_len = cur_len
        return self.chain

    def kid(self, key: bytes) -> str:
        cached = self.kid_cache.get(key)
        if cached is None:
            cached = key_to_kid(key)
            self.kid_cache[key] = cached
        return cached

    @classmethod
    def parse(cls, ctx: Any, cfg: TierConfig, metrics: Any = None,
              hint_keys: Any = None, replay: Any = None) -> "ReqState":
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
                keys: Any
                if hint_keys is not None:
                    getter = getattr(hint_keys, "current", None)
                    keys = getter() if callable(getter) else hint_keys
                else:
                    keys = _load_hmac_key(cfg)
                if isinstance(keys, bytes):
                    keys = (keys,)
                ok, reason = hints.verify_hint(
                    raw, keys, req_id=req_id, replay=replay,
                )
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
        max_load = None
        if isinstance(params, dict):
            max_load = params.get("max_load_tokens")
        if max_load is None:
            max_load = getattr(ctx, "max_load_tokens", None)
        if isinstance(max_load, bool) or not isinstance(max_load, int) or max_load < 0:
            max_load = None
        load_enabled = not (max_load == 0) if max_load is not None else True
        max_off = None
        if mode == "signed" and not rejected and signed_max_off is not None:
            max_off = _valid_max_off(signed_max_off)
        elif mode == "all" and not rejected and isinstance(params, dict):
            max_off = _valid_max_off(params.get("max_offload_tokens"))
        if max_off is None and not rejected:
            max_off = _valid_max_off(getattr(ctx, "max_offload_tokens", None))
        state = cls(
            req_id=req_id,
            cls=cls_name,
            tenant=data["tenant"],
            persist=data["persist"],
            load_enabled=load_enabled,
            store_enabled=store_enabled,
            num_prompt_tokens=npt,
            max_offload_tokens=max_off,
            max_load_tokens=max_load,
            ctx=ctx,
        )
        state.chain = PrefixChain(int(getattr(cfg, "tokens_per_chunk", 0) or 1))
        return state
