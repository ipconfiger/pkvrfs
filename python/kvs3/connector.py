"""Optional P3 prefetch connector (gated by rollout policy)."""
from __future__ import annotations

from typing import Any

from vllm.distributed.kv_transfer.kv_connector.v1.offloading_connector import OffloadingConnector

from . import registry


class KvS3OffloadingConnector(OffloadingConnector):
    def may_load_async(self, request: Any) -> bool:
        tier = registry.get_tier()
        if tier is None:
            return False
        try:
            return bool(tier.likely_cold_hit(request.block_hashes, request.num_prompt_tokens))
        except AttributeError:
            return False
