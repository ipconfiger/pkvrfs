"""RustFSKVTier: vLLM SecondaryTierManager backed by the kvs3 Rust engine."""
from __future__ import annotations

import ctypes
import json
import logging
import os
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

from . import _native, compat, packed, registry
from .config import TierConfig
from .metrics import Metrics, make_connector_stats, vllm_metric_definitions
from .namespace import Namespace, key_to_kid
from .policies import ReadPolicy, WritePolicy
from .request_state import ReqState
from .weights import WeightsVerifier, model_name_from_spec

logger = logging.getLogger("kvs3.tier")

FAIL_OK = 0
FAIL_NOT_FOUND = 1
FAIL_CORRUPT = 2
FAIL_TRANSIENT = 3
FAIL_CANCELLED = 4
FAIL_LOCAL = 5
FAIL_CONFIG = 6
FAIL_SKIPPED = 7
_FAILURE_REASON = {
    FAIL_OK: "ok",
    FAIL_NOT_FOUND: "not_found",
    FAIL_CORRUPT: "corrupt",
    FAIL_TRANSIENT: "transient",
    FAIL_CANCELLED: "cancelled",
    FAIL_LOCAL: "local",
    FAIL_CONFIG: "config",
    FAIL_SKIPPED: "skipped",
}
_FAILURE_CODE = {name: code for code, name in _FAILURE_REASON.items()}
SEGMENT_COALESCE_S = 0.05


@dataclass
class _StorePart:
    job_id: int
    n_keys: int
    ctx: Any


@dataclass
class _Job:
    load: bool
    keys: list[bytes]
    ctx: Any
    first_pos: int = 0
    store_parts: Optional[list[_StorePart]] = None


@dataclass
class _PendingStore:
    job_id: int
    keys: list[bytes]
    slots: list[int]
    pos: list[int]
    parents: list[bytes]
    cls: str
    ctx: Any
    submitted_at: float


def _norm_failure(value: Any) -> int:
    if isinstance(value, bool):
        return FAIL_OK if value else FAIL_TRANSIENT
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        return _FAILURE_CODE.get(value.strip().lower(), FAIL_TRANSIENT)
    return FAIL_TRANSIENT


_STORE_FAIL = frozenset({
    FAIL_NOT_FOUND, FAIL_CORRUPT, FAIL_TRANSIENT, FAIL_LOCAL, FAIL_CONFIG,
})
_STORE_CLEAN = frozenset({"ok", "skipped", "cancelled", "queue_expired"})
_CONTRACT_BROKEN_REPORTED = False


def _store_success(outcome: str, codes: tuple[int, ...] | list[int]) -> bool:
    return outcome in _STORE_CLEAN or not any(x in _STORE_FAIL for x in codes)


_TRUE_ENV_VALUES = frozenset({"1", "true", "on"})


def _parse_off_thread_env(value: Optional[str]) -> bool:
    """Parse KVS3_OFF_THREAD_POLLING (1/true/on, case-insensitive; else off)."""
    return value is not None and value.strip().lower() in _TRUE_ENV_VALUES


def _off_thread_polling_default() -> bool:
    return _parse_off_thread_env(os.environ.get("KVS3_OFF_THREAD_POLLING"))


class RustFSKVTier(SecondaryTierManager):
    medium: ClassVar[Any] = Medium.STORAGE
    tolerates_off_thread_polling: ClassVar[bool] = _off_thread_polling_default()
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
            bp = compat.backpressure_config(backpressure_detector)
            if bp is None:
                bp = {
                    "backpressure_cls": "EMABackpressureDetector",
                    "policy_cls": "ThrottledDropPolicy",
                    "high_water_s": compat.DEFAULT_HIGH_WATER_S,
                    "low_water_s": compat.DEFAULT_LOW_WATER_S,
                }
            full["backpressure"] = bp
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
        self._cfg.tokens_per_chunk = compat.spec_tokens_per_chunk(offloading_spec)
        groups = compat.spec_groups(offloading_spec)
        self._cfg.sliding_groups = compat.spec_sliding_groups(offloading_spec)
        self._cfg.tp_size = compat.spec_tp_size(offloading_spec)
        self._cfg.mla_single_copy = compat.spec_mla_single_copy(offloading_spec)
        if not self._cfg.instance_id:
            self._cfg.instance_id = compat.spec_instance_id(offloading_spec)
        cfg_obj = getattr(offloading_spec, "config", None)
        cache = getattr(cfg_obj, "cache", None)
        tph = int(getattr(cache, "tokens_per_hash", 0) or 0) or self._cfg.tokens_per_chunk
        bpc = int(getattr(offloading_spec, "blocks_per_chunk", 0) or 0) or 1
        self._miss_only = bool((len(groups) > 1 or self._cfg.sliding_groups) and not self._cfg.allow_hybrid)
        self._probe_group = 0
        for g in groups:
            if getattr(g, "sliding_window_size_in_chunks", None) is None:
                gid = g.get("group_id", 0) if isinstance(g, dict) else getattr(g, "group_id", 0)
                self._probe_group = int(gid)
                break
        if self._miss_only:
            logger.warning(
                "kvs3: multi-group/sliding model detected; running miss-only unless allow_hybrid=true"
            )
        logger.info(
            "RustFSKVTier layout tokens_per_chunk=%s tokens_per_hash=%s blocks_per_chunk=%s "
            "tp_size=%s mla_single_copy=%s row_bytes=%s instance_id=%s miss_only=%s",
            self._cfg.tokens_per_chunk, tph, bpc, self._cfg.tp_size,
            str(self._cfg.mla_single_copy).lower(), row_bytes, self._cfg.instance_id, self._miss_only,
        )
        self._ns = Namespace.build(offloading_spec, self._cfg)
        self._metrics = Metrics()
        for note in self._cfg.notes:
            if note.kind == "unknown":
                self._metrics.inc("config_unknown_total")
            elif note.kind == "clamped":
                self._metrics.inc("config_clamped_total")
            logger.info(
                "event=config_note kind=%s path=%s detail=%s",
                note.kind, note.path, note.detail,
            )
        for unsafe in ("segment_v1_unsafe", "rdma_unsafe", "prefetch_unsafe",
                       "fenced_unversioned_unsafe"):
            if getattr(self._cfg.features, unsafe):
                logger.warning("event=unsafe_feature_enabled feature=%s", unsafe)
        self._verify_fail_reported: dict[str, float] = {}
        self._eng = _native.Engine(self._cfg.to_json(), self._ns.to_json(), row_bytes)
        self._weights: Optional[WeightsVerifier] = None
        fp_mode = self._cfg.features.fp_verify
        if fp_mode == "off":
            self._metrics.set_gauge("weights_state", None, 4.0)
        else:
            self._weights = WeightsVerifier(
                self._eng,
                self._cfg.namespace.model_fp,
                model_name_from_spec(offloading_spec),
                extras=self._cfg.features.fp_extras,
                mode=fp_mode,
                weights_dir=self._cfg.features.weights_dir,
                metrics=self._metrics,
            )
            self._weights.start()
        self._req: dict[str, ReqState] = {}
        self._prefetched: dict[str, set[bytes]] = {}
        self._jobs: dict[int, _Job] = {}
        self._pending_stores: dict[str, list[_PendingStore]] = {}
        self._synth_next = 1 << 60
        self._done: list[JobResult] = []
        self._rel: dict[int, threading.Event] = {}
        self._nh_checked = False
        self._closed = False
        self._reported_ns_id: Optional[str] = None
        self._denial_label = "not_ready"
        self._denial_label_at = 0.0
        self._read = ReadPolicy(self._cfg, self._eng)
        self._write = WritePolicy(self._cfg, self._eng, self._metrics)
        kv_events = getattr(offloading_spec, "kv_events_config", None)
        ev = bool(enable_kv_events and getattr(kv_events, "enable_kv_cache_events", False))
        self._events: Optional[list[Any]] = [] if ev else None
        self._metrics.set_gauge("miss_only", None, 1.0 if self._miss_only else 0.0)
        registry.set_tier(self)
        if not compat.HAS_BG_INIT_HOOK or not getattr(offloading_spec, "async_init", False):
            self.start_background_init()

    @property
    def ns_id(self) -> str:
        return self._current_ns_id()

    def _current_ns_id(self) -> str:
        cur_fn = getattr(self._eng, "current_ns_id", None)
        if cur_fn is not None:
            cur = cur_fn()
            if cur:
                return str(cur)
        return self._ns.ns_id

    def _note_ns(self) -> None:
        cur = self._current_ns_id()
        if cur != self._reported_ns_id:
            self._reported_ns_id = cur
            logger.info("kvs3 tier active ns_id=%s", cur)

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
        if self._miss_only:
            st.store_enabled = False
        self._req[ctx.req_id] = st
        self._prefetched[ctx.req_id] = set()
        policy = OffloadPolicy.REQUEST_LEVEL if st.persist else OffloadPolicy.CHUNK_LEVEL
        return SecondaryTierRequestContext(
            receives_stores=bool(st.store_enabled and self._can_write()),
            policy=policy,
        )

    def _ready_denial_label(self) -> str:
        now = time.monotonic()
        if self._denial_label_at and now - self._denial_label_at < 0.05:
            return self._denial_label
        stats = self._eng.stats() or {}
        if stats.get("breaker_state", 0) != 0:
            label = "breaker"
        elif stats.get("fenced"):
            label = "fenced"
        else:
            label = "not_ready"
        self._denial_label = label
        self._denial_label_at = now
        return label

    def lookup(self, key, ctx):
        st = self._req.get(ctx.req_id)
        if not self._can_read():
            self._metrics.inc("lookup_decisions_total", {"decision": "not_ready"})
            return LookupResult.MISS
        if self._miss_only:
            self._metrics.inc("lookup_decisions_total", {"decision": "miss_only"})
            return LookupResult.MISS
        if st is None or not st.load_enabled or not self._eng.read_ready():
            self._metrics.inc("lookup_decisions_total", {"decision": self._ready_denial_label()})
            return LookupResult.MISS
        pos = ctx.get_offload_key_position(key) or 0
        d = st.decided.get(key)
        rechecked_absent = False
        probe = getattr(self._eng, "lookup_probe", None)
        if d:
            if probe is not None:
                absent = bool(int(probe(key)) & 2)
            else:
                absent = bool(self._eng.is_absent(key))
            if absent:
                d = None
                rechecked_absent = True
                self._metrics.inc("lookup_decisions_total", {"decision": "absent"})
        if d is None:
            if st.cut_pos is not None and pos >= st.cut_pos:
                d = False
            elif rechecked_absent:
                d = False
            else:
                if st.present_batch is None:
                    ordered = st.prefix_info(ctx, self._cfg)[0]
                    flags = packed.present_flags(self._eng, list(ordered))
                    st.present_batch = dict(zip(ordered, flags))
                present = st.present_batch.get(key)
                if present is None:
                    present = bool(self._eng.maybe_present(key))
                if not present:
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
            # A tentative (claimed, not yet published) key returns RETRY
            # without caching MISS/cut_pos/frontier so a later publish can HIT.
            if not d and probe is not None and int(probe(key)) & 8:
                st.present_batch = None
                self._metrics.inc("lookup_decisions_total", {"decision": "tentative"})
                return LookupResult.RETRY
            st.decided[key] = d
            if not d:
                st.cut_pos = pos if st.cut_pos is None else min(st.cut_pos, pos)
                self._write.note_frontier(st, key, pos)
        elif d is False:
            # A key previously cached MISS may have been claimed meanwhile;
            # drop the stale decision so the next lookup observes tentative
            # (RETRY) or the published object (HIT).
            if probe is not None and int(probe(key)) & 8:
                st.decided.pop(key, None)
                st.cut_pos = None
                st.present_batch = None
                self._metrics.inc("lookup_decisions_total", {"decision": "tentative"})
                return LookupResult.RETRY
        if d:
            self._maybe_prefetch(st, ctx, key)
        return LookupResult.HIT if d else LookupResult.MISS

    def _maybe_prefetch(self, st: ReqState, ctx: Any, key: bytes) -> None:
        """Submit a bounded lookahead prefetch for keys after a lookup HIT.

        Lookup happens without a vLLM-assigned primary slot, so this must never
        call submit_load (writing primary memory without a slot would corrupt
        vLLM state). When the native engine exposes submit_prefetch(), it only
        asks the engine to warm its internal scratch prefetch cache; the real
        load still happens later via submit_load once vLLM assigns chunk_ids.
        Older engines without submit_prefetch safely skip the hint.
        """
        window = self._cfg.read_policy.prefetch_window
        if window <= 0:
            return
        ordered, _pos, prev_map, index_map = st.prefix_info(ctx, self._cfg)
        idx = index_map.get(key)
        if idx is None:
            return
        prefetched = self._prefetched.setdefault(ctx.req_id, set())
        next_keys = [
            k for k in ordered[idx + 1: idx + 1 + window]
            if k not in prefetched
        ]
        if not next_keys:
            return
        submit = getattr(self._eng, "submit_prefetch", None)
        if submit is None:
            return
        parents = [prev_map.get(k, b"") for k in next_keys]
        keys_blob, key_offsets = packed.encode_keys(next_keys)
        parents_blob, parent_offsets = packed.encode_keys(parents)
        submit(st.req_id, keys_blob, key_offsets, parents_blob, parent_offsets)
        prefetched.update(next_keys)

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
            _ordered, pos_map, prev_map, _index = st.prefix_info(ctx, self._cfg)
            positions = []
            for k in keys:
                p = pos_map.get(k)
                if p is None:
                    p = ctx.get_offload_key_position(k) or 0
                positions.append(p)
            parents = [prev_map.get(k, b"") for k in keys]
        else:
            positions = [ctx.get_offload_key_position(k) or 0 for k in keys]
            parents = self._ns.parents(ctx, keys)
        prio = st.remaining_bytes if st is not None else len(keys) * self._cfg.row_bytes
        self._jobs[job.job_id] = _Job(load=True, keys=keys, ctx=ctx, first_pos=first_pos)
        slots = [int(c) for c in job.chunk_ids]
        if hasattr(self._eng, "submit_get_packed"):
            keys_blob, key_offsets = packed.encode_keys(keys)
            parents_blob, parent_offsets = packed.encode_keys(parents)
            self._eng.submit_get_packed(
                job.job_id, slots, keys_blob, key_offsets, positions,
                parents_blob, parent_offsets, prio, deadline,
            )
        else:
            self._eng.submit_get(job.job_id, slots, keys, positions, parents, prio, deadline)
        self._metrics.set_gauge("inflight", {"op": "get"}, self._count_inflight(True))

    def _segment_coalesce_enabled(self) -> bool:
        return self._cfg.io.segment_max_chunks >= 2 and self._cfg.rdma.mode == "http"

    def _next_synth_id(self) -> int:
        while self._synth_next in self._jobs:
            self._synth_next += 1
        sid = self._synth_next
        self._synth_next += 1
        return sid

    @staticmethod
    def _pending_meta(bucket: list[_PendingStore]) -> str:
        items = []
        for p in bucket:
            for key, pos, parent in zip(p.keys, p.pos, p.parents):
                items.append({
                    "key": key_to_kid(key),
                    "pos": pos,
                    "parent": key_to_kid(parent) if parent else "-",
                    "class": p.cls,
                })
        return json.dumps(items)

    def _note_contract_break(self, type_name: str) -> None:
        global _CONTRACT_BROKEN_REPORTED
        if not _CONTRACT_BROKEN_REPORTED:
            _CONTRACT_BROKEN_REPORTED = True
            logger.warning("event=ffi_contract_broken type=%s", type_name)

    def _codes(self, c: Any) -> tuple[int, ...]:
        raw = getattr(c, "failures", ())
        if type(raw) is not tuple or any(type(x) is not int for x in raw):
            self._note_contract_break(type(raw).__name__)
            try:
                raw = tuple(int(x) for x in raw)
            except (TypeError, ValueError):
                ok = getattr(c, "ok", ()) or ()
                raw = tuple(FAIL_OK if b else FAIL_TRANSIENT for b in ok)
        return raw

    def _record_store_result(self, out, job_id, ok, codes, ctx, outcome, total_s,
                             service_s, queue_s, finished_at, transfer_bytes) -> None:
        success = _store_success(outcome, codes)
        skipped = (any(code in (FAIL_SKIPPED, FAIL_CANCELLED) for code in codes)
                   or outcome in ("skipped", "cancelled", "queue_expired"))
        result = "failed" if not success else ("skipped" if skipped else "ok")
        self._metrics.inc("store_jobs_total", {"result": result})
        if ok and self._events is not None:
            self._events.append(compat.stored_event(ok, self.medium, self.locality, ctx))
        out.append(compat.job_result(
            job_id=job_id,
            success=success,
            transfer_time=service_s,
            transfer_bytes=transfer_bytes,
            finished_at=finished_at,
        ))
        self._metrics.inc("bytes_total", {"op": "put"}, transfer_bytes)
        self._metrics.observe("request_seconds", {"op": "put"}, total_s)
        self._metrics.observe("queue_seconds", {"op": "put"}, queue_s)
        self._metrics.observe("service_seconds", {"op": "put"}, service_s)

    def _flush_bucket(self, cls: str) -> None:
        bucket = self._pending_stores.pop(cls)
        keys = [k for p in bucket for k in p.keys]
        slots = [s for p in bucket for s in p.slots]
        pos = [v for p in bucket for v in p.pos]
        parents = [v for p in bucket for v in p.parents]
        parts = [_StorePart(p.job_id, len(p.keys), p.ctx) for p in bucket]
        job_id = self._next_synth_id()
        self._jobs[job_id] = _Job(
            load=False, keys=keys, ctx=bucket[0].ctx, store_parts=parts,
        )
        try:
            if hasattr(self._eng, "submit_put_typed"):
                self._eng.submit_put_typed(
                    job_id, slots, keys, pos, parents, cls
                )
            else:
                self._eng.submit_put(job_id, slots, keys, self._pending_meta(bucket))
        except Exception:  # noqa: BLE001
            logger.exception("kvs3 tier: synthetic store submit failed")
            self._jobs.pop(job_id, None)
            for part in parts:
                self._record_store_result(
                    self._done, part.job_id, [], (FAIL_TRANSIENT,), part.ctx,
                    "error", 0.0, 0.0, 0.0, None, 0,
                )
        self._metrics.set_gauge("inflight", {"op": "put"}, self._count_inflight(False))

    def _flush_due_stores(self) -> None:
        if not self._pending_stores:
            return
        now = time.monotonic()
        max_chunks = self._cfg.io.segment_max_chunks
        for cls in list(self._pending_stores):
            bucket = self._pending_stores[cls]
            total = sum(len(p.keys) for p in bucket)
            if total >= max_chunks or now - bucket[0].submitted_at >= SEGMENT_COALESCE_S:
                self._flush_bucket(cls)

    def submit_store(self, job):
        st = self._req.get(job.req_context.req_id)
        if self._miss_only:
            self._done.append(compat.job_result(job_id=job.job_id, success=True, transfer_bytes=0))
            return
        plan = self._write.plan(job, st)
        keys = plan.keys
        if not keys:
            self._done.append(compat.job_result(job_id=job.job_id, success=True, transfer_bytes=0))
            return
        if self._segment_coalesce_enabled() and len(keys) == 1:
            bucket = self._pending_stores.setdefault(plan.cls, [])
            bucket.append(_PendingStore(
                job_id=job.job_id,
                keys=list(keys),
                slots=[int(c) for c in plan.chunk_ids],
                pos=list(plan.pos),
                parents=list(plan.parents),
                cls=plan.cls,
                ctx=job.req_context,
                submitted_at=time.monotonic(),
            ))
            total = sum(len(p.keys) for p in bucket)
            if total >= self._cfg.io.segment_max_chunks:
                self._flush_bucket(plan.cls)
            return
        self._jobs[job.job_id] = _Job(load=False, keys=keys, ctx=job.req_context)
        slots = [int(c) for c in plan.chunk_ids]
        if hasattr(self._eng, "submit_put_typed"):
            self._eng.submit_put_typed(
                job.job_id, slots, keys, plan.pos, plan.parents, plan.cls
            )
        else:
            self._eng.submit_put(job.job_id, slots, keys, plan.meta)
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
        self._flush_due_stores()
        self._note_ns()
        for t in self._eng.released_tokens():
            ev = self._rel.pop(t, None)
            if ev is not None:
                ev.set()
        out, self._done = self._done, []
        for c in self._eng.poll():
            j = self._jobs.pop(c.job_id, None)
            if j is None:
                logger.warning("kvs3 tier: ignoring completion for unknown/duplicate job %s", c.job_id)
                continue
            c_ok = c.ok
            outcome = str(getattr(c, "outcome", "") or "").strip().lower()
            if not outcome:
                outcome = "ok" if all(c_ok) else ("partial" if any(c_ok) else "error")
            total_s = float(c.seconds)
            service_raw = getattr(c, "service_seconds", None)
            service_s = float(service_raw) if service_raw is not None else total_s
            queue_s = float(getattr(c, "queue_seconds", 0.0) or 0.0)
            finished_at = getattr(c, "finished_at", None)
            op = "get" if j.load else "put"
            if j.load:
                self._metrics.inc("load_outcome_total", {"outcome": outcome})
                deadline_hit = outcome in ("queue_expired", "transfer_timeout")
                if deadline_hit:
                    self._metrics.inc("load_deadline_total")
                if outcome == "ok":
                    codes: tuple[int, ...] = ()
                    good: tuple[bytes, ...] = ()
                    bad: list[bytes] = []
                    rel = None
                else:
                    codes = self._codes(c)
                    if len(codes) < len(j.keys):
                        codes = codes + (FAIL_TRANSIENT,) * (len(j.keys) - len(codes))
                    good = tuple(k for k, x in zip(j.keys, codes) if x == FAIL_OK)
                    bad = [k for k, x in zip(j.keys, codes) if x != FAIL_OK]
                    if bad:
                        self._on_load_failed(j.ctx, bad)
                        if good:
                            self._metrics.inc("partial_keys_total")
                    rel = self._release_event(c) if bad else None
                for code in codes:
                    if code != FAIL_OK:
                        self._metrics.inc(
                            "load_failure_total",
                            {"reason": _FAILURE_REASON.get(code, "unknown")},
                        )
                out.append(compat.job_result(
                    job_id=c.job_id,
                    success=outcome == "ok",
                    successful_keys=good if (outcome != "ok" and good) else None,
                    transfer_time=service_s,
                    transfer_bytes=c.bytes,
                    finished_at=finished_at,
                    deferred_release=rel,
                ))
                tpc = self._cfg.tokens_per_chunk
                L = len(j.keys) * tpc
                cpos = max(0, j.first_pos - tpc)
                self._read.observe_load(total_s, self._read.t_rec(L, cpos),
                                        truncated=deadline_hit)
                self._metrics.set_gauge(
                    "gamma", None, self._read.maybe_adjust_gamma(time.monotonic())
                )
                self._metrics.inc("bytes_total", {"op": "get"}, c.bytes)
                self._metrics.observe("request_seconds", {"op": "get"}, total_s)
                self._metrics.observe("queue_seconds", {"op": "get"}, queue_s)
                self._metrics.observe("service_seconds", {"op": "get"}, service_s)
            elif j.store_parts is not None:
                codes = self._codes(c)
                off = 0
                for part in j.store_parts:
                    end = off + part.n_keys
                    part_ok = [k for k, b in zip(j.keys[off:end], c_ok[off:end]) if b]
                    part_codes = codes[off:end]
                    self._record_store_result(
                        out, part.job_id, part_ok, part_codes, part.ctx,
                        outcome, total_s, service_s, queue_s, finished_at,
                        len(part_ok) * self._cfg.row_bytes,
                    )
                    off = end
            else:
                codes = self._codes(c)
                bad_now = [k for k, x in zip(j.keys, codes) if x != FAIL_OK]
                ok = [k for k, x in zip(j.keys, codes) if x == FAIL_OK]
                if not bad_now and not ok:
                    ok = [k for k, b in zip(j.keys, c_ok) if b]
                self._record_store_result(
                    out, c.job_id, ok, codes, j.ctx, outcome, total_s, service_s,
                    queue_s, finished_at, c.bytes,
                )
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
        self._flush_due_stores()
        return bool(self._jobs or self._done or self._rel or self._pending_stores)

    def drain_jobs(self):
        for cls in list(self._pending_stores):
            self._flush_bucket(cls)
        self._eng.drain(cancel_queued=True)
        self._eng.await_releases()
        for ev in self._rel.values():
            ev.set()
        self._rel.clear()
        if self._cfg.namespace.weights_epoch == "fenced":
            self._eng.fence()
        elif self._weights is not None:
            self._weights.on_drain()

    def on_request_finished(self, ctx):
        self._req.pop(ctx.req_id, None)
        self._prefetched.pop(ctx.req_id, None)
        clear = getattr(self._eng, "clear_prefetch", None)
        if clear is not None:
            clear(ctx.req_id)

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
        if self._weights is not None:
            self._weights.stop()
        try:
            self._eng.close()
        except BaseException:  # noqa: BLE001 - native close must not crash process teardown
            logger.exception("kvs3 tier: engine close raised")
        v = getattr(self, "_primary_view", None)
        if v is not None:
            self._primary_view = None
            v.release()
        registry.clear()

    @classmethod
    def build_metric_definitions(cls, extra_config=None):
        return vllm_metric_definitions(extra_config)

    def _fill_python_stats(self, eng_stats: dict) -> None:
        if "miss_only" not in eng_stats:
            eng_stats["miss_only"] = 1.0 if self._miss_only else 0.0
        if "ready" not in eng_stats:
            eng_stats["ready"] = 1.0 if self._eng.read_ready() else 0.0
        if "read_enabled" not in eng_stats:
            eng_stats["read_enabled"] = 1.0 if self._eng.read_ready() else 0.0
        if "write_enabled" not in eng_stats:
            eng_stats["write_enabled"] = 1.0 if self._eng.write_ready() else 0.0

    def get_stats(self):
        eng_stats = self._eng.stats() or {}
        for k in list(eng_stats):
            if k.startswith("verify_fail:"):
                cur = float(eng_stats[k])
                prev = self._verify_fail_reported.get(k, 0.0)
                self._verify_fail_reported[k] = cur
                eng_stats[k] = max(0.0, cur - prev)
        self._fill_python_stats(eng_stats)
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
            "ns_id": self._current_ns_id(),
            "bucket": self._cfg.bucket,
            "endpoints": len(self._cfg.endpoints),
            "weights_epoch": self._cfg.namespace.weights_epoch,
        }

    def likely_cold_hit(self, block_hashes, num_prompt_tokens) -> bool:
        if self._miss_only or not self._eng.read_ready():
            return False
        if num_prompt_tokens < self._cfg.read_policy.min_load_tokens:
            return False
        if not block_hashes:
            return False
        hpc = max(1, int(self._cfg.tokens_per_chunk) // 32)
        if len(block_hashes) < hpc:
            return False
        first = block_hashes[hpc - 1]
        if not isinstance(first, (bytes, bytearray, memoryview)) or len(first) < 32:
            return False
        key = bytes(first[:32]) + int(self._probe_group).to_bytes(4, "big")
        return bool(self._eng.maybe_present(key))
