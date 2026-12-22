"""Namespace descriptor computation and parent chain helpers."""
from __future__ import annotations

import hashlib
import json
from typing import Any, Optional

from vllm.v1.kv_offload.file_mapper import FileMapper

from . import compat
from .config import TierConfig


def canonical_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def key_group(key: bytes) -> int:
    """Extract the KV cache group index from an OffloadKey."""
    if len(key) < 4:
        raise ValueError(f"offload key too short: {len(key)} bytes")
    return int.from_bytes(key[-4:], "big")


def key_to_kid(key: bytes) -> str:
    """Convert a vLLM OffloadKey (block_hash || group_idx:u32be) to key id k."""
    group = key_group(key)
    return f"{key[:-4].hex()}-g{group}"


def group_parent_map(ordered: list[bytes], skip_groups: tuple[int, ...] = ()) -> dict[bytes, bytes]:
    """Map each key to its previous chunk key in the same KV cache group.

    Multi-group models (e.g. hybrid Mamba/attention) emit one key per group per
    chunk. Chunks in different groups are independent chains: the first chunk
    of a group has no parent. Sliding-window/recurrent groups are self-contained
    per window, so they carry no parent dependency at all.
    """
    last: dict[int, bytes] = {}
    prev_map: dict[bytes, bytes] = {}
    for key in ordered:
        group = key_group(key)
        if group in skip_groups:
            continue
        if group in last:
            prev_map[key] = last[group]
        last[group] = key
    return prev_map


class Namespace:
    """Namespace fields, ns_id, descriptor and request parent mapping."""

    def __init__(self, fields: dict, cfg: TierConfig):
        self.fields = dict(fields)
        self.cfg = cfg
        self.ns_id = hashlib.sha256(canonical_json(self.fields).encode("utf-8")).hexdigest()[:16]

    @classmethod
    def build(cls, offloading_spec: Any, cfg: TierConfig, epoch: Optional[int] = None) -> "Namespace":
        fm = FileMapper.from_offloading_spec(
            "", offloading_spec,
            blocks_per_file=offloading_spec.blocks_per_chunk,
            parallel_agnostic=True,
        )
        fields = dict(fm.get_run_config())
        cfg_obj = getattr(offloading_spec, "config", None)
        worker_bytes = int(getattr(cfg_obj, "worker_kv_bytes_per_block", 0) or 0)
        row_bytes = worker_bytes or int(getattr(offloading_spec, "block_size_bytes", cfg.row_bytes or 0))
        layout = getattr(cfg_obj, "kv_cache_layout", None) or getattr(offloading_spec, "kv_cache_layout", "direct")
        vllm_minor = getattr(offloading_spec, "vllm_minor", None)
        if vllm_minor is None:
            try:
                import vllm as _vllm
                version = getattr(_vllm, "__version__", "0.35.0")
            except ImportError:
                version = "0.35.0"
            vllm_minor = ".".join(str(version).split(".")[:2])
        weights_epoch = cfg.namespace.weights_epoch
        if weights_epoch == "fenced" and epoch is not None:
            weights_epoch = f"fenced:{epoch}"
        fields |= {
            "model_fp": cfg.namespace.model_fp,
            "hash_algo": cfg.namespace.hash_algo,
            "kv_cache_layout": layout,
            "worker_kv_bytes_per_block": row_bytes,
            "vllm_minor": vllm_minor,
            "tier_fmt": 1,
            "weights_epoch": weights_epoch,
            "tenant_partition": cfg.namespace.tenant_partition,
        }
        if cfg.namespace.weights_version_file is not None:
            fields["weights_version_file"] = cfg.namespace.weights_version_file
        return cls(fields, cfg)

    def descriptor(self, instance_id: str, created_at: str) -> dict:
        return {
            "ns_id": self.ns_id,
            "fmt": 1,
            "created_by": instance_id,
            "created_at": created_at,
            "fields": self.fields,
        }

    def to_json(self) -> str:
        return canonical_json({"ns_id": self.ns_id, "fields": self.fields})

    def parents(self, ctx: Any, keys: list[bytes]) -> list[bytes]:
        """For each key, return the previous key in the same group's prefix chain, or b''."""
        ordered = compat.prefix_keys(ctx, self.cfg.tokens_per_chunk)
        prev_map = group_parent_map(ordered, self.cfg.sliding_groups)
        return [prev_map.get(k, b"") for k in keys]
