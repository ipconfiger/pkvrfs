from __future__ import annotations

from typing import Any


class FileMapper:
    def __init__(self, base_path: str, run_config: dict):
        self.base_path = base_path
        self._run_config = dict(run_config)

    @classmethod
    def from_offloading_spec(cls, base_path: str, spec: Any, blocks_per_file: int = 1,
                             parallel_agnostic: bool = True) -> "FileMapper":
        cfg = getattr(spec, "config", None)
        cache = getattr(cfg, "cache", None) if cfg is not None else None
        parallel = getattr(cfg, "parallel", None) if cfg is not None else None
        groups = list(getattr(cache, "groups", None) or []) if cache is not None else []
        if not groups and cfg is not None:
            groups = list(getattr(cfg, "groups", None) or [])
        kv_groups = []
        for g in groups:
            if isinstance(g, dict):
                kv_groups.append(dict(g))
            else:
                kv_groups.append({
                    "group_id": getattr(g, "group_id", 0),
                    "tokens_per_block": getattr(g, "tokens_per_block", 0),
                    "sliding_window_size_in_chunks": getattr(g, "sliding_window_size_in_chunks", None),
                })
        run_cfg = {
            "model_name": getattr(cfg, "model_name", "mock-model") if cfg is not None else "mock-model",
            "tokens_per_hash": getattr(cache, "tokens_per_hash", 0) if cache is not None else 0,
            "blocks_per_file": blocks_per_file,
            "kv_cache_groups": kv_groups,
            "inference_engine": "vllm",
            "canonical_layout": bool(getattr(cfg, "canonical_layout", False)) if cfg is not None else False,
            "replicated_layout": bool(getattr(spec, "replicated_layout", False)),
            "tp_size": getattr(parallel, "tp_size", 1) if parallel is not None else 1,
            "pp_size": 1, "pcp_size": 1, "dcp_size": 1,
        }
        return cls(base_path, run_cfg)

    def get_run_config(self) -> dict:
        return dict(self._run_config)
