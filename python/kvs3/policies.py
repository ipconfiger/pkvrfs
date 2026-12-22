"""Read admission/deadline policy and write admission policy L0-L5."""
from __future__ import annotations

import json
import math
import time
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Optional

from . import compat
from .config import TierConfig
from .namespace import group_parent_map, key_to_kid
from .request_state import ReqState


def _record(metrics: Any, level: str, decision: str) -> None:
    if metrics is not None:
        metrics.inc("store_admission_total", {"level": level, "decision": decision})


def _p99(values: list[float]) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = max(0, min(len(ordered) - 1, math.ceil(0.99 * len(ordered)) - 1))
    return ordered[idx]


class ReadPolicy:
    """TTFT/throughput read admission, deadline and gamma auto-adjustment."""

    def __init__(self, cfg: TierConfig, engine: Any, clock: Any = None):
        self.cfg = cfg
        self.engine = engine
        self.gamma = float(cfg.read_policy.gamma)
        self.last_reason = "hit"
        self._clock = clock or time.monotonic
        self._samples: deque[tuple[float, float, float]] = deque()
        self._last_check = self._clock()

    def t_rec(self, L: int, c: int, a: Optional[float] = None, b: Optional[float] = None) -> float:
        aa = self.cfg.read_policy.prefill_cost.a_s_per_tok if a is None else a
        bb = self.cfg.read_policy.prefill_cost.b_s_per_tok2 if b is None else b
        c2 = max(0, c)
        return aa * L + bb * ((c2 + L) ** 2 - c2 ** 2)

    def deadline_s(self, n_keys: int, first_pos: int) -> float:
        tpc = self.cfg.tokens_per_chunk
        L = n_keys * tpc
        c = max(0, first_pos - tpc)
        trec = self.t_rec(L, c)
        rp = self.cfg.read_policy
        floor_s = rp.deadline_floor_ms / 1000.0
        cap_s = min(rp.deadline_cap_ms / 1000.0, 50.0)
        d = max(floor_s, min(cap_s, rp.deadline_beta * trec))
        return d

    def admit(self, st: ReqState, ctx: Any, key: bytes) -> bool:
        if st.admitted is not None:
            self.last_reason = st.admit_reason or ("hit" if st.admitted else "admission")
            return st.admitted
        keys = sorted(compat.prefix_keys(ctx), key=lambda k: ctx.get_offload_key_position(k) or 0)
        try:
            idx = keys.index(key)
        except ValueError:
            idx = 0
        n = int(self.engine.contiguous_present(keys, idx))
        tpc = self.cfg.tokens_per_chunk
        L = n * tpc
        if L < self.cfg.read_policy.min_load_tokens:
            st.admitted = False
            st.admit_reason = "small"
            self.last_reason = "small"
            return False
        row_bytes = self.cfg.row_bytes
        s_hit = n * row_bytes
        pos = ctx.get_offload_key_position(key) or 0
        c = max(0, pos - tpc)
        q = float(self.engine.inflight_read_bytes())
        b_share = float(self.engine.b_share_bytes_per_s())
        rp = self.cfg.read_policy
        if b_share <= 0.0:
            st.admitted = False
            st.admit_reason = "admission"
            self.last_reason = "admission"
            return False
        tp = 1 if self.cfg.mla_single_copy else max(1, self.cfg.tp_size)
        eta = (q + s_hit) / b_share + rp.t_fixed_s + s_hit / (tp * rp.h2d_bytes_per_s_per_gpu)
        trec = self.t_rec(L, c)
        if rp.mode == "ttft":
            ok = eta <= self.gamma * trec
        else:
            ok = eta <= rp.ttft_budget_s
        st.admitted = ok
        st.admit_reason = "hit" if ok else "admission"
        self.last_reason = st.admit_reason
        return ok

    def observe_load(self, seconds: float, t_rec: float) -> None:
        self._samples.append((self._clock(), seconds, t_rec))

    def maybe_adjust_gamma(self, now: Optional[float] = None) -> float:
        t = self._clock() if now is None else now
        if t - self._last_check < 300.0:
            return self.gamma
        self._last_check = t
        if len(self._samples) < 50:
            self._samples.clear()
            return self.gamma
        actual = _p99([s[1] for s in self._samples])
        trec = _p99([s[2] for s in self._samples])
        self._samples.clear()
        if trec > 0 and actual > 1.1 * trec:
            self.gamma = max(0.8, self.gamma * 0.9)
        return self.gamma


@dataclass
class Plan:
    keys: list[bytes] = field(default_factory=list)
    chunk_ids: list[int] = field(default_factory=list)
    meta: str = "[]"


class WritePolicy:
    """Write admission L0-L5; plan is pure in-memory bookkeeping."""

    def __init__(self, cfg: TierConfig, engine: Any, metrics: Any = None):
        self.cfg = cfg
        self.engine = engine
        self.metrics = metrics

    def note_frontier(self, st: ReqState, key: bytes, pos: int) -> None:
        if st.frontier_key is None:
            st.frontier_key = key
            self.engine.note_frontier([key], st.req_id)
        st.frontier_admitted = self.engine.frontier_count(st.frontier_key) >= 2

    def _empty(self, level: str) -> Plan:
        _record(self.metrics, level, "drop")
        return Plan()

    def plan(self, job: Any, st: Optional[ReqState]) -> Plan:
        # L0: global readiness.
        if st is None or not self.engine.write_ready():
            return self._empty("L0")
        # L1: request-level (set in on_new_request).
        if not st.store_enabled:
            return self._empty("L1")
        # L3 precondition: once a block was dropped the chain is closed.
        if not st.store_frontier_ok:
            return self._empty("L3")
        cfg = self.cfg
        wp = cfg.write_policy
        row_bytes = cfg.row_bytes
        tpc = cfg.tokens_per_chunk
        job_bytes = len(job.keys) * row_bytes
        # L5 pending bytes budget.
        inflight = float(self.engine.inflight_write_bytes())
        if inflight + job_bytes > wp.max_pending_bytes:
            return self._empty("L5")

        ctx = job.req_context
        prefix = sorted(compat.prefix_keys(ctx), key=lambda k: ctx.get_offload_key_position(k) or 0)
        pos_map = {k: (ctx.get_offload_key_position(k) or 0) for k in prefix}
        prev_map = group_parent_map(prefix, self.cfg.sliding_groups)

        items: list[tuple[int, bytes, int]] = []  # (pos, key, chunk_id)
        for idx, key in enumerate(job.keys):
            pos = pos_map.get(key, ctx.get_offload_key_position(key) or 0)
            chunk_id = int(job.chunk_ids[idx])
            items.append((pos, key, chunk_id))
        items.sort(key=lambda t: (t[0], t[2]))

        reserved: set[bytes] = set()
        out = Plan()
        meta_items: list[dict] = []

        for pos, key, chunk_id in items:
            # L1 native max_offload_tokens truncation.
            if st.max_offload_tokens is not None and pos > st.max_offload_tokens:
                _record(self.metrics, "L1", "drop")
                break
            # L2: class and frontier rules.
            if not self._l2_allowed(st, ctx, key, pos, prefix, prev_map, tpc):
                _record(self.metrics, "L2", "drop")
                continue
            # L3: prefix closure.
            parent_key = prev_map.get(key)
            if parent_key is not None:
                prev_present = (
                    self.engine.maybe_present_for_write(parent_key)
                    or parent_key in reserved
                )
                if not prev_present:
                    st.store_frontier_ok = False
                    _record(self.metrics, "L3", "drop")
                    break
            # L4: local dedup pre-check.
            if self.engine.maybe_present_for_write(key):
                _record(self.metrics, "L4", "drop")
                continue
            # L5: token bucket. Truncate only this job; later jobs may continue.
            if not self.engine.try_take_write_bytes(row_bytes):
                _record(self.metrics, "L5", "drop")
                break
            aid = parent_key
            meta = {
                "key": key_to_kid(key),
                "pos": pos,
                "parent": key_to_kid(aid) if aid is not None else "-",
                "class": st.cls,
            }
            out.keys.append(key)
            out.chunk_ids.append(chunk_id)
            meta_items.append(meta)
            reserved.add(key)
            _record(self.metrics, "L5", "admit")
        out.meta = json.dumps(meta_items)
        return out

    def _l2_allowed(self, st: ReqState, ctx: Any, key: bytes, pos: int, prefix: list[bytes],
                    prev_map: dict[bytes, Optional[bytes]], tpc: int) -> bool:
        class_name = st.cls
        if class_name in ("never", "prefetch"):
            return False
        decode = st.num_prompt_tokens is not None and pos > st.num_prompt_tokens
        if decode:
            return class_name == "session" and self.cfg.write_policy.session_decode_blocks
        if class_name in ("shared", "session"):
            return True
        if class_name == "auto":
            if self.cfg.write_policy.admission == "always":
                return True
            if st.frontier_key is None:
                return False
            pf = ctx.get_offload_key_position(st.frontier_key)
            if pf is None:
                pf = pos
            if not (pf <= pos < pf + self.cfg.write_policy.frontier_window_tokens):
                return False
            return self.engine.frontier_count(st.frontier_key) >= 2
        return False
