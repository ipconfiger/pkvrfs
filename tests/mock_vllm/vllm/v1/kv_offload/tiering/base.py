from __future__ import annotations

import dataclasses
from enum import Enum
from typing import Any, Optional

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
    chunk_ids: list
    req_context: Any
    materialized: bool = True

    def materialize(self) -> bool:
        return self.materialized


class Completion:
    def __init__(self, job_id: int, ok: list, bytes: int = 0, seconds: float = 0.0,
                 finished_at: float = 0.0, release_token: int = 0):
        self.job_id = job_id
        self.ok = ok
        self.bytes = bytes
        self.seconds = seconds
        self.finished_at = finished_at
        self.release_token = release_token


class ReqContext:
    """v0.35-shaped request context: private positions map + kv_transfer_params."""

    def __init__(self, req_id: str, positions: Optional[dict] = None,
                 kv_transfer_params: Optional[dict] = None,
                 num_prompt_tokens: Optional[int] = None,
                 max_load_tokens: Optional[int] = None):
        self.req_id = req_id
        self._offload_key_positions = dict(positions or {})
        self.kv_transfer_params = kv_transfer_params
        self.num_prompt_tokens = num_prompt_tokens
        self.max_load_tokens = max_load_tokens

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
        self.num_prompt_tokens = num_prompt_tokens

    def get_prefix_keys(self, _=None):
        return list(self._keys)

    def get_offload_key_position(self, key) -> Optional[int]:
        return self._positions.get(key)


class SecondaryTierManager:
    """Minimal mock base class mirroring v0.35.0 SecondaryTierManager."""

    def __init__(self, offloading_spec, tier_type=None, *, primary_kv_view=None,
                 parent_ctx=None, backpressure_detector=None, access_mode="readwrite",
                 **kwargs: Any):
        self.offloading_spec = offloading_spec
        self.tier_type = tier_type
        self.backpressure_detector = backpressure_detector
        self.access_mode = AccessMode(access_mode)
        self.parent_ctx = parent_ctx
        if primary_kv_view is not None:
            self._primary_kv_view = primary_kv_view
        for k, v in kwargs.items():
            setattr(self, k, v)

    @property
    def block_size_bytes(self) -> int:
        return int(getattr(self.offloading_spec, "block_size_bytes", 0))

    def build_metric_definitions(self):
        return []

    def get_stats(self):
        return OffloadingConnectorStats()


class TieringOffloadingSpec:
    """Mock offloading spec with fields used by Namespace/Tier."""

    def __init__(self, blocks_per_chunk: int = 1, block_size_bytes: int = 4096,
                 tokens_per_chunk: int = 64, tp_size: int = 1, model_name: str = "mock-model",
                 kv_cache_layout: str = "direct", canonical_layout: bool = False,
                 replicated_layout: bool = False, mla_single_copy: bool = False,
                 instance_id: str = "inst-1", enable_kv_cache_events: bool = False,
                 kv_cache_groups: Optional[list] = None,
                 backpressure: Optional[dict] = None):
        self.blocks_per_chunk = blocks_per_chunk
        self.block_size_bytes = block_size_bytes
        self.tokens_per_chunk = tokens_per_chunk
        self.tp_size = tp_size
        self.model_name = model_name
        self.kv_cache_layout = kv_cache_layout
        self.canonical_layout = canonical_layout
        self.replicated_layout = replicated_layout
        self.mla_single_copy = mla_single_copy
        self.instance_id = instance_id
        self.kv_events_config = type("KvEventsConfig", (), {"enable_kv_cache_events": enable_kv_cache_events})()
        self.kv_cache_groups = kv_cache_groups or [{"id": 0}]
        self.backpressure = backpressure
