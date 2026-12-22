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
    # max_offload_tokens from kv_transfer_params, then context attr, ignoring invalid values.
    c = SimpleNamespace(req_id="r", kv_transfer_params={"max_offload_tokens": 32}, num_prompt_tokens=100)
    assert ReqState.parse(c, cfg).max_offload_tokens == 32
    c = SimpleNamespace(req_id="r", kv_transfer_params={"max_offload_tokens": True}, num_prompt_tokens=100,
                        max_offload_tokens=64)
    assert ReqState.parse(c, cfg).max_offload_tokens == 64
    for bad in [True, -1, "5", None]:
        c = SimpleNamespace(req_id="r", kv_transfer_params=None, num_prompt_tokens=100, max_offload_tokens=bad)
        assert ReqState.parse(c, cfg).max_offload_tokens is None
