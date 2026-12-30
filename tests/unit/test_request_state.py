from types import SimpleNamespace

import pytest

from kvs3.request_state import ReqState
from conftest import make_cfg


class MetricsStub:
    def __init__(self):
        self.calls = []
    def inc(self, name, labels=None, value=1.0):
        self.calls.append((name, labels, value))


def test_parse_defaults_and_valid_classes(cfg):
    m = MetricsStub()
    ctx = SimpleNamespace(req_id="r1", kv_transfer_params=None, num_prompt_tokens=100)
    st = ReqState.parse(ctx, cfg, m)
    assert (st.cls, st.tenant, st.persist) == ("auto", None, False)
    assert st.store_enabled is True and st.load_enabled is True
    assert m.calls == []
    cfg.trust_client_hints = "all"
    for cls in ["auto", "session", "shared", "never", "prefetch"]:
        c = SimpleNamespace(req_id="r", kv_transfer_params={"kvs3": {"class": cls, "tenant": "t", "persist": True}},
                            num_prompt_tokens=100)
        s = ReqState.parse(c, cfg)
        assert s.cls == cls and s.tenant == "t" and s.persist is True
    # Parameters is non-dict -> treated as missing without invalid metric.
    c = SimpleNamespace(req_id="r", kv_transfer_params=["bad"], num_prompt_tokens=100)
    s = ReqState.parse(c, cfg, m)
    assert s.cls == "auto"
    assert m.calls == []


def test_parse_invalid_types_counted(cfg):
    cfg.trust_client_hints = "all"
    m = MetricsStub()
    bad_params = [
        {"kvs3": "bad"},
        {"kvs3": {"class": "unknown"}},
        {"kvs3": {"class": 5}},
        {"kvs3": {"tenant": 5}},
        {"kvs3": {"persist": "yes"}},
    ]
    for p in bad_params:
        c = SimpleNamespace(req_id="r", kv_transfer_params=p, num_prompt_tokens=100)
        s = ReqState.parse(c, cfg, m)
        assert (s.cls, s.tenant, s.persist) == ("auto", None, False)
    assert len(m.calls) == len(bad_params)
    assert all(call == ("requests_total", {"op": "parse", "result": "invalid"}, 1.0) for call in m.calls)
    # metrics None works.
    assert ReqState.parse(SimpleNamespace(req_id="r", kv_transfer_params={"kvs3": 5}), cfg).cls == "auto"


def test_parse_store_and_load_gates(cfg, creds_file):
    from conftest import make_cfg
    short = make_cfg(creds_file, write_policy={"min_store_prompt_tokens": 10})
    c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=9)
    assert ReqState.parse(c, short).store_enabled is False
    c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=10)
    assert ReqState.parse(c, short).store_enabled is True
    # Wrong type for prompt tokens treated as None.
    for bad in [True, "x"]:
        c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=bad)
        s = ReqState.parse(c, short)
        assert s.num_prompt_tokens is None and s.store_enabled is True
    # access_mode read disables stores.
    ro = make_cfg(creds_file, access_mode="read")
    c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=100)
    assert ReqState.parse(c, ro).store_enabled is False
    # max_load_tokens 0 disables load; non-int ignored; bool ignored.
    for ml, expected in [(0, False), (10, True), (True, True), ("0", True), (None, True)]:
        c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=100, max_load_tokens=ml)
        assert ReqState.parse(c, cfg).load_enabled is expected
    # max_offload_tokens from kv_transfer_params (legacy trust=all), then context attr.
    cfg.trust_client_hints = "all"
    c = SimpleNamespace(req_id="r", kv_transfer_params={"max_offload_tokens": 32}, num_prompt_tokens=100)
    assert ReqState.parse(c, cfg).max_offload_tokens == 32
    c = SimpleNamespace(req_id="r", kv_transfer_params={"max_offload_tokens": True}, num_prompt_tokens=100,
                        max_offload_tokens=64)
    assert ReqState.parse(c, cfg).max_offload_tokens == 64
    # Signed mode ignores unsigned top-level max_offload_tokens hints.
    cfg.trust_client_hints = "signed"
    c = SimpleNamespace(req_id="r", kv_transfer_params={"max_offload_tokens": 32}, num_prompt_tokens=100)
    assert ReqState.parse(c, cfg).max_offload_tokens is None
    for bad in [True, -1, "5", None]:
        c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=100, max_offload_tokens=bad)
        assert ReqState.parse(c, cfg).max_offload_tokens is None


def test_prefix_info_and_packed_cache(cfg, monkeypatch):
    from kvs3 import packed as packed_mod
    from conftest import make_key, make_req_ctx

    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8})
    st = ReqState("r")
    calls = []
    real_encode = packed_mod.encode_keys

    def counting_encode(keys):
        calls.append(list(keys))
        return real_encode(keys)

    monkeypatch.setattr("kvs3.request_state.packed.encode_keys", counting_encode)
    info1 = st.prefix_info(ctx, cfg)
    info2 = st.prefix_info(ctx, cfg)
    assert info1 is info2
    blob, offsets = st.prefix_packed(ctx, cfg)
    assert blob == k1 + k2 and offsets == [0, len(k1), len(k1) + len(k2)]
    # encode_keys happened once for the cached prefix.
    assert len(calls) == 1

def test_sync_chain_and_prefix_info_same_length_rewrite(cfg):
    from conftest import make_key, make_req_ctx
    k1, k2, k3, k4 = (make_key(i) for i in (1, 2, 3, 4))
    ctx = make_req_ctx("r1", positions={k1: 4, k2: 8})
    st = ReqState("r1")
    ch = st.sync_chain(ctx, cfg)
    assert ch.keys == [k1, k2]
    # Same-length tail rewrite: k2 -> k3 at position 8.
    ctx._offload_key_positions.pop(k2)
    ctx.set_offload_key_position(k3, 8)
    ch2 = st.sync_chain(ctx, cfg)
    assert ch2.keys == [k1, k3]
    assert st.index_of(ctx, k3, cfg) == 1
    info = st.prefix_info(ctx, cfg)
    assert info[0] == (k1, k3)
    assert k3 in info[2] and k2 not in info[2]
    # Same-length head rewrite keeping the same tail is also detected.
    ctx._offload_key_positions.pop(k1)
    ctx.set_offload_key_position(k4, 4)
    ch3 = st.sync_chain(ctx, cfg)
    assert ch3.keys == [k4, k3]
    # Middle-key same-length rewrite (three keys) also updates chain/prefix.
    k5 = make_key(5)
    ctxm = make_req_ctx("r3", positions={k1: 4, k2: 8, k3: 12})
    stm = ReqState("r3")
    assert stm.sync_chain(ctxm, cfg).keys == [k1, k2, k3]
    o1 = stm.prefix_info(ctxm, cfg)[0]
    assert o1 == (k1, k2, k3)
    ctxm._offload_key_positions.pop(k2)
    ctxm.set_offload_key_position(k5, 8)
    assert stm.sync_chain(ctxm, cfg).keys == [k1, k5, k3]
    o2 = stm.prefix_info(ctxm, cfg)[0]
    assert o2 == (k1, k5, k3)
    assert stm.index_of(ctxm, k5, cfg) == 1


def test_prefix_info_cache_invalidates_rewrite_and_main_no_id_ctx(cfg, monkeypatch):
    from conftest import make_key, make_req_ctx
    from vllm.v1.kv_offload.tiering.base import MainReqContext
    k1, k2, k3 = (make_key(i) for i in (1, 2, 3))
    ctx = make_req_ctx("r2", positions={k1: 4, k2: 8})
    st = ReqState("r2")
    o1 = st.prefix_info(ctx, cfg)[0]
    assert o1 == (k1, k2)
    ctx._offload_key_positions.pop(k2)
    ctx.set_offload_key_position(k3, 8)
    o2 = st.prefix_info(ctx, cfg)[0]
    assert o2 == (k1, k3)
    assert st.index_of(ctx, k3, cfg) == 1
    # main-shaped per-call ReqContext objects reuse the cache via req_id state.
    stm = ReqState("main-req")
    c1 = MainReqContext("main-req", keys=[k1, k2], positions={k1: 4, k2: 8})
    info1 = stm.prefix_info(c1, cfg)
    sig1 = stm._prefix_sig
    c2 = MainReqContext("main-req", keys=[k1, k2], positions={k1: 4, k2: 8})
    info2 = stm.prefix_info(c2, cfg)
    assert info1 is info2
    assert stm._prefix_sig == sig1
    assert not (isinstance(sig1, tuple) and len(sig1) > 1 and sig1[0] == "ctx")


def test_signed_none_hints_and_hmac_key_sources(cfg, tmp_path, monkeypatch):
    from kvs3 import hints
    now = 1_700_000_000.0
    key = b"shared-gateway-key"
    rid = "0123456789abcdef0123456789abcdef"
    req_id = f"chatcmpl-{rid}-deadbeef"
    base = {"v": 2, "class": "shared", "tenant": "t1", "persist": True,
            "max_offload_tokens": 55, "ts": int(now), "nonce": "n1nonce0",
            "digest": "d" * 64, "rid": rid}
    signed = hints.sign_hint(base, key)
    m = MetricsStub()
    monkeypatch.setattr("kvs3.hints.time.time", lambda: now)
    ctx = SimpleNamespace(req_id=req_id, kv_transfer_params={"kvs3": signed}, num_prompt_tokens=100)
    # No key configured: rejected with missing_key and hints ignored.
    st = ReqState.parse(ctx, cfg, m)
    assert (st.cls, st.persist, st.max_offload_tokens) == ("auto", False, None)
    assert ("hints_rejected_total", {"reason": "missing_key"}, 1.0) in m.calls
    # Key from environment.
    monkeypatch.setenv("KVS3_GATEWAY_HMAC_KEY", key.decode())
    st = ReqState.parse(ctx, cfg, m)
    assert (st.cls, st.tenant, st.persist, st.max_offload_tokens) == ("shared", "t1", True, 55)
    # Key from 0600 file.
    monkeypatch.delenv("KVS3_GATEWAY_HMAC_KEY")
    kp = tmp_path / "gw.key"
    kp.write_text(key.decode() + "\n")
    cfg.gateway_hmac_key_file = str(kp)
    st = ReqState.parse(ctx, cfg, m)
    assert st.cls == "shared"
    # Missing file behaves like missing key.
    cfg.gateway_hmac_key_file = str(tmp_path / "missing.key")
    m2 = MetricsStub()
    st = ReqState.parse(ctx, cfg, m2)
    assert st.cls == "auto"
    assert ("hints_rejected_total", {"reason": "missing_key"}, 1.0) in m2.calls
    # Bad signature.
    cfg.gateway_hmac_key_file = None
    monkeypatch.setenv("KVS3_GATEWAY_HMAC_KEY", key.decode())
    bad = dict(signed, sig="0" * 64)
    m3 = MetricsStub()
    st = ReqState.parse(SimpleNamespace(req_id=req_id, kv_transfer_params={"kvs3": bad}, num_prompt_tokens=100), cfg, m3)
    assert st.cls == "auto" and ("hints_rejected_total", {"reason": "bad_sig"}, 1.0) in m3.calls
    # Validly signed but invalid class is rejected.
    bad_cls = hints.sign_hint(dict(base, **{"class": "bogus"}), key)
    m4 = MetricsStub()
    st = ReqState.parse(SimpleNamespace(req_id=req_id, kv_transfer_params={"kvs3": bad_cls}, num_prompt_tokens=100), cfg, m4)
    assert st.cls == "auto" and ("hints_rejected_total", {"reason": "bad_fields"}, 1.0) in m4.calls
    # mode none ignores hints even with a valid signature.
    cfg.trust_client_hints = "none"
    m5 = MetricsStub()
    st = ReqState.parse(ctx, cfg, m5)
    assert st.cls == "auto" and ("hints_rejected_total", {"reason": "disabled"}, 1.0) in m5.calls
    # Expired timestamp is rejected.
    cfg.trust_client_hints = "signed"
    monkeypatch.setattr("kvs3.hints.time.time", lambda: now + 1000)
    m6 = MetricsStub()
    st = ReqState.parse(ctx, cfg, m6)
    assert st.cls == "auto" and ("hints_rejected_total", {"reason": "expired"}, 1.0) in m6.calls

