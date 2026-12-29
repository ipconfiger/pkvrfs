import json
import os
from types import SimpleNamespace

import pytest

from kvs3.gateway import plugin
from kvs3.gateway.classify import PrefixRegistry, _body_text, _classify_full, _session_header, classify


def tokenize_text(text):
    return list(text.encode("utf-8"))
from kvs3.metrics import MetricDef, Metrics, build_metric_definitions, render_prometheus
from kvs3.tools import fingerprint, lint, smoke_keyname, warmup
from conftest import tier_cfg_dict


def test_tokenize_and_body_text():
    assert tokenize_text("ab") == [97, 98]
    assert _body_text({"prompt": "hello"}) == "hello"
    assert _body_text({"messages": [{"content": "a"}, {"role": "x"}, {"content": 5}, {"content": "b"}]}) == "ab"
    assert _body_text({"messages": "bad"}) == ""
    assert _body_text({"messages": [{"content": 5}]}) == ""
    assert _body_text("not dict") == ""
    assert _body_text({}) == ""
    assert _session_header({"X-Session-Id": "s1"}) == "s1"
    assert _session_header({"other": "x"}) is None
    assert _session_header(None) is None


def test_prefix_registry_and_classify():
    reg = PrefixRegistry()
    doc = reg.register(tokenize_text("sys prompt"), doc_id="doc1")
    assert doc == "doc1"
    auto_doc = reg.register(tokenize_text("rag text"))
    assert auto_doc != "doc1"
    assert reg.match(tokenize_text("sys prompt more")) == ("doc1", 10)
    assert reg.match(tokenize_text("sys")) is None
    assert reg.match(tokenize_text("nothing")) is None
    # Longest match wins.
    reg.register(tokenize_text("sys prompt extra"), doc_id="long")
    assert reg.match(tokenize_text("sys prompt extra!")) == ("long", 16)
    # first_seen.
    assert reg.first_seen("doc1") is True
    assert reg.first_seen("doc1") is False
    # classify shared when >= min_load_tokens; tokenizer is required with a registry.
    assert classify({"prompt": "sys prompt"}, registry=reg, tokenizer=tokenize_text, min_load_tokens=5) == ("shared", 10)
    with pytest.raises(ValueError):
        classify({"prompt": "sys prompt"}, registry=reg)
    # below min falls back to session or auto.
    assert classify({"prompt": "sys prompt"}, registry=reg, tokenizer=tokenize_text, min_load_tokens=100) == ("auto", 0)
    assert classify({"prompt": "sys prompt"}, registry=reg, tokenizer=tokenize_text, min_load_tokens=100, headers={"x-session-id": "s"}) == ("session", 0)
    assert classify({"prompt": "other"}, headers={"X-Session-ID": "s"}) == ("session", 0)
    assert classify({"prompt": "other"}) == ("auto", 0)
    assert classify({"prompt": "x"}, registry=None) == ("auto", 0)
    cls, slen, persist = _classify_full({"prompt": "sys prompt"}, reg, tokenize_text, 5, None)
    assert (cls, slen, persist) == ("shared", 10, False)
    reg2 = PrefixRegistry()
    reg2.register(tokenize_text("sys prompt"), doc_id="d2")
    cls, slen, persist = _classify_full({"prompt": "sys prompt"}, reg2, tokenize_text, 5, None)
    assert (cls, slen, persist) == ("shared", 10, True)


def test_plugin_rewrite_salt_and_session():
    reg = PrefixRegistry()
    reg.register(tokenize_text("shared doc"), doc_id="doc-1")
    keys = {"tenant-a": b"secret-a", "tenant-b": b"secret-b"}
    body = {
        "cache_salt": "client-salt",
        "kv_transfer_params": {"kvs3": {"class": "never"}},
        "prompt": "shared doc plus user",
    }
    out = plugin.rewrite(body, "tenant-a", registry=reg, tokenizer=tokenize_text,
                         min_load_tokens=3, tenant_keys=keys)
    assert "cache_salt" in out and out["cache_salt"] != "client-salt"
    assert len(out["cache_salt"]) == 64
    assert out["kv_transfer_params"]["kvs3"] == {"class": "shared", "tenant": "tenant-a", "persist": True}
    assert out["kv_transfer_params"]["max_offload_tokens"] == 10
    # Same tenant deterministic salt; second doc occurrence persist false.
    out2 = plugin.rewrite({"prompt": "shared doc again"}, "tenant-a", registry=reg,
                          tokenizer=tokenize_text, min_load_tokens=3, tenant_keys=keys)
    assert out2["cache_salt"] == out["cache_salt"]
    assert out2["kv_transfer_params"]["kvs3"]["persist"] is False
    # Different tenant salt differs.
    out3 = plugin.rewrite({"prompt": "hello"}, "tenant-b", tenant_keys=keys)
    assert out3["cache_salt"] != out["cache_salt"]
    assert out3["kv_transfer_params"]["kvs3"]["class"] == "auto"
    assert "max_offload_tokens" not in out3["kv_transfer_params"]
    # Session classification via header.
    out4 = plugin.rewrite({"prompt": "hello"}, "tenant-a", headers={"X-Session-ID": "sess"}, tenant_keys=keys)
    assert out4["kv_transfer_params"]["kvs3"]["class"] == "session"
    # Module-level TENANT_KEY used when tenant_keys is None.
    plugin.TENANT_KEY["tenant-x"] = b"xk"
    try:
        out5 = plugin.rewrite({"prompt": "p"}, "tenant-x")
        assert len(out5["cache_salt"]) == 64
    finally:
        plugin.TENANT_KEY.pop("tenant-x", None)
    with pytest.raises(ValueError):
        plugin.rewrite({"prompt": "p"}, "unknown-tenant", tenant_keys=keys)
    with pytest.raises(ValueError):
        plugin.rewrite({"prompt": "p"}, "tenant-a", tenant_keys={})


def test_choose_instance():
    insts = ["a", "b", "c"]
    for i in range(10):
        assert plugin.choose_instance(f"s{i}", insts) in insts
    assert plugin.choose_instance("same", insts) == plugin.choose_instance("same", insts)
    with pytest.raises(ValueError):
        plugin.choose_instance("x", [])


def test_fingerprint(tmp_path, capsys):
    import struct
    model = tmp_path / "model"
    model.mkdir()
    (model / "config.json").write_text(json.dumps({"rope_theta": 500000, "rope_scaling": {"type": "yarn"}, "kv_cache_dtype": "fp8"}))
    (model / "model.safetensors.index.json").write_text(json.dumps({"weight_map": {"w1": "shard1.safetensors", "w2": "shard1.safetensors"}}))
    header = b'{"t":{"dtype":"U8","shape":[1],"data_offsets":[0,1]}}'
    (model / "shard1.safetensors").write_bytes(struct.pack("<Q", len(header)) + header + b"\x01")
    fp1 = fingerprint.compute_fingerprint(str(model), "rev1", "bf16", '{"a":1}', "FLASH_ATTN")
    fp2 = fingerprint.compute_fingerprint(str(model), "rev1", "bf16", {"a": 1}, "FLASH_ATTN")
    assert fp1 == fp2 and len(fp1) == 16
    # revision is accepted but ignored; content and extras determine the fingerprint.
    assert fingerprint.compute_fingerprint(str(model), "rev2", "bf16", {"a": 1}, "FLASH_ATTN") == fp1
    assert fingerprint.compute_fingerprint(str(model), "rev1", "fp8", {"a": 1}, "FLASH_ATTN") != fp1
    assert fingerprint.compute_fingerprint(str(model), "rev1", "bf16", {"a": 2}, "FLASH_ATTN") != fp1
    assert fingerprint.compute_fingerprint(str(model), "rev1", "bf16", {"a": 1}, "XFORMERS") != fp1
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.compute_fingerprint(str(model), "rev1", "bf16", "not-json", "FLASH_ATTN")
    fp_full = fingerprint.compute_fingerprint(str(model), "rev1", "bf16", {"a": 1}, "FLASH_ATTN", full_hash=True)
    assert fp_full == fp1
    # Missing shard referenced by index is an error.
    (model / "shard1.safetensors").unlink()
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.compute_fingerprint(str(model), "rev1", "bf16", {"a": 1}, "FLASH_ATTN")
    # No index fallback lists safetensors.
    model2 = tmp_path / "model2"
    model2.mkdir()
    header2 = b'{"t":{"dtype":"U8","shape":[1],"data_offsets":[0,1]}}'
    (model2 / "a.safetensors").write_bytes(struct.pack("<Q", len(header2)) + header2 + b"\x02")
    assert len(fingerprint.compute_fingerprint(str(model2), extras={"quant": "q"})) == 16
    # config.json full text participates; invalid JSON is still hashed.
    (model2 / "config.json").write_text("not json")
    fp_badcfg = fingerprint.compute_fingerprint(str(model2), extras={"quant": "q"})
    assert len(fp_badcfg) == 16
    # Missing model dir raises.
    with pytest.raises(fingerprint.FingerprintError):
        fingerprint.compute_fingerprint(str(tmp_path / "nope"), extras={"quant": "q"})
    # CLI main.
    assert fingerprint.main(["--model", str(model2), "--revision", "r", "--quant", "q"]) == 0
    out = capsys.readouterr().out.strip()
    assert len(out) == 16

def full_kv_config(creds_file):
    return {
        "kv_connector": "OffloadingConnector",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "secondary_tiers": [tier_cfg_dict(creds_file)],
        },
    }


def test_lint_rules(creds_file, tmp_path, capsys):
    cfg = full_kv_config(creds_file)
    assert lint.lint_config(cfg) == []
    # failure policy
    c = full_kv_config(creds_file)
    c["kv_load_failure_policy"] = "fail"
    assert any("kv_load_failure_policy" in e for e in lint.lint_config(c))
    # credentials anywhere in JSON
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"]["access_key_id"] = "x"
    assert any("credentials" in e for e in lint.lint_config(c))
    c = full_kv_config(creds_file)
    c["a"] = [{"secret_access_key": "x"}]
    assert any("a[0].secret_access_key" in e for e in lint.lint_config(c))
    # non dict config and extra config
    assert lint.lint_config([]) == ["config: expected object"]
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"] = []
    assert any("expected object" in e for e in lint.lint_config(c))
    # missing secondary_tiers
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"].pop("secondary_tiers")
    assert any("secondary_tiers" in e for e in lint.lint_config(c))
    c["kv_connector_extra_config"]["secondary_tiers"] = []
    assert any("secondary_tiers" in e for e in lint.lint_config(c))
    # tier not object, non-kvs3 skipped -> no kvs3 found.
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"]["secondary_tiers"] = ["bad"]
    errors = lint.lint_config(c)
    assert any("expected object" in e for e in errors) and any("no RustFSKVTier" in e for e in errors)
    c["kv_connector_extra_config"]["secondary_tiers"] = [{"type": "obj"}]
    assert any("no RustFSKVTier" in e for e in lint.lint_config(c))
    # Bad tier config.
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"]["secondary_tiers"][0]["bogus"] = 1
    errors = lint.lint_config(c)
    assert any("secondary_tiers[0]" in e for e in errors)
    # Unsupported weights_epoch branch (tier parse catches too, but direct manually crafted forced).
    c = full_kv_config(creds_file)
    c["kv_connector_extra_config"]["secondary_tiers"][0]["namespace"]["weights_epoch"] = "weird"
    assert any("weights_epoch" in e or "static" in e for e in lint.lint_config(c))

    # check_fleet consistency/mismatch/skip.
    c1 = full_kv_config(creds_file)
    c2 = full_kv_config(creds_file)
    assert lint.check_fleet([c1, c2]) == []
    c3 = full_kv_config(creds_file)
    c3["kv_connector_extra_config"]["secondary_tiers"][0]["bucket"] = "other-bucket"
    c3["kv_connector_extra_config"]["secondary_tiers"][0]["catalog_url"] = "http://127.0.0.1:7071"
    errs = lint.check_fleet([c1, c3])
    assert len(errs) == 1 and "instance[1]" in errs[0]
    assert lint.check_fleet([{"kv_connector_extra_config": {"secondary_tiers": [{"type": "obj"}]}}]) == []
    assert lint.check_fleet([[]]) == []
    # Fleet with no tiers keeps seen None.
    assert lint.check_fleet([{}, {}]) == []

    # CLI main.
    p1 = tmp_path / "cfg1.json"
    p1.write_text(json.dumps(full_kv_config(creds_file)))
    p2 = tmp_path / "cfg2.json"
    p2.write_text(json.dumps(c3))
    assert lint.main(["--config", str(p1)]) == 0
    capsys.readouterr()
    assert lint.main(["--config", str(p1), "--fleet", str(p2)]) == 1
    assert lint.main(["--config", str(tmp_path / "missing.json")]) == 2
    pbad = tmp_path / "bad.json"
    pbad.write_text("not json")
    assert lint.main(["--config", str(pbad)]) == 2
    assert lint.main(["--config", str(p1), "--fleet", str(tmp_path / "missing.json")]) == 1


def test_warmup_tools(monkeypatch, capsys):
    body = warmup.build_warmup_body("hello", "model-x", tenant="t")
    assert body["max_tokens"] == 1
    assert body["priority"] == 100
    assert "max_offload_tokens" not in body
    assert body["kv_transfer_params"]["max_offload_tokens"] == 0
    assert body["kv_transfer_params"]["kvs3"] == {"class": "prefetch", "tenant": "t", "persist": False}
    assert body["messages"][0]["content"] == "hello"
    called = {}
    class Resp:
        status = 200
        def __enter__(self): return self
        def __exit__(self, *a): return False
    def fake_urlopen(req, timeout=None):
        called["url"] = req.full_url
        called["headers"] = req.headers
        called["data"] = req.data
        return Resp()
    monkeypatch.setattr(warmup.urllib.request, "urlopen", fake_urlopen)
    assert warmup.main(["--url", "http://x/v1/chat/completions", "--model", "m", "--prompt", "p",
                        "--tenant", "t", "--api-key", "k"]) == 0
    assert called["url"] == "http://x/v1/chat/completions"
    assert "Bearer k" in called["headers"].get("Authorization", "")
    assert json.loads(called["data"])["max_tokens"] == 1
    monkeypatch.setattr(warmup.urllib.request, "urlopen", lambda *a, **k: (_ for _ in ()).throw(OSError("down")))
    assert warmup.main(["--url", "http://x", "--model", "m", "--prompt", "p"]) == 1
    capsys.readouterr()


def test_smoke_keyname(capsys):
    assert smoke_keyname.bad_key_names(["kv/a", "b"]) == []
    assert smoke_keyname.bad_key_names(["/a", "a//b", "", 5]) == ["/a", "a//b", "", 5]
    assert smoke_keyname.main(["kv/a", "b"]) == 0
    assert capsys.readouterr().out.strip() == "ok"
    assert smoke_keyname.main(["/bad"]) == 1
    assert "invalid key name" in capsys.readouterr().err


def test_metrics_module():
    defs = build_metric_definitions()
    names = {d.name for d in defs}
    for required in ["requests_total", "request_seconds", "bytes_total", "inflight", "lookup_decisions_total",
                     "store_admission_total", "load_deadline_total", "partial_keys_total", "verify_fail_total",
                     "filter_keys", "catalog_lag_seconds", "breaker_state", "load_pred_over_actual",
                     "method_seconds", "read_share_bytes_per_s", "write_share_bytes_per_s", "absent_keys", "gamma"]:
        assert required in names
    assert all(d.full_name.startswith("vllm:kv_offload_rustfs_") for d in defs)
    assert all("tier" not in d.labels for d in defs)
    m = Metrics()
    m.inc("requests_total", {"op": "parse", "result": "ok"})
    m.inc("requests_total", {"op": "parse", "result": "ok"}, 2)
    m.set_gauge("filter_keys", None, 5)
    m.observe("request_seconds", {"op": "get"}, 0.5)
    m.observe("request_seconds", {"op": "get"}, 0.25)
    flat = m.flatten({"breaker_state": 7, "bool_val": True, "str": "x"})
    assert flat["requests_total{op=\"parse\",result=\"ok\"}"] == 3
    assert flat["filter_keys"] == 5
    assert flat["breaker_state"] == 7
    assert flat["request_seconds_count{op=\"get\"}"] == 2
    assert flat["request_seconds_sum{op=\"get\"}"] == 0.75
    assert "bool_val" not in flat and "str" not in flat
    text = render_prometheus(defs, flat)
    for d in defs:
        assert d.full_name in text
    assert "requests_total" in text and "filter_keys" in text
    assert "# TYPE vllm:kv_offload_rustfs_load_deadline_total counter" in text
    assert MetricDef("x", "counter").full_name.endswith("_x")
    # Engine stats override gauge when flattened with same name handled separately.
    text2 = render_prometheus(defs, {})
    assert "vllm:kv_offload_rustfs_gamma 0" in text2


def test_metrics_real_vllm_compat_helpers(monkeypatch):
    import sys
    from types import SimpleNamespace
    import kvs3.metrics as km

    # Fallback metadata (mock env) returns dict keyed by full names with labels metadata.
    defs = km.vllm_metric_definitions({"x": 1})
    assert "vllm:kv_offload_rustfs_requests_total" in defs
    assert defs["vllm:kv_offload_rustfs_requests_total"].labels == ("op", "result")
    # Real metadata class branch.
    class FakeC:
        def __init__(self, documentation, labelnames=()):
            self.documentation = documentation; self.labelnames = labelnames
    FakeG = FakeH = FakeC
    monkeypatch.setattr(km, "_load_metadata_classes", lambda: (FakeC, FakeG, FakeH))
    real_defs = km.vllm_metric_definitions()
    assert real_defs["vllm:kv_offload_rustfs_gamma"].labelnames == ()
    assert real_defs["vllm:kv_offload_rustfs_request_seconds"].labelnames == ("op",)
    monkeypatch.undo()

    # Fake OffloadingConnectorStats capture.
    class FakeStats:
        def __init__(self):
            self.counters = {}; self.gauges = {}; self.hists = []
        def increase_counter(self, name, value, labelvalues=()):
            self.counters[(name, labelvalues)] = value
        def set_gauge(self, name, value, labelvalues=()):
            self.gauges[(name, labelvalues)] = value
        def observe_histogram(self, name, value, labelvalues=()):
            self.hists.append((name, value, labelvalues))
    m = km.Metrics()
    m.inc("requests_total", {"op": "parse", "result": "ok"})
    m.set_gauge("gamma", None, 3)
    m.set_gauge("filter_keys", None, 5)
    m.observe("request_seconds", {"op": "get"}, 0.1)
    st = FakeStats()
    km._fill_real_stats(st, m, {"filter_keys": 9, "bool": True, "verify_fail:xxh3": 2})
    assert st.counters[("vllm:kv_offload_rustfs_requests_total", ("parse", "ok"))] == 1
    assert st.counters[("vllm:kv_offload_rustfs_verify_fail_total", ("xxh3",))] == 2
    assert st.gauges[("vllm:kv_offload_rustfs_gamma", ())] == 3
    assert st.gauges[("vllm:kv_offload_rustfs_filter_keys", ())] == 9
    assert st.hists == [("vllm:kv_offload_rustfs_request_seconds", 0.1, ("get",))]
    with pytest.raises(AssertionError):
        km._fill_real_stats(FakeStats(), m, {"unknown_engine_metric": 1})
    # Label missing from mapping gets empty value.
    d = km.MetricDef("x", "counter", ("a", "b"))
    assert km._label_values(d, (("a", "1"),)) == ("1", "")
    assert km._label_values(km.MetricDef("y", "counter"), ()) == ()

    # _real_stats_class import success / failure branches.
    fake_mod = SimpleNamespace(OffloadingConnectorStats=FakeStats)
    monkeypatch.setattr(km.importlib, "import_module", lambda name: fake_mod)
    assert km._real_stats_class() is FakeStats
    monkeypatch.setattr(km.importlib, "import_module",
                        lambda name: (_ for _ in ()).throw(ImportError("x")))
    assert km._real_stats_class() is None
    # make_connector_stats real path uses monkeypatched real class.
    monkeypatch.setattr(km, "_real_stats_class", lambda: FakeStats)
    real = km.make_connector_stats(m)
    assert isinstance(real, FakeStats)
    # make_connector_stats mock fallback path.
    monkeypatch.setattr(km, "_real_stats_class", lambda: None)
    mock_stats = km.make_connector_stats(m, {"breaker_state": 1})
    assert mock_stats.metrics["breaker_state"] == 1
    # _load_metadata_classes import success and failure branches.
    fake_cls_mod = SimpleNamespace(OffloadingCounterMetadata=1, OffloadingGaugeMetadata=2,
                                   OffloadingHistogramMetadata=3)
    monkeypatch.setattr(km.importlib, "import_module", lambda name: fake_cls_mod)
    assert km._load_metadata_classes() == (1, 2, 3)
    monkeypatch.setattr(km.importlib, "import_module",
                        lambda name: (_ for _ in ()).throw(ImportError("x")))
    with pytest.raises(ImportError):
        km._load_metadata_classes()
