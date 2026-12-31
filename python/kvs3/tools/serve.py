"""kvs3 serve/drain entrypoint and stale shared-memory sweep (EN-28)."""
from __future__ import annotations

import argparse
import errno
import fcntl
import os
import re
import secrets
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


def default_state_dir(env: Any = None) -> str:
    envd = os.environ if env is None else env
    explicit_file = envd.get("KVS3_SERVE_STATE_FILE")
    if explicit_file:
        return os.path.dirname(os.path.abspath(explicit_file))
    return envd.get("KVS3_SERVE_STATE_DIR", DEFAULT_STATE_DIR)


def parse_port(argv: list[str], default: Optional[int] = None) -> int:
    if default is None:
        try:
            default = int(os.environ.get("VLLM_PORT", "8000"))
        except ValueError:
            default = 8000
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


def _has_flag(args: list[str], flag: str) -> bool:
    return any(a == flag or a.startswith(flag + "=") for a in args)


def with_defaults(argv: list[str], cfg: Optional[dict[str, Any]] = None) -> list[str]:
    args = list(argv)
    raw: Optional[dict[str, Any]] = None
    if isinstance(cfg, dict):
        if isinstance(cfg.get("raw"), dict):
            raw = cfg["raw"]
        else:
            raw = cfg
        if raw.get("engine_id"):
            os.environ["KVS3_ENGINE_ID"] = str(raw["engine_id"])
    if raw is not None and "kv_connector_extra_config" in raw:
        if not _has_flag(args, "--kv-transfer-config"):
            import json
            payload = json.dumps(raw, sort_keys=True, separators=(",", ":"),
                                 ensure_ascii=False, allow_nan=False)
            args.extend(["--kv-transfer-config", payload])
        if not _has_flag(args, "--enable-prefix-caching"):
            args.append("--enable-prefix-caching")
        if not _has_flag(args, "--prefix-caching-hash-algo"):
            args.extend(["--prefix-caching-hash-algo", "sha256_cbor"])
    if not any(a == "--port" or a.startswith("--port=") for a in args):
        port = int(raw.get("port", 8000)) if isinstance(raw, dict) else 8000
        args.extend(["--port", str(port)])
    return args


def set_default_instance_id(cfg: dict[str, Any], engine_id: str) -> dict[str, Any]:
    out = dict(cfg)
    if not out.get("instance_id"):
        out["instance_id"] = engine_id
    return out


def inject_engine_identity(raw: dict[str, Any], engine_id: str) -> dict[str, Any]:
    """Return a copy of the vLLM config with engine_id and tier instance_id set."""
    import json
    out = json.loads(json.dumps(raw))
    extra = out.get("kv_connector_extra_config")
    if isinstance(extra, dict) and isinstance(extra.get("secondary_tiers"), list):
        out["engine_id"] = engine_id
        for tier in extra["secondary_tiers"]:
            if not isinstance(tier, dict):
                continue
            if tier.get("type", "RustFSKVTier") != "RustFSKVTier":
                continue
            if not tier.get("instance_id"):
                tier["instance_id"] = engine_id
        return out
    # Direct tier-config shape (legacy KVS3_CONFIG_FILE).
    out = set_default_instance_id(out, engine_id)
    return out


def load_and_lint(cfg_path: Optional[str]) -> Optional[dict[str, Any]]:
    if not cfg_path:
        return None
    import json
    from ..config import ConfigError, TierConfig
    try:
        with open(cfg_path, "r", encoding="utf-8") as fh:
            raw = json.load(fh)
        if not isinstance(raw, dict):
            raise ValueError("config: expected JSON object")
        if "kv_connector_extra_config" in raw:
            from .lint import lint_config
            errors = lint_config(
                raw, require_credentials_file=True, check_credentials_file=False)
            if errors:
                raise ValueError("; ".join(errors))
            extra = raw.get("kv_connector_extra_config")
            tiers = extra.get("secondary_tiers") if isinstance(extra, dict) else None
            parsed = []
            if isinstance(tiers, list):
                for tier in tiers:
                    if isinstance(tier, dict) and tier.get("type", "RustFSKVTier") == "RustFSKVTier":
                        parsed.append(TierConfig.parse(
                            tier, require_credentials_file=True, check_credentials_file=False))
            first = parsed[0] if parsed else None
        else:
            first = TierConfig.parse(
                raw, require_credentials_file=True, check_credentials_file=False)
            parsed = [first]
    except (OSError, ValueError, ConfigError) as exc:
        raise ValueError(str(exc)) from exc
    return {"tier": first, "tiers": parsed, "raw": raw, "config": raw}


def write_serve_state(state_dir: str, *, pid: int, port: int, engine_id: str,
                      freed: int, now: Optional[float] = None) -> None:
    probe.write_state(state_dir, {
        "pid": int(pid), "port": int(port), "engine_id": engine_id,
        "freed": int(freed), "started_at": float(time.monotonic() if now is None else now),
        "draining": False, "deep_ok": False, "deep_first_timeout_at": None,
        "last_probe_at": None, "last_probe_result": "", "tier_ready": False,
        "probe_in_flight": False, "probe_token": None,
    })


def _config_path_from_env(envd: Any) -> Optional[str]:
    explicit = envd.get("KVS3_VLLM_CONFIG") or envd.get("KVS3_CONFIG_FILE")
    if explicit:
        return explicit
    if envd.get("KVS3_AUTO_KV_CONFIG", "1") == "1":
        default = "/etc/kvs3/vllm-config.json"
        if os.path.isfile(default):
            return default
    return None


def prepare_serve(argv: list[str], *, env: Any = None,
                  shm: str = DEFAULT_SHM, state_dir: Optional[str] = None,
                  hold_marker: str = "/run/kvs3-serve/hold",
                  now: Optional[float] = None,
                  dry_run: bool = False) -> tuple[int, Optional[list[str]]]:
    """Validate/prepare and return (exit_code, vllm argv); code 0 means exec.

    In dry_run mode no lock file, stale-shm sweep or state write is performed.
    """
    envd = os.environ if env is None else env
    if state_dir is None:
        state_dir = default_state_dir(envd)
    eid = envd.get("KVS3_ENGINE_ID", "")
    hold_compat = bool(hold_marker) and os.path.exists(hold_marker)
    skip_cleanup = False
    if not ENGINE_ID_RE.match(eid):
        if hold_compat:
            # Explicit hold container started via docker exec: warn, use a
            # random valid engine id and skip stale-shm cleanup.
            if eid:
                print(
                    f"kvs3 serve: hold compatibility: invalid KVS3_ENGINE_ID {eid!r} "
                    "replaced with a random id",
                    file=sys.stderr,
                )
            else:
                print(
                    "kvs3 serve: hold compatibility: KVS3_ENGINE_ID missing; "
                    "using a random engine id and skipping cleanup",
                    file=sys.stderr,
                )
            eid = f"vllm-{secrets.token_hex(8)}"
            skip_cleanup = True
        else:
            return 78, None
    lock_fd: Optional[int] = None
    freed = 0
    if not dry_run:
        try:
            lock_fd = acquire_engine_lock(eid, shm)
            if skip_cleanup:
                freed = 0
            else:
                freed = sweep_stale_shm(eid, shm)
        except BlockingIOError as exc:
            if lock_fd is not None:
                os.close(lock_fd)
            print(f"kvs3 serve: previous instance still running: {exc}", file=sys.stderr)
            return 75, None
        except Busy as exc:
            if lock_fd is not None:
                os.close(lock_fd)
            print(f"kvs3 serve: previous instance still running: {exc}", file=sys.stderr)
            return 75, None
        except PermissionError as exc:
            if lock_fd is not None:
                os.close(lock_fd)
            print(f"kvs3 serve: stale shm files owned by another user: {exc}", file=sys.stderr)
            return 78, None
        except OSError as exc:
            if lock_fd is not None:
                os.close(lock_fd)
            if exc.errno == errno.ELOOP:
                print(f"kvs3 serve: engine lock path is a symlink: {exc}", file=sys.stderr)
                return 78, None
            print(f"kvs3 serve: cannot prepare engine lock/shm: {exc}", file=sys.stderr)
            return 75, None
    cfg_path = _config_path_from_env(envd)
    try:
        cfg = load_and_lint(cfg_path) if cfg_path else None
    except ValueError as exc:
        if lock_fd is not None:
            os.close(lock_fd)
        print(f"kvs3 serve: invalid config {cfg_path}: {exc}", file=sys.stderr)
        return 78, None
    raw_cfg: Optional[dict[str, Any]] = None
    if cfg is not None:
        raw_cfg = inject_engine_identity(dict(cfg.get("raw") or {}), eid)
    if not dry_run:
        if lock_fd is not None:
            os.set_inheritable(lock_fd, True)
        if "VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS" not in envd:
            os.environ.setdefault("VLLM_WORKER_SHUTDOWN_TIMEOUT_SECONDS",
                                  DEFAULT_SHUTDOWN_TIMEOUT)
    port = parse_port(argv)
    if not dry_run:
        try:
            write_serve_state(state_dir, pid=os.getpid(), port=port, engine_id=eid,
                              freed=freed, now=now)
        except OSError:
            pass
    vllm_bin = envd.get("KVS3_VLLM_BIN") or "vllm"
    vllm_argv = [vllm_bin, "serve", *with_defaults(argv, raw_cfg)]
    return 0, vllm_argv


def parse_requests_metrics(text: str) -> Optional[tuple[float, float]]:
    vals = probe.parse_metrics(text)
    run = vals.get("vllm:num_requests_running")
    wait = vals.get("vllm:num_requests_waiting")
    if run is None or wait is None:
        return None
    return run, wait


def resolve_port(port: Optional[int] = None, *,
                 state_dir: Optional[str] = None,
                 env: Any = None) -> int:
    if port is not None:
        return int(port)
    sd = state_dir or default_state_dir(env)
    state = probe.read_state(sd)
    if state is not None:
        try:
            sp = int(state.get("port") or 0)
        except (TypeError, ValueError):
            sp = 0
        if sp > 0:
            return sp
    envd = os.environ if env is None else env
    for name in ("VLLM_PORT", "KVS3_VLLM_PORT"):
        raw = envd.get(name)
        if raw:
            try:
                return int(raw)
            except ValueError:
                pass
    return 8000


def drain(port: Optional[int] = None, *, timeout: float = 60.0,
          state_dir: Optional[str] = None,
          http_get: Callable[[str, float], tuple[int, str]] = probe.default_http_get,
          sleep_fn: Callable[[float], None] = time.sleep,
          now_fn: Callable[[], float] = time.monotonic,
          poll_s: float = 0.5,
          env: Any = None) -> int:
    """Set ready=false and wait until running+waiting requests reach zero."""
    if state_dir is None:
        state_dir = default_state_dir(env)
    port = resolve_port(port, state_dir=state_dir, env=env)
    def mark(s: dict[str, Any]) -> None:
        s["draining"] = True
        s["ready"] = False
        s["tier_ready"] = False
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
        parser.add_argument("--port", type=int, default=None)
        parser.add_argument("--timeout", type=float, default=60.0)
        parser.add_argument("--state-dir", default=None)
        ns = parser.parse_args(args[1:])
        sd = ns.state_dir or default_state_dir()
        return drain(ns.port, timeout=ns.timeout, state_dir=sd, **kwargs)
    if args and args[0] == "probe":
        return probe.main(args[1:], **kwargs)
    if args and args[0] == "serve":
        args = args[1:]
    dry = False
    if "--dry-run" in args:
        dry = True
        args.remove("--dry-run")
    prepare_kwargs = dict(kwargs)
    prepare_kwargs["dry_run"] = dry
    code, vllm_argv = prepare_serve(args, **prepare_kwargs)
    if code != 0 or vllm_argv is None:
        return code
    if dry:
        print(" ".join(vllm_argv))
        return 0
    env = os.environ
    log_path = env.get("KVS3_VLLM_LOG")
    hold_marker = kwargs.get("hold_marker", "/run/kvs3-serve/hold")
    if log_path and hold_marker and os.path.exists(hold_marker):
        # docker exec -d discards stdout; keep a log for kvs3 check.
        try:
            fd = os.open(log_path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o644)
            try:
                os.dup2(fd, 1)
                os.dup2(fd, 2)
            finally:
                os.close(fd)
        except OSError:
            pass
    os.execvpe(vllm_argv[0], vllm_argv, env)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())