from __future__ import annotations

from typing import Any


class FileMapper:
    def __init__(self, root_dir, model_name, tokens_per_hash, blocks_per_file,
                 tp_size, pp_size, pcp_size, dcp_size, rank, dtype,
                 kv_cache_groups=None, inference_engine=None,
                 parallel_agnostic=False, replicated_layout=False,
                 canonical_format=False):
        self.root_dir = root_dir
        self.model_name = model_name
        self.tokens_per_hash = tokens_per_hash
        self.blocks_per_file = blocks_per_file
        self.tp_size = tp_size
        self.pp_size = pp_size
        self.pcp_size = pcp_size
        self.dcp_size = dcp_size
        self.rank = rank
        self.dtype = dtype
        self.kv_cache_groups = kv_cache_groups or []
        self.inference_engine = inference_engine
        self.parallel_agnostic = parallel_agnostic
        self.replicated_layout = replicated_layout
        self.canonical_format = canonical_format
        self.base_path = self._compute_base_path(root_dir, {"model_name": model_name})
        self._run_config = {
            "model_name": model_name, "tokens_per_hash": tokens_per_hash,
            "blocks_per_file": blocks_per_file,
            "kv_cache_groups": list(self.kv_cache_groups),
            "inference_engine": str(inference_engine),
            "canonical_layout": bool(canonical_format),
            "replicated_layout": bool(replicated_layout),
            "tp_size": tp_size, "pp_size": pp_size, "pcp_size": pcp_size,
            "dcp_size": dcp_size,
        }

    def _compute_base_path(self, root_dir, fields):
        model = str(fields.get("model_name", "")) if isinstance(fields, dict) else ""
        return "/".join(p for p in f"{root_dir}/{model}".split("/") if p)

    def get_config_file_path(self):
        return self.base_path + "/config.json"

    def get_file_name(self, key):
        return self.base_path + "/" + str(key)

    def get_run_config(self):
        return dict(self._run_config)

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
        obj = cls.__new__(cls)
        obj.root_dir = ""
        obj.model_name = getattr(cfg, "model_name", "mock-model") if cfg is not None else "mock-model"
        obj.tokens_per_hash = getattr(cache, "tokens_per_hash", 0) if cache is not None else 0
        obj.blocks_per_file = blocks_per_file
        obj.tp_size = getattr(parallel, "tp_size", 1) if parallel is not None else 1
        obj.pp_size = 1
        obj.pcp_size = 1
        obj.dcp_size = 1
        obj.rank = 0
        obj.dtype = "bfloat16"
        obj.kv_cache_groups = kv_groups
        obj.inference_engine = "vllm"
        obj.parallel_agnostic = bool(parallel_agnostic)
        obj.replicated_layout = bool(getattr(spec, "replicated_layout", False))
        obj.canonical_format = bool(getattr(cfg, "canonical_layout", False)) if cfg is not None else False
        obj.base_path = base_path
        obj._run_config = {
            "model_name": obj.model_name,
            "tokens_per_hash": obj.tokens_per_hash,
            "blocks_per_file": blocks_per_file,
            "kv_cache_groups": kv_groups,
            "inference_engine": "vllm",
            "canonical_layout": obj.canonical_format,
            "replicated_layout": obj.replicated_layout,
            "tp_size": obj.tp_size, "pp_size": 1, "pcp_size": 1, "dcp_size": 1,
        }
        return obj
