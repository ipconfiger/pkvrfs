"""R5.2/R5.3 Python tier items: EN-26, AV-07/09/12, SE-03, DP-14."""
from __future__ import annotations

import json
import os
import stat
import subprocess
import sys

import pytest

from conftest import FakeEngine, make_cfg, make_job, make_key, make_req_ctx, tier_cfg_dict
from kvs3 import _schema_gen, compat, identity
from kvs3.config import ConfigError, TierConfig
from kvs3.features import REGISTRY
from kvs3.policies import WritePolicy
from kvs3.request_state import ReqState
from kvs3.tools import gen_config


# ---------------------------------------------------------------------------
# EN-26 schema / generator
# ---------------------------------------------------------------------------
def test_en26_schema_generator_and_validate(creds_file, tmp_path):
    schema = gen_config.load_schema(gen_config.DEFAULT_SCHEMA)
    paths = {e["path"] for e in schema["keys"]}
    for required in (
        "io.max_inflight_reads", "read_policy.gamma", "namespace.model_fp",
        "write_policy.prefix_closed", "write_policy.durability_by_class",
        "read_policy.prefill_cost.a_s_per_tok", "rdma.mode",
    ):
        assert required in paths
    assert set(schema["derived"]) == {
        "tokens_per_chunk", "tp_size", "row_bytes", "mla_single_copy"}
    assert schema["containers"] == ["features"]
    # validate fills defaults and rejects unknown / wrong types / unknown enums / NaN.
    raw = tier_cfg_dict(creds_file)
    out = _schema_gen.validate(raw)
    assert out["io"]["threads"] == 10
    bad = dict(raw)
    bad["bogus"] = 1
    with pytest.raises(ConfigError):
        _schema_gen.validate(bad)
    bad = json.loads(json.dumps(raw))
    bad["io"]["threads"] = True
    with pytest.raises(ConfigError):
        _schema_gen.validate(bad)
    bad = json.loads(json.dumps(raw))
    bad["read_policy"]["gamma"] = float("nan")
    with pytest.raises(ConfigError):
        _schema_gen.validate(bad)
    bad = json.loads(json.dumps(raw))
    bad["read_policy"]["mode"] = "bogus"
    with pytest.raises(ConfigError):
        _schema_gen.validate(bad)
    # TierConfig.parse rejects the same cases.
    for mut in (
        lambda d: d.__setitem__("bogus", 1),
        lambda d: d["io"].__setitem__("threads", True),
        lambda d: d["read_policy"].__setitem__("gamma", float("inf")),
    ):
        d = tier_cfg_dict(creds_file)
        mut(d)
        with pytest.raises(ConfigError):
            TierConfig.parse(d)

    # generated artifacts are in sync; a schema change makes --check fail.
    assert gen_config.main(["--check"]) == 0
    changed = json.loads(json.dumps(schema))
    changed["keys"][0]["default"] = "Other"
    s2 = tmp_path / "schema.json"
    s2.write_text(json.dumps(changed))
    assert gen_config.main(["--check", "--schema", str(s2)]) == 1

    # to_json emits exactly engine/both keys + derived + features.
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    data = json.loads(cfg.to_json())
    expected_top = {
        e["path"].split(".")[0] for e in schema["keys"]
        if e.get("consumer") in ("engine", "both")
    }
    expected_top |= set(schema["derived"]) | {"features"}
    assert set(data) == expected_top
    assert "prefetch_window" not in data["read_policy"]
    assert "prefix_closed" not in data["write_policy"]
    assert data["features"]["hot_ready"] is False
    assert data["features"]["write_partial_grant"] is False


# ---------------------------------------------------------------------------
# AV-09 identity / tokens / registration client helpers
# ---------------------------------------------------------------------------
def test_av09_identity_normalization_and_tokens(tmp_path):
    cg = tmp_path / "cgroup"
    cg.write_text("0::/system.slice/vllm@0.service\n")
    env = {"CUDA_VISIBLE_DEVICES": "0,1"}
    p1 = compat._default_prefix(env, str(cg))
    assert p1.startswith("vllm@0-g") and len(p1) == len("vllm@0-g") + 4
    assert compat._default_prefix({}, str(cg)) == "vllm@0"
    assert compat._default_prefix({}, str(tmp_path / "missing")) == "vllm"
    assert compat._default_prefix({"CUDA_VISIBLE_DEVICES": "all"}, str(cg)) == "vllm@0"
    # Different visible GPUs and DP indices produce distinct stable ids.
    from types import SimpleNamespace
    spec_dp0 = SimpleNamespace(config=SimpleNamespace(parallel=SimpleNamespace(
        data_parallel_index=0)))
    spec_dp2 = SimpleNamespace(config=SimpleNamespace(parallel=SimpleNamespace(
        data_parallel_index=2)))
    a0 = compat.spec_instance_id(spec_dp0, env={"CUDA_VISIBLE_DEVICES": "0"})
    a2 = compat.spec_instance_id(spec_dp2, env={"CUDA_VISIBLE_DEVICES": "0"})
    b0 = compat.spec_instance_id(spec_dp0, env={"CUDA_VISIBLE_DEVICES": "1"})
    assert a0 != a2 and a0 != b0
    assert compat.spec_instance_id(spec_dp0, env={"CUDA_VISIBLE_DEVICES": "0"}) == a0
    # Explicit id gets dp suffix when dp > 0; bad chars/length normalized with hash.
    assert compat.spec_instance_id(spec_dp2, "svc") == "svc-2"
    assert compat.spec_instance_id(spec_dp0, "svc") == "svc"
    norm = compat._canon_id("gpu01:0")
    assert len(norm) <= 64 and ":" not in norm and norm.startswith("gpu01-0-")
    long_id = compat._canon_id("a" * 200)
    assert len(long_id) <= 64 and long_id.startswith("a" * 47 + "-")
    assert compat._canon_id("gpu01-0") == "gpu01-0"
    assert len(compat._canon_id("gpu01:0")) != len("gpu01:0")

    assert len(identity.new_boot_id()) == 16
    assert len(identity.boot_id()) == 16
    iid = "svc-host-0"
    assert len(identity.inst16(iid)) == 16
    assert len(identity.boot8()) == 8

    key1 = b"0" * 64
    key2 = b"1" * 64
    tok = identity.derive_instance_token(key1, iid)
    assert tok != identity.derive_instance_token(key1, "other")
    assert tok != identity.derive_instance_token(key2, iid)
    assert identity.verify_instance_token(tok, iid, (key1, key2))
    assert identity.verify_instance_token(
        identity.derive_instance_token(key2, iid), iid, (key1, key2))
    assert not identity.verify_instance_token(tok, "other", (key1,))
    headers = identity.registration_headers(tok, iid)
    assert headers["Authorization"] == f"Bearer {tok}"
    assert headers["X-KVS3-Instance"] == iid
    assert identity.parse_registration_error(409, '{"error":"duplicate_instance"}') == \
        "duplicate_instance"
    assert identity.parse_registration_error(409, "bucket mismatch") == "bucket"
    assert identity.parse_registration_error(401) == "auth"
    assert identity.duplicate_retry_delay(0) == 2.0
    assert identity.duplicate_retry_delay(4) == 2.0
    assert identity.duplicate_retry_delay(5) == 60.0


def test_av12_secret_rotation_and_token_file(tmp_path):
    key_file = tmp_path / "fleet.key"
    old = "a" * 64
    new = "b" * 64
    key_file.write_text(old + "\n")
    os.chmod(key_file, 0o600)
    sf = identity.FleetKeyFile(str(key_file))
    try:
        assert sf.current_keys() == (old.encode(),)
        assert sf.current() == old.encode()
        # Bad content keeps old keys and counts a failure.
        key_file.write_text("short\n")
        assert sf.reload(force=True) is False
        assert sf.current() == old.encode()
        # Rotation to two lines accepts both (current, previous).
        key_file.write_text(new + "\n" + old + "\n")
        assert sf.reload(force=True) is True
        assert sf.current_keys() == (new.encode(), old.encode())
        assert identity.verify_instance_token(
            identity.derive_instance_token(old.encode(), "i1"), "i1", sf.current_keys())
        assert identity.verify_instance_token(
            identity.derive_instance_token(new.encode(), "i1"), "i1", sf.current_keys())
    finally:
        sf.stop()

    # Catalog token file: per-instance lines and 401 reload with 1 s rate limit.
    tok_file = tmp_path / "catalog.tokens"
    tok_file.write_text("inst-a tokA1\ninst-b tokB1\n")
    os.chmod(tok_file, 0o600)
    tf = identity.TokenFile(str(tok_file), instance_id="inst-a")
    try:
        assert tf.current_token() == "tokA1"
        tok_file.write_text("inst-a tokA2\ninst-b tokB1\n")
        assert tf.on_unauthorized(now=10.0) == "tokA2"
        assert tf.on_unauthorized(now=10.5) is None
        assert tf.on_unauthorized(now=11.1) == "tokA2"
        # Shared single-token form.
        tok_file2 = tmp_path / "shared.token"
        tok_file2.write_text("sharedTok\n")
        os.chmod(tok_file2, 0o600)
        tf2 = identity.TokenFile(str(tok_file2), instance_id="inst-a")
        try:
            assert tf2.current_token() == "sharedTok"
        finally:
            tf2.stop()
    finally:
        tf.stop()


def test_av07_catalog_urls_and_se03_control_tls(creds_file, tmp_path):
    cfg = TierConfig.parse(tier_cfg_dict(
        creds_file,
        features={"catalog_urls": ["http://a:7070", "http://b:7070"]},
    ))
    assert cfg.features.catalog_urls == ["http://a:7070", "http://b:7070"]
    # C162 parity: https catalog URLs require control_tls=on.
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file,
            features={"catalog_urls": ["http://a:7070", "https://b:7070"]},
        ))
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, catalog_url="https://cat:7070"))
    # Validation: too many, duplicate, invalid scheme.
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file,
            features={"catalog_urls": [f"http://h{i}:7070" for i in range(9)]},
        ))
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file,
            features={"catalog_urls": ["http://a:7070", "http://a:7070"]},
        ))
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file,
            features={"catalog_urls": ["ftp://a:7070"]},
        ))
    # SE-03: control_tls=on allows http or https catalogue URLs; CA is
    # optional (system roots) but a supplied CA must be readable.
    ca = tmp_path / "ca.pem"
    ca.write_text("-----BEGIN CERTIFICATE-----\n")
    good_http = TierConfig.parse(tier_cfg_dict(
        creds_file, catalog_url="http://cat:7070",
        features={"control_tls": "on", "control_tls_ca": str(ca)},
    ))
    assert good_http.features.control_tls == "on"
    good = TierConfig.parse(tier_cfg_dict(
        creds_file, catalog_url="https://cat:7070",
        features={"control_tls": "on", "control_tls_ca": str(ca)},
    ))
    assert good.features.control_tls == "on"
    assert good.catalog_url == "https://cat:7070"
    no_ca = TierConfig.parse(tier_cfg_dict(
        creds_file, catalog_url="https://cat:7070",
        features={"control_tls": "on", "control_tls_ca": ""},
    ))
    assert no_ca.features.control_tls == "on"
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(
            creds_file, catalog_url="https://cat:7070",
            features={"control_tls": "on", "control_tls_ca": str(tmp_path / "missing.pem")},
        ))
    # endpoints stay http-only.
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, endpoints=["https://x:9000"]))


def test_dp14_partial_prefix_on_l3_with_feature(creds_file):
    cfg = make_cfg(creds_file)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 0
    g0a, g1a, g1b = make_key(1, 0), make_key(1, 1), make_key(2, 1)
    ctx = make_req_ctx(
        "r", positions={g0a: 4, g1a: 4, g1b: 8},
        kv_transfer_params={"kvs3": {"class": "shared"}},
    )
    eng = FakeEngine()
    # Default (feature off): L3 missing parent drops whole job.
    st = ReqState.parse(ctx, cfg)
    st.cls = "shared"
    st.store_enabled = True
    plan = WritePolicy(cfg, eng).plan(make_job(1, [g0a, g1b], ctx=ctx), st)
    assert plan.keys == []
    # Feature on: return accumulated prefix before the missing-parent key.
    cfg.features = type(cfg.features)({**cfg.features.as_dict(),
                                       "write_partial_grant": True})
    st2 = ReqState.parse(ctx, cfg)
    st2.cls = "shared"
    st2.store_enabled = True
    plan2 = WritePolicy(cfg, eng).plan(make_job(2, [g0a, g1b], ctx=ctx), st2)
    assert plan2.keys == [g0a]
