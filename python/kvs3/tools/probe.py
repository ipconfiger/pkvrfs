"""kvs3 probe live|ready|tier (EN-28).

Return codes: 0 condition true, 10 confirmed false, 3 unknown/undecidable.
(C212 CLI contract: missing state is unknown=3, never 10.)
"""
from __future__ import annotations

import argparse
import contextlib
import fcntl
import json
import os
import re
import secrets
import socket
import time
import urllib.error
import urllib.request
from typing import Any, Callable, Iterator, Optional

DEFAULT_STATE_DIR = "/run/kvs3-serve"
UNKNOWN = 3
DEFAULT_STARTUP_TIMEOUT_S = 1800.0
DEFAULT_DEEP_TIMEOUT_S = 20.0
DEFAULT_DEEP_DEAD_AFTER_S = 180.0
PROBE_CACHE_S = 60.0


def default_state_dir() -> str:
    """Resolve state directory from EN-28 env (dynamic for CLI subprocesses)."""
    explicit = os.environ.get("KVS3_SERVE_STATE_FILE")
    if explicit:
        return os.path.dirname(os.path.abspath(explicit))
    return os.environ.get("KVS3_SERVE_STATE_DIR", DEFAULT_STATE_DIR)


def state_path(state_dir: str) -> str:
    explicit = os.environ.get("KVS3_SERVE_STATE_FILE")
    if explicit and os.path.abspath(state_dir) == os.path.dirname(os.path.abspath(explicit)):
        return explicit
    return os.path.join(state_dir, "state.json")


def lock_path(state_dir: str) -> str:
    return os.path.join(state_dir, "state.lock")


def read_state(state_dir: str) -> Optional[dict[str, Any]]:
    path = state_path(state_dir)
    try:
        with open(path, "r", encoding="utf-8") as fh:
            data = json.load(fh)
        return data if isinstance(data, dict) else None
    except (OSError, ValueError):
        return None


def write_state(state_dir: str, state: dict[str, Any]) -> None:
    os.makedirs(state_dir, exist_ok=True)
    path = state_path(state_dir)
    tmp = path + f".tmp.{os.getpid()}"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(state, fh, sort_keys=True)
    os.replace(tmp, path)


@contextlib.contextmanager
def state_lock(state_dir: str) -> Iterator[None]:
    os.makedirs(state_dir, exist_ok=True)
    lpath = lock_path(state_dir)
    fd = os.open(lpath, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)


def update_state(state_dir: str, mutator: Callable[[dict[str, Any]], None]) -> Optional[dict[str, Any]]:
    try:
        with state_lock(state_dir):
            state = read_state(state_dir)
            if state is None:
                return None
            mutator(state)
            write_state(state_dir, state)
            return state
    except OSError:
        return None


def default_http_get(url: str, timeout: float = 2.0) -> tuple[int, str]:
    req = urllib.request.Request(url, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read().decode("utf-8", errors="replace")
            return int(resp.status), body
    except urllib.error.HTTPError as exc:
        body = ""
        try:
            body = exc.read().decode("utf-8", errors="replace")
        except Exception:  # noqa: BLE001
            pass
        return int(exc.code), body


def default_listening(port: int, host: str = "127.0.0.1", timeout: float = 0.2) -> bool:
    if not port:
        return False
    try:
        with socket.create_connection((host, int(port)), timeout=timeout):
            return True
    except OSError:
        return False


def default_pid_alive(pid: int) -> bool:
    try:
        os.kill(int(pid), 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def _health(base: str, http_get: Callable[[str, float], tuple[int, str]],
            timeout: float) -> tuple[Optional[int], Optional[str]]:
    return http_get(base + "/health", timeout)


def _deep_probe(base: str, http_get: Callable[[str, float], tuple[int, str]],
                timeout_s: float) -> str:
    """Return ok | timeout | error."""
    url = base + f"/health_generate?timeout_s={int(timeout_s)}"
    try:
        status, body = http_get(url, timeout_s + 1.0)
    except TimeoutError:
        return "timeout"
    except Exception:  # noqa: BLE001 - probe internal error is not death
        return "error"
    if status == 200:
        return "ok"
    if status in (503, 504) or "probe_timeout" in str(body):
        return "timeout"
    if status >= 500:
        return "timeout"
    return "error"


def _claim_deep_probe(state_dir: str, now: float, cache_s: float,
                      token: str) -> tuple[str, Optional[dict[str, Any]]]:
    """Atomically check the 60 s cache and reserve deep-probe ownership."""
    try:
        with state_lock(state_dir):
            state = read_state(state_dir)
            if state is None:
                return "missing", None
            if state.get("probe_in_flight"):
                return "busy", state
            cached_raw = state.get("last_probe_at")
            try:
                cached_at = float(cached_raw) if cached_raw is not None else None
            except (TypeError, ValueError):
                cached_at = None
            cached_result = state.get("last_probe_result")
            if (cached_at is not None and now - cached_at < cache_s
                    and cached_result in ("ok", "timeout")):
                return "cached", state
            state["probe_in_flight"] = True
            state["probe_token"] = token
            state["last_probe_at"] = now
            state["last_probe_result"] = "pending"
            write_state(state_dir, state)
            return "claimed", state
    except (OSError, TypeError, ValueError):
        return "missing", None


def _finish_deep_probe(state_dir: str, token: str, started: float,
                       outcome: str) -> Optional[dict[str, Any]]:
    def upd(s: dict[str, Any]) -> None:
        if s.get("probe_token") != token:
            return
        s["probe_in_flight"] = False
        s["probe_token"] = None
        s["last_probe_at"] = started
        if outcome == "error":
            s["last_probe_result"] = ""
            return
        s["last_probe_result"] = outcome
        if outcome == "ok":
            s["deep_ok"] = True
            s["deep_first_timeout_at"] = None
        elif s.get("deep_first_timeout_at") is None:
            s["deep_first_timeout_at"] = started

    try:
        updated = update_state(state_dir, upd)
    except Exception:  # noqa: BLE001
        updated = None
    return updated if updated is not None else read_state(state_dir)


def _record_health_timeout(state_dir: str, now: float) -> Optional[dict[str, Any]]:
    def upd(s: dict[str, Any]) -> None:
        if s.get("probe_in_flight"):
            return
        s["last_probe_at"] = now
        s["last_probe_result"] = "timeout"
        if s.get("deep_first_timeout_at") is None:
            s["deep_first_timeout_at"] = now

    try:
        updated = update_state(state_dir, upd)
    except Exception:  # noqa: BLE001
        updated = None
    return updated if updated is not None else read_state(state_dir)


def probe_live(state_dir: Optional[str] = None, *,
               now_fn: Callable[[], float] = time.monotonic,
               http_get: Callable[[str, float], tuple[int, str]] = default_http_get,
               is_listening: Callable[[int], bool] = default_listening,
               pid_alive: Callable[[int], bool] = default_pid_alive,
               startup_timeout_s: float = DEFAULT_STARTUP_TIMEOUT_S,
               deep_timeout_s: float = DEFAULT_DEEP_TIMEOUT_S,
               deep_dead_after_s: float = DEFAULT_DEEP_DEAD_AFTER_S,
               cache_s: float = PROBE_CACHE_S) -> int:
    try:
        if state_dir is None:
            state_dir = default_state_dir()
        state = read_state(state_dir)
        if state is None:
            return UNKNOWN
        now = float(now_fn())
        pid = state.get("pid")
        if isinstance(pid, int) and pid > 0 and not pid_alive(pid):
            return 10
        port = int(state.get("port") or 0)
        started_raw = state.get("started_at")
        started = float(started_raw) if started_raw is not None else now
        # Legacy rootfs state used wall-clock seconds; normalize it onto the
        # current (monotonic) clock timeline so startup timeout still expires.
        if started_raw is not None and started > 1e9 and now < 1e9:
            started = now - max(0.0, time.time() - started)
        if not is_listening(port):
            if now - started <= startup_timeout_s:
                return 0
            return 10
        base = f"http://127.0.0.1:{port}"
        try:
            status, _body = _health(base, http_get, 2.0)
        except TimeoutError:
            status, _body = None, None
        except Exception:  # noqa: BLE001
            return UNKNOWN
        if status is None:
            # Treat a hung /health like a deep timeout but keep 180 s grace,
            # and record it in the shared cache atomically.
            outcome = "timeout"
            state = _record_health_timeout(state_dir, now) or state
        elif status != 200:
            return 10
        else:
            token = secrets.token_hex(8)
            claim, state_after_claim = _claim_deep_probe(state_dir, now, cache_s, token)
            if claim == "missing":
                return UNKNOWN
            if claim == "busy":
                # Another caller owns the in-flight deep probe; do not launch
                # a second /health_generate.  Unknown is safe (never kills).
                return UNKNOWN
            if claim == "cached":
                assert state_after_claim is not None
                state = state_after_claim
                outcome = str(state.get("last_probe_result"))
            else:
                outcome = _deep_probe(base, http_get, deep_timeout_s)
                state = _finish_deep_probe(state_dir, token, now, outcome) or state_after_claim
                if outcome == "error":
                    return UNKNOWN
        if outcome == "ok":
            return 0
        first_raw = state.get("deep_first_timeout_at") if state else None
        if first_raw is None:
            first_to = now
            try:
                def set_first(s: dict[str, Any]) -> None:
                    if s.get("probe_in_flight"):
                        return
                    if s.get("deep_first_timeout_at") is None:
                        s["deep_first_timeout_at"] = now
                update_state(state_dir, set_first)
            except Exception:  # noqa: BLE001
                pass
        else:
            first_to = float(first_raw)
        if now - first_to >= deep_dead_after_s:
            return 10
        return 0
    except Exception:  # noqa: BLE001 - internal error never kills a healthy instance
        return UNKNOWN


def probe_ready(state_dir: Optional[str] = None, *,
                http_get: Callable[[str, float], tuple[int, str]] = default_http_get,
                deep_timeout_s: float = DEFAULT_DEEP_TIMEOUT_S,
                now_fn: Callable[[], float] = time.monotonic) -> int:
    try:
        if state_dir is None:
            state_dir = default_state_dir()
        state = read_state(state_dir)
        if state is None:
            return UNKNOWN
        if bool(state.get("draining")):
            return 10
        port = int(state.get("port") or 0)
        base = f"http://127.0.0.1:{port}"
        try:
            status, _ = _health(base, http_get, 2.0)
        except Exception:  # noqa: BLE001
            return 10
        if status != 200:
            return 10
        if not state.get("deep_ok"):
            outcome = _deep_probe(base, http_get, deep_timeout_s)
            if outcome == "ok":
                try:
                    update_state(state_dir, lambda s: s.update({
                        "deep_ok": True, "deep_first_timeout_at": None,
                        "last_probe_at": float(now_fn()), "last_probe_result": "ok",
                    }))
                except Exception:  # noqa: BLE001
                    pass
            elif outcome == "error":
                return UNKNOWN
            else:
                return 10
        return 0
    except Exception:  # noqa: BLE001
        return UNKNOWN


_METRIC_LINE = re.compile(r"^([a-zA-Z_:][a-zA-Z0-9_:]*)(?:\{[^}]*\})?\s+([0-9.eE+-]+)")


def parse_metrics(text: str) -> dict[str, float]:
    out: dict[str, float] = {}
    for line in text.splitlines():
        if line.startswith("#"):
            continue
        m = _METRIC_LINE.match(line.strip())
        if not m:
            continue
        try:
            out[m.group(1)] = float(m.group(2))
        except ValueError:
            continue
    return out


def _tier_ready_from_state(state: Optional[dict[str, Any]]) -> Optional[int]:
    if state is not None and isinstance(state.get("tier_ready"), bool):
        return 0 if state["tier_ready"] else 10
    return None


def probe_tier(state_dir: Optional[str] = None, *,
               http_get: Callable[[str, float], tuple[int, str]] = default_http_get,
               port: Optional[int] = None) -> int:
    try:
        if state_dir is None:
            state_dir = default_state_dir()
        state = read_state(state_dir)
        if state is None and port is None:
            return UNKNOWN
        if port is None:
            port = int((state or {}).get("port") or 0)
        if not port:
            fallback = _tier_ready_from_state(state)
            return fallback if fallback is not None else UNKNOWN
        base = f"http://127.0.0.1:{port}"
        try:
            status, body = http_get(base + "/metrics", 2.0)
        except Exception:  # noqa: BLE001
            fallback = _tier_ready_from_state(state)
            return fallback if fallback is not None else UNKNOWN
        if status != 200:
            fallback = _tier_ready_from_state(state)
            return fallback if fallback is not None else UNKNOWN
        vals = parse_metrics(body)
        ready = vals.get("vllm:kv_offload_rustfs_ready")
        miss = vals.get("vllm:kv_offload_rustfs_miss_only")
        if ready is None or miss is None:
            fallback = _tier_ready_from_state(state)
            return fallback if fallback is not None else UNKNOWN
        ok = ready == 1.0 and miss == 0.0
        try:
            update_state(state_dir, lambda s: s.update({"tier_ready": bool(ok)}))
        except Exception:  # noqa: BLE001
            pass
        return 0 if ok else 10
    except Exception:  # noqa: BLE001
        return UNKNOWN


def main(argv: Optional[list[str]] = None, **kwargs: Any) -> int:
    parser = argparse.ArgumentParser(prog="kvs3 probe")
    parser.add_argument("kind", choices=("live", "ready", "tier"))
    parser.add_argument("--state-dir", default=None)
    parser.add_argument("--port", type=int, default=None)
    args = parser.parse_args(argv)
    state_dir = args.state_dir or default_state_dir()
    if args.kind == "live":
        return probe_live(state_dir, **kwargs)
    if args.kind == "ready":
        return probe_ready(state_dir, **kwargs)
    return probe_tier(state_dir, port=args.port, **kwargs)


if __name__ == "__main__":
    raise SystemExit(main())