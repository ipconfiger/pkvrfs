from __future__ import annotations

from typing import Any


class FileMapper:
    def __init__(self, base_path: str, run_config: dict):
        self.base_path = base_path
        self._run_config = dict(run_config)

    @classmethod
    def from_offloading_spec(cls, base_path: str, spec: Any, blocks_per_file: int = 1,
                             parallel_agnostic: bool = True) -> "FileMapper":
        cfg = {
            "model_name": getattr(spec, "model_name", "mock-model"),
            "tokens_per_hash": getattr(spec, "tokens_per_chunk", getattr(spec, "tokens_per_hash", 64)),
            "blocks_per_file": blocks_per_file,
            "kv_cache_groups": list(getattr(spec, "kv_cache_groups", [{"id": 0}])),
            "inference_engine": "vllm",
            "canonical_layout": bool(getattr(spec, "canonical_layout", False)),
            "replicated_layout": bool(getattr(spec, "replicated_layout", False)),
            "tp_size": getattr(spec, "tp_size", 1),
            "pp_size": 1, "pcp_size": 1, "dcp_size": 1,
        }
        return cls(base_path, cfg)

    def get_run_config(self) -> dict:
        return dict(self._run_config)
