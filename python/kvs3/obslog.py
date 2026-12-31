"""Python structured logging bridge (EN-22) and correlation helpers."""
from __future__ import annotations

import hashlib
import json
import logging
import sys
import threading
import time
from typing import Any, Optional

ENGINE_EVENTS = {
    "engine_start", "engine_stop", "engine_failed", "lifecycle", "cpu_features",
    "cpu_binding", "prefault_done", "tier_layout", "register_ok", "register_rejected",
    "miss_only_changed", "fence_changed", "snapshot_loaded", "snapshot_failed",
    "delta_gap", "kvcat_unreachable", "kvcat_recovered", "breaker_open",
    "write_breaker_open", "probe_failed", "endpoint_ejected", "endpoint_recovered",
    "load_done", "get_failed", "bw_sample", "bw_raise", "store_failed",
    "store_truncated", "report_failed", "publish_dropped", "s3_auth_rejected",
    "credentials_reloaded", "verify_failed", "rdma_degraded", "numa_bind_failed",
    "config_note", "feature_downgraded", "unsafe_feature_enabled",
    "ffi_contract_broken", "weights_verdict", "admission_deny", "tentative_timeout",
    "permits_fallback", "panic",
}
KVCAT_EVENTS = {
    "kvcat_start", "kvcat_ready", "ns_loaded", "ns_load_failed", "persist_failed",
    "fencing_probe", "lease_acquired", "lease_suspended", "lease_lost",
    "foreign_write_detected", "fence_placed", "fence_superseded",
    "takeover_quarantine_end", "claims_revoked", "permits_rebalance",
    "gc_delete_failed", "gc_parked", "evict_start", "evict_stop", "reconcile_done",
    "meter_failed", "meter_degraded", "write_gate_changed", "usage_mismatch",
    "http_request_failed", "http_request_slow", "epoch_bumped", "admin_action",
}
ALL_EVENTS = ENGINE_EVENTS | KVCAT_EVENTS

_TOP_KV = {"ns", "job_id", "req16", "key16", "ep", "status", "s3_request_id",
           "timeline", "seq", "latency_ms", "msg"}
_EVENT_KV: dict[str, set[str]] = {
    "admission_deny": {"req16", "rows", "q_bytes", "bw", "eta_s", "t_rec_s", "bias", "flags"},
    "tentative_timeout": {"req16", "rows", "waited_ms", "eta_ms"},
    "tier_layout": {"tokens_per_chunk", "tokens_per_hash", "blocks_per_chunk",
                    "tp_size", "mla_single_copy", "row_bytes", "instance_id", "miss_only"},
    "config_note": {"kind", "path", "detail"},
    "unsafe_feature_enabled": {"feature"},
    "weights_verdict": {"verdict", "expected", "actual", "content", "dir", "latency_ms"},
    "ffi_contract_broken": {"type"},
    "fence_changed": {"decision", "why", "epoch", "version", "fp", "drain_no"},
    "register_rejected": {"reason", "instance_id"},
    "load_done": {"outcome", "rows_ok", "rows", "job_id", "req16"},
    "get_failed": {"job_id", "req16", "key16", "ep", "status", "s3_request_id", "latency_ms"},
    "store_truncated": {"job_id", "rows", "written", "cause"},
    "panic": {"location"},
}
_ALL_KV_ALLOWED = {
    "rows", "q_bytes", "bw", "eta_s", "t_rec_s", "bias", "flags", "waited_ms",
    "eta_ms", "tokens_per_chunk", "tokens_per_hash", "blocks_per_chunk", "tp_size",
    "mla_single_copy", "row_bytes", "instance_id", "miss_only", "kind", "path",
    "detail", "feature", "verdict", "expected", "actual", "type", "decision",
    "why", "epoch", "version", "fp", "drain_no", "reason", "outcome", "rows_ok",
    "written", "cause", "location", "features_fp", "nonce", "boot", "state",
    "bucket", "addr", "file", "generation", "holder", "writer_epoch", "endpoint",
    "leader", "rev", "rule", "active", "lag_s", "ratio", "bytes", "ms",
    "boot_id", "inst16",
}


def req16(req_id: Any) -> str:
    return hashlib.sha256(str(req_id).encode("utf-8")).hexdigest()[:16]


def key16(key: Any) -> str:
    if isinstance(key, (bytes, bytearray, memoryview)):
        data = bytes(key)
        return hashlib.sha256(data).hexdigest()[:16]
    return str(key)[:16]


def filter_kv(event: str, kv: Optional[dict[str, Any]]) -> dict[str, Any]:
    if not kv:
        return {}
    if event in _EVENT_KV:
        allowed = _TOP_KV | _EVENT_KV[event]
    elif event in ALL_EVENTS:
        allowed = _TOP_KV | _ALL_KV_ALLOWED
    else:
        allowed = _TOP_KV
    out: dict[str, Any] = {}
    for k, v in kv.items():
        if k not in allowed or len(out) >= 12:
            continue
        if isinstance(v, bool):
            out[str(k)] = v
        elif isinstance(v, (int, float)):
            out[str(k)] = v
        elif isinstance(v, str):
            s = "".join(ch if 0x20 <= ord(ch) < 0x7f else "\\x%02x" % (ord(ch) & 0xFF)
                        for ch in v)
            out[str(k)] = s[:64]
        else:
            continue
    return out


class ModuloLimiter:
    """Per-(event, endpoint) at most one line per period; O(1), thread-safe."""

    def __init__(self, period_s: float = 1.0):
        self.period = float(period_s)
        self._mu = threading.Lock()
        self._last: dict[tuple[str, int], float] = {}
        self._suppressed: dict[tuple[str, int], int] = {}

    def admit(self, event: str, endpoint: int, now: Optional[float] = None) -> Optional[int]:
        t = time.monotonic() if now is None else float(now)
        key = (str(event), min(int(endpoint), 8))
        with self._mu:
            last = self._last.get(key)
            if last is not None and t - last < self.period:
                self._suppressed[key] = self._suppressed.get(key, 0) + 1
                return None
            n = self._suppressed.get(key, 0)
            self._suppressed[key] = 0
            self._last[key] = t
            return n

    def pending(self, event: str, endpoint: int) -> int:
        with self._mu:
            return self._suppressed.get((str(event), min(int(endpoint), 8)), 0)

    def take_summary(self, event: str, endpoint: int) -> int:
        with self._mu:
            key = (str(event), min(int(endpoint), 8))
            n = self._suppressed.get(key, 0)
            self._suppressed[key] = 0
            return n


_FALLBACK_LIMITER = ModuloLimiter(1.0)


def _native_log_event(event: str, level: str, msg: str, req: str, kv: dict[str, Any]) -> bool:
    try:
        from . import _native  # type: ignore[attr-defined]
        fn = getattr(_native, "log_event", None)
    except Exception:  # noqa: BLE001
        fn = None
    if fn is None:
        return False
    try:
        fn(event, level, msg=msg, req16=req, kv=kv)
        return True
    except Exception:  # noqa: BLE001
        return False


class ObsLogHandler(logging.Handler):
    """Translate Python log records to ``_native.log_event`` with fallback text."""

    def __init__(self, fallback: bool = False, limiter: Optional[ModuloLimiter] = None):
        super().__init__()
        self.fallback = fallback
        self.limiter = limiter or _FALLBACK_LIMITER

    def emit(self, record: logging.LogRecord) -> None:
        try:
            event = getattr(record, "event", None)
            msg = getattr(record, "msg_extra", None)
            text = record.getMessage()
            if event is None:
                for token in text.split():
                    if token.startswith("event="):
                        event = token.split("=", 1)[1].strip()
                        break
            if event is None:
                return
            event = str(event)
            kv = filter_kv(event, getattr(record, "kv", None))
            req = str(getattr(record, "req16", "") or kv.get("req16", ""))
            if msg is None:
                msg = text
            level = record.levelname.lower()
            if _native_log_event(event, level, str(msg), req, kv):
                return
            if not self.fallback:
                return
            ep = int(kv.get("ep", 8)) if isinstance(kv.get("ep", 8), int) else 8
            n = self.limiter.admit(event, ep)
            if n is None:
                return
            out = {
                "ts": round(record.created, 3), "level": level, "event": event,
                "logger": record.name, "msg": str(msg),
            }
            if req:
                out["req16"] = req
            if kv:
                out["kv"] = kv
            if n:
                out["suppressed"] = int(n)
            try:
                sys.stderr.write(json.dumps(out, sort_keys=True) + "\n")
            except Exception:  # noqa: BLE001
                pass
        except Exception:  # noqa: BLE001
            pass


def log_event(logger: logging.Logger, event: str, level: int = logging.INFO,
              msg: str = "", *, req: str = "", kv: Optional[dict[str, Any]] = None) -> None:
    logger.log(level, msg, extra={"event": event, "req16": req, "msg_extra": msg,
                                  "kv": filter_kv(event, kv)})


_LOG_LEVELS = {
    "debug": logging.DEBUG,
    "info": logging.INFO,
    "warn": logging.WARNING,
    "warning": logging.WARNING,
    "error": logging.ERROR,
    "critical": logging.CRITICAL,
}


def _kvs3_loggers() -> list[logging.Logger]:
    return [
        logging.getLogger("kvs3"),
        logging.getLogger("kvs3.tier"),
        logging.getLogger("kvs3.weights"),
        logging.getLogger("kvs3.compat"),
    ]


def configure_logging(log_level: Optional[str] = None) -> int:
    """Apply features.log_level to the Python kvs3 loggers (default info)."""
    key = str(log_level if log_level is not None else "info").strip().lower()
    level = _LOG_LEVELS.get(key, logging.INFO)
    for lg in _kvs3_loggers():
        lg.setLevel(level)
    return level


def install_logging(force: bool = False, log_level: Optional[str] = None) -> bool:
    configure_logging(log_level)
    try:
        from . import _native  # type: ignore[attr-defined]
        has_native = getattr(_native, "log_event", None) is not None
    except Exception:  # noqa: BLE001
        has_native = False
    if not has_native and not force:
        return False
    for lg in _kvs3_loggers():
        if not any(isinstance(h, ObsLogHandler) for h in lg.handlers):
            lg.addHandler(ObsLogHandler(fallback=force and not has_native))
        lg.propagate = False
    return True