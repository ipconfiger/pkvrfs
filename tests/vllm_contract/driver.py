"""ManagerDriver: drive the real vLLM 0.35.0 tiering objects.

The driver follows the scheduler call order (new request -> prefix lookup ->
schedule end -> store/load completion -> reset/shutdown) without starting an
engine server.  Imports are resolved from the real vLLM 0.35 package; mock_vllm
is never imported by this module.
"""
from __future__ import annotations

import ctypes
import importlib
import time
from types import SimpleNamespace
from typing import Any

import numpy as np

from support.fake_engine import FakeEngine


def _import_attr(candidates: tuple[str, ...], name: str) -> Any:
    last: Exception | None = None
    for modname in candidates:
        try:
            mod = importlib.import_module(modname)
        except ImportError as exc:  # try the next real module path
            last = exc
            continue
        if hasattr(mod, name):
            return getattr(mod, name)
    raise ImportError(f"real vLLM 0.35.0 symbol {name!r} not found in {candidates}: {last}")


OffloadingConfig = _import_attr(
    ("vllm.v1.kv_offload.config", "vllm.v1.kv_offload.tiering.spec"), "OffloadingConfig")
OffloadingGroupConfig = _import_attr(
    ("vllm.v1.kv_offload.config", "vllm.v1.kv_offload.tiering.spec"), "OffloadingGroupConfig")
OffloadingModelConfig = _import_attr(
    ("vllm.v1.kv_offload.config", "vllm.v1.kv_offload.tiering.spec"), "OffloadingModelConfig")
OffloadingCacheConfig = _import_attr(
    ("vllm.v1.kv_offload.config", "vllm.v1.kv_offload.tiering.spec"), "OffloadingCacheConfig")
OffloadingParallelConfig = _import_attr(
    ("vllm.v1.kv_offload.config", "vllm.v1.kv_offload.tiering.spec"), "OffloadingParallelConfig")
TieringOffloadingSpec = _import_attr(
    ("vllm.v1.kv_offload.tiering.spec", "vllm.v1.kv_offload.tiering.base"),
    "TieringOffloadingSpec")
OffloadingConnectorScheduler = _import_attr(
    ("vllm.distributed.kv_transfer.kv_connector.v1.offloading.scheduler",),
    "OffloadingConnectorScheduler")
_VllmReqContext = _import_attr(
    ("vllm.distributed.kv_transfer.kv_connector.v1.offloading.state",
     "vllm.distributed.kv_transfer.kv_connector.v1.offloading.scheduler"),
    "_VllmReqContext")
StoreTrigger = _import_attr(
    ("vllm.v1.kv_offload.tiering.base", "vllm.v1.kv_offload.tiering.manager",
     "vllm.v1.kv_offload.tiering.spec", "vllm.v1.kv_offload.base"),
    "StoreTrigger")
ScheduleEndContext = _import_attr(
    ("vllm.v1.kv_offload.tiering.manager", "vllm.v1.kv_offload.tiering.base",
     "vllm.v1.kv_offload.tiering.spec"),
    "ScheduleEndContext")


def deep_merge(base: dict, extra: dict | None) -> dict:
    out = dict(base)
    for k, v in (extra or {}).items():
        if isinstance(v, dict) and isinstance(out.get(k), dict):
            out[k] = deep_merge(out[k], v)
        else:
            out[k] = v
    return out


def make_tier_cfg(creds_path: str, endpoint: str, catalog_url: str, *,
                  token_file: str | None = None,
                  instance_id: str = "contract-inst",
                  access_mode: str = "readwrite",
                  failure_threshold: int | None = None,
                  overrides: dict | None = None) -> dict:
    bp = {
        "backpressure_cls": "EMABackpressureDetector",
        "policy_cls": "ThrottledDropPolicy",
        "high_water_s": 0.05,
        "low_water_s": 0.025,
    }
    if failure_threshold is not None:
        bp["failure_threshold"] = int(failure_threshold)
    cfg = {
        "type": "RustFSKVTier",
        "module_path": "kvs3.vllm_tier",
        "locality": "REMOTE",
        "access_mode": access_mode,
        "enable_kv_events": False,
        "backpressure": bp,
        "endpoints": [endpoint],
        "bucket": "kv-tier1",
        "credentials_file": creds_path,
        "catalog_url": catalog_url,
        "startup_probe": "warn",
        "namespace": {
            "model_fp": "a1b2c3d4e5f60718",
            "hash_algo": "sha256_cbor",
            "weights_epoch": "static",
            "tenant_partition": None,
        },
        "io": {
            "threads": 2,
            "cpu_list": None,
            "connections": 8,
            "max_inflight_reads": 8,
            "max_inflight_puts": 3,
            "get_timeout_ms": 5000,
            "put_timeout_ms": 20000,
            "link_bytes_per_s": 11500000000,
            "fleet_size": 1,
        },
        "breaker": {"error_rate": 0.05, "p99_s": 2.0, "open_s": 30.0},
        "read_policy": {
            "mode": "throughput",
            "gamma": 0.85,
            "min_load_tokens": 0,
            "deadline_beta": 1.0,
            "deadline_floor_ms": 5000,
            "deadline_cap_ms": 10000,
            "ttft_budget_s": 1e9,
            "t_fixed_s": 0.0,
            "h2d_bytes_per_s_per_gpu": 25000000000,
            "prefill_cost": {"a_s_per_tok": 0.0, "b_s_per_tok2": 0.0},
        },
        "write_policy": {
            "admission": "second_hit",
            "min_store_prompt_tokens": 1,
            "frontier_window_tokens": 4096,
            "session_decode_blocks": False,
            "prefix_closed": True,
            "static_rate_bytes_s": 125000000,
            "max_pending_bytes": 1 << 30,
        },
        "trust_client_hints": "all",
        "instance_id": instance_id,
    }
    if token_file is not None:
        cfg["catalog_token_file"] = token_file
    return deep_merge(cfg, overrides)


def _set_row(rows: np.ndarray, slot: int, data: bytes | bytearray | memoryview) -> None:
    raw = bytes(data)
    width = int(rows.shape[-1]) if rows.ndim >= 2 else len(raw)
    if len(raw) != width:
        if len(raw) > width:
            raw = raw[:width]
        else:
            raw = raw + bytes(width - len(raw))
    if rows.dtype == np.uint8:
        rows[int(slot)] = np.frombuffer(raw, dtype=np.uint8)
    else:
        rows[int(slot)] = np.frombuffer(raw, dtype=rows.dtype)


def _row_bytes(rows: np.ndarray, slot: int) -> bytes:
    row = rows[int(slot)]
    if hasattr(row, "tobytes"):
        return row.tobytes()
    return bytes(row)


class ManagerDriver:
    """Drive a real vLLM TieringOffloadingManager with a real or fake engine."""

    def __init__(self, tier_cfg: dict, *, row: int = 4096, rows: int = 64,
                 tpc: int = 64, engine_id: str = "contract-engine"):
        self.row = int(row)
        self.num_rows = int(rows)
        self.tpc = int(tpc)
        self.engine_id = engine_id
        self.spec = TieringOffloadingSpec(OffloadingConfig(
            groups=(OffloadingGroupConfig(tokens_per_block=self.tpc,
                                          layer_names=("l0",), group_id=0),),
            worker_kv_bytes_per_block=self.row,
            enable_kv_cache_events=True,
            extra_config={
                "cpu_bytes_to_use": self.row * self.num_rows,
                "secondary_tiers": [tier_cfg],
            },
            engine_id=engine_id,
            model=OffloadingModelConfig(name="contract/model", dtype="bfloat16"),
            cache=OffloadingCacheConfig(tokens_per_hash=self.tpc, blocks_per_chunk=1),
            parallel=OffloadingParallelConfig(
                rank=0, world_size=1, local_world_size=1, tp_size=1, pp_size=1,
                pcp_size=1, dcp_size=1, data_parallel_index=0, data_parallel_size=1,
                data_parallel_rank_local=None, is_parallelism_agnostic=True,
            ),
        ))
        self.mgr = self.spec.get_manager()
        self.tier = self.mgr.secondary_tiers[0]
        self.rows = np.asarray(self.mgr.primary_tier.get_kv_memoryview())
        if self.rows.ndim == 1:
            self.rows = self.rows.reshape(-1, self.row)
        self.sched = object.__new__(OffloadingConnectorScheduler)
        self.sched.manager, self.sched._req_status = self.mgr, {}
        self.sched._events_tracker = SimpleNamespace(record_lookup=lambda *a, **k: None)
        self._ctxs: dict[str, Any] = {}
        self.closed = False
        self.submit_store_calls = 0
        self.submitted_store_job_ids: list[int] = []
        self.observed_results: list[Any] = []
        self.get_finished_batches: list[list[Any]] = []
        self._install_recorders()

    def _install_recorders(self) -> None:
        tier = self.tier
        orig_submit_store = tier.submit_store
        orig_get_finished = tier.get_finished_jobs

        def submit_store(job):
            self.submit_store_calls += 1
            self.submitted_store_job_ids.append(getattr(job, "job_id", None))
            return orig_submit_store(job)

        def get_finished_jobs():
            out = list(orig_get_finished())
            self.get_finished_batches.append(list(out))
            self.observed_results.extend(out)
            return out

        tier.submit_store = submit_store
        tier.get_finished_jobs = get_finished_jobs

    def wait_ready(self, timeout: float = 20.0) -> bool:
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.tier.is_ready():
                return True
            time.sleep(0.02)
        return bool(self.tier.is_ready())

    def new_request(self, rid: str, keys: list[bytes], prompt_tokens: int,
                    params: dict | None = None):
        self.sched._req_status[rid] = SimpleNamespace(
            req=SimpleNamespace(
                num_computed_tokens=0,
                num_in_flight_tokens=0,
                num_prompt_tokens=prompt_tokens,
                num_tokens=prompt_tokens,
            )
        )
        ctx = _VllmReqContext(req_id=rid, kv_transfer_params=params, _scheduler=self.sched)
        for i, k in enumerate(keys):
            ctx.set_offload_key_position(k, (i + 1) * self.tpc)
        with self.mgr.lock:
            self.mgr.on_new_request(ctx)
        self._ctxs[rid] = ctx
        return ctx

    def prefix(self, ctx, keys: list[bytes]):
        with self.mgr.lock:
            return self.sched._maximal_prefix_lookup(
                keys, ctx, self.sched._req_status[ctx.req_id].req, None, 0)

    def store(self, ctx, keys: list[bytes], fill):
        with self.mgr.lock:
            out = self.mgr.prepare_store(keys, ctx, trigger=StoreTrigger.ON_COMPUTE)
            assert out is not None, "primary tier has no free slots"
            for k, cid in zip(out.keys_to_store, out.store_spec.chunk_ids):
                _set_row(self.rows, int(cid), fill(k))
            if out.keys_to_store:
                self.mgr.complete_store(
                    out.keys_to_store, ctx, trigger=StoreTrigger.ON_COMPUTE)
        return out

    def step(self, new=()):
        with self.mgr.lock:
            self.mgr.on_schedule_end(
                ScheduleEndContext(new_req_ids=tuple(new), preempted_req_ids=()))

    def run_until_idle(self, timeout: float = 15.0) -> None:
        deadline = time.time() + timeout
        while time.time() < deadline:
            self.step()
            if not self.mgr.has_pending_work():
                return
            time.sleep(0.005)
        raise TimeoutError(
            f"manager did not become idle in {timeout}s; jobs={self.mgr._jobs!r}")

    def reset_primary(self):
        with self.mgr.lock:
            self.mgr.reset_cache()
            self.mgr.on_reset_flushed()

    def close(self):
        if self.closed:
            return
        self.closed = True
        self.rows = None
        self.mgr.shutdown()

    def row_bytes(self, slot: int) -> bytes:
        return _row_bytes(self.rows, slot)

    def all_row_bytes(self) -> list[bytes]:
        return [_row_bytes(self.rows, i) for i in range(self.rows.shape[0])]


class FakeCompletion(SimpleNamespace):
    pass


def _completion(job_id: int, ok: list[bool], failures: tuple[int, ...], *,
                bytes_: int = 0, outcome: str = "ok",
                seconds: float = 0.0, service_seconds: float = 0.0,
                queue_seconds: float = 0.0) -> FakeCompletion:
    return FakeCompletion(
        job_id=int(job_id), ok=list(ok), failures=tuple(int(x) for x in failures),
        bytes=int(bytes_), outcome=str(outcome), seconds=float(seconds),
        service_seconds=float(service_seconds), queue_seconds=float(queue_seconds),
        retries=0, finished_at=time.monotonic(), release_token=0, merged=False,
    )


class FakeBackend:
    """Shared state for ContractFakeEngine instances (simulates cold backend)."""

    def __init__(self) -> None:
        self.present: set[bytes] = set()
        self.data: dict[bytes, bytes] = {}
        self.absent: set[bytes] = set()
        self.tentative: set[bytes] = set()
        self.put_skip: dict[bytes, str] = {}
        self.get_fault: dict[bytes, str] = {}
        self.ready = True


class ContractFakeEngine(FakeEngine):
    """FakeEngine that performs real row I/O against the primary memoryview.

    It implements the legacy per-key submit_get/submit_put API used by
    RustFSKVTier and shares a FakeBackend between manager instances.
    """

    def __init__(self, cfg_json=None, ns_json=None, row_bytes=0, *, backend: FakeBackend):
        super().__init__(cfg_json, ns_json, row_bytes)
        self.backend = backend
        self.addr = 0
        self.region_rows = 0
        self.region_len = 0
        self._queue: list[FakeCompletion] = []
        self._job_keys: dict[int, list[bytes]] = {}
        self._budget_tokens = 4 * 1024 * 1024 * 1024
        self._closed = False

    def start(self, addr, rows, region_len=None):
        super().start(addr, rows, region_len)
        self.addr = int(addr)
        self.region_rows = int(rows)
        self.region_len = int(region_len or (rows * self.row_bytes))

    def _read_slot(self, slot: int) -> bytes:
        return ctypes.string_at(self.addr + int(slot) * self.row_bytes, self.row_bytes)

    def _write_slot(self, slot: int, data: bytes) -> None:
        raw = bytes(data)
        if len(raw) < self.row_bytes:
            raw += bytes(self.row_bytes - len(raw))
        ctypes.memmove(self.addr + int(slot) * self.row_bytes,
                       raw[:self.row_bytes], self.row_bytes)

    def read_ready(self):
        return bool(self.backend.ready and self.ready)

    def write_ready(self):
        return bool(self.backend.ready and self.write_ready_ok)

    def maybe_present(self, key):
        return key in self.backend.present

    def maybe_present_for_write(self, key):
        return key in self.backend.present or key in self.pending

    def is_absent(self, key):
        return key in self.absent or key in self.backend.absent

    def lookup_probe(self, key):
        flags = 0
        if key in self.backend.present:
            flags |= 1
        if key in self.absent or key in self.backend.absent:
            flags |= 2
        if key in self.backend.tentative:
            flags |= 8
        return flags

    def try_take_write_bytes(self, n: int) -> bool:
        n = int(n)
        if self._budget_tokens >= n:
            self._budget_tokens -= n
            return True
        return False

    def inflight_write_bytes(self):
        return len(self.pending) * self.row_bytes

    def stats(self):
        d = dict(self.stats_data)
        d.setdefault("ready", 1 if self.read_ready() else 0)
        return d

    def submit_put(self, job_id, slots, keys, meta):
        self.puts.append(SimpleNamespace(job_id=job_id, slots=list(slots),
                                         keys=list(keys), meta=meta))
        keys = list(keys)
        n = len(keys)
        job_bytes = n * self.row_bytes
        self._job_keys[job_id] = keys
        if any(k in self.backend.present for k in keys) and \
                not any(k in self.backend.put_skip for k in keys):
            self._queue.append(_completion(job_id, [True] * n, (7,) * n,
                                           bytes_=0, outcome="skipped"))
            return
        skip = next((self.backend.put_skip[k] for k in keys
                     if k in self.backend.put_skip), None)
        if skip is not None:
            self._queue.append(_completion(job_id, [False] * n, (7,) * n,
                                           bytes_=0, outcome="skipped"))
            return
        if not self.try_take_write_bytes(job_bytes):
            self._queue.append(_completion(job_id, [False] * n, (7,) * n,
                                           bytes_=0, outcome="skipped"))
            return
        stored_bytes = 0
        for key, slot in zip(keys, slots):
            data = self._read_slot(int(slot))
            self.backend.data[key] = data
            self.backend.present.add(key)
            self.backend.absent.discard(key)
            stored_bytes += len(data)
        self.pending.update(keys)
        self._queue.append(_completion(job_id, [True] * n, (0,) * n,
                                       bytes_=stored_bytes, outcome="ok",
                                       seconds=0.001, service_seconds=0.001))

    def submit_get(self, job_id, slots, keys, pos, parents, prio, deadline):
        self.gets.append(SimpleNamespace(
            job_id=job_id, slots=list(slots), keys=list(keys), pos=list(pos),
            parents=list(parents), prio=prio, deadline=deadline))
        keys = list(keys)
        timeout = any(self.backend.get_fault.get(k) == "timeout" for k in keys)
        if timeout:
            self._job_keys[job_id] = keys
            self._queue.append(_completion(
                job_id, [False] * len(keys), (4,) * len(keys), bytes_=0,
                outcome="queue_expired", seconds=0.001, service_seconds=0.001))
            return
        ok: list[bool] = []
        codes: list[int] = []
        total = 0
        for key, slot in zip(keys, slots):
            fault = self.backend.get_fault.get(key)
            if fault in ("not_found",):
                ok.append(False)
                codes.append(1)
                self.backend.present.discard(key)
                self.backend.absent.add(key)
                continue
            if fault in ("corrupt",):
                ok.append(False)
                codes.append(2)
                self.backend.present.discard(key)
                self.backend.absent.add(key)
                continue
            data = self.backend.data.get(key)
            if data is None:
                ok.append(False)
                codes.append(1)
                self.backend.absent.add(key)
                continue
            self._write_slot(int(slot), data)
            ok.append(True)
            codes.append(0)
            total += len(data)
        if all(ok):
            outcome = "ok"
        elif any(ok):
            outcome = "partial"
        else:
            outcome = "error"
        self._job_keys[job_id] = keys
        self._queue.append(_completion(
            job_id, ok, tuple(codes), bytes_=total, outcome=outcome,
            seconds=0.001, service_seconds=0.001))

    def poll(self):
        for c in self._queue:
            for key in self._job_keys.pop(getattr(c, "job_id", None), []):
                self.pending.discard(key)
        out, self._queue = self._queue, []
        return out

    def drain(self, cancel_queued=True):
        self.drained.append(cancel_queued)
        for job_id, keys in list(self._job_keys.items()):
            if cancel_queued or True:
                self.pending.difference_update(keys)
                self._queue.append(_completion(
                    job_id, [False] * len(keys), (4,) * len(keys),
                    bytes_=0, outcome="cancelled", seconds=0.0))
        self._job_keys.clear()

    def released_tokens(self):
        out, self.released = self.released, []
        return out

    def await_releases(self):
        self.awaited += 1

    def close(self):
        self.closed += 1
        self._closed = True

    def current_ns_id(self):
        return ""

    def clear_prefetch(self, req_id):
        return None


class EngineProxy:
    """Forward all attributes/methods to a wrapped real or fake engine."""

    def __init__(self, inner):
        object.__setattr__(self, "_inner", inner)

    def __getattr__(self, name):
        return getattr(object.__getattribute__(self, "_inner"), name)


class PollBufferProxy(EngineProxy):
    """Hold poll completions until a batch of at least min_batch is ready."""

    def __init__(self, inner, min_batch: int = 2):
        super().__init__(inner)
        object.__setattr__(self, "_buf", [])
        object.__setattr__(self, "_min_batch", int(min_batch))

    def poll(self):
        inner = object.__getattribute__(self, "_inner")
        buf = object.__getattribute__(self, "_buf")
        buf.extend(list(inner.poll()))
        if len(buf) >= object.__getattribute__(self, "_min_batch"):
            out = list(buf)
            buf.clear()
            return out
        return []


class ExtraCompletionProxy(EngineProxy):
    """Inject an unknown/late completion into poll output."""

    def __init__(self, inner, *, unknown_job_id: int | None = None,
                 late_job_id: int | None = None):
        super().__init__(inner)
        object.__setattr__(self, "unknown_job_id", unknown_job_id)
        object.__setattr__(self, "late_job_id", late_job_id)
        object.__setattr__(self, "_sent_unknown", False)
        object.__setattr__(self, "_seen_jobs", set())
        object.__setattr__(self, "_sent_late", False)

    def poll(self):
        inner = object.__getattribute__(self, "_inner")
        out = list(inner.poll())
        seen = object.__getattribute__(self, "_seen_jobs")
        late = self.late_job_id
        if (late is not None and not object.__getattribute__(self, "_sent_late")
                and late in seen):
            out.append(_completion(late, [True], (0,), bytes_=0, outcome="ok"))
            object.__setattr__(self, "_sent_late", True)
        sent_unknown = object.__getattribute__(self, "_sent_unknown")
        if not sent_unknown and self.unknown_job_id is not None:
            out.append(_completion(self.unknown_job_id, [True], (0,),
                                   bytes_=0, outcome="ok"))
            object.__setattr__(self, "_sent_unknown", True)
        for c in out:
            jid = getattr(c, "job_id", None)
            if jid is not None and jid != self.unknown_job_id:
                seen.add(jid)
        return out


class CountingEngine(EngineProxy):
    """Proxy counting packed/typed probe calls with >= 1024 keys."""

    COUNTED = frozenset({
        "present_flags_packed",
        "contiguous_present_packed",
        "maybe_present_for_write_packed",
        "admission_probe",
        "tentative_probe",
    })

    def __init__(self, inner):
        super().__init__(inner)
        object.__setattr__(self, "calls", [])

    @staticmethod
    def _nkeys(args: tuple) -> int:
        if len(args) < 2:
            return 0
        offsets = args[1]
        if isinstance(offsets, (bytes, bytearray, memoryview)):
            return max(0, len(bytes(offsets)) // 4 - 1)
        try:
            return max(0, len(offsets) - 1)
        except TypeError:
            return 0

    def __getattr__(self, name):
        attr = super().__getattr__(name)
        if name not in self.COUNTED:
            return attr

        def counted(*args, **kwargs):
            n = self._nkeys(args)
            t0 = time.perf_counter()
            try:
                return attr(*args, **kwargs)
            finally:
                if n >= 1024:
                    self.calls.append((name, n, time.perf_counter() - t0))
        return counted
