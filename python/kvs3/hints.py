"""HMAC-signed kvs3 client hints shared by the gateway and request parser (SE-05 v2)."""
from __future__ import annotations

import collections
import hashlib
import hmac
import os
import re
import secrets
import stat
import threading
import time
from typing import Any, Optional

HINT_MAX_AGE_S = 60
HINT_VERSION = 2
_REQUIRED_TYPES = ("v", "class", "tenant", "persist", "max_offload_tokens", "ts",
                   "nonce", "digest", "rid", "sig")
_RID_RE = re.compile(r"^[0-9a-f]{32}\Z")
_TAIL = re.compile(r"-[0-9a-f]{8}\Z")
_CHILD = re.compile(r"(\d+)_")


def _has_control(value: str) -> bool:
    return any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in value)


def _utf8_ok(value: str, max_bytes: Optional[int] = None) -> bool:
    try:
        raw = value.encode("utf-8")
    except UnicodeError:
        return False
    return max_bytes is None or len(raw) <= max_bytes


_HEX_CHARS = frozenset("0123456789abcdefABCDEF")


def _is_hex64(value: str) -> bool:
    return len(value) == 64 and all(ch in _HEX_CHARS for ch in value)


def _canonical(data: dict) -> str:
    tenant = data.get("tenant")
    tenant_s = "" if tenant is None else str(tenant)
    max_off = data.get("max_offload_tokens")
    max_s = "" if max_off is None else str(int(max_off))
    persist = "true" if data.get("persist") else "false"
    return "\n".join([
        "kvs3-hint-v2",
        tenant_s,
        str(data.get("class", "")),
        persist,
        max_s,
        str(data.get("ts", "")),
        str(data.get("nonce", "")),
        str(data.get("digest", "")),
        str(data.get("rid", "")),
    ])


def request_digest(*parts: Any) -> str:
    h = hashlib.sha256()
    for p in parts:
        h.update(str(p).encode("utf-8"))
        h.update(b"\x00")
    return h.hexdigest()


def sign_hint(data: dict, key: bytes, *, rid: Optional[str] = None) -> dict:
    out = dict(data)
    out.setdefault("v", HINT_VERSION)
    if rid is not None:
        out["rid"] = rid
    elif "rid" not in out:
        out["rid"] = secrets.token_hex(16)
    sig = hmac.new(key, _canonical(out).encode("utf-8"), hashlib.sha256).hexdigest()
    out["sig"] = sig
    return out


def bind(req_id: str, rid: str) -> Optional[tuple[str, str]]:
    """Return (stem, variant) if rid is a delimited complete piece of req_id."""
    if not isinstance(req_id, str) or not isinstance(rid, str) or not rid:
        return None
    at = req_id.find(rid)
    if at < 0:
        return None
    end = at + len(rid)
    if at and req_id[at - 1] not in "-_":
        return None
    if end < len(req_id) and req_id[end] not in "-_":
        return None
    m = _CHILD.match(req_id, 0, at)
    stem = req_id[m.end() if m else 0:end]
    child = m.group(1) if m else ""
    variant = f"{child}|{_TAIL.sub('', req_id[end:])}"
    return stem, variant


class ReplayTable:
    """nonce -> (expiry, stem, seen variants); scheduler-thread only."""

    CAP = 65_536
    HOLD_S = 120.0
    MAX_VARIANTS = 1_024

    def __init__(self) -> None:
        self._d: "collections.OrderedDict[str, tuple[float, str, set[str]]]" = collections.OrderedDict()

    def _expire(self, now: float) -> None:
        while self._d:
            first_key = next(iter(self._d))
            exp = self._d[first_key][0]
            if exp > now:
                break
            self._d.popitem(last=False)

    def admit(self, nonce: str, stem: str, variant: str, now: float) -> bool:
        self._expire(now)
        e = self._d.get(nonce)
        if e is None:
            if len(self._d) >= self.CAP:
                self._d.popitem(last=False)
            self._d[nonce] = (now + self.HOLD_S, stem, {variant})
            return True
        if e[1] != stem or variant in e[2] or len(e[2]) >= self.MAX_VARIANTS:
            return False
        e[2].add(variant)
        return True

    def clear(self) -> None:
        self._d.clear()


def _check_common_fields(data: dict) -> Optional[str]:
    for name in _REQUIRED_TYPES:
        if name not in data:
            return "missing_sig" if name == "sig" else "bad_fields"
    v = data.get("v")
    if isinstance(v, bool) or not isinstance(v, int):
        return "bad_fields"
    cls = data.get("class")
    if not isinstance(cls, str) or not cls or not _utf8_ok(cls) or _has_control(cls):
        return "bad_fields"
    persist = data.get("persist")
    if not isinstance(persist, bool):
        return "bad_fields"
    tenant = data.get("tenant")
    if tenant is not None:
        if (not isinstance(tenant, str) or not _utf8_ok(tenant, 128)
                or _has_control(tenant)):
            return "bad_fields"
    max_off = data.get("max_offload_tokens")
    if max_off is not None and (isinstance(max_off, bool) or not isinstance(max_off, int) or max_off < 0):
        return "bad_fields"
    ts = data.get("ts")
    if isinstance(ts, bool) or not isinstance(ts, int):
        return "bad_fields"
    nonce = data.get("nonce")
    if (not isinstance(nonce, str) or not (8 <= len(nonce) <= 64)
            or not _utf8_ok(nonce) or _has_control(nonce)):
        return "bad_fields"
    digest = data.get("digest")
    if (not isinstance(digest, str) or not digest or len(digest) > 64
            or not _utf8_ok(digest) or _has_control(digest)):
        return "bad_fields"
    rid = data.get("rid")
    if not isinstance(rid, str) or not _RID_RE.match(rid):
        return "bad_fields"
    sig = data.get("sig")
    if not isinstance(sig, str) or not sig:
        return "missing_sig" if isinstance(sig, str) else "bad_fields"
    if _has_control(sig) or not _is_hex64(sig):
        return "bad_fields"
    return None


def verify_hint(data: Any, key: Any, *, now: Optional[float] = None,
                req_id: Optional[str] = None, replay: Optional[ReplayTable] = None,
                monotonic_now: Optional[float] = None) -> tuple[bool, str]:
    if key is None or (isinstance(key, (bytes, bytearray, str)) and not key) or (
            isinstance(key, (list, tuple)) and not key):
        return False, "missing_key"
    if isinstance(key, str):
        key_list: tuple[bytes, ...] = (key.encode("utf-8"),)
    elif isinstance(key, (bytes, bytearray)):
        key_list = (bytes(key),)
    else:
        key_list = tuple(bytes(k) if not isinstance(k, str) else k.encode("utf-8") for k in key)
    if not isinstance(data, dict):
        return False, "bad_fields"
    bad = _check_common_fields(data)
    if bad is not None:
        return False, bad
    if data.get("v") != HINT_VERSION:
        return False, "version"
    t_now = time.time() if now is None else now
    if abs(t_now - int(data["ts"])) > HINT_MAX_AGE_S:
        return False, "expired"
    try:
        canonical = _canonical(data).encode("utf-8")
        sig_bytes = data["sig"].encode("ascii")
    except (UnicodeError, TypeError):
        return False, "bad_fields"
    expected = hmac.new(key_list[0], canonical, hashlib.sha256).digest()
    matched = hmac.compare_digest(sig_bytes, expected.hex().encode("ascii"))
    for k in key_list[1:]:
        if not matched:
            alt = hmac.new(k, canonical, hashlib.sha256).digest()
            matched = hmac.compare_digest(sig_bytes, alt.hex().encode("ascii"))
    if not matched:
        return False, "bad_sig"
    if req_id is not None:
        bound = bind(req_id, str(data["rid"]))
        if bound is None:
            return False, "rid_mismatch"
        if replay is not None:
            stem, variant = bound
            m_now = time.monotonic() if monotonic_now is None else monotonic_now
            if not replay.admit(str(data["nonce"]), stem, variant, m_now):
                return False, "replay"
    return True, "ok"


class HintKeys:
    """Caches up to two HMAC keys from env/file without per-request file I/O."""

    def __init__(self, file_path: Optional[str] = None, metrics: Any = None,
                 env_name: str = "KVS3_GATEWAY_HMAC_KEY"):
        self._path = file_path
        self._metrics = metrics
        self._env_name = env_name
        self._mu = threading.Lock()
        self._keys: tuple[bytes, ...] = ()
        self._stamp: Any = None
        self._stopped = False
        self._evt = threading.Event()
        self._thread: Optional[threading.Thread] = None
        env = os.environ.get(env_name)
        if env:
            key = env.strip().encode("utf-8")
            self._keys = (key,) if key else ()
            self._from_env = True
        else:
            self._from_env = False
            self._poll_once()
            self._thread = threading.Thread(target=self._run, name="kvs3-hint-keys", daemon=True)
            self._thread.start()

    def _poll_once(self) -> None:
        if self._from_env or self._path is None:
            return
        try:
            st = os.stat(self._path)
        except OSError:
            if self._stamp is not None:
                self._record_fail()
                self._stamp = None
            return
        if (not stat.S_ISREG(st.st_mode) or stat.S_IMODE(st.st_mode) != 0o600
                or st.st_uid != os.geteuid()):
            self._record_fail()
            return
        stamp = (st.st_ino, st.st_mtime_ns, st.st_size)
        if stamp == self._stamp and self._keys:
            return
        try:
            with open(self._path, "r", encoding="utf-8") as fh:
                raw = fh.read()
        except (OSError, UnicodeError):
            self._record_fail()
            return
        lines = [ln.strip() for ln in raw.splitlines() if ln.strip()]
        if not lines or len(lines) > 2:
            self._record_fail()
            return
        keys = tuple(ln.encode("utf-8") for ln in lines)
        with self._mu:
            self._keys = keys
            self._stamp = stamp

    def _record_fail(self) -> None:
        if self._metrics is not None:
            try:
                self._metrics.inc("hints_rejected_total", {"reason": "key_reload_failed"})
            except Exception:  # noqa: BLE001
                pass

    def _run(self) -> None:
        while not self._stopped:
            try:
                self._poll_once()
            except Exception:  # noqa: BLE001 - keep rotation thread alive
                self._record_fail()
            self._evt.wait(1.0)
            self._evt.clear()

    def current(self) -> tuple[bytes, ...]:
        with self._mu:
            return self._keys

    def stop(self) -> None:
        self._stopped = True
        self._evt.set()
        if self._thread is not None and self._thread.is_alive():
            self._thread.join(timeout=1.0)
