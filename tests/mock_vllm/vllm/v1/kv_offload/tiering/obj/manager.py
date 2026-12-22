from __future__ import annotations

from vllm.v1.kv_offload.file_mapper import FileMapper
from vllm.v1.kv_offload.tiering.base import SecondaryTierManager


class ObjectStoreSecondaryTierManager(SecondaryTierManager):
    def __init__(self, offloading_spec=None, tier_type=None, *, base_path: str = "/kv//model/", **kwargs):
        super().__init__(offloading_spec, tier_type, **kwargs)
        self._file_mapper = FileMapper(base_path, {"model_name": "mock"})
