"""Read admission/deadline policy and write admission policy L0-L5."""
from __future__ import annotations

import json
import math
import time
from collections import deque
from dataclasses import dataclass, field
from typing import Any, Optional

from . import compat, packed
from .config import TierConfig
from .namespace import group_parent_map, key_to_kid
from .request_state import PrefixChain, ReqState


@dataclass(frozen=True)
class Verdict:
    ok: bool
    reason: str


class EtaBias:
    """Actual/predicted load-time EWMA with a 20 s half-life back to 1.0."""

    ALPHA = 0.2
    LO = 0.8
    HI = 2.0
    HALF = 20.0

    def __init__(self) -> None:
        self._v = 1.0
        self._at = 0.0

    def value(self, now: float) -> float:
        return 1.0 + (self._v - 1.0) * 0.5 ** ((now - self._at) / self.HALF)

    def observe(self, now: float, ratio: float) -> None:
        v = self.value(now)
        clipped = min(self.HI, max(self.LO, float(ratio)))
        self._v = min(self.HI, max(self.LO, v + self.ALPHA * (clipped - v)))
        self._at = now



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
        self.bias = EtaBias()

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
        mult = 2.0 if getattr(self.cfg.features, "read_stop", False) else 1.0
        d = max(floor_s, min(cap_s, mult * rp.deadline_beta * trec))
        return d

    def _h2d(self) -> float:
        rp = self.cfg.read_policy
        tp = 1 if self.cfg.mla_single_copy else max(1, self.cfg.tp_size)
        return max(1e-9, tp * float(rp.h2d_bytes_per_s_per_gpu))

    def eta(self, s: float, q_ahead: float, bw: float, now: float) -> float:
        rp = self.cfg.read_policy
        if bw <= 0.0:
            return float("inf")
        return self.bias.value(now) * ((q_ahead + s) / bw + rp.t_fixed_s) + s / self._h2d()

    def decide(self, rows: int, start: int, q_ahead: float, bw: float, now: float) -> Verdict:
        tpc = max(1, int(self.cfg.tokens_per_chunk))
        L = rows * tpc
        c = max(0, start) * tpc
        rp = self.cfg.read_policy
        if rows <= 0:
            return Verdict(False, "absent")
        if L < rp.min_load_tokens:
            return Verdict(False, "small")
        if bw <= 0.0:
            return Verdict(False, "no_bandwidth")
        s = rows * self.cfg.row_bytes
        eta = self.eta(s, q_ahead, bw, now)
        limit = self.gamma * self.t_rec(L, c) if rp.mode != "throughput" else rp.ttft_budget_s
        return Verdict(eta <= limit, "eta")

    def observe(self, now: float, ratio: float) -> None:
        self.bias.observe(now, ratio)

    def best_rows(self, total_rows: int, bw: float, now: float = 0.0) -> int:
        """Best suffix length (rows) for discovery-phase admission (EN-27)."""
        rp = self.cfg.read_policy
        tpc = max(1, int(self.cfg.tokens_per_chunk))
        min_rows = max(0, (rp.min_load_tokens + tpc - 1) // tpc)
        if total_rows <= 0:
            return 0
        if total_rows < min_rows:
            return total_rows
        if rp.mode == "throughput":
            return min_rows
        if bw <= 0.0:
            return min_rows
        T = total_rows * tpc
        row_tok = self.cfg.row_bytes / tpc
        k = self.bias.value(now) * row_tok / bw + row_tok / self._h2d()
        a = rp.prefill_cost.a_s_per_tok
        b = rp.prefill_cost.b_s_per_tok2
        gamma = max(1e-9, self.gamma)
        L_tok: float
        if b <= 0.0:
            L_tok = float(T) if k <= gamma * a else float(rp.min_load_tokens)
        else:
            L_tok = T - (k / gamma - a) / (2.0 * b)
            L_tok = min(float(T), max(float(rp.min_load_tokens), L_tok))
        rows = int(L_tok // tpc)
        if rows * tpc < rp.min_load_tokens:
            rows = min_rows
        return max(min_rows, min(total_rows, rows))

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
        if n <= 0:
            st.admitted = False
            st.admit_reason = "absent"
            self.last_reason = "absent"
            return False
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

    def note_frontier_at(self, st: ReqState, ctx: Any, idx: int) -> None:
        ordered = st.prefix_info(ctx, self.cfg)[0]
        if 0 <= idx < len(ordered):
            key = ordered[idx]
            pos = compat.job_position(None, ctx, key)
            self.note_frontier(st, key, pos)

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
        st.ctx = ctx
        ordered, pos_map, prev_map, _index = st.prefix_info(ctx, cfg)
        ordered_job = compat.job_ordered_keys(job)
        if ordered_job:
            job_prev = group_parent_map(ordered_job, cfg.sliding_groups)
            for key, parent in job_prev.items():
                prev_map.setdefault(key, parent)
        frontier_pos = None
        if st.cls == "auto" and st.frontier_key is not None:
            frontier_pos = compat.job_position(job, ctx, st.frontier_key)
            st.frontier_admitted = self.engine.frontier_count(st.frontier_key) >= 2

        items: list[tuple[int, bytes, int]] = []
        for idx, key in enumerate(job.keys):
            pos = compat.job_position_or_none(job, ctx, key)
            if pos is None:
                pos = pos_map.get(key)
            if pos is None:
                pos = 0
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
                    if getattr(self.cfg.features, "write_partial_grant", False) and out.keys:
                        counts[("L3", "drop")] = counts.get(("L3", "drop"), 0) + 1
                        _record_many(self.metrics, counts)
                        return out
                    _record_many(self.metrics, counts)
                    return self._empty("L3")
            # L4: local dedup pre-check (engine presence and keys already
            # admitted earlier in this same job).
            if present.get(key, False) or key in reserved:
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

    def _class_bounds(self, st: ReqState, lo: int, hi: int, ctx: Any = None) -> tuple[int, int]:
        wp = self.cfg.write_policy
        tpc = max(1, int(self.cfg.tokens_per_chunk))
        if st.cls in ("never", "prefetch"):
            return lo, lo
        if st.cls not in ("auto", "shared", "session"):
            return lo, lo
        a, b = lo, hi
        npt = st.num_prompt_tokens
        decode_allowed = st.cls == "session" and wp.session_decode_blocks
        if not decode_allowed and npt is not None:
            b = min(b, npt // tpc)
        if st.cls == "auto" and wp.admission != "always":
            if st.frontier_key is None or not st.frontier_admitted:
                return lo, lo
            c = ctx if ctx is not None else st.ctx
            pf = compat.job_position_or_none(None, c, st.frontier_key) if c is not None else None
            if pf is not None:
                wa = (pf + tpc - 1) // tpc - 1
                wb = (pf + wp.frontier_window_tokens + tpc - 1) // tpc - 1
                a = max(a, wa)
                b = min(b, wb)
        return max(lo, a), max(lo, min(b, hi))

    def _present_flags(self, chain: PrefixChain, base: int, end: int) -> list[bool]:
        keys = chain.keys[base:end]
        if not keys:
            return []
        return packed.maybe_present_for_write(self.engine, keys)

    def plan_fast(self, st: ReqState, lo: int, hi: int, ctx: Any = None) -> list[tuple[int, int]]:
        """Fast contiguous write admission; equivalent to plan() for a chain run."""
        if st is None or not self.engine.write_ready():
            self._empty("L0")
            return []
        if not st.store_enabled:
            self._empty("L1")
            return []
        cfg = self.cfg
        wp = cfg.write_policy
        tpc = max(1, int(cfg.tokens_per_chunk))
        lo = max(0, int(lo))
        hi = max(lo, int(hi))
        chain = st.chain
        if hi > len(chain.keys):
            hi = len(chain.keys)
        if lo >= hi:
            return []
        # L5 whole-job pending budget check.
        job_bytes = (hi - lo) * cfg.row_bytes
        if wp.max_pending_bytes:
            if float(self.engine.inflight_write_bytes()) + job_bytes > wp.max_pending_bytes:
                self._empty("L5")
                return []
        # L1 truncation point: first key position (i+1)*tpc > max_offload_tokens.
        l1_idx = hi
        if st.max_offload_tokens is not None:
            max_rows = st.max_offload_tokens // tpc
            if max_rows < hi:
                l1_idx = max(lo, max_rows) if max_rows > lo else lo
        proc_end = min(hi, l1_idx)
        a, b = self._class_bounds(st, lo, hi, ctx)
        proc_allowed_end = min(b, proc_end)
        proc_allowed_start = max(a, lo)
        counts: dict[tuple[str, str], int] = {}
        # If the first L2-allowed item is before the L1 cutoff, check L3.
        l3_abort = False
        try:
            group_id = int.from_bytes(chain.group, "big")
        except (TypeError, ValueError):
            group_id = 0
        skip_parent = group_id in self.cfg.sliding_groups
        if proc_allowed_start < proc_allowed_end and not skip_parent:
            i0 = proc_allowed_start
            base = max(i0 - 1, 0)
            flags_parent = self._present_flags(chain, base, i0)
            parent_present = True if i0 == 0 else (flags_parent[0] if flags_parent else False)
            if i0 > 0 and not parent_present:
                l3_abort = True
        if l3_abort:
            drop2 = proc_allowed_start - lo
            if drop2:
                counts[("L2", "drop")] = drop2
            counts[("L3", "drop")] = counts.get(("L3", "drop"), 0) + 1
            _record_many(self.metrics, counts)
            return []
        drop2 = (proc_allowed_start - lo) if proc_allowed_start < proc_allowed_end else (proc_end - lo)
        if proc_allowed_start < proc_allowed_end:
            drop2 += max(0, proc_end - proc_allowed_end)
        if drop2:
            counts[("L2", "drop")] = counts.get(("L2", "drop"), 0) + drop2
        runs: list[tuple[int, int]] = []
        if proc_allowed_start < proc_allowed_end:
            i0 = proc_allowed_start
            flags = self._present_flags(chain, i0, proc_allowed_end)
            present = sum(1 for f in flags if f)
            admits = len(flags) - present
            if present:
                counts[("L4", "drop")] = counts.get(("L4", "drop"), 0) + present
            if admits:
                counts[("L5", "admit")] = counts.get(("L5", "admit"), 0) + admits
            i = 0
            n = len(flags)
            while i < n:
                if flags[i]:
                    i += 1
                    continue
                j = i
                while j < n and not flags[j]:
                    j += 1
                runs.append((i0 + i, i0 + j))
                i = j
        if l1_idx < hi:
            counts[("L1", "drop")] = counts.get(("L1", "drop"), 0) + 1
        _record_many(self.metrics, counts)
        return runs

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
