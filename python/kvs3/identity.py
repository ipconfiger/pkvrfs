"""Stable instance identity, fleet-key HMAC tokens and secret-file rotation (AV-09/AV-12).

The Rust engine performs the actual HTTP control-plane calls; these Python
helpers provide the same identity/token/rotation rules for the tier config,
deployment tools and unit tests.
"""
from __future__ import annotations

import base64
import hashlib
import hmac
import json
import os
import secrets
import stat
import threading
import time
from typing import Any, Callable, Optional

from . import compat

INSTANCE_TOKEN_PREFIX = b"kvs3-inst-v1\0"
DUPLICATE_RETRY_S = 2.0
DUPLICATE_RETRIES = 5
DUPLICATE_SLOW_S = 60.0

_BOOT_ID = secrets.token_hex(8)


def new_boot_id() -> str:
    return secrets.token_hex(8)


def boot_id() -> str:
    return _BOOT_ID


def inst16(instance_id: str) -> str:
    return hashlib.sha256(str(instance_id).encode("utf-8")).hexdigest()[:16]


def boot8(value: Optional[str] = None) -> str:
    return str(value if value is not None else _BOOT_ID)[:8]


def default_prefix(env: Any = None, cgroup: str = "/proc/self/cgroup") -> str:
    return compat._default_prefix(env, cgroup)


def canon_id(raw: str) -> str:
    return compat._canon_id(raw)


def instance_id_for(spec: Any, explicit: str = "", env: Any = None) -> str:
    return compat.spec_instance_id(spec, explicit, env)


def derive_instance_token(fleet_key: bytes, instance_id: str) -> str:
    """base64url(HMAC-SHA256(K_fleet, "kvs3-inst-v1\0" || instance_id))."""
    if isinstance(fleet_key, str):
        fleet_key = fleet_key.encode("utf-8")
    mac = hmac.new(bytes(fleet_key), INSTANCE_TOKEN_PREFIX + str(instance_id).encode("utf-8"),
                   hashlib.sha256).digest()
    return base64.urlsafe_b64encode(mac).rstrip(b"=").decode("ascii")


def verify_instance_token(token: str, instance_id: str,
                          fleet_keys: tuple[bytes, ...] | list[bytes] | bytes) -> bool:
    keys: tuple[bytes, ...]
    if isinstance(fleet_keys, (bytes, bytearray, str)):
        keys = (fleet_keys.encode("utf-8") if isinstance(fleet_keys, str) else bytes(fleet_keys),)
    else:
        keys = tuple(k.encode("utf-8") if isinstance(k, str) else bytes(k) for k in fleet_keys)
    for key in keys:
        want = derive_instance_token(key, instance_id)
        if hmac.compare_digest(token, want):
            return True
    return False


def registration_headers(token: str, instance_id: str) -> dict[str, str]:
    return {
        "Authorization": f"Bearer {token}",
        "X-KVS3-Instance": str(instance_id),
    }


def duplicate_retry_delay(attempt: int) -> float:
    return DUPLICATE_RETRY_S if attempt < DUPLICATE_RETRIES else DUPLICATE_SLOW_S


def _registration_field_reason(field: str) -> str:
    """Mirror Rust register_field_reason for kvcat 409 field lists."""
    if field == "bucket":
        return "bucket"
    if field == "ns_id":
        return "ns_id"
    if field in ("duplicate_instance", "duplicate", "instance"):
        return "duplicate_instance"
    return "descriptor"


def parse_registration_error(status: int, body: Any = None) -> Optional[str]:
    """Map a kvcat registration rejection to register_rejected_total reason."""
    if status == 409:
        payload: Any = body
        if isinstance(body, (str, bytes, bytearray)):
            text = body.decode("utf-8", errors="replace") if not isinstance(body, str) else body
            try:
                payload = json.loads(text)
            except ValueError:
                payload = None
        else:
            text = str(body or "")
        if isinstance(payload, dict):
            fields = payload.get("fields")
            if isinstance(fields, list) and fields:
                reasons = [_registration_field_reason(str(f)) for f in fields]
                for preferred in ("duplicate_instance", "bucket", "ns_id", "descriptor"):
                    if preferred in reasons:
                        return preferred
                return reasons[0]
            err = payload.get("error")
            if isinstance(err, str) and err:
                text = err
            elif payload.get("status") == "mismatch":
                return "descriptor"
        if "duplicate_instance" in text or "duplicate" in text:
            return "duplicate_instance"
        for reason in ("descriptor", "bucket", "row_bytes", "seg2_read"):
            if reason in text:
                return reason
        return "conflict"
    if status == 400:
        return "bad_request"
    if status in (401, 403):
        return "auth"
    return None


def _secret_generation(keys: tuple[bytes, ...]) -> float:
    digest = hashlib.sha256(b"\n".join(keys)).hexdigest()[:8]
    return float(int(digest, 16))


class SecretFile:
    """At most two-line secret file with mtime/inode/size polling (current, previous)."""

    MAX_LINES = 2
    metric_kind = "secret"

    def __init__(self, path: Optional[str], *, min_len: int = 1,
                 hex_only: bool = False, metrics: Any = None,
                 on_reload: Optional[Callable[[], None]] = None):
        self.path = path
        self.min_len = min_len
        self.hex_only = hex_only
        self.metrics = metrics
        self._on_reload = on_reload
        self._mu = threading.Lock()
        self._keys: tuple[bytes, ...] = ()
        self._stamp: Any = None
        self._stopped = False
        self._evt = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._last_reload_fail = 0.0
        if path is not None:
            self.reload()
            self._thread = threading.Thread(target=self._run, name="kvs3-secret-file",
                                            daemon=True)
            self._thread.start()

    @staticmethod
    def _valid_line(line: str, min_len: int, hex_only: bool) -> bool:
        if len(line) < min_len:
            return False
        if hex_only:
            try:
                int(line, 16)
            except ValueError:
                return False
        return True

    def _read(self) -> Optional[tuple[bytes, ...]]:
        if self.path is None:
            return None
        try:
            st = os.stat(self.path)
        except OSError:
            return None
        if not stat.S_ISREG(st.st_mode) or stat.S_IMODE(st.st_mode) != 0o600:
            return None
        if st.st_uid != os.geteuid():
            return None
        try:
            with open(self.path, "r", encoding="utf-8") as fh:
                raw = fh.read()
        except (OSError, UnicodeError):
            return None
        lines = [ln.strip() for ln in raw.splitlines() if ln.strip()]
        if not lines or len(lines) > self.MAX_LINES:
            return None
        if any(not self._valid_line(ln, self.min_len, self.hex_only) for ln in lines):
            return None
        return tuple(ln.encode("utf-8") for ln in lines)

    def _stamp_now(self) -> Any:
        if self.path is None:
            return None
        try:
            st = os.stat(self.path)
        except OSError:
            return None
        return (st.st_ino, st.st_mtime_ns, st.st_size)

    def reload(self, force: bool = False) -> bool:
        path = self.path
        if path is None:
            return False
        stamp = self._stamp_now()
        if not force and stamp == self._stamp and self._keys:
            return False
        keys = self._read()
        if keys is None:
            self._last_reload_fail = time.monotonic()
            if self.metrics is not None:
                # The file label is bounded by the configured secret files.
                self.metrics.inc("secret_reload_failed_total", {"file": str(path)})
            return False
        with self._mu:
            self._keys = keys
            self._stamp = stamp
        if self.metrics is not None:
            self.metrics.set_gauge(
                "secret_generation", {"file": str(path)}, _secret_generation(keys))
        if self._on_reload is not None:
            self._on_reload()
        return True

    def _run(self) -> None:
        while not self._stopped:
            self.reload()
            self._evt.wait(1.0)
            self._evt.clear()

    def keys(self) -> tuple[bytes, ...]:
        with self._mu:
            return self._keys

    def current(self) -> Optional[bytes]:
        keys = self.keys()
        return keys[0] if keys else None

    def stop(self) -> None:
        self._stopped = True
        self._evt.set()
        if self._thread is not None and self._thread.is_alive():
            self._thread.join(timeout=1.0)


class TokenFile:
    """Engine catalog token file: shared/single token or per-instance lines."""

    def __init__(self, path: Optional[str], instance_id: str = "",
                 metrics: Any = None):
        self.path = path
        self.instance_id = instance_id
        self.metrics = metrics
        self._mu = threading.Lock()
        self._stamp: Any = None
        self._shared: tuple[str, ...] = ()
        self._by_instance: dict[str, str] = {}
        self._last_401_reload = -1.0
        self._stopped = False
        self._evt = threading.Event()
        self._thread: Optional[threading.Thread] = None
        if path is not None:
            self.reload()
            self._thread = threading.Thread(target=self._run, name="kvs3-token-file",
                                            daemon=True)
            self._thread.start()

    def _parse(self, raw: str) -> Optional[tuple[tuple[str, ...], dict[str, str]]]:
        lines = [ln.strip() for ln in raw.splitlines() if ln.strip()]
        if not lines:
            return None
        paired: dict[str, str] = {}
        single: list[str] = []
        for ln in lines:
            parts = ln.split()
            if len(parts) == 2:
                paired[parts[0]] = parts[1]
            elif len(parts) == 1:
                single.append(parts[0])
            else:
                return None
        if paired and single:
            return None
        if paired:
            return (), paired
        if len(single) > 2:
            return None
        return tuple(single), {}

    def _stamp_now(self) -> Any:
        if self.path is None:
            return None
        try:
            st = os.stat(self.path)
        except OSError:
            return None
        return (st.st_ino, st.st_mtime_ns, st.st_size)

    def reload(self, force: bool = False) -> bool:
        if self.path is None:
            return False
        stamp = self._stamp_now()
        if not force and stamp == self._stamp and (self._shared or self._by_instance):
            return False
        try:
            st = os.stat(self.path)
            if not stat.S_ISREG(st.st_mode) or stat.S_IMODE(st.st_mode) != 0o600:
                raise OSError("bad permissions")
            if st.st_uid != os.geteuid():
                raise OSError("bad owner")
            with open(self.path, "r", encoding="utf-8") as fh:
                parsed = self._parse(fh.read())
        except (OSError, UnicodeError):
            parsed = None
        if parsed is None:
            if self.metrics is not None:
                # The file label is bounded by the configured secret files.
                self.metrics.inc("secret_reload_failed_total", {"file": str(self.path)})
            return False
        with self._mu:
            self._shared, self._by_instance = parsed
            self._stamp = stamp
        if self.metrics is not None:
            shared, by_inst = parsed
            lines = list(shared) or [f"{k} {by_inst[k]}" for k in sorted(by_inst)]
            self.metrics.set_gauge(
                "secret_generation", {"file": str(self.path)},
                _secret_generation(tuple(ln.encode("utf-8") for ln in lines)))
        return True

    def _run(self) -> None:
        while not self._stopped:
            self.reload()
            self._evt.wait(1.0)
            self._evt.clear()

    def current_token(self, instance_id: Optional[str] = None) -> Optional[str]:
        iid = self.instance_id if instance_id is None else instance_id
        with self._mu:
            if self._by_instance:
                return self._by_instance.get(iid)
            return self._shared[0] if self._shared else None

    def on_unauthorized(self, now: Optional[float] = None,
                        instance_id: Optional[str] = None) -> Optional[str]:
        """Immediately re-read once per second after a 401; return token to retry."""
        t = time.monotonic() if now is None else now
        if self._last_401_reload >= 0 and t - self._last_401_reload < 1.0:
            return None
        self._last_401_reload = t
        old = self.current_token(instance_id)
        self.reload(force=True)
        new = self.current_token(instance_id)
        if new is None:
            return old
        return new

    def stop(self) -> None:
        self._stopped = True
        self._evt.set()
        if self._thread is not None and self._thread.is_alive():
            self._thread.join(timeout=1.0)


class FleetKeyFile(SecretFile):
    metric_kind = "fleet"

    def __init__(self, path: Optional[str] = None, metrics: Any = None):
        super().__init__(path, min_len=64, hex_only=True, metrics=metrics)

    def current_keys(self) -> tuple[bytes, ...]:
        return self.keys()
