"""CS-01 fingerprint v2, golden samples, placeholder and weights verifier tests."""
from __future__ import annotations

import json
import os
import struct
import sys
import time

import pytest

from kvs3 import weights
from kvs3.config import ConfigError, TierConfig
from kvs3.metrics import Metrics
from kvs3.tools import fingerprint
from conftest import FakeEngine, build_tier, tier_cfg_dict


def _make_golden(d):
    d.mkdir(parents=True, exist_ok=True)
    (d / "config.json").write_text('{"rope_theta": 10000.0}')
    (d / "model.safetensors.index.json").write_text(
        '{"weight_map":{"a":"m-1.safetensors","b":"m-1.safetensors","c":"m-2.safetensors"}}'
    )
    h1 = (b'{"a":{"dtype":"U8","shape":[100],"data_offsets":[0,100]},'
          b'"b":{"dtype":"U8","shape":[20000],"data_offsets":[100,20100]}}')
    data1 = bytes(i % 251 for i in range(100)) + bytes((7 * i) % 253 for i in range(20000))
    (d / "m-1.safetensors").write_bytes(struct.pack("<Q", len(h1)) + h1 + data1)
    h2 = b'{"c":{"dtype":"U8","shape":[12288],"data_offsets":[0,12288]}}'
    data2 = bytes((13 * i) % 255 for i in range(12288))
    (d / "m-2.safetensors").write_bytes(struct.pack("<Q", len(h2)) + h2 + data2)
    return h1, data1


def test_fingerprint_golden_samples(tmp_path):
    d = tmp_path / "model"
    h1, data1 = _make_golden(d)
    content = fingerprint.content_digest(str(d))
    assert content.hex() == "82382b1f0fdc823c040e9eb5c525d15ff852a05a1e6ca0a2ae4dc4261b1c90b6"
    assert fingerprint.model_fp(content, {}) == "229392863a32f0a5"
    extras = {"attn_backend": "FLASH_ATTN", "hf_overrides": {}, "quant": "bf16"}
    assert fingerprint.model_fp(content, extras) == "9d1625e9b5dca33e"
    # b xor 1
    data_b = bytes(i % 251 for i in range(100)) + bytes(((7 * i) % 253) ^ 1 for i in range(20000))
    (d / "m-1.safetensors").write_bytes(struct.pack("<Q", len(h1)) + h1 + data_b)
    assert fingerprint.model_fp(fingerprint.content_digest(str(d)), {}) == "b33e76a14eebe643"
    # change byte 5000 of b (outside sample windows)
    data_c = bytearray(data1)
    data_c[100 + 5000] ^= 1
    (d / "m-1.safetensors").write_bytes(struct.pack("<Q", len(h1)) + h1 + bytes(data_c))
    assert fingerprint.model_fp(fingerprint.content_digest(str(d)), {}) == "229392863a32f0a5"
    # workers > 1 give the same result
    assert fingerprint.content_digest(str(d), workers=4).hex() == content.hex()


def test_fingerprint_whole_tensor_change_detected_and_errors(tmp_path):
    d = tmp_path / "a"
    _make_golden(d)
    fp1 = fingerprint.compute_fingerprint(str(d), extras={})
    d2 = tmp_path / "b"
    h1, data1 = _make_golden(d2)
    data2 = bytes(i % 251 for i in range(100)) + bytes(((7 * i) % 253) ^ 0xFF for i in range(20000))
    (d2 / "m-1.safetensors").write_bytes(struct.pack("<Q", len(h1)) + h1 + data2)
    assert fingerprint.compute_fingerprint(str(d2), extras={}) != fp1
    # header length invalid
    bad = tmp_path / "bad"
    bad.mkdir()
    (bad / "x.safetensors").write_bytes(struct.pack("<Q", 1) + b"x")
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.content_digest(str(bad))
    # tensor out of range
    bad2 = tmp_path / "bad2"
    bad2.mkdir()
    h = b'{"t":{"dtype":"U8","shape":[4],"data_offsets":[0,4]}}'
    (bad2 / "x.safetensors").write_bytes(struct.pack("<Q", len(h)) + h + b"xx")
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.content_digest(str(bad2))
    # index references missing shard
    bad3 = tmp_path / "bad3"
    bad3.mkdir()
    (bad3 / "model.safetensors.index.json").write_text('{"weight_map":{"x":"missing.safetensors"}}')
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.content_digest(str(bad3))
    # fallback bin/pt/gguf
    fb = tmp_path / "fallback"
    fb.mkdir()
    (fb / "model.bin").write_bytes(b"\x01" * 100)
    c = fingerprint.content_digest(str(fb))
    assert len(c) == 32
    assert fingerprint.compute_fingerprint(str(fb), extras={"quant": "q"}) == \
        fingerprint.compute_fingerprint(str(fb) + os.sep, extras={"quant": "q"})
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.model_fp(c, {"bad": 1})


def test_fingerprint_cli_json_extras_full_hash(tmp_path, capsys):
    d = tmp_path / "m"
    _make_golden(d)
    rc = fingerprint.main([
        "--model", str(d), "--json", "--full-hash", "--workers", "2",
        "--extras", '{"quant":"bf16"}', "--revision", "ignored",
    ])
    assert rc == 0
    captured = capsys.readouterr()
    payload = json.loads(captured.out)
    assert payload["model_fp"] == fingerprint.model_fp(
        bytes.fromhex(payload["content"]), {"quant": "bf16"})
    assert set(payload["full_hash"]) == {"m-1.safetensors", "m-2.safetensors"}
    assert "deprecated" in captured.err
    # legacy flags map to extras
    rc2 = fingerprint.main(["--model", str(d), "--quant", "bf16"])
    assert rc2 == 0
    assert capsys.readouterr().out.strip() == payload["model_fp"]
    # error exit code
    assert fingerprint.main(["--model", str(tmp_path / "nope")]) == 2
    capsys.readouterr()


def test_placeholder_rejected_in_parse(creds_file):
    for fp in ("0123456789abcdef", "REPLACE_WITH_KVS3_FINGERPRINT"):
        with pytest.raises(ConfigError):
            TierConfig.parse(tier_cfg_dict(creds_file, namespace={"model_fp": fp}))


def test_resolve_weights_dir(tmp_path, monkeypatch):
    d = tmp_path / "weights"
    d.mkdir()
    assert weights.resolve_weights_dir("name", str(d)) == str(d)
    assert weights.resolve_weights_dir("name", str(tmp_path / "missing")) is None
    assert weights.resolve_weights_dir(str(d)) == str(d)
    assert weights.resolve_weights_dir("") is None
    assert weights.resolve_weights_dir("definitely-not-a-real-dir-name") is None


class _SyncEngine(FakeEngine):
    def set_block(self, reason, on):
        super().set_block(reason, on)


def _wait_for(pred, timeout=2.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return True
        time.sleep(0.005)
    return False


def test_weights_verifier_modes_states_and_drain(tmp_path, caplog):
    import logging
    caplog.set_level(logging.INFO, logger="kvs3.weights")
    metrics = Metrics()
    eng = _SyncEngine()
    verdict = weights.WeightsVerdict(
        kind="ok", expected="aaaaaaaaaaaaaaaa", actual="aaaaaaaaaaaaaaaa",
        content="00" * 32, dir=str(tmp_path), latency_ms=1.0,
    )
    calls = []
    def compute():
        calls.append(1)
        return verdict
    sig = ["sig1"]
    v = weights.WeightsVerifier(
        eng, "aaaaaaaaaaaaaaaa", "model", extras={}, mode="on",
        metrics=metrics, compute_fn=compute, signature_fn=lambda: sig[0],
    )
    assert eng.blocks.get("weights_unverified") is True
    v.start()
    assert _wait_for(lambda: metrics.gauges.get(("weights_state", ()), 0.0) == 0.0)
    assert eng.blocks["weights_unverified"] is False
    assert eng.blocks["weights_mismatch"] is False
    assert len(calls) == 1
    # Drain with unchanged signature recovers from cached conclusion without recompute.
    v.on_drain()
    assert eng.blocks["weights_unverified"] is True
    assert _wait_for(lambda: eng.blocks.get("weights_unverified") is False)
    assert len(calls) == 1
    # File change after drain triggers recompute -> mismatch blocks.
    verdict2 = weights.WeightsVerdict(
        kind="mismatch", expected="aaaaaaaaaaaaaaaa", actual="bbbbbbbbbbbbbbbb",
        dir=str(tmp_path), latency_ms=1.0,
    )
    v._compute_fn = lambda: (calls.append(2) or verdict2)
    sig[0] = "sig2"
    v.on_drain()
    assert _wait_for(lambda: eng.blocks.get("weights_mismatch") is True)
    assert eng.blocks.get("weights_unverified") is False
    assert metrics.gauges[("weights_state", ())] == 2.0
    assert "event=weights_verdict" in caplog.text
    v.stop()
    assert not v.is_alive()

    # off mode is disabled and never blocks.
    eng2 = _SyncEngine()
    m2 = Metrics()
    off = weights.WeightsVerifier(eng2, "aaaaaaaaaaaaaaaa", None, mode="off", metrics=m2)
    assert eng2.blocks == {}
    assert m2.gauges[("weights_state", ())] == 4.0
    off.start()
    off.stop()


def test_weights_verifier_unverifiable_on_vs_strict_and_timeout(monkeypatch):
    # unverifiable allowed in mode on (first time)
    eng = _SyncEngine()
    m = Metrics()
    bad = weights.WeightsVerdict(kind="unverifiable", expected="aaaaaaaaaaaaaaaa",
                                 detail="no dir")
    v = weights.WeightsVerifier(eng, "aaaaaaaaaaaaaaaa", None, mode="on", metrics=m,
                                compute_fn=lambda: bad, signature_fn=lambda: "s")
    v.start()
    assert _wait_for(lambda: m.gauges.get(("weights_state", ()), 0.0) == 3.0)
    assert eng.blocks["weights_unverified"] is False
    assert eng.blocks["weights_mismatch"] is False
    v.stop()
    # strict keeps it blocked
    eng2 = _SyncEngine()
    m2 = Metrics()
    v2 = weights.WeightsVerifier(eng2, "aaaaaaaaaaaaaaaa", None, mode="strict", metrics=m2,
                                 compute_fn=lambda: bad, signature_fn=lambda: "s")
    v2.start()
    assert _wait_for(lambda: m2.gauges.get(("weights_state", ()), 0.0) == 2.0)
    assert eng2.blocks["weights_unverified"] is True
    v2.stop()

    # Subprocess failure modes -> unverifiable.
    tmp = None
    eng3 = _SyncEngine()
    v3 = weights.WeightsVerifier(eng3, "aaaaaaaaaaaaaaaa", "/missing/name", mode="strict",
                                 metrics=Metrics())
    verdict = v3._compute()
    assert verdict.kind == "unverifiable"

    class Proc:
        def __init__(self, returncode=0, stdout="", stderr=""):
            self.returncode = returncode
            self.stdout = stdout
            self.stderr = stderr

    monkeypatch.setattr(weights.subprocess, "run",
                        lambda *a, **k: (_ for _ in ()).throw(
                            weights.subprocess.TimeoutExpired("x", 1)))
    v3._resolve_dir = lambda: "/tmp"
    assert v3._compute().kind == "unverifiable"
    monkeypatch.setattr(weights.subprocess, "run", lambda *a, **k: Proc(2, "", "boom"))
    assert v3._compute().kind == "unverifiable"
    monkeypatch.setattr(weights.subprocess, "run", lambda *a, **k: Proc(0, "notjson", ""))
    assert v3._compute().kind == "unverifiable"
    expected = "aaaaaaaaaaaaaaaa"
    monkeypatch.setattr(weights.subprocess, "run",
                        lambda *a, **k: Proc(0, json.dumps({"model_fp": expected, "content": "aa"}), ""))
    got = v3._compute()
    assert got.kind == "ok" and got.actual == expected


def test_tier_off_and_on_weights_integration(monkeypatch, creds_file):
    # fp_verify off records state 4 and adds no block.
    tier, eng, _ = build_tier(monkeypatch, creds_file,
                              cfg_overrides={"features": {"fp_verify": "off"}})
    assert tier._weights is None
    assert tier._metrics.gauges.get(("weights_state", ()), None) == 4.0
    tier.shutdown()
    # default on creates verifier and calls engine.set_block at construction.
    tier2, eng2, _ = build_tier(monkeypatch, creds_file)
    assert tier2._weights is not None
    tier2.drain_jobs()
    tier2.shutdown()


def test_c050_cs05_ffi_path_is_used_only_with_weight_version_file(tmp_path):
    class FfiEngine(_SyncEngine):
        def __init__(self):
            super().__init__()
            self.fp_calls = []
            self.submits = []

        def fp_request(self, sig=None):
            self.fp_calls.append(sig)
            return (0, "", None)

        def submit_weights_fp(self, drain_no, file_no, fp, sig=None):
            self.submits.append((drain_no, file_no, fp, sig))

    eng = FfiEngine()
    m = Metrics()
    v = weights.WeightsVerifier(
        eng, "aaaaaaaaaaaaaaaa", None, mode="strict", metrics=m,
        weights_version_file=str(tmp_path / "weights-version"),
    )
    assert v._new_ffi is True
    v.start()
    assert _wait_for(lambda: len(eng.fp_calls) >= 1)
    assert m.gauges[("weights_state", ())] == 0.0
    v.stop()
    # Static/unversioned deployments keep the legacy path so missing model
    # directories remain unverifiable rather than permanently fencing startup.
    eng2 = FfiEngine()
    v2 = weights.WeightsVerifier(eng2, "aaaaaaaaaaaaaaaa", None, mode="on", metrics=Metrics())
    assert v2._new_ffi is False
