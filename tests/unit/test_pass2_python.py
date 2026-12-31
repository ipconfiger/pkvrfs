"""Pass 2 Python-lane regression tests (C149/C151/C153/C162/C164/C166/C170/C174-180/C203/C269)."""
from __future__ import annotations

import importlib.util
import json
import logging
import os
import sys
import time
from pathlib import Path

import pytest

from conftest import (
    FakeEngine,
    FakeTypedEngine,
    build_tier,
    make_job,
    make_key,
    make_req_ctx,
    make_spec,
    tier_cfg_dict,
)
from kvs3 import compat, hints, identity, weights
from kvs3.config import ConfigError, TierConfig
from kvs3.gateway import plugin as gw_plugin
from kvs3.metrics import Metrics
from kvs3.policies import ReadPolicy
from kvs3.tools import configure, gen_config
from vllm.v1.kv_offload.base import LookupResult
from vllm.v1.kv_offload.tiering.base import Completion

ROOT = Path(__file__).resolve().parents[2]


class Clock:
    def __init__(self, t=0.0):
        self.t = t

    def __call__(self):
        return self.t

    def advance(self, dt):
        self.t += dt


def _wait_for(pred, timeout=3.0):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if pred():
            return True
        time.sleep(0.01)
    return False


def _v2_tier(monkeypatch, creds_file, **overrides):
    feats = {"read_exec": "v2", "read_stop": True, "admission_bw": "v2"}
    feats.update(overrides.pop("features", {}))
    rp = {
        "mode": "ttft", "gamma": 0.9, "min_load_tokens": 4,
        "prefill_cost": {"a_s_per_tok": 0.2, "b_s_per_tok2": 0.0},
        "t_fixed_s": 0.05,
    }
    rp.update(overrides.pop("read_policy", {}))
    return build_tier(
        monkeypatch, creds_file,
        cfg_overrides={"features": feats, "read_policy": rp, **overrides},
    )


# --------------------------------------------------------------------------
# C149 stale wait_t0 / load-time charged to tentative wait
# --------------------------------------------------------------------------
def test_c149_wait_budget_excludes_load_time(monkeypatch, creds_file):
    clock = Clock(0.0)
    tier, eng, _ = _v2_tier(monkeypatch, creds_file)
    tier._clock = clock
    tier._read._clock = clock
    k1, k2 = make_key(1), make_key(2)
    eng.present = {k1}
    eng.contiguous_map = {k1: True}
    eng.probe_runs = 1
    eng.probe_flags = 1 | 2
    eng.b_share = 1e12
    eng.inflight_read = 0
    eng.tentative_rows = 1
    eng.tentative_eta_ms = 100
    ctx = make_req_ctx("v2a", positions={k1: 4, k2: 8}, num_prompt_tokens=64)
    tier.on_new_request(ctx)
    p = tier._req["v2a"].plan
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    assert tier.lookup(k2, ctx) == LookupResult.RETRY
    assert p.waiting is True
    tier.submit_load(make_job(1, [k1], ctx=ctx))
    assert p.loads == 1
    clock.advance(2.0)
    tier.on_schedule_end()
    # Step boundary while load is in flight: replan pauses the wait clock.
    tier.lookup(k1, ctx)
    tier.lookup(k2, ctx)
    assert p.waiting is True and p.wait_paused is True
    assert p.wait_used < 0.05
    # Load completes; the old bug charged the 2s load to waited.
    eng.polled.append(Completion(1, [True], bytes=64, seconds=0.0, finished_at=2.0))
    tier.get_finished_jobs()
    assert p.loads == 0
    eng.probe_flags = 1  # k2 is now present, no longer tentative
    eng.present = {k1, k2}
    clock.advance(0.01)
    tier.on_schedule_end()
    r = tier.lookup(k2, ctx)
    assert r == LookupResult.HIT
    assert p.wait_over is False
    assert p.wait_used < 0.05
    assert p.wait_t0 == 0.0 and p.waiting is False


# --------------------------------------------------------------------------
# C151 on_request_keys chain alignment / rebuild
# --------------------------------------------------------------------------
def test_c151_on_request_keys_filters_unaligned_and_rebuilds(monkeypatch, creds_file):
    tier, eng, _ = _v2_tier(monkeypatch, creds_file, read_policy={
        "mode": "throughput", "ttft_budget_s": 100.0, "min_load_tokens": 4})
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    eng.present = {k1, k2}
    eng.contiguous_map = {k1: True, k2: True}
    eng.probe_runs = None
    eng.probe_flags = 1
    eng.b_share = 1e12
    eng.inflight_read = 0
    tier._api = compat.VMain
    tier._pushes_keys = True
    ctx = make_req_ctx("m1", positions={k1: 4, k3: 6, k2: 8})
    tier.on_new_request(ctx)
    st = tier._req["m1"]
    tier.on_request_keys([k1, k3, k2], {k1: 4, k3: 6, k2: 8}, ctx)
    assert st.chain.keys == [k1, k2]
    assert st.chain.index.get(k2) == 1
    assert st.index_of(ctx, k2, tier._cfg) == 1
    assert tier.lookup(k2, ctx) == LookupResult.HIT
    # Sequence positions are supported too.
    tier.on_request_keys([k1, k3, k2], [4, 6, 8], ctx)
    assert st.chain.keys == [k1, k2]
    # Gaps stop the contiguous rebuild rather than corrupting positions.
    ctx2 = make_req_ctx("m2")
    tier.on_new_request(ctx2)
    st2 = tier._req["m2"]
    tier.on_request_keys([k1, k3], {k1: 4, k3: 12}, ctx2)
    assert st2.chain.keys == [k1]


# --------------------------------------------------------------------------
# C153 zero rows with min_load_tokens=0
# --------------------------------------------------------------------------
def test_c153_zero_rows_never_admissible(monkeypatch, creds_file):
    tier, eng, _ = _v2_tier(monkeypatch, creds_file, read_policy={
        "mode": "throughput", "ttft_budget_s": 100.0, "min_load_tokens": 0})
    assert tier._cfg.read_policy.min_load_tokens == 0
    rp = ReadPolicy(tier._cfg, eng, tier._clock)
    v = rp.decide(0, 0, 0.0, 1e6, 0.0)
    assert v.ok is False and v.reason == "absent"
    k1 = make_key(1)
    eng.present = set()
    eng.contiguous_map = {}
    eng.probe_runs = 0
    eng.probe_flags = 1
    eng.b_share = 1e12
    eng.inflight_read = 0
    ctx = make_req_ctx("z1", positions={k1: 4}, num_prompt_tokens=64)
    tier.on_new_request(ctx)
    st = tier._req["z1"]
    assert tier.lookup(k1, ctx) == LookupResult.MISS
    assert st.plan.first_hit_at == 0.0
    for (name, labels), _val in tier._metrics.counters.items():
        if name == "read_admission_total":
            labels_d = dict(labels)
            assert labels_d.get("decision") != "admit"
        if name == "lookup_decisions_total":
            assert dict(labels).get("decision") != "hit"


# --------------------------------------------------------------------------
# C154/C155 store events follow ok flags; exists rows transfer 0 bytes
# --------------------------------------------------------------------------
def _seg_tier(monkeypatch, creds_file, max_chunks=2, enable_events=True):
    overrides = {"io": {"segment_max_chunks": max_chunks},
                 "features": {"segment_v1_unsafe": True}}
    spec = make_spec(enable_kv_cache_events=True) if enable_events else None
    return build_tier(
        monkeypatch, creds_file, cfg_overrides=overrides, spec=spec,
        enable_kv_events=enable_events, engine_cls=FakeTypedEngine,
    )


def test_c154_non_coalesced_exists_row_emits_event(monkeypatch, creds_file):
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=0)
    k1 = make_key(1)
    ctx = make_req_ctx("e1", positions={k1: 4},
                       kv_transfer_params={"kvs3": {"class": "shared"}},
                       num_prompt_tokens=64)
    tier.on_new_request(ctx)
    tier.submit_store(make_job(11, [k1], ctx=ctx))
    eng.polled.append(Completion(
        11, [True], bytes=0, seconds=0.1, finished_at=1.0,
        failures=(7,), outcome="skipped",
    ))
    tier.get_finished_jobs()
    events = tier.take_events()
    assert [e.keys for e in events] == [[k1]]


def test_c155_coalesced_exists_row_zero_transfer_bytes(monkeypatch, creds_file):
    tier, eng, _ = _seg_tier(monkeypatch, creds_file, max_chunks=2)
    k1, k2 = make_key(1), make_key(2)
    ctxs = [make_req_ctx(f"c{i}", positions={k: (i + 1) * 4},
                         kv_transfer_params={"kvs3": {"class": "shared"}},
                         num_prompt_tokens=64)
            for i, k in enumerate((k1, k2))]
    for ctx in ctxs:
        tier.on_new_request(ctx)
    tier.submit_store(make_job(21, [k1], ctx=ctxs[0]))
    tier.submit_store(make_job(22, [k2], ctx=ctxs[1]))
    assert len(eng.puts_typed) == 1
    call = eng.puts_typed[0]
    eng.polled.append(Completion(
        call.job_id, [True, True], bytes=64, seconds=0.2, finished_at=2.0,
        failures=(0, 7), outcome="partial",
    ))
    done = tier.get_finished_jobs()
    assert [d.transfer_bytes for d in done] == [64, 0]
    assert tier._metrics.counters[("bytes_total", (("op", "put"),))] == 64
    events = tier.take_events()
    assert [e.keys for e in events] == [[k1], [k2]]


# --------------------------------------------------------------------------
# C162 catalog URL / control_tls parity
# --------------------------------------------------------------------------
def test_c162_catalog_https_requires_control_tls(creds_file, tmp_path):
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, catalog_url="https://cat:7070"))
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file,
            features={"catalog_urls": ["http://a:7070", "https://b:7070"]},
        ))
    ca = tmp_path / "ca.pem"
    ca.write_text("ca")
    cfg = TierConfig.parse(tier_cfg_dict(
        creds_file, catalog_url="https://cat:7070",
        features={"control_tls": "on", "control_tls_ca": "",
                  "catalog_urls": ["http://a:7070", "https://b:7070"]},
    ))
    assert cfg.features.control_tls == "on"
    assert cfg.features.control_tls_ca == ""
    # Supplied CA must be readable.
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file, catalog_url="https://cat:7070",
            features={"control_tls": "on", "control_tls_ca": str(tmp_path / "no.pem")},
        ))


# --------------------------------------------------------------------------
# C164 gen_config missing/stale artifacts and docs splicing
# --------------------------------------------------------------------------
def test_c164_gen_config_missing_outputs_are_stale(tmp_path):
    py_out = tmp_path / "py.py"
    assert gen_config.main(["--py-out", str(py_out)]) == 0
    assert gen_config.main(["--check", "--py-out", str(py_out)]) == 0
    missing_rust = tmp_path / "missing.rs"
    missing_docs = tmp_path / "missing.md"
    assert gen_config.main([
        "--check", "--py-out", str(py_out),
        "--rust-out", str(missing_rust),
    ]) == 1
    assert gen_config.main([
        "--check", "--py-out", str(py_out),
        "--docs-out", str(missing_docs),
    ]) == 1
    schema = gen_config.load_schema(gen_config.DEFAULT_SCHEMA)
    rust_text = gen_config.render_rust(schema)
    assert "KeySpec" in rust_text and "check_shape" in rust_text
    assert "Handoff" not in rust_text
    rust_out = tmp_path / "config_gen.rs"
    rust_out.write_text(rust_text, encoding="utf-8")
    assert gen_config.main([
        "--check", "--py-out", str(py_out), "--rust-out", str(rust_out),
    ]) == 0


def test_c164_docs_splice_preserves_surrounding_text(tmp_path):
    py_out = tmp_path / "py.py"
    assert gen_config.main(["--py-out", str(py_out)]) == 0
    docs = tmp_path / "reference.md"
    docs.write_text(
        "intro text\n<!-- BEGIN CONFIG SCHEMA -->\nold table\n"
        "<!-- END CONFIG SCHEMA -->\nfooter text\n", encoding="utf-8")
    assert gen_config.main([
        "--py-out", str(py_out), "--docs-out", str(docs),
    ]) == 0
    text = docs.read_text(encoding="utf-8")
    assert text.startswith("intro text\n<!-- BEGIN CONFIG SCHEMA -->")
    assert text.endswith("<!-- END CONFIG SCHEMA -->\nfooter text\n")
    assert "| `io.segment_max_bytes` |" in text
    assert gen_config.main([
        "--check", "--py-out", str(py_out), "--docs-out", str(docs),
    ]) == 0
    docs.write_text(text.replace("io.segment_max_bytes", "io.bogus_key"),
                    encoding="utf-8")
    assert gen_config.main([
        "--check", "--py-out", str(py_out), "--docs-out", str(docs),
    ]) == 1
    # Missing markers fail instead of clobbering the file.
    nomark = tmp_path / "nomark.md"
    nomark.write_text("keep me\n", encoding="utf-8")
    assert gen_config.main([
        "--py-out", str(py_out), "--docs-out", str(nomark),
    ]) == 1
    assert nomark.read_text(encoding="utf-8") == "keep me\n"


# --------------------------------------------------------------------------
# C170 configure stored fp_extras / --full-hash
# --------------------------------------------------------------------------
def _configure_model(tmp_path):
    d = tmp_path / "model"
    d.mkdir()
    (d / "config.json").write_text(json.dumps({
        "architectures": ["LlamaForCausalLM"], "model_type": "llama",
        "hidden_size": 4096, "num_hidden_layers": 32, "num_attention_heads": 32,
        "num_key_value_heads": 8, "torch_dtype": "bfloat16",
        "max_position_embeddings": 131072,
    }), encoding="utf-8")
    (d / "model.safetensors").write_bytes(b"\x02\x00\x00\x00\x00\x00\x00\x00{}")
    return str(d)


def test_c170_check_uses_stored_fp_extras_and_full_hash(tmp_path, capsys, creds_file):
    model = _configure_model(tmp_path)
    cal = tmp_path / "cal.json"
    samples = []
    for L in (2048, 8192, 32768, 65536):
        val = 5.05e-5 * L + 4.73e-10 * L * L
        samples.extend({"length_tokens": L, "ttft_s": val} for _ in range(20))
    cal.write_text(json.dumps({
        "schema_version": 1, "t0_7": {"samples": samples},
        "h2d_bytes_per_s": 2.5e10, "write_rate_bytes_s": 1.25e8, "t_fixed_s": 0.05,
    }), encoding="utf-8")
    tier = tier_cfg_dict(creds_file)
    base = {
        "kv_connector": "OffloadingConnector", "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec", "cpu_bytes_to_use": 536870912,
            "block_size": 64, "eviction_policy": "arc", "offload_prompt_only": True,
            "sync_load_budget_bytes": 134217728, "canonical_layout": False,
            "secondary_tiers": [tier],
        },
    }
    basep = tmp_path / "base.json"
    basep.write_text(json.dumps(base), encoding="utf-8")
    out = tmp_path / "out.json"
    rep = tmp_path / "report.json"
    rc = configure.main([
        "generate", "--base", str(basep), "--model-dir", model,
        "--revision", "r", "--quant", "q",
        "--hf-overrides", '{"x":1}', "--calibration", str(cal),
        "--full-hash", "--out", str(out), "--report", str(rep),
    ])
    capsys.readouterr()
    assert rc == 0
    report = json.loads(rep.read_text(encoding="utf-8"))
    assert report["fingerprint"]["full_hash"]["model.safetensors"]
    cfg = json.loads(out.read_text(encoding="utf-8"))
    stored = cfg["kv_connector_extra_config"]["secondary_tiers"][0]["features"]["fp_extras"]
    assert stored["hf_overrides"] == {"x": 1}
    # check without repeating --hf-overrides uses stored extras and passes.
    rc = configure.main([
        "check", "--config", str(out), "--model-dir", model,
        "--revision", "r", "--quant", "q", "--full-hash", "--json",
    ])
    out_text = capsys.readouterr().out
    payload = json.loads(out_text)
    assert rc == 0, payload
    assert payload["fingerprint"]["full_hash"]["model.safetensors"]
    assert payload["fingerprint"]["extras"]["hf_overrides"] == {"x": 1}


# --------------------------------------------------------------------------
# C174/C181 gateway tenant validation and session header case
# --------------------------------------------------------------------------
def _load_gateway_server():
    path = ROOT / "examples" / "gateway" / "server.py"
    spec = importlib.util.spec_from_file_location("kvs3_example_gateway", path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


def test_c174_gateway_rejects_empty_keys_and_secrets(tmp_path):
    mod = _load_gateway_server()
    good = tmp_path / "t.toml"
    good.write_text(
        '[[tenants]]\nname="acme"\napi_key="client"\n'
        'salt_key="salt"\nhmac_key="hmac"\n', encoding="utf-8")
    tenants = mod.load_tenants(str(good))
    assert mod.authenticate("Bearer client", tenants)["name"] == "acme"
    assert mod.authenticate("Bearer ", tenants) is None
    assert mod.authenticate("Bearer", tenants) is None
    bad_cases = [
        '[[tenants]]\nname="a"\nsalt_key="s"\nhmac_key="h"\n',
        '[[tenants]]\nname="a"\napi_key=""\nsalt_key="s"\nhmac_key="h"\n',
        '[[tenants]]\nname="a"\napi_key="k"\nhmac_key="h"\n',
        '[[tenants]]\nname="a"\napi_key="k"\nsalt_key="s"\n',
        '[[tenants]]\nname=""\napi_key="k"\nsalt_key="s"\nhmac_key="h"\n',
    ]
    for i, text in enumerate(bad_cases):
        p = tmp_path / f"bad{i}.toml"
        p.write_text(text, encoding="utf-8")
        with pytest.raises(ValueError):
            mod.load_tenants(str(p))
    dup_key = tmp_path / "dupkey.toml"
    dup_key.write_text(
        '[[tenants]]\nname="a"\napi_key="k"\nsalt_key="s"\nhmac_key="h"\n'
        '[[tenants]]\nname="b"\napi_key="k"\nsalt_key="s2"\nhmac_key="h2"\n',
        encoding="utf-8")
    with pytest.raises(ValueError):
        mod.load_tenants(str(dup_key))
    dup_name = tmp_path / "dupname.toml"
    dup_name.write_text(
        '[[tenants]]\nname="a"\napi_key="k1"\nsalt_key="s"\nhmac_key="h"\n'
        '[[tenants]]\nname="a"\napi_key="k2"\nsalt_key="s2"\nhmac_key="h2"\n',
        encoding="utf-8")
    with pytest.raises(ValueError):
        mod.load_tenants(str(dup_name))


def test_c181_gateway_session_header_case_insensitive():
    mod = _load_gateway_server()
    insts = ["u1", "u2", "u3", "u4"]
    a = mod.pick_upstream(insts, {"prompt": "a"}, {"X-Session-ID": "sess"})
    b = mod.pick_upstream(insts, {"prompt": "b"}, {"X-Session-ID": "sess"})
    c = mod.pick_upstream(insts, {"prompt": "c"}, {"x-session-id": "sess"})
    assert a == b == c


# --------------------------------------------------------------------------
# C175 boot id in ack + weights_version boot change detection
# --------------------------------------------------------------------------
class _FfiEngine(FakeEngine):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.fp_calls = []
        self.submits = []
        self.fp_payload = (0, "", None)

    def fp_request(self, sig=None):
        self.fp_calls.append(sig)
        return self.fp_payload

    def submit_weights_fp(self, drain_no, file_no, fp, sig=None):
        self.submits.append((drain_no, file_no, fp, sig))


def test_c175_ack_boot_id_and_commit_boot_change(tmp_path):
    vf = tmp_path / "version.json"
    eng = _FfiEngine()
    eng.fp_payload = (5, "nonce1", None)
    v = weights.WeightsVerifier(
        eng, "aaaaaaaaaaaaaaaa", None, mode="strict", metrics=Metrics(),
        weights_version_file=str(vf), instance_id="inst-a", boot_id="boot-A",
    )
    v.start()
    try:
        inst16 = identity.inst16("inst-a")
        ack = vf.parent / (vf.name + ".ack") / inst16
        assert _wait_for(lambda: ack.is_file())
        payload = json.loads(ack.read_text(encoding="utf-8"))
        assert payload["boot"] == "boot-A" and payload["nonce"] == "nonce1"
    finally:
        v.stop()
    # Default boot id comes from identity.boot_id(), not an unset env var.
    eng2 = _FfiEngine()
    eng2.fp_payload = (5, "nonce2", None)
    v2 = weights.WeightsVerifier(
        eng2, "aaaaaaaaaaaaaaaa", None, mode="strict", metrics=Metrics(),
        weights_version_file=str(vf), instance_id="inst-b",
    )
    assert v2._boot_id == identity.boot_id()
    v2.start()
    try:
        ack2 = vf.parent / (vf.name + ".ack") / identity.inst16("inst-b")
        assert _wait_for(lambda: ack2.is_file())
        assert json.loads(ack2.read_text(encoding="utf-8"))["boot"] == identity.boot_id()
    finally:
        v2.stop()
    # weights_version commit detects a boot change between begin and commit.
    from kvs3.tools import weights_version as wv
    (vf.parent / (vf.name + ".ack") / "_begin.json").write_text(json.dumps({
        "nonce": "nonce1", "instances": {identity.inst16("inst-a"): "boot-A"},
    }), encoding="utf-8")
    ack.write_text(json.dumps({
        "nonce": "nonce1", "boot": "boot-B", "state": 5,
    }), encoding="utf-8")
    rc = wv.main(["commit", "--file", str(vf), "--version", "v2", "--in-memory"])
    assert rc == 1


# --------------------------------------------------------------------------
# C176/C177 weights verifier failure recovery, subprocess lifecycle, stale fp
# --------------------------------------------------------------------------
class _FakeProc:
    def __init__(self, out="", rc=0, alive=False):
        import io
        self._out = io.StringIO(out)
        self.stdout = self._out
        self.returncode = None if alive else rc
        self.terminated = False
        self.killed = False

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated = True
        self.returncode = -15

    def kill(self):
        self.killed = True
        self.returncode = -9

    def wait(self, timeout=None):
        return self.returncode


def test_c176_weights_verifier_recovers_after_bad_json(monkeypatch, tmp_path):
    eng = _FfiEngine()
    eng.fp_payload = (0, "", (1, 1))
    procs = []

    def fake_popen(argv, **kw):
        if not procs:
            p = _FakeProc(out="not-json", rc=0)
        else:
            p = _FakeProc(out=json.dumps({"model_fp": "aaaaaaaaaaaaaaaa"}), rc=0)
        procs.append(p)
        return p

    monkeypatch.setattr(weights.subprocess, "Popen", fake_popen)
    v = weights.WeightsVerifier(
        eng, "aaaaaaaaaaaaaaaa", str(tmp_path), mode="strict", metrics=Metrics(),
        weights_version_file=str(tmp_path / "v.json"),
        signature_fn=lambda: "sig1",
    )
    v.start()
    try:
        assert _wait_for(lambda: bool(eng.submits), timeout=4.0)
        assert len(procs) >= 2
        assert eng.submits[0][2] == "aaaaaaaaaaaaaaaa"
        # After recovery the pair is completed rather than wedged.
        assert v._pending_pair is None
    finally:
        v.stop()


def test_c177_weights_verifier_terminates_old_proc_and_discards_stale_sig(
        monkeypatch, tmp_path):
    # Process leaked across pair changes / loading: terminate both.
    eng = _FfiEngine()
    eng.fp_payload = (0, "", (1, 1))
    procs = []

    def fake_popen(argv, **kw):
        p = _FakeProc(out="", rc=0, alive=True)
        procs.append(p)
        return p

    monkeypatch.setattr(weights.subprocess, "Popen", fake_popen)
    v = weights.WeightsVerifier(
        eng, "aaaaaaaaaaaaaaaa", str(tmp_path), mode="strict", metrics=Metrics(),
        weights_version_file=str(tmp_path / "v.json"),
        signature_fn=lambda: "sig1",
    )
    v.start()
    try:
        assert _wait_for(lambda: len(procs) == 1)
        eng.fp_payload = (0, "", (2, 2))
        assert _wait_for(lambda: len(procs) == 2)
        assert procs[0].terminated
        eng.fp_payload = (0, "", None)  # loading: cancel in-flight fingerprint
        assert _wait_for(lambda: procs[1].terminated)
        assert v._pending_pair is None and v._proc is None
    finally:
        v.stop()

    # Stale result computed under an old signature is discarded, then retried.
    eng2 = _FfiEngine()
    eng2.fp_payload = (0, "", (3, 3))
    sig = ["sig-old"]
    calls = []

    def compute():
        calls.append(sig[0])
        if len(calls) == 1:
            sig[0] = "sig-new"
        return weights.WeightsVerdict(
            kind="ok", expected="aaaaaaaaaaaaaaaa", actual="aaaaaaaaaaaaaaaa")
    v2 = weights.WeightsVerifier(
        eng2, "aaaaaaaaaaaaaaaa", str(tmp_path), mode="strict", metrics=Metrics(),
        weights_version_file=str(tmp_path / "v.json"),
        compute_fn=compute, signature_fn=lambda: sig[0],
    )
    v2.start()
    try:
        assert _wait_for(lambda: bool(eng2.submits), timeout=3.0)
        # First computed result was discarded because signature changed.
        expected_sig = v2._fp_signature()
        assert all(sub[3] == expected_sig for sub in eng2.submits)
        assert "sig-old" in calls
    finally:
        v2.stop()


# --------------------------------------------------------------------------
# C178 PYTHONPATH guard points at python/ (parent of kvs3)
# --------------------------------------------------------------------------
def test_c178_pkg_root_points_to_python_dir(monkeypatch, tmp_path):
    import kvs3
    root = weights._pkg_root()
    # The package root is the directory that contains the kvs3 package, in
    # both a source checkout (python/) and an installed wheel (site-packages).
    assert os.path.dirname(os.path.abspath(kvs3.__file__)) == os.path.join(root, "kvs3")
    assert os.path.isdir(os.path.join(root, "kvs3"))
    captured = {}

    class Proc:
        returncode = 0
        stdout = '{"model_fp":"aaaaaaaaaaaaaaaa","content":"00"}'
        stderr = ""

    def fake_run(argv, **kw):
        captured["env"] = kw.get("env", {})
        return Proc()

    monkeypatch.setattr(weights.subprocess, "run", fake_run)
    v = weights.WeightsVerifier(
        FakeEngine(), "aaaaaaaaaaaaaaaa", None, mode="strict",
        weights_dir=str(tmp_path),
    )
    verdict = v._compute()
    assert verdict.kind == "ok"
    first = captured["env"]["PYTHONPATH"].split(os.pathsep)[0]
    assert os.path.isdir(os.path.join(first, "kvs3"))


# --------------------------------------------------------------------------
# C179/C180 secret files: UTF-8 errors, permissions, normalization
# --------------------------------------------------------------------------
def test_c179_non_utf8_secret_files_do_not_crash(tmp_path):
    p = tmp_path / "secret.key"
    p.write_bytes(b"\xff\xfe\x00bad")
    os.chmod(p, 0o600)
    sf = identity.SecretFile(str(p), metrics=Metrics())
    assert sf.keys() == ()
    tf = identity.TokenFile(str(p), instance_id="i")
    assert tf.current_token() is None
    hk = hints.HintKeys(str(p), metrics=Metrics())
    assert hk.current() == ()
    # Valid file then invalid UTF-8 rewrite: last good keys retained, thread alive.
    good = tmp_path / "good.key"
    good.write_text("k1\nk2\n", encoding="utf-8")
    os.chmod(good, 0o600)
    m_sf, m_tf, m_hk = Metrics(), Metrics(), Metrics()
    sf2 = identity.SecretFile(str(good), metrics=m_sf)
    assert sf2.keys() == (b"k1", b"k2")
    tf2 = identity.TokenFile(str(good), instance_id="i", metrics=m_tf)
    hk2 = hints.HintKeys(str(good), metrics=m_hk)
    try:
        for obj in (sf2, tf2, hk2):
            assert obj._thread is not None and obj._thread.is_alive()
        good.write_bytes(b"\xff\xfe")
        # The background poll threads observe the invalid UTF-8 file and stay
        # alive while retaining the last good keys.
        assert _wait_for(lambda: (
            any(k[0] == "secret_reload_failed_total" for k in m_sf.counters)
            and any(k[0] == "secret_reload_failed_total" for k in m_tf.counters)
            and any(k[0] == "hints_rejected_total" for k in m_hk.counters)),
            timeout=3.0)
        for obj in (sf2, tf2, hk2):
            assert obj._thread is not None and obj._thread.is_alive()
        assert sf2.keys() == (b"k1", b"k2")
        assert tf2.reload(force=True) is False
        hk2._poll_once()
        assert hk2.current() == (b"k1", b"k2")
    finally:
        for obj in (sf2, tf2, hk2):
            obj.stop()


def test_c180_hint_keys_permissions_lines_and_env_normalization(tmp_path, monkeypatch):
    p = tmp_path / "hints.key"
    p.write_text("k1\nk2\n", encoding="utf-8")
    os.chmod(p, 0o644)
    m = Metrics()
    hk = hints.HintKeys(str(p), metrics=m)
    hk.stop()
    assert hk.current() == ()
    assert ("hints_rejected_total", (("reason", "key_reload_failed"),)) in m.counters
    os.chmod(p, 0o600)
    hk2 = hints.HintKeys(str(p), metrics=Metrics())
    assert hk2.current() == (b"k1", b"k2")
    hk2.stop()
    p.write_text("k1\nk2\nk3\n", encoding="utf-8")
    os.chmod(p, 0o600)
    hk3 = hints.HintKeys(str(p), metrics=Metrics())
    hk3.stop()
    assert hk3.current() == ()  # >2 lines rejected, not truncated
    # Env key normalization matches the gateway and legacy loader.
    monkeypatch.setenv("KVS3_GATEWAY_HMAC_KEY", "secret\n")
    hk_env = hints.HintKeys(None)
    assert hk_env.current() == (b"secret",)
    assert gw_plugin._resolve_hmac_key(None) == b"secret"
    from kvs3 import request_state
    assert request_state._load_hmac_key(None) == b"secret"
    signed = hints.sign_hint({
        "v": 2, "class": "auto", "tenant": "acme", "persist": False,
        "max_offload_tokens": None, "ts": 1700000000, "nonce": "0123456789abcdef",
        "digest": "e3b0c44298fc1c14", "rid": "0123456789abcdeffedcba9876543210",
    }, gw_plugin._resolve_hmac_key(None))
    assert hints.verify_hint(signed, hk_env.current(), now=1700000000) == (True, "ok")


# --------------------------------------------------------------------------
# C269 drain_jobs flush_ms and buffered writes submitted before drain
# --------------------------------------------------------------------------
class _DrainEngine(FakeTypedEngine):
    def __init__(self, *a, **k):
        super().__init__(*a, **k)
        self.drain_calls = []

    def drain(self, cancel_queued=True, flush_ms=0):
        self.drain_calls.append((cancel_queued, flush_ms))
        self.drained.append(cancel_queued)


def test_c269_drain_flushes_buffer_then_passes_flush_ms(monkeypatch, creds_file):
    tier, eng, _ = build_tier(
        monkeypatch, creds_file,
        cfg_overrides={"io": {"segment_max_chunks": 4},
                       "features": {"segment_v1_unsafe": True}},
        engine_cls=_DrainEngine,
    )
    k1 = make_key(1)
    ctx = make_req_ctx("d1", positions={k1: 4},
                       kv_transfer_params={"kvs3": {"class": "shared"}},
                       num_prompt_tokens=64)
    tier.on_new_request(ctx)
    tier.submit_store(make_job(31, [k1], ctx=ctx))
    assert eng.puts_typed == []
    tier.drain_jobs()
    assert [c.keys for c in eng.puts_typed] == [[k1]]
    assert eng.drain_calls == [(True, 2000)]
    tier.shutdown()
    # Fenced engines pass flush_ms=0.
    tier_f, eng_f, _ = build_tier(
        monkeypatch, creds_file,
        cfg_overrides={"namespace": {"weights_epoch": "fenced"},
                       "features": {"fenced_unversioned_unsafe": True,
                                    "segment_v1_unsafe": True},
                       "io": {"segment_max_chunks": 4}},
        engine_cls=_DrainEngine,
    )
    tier_f.drain_jobs()
    assert eng_f.drain_calls == [(True, 0)]
    tier_f.shutdown()



# --------------------------------------------------------------------------
# C163 Python-side durability default parity (Rust/docs/templates tracked as
# cross-lane gaps in the lane report)
# --------------------------------------------------------------------------
def test_c163_python_durability_default_all_durable(creds_file):
    from kvs3 import config as config_mod
    schema = json.loads((ROOT / "schema" / "config.json").read_text(encoding="utf-8"))
    entry = next(k for k in schema["keys"]
                 if k["path"] == "write_policy.durability_by_class")
    expected = {"auto": "durable", "session": "durable", "shared": "durable"}
    assert entry["default"] == expected
    assert config_mod._DEFAULT_DURABILITY_BY_CLASS == expected
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.write_policy.durability_by_class == expected
    emitted = json.loads(cfg.to_json())["write_policy"]["durability_by_class"]
    assert emitted == expected


# --------------------------------------------------------------------------
# C183 real native obslog symbol + HintKeys polling thread
# --------------------------------------------------------------------------
def test_c183_native_log_event_symbol_and_hintkeys_polling_thread(tmp_path):
    from kvs3 import _native, obslog
    fn = getattr(_native, "log_event", None)
    assert callable(fn)
    assert fn("unit_c183", "info", msg="hello", req16="0123456789abcdef",
              kv={"k": "v"}) is None
    assert obslog._native_log_event(
        "unit_c183", "info", "hello", "0123456789abcdef", {"k": "v"}) is True

    p = tmp_path / "hints.key"
    p.write_text("k1\nk2\n", encoding="utf-8")
    os.chmod(p, 0o600)
    m = Metrics()
    hk = hints.HintKeys(str(p), metrics=m)
    try:
        assert hk._thread is not None and hk._thread.is_alive()
        # A bad UTF-8 rotation keeps the last good keys and the poll thread alive.
        p.write_bytes(b"\xff\xfe\x00bad")
        hk._poll_once()
        assert hk.current() == (b"k1", b"k2")
        assert hk._thread.is_alive()
        # The background thread picks up a valid rotation without a restart.
        p.write_text("new-key-longer\n", encoding="utf-8")
        os.chmod(p, 0o600)
        assert _wait_for(lambda: hk.current() == (b"new-key-longer",), timeout=3.0)
        assert hk._thread.is_alive()
    finally:
        hk.stop()



# --------------------------------------------------------------------------
# C055 features.log_level configures Python obslog/logging filtering
# --------------------------------------------------------------------------
def _save_loggers():
    names = ("kvs3", "kvs3.tier", "kvs3.weights", "kvs3.compat")
    return [(logging.getLogger(n), lg.level, lg.propagate, list(lg.handlers))
            for n, lg in ((n, logging.getLogger(n)) for n in names)]


def _restore_loggers(saved):
    for lg, level, propagate, handlers in saved:
        lg.setLevel(level)
        lg.propagate = propagate
        lg.handlers[:] = handlers


def test_c055_log_level_configures_python_logging_and_filters(creds_file, monkeypatch):
    from kvs3 import obslog
    cfg = TierConfig.parse(tier_cfg_dict(creds_file, features={"log_level": "error"}))
    assert cfg.features.log_level == "error"
    saved = _save_loggers()
    try:
        monkeypatch.setattr(obslog, "_native_log_event", lambda *a, **k: True)
        assert obslog.install_logging(force=True, log_level=cfg.features.log_level) is True
        lg = logging.getLogger("kvs3.tier")
        assert lg.level == logging.ERROR
        assert logging.getLogger("kvs3").level == logging.ERROR
        captured = []

        class Capture(logging.Handler):
            def emit(self, record):
                captured.append(record)

        cap = Capture()
        lg.addHandler(cap)
        obslog.log_event(lg, "tier_layout", logging.DEBUG, msg="event=debug")
        obslog.log_event(lg, "tier_layout", logging.INFO, msg="event=info")
        obslog.log_event(lg, "tier_layout", logging.ERROR, msg="event=error")
        assert [r.getMessage() for r in captured] == ["event=error"]
        for name, expected in (("debug", logging.DEBUG), ("info", logging.INFO),
                               ("warn", logging.WARNING), ("error", logging.ERROR)):
            assert obslog.configure_logging(name) == expected
            assert lg.level == expected
    finally:
        _restore_loggers(saved)


def test_c055_tier_config_applies_log_level(monkeypatch, creds_file):
    saved = _save_loggers()
    try:
        tier, _eng, _ = build_tier(
            monkeypatch, creds_file, cfg_overrides={"features": {"log_level": "debug"}})
        try:
            assert logging.getLogger("kvs3.tier").level == logging.DEBUG
        finally:
            tier.shutdown()
    finally:
        _restore_loggers(saved)



def test_c164_write_and_check_rust_docs_roundtrip(tmp_path):
    py_out = tmp_path / "py.py"
    rust_out = tmp_path / "config_gen.rs"
    docs = tmp_path / "config-reference.md"
    docs.write_text(
        "header\n<!-- BEGIN CONFIG SCHEMA -->\nold\n<!-- END CONFIG SCHEMA -->\nfooter\n",
        encoding="utf-8")
    assert gen_config.main([
        "--py-out", str(py_out), "--rust-out", str(rust_out),
        "--docs-out", str(docs),
    ]) == 0
    assert py_out.is_file() and rust_out.is_file()
    assert "pub const KEYS" in rust_out.read_text(encoding="utf-8")
    assert docs.read_text(encoding="utf-8").startswith("header\n")
    assert docs.read_text(encoding="utf-8").endswith("footer\n")
    assert gen_config.main([
        "--check", "--py-out", str(py_out), "--rust-out", str(rust_out),
        "--docs-out", str(docs),
    ]) == 0
    rust_out.write_text(rust_out.read_text(encoding="utf-8") + "// stale\n",
                        encoding="utf-8")
    assert gen_config.main([
        "--check", "--py-out", str(py_out), "--rust-out", str(rust_out),
        "--docs-out", str(docs),
    ]) == 1
