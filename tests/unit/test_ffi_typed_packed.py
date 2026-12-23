import json

from conftest import (
    FakeEngine,
    FakePackedGetEngine,
    FakeTypedEngine,
    ROW_BYTES,
    build_tier,
    make_cfg,
    make_job,
    make_key,
    make_req_ctx,
)
from kvs3.namespace import key_to_kid
from kvs3.policies import Plan, WritePolicy
from kvs3.request_state import ReqState


def test_plan_structured_fields_and_lazy_meta(creds_file):
    cfg = make_cfg(creds_file)
    eng = FakeEngine()
    wp = WritePolicy(cfg, eng)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx(
        "r", positions={k1: 4, k2: 8},
        kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20,
    )
    st = ReqState("r", cls="shared", store_enabled=True, num_prompt_tokens=20)
    plan = wp.plan(make_job(1, [k1, k2], ctx=ctx), st)
    assert plan.keys == [k1, k2]
    assert plan.pos == [4, 8]
    assert plan.parents == [b"", k1]
    assert plan.cls == "shared"
    assert st.kid(k1) == key_to_kid(k1)
    assert st.kid(k1) == key_to_kid(k1)
    meta = plan.meta
    assert plan._meta_cache == meta
    # Second read returns the cached string without rebuilding JSON.
    assert plan.meta is meta
    items = json.loads(meta)
    assert items[0] == {"key": key_to_kid(k1), "pos": 4, "parent": "-", "class": "shared"}
    assert items[1] == {
        "key": key_to_kid(k2), "pos": 8, "parent": key_to_kid(k1), "class": "shared",
    }
    assert Plan().meta == "[]"


def test_submit_store_typed_ffi_and_fallback(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakeTypedEngine)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx(
        "r", positions={k1: 4, k2: 8},
        kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20,
    )
    tier.on_new_request(ctx)
    tier.submit_store(make_job(7, [k1, k2], chunk_ids=[3, 4], ctx=ctx))
    assert eng.puts == []
    assert len(eng.puts_typed) == 1
    t = eng.puts_typed[0]
    assert t.job_id == 7
    assert t.slots == [3, 4]
    assert t.keys == [k1, k2]
    assert t.pos == [4, 8]
    assert t.parents == [b"", k1]
    assert t.cls == "shared"
    assert tier._metrics.gauges[("inflight", (("op", "put"),))] == 1

    # Fallback path for engines without the typed FFI builds JSON meta.
    tier2, eng2, _ = build_tier(monkeypatch, creds_file)
    ctx2 = make_req_ctx(
        "r2", positions={k1: 4},
        kv_transfer_params={"kvs3": {"class": "shared"}}, num_prompt_tokens=20,
    )
    tier2.on_new_request(ctx2)
    tier2.submit_store(make_job(8, [k1], chunk_ids=[5], ctx=ctx2))
    assert len(eng2.puts) == 1
    p = eng2.puts[0]
    assert p.job_id == 8 and p.slots == [5] and p.keys == [k1]
    assert json.loads(p.meta) == [
        {"key": key_to_kid(k1), "pos": 4, "parent": "-", "class": "shared"}
    ]


def test_submit_load_packed_ffi_and_fallback(monkeypatch, creds_file):
    tier, eng, _ = build_tier(monkeypatch, creds_file, engine_cls=FakePackedGetEngine)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(11, [k1, k2], chunk_ids=[3, 4], ctx=ctx))
    assert eng.gets == []
    assert len(eng.packed_gets) == 1
    g = eng.packed_gets[0]
    assert g.job_id == 11
    assert g.slots == [3, 4]
    assert g.keys == [k1, k2]
    assert g.pos == [4, 8]
    assert g.parents == [b"", k1]
    assert g.keys_blob == k1 + k2
    assert g.key_offsets == [0, len(k1), len(k1) + len(k2)]
    assert g.parents_blob == k1
    assert g.parent_offsets == [0, 0, len(k1)]
    assert g.prio == 2 * ROW_BYTES
    assert g.deadline > 0
    assert tier._metrics.gauges[("inflight", (("op", "get"),))] == 1

    # Fallback path for engines without the packed FFI passes key lists.
    tier2, eng2, _ = build_tier(monkeypatch, creds_file)
    tier2.on_new_request(ctx)
    tier2.submit_load(make_job(12, [k1, k2], chunk_ids=[5, 6], ctx=ctx))
    assert len(eng2.gets) == 1
    g2 = eng2.gets[0]
    assert g2.job_id == 12 and g2.slots == [5, 6] and g2.keys == [k1, k2]
    assert g2.pos == [4, 8] and g2.parents == [b"", k1]
