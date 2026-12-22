"""RustFSKVTier: vLLM SecondaryTierManager backed by the kvs3 Rust engine."""
from __future__ import annotations

import ctypes
import sys
import threading
import time
from dataclasses import dataclass
from typing import Any, ClassVar, Optional

from vllm.v1.kv_offload.base import (
    Locality,
    LookupResult,
    Medium,
    OffloadPolicy,
)
from vllm.v1.kv_offload.tiering.base import (
    JobResult,
    SecondaryTierManager,
    SecondaryTierRequestContext,
)

from . import _native, compat, registry
from .config import TierConfig
from .metrics import Metrics, make_connector_stats, vllm_metric_definitions
from .namespace import Namespace
from .policies import ReadPolicy, WritePolicy
from .request_state import ReqState


@dataclass
class _Job:
    load: bool
    keys: list[bytes]
    ctx: Any
    first_pos: int = 0


class RustFSKVTier(SecondaryTierManager):
    medium: ClassVar[Any] = Medium.STORAGE
    tolerates_off_thread_polling: ClassVar[bool] = False
    allows_deferred_primary: ClassVar[bool] = True

    def __init__(
        self,
        offloading_spec,
        tier_type,
        *,
        primary_kv_view=None,
        parent_ctx=None,
        backpressure_detector=None,
        access_mode="readwrite",
        locality="REMOTE",
        enable_kv_events=False,
        **cfg,
    ):
        full = dict(cfg)
        full.setdefault("type", tier_type)
        full.setdefault("module_path", "kvs3.vllm_tier")
        full.setdefault("locality", locality)
        full.setdefault("access_mode", access_mode)
        full.setdefault("enable_kv_events", enable_kv_events)
        if "backpressure" not in full:
            bp = getattr(offloading_spec, "backpressure", None)
            high = getattr(backpressure_detector, "high_water_s", None)
            if high is None:
                high = getattr(backpressure_detector, "_high", None)
            low = getattr(backpressure_detector, "low_water_s", None)
            if low is None:
                low = getattr(backpressure_detector, "_low", None)
            ft = getattr(backpressure_detector, "failure_threshold", None)
            if ft is None:
                ft = getattr(backpressure_detector, "_failure_threshold", None)
            if isinstance(bp, dict):
                full["backpressure"] = dict(bp)
            else:
                full["backpressure"] = {
                    "backpressure_cls": "EMABackpressureDetector",
                    "policy_cls": "ThrottledDropPolicy",
                    "high_water_s": high if high is not None else 0.004,
                    "low_water_s": low if low is not None else 0.002,
                    "failure_threshold": ft if ft is not None else 3,
                }
        super().__init__(
            offloading_spec,
            tier_type=tier_type,
            backpressure_detector=backpressure_detector,
            access_mode=access_mode,
            **compat.base_init_kwargs(primary_kv_view, parent_ctx),
        )
        self.locality = Locality(locality)
        self._cfg = TierConfig.parse(full)
        row_bytes = int(self.block_size_bytes)
        self._cfg.row_bytes = row_bytes
        self._cfg.tokens_per_chunk = self._resolve_tokens_per_chunk(offloading_spec)
        cfg_obj = getattr(offloading_spec, "config", None)
        groups = getattr(cfg_obj, "groups", ()) or ()
        self._cfg.sliding_groups = tuple(
            int(g.group_id) for g in groups
            if getattr(g, "sliding_window_size_in_chunks", None) is not None
        )
        self._cfg.tp_size = int(getattr(offloading_spec, "tp_size", 1))
        self._cfg.mla_single_copy = bool(getattr(offloading_spec, "mla_single_copy", False))
        self._cfg.instance_id = str(getattr(offloading_spec, "instance_id", f"inst-{id(self)}"))
        cache = getattr(cfg_obj, "cache", None)
        tph = int(getattr(cache, "tokens_per_hash", 0) or 0) or self._cfg.tokens_per_chunk
        bpc = int(getattr(offloading_spec, "blocks_per_chunk", 0) or 0) or 1
        print(
            f"RustFSKVTier layout tokens_per_chunk={self._cfg.tokens_per_chunk} "
            f"tokens_per_hash={tph} blocks_per_chunk={bpc} tp_size={self._cfg.tp_size} "
            f"mla_single_copy={str(self._cfg.mla_single_copy).lower()} row_bytes={row_bytes}",
            file=sys.stderr, flush=True,
        )
        self._ns = Namespace.build(offloading_spec, self._cfg)
        self._metrics = Metrics()
        self._verify_fail_reported: dict[str, float] = {}
        self._eng = _native.Engine(self._cfg.to_json(), self._ns.to_json(), row_bytes)
        self._req: dict[str, ReqState] = {}
        self._jobs: dict[int, _Job] = {}
        self._done: list[JobResult] = []
        self._rel: dict[int, threading.Event] = {}
        self._nh_checked = False
        self._closed = False
        self._read = ReadPolicy(self._cfg, self._eng)
        self._write = WritePolicy(self._cfg, self._eng, self._metrics)
        kv_events = getattr(offloading_spec, "kv_events_config", None)
        ev = bool(enable_kv_events and getattr(kv_events, "enable_kv_cache_events", False))
        self._events: Optional[list[Any]] = [] if ev else None
        registry.set_tier(self)
        if not compat.HAS_BG_INIT_HOOK:
            self.start_background_init()

    @staticmethod
    def _resolve_tokens_per_chunk(offloading_spec) -> int:
        direct = getattr(offloading_spec, "tokens_per_chunk", None)
        if direct is not None:
            return int(direct)
        cfg_obj = getattr(offloading_spec, "config", None)
        cache = getattr(cfg_obj, "cache", None)
        tph = getattr(cache, "tokens_per_hash", None) if cache is not None else None
        if tph is not None:
            return int(tph) * int(getattr(offloading_spec, "blocks_per_chunk", 1) or 1)
        return int(getattr(offloading_spec, "tokens_per_hash", 64))

    @property
    def ns_id(self) -> str:
        return self._ns.ns_id

    def _can_write(self) -> bool:
        am = self.access_mode
        if hasattr(am, "can_write"):
            return bool(am.can_write)
        return str(am) in ("AccessMode.WRITE", "AccessMode.READWRITE", "write", "readwrite")

    def _can_read(self) -> bool:
        am = self.access_mode
        if hasattr(am, "can_read"):
            return bool(am.can_read)
        return str(am) in ("AccessMode.READ", "AccessMode.READWRITE", "read", "readwrite")

    def start_background_init(self):
        if getattr(self, "_bg_started", False):
            return
        self._bg_started = True
        v = compat.primary_view(self)
        self._primary_view = v
        shape = getattr(v, "shape", None)
        if shape is not None and len(shape) > 1:
            rows = int(shape[0])
        else:
            rows = len(v) // self.block_size_bytes
        addr = ctypes.addressof(ctypes.c_char.from_buffer(v))
        region_len = int(getattr(v, "nbytes", len(v)))
        self._eng.start(addr, rows, region_len)

    def is_ready(self) -> bool:
        return bool(self._eng.read_ready())

    def on_new_request(self, ctx):
        if not self._nh_checked:
            self._nh_checked = True
            self._eng.verify_nonehash(compat.none_hash())
        st = ReqState.parse(ctx, self._cfg, self._metrics)
        self._req[ctx.req_id] = st
        policy = OffloadPolicy.REQUEST_LEVEL if st.persist else OffloadPolicy.CHUNK_LEVEL
        return SecondaryTierRequestContext(
            receives_stores=bool(st.store_enabled and self._can_write()),
            policy=policy,
        )

    def _ready_denial_label(self) -> str:
        stats = self._eng.stats() or {}
        if stats.get("breaker_state", 0) != 0:
            return "breaker"
        if stats.get("fenced"):
            return "fenced"
        return "not_ready"

    def lookup(self, key, ctx):
        st = self._req.get(ctx.req_id)
        if not self._can_read():
            self._metrics.inc("lookup_decisions_total", {"decision": "not_ready"})
            return LookupResult.MISS
        if st is None or not st.load_enabled or not self._eng.read_ready():
            self._metrics.inc("lookup_decisions_total", {"decision": self._ready_denial_label()})
            return LookupResult.MISS
        pos = ctx.get_offload_key_position(key) or 0
        d = st.decided.get(key)
        if d and self._eng.is_absent(key):
            d = None
            self._metrics.inc("lookup_decisions_total", {"decision": "absent"})
        if d is None:
            if st.cut_pos is not None and pos >= st.cut_pos:
                d = False
            else:
                if not self._eng.maybe_present(key):
                    d = False
                else:
                    d = self._read.admit(st, ctx, key)
                    if not d:
                        self._metrics.inc(
                            "lookup_decisions_total",
                            {"decision": self._read.last_reason or "admission"},
                        )
                if d:
                    self._metrics.inc("lookup_decisions_total", {"decision": "hit"})
            st.decided[key] = d
            if not d:
                st.cut_pos = pos if st.cut_pos is None else min(st.cut_pos, pos)
                self._write.note_frontier(st, key, pos)
        return LookupResult.HIT if d else LookupResult.MISS

    def submit_load(self, job):
        if not compat.materialize(job):
            self._done.append(compat.job_result(job_id=job.job_id, success=True))
            return
        ctx = job.req_context
        st = self._req.get(ctx.req_id)
        keys = list(job.keys)
        first_pos = (ctx.get_offload_key_position(keys[0]) or 0) if keys else 0
        deadline = self._read.deadline_s(len(keys), first_pos) if st is not None else self._cfg.deadline_cap_s
        if st is not None:
            st.deadline_s = deadline
            st.remaining_bytes = len(keys) * self._cfg.row_bytes
        prio = st.remaining_bytes if st is not None else len(keys) * self._cfg.row_bytes
        self._jobs[job.job_id] = _Job(load=True, keys=keys, ctx=ctx, first_pos=first_pos)
        self._eng.submit_get(
            job.job_id, [int(c) for c in job.chunk_ids], keys,
            [ctx.get_offload_key_position(k) or 0 for k in keys],
            self._ns.parents(ctx, keys),
            prio, deadline,
        )
        self._metrics.set_gauge("inflight", {"op": "get"}, self._count_inflight(True))

    def submit_store(self, job):
        st = self._req.get(job.req_context.req_id)
        plan = self._write.plan(job, st)
        if not plan.keys:
            self._done.append(compat.job_result(job_id=job.job_id, success=True, transfer_bytes=0))
            return
        self._jobs[job.job_id] = _Job(load=False, keys=list(plan.keys), ctx=job.req_context)
        self._eng.submit_put(job.job_id, [int(c) for c in plan.chunk_ids], list(plan.keys), plan.meta)
        self._metrics.set_gauge("inflight", {"op": "put"}, self._count_inflight(False))

    def _count_inflight(self, load: bool) -> int:
        return sum(1 for j in self._jobs.values() if j.load == load)

    def _release_event(self, c) -> Optional[threading.Event]:
        tok = getattr(c, "release_token", 0)
        if not tok:
            return None
        ev = threading.Event()
        self._rel[int(tok)] = ev
        return ev

    def get_finished_jobs(self):
        for t in self._eng.released_tokens():
            ev = self._rel.pop(t, None)
            if ev is not None:
                ev.set()
        out, self._done = self._done, []
        for c in self._eng.poll():
            j = self._jobs.pop(c.job_id)
            ok = [k for k, b in zip(j.keys, c.ok) if b]
            bad = [k for k, b in zip(j.keys, c.ok) if not b]
            if j.load:
                if bad:
                    self._on_load_failed(j.ctx, bad)
                    if ok:
                        self._metrics.inc("partial_keys_total")
                rel = self._release_event(c) if bad else None
                out.append(compat.job_result(
                    job_id=c.job_id,
                    success=not bad,
                    successful_keys=tuple(ok) if (bad and ok) else None,
                    transfer_time=c.seconds,
                    transfer_bytes=c.bytes,
                    finished_at=c.finished_at,
                    deferred_release=rel,
                ))
                tpc = self._cfg.tokens_per_chunk
                L = len(j.keys) * tpc
                cpos = max(0, j.first_pos - tpc)
                self._read.observe_load(c.seconds, self._read.t_rec(L, cpos))
                self._metrics.set_gauge("gamma", None, self._read.maybe_adjust_gamma(time.monotonic()))
                self._metrics.inc("bytes_total", {"op": "get"}, c.bytes)
                self._metrics.observe("request_seconds", {"op": "get"}, c.seconds)
            else:
                if ok and self._events is not None:
                    self._events.append(compat.stored_event(ok, self.medium, self.locality, j.ctx))
                out.append(compat.job_result(
                    job_id=c.job_id,
                    success=not bad,
                    transfer_time=c.seconds,
                    transfer_bytes=c.bytes,
                    finished_at=c.finished_at,
                ))
                self._metrics.inc("bytes_total", {"op": "put"}, c.bytes)
                self._metrics.observe("request_seconds", {"op": "put"}, c.seconds)
            op = "get" if j.load else "put"
            self._metrics.set_gauge("inflight", {"op": op}, self._count_inflight(j.load))
        return out

    def _on_load_failed(self, ctx, bad):
        # Rust classifies failures and only reports confirmed absent/corrupt keys.
        st = self._req.get(ctx.req_id)
        if st is None:
            return
        cut = min(ctx.get_offload_key_position(k) or 0 for k in bad)
        st.cut_pos = cut if st.cut_pos is None else min(st.cut_pos, cut)
        for k, v in st.decided.items():
            if v and (ctx.get_offload_key_position(k) or 0) >= st.cut_pos:
                st.decided[k] = False

    def has_pending_work(self) -> bool:
        return bool(self._jobs or self._done or self._rel)

    def drain_jobs(self):
        self._eng.drain(cancel_queued=True)
        self._eng.await_releases()
        for ev in self._rel.values():
            ev.set()
        self._rel.clear()
        if self._cfg.namespace.weights_epoch == "fenced":
            self._eng.fence()

    def on_request_finished(self, ctx):
        self._req.pop(ctx.req_id, None)

    def take_events(self):
        if self._events is None:
            return ()
        ev, self._events = self._events, []
        return ev

    def shutdown(self):
        if self._closed:
            return
        self._closed = True
        try:
            self.drain_jobs()
        except Exception:  # noqa: BLE001
            pass
        self._eng.close()
        v = getattr(self, "_primary_view", None)
        if v is not None:
            self._primary_view = None
            v.release()
        registry.clear()

    @classmethod
    def build_metric_definitions(cls, extra_config=None):
        return vllm_metric_definitions(extra_config)

    def get_stats(self):
        eng_stats = self._eng.stats() or {}
        for k in list(eng_stats):
            if k.startswith("verify_fail:"):
                cur = float(eng_stats[k])
                prev = self._verify_fail_reported.get(k, 0.0)
                self._verify_fail_reported[k] = cur
                eng_stats[k] = max(0.0, cur - prev)
        snapshot = Metrics(
            counters=self._metrics.counters,
            gauges=dict(self._metrics.gauges),
            histograms=self._metrics.histograms,
        )
        self._metrics.counters = {}
        self._metrics.histograms = {}
        return make_connector_stats(snapshot, eng_stats)

    @classmethod
    def config_info_keys(cls, tier_config=None):
        return ("ns_id", "bucket", "endpoints", "weights_epoch")

    def config_info(self):
        return {
            "ns_id": self._ns.ns_id,
            "bucket": self._cfg.bucket,
            "endpoints": len(self._cfg.endpoints),
            "weights_epoch": self._cfg.namespace.weights_epoch,
        }

    def likely_cold_hit(self, block_hashes, num_prompt_tokens) -> bool:
        if not self._eng.read_ready():
            return False
        if num_prompt_tokens < self._cfg.read_policy.min_load_tokens:
            return False
        if not block_hashes:
            return False
        first = block_hashes[0]
        if not isinstance(first, (bytes, bytearray)) or len(first) < 4:
            return False
        return bool(self._eng.maybe_present(bytes(first)))
