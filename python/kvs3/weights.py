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

logger = logging.getLogger("kvs3.weights")

_SHARD_SUFFIXES = (".safetensors", ".bin", ".pt", ".gguf")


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
        else:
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
        pkg_root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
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

    def run(self) -> None:  # noqa: C901
        if self._mode == "off":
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
