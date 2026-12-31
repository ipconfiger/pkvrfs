"""Gateway rewrite plugin: strip client fields, inject salt and signed kvs3 hints."""
from __future__ import annotations

import hashlib
import hmac
import os
import secrets
import time
from typing import Any, Callable, Optional

from .. import hints
from .classify import PrefixRegistry, _body_text, _classify_full, _session_header

TENANT_KEY: dict[str, bytes] = {}
VALID_CLASSES = {"auto", "session", "shared", "never", "prefetch"}
_CLIENT_REPLAY = hints.ReplayTable()


def _salt_for(tenant: str, tenant_keys: Optional[dict[str, bytes]]) -> str:
    keys = TENANT_KEY if tenant_keys is None else tenant_keys
    if tenant not in keys:
        raise ValueError(f"unknown tenant: {tenant!r}")
    return hmac.new(keys[tenant], b"kvs3/v1", hashlib.sha256).hexdigest()


def _resolve_hmac_key(hmac_key: Optional[bytes]) -> Optional[bytes]:
    if hmac_key is not None:
        return hmac_key or None
    env = os.environ.get("KVS3_GATEWAY_HMAC_KEY")
    if env and env.strip():
        return env.strip().encode("utf-8")
    return None


def _accept_client_hints(body: dict, tenant: str, hmac_key: Optional[bytes],
                         trusted_source: bool, now: Optional[float] = None, *,
                         rid: Optional[str] = None,
                         replay: Optional[hints.ReplayTable] = None) -> Optional[dict]:
    params = body.get("kv_transfer_params")
    if not isinstance(params, dict):
        return None
    raw = params.get("kvs3")
    if not isinstance(raw, dict):
        return None
    raw_tenant = raw.get("tenant")
    if raw_tenant is not None and raw_tenant != tenant:
        return None
    if trusted_source:
        return raw
    if hmac_key is None or not rid:
        return None
    # Signed client hints must bind to this request rid and be nonce-fresh;
    # captured hints from another request are ignored (not re-signed).
    ok, _reason = hints.verify_hint(
        raw, hmac_key, now=now, req_id=rid, replay=replay if replay is not None else _CLIENT_REPLAY)
    return raw if ok else None


def rewrite(body: dict, tenant: str, *, headers: Optional[dict] = None,
            registry: Optional[PrefixRegistry] = None,
            tokenizer: Optional[Callable[[str], list[int]]] = None,
            min_load_tokens: int = 2048,
            tenant_keys: Optional[dict[str, bytes]] = None,
            hmac_key: Optional[bytes] = None,
            trusted_source: bool = False,
            now: Optional[float] = None,
            nonce: Optional[str] = None,
            rid: Optional[str] = None,
            replay: Optional[hints.ReplayTable] = None) -> dict:
    key = _resolve_hmac_key(hmac_key)
    rid = rid if rid is not None else secrets.token_hex(16)
    client = _accept_client_hints(
        body, tenant, key, trusted_source, now, rid=rid, replay=replay)
    body.pop("cache_salt", None)
    body.pop("kv_transfer_params", None)
    body.pop("request_id", None)
    body["cache_salt"] = _salt_for(tenant, tenant_keys)
    if isinstance(headers, dict):
        for k in list(headers):
            if str(k).lower() == "x-request-id":
                headers.pop(k, None)
        headers["X-Request-Id"] = rid
    session_id = _session_header(headers)
    cls, shared_len, persist = _classify_full(body, registry, tokenizer, min_load_tokens, session_id)
    max_off: Optional[int] = None
    if client is not None and client.get("class") in VALID_CLASSES:
        cls = client["class"]
        persist = bool(client.get("persist", False))
        cand = client.get("max_offload_tokens")
        if isinstance(cand, int) and not isinstance(cand, bool) and cand >= 0:
            max_off = cand
    elif cls == "shared" and shared_len:
        max_off = shared_len
    kvp: dict[str, Any] = {
        "kvs3": {"class": cls, "tenant": tenant, "persist": persist},
    }
    if max_off is not None:
        kvp["max_offload_tokens"] = max_off
    if key is not None:
        signed = {
            "v": 2,
            "class": cls,
            "tenant": tenant,
            "persist": persist,
            "max_offload_tokens": max_off,
            "ts": int(time.time() if now is None else now),
            "nonce": nonce if nonce is not None else secrets.token_hex(8),
            "digest": hints.request_digest(tenant, _body_text(body)),
            "rid": rid,
        }
        kvp["kvs3"] = hints.sign_hint(signed, key)
    body["kv_transfer_params"] = kvp
    return body


def choose_instance(session_id: str, instances: list[str],
                    loads: Optional[dict[str, int]] = None) -> str:
    if not instances:
        raise ValueError("no instances available")
    def score(inst: str) -> int:
        d = hashlib.sha256((session_id + "\x00" + inst).encode("utf-8")).digest()
        return int.from_bytes(d[:8], "big")
    ranked = sorted(instances, key=score, reverse=True)
    if loads and len(ranked) > 1:
        vals = [int(loads.get(x, 0)) for x in ranked]
        avg = sum(vals) / len(vals)
        if vals[0] > avg * 1.25:
            return ranked[1]
    return ranked[0]
