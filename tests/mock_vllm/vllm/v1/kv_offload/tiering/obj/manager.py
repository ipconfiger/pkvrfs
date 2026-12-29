from __future__ import annotations

from vllm.v1.kv_offload.file_mapper import FileMapper
from vllm.v1.kv_offload.tiering.base import SecondaryTierManager


class ObjectStoreSecondaryTierManager(SecondaryTierManager):
    __slots__ = ("_file_mapper",)
    __abstractmethods__ = frozenset()

    def __init__(self, offloading_spec, primary_kv_view, tier_type, store_config,
                 prefix=None, io_threads=None, enable_kv_events=False,
                 locality=None, backpressure_detector=None,
                 access_mode="readwrite", **kwargs):
        base_path = kwargs.pop("base_path", "/kv//model/")
        super().__init__(offloading_spec, primary_kv_view, tier_type,
                         backpressure_detector, access_mode, **kwargs)
        self._file_mapper = FileMapper.__new__(FileMapper)
        self._file_mapper.base_path = base_path
        self._file_mapper._run_config = {"model_name": "mock"}

    def _exists(self, obj_key):
        return False

    def _poll_active_transfers(self):
        return []

    def _probe_connectivity(self):
        return False

    def _submit_transfer(self, job_id, block_ids, obj_keys, op):
        return None

    def drain_jobs(self):
        return None

    def get_finished_jobs(self):
        return []

    def lookup(self, key, req_context):
        return None

    def on_request_finished(self, req_context):
        return None

    def on_schedule_end(self, context):
        return None

    def shutdown(self):
        return None

    def submit_load(self, job_metadata):
        return None

    def submit_store(self, job_metadata):
        return None

    def take_events(self):
        return ()
