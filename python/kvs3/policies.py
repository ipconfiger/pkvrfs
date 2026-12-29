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
from .namespace import key_to_kid
from .request_state import ReqState


def _record(metrics: Any, level: str, decision: str) -> None:
    if metrics is not None:
        metrics.inc("store_admission_total", {"level": level, "decision": decision})


def _record_many(metrics: Any, counts: dict) -> None:
    if metrics is not None:
        for (level, decision), value in counts.items():
            metrics.inc("store_admission_total", {"level": level, "decision": decision}, value)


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
        blob, offsets = st.prefix_packed(ctx, self.cfg)
        n = int(packed.contiguous_present_blob(self.engine, blob, offsets, idx))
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
            floor = min(0.8, float(self.cfg.read_policy.gamma))
            self.gamma = max(floor, self.gamma * 0.9)
        elif p <= 1.0:
            configured = float(self.cfg.read_policy.gamma)
            self.gamma = min(configured, self.gamma * 1.05)
        return self.gamma


@dataclass
class Plan:
    keys: list[bytes] = field(default_factory=list)
    chunk_ids: list[int] = field(default_factory=list)
    pos: list[int] = field(default_factory=list)
    parents: list[bytes] = field(default_factory=list)
    cls: str = "auto"
    _kid_fn: Any = field(default=None, repr=False, compare=False)
    _meta_cache: Optional[str] = field(default=None, init=False, repr=False, compare=False)

    @property
    def meta(self) -> str:
        """Legacy JSON metadata, built lazily only for the fallback FFI path."""
        if self._meta_cache is None:
            kid_fn = self._kid_fn or key_to_kid
            items = [
                {
                    "key": kid_fn(key),
                    "pos": pos,
                    "parent": kid_fn(parent) if parent else "-",
                    "class": self.cls,
                }
                for key, pos, parent in zip(self.keys, self.pos, self.parents)
            ]
            self._meta_cache = json.dumps(items)
        return self._meta_cache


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
            st.frontier_admitted = self.engine.frontier_count(key) >= 2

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
        frontier_pos = None
        if st.cls == "auto" and st.frontier_key is not None:
            frontier_pos = ctx.get_offload_key_position(st.frontier_key)
            st.frontier_admitted = self.engine.frontier_count(st.frontier_key) >= 2

        items: list[tuple[int, bytes, int]] = []
        for idx, key in enumerate(job.keys):
            pos = pos_map.get(key)
            if pos is None:
                pos = ctx.get_offload_key_position(key) or 0
            chunk_id = int(job.chunk_ids[idx])
            items.append((pos, key, chunk_id))
        for i in range(1, len(items)):
            if (items[i][0], items[i][2]) < (items[i - 1][0], items[i - 1][2]):
                items.sort(key=lambda t: (t[0], t[2]))
                break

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
        out.cls = st.cls
        out._kid_fn = st.kid
        counts: dict[tuple[str, str], int] = {}

        for pos, key, chunk_id in items:
            # L1 native max_offload_tokens truncation.
            if st.max_offload_tokens is not None and pos > st.max_offload_tokens:
                counts[("L1", "drop")] = counts.get(("L1", "drop"), 0) + 1
                break
            # L2: class and frontier rules.
            if not self._l2_allowed(st, pos, frontier_pos, tpc):
                counts[("L2", "drop")] = counts.get(("L2", "drop"), 0) + 1
                continue
            # L3: prefix closure. Missing parent rejects only this job; the
            # request chain is never permanently closed across jobs.
            parent_key = prev_map.get(key)
            if parent_key is not None:
                prev_present = present.get(parent_key, False) or parent_key in reserved
                if not prev_present:
                    _record_many(self.metrics, counts)
                    return self._empty("L3")
            # L4: local dedup pre-check.
            if present.get(key, False):
                counts[("L4", "drop")] = counts.get(("L4", "drop"), 0) + 1
                continue
            out.keys.append(key)
            out.chunk_ids.append(chunk_id)
            out.pos.append(pos)
            out.parents.append(parent_key if parent_key is not None else b"")
            reserved.add(key)
            counts[("L5", "admit")] = counts.get(("L5", "admit"), 0) + 1
        _record_many(self.metrics, counts)
        return out

    def _l2_allowed(self, st: ReqState, pos: int, frontier_pos: Optional[int],
                    tpc: int) -> bool:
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
            pf = frontier_pos if frontier_pos is not None else pos
            if not (pf <= pos < pf + self.cfg.write_policy.frontier_window_tokens):
                return False
            return st.frontier_admitted
        return False
