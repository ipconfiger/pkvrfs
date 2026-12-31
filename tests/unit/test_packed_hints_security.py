import os
import time
from types import SimpleNamespace

import pytest

from conftest import (FakeEngine, FakePackedEngine, ROW_BYTES, build_tier, make_job, make_key,
                      make_req_ctx, make_spec, make_view, tier_cfg_dict)
from kvs3 import hints, packed
from kvs3.config import ConfigError, TierConfig
from kvs3.gateway import plugin
from kvs3.gateway.classify import PrefixRegistry
from kvs3.metrics import Metrics, build_metric_definitions


# ---------------------------------------------------------------------------
# packed FFI (ZC-7)
# ---------------------------------------------------------------------------
def test_packed_encode_and_fallback_paths():
    assert packed.encode_keys([]) == (b"", [0])
    blob, offs = packed.encode_keys([b"ab", b"c", b""])
    assert blob == b"abc"
    assert offs == [0, 2, 3, 3]
    eng = FakeEngine()
    k1, k2 = make_key(1), make_key(2)
    eng.present = {k1}
    eng.absent = {k2}
    assert packed.present_flags(eng, []) == []
    assert packed.present_flags(eng, [k1, k2]) == [True, False]
    assert packed.maybe_present_for_write(eng, [k1, k2]) == [True, False]
    assert packed.is_absent(eng, [k1, k2]) == [False, True]
    eng.contiguous_map = {k1: True, k2: False}
    assert packed.contiguous_present(eng, [k1, k2], 0) == 1
    packed.mark_absent(eng, [])
    packed.mark_absent(eng, [k2])
    assert k2 in eng.absent and k2 in eng.taken_absent
    packed.note_frontier(eng, [], "tag")
    packed.note_frontier(eng, [k1], "tag")
    assert eng.frontiers[-1] == ([k1], "tag")
    # Packed engine path calls each packed method with packed keys.
    peng = FakePackedEngine()
    peng.present = {k1}
    peng.pending = {k2}
    peng.absent = {k2}
    assert packed.present_flags(peng, [k1, k2]) == [True, False]
    assert packed.maybe_present_for_write(peng, [k1, k2]) == [True, True]
    assert packed.is_absent(peng, [k1, k2]) == [False, True]
    peng.contiguous_map = {k1: True, k2: True}
    assert packed.contiguous_present(peng, [k1, k2], 0) == 2
    packed.mark_absent(peng, [k1])
    assert k1 in peng.absent
    packed.note_frontier(peng, [k1], "r")
    assert peng.frontiers[-1] == ([k1], "r")
    kinds = [call[0] for call in peng.packed_calls]
    assert kinds == ["present", "present_write", "absent", "contiguous", "mark_absent", "note_frontier"]


def test_policies_packed_paths_and_fallback_coverage(monkeypatch, creds_file):
    from kvs3.policies import ReadPolicy, WritePolicy
    from kvs3.request_state import ReqState
    cfg = tier_cfg_dict(creds_file, trust_client_hints="all")
    cfg = TierConfig.parse(cfg)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.min_store_prompt_tokens = 0
    cfg.write_policy.frontier_window_tokens = 64
    cfg.write_policy.max_pending_bytes = 1000
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8}, kv_transfer_params={"kvs3": {"class": "shared"}})
    st = ReqState("r", cls="shared", store_enabled=True)
    peng = FakePackedEngine()
    peng.present = {k1}
    wp = WritePolicy(cfg, peng)
    # Duplicate job keys exercise query dedupe; unlisted key falls back to ctx position 0.
    extra = make_key(9)
    ctx2 = make_req_ctx("r2", positions={k1: 4, k2: 8}, kv_transfer_params={"kvs3": {"class": "shared"}})
    job = make_job(1, [k2, extra, k2], ctx=ctx2)
    plan = wp.plan(job, ReqState("r2", cls="shared", store_enabled=True))
    # k2 parent k1 is present; extra has no parent; duplicate k2 is dropped.
    assert plan.keys == [extra, k2]
    assert plan.chunk_ids == [101, 100]
    assert len(plan.pos) == 2 and len(plan.parents) == 2
    assert any(c[0] == "present_write" for c in peng.packed_calls)
    # ReadPolicy contiguous present packed path.
    peng.contiguous_map = {k1: True, k2: True}
    peng.inflight_read = 0
    peng.b_share = 1e9
    rp = ReadPolicy(cfg, peng)
    st_adm = ReqState("r3")
    cfg.read_policy.mode = "throughput"
    cfg.read_policy.ttft_budget_s = 100.0
    cfg.read_policy.min_load_tokens = 4
    assert rp.admit(st_adm, ctx2, k1) is True
    assert any(c[0] == "contiguous" for c in peng.packed_calls)
    # note_frontier uses packed API.
    peng.frontier_counts = {k1: 2}
    stf = ReqState("rf")
    wp.note_frontier(stf, k1, 4)
    assert any(c[0] == "note_frontier" for c in peng.packed_calls)
    # First lookup uses one batch present_flags packed call; cached-HIT absent
    # recheck uses the direct is_absent fallback when lookup_probe is absent.
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakePackedEngine)
    tier._cfg.trust_client_hints = "all"
    rctx = make_req_ctx("rp", positions={k1: 4})
    tier.on_new_request(rctx)
    eng.present = {k1}
    tier._cfg.read_policy.mode = "throughput"
    tier._cfg.read_policy.ttft_budget_s = 100.0
    eng.contiguous_map = {k1: True}
    st_req = tier._req["rp"]
    st_req.admitted = True
    assert tier.lookup(k1, rctx).value == "HIT"
    assert len([c for c in eng.packed_calls if c[0] == "present"]) == 1
    eng.absent = {k1}
    eng.present = set()
    assert tier.lookup(k1, rctx).value == "MISS"
    assert not any(c[0] == "absent" for c in eng.packed_calls)
    # packed.contiguous_present_blob supports both packed and legacy engines.
    blob, offs = packed.encode_keys([k1, k2])
    peng.contiguous_map = {k1: True, k2: False}
    assert packed.contiguous_present_blob(peng, blob, offs, 0) == 1
    fake = FakeEngine()
    fake.contiguous_map = {k1: True, k2: False}
    assert packed.contiguous_present_blob(fake, blob, offs, 0) == 1
    assert packed.contiguous_present(fake, [k1, k2], 0) == 1


# ---------------------------------------------------------------------------
# HMAC hints / gateway / request_state
# ---------------------------------------------------------------------------
def test_hints_helper_all_validation_branches():
    key = b"k"
    now = 1_700_000_000
    rid = "0123456789abcdef0123456789abcdef"
    base = {"v": 2, "class": "shared", "tenant": "t", "persist": False,
            "max_offload_tokens": 4, "ts": now, "nonce": "nonce-8x",
            "digest": "d", "rid": rid}
    sig = hints.sign_hint(base, key)
    assert hints.verify_hint(sig, key, now=now) == (True, "ok")
    assert hints.request_digest("a", 1) == hints.request_digest("a", "1")
    assert len(hints.request_digest("a")) == 64
    assert hints.verify_hint(sig, None) == (False, "missing_key")
    assert hints.verify_hint("not-dict", key) == (False, "bad_fields")
    for missing in ("class", "sig"):
        d = dict(sig)
        d.pop(missing)
        ok, reason = hints.verify_hint(d, key, now=now)
        assert not ok and reason == ("missing_sig" if missing == "sig" else "bad_fields")
    for mutate in [
        dict(sig, **{"class": 5}), dict(sig, persist="no"),
        dict(sig, tenant=5), dict(sig, max_offload_tokens=True),
        dict(sig, max_offload_tokens=-1), dict(sig, ts=True),
        dict(sig, nonce=""), dict(sig, digest=""),
    ]:
        assert hints.verify_hint(mutate, key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(sig, v=1), key, now=now) == (False, "version")
    assert hints.verify_hint(dict(sig, ts=now - 61), key, now=now) == (False, "expired")
    assert hints.verify_hint(dict(sig, sig=""), key, now=now) == (False, "missing_sig")
    assert hints.verify_hint(dict(sig, sig="0" * 64), key, now=now) == (False, "bad_sig")
    fresh = dict(base, ts=int(time.time()))
    assert hints.verify_hint(hints.sign_hint(fresh, key), key) == (True, "ok")
    # None tenant/max_offload values also sign/verify.
    base2 = dict(base, tenant=None, max_offload_tokens=None)
    assert hints.verify_hint(hints.sign_hint(base2, key), key, now=now) == (True, "ok")
    # Rid binding and replay table.
    assert hints.bind(f"chatcmpl-{rid}-deadbeef", rid) == (f"chatcmpl-{rid}", "|")
    assert hints.bind(f"chatcmpl-{rid}x-deadbeef", rid) is None
    rt = hints.ReplayTable()
    assert rt.admit("nonce-8x", rid, "|", 0.0) is True
    assert rt.admit("nonce-8x", rid, "1|", 0.0) is True
    assert rt.admit("nonce-8x", rid, "|", 0.0) is False
    assert rt.admit("nonce-8x", "other", "|", 0.0) is False


def test_hints_reject_unicode_and_surrogates_without_raising():
    from kvs3.request_state import ReqState
    sur = chr(0xD800)
    key = b"k"
    now = 1_700_000_000
    rid = "0123456789abcdef0123456789abcdef"
    base = {"v": 2, "class": "shared", "tenant": "t", "persist": False,
            "max_offload_tokens": None, "ts": now, "nonce": "nonce-8x",
            "digest": "d", "rid": rid}
    signed = hints.sign_hint(base, key)
    assert hints.verify_hint(dict(signed, sig="é" * 64), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, sig=sur * 64), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, sig="ab" * 31), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, tenant=sur), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, **{"class": sur}), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, nonce="nonce-" + sur), key, now=now) == (False, "bad_fields")
    assert hints.verify_hint(dict(signed, digest=sur), key, now=now) == (False, "bad_fields")
    # ReqState.parse rejects the same bad hints cleanly instead of raising.
    from types import SimpleNamespace
    from conftest import make_cfg
    import json
    import os
    import tempfile
    with tempfile.TemporaryDirectory() as td:
        creds = os.path.join(td, "creds.json")
        with open(creds, "w", encoding="utf-8") as fh:
            json.dump({"access_key_id": "ak", "secret_access_key": "sk"}, fh)
        os.chmod(creds, 0o600)
        cfg = make_cfg(creds)
        cfg.trust_client_hints = "signed"
        os.environ["KVS3_GATEWAY_HMAC_KEY"] = key.decode()
        try:
            class M:
                def __init__(self):
                    self.calls = []
                def inc(self, name, labels=None, value=1.0):
                    self.calls.append((name, labels, value))
            m = M()
            st = ReqState.parse(
                SimpleNamespace(req_id=f"chatcmpl-{rid}-deadbeef",
                                kv_transfer_params={"kvs3": dict(signed, sig="é" * 64)},
                                num_prompt_tokens=10), cfg, m)
            assert st.cls == "auto"
            assert ("hints_rejected_total", {"reason": "bad_fields"}, 1.0) in m.calls
            m2 = M()
            st2 = ReqState.parse(
                SimpleNamespace(req_id=f"chatcmpl-{rid}-deadbeef",
                                kv_transfer_params={"kvs3": dict(signed, tenant=sur)},
                                num_prompt_tokens=10), cfg, m2)
            assert st2.cls == "auto" and st2.tenant is None
        finally:
            os.environ.pop("KVS3_GATEWAY_HMAC_KEY", None)


def test_gateway_rewrite_trusted_signed_and_defaults(creds_file):
    key = b"gw-secret"
    keys = {"t1": b"s1"}
    now = int(time.time())
    # hmac key resolution branches.
    assert plugin._resolve_hmac_key(b"") is None
    assert plugin._resolve_hmac_key(b"x") == b"x"
    assert plugin._resolve_hmac_key(None) is None
    # Unsigned client hints are dropped unless trusted/signed.
    body = {"prompt": "hi", "kv_transfer_params": {"kvs3": {"class": "shared", "tenant": "t1",
                                                             "persist": True, "max_offload_tokens": 7}}}
    out = plugin.rewrite(body, "t1", tenant_keys=keys)
    assert out["kv_transfer_params"]["kvs3"]["class"] == "auto"
    assert "max_offload_tokens" not in out["kv_transfer_params"]
    # Trusted source preserves hints including max_offload_tokens.
    out_trusted = plugin.rewrite(
        {"prompt": "hi", "kv_transfer_params": {"kvs3": {"class": "shared", "tenant": "t1",
                                                          "persist": True, "max_offload_tokens": 7}}},
        "t1", tenant_keys=keys, trusted_source=True)
    assert out_trusted["kv_transfer_params"]["kvs3"]["class"] == "shared"
    assert out_trusted["kv_transfer_params"]["max_offload_tokens"] == 7
    # Non-dict kv_transfer_params/kvs3 and tenant mismatch ignored.
    assert plugin.rewrite({"prompt": "x", "kv_transfer_params": []}, "t1", tenant_keys=keys)
    assert plugin.rewrite({"prompt": "x", "kv_transfer_params": {"kvs3": "bad"}}, "t1", tenant_keys=keys)
    out_mismatch = plugin.rewrite(
        {"prompt": "x", "kv_transfer_params": {"kvs3": {"class": "never", "tenant": "t2"}}},
        "t1", tenant_keys=keys, trusted_source=True)
    assert out_mismatch["kv_transfer_params"]["kvs3"]["class"] == "auto"
    # Signed gateway output round-trips through ReqState signed verification.
    rid = "00112233445566778899aabbccddeeff"
    out_signed = plugin.rewrite({"prompt": "hello"}, "t1", tenant_keys=keys, hmac_key=key,
                                now=now, nonce="fixednonce", rid=rid)
    kv = out_signed["kv_transfer_params"]
    assert "sig" in kv["kvs3"]
    assert kv["kvs3"]["v"] == 2 and kv["kvs3"]["rid"] == rid
    from kvs3.config import TierConfig
    from kvs3.request_state import ReqState
    cfg = TierConfig.parse(tier_cfg_dict(creds_file, trust_client_hints="signed",
                                         gateway_hmac_key_file=None))
    import os
    os.environ["KVS3_GATEWAY_HMAC_KEY"] = key.decode()
    try:
        req_id = f"chatcmpl-{rid}-deadbeef"
        st = ReqState.parse(SimpleNamespace(req_id=req_id, kv_transfer_params=kv,
                                            num_prompt_tokens=100), cfg)
        assert st.cls == "auto" and st.persist is False
    finally:
        os.environ.pop("KVS3_GATEWAY_HMAC_KEY", None)
    # Signed client hint accepted only when bound to the current rid; replay
    # or captured rid is ignored rather than re-signed.
    signed_hint = hints.sign_hint(
        {"v": 2, "class": "never", "tenant": "t1", "persist": False,
         "max_offload_tokens": None, "ts": int(now), "nonce": "nonce-8x",
         "digest": "d", "rid": rid}, key)
    replay = hints.ReplayTable()
    out_acc = plugin.rewrite(
        {"prompt": "x", "kv_transfer_params": {"kvs3": signed_hint}},
        "t1", tenant_keys=keys, hmac_key=key, now=now, rid=rid, replay=replay)
    assert out_acc["kv_transfer_params"]["kvs3"]["class"] == "never"
    out_replay = plugin.rewrite(
        {"prompt": "y", "kv_transfer_params": {"kvs3": signed_hint}},
        "t1", tenant_keys=keys, hmac_key=key, now=now, rid=rid, replay=replay)
    assert out_replay["kv_transfer_params"]["kvs3"]["class"] == "auto"
    out_captured = plugin.rewrite(
        {"prompt": "z", "kv_transfer_params": {"kvs3": signed_hint}},
        "t1", tenant_keys=keys, hmac_key=key, now=now,
        rid="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    assert out_captured["kv_transfer_params"]["kvs3"]["class"] == "auto"
    bad = dict(signed_hint, sig="bad")
    out_bad = plugin.rewrite({"prompt": "x", "kv_transfer_params": {"kvs3": bad}},
                             "t1", tenant_keys=keys, hmac_key=key, now=now, rid=rid)
    assert out_bad["kv_transfer_params"]["kvs3"]["class"] == "auto"
    # Trusted hint with invalid max_offload_tokens leaves it unset.
    out_bad_off = plugin.rewrite(
        {"prompt": "x", "kv_transfer_params": {"kvs3": {"class": "session", "tenant": "t1",
                                                         "persist": False, "max_offload_tokens": True}}},
        "t1", tenant_keys=keys, trusted_source=True)
    assert "max_offload_tokens" not in out_bad_off["kv_transfer_params"]
    # Environment key is used when no explicit key passed; default time/nonce branches.
    os.environ["KVS3_GATEWAY_HMAC_KEY"] = key.decode()
    try:
        out_env = plugin.rewrite({"prompt": "x"}, "t1", tenant_keys=keys)
        assert "sig" in out_env["kv_transfer_params"]["kvs3"]
    finally:
        os.environ.pop("KVS3_GATEWAY_HMAC_KEY", None)
    # Shared prefix path without tokenizer raises.
    reg = PrefixRegistry()
    with pytest.raises(ValueError):
        plugin.rewrite({"prompt": "x"}, "t1", tenant_keys=keys, registry=reg)


def test_request_state_metrics_none_and_defaults(cfg):
    from kvs3.request_state import ReqState
    signed_bad = {"class": "shared", "tenant": None, "persist": False,
                  "max_offload_tokens": None, "ts": 1, "nonce": "n", "digest": "d", "sig": "x"}
    # metrics=None branches for all rejection paths.
    cfg.trust_client_hints = "none"
    assert ReqState.parse(SimpleNamespace(req_id="r", kv_transfer_params={"kvs3": signed_bad},
                                          num_prompt_tokens=100), cfg).cls == "auto"
    cfg.trust_client_hints = "signed"
    assert ReqState.parse(SimpleNamespace(req_id="r", kv_transfer_params={"kvs3": signed_bad},
                                          num_prompt_tokens=100), cfg).cls == "auto"
    # default getattr fallbacks on cfg without trust attr.
    plain_cfg = SimpleNamespace(write_policy=cfg.write_policy, access_mode="readwrite")
    assert ReqState.parse(SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=100),
                          plain_cfg).max_offload_tokens is None
    # Valid signature with invalid class and metrics=None branch.
    os.environ["KVS3_GATEWAY_HMAC_KEY"] = "k"
    try:
        now = int(time.time())
        rid = "00112233445566778899aabbccddeeff"
        valid_bad_cls = hints.sign_hint(
            {"v": 2, "class": "bogus", "tenant": None, "persist": False,
             "max_offload_tokens": None, "ts": now, "nonce": "nonce-8x",
             "digest": "d", "rid": rid}, b"k")
        out = ReqState.parse(SimpleNamespace(
            req_id=f"chatcmpl-{rid}-deadbeef",
            kv_transfer_params={"kvs3": valid_bad_cls}, num_prompt_tokens=100), cfg)
        assert out.cls == "auto"
    finally:
        os.environ.pop("KVS3_GATEWAY_HMAC_KEY", None)


# ---------------------------------------------------------------------------
# Config / lint / configure / metrics branches
# ---------------------------------------------------------------------------
def test_config_secret_files_for_gateway_and_mac(creds_file, tmp_path):
    gw = tmp_path / "gw.key"
    gw.write_text("key")
    os.chmod(gw, 0o600)
    mac = tmp_path / "mac.key"
    mac.write_text("mac")
    os.chmod(mac, 0o600)
    d = tier_cfg_dict(creds_file, gateway_hmac_key_file=str(gw), mac_key_file=str(mac))
    cfg = TierConfig.parse(d)
    assert cfg.gateway_hmac_key_file == str(gw)
    assert cfg.mac_key_file == str(mac)
    assert TierConfig.parse(d, check_credentials_file=False).mac_key_file == str(mac)
    os.chmod(gw, 0o644)
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    os.chmod(gw, 0o600)
    os.chmod(mac, 0o644)
    with pytest.raises(ConfigError):
        TierConfig.parse(d)


def test_metrics_metadata_import_error_fallback(monkeypatch):
    import kvs3.metrics as km
    monkeypatch.setattr(km, "_load_metadata_classes",
                        lambda: (_ for _ in ()).throw(ImportError("none")))
    defs = km.vllm_metric_definitions()
    assert defs["vllm:kv_offload_rustfs_gamma"].full_name == "vllm:kv_offload_rustfs_gamma"
    names = {d.name for d in build_metric_definitions()}
    for required in ("queue_seconds", "service_seconds", "breaker_write_state", "fenced",
                     "miss_only", "ready", "read_enabled", "write_enabled",
                     "zero_copy_objects", "zero_copy_bytes",
                     "report_buf_access_len", "report_access_dropped",
                     "load_failure_total", "store_jobs_total", "hints_rejected_total"):
        assert required in names


def test_lint_tenant_mac_and_shared_catalog(creds_file):
    from kvs3.tools import lint
    cfg = {
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [
            tier_cfg_dict(creds_file, namespace={"tenant_partition": "tenant-a"}),
        ]},
    }
    errs = lint.lint_config(cfg)
    assert any("multi-tenant" in e for e in errs)
    cfg2 = {
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [
            tier_cfg_dict(creds_file, namespace={"tenant_partition": "tenant-a"}, mac_key_file="/x/mac"),
        ]},
    }
    assert lint.lint_config(cfg2, check_credentials_file=False) == []
    # Two models sharing meta+url are rejected within a config.
    t1 = tier_cfg_dict(creds_file, bucket="kv-one")
    t2 = tier_cfg_dict(creds_file, bucket="kv-two")
    cfg3 = {"kv_load_failure_policy": "recompute",
            "kv_connector_extra_config": {"secondary_tiers": [t1, t2]}}
    errs3 = lint.lint_config(cfg3)
    assert any("R2-31" in e for e in errs3)


def test_configure_infra_overrides_new_fields():
    from kvs3.tools import configure as c
    base = {
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {"secondary_tiers": [
            tier_cfg_dict("/tmp/opencode/creds.json")
        ]},
    }
    tier = base["kv_connector_extra_config"]["secondary_tiers"][0]
    ns = SimpleNamespace(
        bucket=None, endpoint=None, catalog_url=None, credentials_file=None,
        catalog_token_file="/etc/kvs3/token", catalog_meta_bucket="kvcat-meta-x",
        weights_version_file="/run/kvs3/ver", allow_unclaimed_writes=True,
        fleet_size=None, link_bytes_per_s=None, cpu_list=None,
    )
    c._apply_infra_overrides(base, tier, ns)
    assert tier["catalog_token_file"] == "/etc/kvs3/token"
    assert tier["catalog_meta_bucket"] == "kvcat-meta-x"
    assert tier["namespace"]["weights_version_file"] == "/run/kvs3/ver"
    assert tier["write_policy"]["allow_unclaimed_writes"] is True
    res = {"layout": {"block_size": 64, "tokens_per_chunk": 4, "row_bytes": ROW_BYTES},
           "fit": {"a": 1e-5, "b": 1e-10},
           "fingerprint": "aaaaaaaaaaaaaaaa",
           "report": {"policy": {
               "mode": "ttft", "gamma": 1.2, "min_load_tokens": 4, "deadline_beta": 1.0,
               "deadline_floor_ms": 100, "deadline_cap_ms": 1000, "ttft_budget_s": 10.0,
               "t_fixed_s": 0.05, "h2d_bytes_per_s_per_gpu": 1, "min_store_prompt_tokens": 4,
               "static_rate_bytes_s": 1, "max_pending_bytes": 0, "max_inflight_puts": 1,
           }}}
    out = c.apply_plan_to_config(base, tier, res)
    out_tier = out["kv_connector_extra_config"]["secondary_tiers"][0]
    assert out_tier["write_policy"]["allow_unclaimed_writes"] is True
    # max_pending_bytes=0 is unlimited and does not trigger MAX_PENDING_BELOW_ROW.
    layout = {"tokens_per_chunk": 4, "row_bytes": 1000}
    fit = {"a": 1e-5, "b": 0.0, "source": "calibration"}
    base_tier = {"read_policy": {"gamma": 1.2, "min_load_tokens": 4, "t_fixed_s": 0.05},
                 "write_policy": {"max_pending_bytes": 0},
                 "io": {"max_inflight_puts": 1}}
    ns2 = SimpleNamespace(h2d_bytes_per_s=None, write_rate_bytes_s=None, gamma=None,
                          ttft_budget_s=None, min_load_tokens=None,
                          min_store_prompt_tokens=None, read_mode="auto", _fleet_size=1)
    pol, _, warns = c.derive_policy(layout, fit, calibration={"h2d_bytes_per_s": 1,
                                                              "write_rate_bytes_s": 1,
                                                              "t_fixed_s": 0.05, "samples": None},
                                    base_tier=base_tier, ns=ns2, max_context=128,
                                    target_context=64, link=1, fleet=1, benchmark_reset=False,
                                    tp_size=1, mla_single_copy=False)
    assert pol["max_pending_bytes"] == 0
    assert not any(w["code"] == "MAX_PENDING_BELOW_ROW" for w in warns)


# ---------------------------------------------------------------------------
# vllm_tier R2-11/16/17/22/23 coverage
# ---------------------------------------------------------------------------
def test_tier_failure_classification_metrics_and_latency(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import Completion
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    # SKIPPED and CANCELLED are not layer failures -> success True, zero backpressure impact.
    for idx, (failures, expect_success, expect_result) in enumerate([
        ((7, 4), True, "skipped"),
        ((3, 2), False, "failed"),
        ((0, 7), True, "skipped"),
        ((5, 2), False, "failed"),
    ]):
        eng.present = set()
        tier.submit_store(make_job(100 + idx, [k1, k2], ctx=ctx))
        c = Completion(100 + idx, [False, False], bytes=0, seconds=0.2, finished_at=1.0 * 1e9)
        c.failures = failures
        c.service_seconds = 0.15
        c.queue_seconds = 0.05
        c.outcome = "timeout"
        eng.polled.append(c)
        res = tier.get_finished_jobs()[0]
        assert res.success is expect_success, (failures, res)
        key = ("store_jobs_total", (("result", expect_result),))
        assert tier._metrics.counters[key] >= 1
    # Load completion: deadline + failure metrics + queue/service histograms.
    tier.submit_load(make_job(201, [k1, k2], ctx=ctx))
    c = Completion(201, [True, False], bytes=ROW_BYTES, seconds=0.3, finished_at=2.0)
    c.failures = (0, 7)
    c.service_seconds = 0.2
    c.queue_seconds = 0.1
    c.outcome = "queue_expired"
    eng.polled.append(c)
    res = tier.get_finished_jobs()[0]
    assert res.success is False and res.transfer_time == 0.2
    assert ("load_deadline_total", ()) in tier._metrics.counters
    assert ("load_failure_total", (("reason", "skipped"),)) in tier._metrics.counters
    assert tier._metrics.histograms[("queue_seconds", (("op", "get"),))]
    assert tier._metrics.histograms[("service_seconds", (("op", "get"),))]
    # Get stats fallback gauges when engine stats lack them, with ready/write false.
    eng.stats_data = {"fenced": 0}
    eng.ready = False
    eng.write_ready_ok = False
    st = tier.get_stats()
    assert st.gauges[("vllm:kv_offload_rustfs_ready", ())] == 0.0
    assert st.gauges[("vllm:kv_offload_rustfs_write_enabled", ())] == 0.0


def test_tier_miss_only_ns_and_probe_variants(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import CacheGroupConfig
    groups = [CacheGroupConfig(group_id=0, tokens_per_block=4),
              CacheGroupConfig(group_id=1, tokens_per_block=4)]
    spec = make_spec(kv_cache_groups=groups, tokens_per_chunk=4)
    tier, eng, _ = build_tier(monkeypatch, creds_file, spec=spec)
    assert tier._miss_only is True
    k1 = make_key(1)
    ctx = make_req_ctx("m", positions={k1: 4}, kv_transfer_params={"kvs3": {"class": "shared"}},
                       num_prompt_tokens=16)
    rc = tier.on_new_request(ctx)
    assert rc.receives_stores is False
    assert tier.lookup(k1, ctx).value == "MISS"
    assert tier.may_load_cold(SimpleNamespace(block_hashes=[]), lambda r: 0) is False
    tier.submit_store(make_job(1, [k1], ctx=ctx))
    done = tier.get_finished_jobs()
    assert done[0].success is True and done[0].transfer_bytes == 0
    # current_ns_id engine helper drives ns_id/config_info; empty falls back.
    eng.current_ns_id = lambda: "actual-ns"
    assert tier.ns_id == "actual-ns"
    assert tier.config_info()["ns_id"] == "actual-ns"
    assert tier.get_finished_jobs() == []
    eng.current_ns_id = lambda: ""
    assert tier.ns_id == tier._ns.ns_id
    del eng.current_ns_id
    assert tier.ns_id == tier._ns.ns_id


def test_tier_start_1d_view_fallback_and_probe_group(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import SecondaryTierManager
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    # Explicit instance_id in config takes precedence over spec.config.engine_id.
    tier_cfg_id, _, _ = build_tier(monkeypatch, creds_file,
                                   cfg_overrides={"instance_id": "cfg-inst"})
    assert tier_cfg_id._cfg.instance_id == "cfg-inst"
    # Force a 1D view and fixed row size to exercise the shape-less fallback.
    monkeypatch.setattr(SecondaryTierManager, "block_size_bytes", property(lambda self: ROW_BYTES))
    tier._bg_started = False
    tier._primary_kv_view = memoryview(bytearray(2 * ROW_BYTES))
    tier.start_background_init()
    assert eng.started[-1][1] == 2
    assert eng.started[-1][2] == 2 * ROW_BYTES
    # Probe group selects first non-sliding group.
    from vllm.v1.kv_offload.tiering.base import CacheGroupConfig
    groups = [CacheGroupConfig(group_id=2, tokens_per_block=4, sliding_window_size_in_chunks=1),
              CacheGroupConfig(group_id=5, tokens_per_block=4)]
    spec = make_spec(kv_cache_groups=groups, tokens_per_chunk=4)
    tier2, eng2, _ = build_tier(monkeypatch, creds_file, spec=spec,
                                extra_cfg={"allow_hybrid": True})
    assert tier2._miss_only is False
    assert tier2._probe_group == 5
    key = make_key(3, group=5)
    eng2.present = {key}
    eng2.contiguous_map = {key: True}
    eng2.b_share = 1e12
    tier2._cfg.read_policy.min_load_tokens = 4
    tier2._cfg.read_policy.mode = "throughput"
    tier2._cfg.read_policy.ttft_budget_s = 100.0
    assert tier2.may_load_cold(
        SimpleNamespace(block_hashes=[key[:32]]), lambda r: 0) is True



def test_cross_job_write_after_l5_and_https_reject(creds_file):
    from kvs3.policies import WritePolicy
    from kvs3.request_state import ReqState
    cfg_dict = tier_cfg_dict(creds_file, trust_client_hints="all")
    cfg = TierConfig.parse(cfg_dict)
    cfg.row_bytes = 100
    cfg.tokens_per_chunk = 4
    cfg.write_policy.max_pending_bytes = 250
    cfg.write_policy.min_store_prompt_tokens = 0
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8},
                       kv_transfer_params={"kvs3": {"class": "shared"}})
    eng = FakeEngine()
    wp = WritePolicy(cfg, eng)
    st = ReqState("r", cls="shared", store_enabled=True)
    eng.inflight_write = 100
    # Job N cannot fit under L5 -> skipped, but no permanent L3 closure.
    assert wp.plan(make_job(1, [k1, k2], ctx=ctx), st).keys == []
    assert st.store_frontier_ok is True
    eng.inflight_write = 0
    plan = wp.plan(make_job(2, [k1, k2], ctx=ctx), st)
    assert plan.keys == [k1, k2]
    # FakeEngine pending semantics: submitted keys count as present for write.
    eng.submit_put(2, [0, 1], plan.keys, plan.meta)
    assert packed.maybe_present_for_write(eng, [k1]) == [True]
    # SE-03/C162: https catalog needs control_tls=on; endpoints stay http://.
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, endpoints=["https://x:9000"]))
    assert "http://" in str(ei.value)
    with pytest.raises(ConfigError):
        TierConfig.parse(tier_cfg_dict(creds_file, catalog_url="https://cat:7070"))
    cfg_https = TierConfig.parse(tier_cfg_dict(
        creds_file, catalog_url="https://cat:7070",
        features={"control_tls": "on"}))
    assert cfg_https.catalog_url == "https://cat:7070"


def test_load_deadline_only_from_outcome(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import Completion
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("d", positions={k1: 4},
                       kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    tier.submit_load(make_job(9, [k1], ctx=ctx))
    # Cancelled loads are not inferred as deadline hits.
    c = Completion(9, [False], bytes=0, seconds=0.25, finished_at=1.0,
                   failures=(4,), outcome="cancelled")
    eng.polled.append(c)
    tier.get_finished_jobs()
    assert ("load_deadline_total", ()) not in tier._metrics.counters
    assert ("load_outcome_total", (("outcome", "cancelled"),)) in tier._metrics.counters
    # queue_expired / transfer_timeout count deadline hits.
    for jid, outcome in ((10, "queue_expired"), (11, "transfer_timeout")):
        tier.submit_load(make_job(jid, [k1], ctx=ctx))
        eng.polled.append(Completion(jid, [False], bytes=0, seconds=0.1,
                                     finished_at=1.0, failures=(4,), outcome=outcome))
        before = tier._metrics.counters.get(("load_deadline_total", ()), 0.0)
        tier.get_finished_jobs()
        assert tier._metrics.counters.get(("load_deadline_total", ()), 0.0) == before + 1


def test_tier_duplicate_completion_and_close_exception(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import Completion
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1 = make_key(1)
    ctx = make_req_ctx("r", positions={k1: 4},
                       kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=16)
    tier.on_new_request(ctx)
    tier.submit_store(make_job(7, [k1], ctx=ctx))
    c = Completion(7, [True], bytes=ROW_BYTES, seconds=0.1, finished_at=1.0)
    eng.polled.extend([c, c])
    done = tier.get_finished_jobs()
    assert len(done) == 1 and done[0].success is True

    def boom():
        raise RuntimeError("close failed")
    eng.close = boom
    tier.shutdown()
    assert tier._closed is True

