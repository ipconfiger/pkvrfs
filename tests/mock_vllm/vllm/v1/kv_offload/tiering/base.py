from __future__ import annotations

import dataclasses
from dataclasses import dataclass, field
from enum import Enum
from typing import Any, Optional

try:
    import numpy as _np
except ImportError:  # pragma: no cover
    _np = None

from vllm.v1.kv_offload.base import OffloadingConnectorStats  # re-export for tests


class AccessMode:
    READ = "read"
    WRITE = "write"
    READWRITE = "readwrite"

    def __init__(self, value: Any = "readwrite"):
        v = str(value)
        if v.startswith("AccessMode."):
            v = v.split(".", 1)[1].lower()
        if v not in (self.READ, self.WRITE, self.READWRITE):
            raise ValueError(f"invalid access_mode: {value!r}")
        self.value = v

    @property
    def can_read(self) -> bool:
        return self.value in (self.READ, self.READWRITE)

    @property
    def can_write(self) -> bool:
        return self.value in (self.WRITE, self.READWRITE)

    def __repr__(self) -> str:
        return f"AccessMode({self.value!r})"


@dataclasses.dataclass
class JobResult:
    job_id: int
    success: bool
    transfer_time: float = 0.0
    transfer_bytes: int = 0
    successful_keys: Optional[tuple] = None
    deferred_release: Optional[Any] = None


@dataclasses.dataclass
class SecondaryTierRequestContext:
    receives_stores: bool
    policy: Any


@dataclasses.dataclass
class TransferJob:
    job_id: int
    keys: list
    chunk_ids: Any
    req_context: Any
    _materialized: bool = dataclasses.field(default=True, repr=False)

    def __post_init__(self):
        if _np is not None and not isinstance(self.chunk_ids, _np.ndarray):
            self.chunk_ids = _np.asarray(self.chunk_ids, dtype=_np.int32)
        elif _np is None:  # pragma: no cover
            self.chunk_ids = list(self.chunk_ids)

    def materialize(self) -> bool:
        return bool(self._materialized)


class Completion:
    """Fake of _native.Completion per R5.0 §3.3 field contract."""

    def __init__(self, job_id: int, ok: list, bytes: int = 0,
                 seconds: Optional[float] = None, finished_at: float = 0.0,
                 release_token: int = 0, failures: Optional[tuple] = None,
                 outcome: Optional[str] = None, queue_seconds: float = 0.0,
                 service_seconds: Optional[float] = None, retries: int = 0,
                 merged: bool = False):
        self.job_id = job_id
        self.ok = list(ok)
        self.bytes = bytes
        if failures is None:
            raw_codes = [0 if b else 3 for b in ok]
        else:
            raw_codes = [int(x) for x in failures]
        self.failures = tuple(raw_codes)
        self.queue_seconds = float(queue_seconds)
        if service_seconds is None:
            if seconds is None:
                service_seconds = 0.0
            else:
                service_seconds = max(0.0, float(seconds) - self.queue_seconds)
        self.service_seconds = float(service_seconds)
        if seconds is None:
            seconds = self.queue_seconds + self.service_seconds
        self.seconds = float(seconds)
        self.retries = int(retries)
        self.finished_at = finished_at
        self.merged = bool(merged)
        self.release_token = release_token
        if outcome is None:
            if all(self.ok):
                outcome = "ok"
            elif any(self.ok):
                outcome = "partial"
            else:
                outcome = "error"
        self.outcome = str(outcome)


@dataclass(slots=True, init=False)
class ReqContext:
    req_id: str
    _offload_key_positions: dict
    kv_transfer_params: Optional[dict]
    _num_prompt_tokens: Optional[int]

    def __init__(self, req_id: str, *, positions: Optional[dict] = None,
                 kv_transfer_params: Optional[dict] = None,
                 num_prompt_tokens: Optional[int] = None):
        self.req_id = req_id
        self._offload_key_positions = dict(positions or {})
        self.kv_transfer_params = kv_transfer_params
        self._num_prompt_tokens = num_prompt_tokens

    @property
    def num_prompt_tokens(self) -> Optional[int]:
        return self._num_prompt_tokens

    def get_offload_key_position(self, key) -> Optional[int]:
        return self._offload_key_positions.get(key)


class MainReqContext:
    """main-shaped request context exposing get_prefix_keys and no private positions map."""

    def __init__(self, req_id: str, keys: list, positions: Optional[dict] = None,
                 kv_transfer_params: Optional[dict] = None,
                 num_prompt_tokens: Optional[int] = None):
        self.req_id = req_id
        self._keys = list(keys)
        self._positions = dict(positions or {})
        self.kv_transfer_params = kv_transfer_params
        self._num_prompt_tokens = num_prompt_tokens

    @property
    def num_prompt_tokens(self) -> Optional[int]:
        return self._num_prompt_tokens

    def get_prefix_keys(self, _=None):
        return list(self._keys)

    def get_offload_key_position(self, key) -> Optional[int]:
        return self._positions.get(key)


class SecondaryTierManager:
    """Mock base class mirroring vLLM 0.35.0 SecondaryTierManager."""

    def __init__(self, offloading_spec, tier_type=None, *, primary_kv_view=None,
                 parent_ctx=None, backpressure_detector=None, access_mode="readwrite"):
        self.offloading_spec = offloading_spec
        self.tier_type = tier_type
        self.backpressure_detector = backpressure_detector
        self.access_mode = AccessMode(access_mode)
        self.parent_ctx = parent_ctx
        if primary_kv_view is not None:
            self._primary_kv_view = primary_kv_view

    def _view(self):
        if hasattr(self, "_primary_kv_view"):
            return self._primary_kv_view
        parent = self.parent_ctx
        if parent is not None:
            for attr in ("primary_kv_view", "view", "kv_view"):
                v = getattr(parent, attr, None)
                if v is not None:
                    return v
        raise RuntimeError("SecondaryTierManager has no primary_kv_view")

    @property
    def block_size_bytes(self) -> int:
        view = self._view()
        strides = getattr(view, "strides", None)
        shape = getattr(view, "shape", None)
        if strides is not None and shape is not None and len(shape) >= 2:
            return int(strides[0])
        raise RuntimeError("primary_kv_view must be a 2D memoryview with row stride")

    def start_background_init(self):
        return None

    def build_metric_definitions(self):
        return {}

    def get_stats(self):
        return OffloadingConnectorStats()


@dataclass
class ParallelConfig:
    tp_size: int = 1
    pp_size: int = 1
    data_parallel_index: int = 0


@dataclass
class CacheGroupConfig:
    group_id: int = 0
    tokens_per_block: int = 64
    sliding_window_size_in_chunks: Optional[int] = None


@dataclass
class CacheConfig:
    tokens_per_hash: int = 64
    prefix_caching_hash_algo: str = "sha256_cbor"
    groups: list = field(default_factory=lambda: [CacheGroupConfig()])


@dataclass
class KvEventsConfig:
    enable_kv_cache_events: bool = False


@dataclass
class OffloadingConfig:
    parallel: ParallelConfig = field(default_factory=ParallelConfig)
    engine_id: str = "inst-1"
    worker_kv_bytes_per_block: int = 4096
    kv_cache_layout: str = "direct"
    cache: CacheConfig = field(default_factory=CacheConfig)
    model_name: str = "mock-model"
    canonical_layout: bool = False


class TieringOffloadingSpec:
    """Real v0.35-shaped OffloadingSpec (attributes live on config, not on spec)."""

    def __init__(self, config: OffloadingConfig, *, blocks_per_chunk: int = 1,
                 replicated_layout: bool = False, async_init: bool = False,
                 kv_events_config: Optional[KvEventsConfig] = None):
        self.config = config
        self.blocks_per_chunk = blocks_per_chunk
        self.replicated_layout = replicated_layout
        self.async_init = async_init
        self.kv_events_config = kv_events_config or KvEventsConfig()
