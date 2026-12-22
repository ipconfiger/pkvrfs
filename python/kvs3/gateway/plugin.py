"""Gateway rewrite plugin: strip client fields, inject salt and kvs3 hints."""
from __future__ import annotations

import hashlib
import hmac
from typing import Any, Callable, Optional

from .classify import PrefixRegistry, _classify_full, _session_header, tokenize_text

TENANT_KEY: dict[str, bytes] = {}


def _salt_for(tenant: str, tenant_keys: Optional[dict[str, bytes]]) -> str:
    keys = TENANT_KEY if tenant_keys is None else tenant_keys
    if tenant not in keys:
        raise ValueError(f"unknown tenant: {tenant!r}")
    return hmac.new(keys[tenant], b"kvs3/v1", hashlib.sha256).hexdigest()


def rewrite(body: dict, tenant: str, *, headers: Optional[dict] = None,
            registry: Optional[PrefixRegistry] = None,
            tokenizer: Callable[[str], list[int]] = tokenize_text,
            min_load_tokens: int = 2048,
            tenant_keys: Optional[dict[str, bytes]] = None) -> dict:
    body.pop("cache_salt", None)
    body.pop("kv_transfer_params", None)
    body["cache_salt"] = _salt_for(tenant, tenant_keys)
    session_id = _session_header(headers)
    cls, shared_len, persist = _classify_full(body, registry, tokenizer, min_load_tokens, session_id)
    kvp: dict[str, Any] = {
        "kvs3": {"class": cls, "tenant": tenant, "persist": persist},
    }
    if cls == "shared" and shared_len:
        kvp["max_offload_tokens"] = shared_len
    body["kv_transfer_params"] = kvp
    return body


def choose_instance(session_id: str, instances: list[str]) -> str:
    if not instances:
        raise ValueError("no instances available")
    digest = hashlib.sha256(session_id.encode("utf-8")).digest()
    idx = int.from_bytes(digest[:8], "big") % len(instances)
    return instances[idx]
