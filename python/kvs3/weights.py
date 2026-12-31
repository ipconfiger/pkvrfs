"""Weight identity verification thread and model directory resolution (CS-01)."""
from __future__ import annotations

import hashlib
import json
import logging
import os
import subprocess
import sys
import threading
import time
from dataclasses import dataclass, field
from typing import Any, Callable, Optional

from . import identity

logger = logging.getLogger("kvs3.weights")

_SHARD_SUFFIXES = (".safetensors", ".bin", ".pt", ".gguf")


def _pkg_root() -> str:
    """Return the directory that contains the kvs3 package (python/)."""
    return os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


@dataclass
class WeightsVerdict:
    kind: str  # ok | mismatch | unverifiable
    expected: str = ""
    actual: Optional[str] = None
    content: Optional[str] = None
    dir: Optional[str] = None
    latency_ms: float = 0.0
    detail: str = ""


def resolve_weights_dir(name_or_dir: Optional[str], explicit_dir: str = "") -> Optional[str]:
    """Resolve model directory: features.weights_dir, direct path, then HF snapshot."""
    if explicit_dir:
        return explicit_dir if os.path.isdir(explicit_dir) else None
    name = (name_or_dir or "").strip()
    if not name:
        return None
    if os.path.isdir(name):
        return name
    try:
        from huggingface_hub import snapshot_download  # type: ignore
        path = snapshot_download(name, local_files_only=True)
        if path and os.path.isdir(path):
            return str(path)
    except Exception:  # noqa: BLE001 - missing package/offline cache => unverifiable
        return None
    return None


def model_name_from_spec(offloading_spec: Any) -> Optional[str]:
    cfg = getattr(offloading_spec, "config", None)
    model = getattr(cfg, "model", None)
    name = getattr(model, "name", None) if model is not None else None
    if name:
        return str(name)
    for obj in (cfg, offloading_spec):
        for attr in ("model_name", "model"):
            val = getattr(obj, attr, None)
            if isinstance(val, str) and val:
                return val
            if val is not None and not isinstance(val, str):
                nm = getattr(val, "name", None)
                if isinstance(nm, str) and nm:
                    return nm
    return None


class WeightsVerifier(threading.Thread):
    """Recompute fingerprint in a subprocess; conclusions only via engine block bits."""

    LIMIT_S = 55.0

    def __init__(
        self,
        engine: Any,
        expected_fp: str,
        dir_or_name: Optional[str] = None,
        extras: Optional[dict] = None,
        mode: str = "on",
        weights_dir: str = "",
        metrics: Any = None,
        compute_fn: Optional[Callable[[], WeightsVerdict]] = None,
        signature_fn: Optional[Callable[[], Any]] = None,
        **kwargs: Any,
    ):
        super().__init__(name="kvs3-weights-verifier", daemon=True)
        if dir_or_name is None and "model_name" in kwargs:
            dir_or_name = kwargs.pop("model_name")
        self._engine = engine
        self._expected = expected_fp
        self._dir_or_name = dir_or_name
        self._model_name = dir_or_name
        self._extras = dict(extras or {})
        self._mode = mode
        self._weights_dir = weights_dir
        self._metrics = metrics
        self._compute_fn = compute_fn
        self._signature_fn = signature_fn
        # The CS-05 FFI is only active for fenced deployments with a version
        # file; static/unversioned engines keep the legacy verifier path so
        # an unverifiable model directory does not permanently fence startup.
        self._version_file = kwargs.pop("weights_version_file", None)
        self._new_ffi = hasattr(engine, "fp_request") and bool(self._version_file)
        self._instance_id = kwargs.pop("instance_id", "")
        boot = kwargs.pop("boot_id", None)
        self._boot_id = str(boot or os.environ.get("KVS3_BOOT_ID", "")
                            or identity.boot_id())
        self._proc: Optional[subprocess.Popen] = None
        self._proc_pair: Optional[tuple[int, int]] = None
        self._proc_sig: Optional[bytes] = None
        self._pending_pair: Optional[tuple[int, int]] = None
        self._pending_dn: int = 0
        self._pending_fn: int = 0
        self._pending_fp: Optional[str] = None
        self._pending_fp_sig: Optional[bytes] = None
        self._pending_sig: Any = None
        self._failed_pair: Optional[tuple[int, int]] = None
        self._failed_retry_at: float = 0.0
        self._last_fp_sig: Any = None
        self._last_fp: Optional[str] = None
        self._last_ack: Any = None
        self._mu = threading.Lock()
        self._evt = threading.Event()
        self._token = 0
        self._drained = False
        self._stopped = False
        self._verdict: Optional[WeightsVerdict] = None
        self._sig: Any = None
        self._ever_ok = False
        self._state: Optional[int] = None
        if mode == "off":
            self._publish_state(4)
        elif not self._new_ffi:
            self._engine_set_block("weights_unverified", True)
            self._publish_state(1)
        self._evt.set()

    # -- helpers ---------------------------------------------------------
    def _engine_set_block(self, reason: str, on: bool) -> None:
        fn = getattr(self._engine, "set_block", None)
        if fn is None:
            return
        try:
            fn(reason, bool(on))
        except Exception:  # noqa: BLE001 - old engine without set_block
            logger.debug("kvs3 weights: set_block(%s, %s) failed", reason, on, exc_info=True)

    def _publish_state(self, state: int) -> None:
        self._state = state
        metrics = self._metrics
        if metrics is not None:
            setter = getattr(metrics, "set_gauge", None)
            if setter is not None:
                try:
                    setter("weights_state", None, float(state))
                except Exception:  # noqa: BLE001
                    pass
        callback = getattr(self, "_on_state", None)
        if callback is not None:
            try:
                callback(state)
            except Exception:  # noqa: BLE001
                pass

    def _resolve_dir(self) -> Optional[str]:
        return resolve_weights_dir(self._model_name, self._weights_dir)

    def _signature(self) -> Any:
        if self._signature_fn is not None:
            return self._signature_fn()
        d = self._resolve_dir()
        if d is None:
            return None
        try:
            entries = sorted(os.listdir(d), key=lambda x: x.encode("utf-8"))
        except OSError:
            return None
        items = []
        for name in entries:
            if name in ("config.json", "model.safetensors.index.json") or name.endswith(_SHARD_SUFFIXES):
                path = os.path.join(d, name)
                try:
                    st = os.stat(path)
                except OSError:
                    return None
                items.append((name, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns))
        return (d, tuple(items))

    def _compute(self) -> WeightsVerdict:
        if self._compute_fn is not None:
            return self._compute_fn()
        t0 = time.monotonic()
        d = self._resolve_dir()
        if d is None:
            return WeightsVerdict(
                kind="unverifiable",
                expected=self._expected,
                dir=None,
                latency_ms=(time.monotonic() - t0) * 1000.0,
                detail="model directory not found",
            )
        env = os.environ.copy()
        pkg_root = _pkg_root()
        if os.path.isdir(os.path.join(pkg_root, "kvs3")):
            existing = env.get("PYTHONPATH")
            env["PYTHONPATH"] = pkg_root + (os.pathsep + existing if existing else "")
        argv = [
            sys.executable, "-m", "kvs3.tools.fingerprint", "--json",
            "--model", d, "--extras", json.dumps(self._extras, sort_keys=True),
        ]
        try:
            proc = subprocess.run(
                argv, capture_output=True, text=True, timeout=self.LIMIT_S, env=env,
            )
        except subprocess.TimeoutExpired:
            return WeightsVerdict(
                kind="unverifiable", expected=self._expected, dir=d,
                latency_ms=(time.monotonic() - t0) * 1000.0, detail="fingerprint timeout",
            )
        except OSError as exc:
            return WeightsVerdict(
                kind="unverifiable", expected=self._expected, dir=d,
                latency_ms=(time.monotonic() - t0) * 1000.0, detail=f"spawn failed: {exc}",
            )
        latency = (time.monotonic() - t0) * 1000.0
        if proc.returncode != 0:
            detail = (proc.stderr or proc.stdout or "").strip()[:512]
            return WeightsVerdict(
                kind="unverifiable", expected=self._expected, dir=d,
                latency_ms=latency, detail=f"exit {proc.returncode}: {detail}",
            )
        try:
            payload = json.loads(proc.stdout)
            actual = str(payload["model_fp"])
            content = payload.get("content")
        except (ValueError, KeyError, TypeError) as exc:
            return WeightsVerdict(
                kind="unverifiable", expected=self._expected, dir=d,
                latency_ms=latency, detail=f"bad fingerprint output: {exc}",
            )
        kind = "ok" if actual == self._expected else "mismatch"
        return WeightsVerdict(
            kind=kind, expected=self._expected, actual=actual,
            content=str(content) if content is not None else None,
            dir=d, latency_ms=latency,
        )

    def _publish(self, verdict: WeightsVerdict) -> None:
        fields = {
            "verdict": verdict.kind,
            "expected": verdict.expected,
            "actual": verdict.actual or "",
            "content": verdict.content or "",
            "dir": verdict.dir or "",
            "latency_ms": round(verdict.latency_ms, 3),
        }
        msg = "event=weights_verdict " + " ".join(
            f"{k}={json.dumps(v) if isinstance(v, str) else v}" for k, v in fields.items()
        )
        if verdict.kind == "mismatch":
            fix = (
                f"recompute with kvs3-fingerprint --model {verdict.dir or self._model_name or '<model>'} "
                f"--extras '{json.dumps(self._extras, sort_keys=True)}' and update namespace.model_fp"
            )
            logger.error("%s msg=%s", msg, fix)
        elif verdict.kind == "unverifiable":
            logger.warning("%s detail=%s", msg, verdict.detail)
        else:
            logger.info("%s", msg)

    def _apply(self) -> None:
        assert self._verdict is not None
        k = self._verdict.kind
        self._ever_ok |= k == "ok"
        allow = k == "ok" or (k == "unverifiable" and self._mode == "on" and not self._ever_ok)
        self._engine_set_block("weights_mismatch", k == "mismatch")
        self._engine_set_block("weights_unverified", not allow and k != "mismatch")
        if k == "ok":
            self._publish_state(0)
        elif k == "mismatch":
            self._publish_state(2)
        elif allow:
            self._publish_state(3)
        else:
            self._publish_state(2)
        self._publish(self._verdict)
        if k == "unverifiable" and not allow:
            self._verdict = None

    # -- public thread / trigger API ------------------------------------
    def on_drain(self) -> None:
        if self._mode == "off":
            return
        with self._mu:
            self._token += 1
            self._drained = True
            self._engine_set_block("weights_unverified", True)
            self._publish_state(1)
        self._evt.set()

    def stop(self) -> None:
        self._stopped = True
        self._evt.set()
        if self.is_alive() and threading.current_thread() is not self:
            self.join(timeout=1.0)

    # -- CS-05 fenced state machine polling (new engine FFI) -----------
    def on_fence_drain(self) -> None:
        self._evt.set()

    def _fp_signature(self) -> Optional[bytes]:
        raw = self._signature()
        if raw is None:
            return None
        if isinstance(raw, (bytes, bytearray)):
            return bytes(raw)
        return hashlib.sha256(json.dumps(str(raw), sort_keys=True).encode("utf-8")).digest()

    def _ack_dir(self) -> Optional[str]:
        if not self._version_file:
            return None
        return self._version_file + ".ack"

    def _write_ack(self, nonce: str, state: int) -> None:
        adir = self._ack_dir()
        if adir is None:
            return
        if not self._boot_id:
            # Fail closed: without a boot id two-phase commits could not
            # detect a restart between begin and commit.
            logger.error("kvs3 weights: boot id missing; refusing version ack")
            self._engine_set_block("weights_unverified", True)
            return
        try:
            os.makedirs(adir, exist_ok=True)
            inst16 = hashlib.sha256((self._instance_id or "inst").encode("utf-8")).hexdigest()[:16]
            payload = json.dumps({
                "nonce": nonce or "",
                "boot": self._boot_id,
                "state": int(state),
            }, sort_keys=True)
            tmp = os.path.join(adir, f".{inst16}.tmp")
            dst = os.path.join(adir, inst16)
            with open(tmp, "w", encoding="utf-8") as fh:
                fh.write(payload)
            os.replace(tmp, dst)
        except OSError:
            logger.debug("kvs3 weights: ack write failed", exc_info=True)

    def _terminate_proc(self) -> None:
        proc = self._proc
        self._proc = None
        self._proc_pair = None
        self._proc_sig = None
        if proc is None:
            return
        try:
            poll = getattr(proc, "poll", None)
            running = (poll() is None) if callable(poll) else False
            if running:
                term = getattr(proc, "terminate", None)
                if callable(term):
                    term()
                wait = getattr(proc, "wait", None)
                if callable(wait):
                    try:
                        wait(timeout=0.5)
                    except Exception:  # noqa: BLE001
                        pass
                if callable(poll) and poll() is None:
                    kill = getattr(proc, "kill", None)
                    if callable(kill):
                        try:
                            kill()
                        except Exception:  # noqa: BLE001
                            pass
        except Exception:  # noqa: BLE001
            pass
        try:
            stdout = getattr(proc, "stdout", None)
            if stdout is not None and hasattr(stdout, "close"):
                stdout.close()
        except Exception:  # noqa: BLE001
            pass

    def _clear_pending(self) -> None:
        self._pending_pair = None
        self._pending_dn = 0
        self._pending_fn = 0
        self._pending_fp = None
        self._pending_fp_sig = None

    def _note_failure(self, dn: int, fn: int, now: float, delay: float = 0.5) -> None:
        self._terminate_proc()
        self._clear_pending()
        self._failed_pair = (dn, fn)
        self._failed_retry_at = now + delay

    def _submit_fp(self, dn: int, fn: int, fp: str, sig: Optional[bytes],
                   now: float) -> None:
        try:
            self._engine.submit_weights_fp(dn, fn, fp, sig)
        except Exception:  # noqa: BLE001
            logger.debug("kvs3 weights: submit_weights_fp failed", exc_info=True)
            self._note_failure(dn, fn, now, 0.5)
            return
        self._last_fp_sig = sig
        self._last_fp = fp
        self._failed_pair = None
        self._clear_pending()
        self._publish(WeightsVerdict(
            kind="ok" if fp == self._expected else "mismatch",
            expected=self._expected, actual=fp,
            dir=self._resolve_dir(),
        ))

    def _start_proc(self, sig: Optional[bytes]) -> bool:
        if self._compute_fn is not None:
            try:
                v = self._compute()
            except Exception:  # noqa: BLE001
                logger.debug("kvs3 weights: compute_fn failed", exc_info=True)
                return False
            self._pending_fp = v.actual or ""
            self._pending_fp_sig = sig
            return True
        self._terminate_proc()
        d = self._resolve_dir()
        if d is None:
            return False
        env = os.environ.copy()
        pkg_root = _pkg_root()
        if os.path.isdir(os.path.join(pkg_root, "kvs3")):
            existing = env.get("PYTHONPATH")
            env["PYTHONPATH"] = pkg_root + (os.pathsep + existing if existing else "")
        argv = [
            sys.executable, "-m", "kvs3.tools.fingerprint", "--json",
            "--model", d, "--extras", json.dumps(self._extras, sort_keys=True),
        ]
        try:
            proc = subprocess.Popen(
                argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                text=True, env=env,
            )
        except OSError:
            return False
        if proc is None:
            return False
        self._proc = proc
        self._proc_pair = self._pending_pair
        self._proc_sig = sig
        return True

    def _finish_proc(self, now: float) -> None:
        proc = self._proc
        if proc is None:
            return
        try:
            if proc.poll() is None:
                return
        except Exception:  # noqa: BLE001
            return
        dn, fn = self._pending_dn, self._pending_fn
        launch_sig = self._proc_sig
        out = ""
        try:
            stdout = getattr(proc, "stdout", None)
            if stdout is not None:
                out = stdout.read() or ""
        except (OSError, ValueError):
            out = ""
        rc = getattr(proc, "returncode", 0)
        self._proc = None
        self._proc_pair = None
        self._proc_sig = None
        try:
            stdout = getattr(proc, "stdout", None)
            if stdout is not None and hasattr(stdout, "close"):
                stdout.close()
        except Exception:  # noqa: BLE001
            pass
        fp: Optional[str] = None
        if rc in (0, None):
            try:
                payload = json.loads(out)
                fp = str(payload["model_fp"])
            except (ValueError, KeyError, TypeError):
                fp = None
        if fp is None:
            self._note_failure(dn, fn, now, 0.5)
            return
        cur_sig = self._fp_signature()
        if launch_sig is not None and cur_sig != launch_sig:
            # Signature changed while the subprocess ran: discard the stale
            # result and retry the same pair under the new signature.
            self._clear_pending()
            self._failed_pair = (dn, fn)
            self._failed_retry_at = now + 0.2
            return
        self._submit_fp(dn, fn, fp, cur_sig, now)

    def _run_new(self) -> None:
        last_sig_at = 0.0
        sig: Optional[bytes] = None
        while not self._stopped:
            now = time.monotonic()
            if sig is None or now - last_sig_at >= 1.0:
                sig = self._fp_signature()
                last_sig_at = now
            if self._pending_pair is not None and self._pending_fp is not None:
                fp = self._pending_fp
                fp_sig = self._pending_fp_sig
                dn, fn = self._pending_dn, self._pending_fn
                self._pending_fp = None
                self._pending_fp_sig = None
                cur_sig = self._fp_signature()
                if fp_sig is not None and cur_sig != fp_sig:
                    self._clear_pending()
                    self._failed_pair = (dn, fn)
                    self._failed_retry_at = now + 0.2
                else:
                    self._submit_fp(dn, fn, fp, cur_sig, now)
            if self._proc is not None:
                self._finish_proc(now)
            try:
                state, nonce, pair = self._engine.fp_request(sig)
            except Exception:  # noqa: BLE001
                self._evt.wait(0.2)
                self._evt.clear()
                continue
            if state is not None:
                self._publish_state(int(state))
            if nonce and state in (1, 2, 5, 6):
                self._write_ack(str(nonce), int(state))
            if pair is None:
                # Loading / no work: cancel any in-flight fingerprint.
                if self._pending_pair is not None or self._proc is not None:
                    self._terminate_proc()
                    self._clear_pending()
                    self._failed_pair = None
            else:
                dn, fn = int(pair[0]), int(pair[1])
                key = (dn, fn)
                if key == self._failed_pair and now < self._failed_retry_at:
                    pass
                elif (key == self._pending_pair
                      and (self._proc is not None or self._pending_fp is not None)):
                    pass
                else:
                    self._terminate_proc()
                    self._clear_pending()
                    fresh = self._fp_signature()
                    if fresh is not None and fresh == self._last_fp_sig and self._last_fp:
                        if key == self._failed_pair:
                            self._failed_pair = None
                        self._submit_fp(dn, fn, self._last_fp, fresh, now)
                    else:
                        if key == self._failed_pair:
                            self._failed_pair = None
                        self._pending_pair = key
                        self._pending_dn, self._pending_fn = dn, fn
                        self._pending_fp = None
                        self._pending_fp_sig = None
                        if not self._start_proc(fresh):
                            self._note_failure(dn, fn, now, 0.5)
            self._evt.wait(0.2)
            self._evt.clear()
        self._terminate_proc()

    def run(self) -> None:  # noqa: C901
        if self._mode == "off":
            return
        if self._new_ffi:
            self._run_new()
            return
        while True:
            timeout = 60.0 if self._verdict is None else (5.0 if self._drained else None)
            self._evt.wait(timeout)
            self._evt.clear()
            if self._stopped:
                return
            token = self._token
            sig = self._signature()
            if self._verdict is None or sig != self._sig:
                self._engine_set_block("weights_unverified", True)
                self._publish_state(1)
                verdict = self._compute()
                if self._signature() != sig:
                    self._evt.set()
                    continue
                self._sig, self._verdict = sig, verdict
            with self._mu:
                if token == self._token:
                    self._apply()
                else:
                    # A drain happened while computing: discard this verdict.
                    self._verdict = None
                    self._sig = None
                    self._evt.set()
