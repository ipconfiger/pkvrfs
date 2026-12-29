"""Optional P3 prefetch connector: queued-request load probe (DP-17)."""
from __future__ import annotations

from typing import Any

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import OffloadingConnector

from . import registry


class KvS3OffloadingConnector(OffloadingConnector):
    def may_load_async(self, request: Any) -> bool:
        tier = registry.get_tier()
        if tier is None:
            return False
        kcm = getattr(self, "_kv_cache_manager", None)
        if kcm is None:
            return False
        getter = getattr(kcm, "get_num_cached_tokens", None)
        if getter is None:
            return False
        fn = getattr(tier, "may_load_cold", None)
        if fn is None:
            return False
        try:
            return bool(fn(request, getter))
        except Exception:  # noqa: BLE001
            return False
