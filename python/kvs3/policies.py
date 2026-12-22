"""Read admission/deadline policy and write admission policy L0-L5."""
from __future__ import annotations

import json
import math
import time
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Optional

from . import packed
from .config import TierConfig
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
        self._samples: deque[tuple[float, float, bool]] = deque()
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
        ordered, pos_map, _prev, index_map = st.prefix_info(ctx, self.cfg)
        idx = index_map.get(key, 0)
        n = int(packed.contiguous_present(self.engine, list(ordered), idx))
        tpc = self.cfg.tokens_per_chunk
        L = n * tpc
        if L < self.cfg.read_policy.min_load_tokens:
            st.admitted = False
            st.admit_reason = "small"
            self.last_reason = "small"
            return False
        row_bytes = self.cfg.row_bytes
        s_hit = n * row_bytes
        pos = pos_map.get(key, 0)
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

    def observe_load(self, seconds: float, t_rec: float, truncated: bool = False) -> None:
        if t_rec > 0:
            ratio = seconds / t_rec
        else:
            ratio = 0.0
        if truncated:
            ratio = max(ratio, 10.0)
        self._samples.append((self._clock(), ratio, truncated))

    def maybe_adjust_gamma(self, now: Optional[float] = None) -> float:
        t = self._clock() if now is None else now
        if t - self._last_check < 300.0:
            return self.gamma
        self._last_check = t
        if len(self._samples) < 50:
            self._samples.clear()
            return self.gamma
        p = _p99([s[1] for s in self._samples])
        self._samples.clear()
        if p > 1.1:
            self.gamma = max(0.8, self.gamma * 0.9)
        elif p <= 1.0:
            configured = float(self.cfg.read_policy.gamma)
            self.gamma = min(configured, self.gamma * 1.05)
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
            packed.note_frontier(self.engine, [key], st.req_id)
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
        cfg = self.cfg
        wp = cfg.write_policy
        row_bytes = cfg.row_bytes
        tpc = cfg.tokens_per_chunk
        job_bytes = len(job.keys) * row_bytes
        # L5 pending bytes budget (0 means unlimited).
        if wp.max_pending_bytes:
            inflight = float(self.engine.inflight_write_bytes())
            if inflight + job_bytes > wp.max_pending_bytes:
                return self._empty("L5")

        ctx = job.req_context
        ordered, pos_map, prev_map, _index = st.prefix_info(ctx, cfg)

        items: list[tuple[int, bytes, int]] = []
        for idx, key in enumerate(job.keys):
            pos = pos_map.get(key)
            if pos is None:
                pos = ctx.get_offload_key_position(key) or 0
            chunk_id = int(job.chunk_ids[idx])
            items.append((pos, key, chunk_id))
        items.sort(key=lambda t: (t[0], t[2]))

        query: list[bytes] = []
        seen: set[bytes] = set()
        for _pos, key, _chunk in items:
            if key not in seen:
                seen.add(key)
                query.append(key)
            parent_key = prev_map.get(key)
            if parent_key is not None and parent_key not in seen:
                seen.add(parent_key)
                query.append(parent_key)
        flags = packed.maybe_present_for_write(self.engine, query)
        present = dict(zip(query, flags))

        reserved: set[bytes] = set()
        out = Plan()
        meta_items: list[dict] = []

        for pos, key, chunk_id in items:
            # L1 native max_offload_tokens truncation.
            if st.max_offload_tokens is not None and pos > st.max_offload_tokens:
                _record(self.metrics, "L1", "drop")
                break
            # L2: class and frontier rules.
            if not self._l2_allowed(st, ctx, key, pos, ordered, prev_map, tpc):
                _record(self.metrics, "L2", "drop")
                continue
            # L3: prefix closure. Missing parent rejects only this job; the
            # request chain is never permanently closed across jobs.
            parent_key = prev_map.get(key)
            if parent_key is not None:
                prev_present = present.get(parent_key, False) or parent_key in reserved
                if not prev_present:
                    return self._empty("L3")
            # L4: local dedup pre-check.
            if present.get(key, False):
                _record(self.metrics, "L4", "drop")
                continue
            aid = parent_key
            meta = {
                "key": st.kid(key),
                "pos": pos,
                "parent": st.kid(aid) if aid is not None else "-",
                "class": st.cls,
            }
            out.keys.append(key)
            out.chunk_ids.append(chunk_id)
            meta_items.append(meta)
            reserved.add(key)
            _record(self.metrics, "L5", "admit")
        out.meta = json.dumps(meta_items)
        return out

    def _l2_allowed(self, st: ReqState, ctx: Any, key: bytes, pos: int, prefix: tuple,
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
