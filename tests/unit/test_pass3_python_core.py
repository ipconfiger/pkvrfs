"""Pass 3 python-core regression tests (C063/C152/C156-C161/C172/C173/C182/C184/C186/C187)."""
from __future__ import annotations

import argparse
import asyncio
import copy
import hashlib
import importlib.util
import json
import os
import sys
import types
from pathlib import Path
from types import SimpleNamespace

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
from kvs3 import _schema_gen, compat, features, hints, identity, obslog
from kvs3.config import ConfigError, TierConfig
from kvs3.gateway import plugin as gw_plugin
from kvs3.metrics import Metrics, _DEFS_BY_NAME, _fill_real_stats
from kvs3.policies import WritePolicy
from kvs3.request_state import PrefixChain, ReqState
from vllm.v1.kv_offload.base import LookupResult

ROOT = Path(__file__).resolve().parents[2]


class _Clock:
    def __init__(self, t: float = 0.0):
        self.t = t

    def __call__(self):
        return self.t

    def advance(self, dt: float):
        self.t += dt


def _load_gateway_server():
    path = ROOT / "examples" / "gateway" / "server.py"
    spec = importlib.util.spec_from_file_location("kvs3_example_gateway_p3", path)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


# --------------------------------------------------------------------------
# C063 identity secret metrics / AV-12 generation gauge
# --------------------------------------------------------------------------
def test_c063_secret_metrics_registered_and_generation_gauge(tmp_path):
    names = set()
    for f in sorted((ROOT / "python" / "kvs3").rglob("*.py")):
        text = f.read_text(encoding="utf-8")
        for token in ('inc', 'set_gauge', 'observe', 'counter'):
            for tail in text.split(f'.{token}("')[1:]:
                name = tail.split('"', 1)[0]
                if name:
                    names.add(name)
    assert names and names <= set(_DEFS_BY_NAME), names - set(_DEFS_BY_NAME)

    p = tmp_path / "secret.key"
    p.write_text("one\n", encoding="utf-8")
    os.chmod(p, 0o600)
    m = Metrics()
    sf = identity.SecretFile(str(p), metrics=m)
    try:
        gen_key = ("secret_generation", (("file", str(p)),))
        assert gen_key in m.gauges
        g1 = m.gauges[gen_key]
        assert g1 == float(int(hashlib.sha256(b"one").hexdigest()[:8], 16))
        p.write_bytes(b"\xff\xfe")
        assert sf.reload(force=True) is False
        assert m.counters[("secret_reload_failed_total",
                           (("file", str(p)),))] >= 1.0
        assert m.gauges[gen_key] == g1
        p.write_text("two\nthree\n", encoding="utf-8")
        os.chmod(p, 0o600)
        assert sf.reload(force=True) is True
        assert m.gauges[gen_key] == float(
            int(hashlib.sha256(b"two\nthree").hexdigest()[:8], 16))
        out = SimpleNamespace(calls=[])
        out.increase_counter = lambda n, v, lv=(): out.calls.append(("c", n, v, tuple(lv)))
        out.set_gauge = lambda n, v, lv=(): out.calls.append(("g", n, v, tuple(lv)))
        out.observe_histogram = lambda n, v, lv=(): None
        _fill_real_stats(out, m, None)
        assert any(c[1].endswith("secret_generation") for c in out.calls)
    finally:
        sf.stop()

    tok = tmp_path / "token.file"
    tok.write_text("inst-a tokA\n", encoding="utf-8")
    os.chmod(tok, 0o600)
    mt = Metrics()
    tf = identity.TokenFile(str(tok), instance_id="inst-a", metrics=mt)
    try:
        assert ("secret_generation", (("file", str(tok)),)) in mt.gauges
        tok.write_bytes(b"\xff\xfe")
        assert tf.reload(force=True) is False
        assert mt.counters[("secret_reload_failed_total",
                            (("file", str(tok)),))] >= 1.0
    finally:
        tf.stop()


# --------------------------------------------------------------------------
# C152 VMain job.positions routing
# --------------------------------------------------------------------------
class _NoGetterCtx:
    def __init__(self, req_id: str, cls: str = "shared", npt: int = 256):
        self.req_id = req_id
        self.kv_transfer_params = {"kvs3": {"class": cls}}
        self.num_prompt_tokens = npt
        self.max_load_tokens = None
        self.max_offload_tokens = None


def test_c152_job_positions_used_without_ctx_getter(monkeypatch, creds_file):
    spec = make_spec(tokens_per_chunk=64)
    tier, eng, _ = build_tier(
        monkeypatch, creds_file, spec=spec, engine_cls=FakeTypedEngine)
    tier._api = compat.VMain
    tier._pushes_keys = True
    k1, k2 = make_key(1), make_key(2)
    ctx = _NoGetterCtx("main-nogetter")
    tier.on_new_request(ctx)
    st = tier._req[ctx.req_id]
    pos = {k1: 64, k2: 128}
    load_job = make_job(1, [k1, k2], chunk_ids=[0, 1], ctx=ctx)
    load_job.positions = dict(pos)
    tier.submit_load(load_job)
    g = eng.gets[-1]
    assert g.pos == [64, 128]
    assert g.parents == [b"", k1]
    # A failed first key sets cut to its job position.
    eng.polled.append(_completion_partial(1, [False, True]))
    tier.get_finished_jobs()
    assert st.cut_pos == 64

    # Store fallback planning also uses job.positions.
    store_ctx = _NoGetterCtx("main-store")
    tier.on_new_request(store_ctx)
    store_job = make_job(2, [k1, k2], chunk_ids=[2, 3], ctx=store_ctx)
    store_job.positions = dict(pos)
    tier.submit_store(store_job)
    put = eng.puts_typed[-1]
    assert put.keys == [k1, k2]
    assert put.pos == [64, 128]
    assert put.parents == [b"", k1]


def _completion_partial(job_id, ok):
    from vllm.v1.kv_offload.tiering.base import Completion
    return Completion(job_id, ok, bytes=64, seconds=0.01, finished_at=1.0)


# --------------------------------------------------------------------------
# C156 WritePolicy.plan duplicate keys/slots
# --------------------------------------------------------------------------
def test_c156_plan_dedupes_duplicate_job_keys(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 0
    eng = FakeEngine()
    k1, k2, extra = make_key(1), make_key(2), make_key(9)
    eng.present = {k1}
    ctx = make_req_ctx("dup", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}})
    wp = WritePolicy(cfg, eng)
    job = make_job(7, [k2, extra, k2], chunk_ids=[10, 11, 12], ctx=ctx)
    plan = wp.plan(job, ReqState("dup", cls="shared", store_enabled=True))
    assert plan.keys == [extra, k2]
    assert plan.chunk_ids == [11, 10]
    assert plan.pos == [0, 8]
    assert len(plan.parents) == 2


# --------------------------------------------------------------------------
# C157 lookup hit counted per admission interval despite admission dedup
# --------------------------------------------------------------------------
def test_c157_lookup_hit_accumulates_across_deduped_admissions(monkeypatch, creds_file):
    tier, eng, _ = build_tier(
        monkeypatch, creds_file,
        cfg_overrides={
            "features": {"read_exec": "v2", "read_stop": True, "admission_bw": "v2"},
            "read_policy": {"mode": "throughput", "ttft_budget_s": 100.0,
                            "min_load_tokens": 4},
        })
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx(
        "c157", positions={k1: 4, k2: 8, k3: 12},
        kv_transfer_params={"max_load_tokens": 8}, num_prompt_tokens=64)
    tier.on_new_request(ctx)
    st = tier._req["c157"]
    assert st.max_load_rows == 2
    eng.present = {k1, k2, k3}
    eng.contiguous_map = {k1: True, k2: True, k3: True}
    eng.b_share = 1e12
    eng.inflight_read = 0
    eng.probe_runs = 3
    eng.probe_flags = 1
    assert tier.lookup(k1, ctx) == LookupResult.HIT
    # Ensure a second admission interval with the same reason 'hit' counts rows.
    tier.on_schedule_end()
    assert tier.lookup(k3, ctx) == LookupResult.HIT
    hit = sum(v for (name, labels), v in tier._metrics.counters.items()
              if name == "lookup_decisions_total" and dict(labels).get("decision") == "hit")
    admitted = sum(v for (name, labels), v in tier._metrics.counters.items()
                   if name == "read_admission_total" and dict(labels).get("decision") == "admit")
    assert admitted == 1.0
    assert hit == 3.0  # 2 rows in first admission + 1 row in second


# --------------------------------------------------------------------------
# C158 PrefixChain.single_group restored after multi->single
# --------------------------------------------------------------------------
def test_c158_single_group_restored_after_multi_group(creds_file):
    chain = PrefixChain(4)
    g0 = make_key(1, 0)
    g1 = make_key(1, 1)
    assert chain.sync({g0: 4, g1: 4}) is False
    assert chain.single_group is False
    assert chain.sync({g0: 4}) is True
    assert chain.single_group is True
    assert chain.index.get(g0) == 0
    st = ReqState("c158")
    st.chain = chain
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    ctx = make_req_ctx("c158", positions={g0: 4})
    assert st.index_of(ctx, g0, cfg) == 0


# --------------------------------------------------------------------------
# C161 _schema_gen.validate parity with TierConfig.parse
# --------------------------------------------------------------------------
@pytest.mark.parametrize("mutation", [
    lambda c: c.update({"io": None}),
    lambda c: c.update({"write_policy": None}),
    lambda c: c.update({"breaker": None}),
    lambda c: c["read_policy"].update({"prefill_cost": {}}),
    lambda c: c["read_policy"].update({"prefill_cost": {"a_s_per_tok": 0}}),
    lambda c: c["backpressure"].update({"high_water_s": 0}),
    lambda c: c["breaker"].update({"p99_s": 0}),
    lambda c: c["read_policy"].update({"ttft_budget_s": 0}),
    lambda c: c["read_policy"].update({"deadline_beta": 0}),
])
def test_c161_schema_validate_matches_parse_strictness(creds_file, mutation):
    cfg = copy.deepcopy(tier_cfg_dict(creds_file))
    mutation(cfg)
    with pytest.raises(ConfigError):
        _schema_gen.validate(copy.deepcopy(cfg))
    with pytest.raises(ConfigError):
        TierConfig.parse(copy.deepcopy(cfg))
    valid = copy.deepcopy(tier_cfg_dict(creds_file))
    _schema_gen.validate(valid)
    TierConfig.parse(valid)


# --------------------------------------------------------------------------
# C172 regex trailing newline rejection
# --------------------------------------------------------------------------
@pytest.mark.parametrize("path,value", [
    ("bucket", "kv-tier1\n"),
    ("catalog_meta_bucket", "kvcat-meta\n"),
    ("namespace.model_fp", "a1b2c3d4e5f60718\n"),
    ("catalog_url", "http://127.0.0.1:7070\n"),
    ("write_policy.temp_bucket", "kv-temp\n"),
    ("endpoints", ["http://127.0.0.1:9100\n"]),
    ("features.catalog_urls", ["http://127.0.0.1:7070\n"]),
])
def test_c172_trailing_newline_rejected(creds_file, path, value):
    def set_path(cfg):
        parts = path.split(".")
        node = cfg
        if parts[0] == "features":
            node = cfg.setdefault("features", {})
            parts = parts[1:]
        else:
            for part in parts[:-1]:
                node = node[part]
        node[parts[-1]] = value
    cfg = tier_cfg_dict(creds_file)
    set_path(cfg)
    if not path.startswith("features."):
        with pytest.raises(ConfigError):
            _schema_gen.validate(copy.deepcopy(cfg))
    with pytest.raises(ConfigError):
        TierConfig.parse(copy.deepcopy(cfg), require_credentials_file=False,
                         check_credentials_file=False)


# --------------------------------------------------------------------------
# C159 prefetch feature removal (Python side; engine cross-lane)
# --------------------------------------------------------------------------
def test_c159_prefetch_feature_removed_from_python_registry(creds_file):
    assert "prefetch_unsafe" not in features.REGISTRY
    assert "prefetch_unsafe" not in features.markdown()
    cfg = tier_cfg_dict(creds_file)
    cfg.setdefault("features", {})["prefetch_unsafe"] = True
    parsed = TierConfig.parse(cfg)
    assert "prefetch_unsafe" not in json.loads(parsed.to_json())["features"]


# --------------------------------------------------------------------------
# C173 gateway replay/rid binding of signed client hints
# --------------------------------------------------------------------------
def test_c173_gateway_rejects_replayed_or_captured_signed_hint():
    key = b"gw-key"
    rid = "00112233445566778899aabbccddeeff"
    now = 1_700_000_000
    signed = hints.sign_hint({
        "v": 2, "class": "never", "tenant": "t1", "persist": False,
        "max_offload_tokens": None, "ts": now, "nonce": "nonce-8x",
        "digest": "d", "rid": rid,
    }, key)
    replay = hints.ReplayTable()
    out1 = gw_plugin.rewrite(
        {"prompt": "a", "kv_transfer_params": {"kvs3": signed}},
        "t1", tenant_keys={"t1": b"salt"}, hmac_key=key, now=now,
        rid=rid, replay=replay)
    assert out1["kv_transfer_params"]["kvs3"]["class"] == "never"
    out2 = gw_plugin.rewrite(
        {"prompt": "b", "kv_transfer_params": {"kvs3": signed}},
        "t1", tenant_keys={"t1": b"salt"}, hmac_key=key, now=now,
        rid=rid, replay=replay)
    assert out2["kv_transfer_params"]["kvs3"]["class"] == "auto"
    out3 = gw_plugin.rewrite(
        {"prompt": "c", "kv_transfer_params": {"kvs3": signed}},
        "t1", tenant_keys={"t1": b"salt"}, hmac_key=key, now=now,
        rid="ffffffffffffffffffffffffffffffff")
    assert out3["kv_transfer_params"]["kvs3"]["class"] == "auto"


# --------------------------------------------------------------------------
# C182 gateway GET forwards sanitized upstream Authorization
# --------------------------------------------------------------------------
def test_c182_gateway_get_models_forwards_upstream_key(monkeypatch, tmp_path):
    mod = _load_gateway_server()
    tenants = tmp_path / "tenants.toml"
    tenants.write_text(
        '[[tenants]]\nname="acme"\napi_key="clientkey"\n'
        'salt_key="salt"\nhmac_key="hmac"\n', encoding="utf-8")
    calls = []

    class Resp:
        status = 200
        headers = {"Content-Type": "application/json"}

        async def __aenter__(self):
            return self

        async def __aexit__(self, *a):
            return False

        async def read(self):
            return b'{"data":[]}'

    class Session:
        def __init__(self):
            self.closed = False

        def get(self, url, headers=None):
            calls.append(("GET", url, dict(headers or {})))
            return Resp()

        async def close(self):
            self.closed = True

    class Router:
        def __init__(self):
            self.handler = None

        def add_route(self, _method, _path, handler):
            self.handler = handler

    class App:
        def __init__(self):
            self.router = Router()
            self.on_cleanup = []

    class FakeWeb:
        Application = App

        @staticmethod
        def Response(body=b"", status=200, content_type="application/json"):
            return SimpleNamespace(body=body, status=status, content_type=content_type)

        @staticmethod
        def json_response(data, status=200):
            return SimpleNamespace(data=data, status=status)

    fake_aiohttp = types.ModuleType("aiohttp")
    fake_aiohttp.ClientSession = Session
    fake_aiohttp.web = FakeWeb
    monkeypatch.setitem(sys.modules, "aiohttp", fake_aiohttp)

    app = mod.create_app(str(tenants), ["http://upstream:8000"], upstream_key="upkey")
    req = SimpleNamespace(
        method="GET", path="/v1/models",
        headers={"Authorization": "Bearer clientkey", "Host": "gateway:8000",
                 "Content-Type": "application/json",
                 "X-Session-Id": "s1"})
    resp = asyncio.run(app.router.handler(req))
    assert resp.status == 200
    assert calls and calls[0][0] == "GET"
    assert calls[0][1] == "http://upstream:8000/v1/models"
    hdr = calls[0][2]
    assert hdr.get("Authorization") == "Bearer upkey"
    assert "Host" not in hdr and "host" not in {k.lower() for k in hdr}


# --------------------------------------------------------------------------
# C184 weights_verdict filter_kv includes content and dir
# --------------------------------------------------------------------------
def test_c184_weights_verdict_filter_keeps_content_and_dir():
    kv = obslog.filter_kv("weights_verdict", {
        "verdict": "mismatch", "expected": "a" * 16, "actual": "b" * 16,
        "content": "c" * 8, "dir": "/models/llama", "latency_ms": 1.25,
    })
    assert kv["content"] == "c" * 8
    assert kv["dir"] == "/models/llama"
    assert kv["verdict"] == "mismatch"


# --------------------------------------------------------------------------
# C186 parse_registration_error mirrors kvcat JSON 409 fields
# --------------------------------------------------------------------------
def test_c186_parse_registration_error_json_fields():
    parse = identity.parse_registration_error
    body = json.dumps({"status": "mismatch", "fields": ["ns_id"]})
    assert parse(409, body) == "ns_id"
    assert parse(409, json.dumps({"status": "mismatch", "fields": ["ns_limit"]})) == "descriptor"
    assert parse(409, json.dumps({"status": "mismatch", "fields": ["bucket", "row_bytes"]})) == "bucket"
    assert parse(409, json.dumps({"status": "mismatch", "fields": ["row_bytes"]})) == "descriptor"
    assert parse(409, json.dumps({"status": "mismatch", "fields": ["instance"]})) == "duplicate_instance"
    assert parse(409, json.dumps({"status": "mismatch", "fields": []})) == "descriptor"
    assert parse(409, '{"error":"duplicate_instance"}') == "duplicate_instance"


# --------------------------------------------------------------------------
# C187 weights_version _read_acks ignores internal _begin.json
# --------------------------------------------------------------------------
def test_c187_read_acks_ignores_begin_and_internal_files(tmp_path, capsys):
    from kvs3.tools import weights_version as wv
    vf = tmp_path / "version.json"
    vf.write_text('{"state":"ready","version":"v1"}', encoding="utf-8")
    adir = tmp_path / "version.json.ack"
    adir.mkdir()
    (adir / "_begin.json").write_text(json.dumps({
        "nonce": "n", "instances": {"inst-a": "boot"}}), encoding="utf-8")
    (adir / ".hidden").write_text("{}", encoding="utf-8")
    (adir / "inst-a").write_text(json.dumps({
        "nonce": "n", "boot": "boot", "state": 5}), encoding="utf-8")
    acks = wv._read_acks(str(vf))
    assert [a["inst16"] for a in acks] == ["inst-a"]
    rc = wv.show(argparse.Namespace(file=str(vf)))
    assert rc == 0
    shown = json.loads(capsys.readouterr().out)
    assert [a["inst16"] for a in shown["acks"]] == ["inst-a"]



def test_c156_submit_store_dedupes_duplicate_job_keys_via_plan(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakeTypedEngine)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("dup-store", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}},
                       num_prompt_tokens=64)
    tier.on_new_request(ctx)
    job = make_job(9, [k1, k2, k1], chunk_ids=[0, 1, 2], ctx=ctx)
    tier.submit_store(job)
    put = eng.puts_typed[-1]
    assert put.keys == [k1, k2]
    assert put.pos == [4, 8]
    assert put.parents == [b"", k1]
    assert len(set(put.keys)) == len(put.keys)



def test_c160_dp16_multi_group_uses_generic_plan(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 0
    eng = FakeEngine()
    k0g0, k1g0, k0g1 = make_key(1, 0), make_key(2, 0), make_key(1, 1)
    ctx = make_req_ctx("mg", positions={k0g0: 4, k1g0: 8, k0g1: 12},
                       kv_transfer_params={"kvs3": {"class": "shared"}})
    st = ReqState.parse(ctx, cfg)
    st.cls = "shared"
    st.store_enabled = True
    st.sync_chain(ctx, cfg)
    assert st.chain.single_group is False
    plan = WritePolicy(cfg, eng).plan(
        make_job(31, [k0g0, k1g0, k0g1], chunk_ids=[0, 1, 2], ctx=ctx), st)
    assert plan.keys == [k0g0, k1g0, k0g1]
    assert plan.parents == [b"", k0g0, b""]
