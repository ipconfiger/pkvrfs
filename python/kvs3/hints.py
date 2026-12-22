"""HMAC-signed kvs3 client hints shared by the gateway and request parser."""
from __future__ import annotations

import hashlib
import hmac
import time
from typing import Any, Optional

HINT_MAX_AGE_S = 300
_REQUIRED_TYPES = ("class", "tenant", "persist", "max_offload_tokens", "ts", "nonce", "digest", "sig")


def _canonical(data: dict) -> str:
    tenant = data.get("tenant")
    tenant_s = "" if tenant is None else str(tenant)
    max_off = data.get("max_offload_tokens")
    max_s = "" if max_off is None else str(int(max_off))
    persist = "true" if data.get("persist") else "false"
    return "\n".join([
        "kvs3-hint-v1",
        tenant_s,
        str(data.get("class", "")),
        persist,
        max_s,
        str(data.get("ts", "")),
        str(data.get("nonce", "")),
        str(data.get("digest", "")),
    ])


def request_digest(*parts: Any) -> str:
    h = hashlib.sha256()
    for p in parts:
        h.update(str(p).encode("utf-8"))
        h.update(b"\x00")
    return h.hexdigest()


def sign_hint(data: dict, key: bytes) -> dict:
    out = dict(data)
    sig = hmac.new(key, _canonical(out).encode("utf-8"), hashlib.sha256).hexdigest()
    out["sig"] = sig
    return out


def verify_hint(data: Any, key: Optional[bytes], *, now: Optional[float] = None) -> tuple[bool, str]:
    if not key:
        return False, "missing_key"
    if not isinstance(data, dict):
        return False, "bad_fields"
    for name in _REQUIRED_TYPES:
        if name not in data:
            return False, "missing_sig" if name == "sig" else "bad_fields"
    if not isinstance(data.get("class"), str) or not isinstance(data.get("persist"), bool):
        return False, "bad_fields"
    tenant = data.get("tenant")
    if tenant is not None and not isinstance(tenant, str):
        return False, "bad_fields"
    max_off = data.get("max_offload_tokens")
    if max_off is not None and (isinstance(max_off, bool) or not isinstance(max_off, int) or max_off < 0):
        return False, "bad_fields"
    ts = data.get("ts")
    if isinstance(ts, bool) or not isinstance(ts, int):
        return False, "bad_fields"
    t_now = time.time() if now is None else now
    if abs(t_now - ts) > HINT_MAX_AGE_S:
        return False, "expired"
    nonce = data.get("nonce")
    digest = data.get("digest")
    sig = data.get("sig")
    if not isinstance(nonce, str) or not nonce or not isinstance(digest, str) or not digest:
        return False, "bad_fields"
    if not isinstance(sig, str) or not sig:
        return False, "missing_sig"
    expected = hmac.new(key, _canonical(data).encode("utf-8"), hashlib.sha256).hexdigest()
    if not hmac.compare_digest(sig, expected):
        return False, "bad_sig"
    return True, "ok"
