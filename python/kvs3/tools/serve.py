"""kvs3 serve/drain entrypoint and stale shared-memory sweep (EN-28)."""
from __future__ import annotations

import argparse
import fcntl
import os
import re
import sys
import time
from typing import Any, Callable, Optional

from . import probe

ENGINE_ID_RE = re.compile(r"^[A-Za-z0-9._-]{1,64}$")
DEFAULT_SHM = "/dev/shm"
DEFAULT_STATE_DIR = "/run/kvs3-serve"
DEFAULT_SHUTDOWN_TIMEOUT = "150"


class Busy(RuntimeError):
    def __init__(self, path: str, holders: list[int]):
        super().__init__(f"{path} held by pids {holders}")
        self.path = path
        self.holders = holders


def pids_mapping(path: str, proc_root: str = "/proc") -> list[int]:
    """Return PIDs whose /proc/<pid>/maps references path."""
    holders: list[int] = []
    try:
        names = os.listdir(proc_root)
    except OSError:
        return holders
    target = os.path.abspath(path)
    for name in names:
        if not name.isdigit():
            continue
        maps = os.path.join(proc_root, name, "maps")
        try:
            with open(maps, "r", encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    if target in line:
                        holders.append(int(name))
                        break
        except OSError:
            continue
    return holders


def sweep_stale_shm(eid: str, shm: str = DEFAULT_SHM,
                    proc_root: str = "/proc") -> int:
    """Remove stale shared-memory files owned by this exact engine id."""
    pat = re.compile(rf"vllm_offload_{re.escape(eid)}(?:_dp\d+)?\.mmap(?:\.\d+)?")
    freed = 0
    try:
        names = os.listdir(shm)
    except OSError:
        return 0
    for name in names:
        if not pat.fullmatch(name):
            continue
        path = os.path.join(shm, name)
        holders = pids_mapping(path, proc_root)
        if holders:
            raise Busy(path, holders)
        try:
            st = os.stat(path)
            freed += int(st.st_blocks) * 512 or int(st.st_size)
            os.unlink(path)
        except FileNotFoundError:
            continue
    return freed


def acquire_engine_lock(eid: str, shm: str = DEFAULT_SHM) -> int:
    path = os.path.join(shm, f"kvs3-{eid}.lock")
    fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError as exc:
        os.close(fd)
        raise BlockingIOError(path) from exc
    return fd


def parse_port(argv: list[str], default: int = 8000) -> int:
    for i, arg in enumerate(argv):
        if arg == "--port" and i + 1 < len(argv):
            try:
                return int(argv[i + 1])
            except ValueError:
                return default
        if arg.startswith("--port="):
            try:
                return int(arg.split("=", 1)[1])
            except ValueError:
                return default
    return default


def with_defaults(argv: list[str], cfg: Optional[dict[str, Any]] = None) -> list[str]:
    args = list(argv)
    if cfg is not None:
        if cfg.get("engine_id"):
            os.environ["KVS3_ENGINE_ID"] = str(cfg["engine_id"])
    if not any(a == "--port" or a.startswith("--port=") for a in args):
        port = int((cfg or {}).get("port", 8000))
        args.extend(["--port", str(port)])
    return args


def set_default_instance_id(cfg: dict[str, Any], engine_id: str) -> dict[str, Any]:
    out = dict(cfg)
    if not out.get("instance_id"):
        out["instance_id"] = engine_id
    return out


def load_and_lint(cfg_path: Optional[str]) -> Optional[dict[str, Any]]:
    if not cfg_path:
        return None
    import json
    from ..config import ConfigError, TierConfig
    try:
        with open(cfg_path, "r", encoding="utf-8") as fh:
            raw = json.load(fh)
        tier = TierConfig.parse(raw)
    except (OSError, ValueError, ConfigError) as exc:
        raise ValueError(str(exc)) from exc
    return {"tier": tier, "raw": raw}


def write_serve_state(state_dir: str, *, pid: int, port: int, engine_id: str,
                      freed: int, now: Optional[float] = None) -> None:
    probe.write_state(state_dir, {
        "pid": int(pid), "port": int(port), "engine_id": engine_id,
        "freed": int(freed), "started_at": float(time.monotonic() if now is None else now),
        "draining": False, "deep_ok": False, "deep_first_timeout_at": None,
        "last_probe_at": None, "last_probe_result": "",
    })


def prepare_serve(argv: list[str], *, env: Optional[dict[str, str]] = None,
                  shm: str = DEFAULT_SHM, state_dir: str = DEFAULT_STATE_DIR,
                  hold_marker: str = "/run/kvs3-serve/hold",
                  now: Optional[float] = None) -> tuple[int, Optional[list[str]]]:
    """Validate/prepare and return (exit_code, vllm argv); code 0 means exec."""
    envd = os.environ if env is None else env
    eid = envd.get("KVS3_ENGINE_ID", "")
    if not ENGINE_ID_RE.match(eid):
        if os.path.exists(hold_marker):
            eid = eid or f"vllm-{os.getpid()}"
        else:
            return 78, None
    try:
        lock_fd = acquire_engine_lock(eid, shm)
        freed = sweep_stale_shm(eid, shm)
    except BlockingIOError as exc:
        print(f"kvs3 serve: previous instance still running: {exc}", file=sys.stderr)
        return 75, None
    except Busy as exc:
        print(f"kvs3 serve: previous instance still running: {exc}", file=sys.stderr)
        return 75, None
    except PermissionError as exc:
        print(f"kvs3 serve: stale shm files owned by another user: {exc}", file=sys.stderr)
        return 78, None
    os.set_inheritable(lock_fd, True)
    cfg_path = envd.get("KVS3_CONFIG_FILE")
    try:
        cfg = load_and_lint(cfg_path) if cfg_path else None
    except ValueError:
        return 78, None
    raw_cfg: dict[str, Any] = dict((cfg or {}).get("raw") or {})
    if cfg is not None:
        raw_cfg = set_default_instance_id(raw_cfg, eid)
        raw_cfg["engine_id"] = eid
    if "VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS" not in envd:
        os.environ.setdefault("VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS",
                              DEFAULT_SHUTDOWN_TIMEOUT)
    port = parse_port(argv)
    try:
        write_serve_state(state_dir, pid=os.getpid(), port=port, engine_id=eid,
                          freed=freed, now=now)
    except OSError:
        pass
    vllm_argv = ["vllm", "serve", *with_defaults(argv, raw_cfg or None)]
    return 0, vllm_argv


def parse_requests_metrics(text: str) -> Optional[tuple[float, float]]:
    vals = probe.parse_metrics(text)
    run = vals.get("vllm:num_requests_running")
    wait = vals.get("vllm:num_requests_waiting")
    if run is None or wait is None:
        return None
    return run, wait


def drain(port: int, *, timeout: float = 60.0, state_dir: str = DEFAULT_STATE_DIR,
          http_get: Callable[[str, float], tuple[int, str]] = probe.default_http_get,
          sleep_fn: Callable[[float], None] = time.sleep,
          now_fn: Callable[[], float] = time.monotonic,
          poll_s: float = 0.5) -> int:
    """Set ready=false and wait until running+waiting requests reach zero."""
    def mark(s: dict[str, Any]) -> None:
        s["draining"] = True
        s["ready"] = False
    try:
        probe.update_state(state_dir, mark)
    except Exception:  # noqa: BLE001
        pass
    deadline = float(now_fn()) + timeout
    base = f"http://127.0.0.1:{port}"
    while True:
        try:
            status, body = http_get(base + "/metrics", 2.0)
            if status == 200:
                counts = parse_requests_metrics(body)
                if counts is not None and counts[0] <= 0 and counts[1] <= 0:
                    return 0
        except Exception:  # noqa: BLE001
            pass
        if float(now_fn()) >= deadline:
            return 10
        sleep_fn(poll_s)


def main(argv: Optional[list[str]] = None, **kwargs: Any) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    if args and args[0] == "drain":
        parser = argparse.ArgumentParser(prog="kvs3 drain")
        parser.add_argument("--port", type=int, required=True)
        parser.add_argument("--timeout", type=float, default=60.0)
        parser.add_argument("--state-dir", default=DEFAULT_STATE_DIR)
        ns = parser.parse_args(args[1:])
        return drain(ns.port, timeout=ns.timeout, state_dir=ns.state_dir, **kwargs)
    if args and args[0] == "probe":
        return probe.main(args[1:], **kwargs)
    if args and args[0] == "serve":
        args = args[1:]
    dry = False
    if "--dry-run" in args:
        dry = True
        args.remove("--dry-run")
    code, vllm_argv = prepare_serve(args, **kwargs)
    if code != 0 or vllm_argv is None:
        return code
    if dry:
        print(" ".join(vllm_argv))
        return 0
    env = os.environ
    os.execvpe(vllm_argv[0], vllm_argv, env)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())