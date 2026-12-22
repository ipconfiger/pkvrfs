"""P0 baseline fallback that normalizes the built-in obj tier's base path."""
from __future__ import annotations

from vllm.v1.kv_offload.tiering.obj.manager import ObjectStoreSecondaryTierManager


class NormalizedObjTier(ObjectStoreSecondaryTierManager):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        fm = self._file_mapper
        fm.base_path = "/".join(p for p in fm.base_path.split("/") if p)
