import json
import runpy
import struct
import sys
from types import SimpleNamespace

import pytest

from kvs3.gateway.classify import PrefixRegistry, classify


def tokenize_text(text):
    return list(text.encode("utf-8"))
from kvs3.metrics import Metrics, build_metric_definitions, render_prometheus
from kvs3.policies import WritePolicy
from kvs3.request_state import ReqState
from kvs3.tools import fingerprint, lint
from conftest import (FakeEngine, build_tier, engine_factory, make_cfg, make_job, make_key, make_req_ctx,
                      make_spec, tier_cfg_dict)


def test_classify_keeps_longest_match_when_shorter_registered_later():
    reg = PrefixRegistry()
    reg.register(tokenize_text("sys prompt extra"), doc_id="long")
    reg.register(tokenize_text("sys prompt"), doc_id="short")
    assert classify({"prompt": "sys prompt extra!"}, registry=reg, tokenizer=tokenize_text,
                     min_load_tokens=1) == ("shared", 16)


def test_metrics_flatten_without_engine_stats():
    m = Metrics()
    m.inc("x")
    out = m.flatten()
    assert out["x"] == 1.0
    assert render_prometheus(build_metric_definitions(), {"unrelated": 1})


def test_write_policy_l3_break_and_frontier_window(creds_file):
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.frontier_window_tokens = 16
    eng = FakeEngine()
    wp = WritePolicy(cfg, eng)
    k1, k2, k3, k4 = make_key(1), make_key(2), make_key(3), make_key(4)
    # Prefix order k1,k2,k3; job omits k2, so k3 parent k2 is missing -> L3 break.
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12},
                       kv_transfer_params={"kvs3": {"class": "shared"}})
    st = ReqState("r", cls="shared", store_enabled=True)
    plan = wp.plan(make_job(1, [k1, k3], ctx=ctx), st)
    assert plan.keys == []
    assert st.store_frontier_ok is True
    # Frontier window rejection: pos 24 outside [4, 20).
    eng2 = FakeEngine()
    eng2.frontier_counts = {k1: 5}
    wp2 = WritePolicy(cfg, eng2)
    cfg.write_policy.admission = "second_hit"
    ctx2 = make_req_ctx("r2", positions={k1: 4, k4: 24},
                        kv_transfer_params={"kvs3": {"class": "auto"}})
    st2 = ReqState("r2", cls="auto", store_enabled=True, frontier_key=k1)
    assert wp2.plan(make_job(2, [k4], ctx=ctx2), st2).keys == []


def test_fingerprint_full_hash_fallback_and_cli(tmp_path, monkeypatch, capsys):
    model = tmp_path / "m"
    model.mkdir()
    (model / "a.safetensors").write_bytes(struct.pack("<Q", 2) + b"{}")
    fp = fingerprint.compute_fingerprint(str(model), extras={"quant": "q"}, full_hash=True)
    assert len(fp) == 16
    rep = fingerprint.fingerprint_report(str(model), {"quant": "q"}, full_hash=True)
    assert rep["full_hash"]["a.safetensors"] == fingerprint._file_sha(
        str(model / "a.safetensors")).hex()
    monkeypatch.setattr(sys, "argv", ["kvs3-fingerprint", "--model", str(model), "--revision", "r", "--quant", "q"])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.fingerprint", run_name="__main__")
    assert ei.value.code == 0
    assert len(capsys.readouterr().out.strip()) == 16


def test_lint_weights_epoch_branches_and_cli(creds_file, tmp_path, monkeypatch, capsys):
    c = {
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [
            tier_cfg_dict(creds_file, namespace={"weights_epoch": "fenced",
                                                  "weights_version_file": "/run/kvs3/weights-version"})
        ]},
    }
    assert any("allow-fenced" in e for e in lint.lint_config(c))
    assert lint.lint_config(c, allow_fenced=True) == []
    c["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["weights_epoch"] = "weird"
    errs = lint.lint_config(c)
    assert any("weights_epoch" in e for e in errs)
    p = tmp_path / "cfg.json"
    p.write_text(json.dumps({
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [tier_cfg_dict(creds_file)]},
    }))
    monkeypatch.setattr(sys, "argv", ["kvs3-lint", "--config", str(p)])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.lint", run_name="__main__")
    assert ei.value.code == 0
    capsys.readouterr()


def test_smoke_and_warmup_module_entry(monkeypatch, capsys):
    monkeypatch.setattr(sys, "argv", ["kvs3-smoke-keyname", "kv/a"])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.smoke_keyname", run_name="__main__")
    assert ei.value.code == 0
    capsys.readouterr()
    called = []
    class Resp:
        status = 200
        def __enter__(self): return self
        def __exit__(self, *a): return False
    monkeypatch.setattr("urllib.request.urlopen", lambda *a, **k: (called.append(1) or Resp()))
    monkeypatch.setattr(sys, "argv", ["kvs3-warmup", "--url", "http://x", "--model", "m", "--prompt", "p"])
    with pytest.raises(SystemExit) as ei:
        runpy.run_module("kvs3.tools.warmup", run_name="__main__")
    assert ei.value.code == 0
    assert called


def test_tier_extra_branches(monkeypatch, creds_file, engine_factory):
    from kvs3.vllm_tier import RustFSKVTier, _Job
    from conftest import ROW_BYTES
    from vllm.v1.kv_offload.tiering.base import Completion

    # Explicit backpressure key (skips synthesis).
    bp = {"backpressure_cls": "EMABackpressureDetector", "policy_cls": "ThrottledDropPolicy",
          "high_water_s": 0.01, "low_water_s": 0.005, "failure_threshold": 3}
    spec = make_spec(tokens_per_chunk=8)
    tier, eng, _ = build_tier(monkeypatch, creds_file, spec=spec,
                              extra_cfg={"backpressure": bp, "namespace": {
                                  "model_fp": "a1b2c3d4e5f60718", "hash_algo": "sha256_cbor"}})
    assert tier._cfg.tokens_per_chunk == 8

    # Released token with no matching event (ev None) and successful load completion branch.
    eng.released.append(123)
    assert tier.get_finished_jobs() == []
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(30, [k1], ctx=ctx))
    eng.polled.append(Completion(30, [True], bytes=64, seconds=0.01, finished_at=1.0))
    done = tier.get_finished_jobs()
    assert done[0].success is True
    assert done[0].successful_keys is None
    assert done[0].deferred_release is None
