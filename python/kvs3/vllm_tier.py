"""RustFSKVTier: vLLM SecondaryTierManager backed by the kvs3 Rust engine."""
from __future__ import annotations

import ctypes
import json
import logging
import os
import struct
import sys
import threading
import time
from dataclasses import dataclass, field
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

from . import __version__, _native, compat, identity, obslog, packed, registry
from .config import TierConfig
from .features import Note
from .hints import HintKeys, ReplayTable
from .metrics import (
    Emitter, Metrics, delta_engine_stats, make_connector_stats,
    vllm_metric_definitions,
)
from .namespace import Namespace, group_parent_map, key_to_kid
from .policies import Plan, ReadPolicy, WritePolicy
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
_TENTATIVE_MISS = object()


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
    pred_s: float = 0.0
    load_idx: int = -1
    load_len: int = 0
    positions: list[int] = field(default_factory=list)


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
        if hasattr(locality, "value"):
            locality = locality.value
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
        base_kwargs = compat.base_init_kwargs(
            primary_kv_view, parent_ctx,
            locality=locality, enable_kv_events=enable_kv_events,
        )
        if parent_ctx is not None and "primary_kv_view" not in base_kwargs:
            import inspect as _inspect
            try:
                if "primary_kv_view" in _inspect.signature(
                        SecondaryTierManager.__init__).parameters:
                    base_kwargs["primary_kv_view"] = primary_kv_view
            except (TypeError, ValueError):
                pass
        super().__init__(
            offloading_spec,
            tier_type=tier_type,
            backpressure_detector=backpressure_detector,
            access_mode=access_mode,
            **base_kwargs,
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
        requested_id = self._cfg.instance_id
        final_id = compat.spec_instance_id(offloading_spec, requested_id)
        if final_id != requested_id:
            if requested_id:
                self._cfg.notes.append(Note(
                    "clamped", "instance_id", f"{requested_id!r} -> {final_id!r}",
                ))
            self._cfg.instance_id = final_id
        self._boot_id = identity.boot_id()
        self._inst16 = identity.inst16(self._cfg.instance_id)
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
        obslog.install_logging(log_level=self._cfg.features.log_level)
        obslog.log_event(
            logger, "engine_start", logging.INFO,
            msg=(f"event=instance_identity instance_id={self._cfg.instance_id} "
                 f"boot_id={self._boot_id} inst16={self._inst16}"),
            kv={"instance_id": self._cfg.instance_id, "boot_id": self._boot_id,
                "inst16": self._inst16},
        )
        obslog.log_event(
            logger, "tier_layout", logging.INFO,
            msg=(
                f"RustFSKVTier layout tokens_per_chunk={self._cfg.tokens_per_chunk} "
                f"tokens_per_hash={tph} blocks_per_chunk={bpc} "
                f"tp_size={self._cfg.tp_size} "
                f"mla_single_copy={str(self._cfg.mla_single_copy).lower()} "
                f"row_bytes={row_bytes} instance_id={self._cfg.instance_id} "
                f"miss_only={self._miss_only}"
            ),
            kv={"tokens_per_chunk": self._cfg.tokens_per_chunk,
                "tokens_per_hash": tph, "blocks_per_chunk": bpc,
                "tp_size": self._cfg.tp_size,
                "mla_single_copy": bool(self._cfg.mla_single_copy),
                "row_bytes": row_bytes, "instance_id": self._cfg.instance_id,
                "miss_only": bool(self._miss_only)},
        )
        self._ns = Namespace.build(offloading_spec, self._cfg)
        self._metrics = Metrics()
        build_id = getattr(_native, "__build_id__", "")
        if callable(build_id):
            build_id = build_id()
        self._metrics.set_gauge(
            "build_info", {"build_id": str(build_id or ""), "version": str(__version__)}, 1.0)
        for note in self._cfg.notes:
            if note.kind == "unknown":
                self._metrics.inc("config_unknown_total")
            elif note.kind == "clamped":
                self._metrics.inc("config_clamped_total")
            obslog.log_event(
                logger, "config_note", logging.INFO,
                msg=f"event=config_note kind={note.kind} path={note.path} detail={note.detail}",
                kv={"kind": note.kind, "path": note.path, "detail": note.detail},
            )
        for unsafe in ("segment_v1_unsafe", "rdma_unsafe",
                       "fenced_unversioned_unsafe"):
            if getattr(self._cfg.features, unsafe):
                obslog.log_event(
                    logger, "unsafe_feature_enabled", logging.WARNING,
                    msg=f"event=unsafe_feature_enabled feature={unsafe}",
                    kv={"feature": unsafe},
                )
        self._stats_baseline_engine: Any = None
        self._stats_baseline: dict[str, float] = {}
        self._api = compat.API
        self._pushes_keys = bool(getattr(self._api, "PUSHES_KEYS", False))
        if self._api is None:
            self._miss_only = True
            logger.error(
                "kvs3: no supported vLLM key-source API found; running miss-only"
            )
        self._eng = _native.Engine(self._cfg.to_json(), self._ns.to_json(), row_bytes)
        self._admission_v2 = (
            self._cfg.features.admission_bw == "v2"
            and hasattr(self._eng, "admission_probe")
        )
        if self._cfg.features.admission_bw == "v2" and not self._admission_v2:
            self._metrics.inc("config_clamped_total")
            logger.info(
                "event=config_note kind=clamped path=features.admission_bw detail=%s",
                "'v2' -> 'v1' (engine lacks admission_probe)",
            )
        self._wait_cap = float(self._cfg.features.tentative_wait_ms) / 1000.0
        self._clock = time.monotonic
        self._step = 0
        self._unsub: dict[str, int] = {}
        self._unsub_total = 0
        self._step_ema = 0.0
        self._last_step_at = 0.0
        self._inflight_get = 0
        self._inflight_put = 0
        self._timing = False
        self._timing_countdown = 0
        self._method_acc = [0.0] * 6
        self._hint_keys: Optional[HintKeys] = None
        if self._cfg.gateway_hmac_key_file or os.environ.get("KVS3_GATEWAY_HMAC_KEY"):
            self._hint_keys = HintKeys(self._cfg.gateway_hmac_key_file, self._metrics)
        self._replay = ReplayTable()
        self._weights: Optional[WeightsVerifier] = None
        fp_mode = self._cfg.features.fp_verify
        if fp_mode == "off":
            self._metrics.set_gauge("weights_state", None, 4.0)
        else:
            if self._cfg.namespace.weights_epoch == "fenced" and fp_mode == "on":
                fp_mode = "strict"
            self._weights = WeightsVerifier(
                self._eng,
                self._cfg.namespace.model_fp,
                model_name_from_spec(offloading_spec),
                extras=self._cfg.features.fp_extras,
                mode=fp_mode,
                weights_dir=self._cfg.features.weights_dir,
                metrics=self._metrics,
                weights_version_file=self._cfg.namespace.weights_version_file,
                instance_id=self._cfg.instance_id,
                boot_id=self._boot_id,
            )
            self._weights.start()
        self._req: dict[str, ReqState] = {}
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
        self._emitter: Optional[Emitter] = None
        self._next_emit = 0.0
        self._read = ReadPolicy(self._cfg, self._eng, self._clock)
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
        return self._timed(4, self._on_new_request, ctx)

    def _on_new_request(self, ctx):
        if not self._nh_checked:
            self._nh_checked = True
            self._eng.verify_nonehash(compat.none_hash())
        st = ReqState.parse(
            ctx, self._cfg, self._metrics,
            hint_keys=self._hint_keys, replay=self._replay,
        )
        if self._miss_only:
            st.store_enabled = False
        self._req[ctx.req_id] = st
        if not self._pushes_keys and not getattr(self._api, "PUSHES_KEYS", False) and self._api is not None:
            st.sync_chain(ctx, self._cfg)
        policy = OffloadPolicy.REQUEST_LEVEL if st.persist else OffloadPolicy.CHUNK_LEVEL
        return SecondaryTierRequestContext(
            receives_stores=bool(st.store_enabled and self._can_write()),
            policy=policy,
        )

    def _ready_denial_label(self) -> str:
        now = time.monotonic()
        if self._denial_label_at and now - self._denial_label_at < 0.05:
            return self._denial_label
        stats_fn = getattr(self._eng, "stats", None)
        stats = (stats_fn() if stats_fn is not None else None) or {}
        if stats.get("breaker_state", 0) != 0:
            label = "breaker"
        elif stats.get("fenced"):
            label = "fenced"
        else:
            label = "not_ready"
        self._denial_label = label
        self._denial_label_at = now
        return label

    # -- scheduler-step bookkeeping (DP-09/DP-10/EN-14) -----------------
    def on_schedule_end(self, context=None):
        now = self._clock()
        if self._last_step_at:
            dt = now - self._last_step_at
            if 0.0 < dt <= 1.0:
                if self._step_ema == 0.0:
                    self._step_ema = dt
                else:
                    self._step_ema += 0.1 * (dt - self._step_ema)
        self._last_step_at = now
        self._step += 1
        self._unsub.clear()
        self._unsub_total = 0
        if self._timing:
            names = ("lookup", "submit_load", "submit_store",
                     "get_finished_jobs", "on_new_request", "get_stats")
            for i, name in enumerate(names):
                self._metrics.observe("method_seconds", {"method": name}, self._method_acc[i])
            self._method_acc = [0.0] * 6
            self._timing = False
            self._timing_countdown = 7
        else:
            self._timing_countdown -= 1
            if self._timing_countdown <= 0:
                self._timing = True

    def _timed(self, idx, fn, *args):
        if not self._timing:
            return fn(*args)
        t0 = time.perf_counter()
        try:
            return fn(*args)
        finally:
            self._method_acc[idx] += time.perf_counter() - t0

    def _count_unready(self, flags: int) -> None:
        if flags & 16:
            label = "draining"
        else:
            label = self._ready_denial_label()
        self._metrics.inc("lookup_decisions_total", {"decision": label})

    def _count_admission(self, st: ReqState, decision: str, reason: str,
                         flags: int, rows: int) -> None:
        p = st.plan
        # read_admission_total is deduplicated per (decision, reason); the hit
        # lookup counter accumulates every newly admitted row interval.
        if not (p.last_admit == decision and p.last_reason == reason):
            p.last_admit, p.last_reason = decision, reason
            self._metrics.inc(
                "read_admission_total",
                {"decision": decision, "reason": reason},
            )
        if decision == "admit":
            self._metrics.inc("lookup_decisions_total", {"decision": "hit"}, float(max(1, rows)))

    def _book(self, st: ReqState, p, i: int, q: float, bw: float) -> None:
        s = (p.hi - i) * self._cfg.row_bytes
        old = self._unsub.get(st.req_id, 0)
        p.q, p.bw = int(q + self._unsub_total - old), bw
        self._unsub[st.req_id] = s
        self._unsub_total += s - old

    def _pause_wait(self, p, now: float) -> None:
        """Pause the wait clock without ending the wait (loads in flight).

        Time spent loading the admitted prefix or waiting on an unrelated
        condition must not be charged to the tentative wait budget.
        """
        if p.waiting and not p.wait_paused:
            if now > p.wait_t0:
                p.wait_used += now - p.wait_t0
            p.wait_t0 = 0.0
            p.wait_paused = True

    def _end_wait(self, st: ReqState, p, now: float, result: str) -> None:
        if p.waiting:
            elapsed = 0.0 if p.wait_paused else max(0.0, now - p.wait_t0)
            waited = p.wait_used + elapsed
            p.wait_used = waited
            p.wait_t0 = 0.0
            p.waiting = False
            p.wait_paused = False
            self._metrics.observe("tentative_wait_seconds", None, waited)
            self._metrics.inc("tentative_total", {"result": result})
            if result == "timeout":
                obslog.log_event(
                    logger, "tentative_timeout", logging.INFO,
                    msg=(f"event=tentative_timeout req16={obslog.req16(st.req_id)} "
                         f"rows={p.hi - p.lo} waited_ms={waited * 1000.0:.1f} eta_ms=-1"),
                    req=obslog.req16(st.req_id),
                    kv={"rows": p.hi - p.lo, "waited_ms": waited * 1000.0, "eta_ms": -1},
                )
        elif result in ("declined", "unknown_eta"):
            if result in p.wait_reported:
                return
            p.wait_reported.add(result)
            self._metrics.inc("tentative_total", {"result": result})

    def _try_wait(self, st: ReqState, p, i: int, hi: int, q: float, bw: float,
                  blob: bytes, offs: bytes, now: float) -> int:
        """Return -1 to wait, otherwise the frontier index to register."""
        if p.wait_over or p.loads:
            self._pause_wait(p, now)
            return hi
        probe = getattr(self._eng, "tentative_probe", None)
        if probe is not None:
            rows, eta_ms = probe(blob, offs, hi)
            rows, eta_ms = int(rows), int(eta_ms)
        else:
            rows, eta_ms = 0, -1
        if self._wait_cap == 0.0:
            return hi + max(rows, 1)
        waited = p.wait_used
        if p.waiting and not p.wait_paused:
            waited += max(0.0, now - p.wait_t0)
        total = hi - i + rows
        tpc = self._cfg.tokens_per_chunk
        L, c = total * tpc, i * tpc
        s = total * self._cfg.row_bytes
        trec = self._read.t_rec(L, c)
        more = max(eta_ms / 1000.0, self._step_ema)
        ok = (
            eta_ms >= 0
            and L >= self._read.cfg.read_policy.min_load_tokens
            and waited + more <= min(0.5 * trec, self._wait_cap)
            and waited + more + self._read.eta(s, q + self._unsub_total, bw, now)
            <= self._read.gamma * trec
        )
        if not ok:
            self._end_wait(
                st, p, now,
                "timeout" if waited else ("unknown_eta" if eta_ms < 0 else "declined"),
            )
            p.wait_over = waited > 0.0
            return hi if p.wait_over else hi + max(rows, 1)
        if not p.waiting:
            p.waiting = True
            p.wait_paused = False
            p.wait_t0 = now
        elif p.wait_paused:
            p.wait_paused = False
            p.wait_t0 = now
        if p.first_hit_at == 0.0:
            p.first_hit_at = now
        p.retry = hi
        if hi > i:
            p.admit_lo, p.admit_hi, p.hi = i, hi, hi
            self._book(st, p, i, q, bw)
        return -1

    def lookup(self, key, ctx):
        if self._timing:
            t0 = time.perf_counter()
            try:
                return self._lookup(key, ctx)
            finally:
                self._method_acc[0] += time.perf_counter() - t0
        return self._lookup(key, ctx)

    def _lookup(self, key, ctx):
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
        pushes = self._pushes_keys or (
            self._api is not compat.API and bool(getattr(self._api, "PUSHES_KEYS", False)))
        if pushes:
            if not st.chain_synced:
                return self._discover(key, ctx, st)
        else:
            # Cheap on every lookup; sync detects same-length rewrites too.
            st.sync_chain(ctx, self._cfg)
        if self._admission_v2:
            i = st.index_of(ctx, key, self._cfg)
            if i is not None:
                return self._lookup_v2(key, ctx, st, i)
        return self._lookup_v1(key, ctx, st)

    def _lookup_v2(self, key, ctx, st: ReqState, i: int):
        p = st.plan
        if p.step != self._step or i < p.lo:
            self._replan(ctx, st, p, i)
        if i < p.hi:
            return LookupResult.HIT
        return LookupResult.RETRY if i == p.retry else LookupResult.MISS

    def _replan(self, ctx, st: ReqState, p, i: int) -> None:
        p.step, p.lo, p.hi, p.retry = self._step, i, i, -1
        now = self._clock()
        inside = p.admit_lo <= i < p.admit_hi
        if i >= p.cut or (p.loads and not inside):
            self._pause_wait(p, now)
            return
        if i == p.deny_idx and now < p.deny_until:
            self._pause_wait(p, now)
            return
        blob, offs = st.packed_bytes(ctx, self._cfg)
        run, q, bw, flags = self._eng.admission_probe(blob, offs, i)
        run, q, bw, flags = int(run), int(q), float(bw), int(flags)
        if not (flags & 1) or (flags & 16):
            self._count_unready(flags)
            self._pause_wait(p, now)
            return
        hi = i + run
        if st.max_load_rows is not None:
            hi = min(hi, i + st.max_load_rows)
        hi = min(hi, p.cut)
        if inside:
            p.hi = min(hi, p.admit_hi)
            self._book(st, p, i, q, bw)
            if p.loads:
                self._pause_wait(p, now)
            return
        v = self._read.decide(hi - i, i, q + self._unsub_total, bw, now)
        if v.ok:
            if p.waiting:
                self._end_wait(st, p, now, "hit")
            p.admit_lo, p.admit_hi, p.hi = i, hi, hi
            self._book(st, p, i, q, bw)
            reason = "explore" if flags & 8 else "hit"
            self._count_admission(st, "admit", reason, flags, hi - i)
            if p.first_hit_at == 0.0:
                p.first_hit_at = now
            if p.hit_c < 0:
                tpc = self._cfg.tokens_per_chunk
                p.hit_c = i * tpc
                p.hit_L = hi * tpc
            if flags & 2 and run > 0 and hi == i + run and not p.loads:
                after = self._try_wait(st, p, i, hi, q, bw, blob, offs, now)
                if after >= 0:
                    ordered = st.prefix_info(ctx, self._cfg)[0]
                    if 0 <= after < len(ordered):
                        self._write.note_frontier_at(st, ctx, after)
            return
        miss = i + run
        if flags & 2 and hi == miss:
            miss = self._try_wait(st, p, i, hi, q, bw, blob, offs, now)
            if miss < 0:
                return
        elif p.waiting:
            self._end_wait(st, p, now, "revoked")
        if hi > i:
            p.deny_idx, p.deny_until = i, now + 0.25
        ordered = st.prefix_info(ctx, self._cfg)[0]
        skip_frontier = bool((flags & 2) and miss == i and (p.loads or self._wait_cap == 0.0))
        if 0 <= miss < len(ordered) and not skip_frontier:
            self._write.note_frontier_at(st, ctx, miss)
        reason = v.reason
        if (flags & 4) and reason == "eta":
            reason = "eta_degraded"
        self._count_admission(st, "deny", reason, flags, 0)
        obslog.log_event(
            logger, "admission_deny", logging.INFO,
            msg=(f"event=admission_deny req16={obslog.req16(st.req_id)} rows={hi - i} "
                 f"q_bytes={int(q + self._unsub_total)} bw={bw:.3f} "
                 f"eta_s={self._read.eta((hi - i) * self._cfg.row_bytes, q + self._unsub_total, bw, now):.6f} "
                 f"t_rec_s={self._read.t_rec((hi - i) * self._cfg.tokens_per_chunk, i * self._cfg.tokens_per_chunk):.6f} "
                 f"bias={self._read.bias.value(now):.3f} flags={flags}"),
            req=obslog.req16(st.req_id),
            kv={"rows": hi - i, "q_bytes": int(q + self._unsub_total), "bw": bw,
                "flags": flags},
        )

    def _v1_tentative(self, key, ctx, st: ReqState, probe):
        if st.v1_step != self._step:
            st.v1_step, st.v1_retry = self._step, False
        if st.v1_retry:
            st.present_batch = None
            return None
        p = st.plan
        ordered, _pos, _prev, index_map = st.prefix_info(ctx, self._cfg)
        i = index_map.get(key, 0)
        blob, offs = st.packed_bytes(ctx, self._cfg)
        q = float(self._eng.inflight_read_bytes())
        bw = float(self._eng.b_share_bytes_per_s())
        now = self._clock()
        miss = self._try_wait(st, p, i, i, q, bw, blob, offs, now)
        if miss < 0:
            st.v1_retry = True
            st.present_batch = None
            self._metrics.inc("lookup_decisions_total", {"decision": "tentative"})
            return LookupResult.RETRY
        st.present_batch = None
        if 0 <= miss < len(ordered):
            self._write.note_frontier_at(st, ctx, miss)
        return _TENTATIVE_MISS

    def _lookup_v1(self, key, ctx, st: ReqState):
        if st.v1_step == self._step and st.v1_retry:
            # A RETRY already ended this request's scan step: remaining keys
            # return MISS without caching or further FFI probes.
            return LookupResult.MISS
        pos = compat.job_position(None, ctx, key)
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
                    if st.plan.waiting:
                        self._end_wait(st, st.plan, self._clock(), "hit")
                    if st.plan.first_hit_at == 0.0:
                        tpc = self._cfg.tokens_per_chunk
                        st.plan.first_hit_at = self._clock()
                        st.plan.hit_c = max(0, pos - tpc)
                        st.plan.hit_L = pos
                    if st.v1_step != self._step:
                        st.v1_step, st.v1_retry = self._step, False
                    self._metrics.inc("lookup_decisions_total", {"decision": "hit"})
                elif st.plan.waiting and not (probe is not None and int(probe(key)) & 8):
                    self._end_wait(st, st.plan, self._clock(), "revoked")
            if not d and probe is not None and int(probe(key)) & 8:
                res = self._v1_tentative(key, ctx, st, probe)
                if res is None or res is _TENTATIVE_MISS:
                    return LookupResult.MISS
                if res is LookupResult.RETRY:
                    return res
                d = False
            st.decided[key] = d
            if not d:
                st.cut_pos = pos if st.cut_pos is None else min(st.cut_pos, pos)
                self._write.note_frontier(st, key, pos)
        elif d is False:
            if probe is not None and int(probe(key)) & 8:
                res = self._v1_tentative(key, ctx, st, probe)
                if res is None or res is _TENTATIVE_MISS:
                    return LookupResult.MISS
                if res is LookupResult.RETRY:
                    st.decided.pop(key, None)
                    st.cut_pos = None
                    st.present_batch = None
                    return res
        return LookupResult.HIT if d else LookupResult.MISS

    def _discover(self, key, ctx, st: ReqState):
        if st.disc_step != self._step:
            st.disc_step, st.disc_ok = self._step, False
            probe = getattr(self._eng, "admission_probe", None)
            if probe is not None:
                one = struct.pack("<2I", 0, len(key))
                run, q, bw, _flags = probe(bytes(key), one, 0)
                if int(run) > 0 and float(bw) > 0.0:
                    total = (ctx.num_prompt_tokens or 0) // max(1, self._cfg.tokens_per_chunk)
                    rows = self._read.best_rows(total, float(bw), self._clock())
                    st.disc_ok = self._read.decide(
                        rows, total - rows, float(q) + self._unsub_total, float(bw),
                        self._clock(),
                    ).ok
            return LookupResult.HIT if st.disc_ok else LookupResult.MISS
        if not st.disc_ok:
            return LookupResult.MISS
        probe = getattr(self._eng, "lookup_probe", None)
        if probe is None:
            return LookupResult.MISS
        return LookupResult.HIT if (int(probe(key)) & 5) == 1 else LookupResult.MISS

    def on_request_keys(self, keys, positions, ctx):
        st = self._req.get(ctx.req_id)
        if st is None:
            return
        try:
            keys_l = list(keys)
            tpc = max(1, int(self._cfg.tokens_per_chunk))
            pos_map = positions if isinstance(positions, dict) else None
            seq_positions = None
            if pos_map is None and isinstance(positions, (list, tuple)) \
                    and len(positions) == len(keys_l):
                seq_positions = list(positions)
            # Collect aligned main keys by chain index. Unaligned positions
            # (e.g. sub-block offsets) are ignored here just as
            # compat.prefix_keys ignores them, so chain indices always agree
            # with prefix indices and inferred positions.
            entries: dict[int, bytes] = {}
            for i, k in enumerate(keys_l):
                if not isinstance(k, (bytes, bytearray, memoryview)):
                    continue
                kb = bytes(k)
                if len(kb) != 36:
                    continue
                p = None
                if pos_map is not None:
                    p = pos_map.get(k, pos_map.get(kb))
                elif seq_positions is not None:
                    p = seq_positions[i]
                elif hasattr(ctx, "get_offload_key_position"):
                    p = ctx.get_offload_key_position(k)
                if p is None or isinstance(p, bool):
                    continue
                try:
                    p = int(p)
                except (TypeError, ValueError):
                    continue
                if p <= 0 or p % tpc:
                    continue
                idx = p // tpc - 1
                entries[idx] = kb
            ordered: list[bytes] = []
            for idx in sorted(entries):
                if idx != len(ordered):
                    # Gap: only the contiguous prefix starting at index 0 can
                    # be represented without corrupting inferred positions.
                    break
                ordered.append(entries[idx])
            if ordered != st.chain.keys:
                common = 0
                limit = min(len(ordered), len(st.chain.keys))
                while common < limit and ordered[common] == st.chain.keys[common]:
                    common += 1
                st.chain.truncate_at(common)
                if common < len(ordered):
                    if not st.chain.extend(ordered[common:]):
                        st.chain_synced = False
                        return
            st.chain_synced = True
            st.plan = type(st.plan)(loads=st.plan.loads)
            st.disc_step = -1
            st.present_batch = None
        except Exception:  # noqa: BLE001
            st.chain_synced = False
            logger.debug("kvs3: on_request_keys failed", exc_info=True)

    @staticmethod
    def _slots_bytes(chunk_ids) -> bytes:
        vals = [int(c) for c in chunk_ids]
        return struct.pack("<" + "i" * len(vals), *vals)

    def submit_load(self, job):
        return self._timed(1, self._submit_load, job)

    @staticmethod
    def _job_ordered_keys(job) -> list[bytes]:
        posd = getattr(job, "positions", None)
        if not isinstance(posd, dict):
            return []
        pairs: list[tuple[int, bytes]] = []
        for k, raw in posd.items():
            if not isinstance(k, (bytes, bytearray, memoryview)) or isinstance(raw, bool):
                continue
            try:
                pos = int(raw)
            except (TypeError, ValueError):
                continue
            if pos <= 0:
                continue
            kb = bytes(k)
            if len(kb) == 36:
                pairs.append((pos, kb))
        pairs.sort(key=lambda item: item[0])
        out: list[bytes] = []
        seen: set[bytes] = set()
        for _pos, kb in pairs:
            if kb not in seen:
                seen.add(kb)
                out.append(kb)
        return out

    def _submit_load(self, job):
        if not compat.materialize(job):
            self._done.append(compat.job_result(job_id=job.job_id, success=True))
            return
        ctx = job.req_context
        st = self._req.get(ctx.req_id)
        keys = job.keys if type(job.keys) is list else list(job.keys)
        first_pos = compat.job_position(job, ctx, keys[0]) if keys else 0
        deadline = self._read.deadline_s(len(keys), first_pos) if st is not None else self._cfg.deadline_cap_s
        job_prev: dict[bytes, bytes] = {}
        ordered_job = self._job_ordered_keys(job)
        if ordered_job:
            job_prev = group_parent_map(ordered_job, self._cfg.sliding_groups)
        if st is not None:
            st.deadline_s = deadline
            st.remaining_bytes = len(keys) * self._cfg.row_bytes
            st.sync_chain(ctx, self._cfg)
            _ordered, pos_map, prev_map, _index = st.prefix_info(ctx, self._cfg)
            positions = []
            for k in keys:
                p = compat.job_position_or_none(job, ctx, k)
                if p is None:
                    p = pos_map.get(k)
                if p is None:
                    p = 0
                positions.append(p)
            parents = [prev_map.get(k) or job_prev.get(k, b"") for k in keys]
        else:
            positions = [compat.job_position(job, ctx, k) for k in keys]
            if job_prev:
                parents = [job_prev.get(k, b"") for k in keys]
            else:
                parents = self._ns.parents(ctx, keys)
        prio = st.remaining_bytes if st is not None else len(keys) * self._cfg.row_bytes
        jrec = _Job(load=True, keys=keys, ctx=ctx, first_pos=first_pos,
                    positions=list(positions))
        if st is not None:
            p = st.plan
            if p.bw > 0.0:
                S = len(keys) * self._cfg.row_bytes
                jrec.pred_s = (p.q + S) / p.bw + self._cfg.read_policy.t_fixed_s
            # Loading the admitted prefix interrupts a tentative wait: pause
            # the wait clock now so load time is not charged to the budget.
            self._pause_wait(p, self._clock())
            p.loads += 1
            idx = st.index_of(ctx, keys[0], self._cfg) if keys else None
            if idx is not None:
                jrec.load_idx = idx
                jrec.load_len = len(keys)
        self._jobs[job.job_id] = jrec
        slots = list(job.chunk_ids)
        run_api = getattr(self._eng, "submit_get_run", None)
        if (run_api is not None and st is not None and keys):
            ch = st.chain
            lo = ch.index.get(keys[0], -1)
            if lo >= 0 and ch.keys[lo:lo + len(keys)] == keys:
                blob = bytes(memoryview(ch.blob)[lo * 36:(lo + len(keys)) * 36])
                parent0 = ch.keys[lo - 1] if lo else b""
                try:
                    run_api(
                        job.job_id, self._slots_bytes(slots), blob, 36, lo,
                        parent0, prio, deadline,
                    )
                except ValueError:
                    self._jobs.pop(job.job_id, None)
                    st.plan.loads = max(0, st.plan.loads - 1)
                    self._done.append(compat.job_result(
                        job_id=job.job_id, success=False, transfer_bytes=0,
                    ))
                    return
                self._inflight_get += 1
                return
        if hasattr(self._eng, "submit_get_packed"):
            keys_blob, key_offsets = packed.encode_keys(keys)
            parents_blob, parent_offsets = packed.encode_keys(parents)
            self._eng.submit_get_packed(
                job.job_id, slots, keys_blob, key_offsets, positions,
                parents_blob, parent_offsets, prio, deadline,
            )
        else:
            self._eng.submit_get(job.job_id, slots, keys, positions, parents, prio, deadline)
        self._inflight_get += 1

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
            obslog.log_event(
                logger, "ffi_contract_broken", logging.WARNING,
                msg=f"event=ffi_contract_broken type={type_name}",
                kv={"type": type_name},
            )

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
                             service_s, queue_s, finished_at, transfer_bytes,
                             merged: bool = False) -> None:
        success = _store_success(outcome, codes)
        skipped = (any(code in (FAIL_SKIPPED, FAIL_CANCELLED) for code in codes)
                   or outcome in ("skipped", "cancelled", "queue_expired"))
        result = "failed" if not success else ("skipped" if skipped else "ok")
        self._metrics.inc("store_jobs_total", {"result": result})
        if ok and self._events is not None:
            self._events.append(compat.stored_event(ok, self.medium, self.locality, ctx))
        # CS-08: merged segment completions report zero transfer bytes to vLLM
        # (avoiding multiple backpressure samples); real bytes stay in metrics.
        reported_bytes = 0 if merged else transfer_bytes
        out.append(compat.job_result(
            job_id=job_id,
            success=success,
            transfer_time=service_s,
            transfer_bytes=reported_bytes,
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
            self._inflight_put += 1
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
        return self._timed(2, self._submit_store, job)

    def _submit_store(self, job):
        st = self._req.get(job.req_context.req_id)
        if self._miss_only:
            self._done.append(compat.job_result(job_id=job.job_id, success=True, transfer_bytes=0))
            return
        plan: Optional[Plan] = None
        if st is not None and st.chain.keys:
            st.sync_chain(job.req_context, self._cfg)
            in_keys = job.keys if type(job.keys) is list else list(job.keys)
            if in_keys:
                lo = st.chain.index.get(in_keys[0], -1)
                if lo >= 0 and st.chain.keys[lo:lo + len(in_keys)] == in_keys:
                    tpc = max(1, int(self._cfg.tokens_per_chunk))
                    runs = self._write.plan_fast(
                        st, lo, lo + len(in_keys), job.req_context)
                    try:
                        gid = int.from_bytes(st.chain.group, "big")
                    except (TypeError, ValueError):
                        gid = 0
                    skip_parent = gid in self._cfg.sliding_groups
                    fast = Plan()
                    fast.cls = st.cls
                    fast._kid_fn = st.kid
                    chunks = job.chunk_ids
                    for a_idx, b_idx in runs:
                        for idx in range(a_idx, b_idx):
                            fast.keys.append(st.chain.keys[idx])
                            fast.chunk_ids.append(int(chunks[idx - lo]))
                            fast.pos.append((idx + 1) * tpc)
                            if idx == 0 or skip_parent:
                                fast.parents.append(b"")
                            else:
                                fast.parents.append(st.chain.keys[idx - 1])
                    plan = fast
        if plan is None:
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
        run_api = getattr(self._eng, "submit_put_run", None)
        if run_api is not None and st is not None:
            st.sync_chain(job.req_context, self._cfg)
            chain = st.chain
            lo = chain.index.get(keys[0], -1)
            if lo >= 0 and chain.keys[lo:lo + len(keys)] == keys:
                blob = bytes(memoryview(chain.blob)[lo * 36:(lo + len(keys)) * 36])
                parent0 = chain.keys[lo - 1] if lo else b""
                try:
                    run_api(
                        job.job_id, self._slots_bytes(slots), blob, 36, lo,
                        parent0, plan.cls,
                    )
                except ValueError:
                    self._jobs.pop(job.job_id, None)
                    self._done.append(compat.job_result(
                        job_id=job.job_id, success=False, transfer_bytes=0,
                    ))
                    return
                self._inflight_put += 1
                return
        if hasattr(self._eng, "submit_put_typed"):
            self._eng.submit_put_typed(
                job.job_id, slots, keys, plan.pos, plan.parents, plan.cls
            )
        else:
            self._eng.submit_put(job.job_id, slots, keys, plan.meta)
        self._inflight_put += 1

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
        return self._timed(3, self._get_finished_jobs)

    def _get_finished_jobs(self):
        self._flush_due_stores()
        self._note_ns()
        out, self._done = self._done, []
        for c in self._eng.poll():
            j = self._jobs.pop(c.job_id, None)
            if j is None:
                logger.warning("kvs3 tier: ignoring completion for unknown/duplicate job %s", c.job_id)
                continue
            if j.load:
                self._inflight_get = max(0, self._inflight_get - 1)
            else:
                self._inflight_put = max(0, self._inflight_put - 1)
            c_ok = c.ok
            merged = bool(getattr(c, "merged", False))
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
                        if outcome != "cancelled":
                            self._on_load_failed(j.ctx, bad, j.keys, positions=j.positions)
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
                st = self._req.get(j.ctx.req_id)
                if self._admission_v2:
                    self._record_pred_sample(j, outcome, total_s, queue_s, service_s, c)
                else:
                    self._read.observe_load(total_s, self._read.t_rec(L, cpos),
                                            truncated=deadline_hit)
                if st is not None:
                    st.plan.loads = max(0, st.plan.loads - 1)
                    if outcome not in ("cancelled", "skipped", "error") and j.keys:
                        if outcome == "ok":
                            n_ok = len(j.keys)
                        else:
                            codes_now = self._codes(c)
                            n_ok = 0
                            for code in codes_now:
                                if code != FAIL_OK:
                                    break
                                n_ok += 1
                        if j.load_idx >= 0:
                            end_tok = (j.load_idx + n_ok) * tpc
                        else:
                            end_tok = j.first_pos + max(0, n_ok - 1) * tpc if n_ok else 0
                        if end_tok > st.plan.loaded_to:
                            st.plan.loaded_to = end_tok
                        st.plan.last_load_at = self._clock()
                self._metrics.set_gauge(
                    "gamma", None, self._read.maybe_adjust_gamma(time.monotonic())
                )
                self._metrics.inc("bytes_total", {"op": "get"}, c.bytes)
                self._metrics.observe("request_seconds", {"op": "get"}, total_s)
                self._metrics.observe("queue_seconds", {"op": "get"}, queue_s)
                self._metrics.observe("service_seconds", {"op": "get"}, service_s)
            elif j.store_parts is not None:
                codes = self._codes(c)
                if len(codes) < len(j.keys):
                    codes = codes + (FAIL_TRANSIENT,) * (len(j.keys) - len(codes))
                off = 0
                for part in j.store_parts:
                    end = off + part.n_keys
                    part_ok = [k for k, b in zip(j.keys[off:end], c_ok[off:end]) if b]
                    part_codes = codes[off:end]
                    # Exists/skipped rows are ok=true with failures=7 (or
                    # FAIL_SKIPPED) and transfer zero bytes; count only rows
                    # actually written for transfer_bytes.
                    written = sum(1 for x in part_codes if x == FAIL_OK)
                    self._record_store_result(
                        out, part.job_id, part_ok, part_codes, part.ctx,
                        outcome, total_s, service_s, queue_s, finished_at,
                        written * self._cfg.row_bytes, merged=merged,
                    )
                    off = end
            else:
                codes = self._codes(c)
                # D3: KV events follow completion.ok flags. Already-present
                # rows carry ok=true with failures=7 and must still be
                # reported as stored, matching the coalesced path.
                if len(c_ok) >= len(j.keys):
                    ok = [k for k, b in zip(j.keys, c_ok) if b]
                else:
                    ok = [k for k, x in zip(j.keys, codes) if x == FAIL_OK]
                self._record_store_result(
                    out, c.job_id, ok, codes, j.ctx, outcome, total_s, service_s,
                    queue_s, finished_at, c.bytes, merged=merged,
                )
            del op
        for t in self._eng.released_tokens():
            ev = self._rel.pop(t, None)
            if ev is not None:
                ev.set()
        return out

    def _record_pred_sample(self, j: _Job, outcome: str, total_s: float,
                            queue_s: float, service_s: float, c: Any) -> None:
        if j.pred_s <= 0.0:
            return
        if outcome in ("cancelled", "skipped", "error"):
            return
        if outcome == "ok":
            ratio = total_s / j.pred_s
        elif outcome in ("partial", "stopped", "transfer_timeout") and int(c.bytes) > 0:
            S = (j.load_len or len(j.keys)) * self._cfg.row_bytes
            actual = queue_s + service_s * S / float(c.bytes)
            ratio = actual / j.pred_s
        elif outcome in ("infeasible", "queue_expired", "no_first_byte") or int(c.bytes) == 0:
            ratio = 2.0
        else:
            return
        now = self._clock()
        self._read.observe(now, ratio)
        self._metrics.observe("load_pred_over_actual", None, ratio)

    def _on_load_failed(self, ctx, bad, job_keys=None, positions=None):
        # Rust classifies failures and only reports confirmed absent/corrupt keys.
        st = self._req.get(ctx.req_id)
        if st is None:
            return
        pos_by_key: dict[bytes, int] = {}
        if job_keys and positions and len(job_keys) == len(positions):
            pos_by_key = {bytes(k): int(p) for k, p in zip(job_keys, positions)}
        getter = getattr(ctx, "get_offload_key_position", None)

        def _pos(key: bytes) -> int:
            if key in pos_by_key:
                return pos_by_key[key]
            if callable(getter):
                try:
                    raw = getter(key)
                except Exception:  # noqa: BLE001
                    raw = None
                if raw is not None and not isinstance(raw, bool):
                    try:
                        return int(raw)
                    except (TypeError, ValueError):
                        pass
            return 0

        cut = min(_pos(k) for k in bad) if bad else 0
        st.cut_pos = cut if st.cut_pos is None else min(st.cut_pos, cut)
        idxs = []
        for k in bad:
            idx = st.index_of(ctx, k, self._cfg)
            if idx is not None:
                idxs.append(idx)
        if idxs:
            st.plan.cut = min(st.plan.cut, min(idxs))
        for k, v in st.decided.items():
            if v and _pos(k) >= st.cut_pos:
                st.decided[k] = False

    def has_pending_work(self) -> bool:
        self._flush_due_stores()
        return bool(self._jobs or self._done or self._rel or self._pending_stores)

    def drain_jobs(self):
        for cls in list(self._pending_stores):
            self._flush_bucket(cls)
        # CS-08: give buffered writes time to land before cancelling. Fenced
        # or write-disabled engines flush nothing and pass 0.
        flush_ms = 0
        try:
            writable = bool(self._eng.write_ready()) \
                and self._cfg.namespace.weights_epoch != "fenced"
        except Exception:  # noqa: BLE001
            writable = False
        if writable:
            flush_ms = 2000
        try:
            self._eng.drain(cancel_queued=True, flush_ms=flush_ms)
        except TypeError:
            # Compatibility with older engine/fake drains lacking flush_ms.
            self._eng.drain(cancel_queued=True)
        self._eng.await_releases()
        for ev in self._rel.values():
            ev.set()
        self._rel.clear()
        self._unsub.clear()
        self._unsub_total = 0
        for st in self._req.values():
            st.plan = type(st.plan)(loads=st.plan.loads)
            st.decided = {}
            st.cut_pos = None
            st.admitted = None
            st.present_batch = None
            st.v1_step = -1
            st.v1_retry = False
            st.disc_step = -1
            st.disc_ok = False
        if self._cfg.namespace.weights_epoch == "fenced":
            fence_drain = getattr(self._eng, "fence_drain", None)
            if fence_drain is not None:
                fence_drain()
            else:
                self._eng.fence()
            if self._weights is not None:
                on_fence = getattr(self._weights, "on_fence_drain", None)
                if on_fence is not None:
                    on_fence()
        elif self._weights is not None:
            self._weights.on_drain()

    def _settle_slo(self, st: ReqState) -> None:
        p = st.plan
        if p.settled or p.first_hit_at == 0.0:
            return
        p.settled = True
        rp = self._cfg.read_policy
        a = rp.prefill_cost.a_s_per_tok
        b = rp.prefill_cost.b_s_per_tok2
        def T(x: int, y: int) -> float:
            return a * (y - x) + b * (y * y - x * x)
        c = max(0, min(p.hit_c, p.hit_L))
        L = max(c, p.hit_L)
        k = max(c, min(p.loaded_to, L))
        t = max(0.0, p.last_load_at - p.first_hit_at) if p.last_load_at else 0.0
        bad = (t + T(k, L)) > 1.05 * T(c, L)
        self._metrics.inc("cold_hit_requests_total", {"result": "bad" if bad else "good"})

    def on_request_finished(self, ctx):
        st = self._req.pop(ctx.req_id, None)
        if st is not None:
            self._settle_slo(st)
        old = self._unsub.pop(ctx.req_id, 0)
        self._unsub_total = max(0, self._unsub_total - old)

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
        if self._hint_keys is not None:
            self._hint_keys.stop()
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
        return self._timed(5, self._get_stats)

    def _get_stats(self):
        now = self._clock()
        if now < self._next_emit:
            return None
        self._next_emit = now + 1.0
        if self._emitter is None and hasattr(self._eng, "stats_frame"):
            try:
                self._emitter = Emitter(
                    self._eng, self._metrics,
                    lambda: make_connector_stats(Metrics(), {}),
                )
            except Exception:  # noqa: BLE001
                self._emitter = None
        if self._emitter is not None and self._emitter.has_native:
            out = self._emitter.collect(now)
            if out is None:
                return make_connector_stats(Metrics(), {})
            return out
        eng_stats = self._eng.stats() or {}
        if self._stats_baseline_engine is not self._eng:
            self._stats_baseline = {}
            self._stats_baseline_engine = self._eng
        eng_stats = delta_engine_stats(eng_stats, self._stats_baseline)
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

    def may_load_cold(self, request: Any, cached_tokens_fn: Any) -> bool:
        """Cheap queued-request load probe for optional may_load_async (DP-17)."""
        try:
            hashes = list(request.block_hashes)
        except AttributeError:
            return False
        cache_cfg = getattr(getattr(self.offloading_spec, "config", None), "cache", None)
        tph = int(getattr(cache_cfg, "tokens_per_hash", 0) or 0) or int(self._cfg.tokens_per_chunk)
        hpc = max(1, int(self._cfg.tokens_per_chunk) // max(1, tph))
        n = len(hashes) // hpc
        if n <= 0 or n * self._cfg.tokens_per_chunk < self._cfg.read_policy.min_load_tokens:
            return False
        if not self._eng.read_ready():
            return False
        cached = int(cached_tokens_fn(request) or 0) if callable(cached_tokens_fn) else 0
        first = min(cached // max(1, self._cfg.tokens_per_chunk), n - 1)
        if first < 0:
            first = 0
        group4 = int(self._probe_group).to_bytes(4, "big")
        keys = []
        for i in range(first, n):
            idx = (i + 1) * hpc - 1
            h = hashes[idx]
            if not isinstance(h, (bytes, bytearray, memoryview)) or len(h) < 32:
                return False
            keys.append(bytes(h[:32]) + group4)
        if not keys:
            return False
        blob, offs = packed.encode_keys_bytes(keys)
        probe = getattr(self._eng, "admission_probe", None)
        if probe is None:
            key = keys[0]
            return bool(self._eng.maybe_present(key)) and not self._miss_only
        run, q, bw, flags = probe(blob, offs, 0)
        if not (int(flags) & 1):
            return False
        return self._read.decide(
            int(run), first, int(q) + self._unsub_total, float(bw), self._clock()
        ).ok
