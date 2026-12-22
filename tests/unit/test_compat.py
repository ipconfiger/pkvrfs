import dataclasses
from types import SimpleNamespace

import pytest

import kvs3.compat as compat
from vllm.v1.kv_offload.tiering.base import MainReqContext, ReqContext, TransferJob


def test_base_init_kwargs_both_shapes():
    assert compat.base_init_kwargs(parent_ctx="p") == {"parent_ctx": "p"}
    assert compat.base_init_kwargs(primary_kv_view="v") == {"primary_kv_view": "v"}
    assert compat.base_init_kwargs() == {"primary_kv_view": None}


def test_materialize_variants():
    plain = SimpleNamespace()
    assert compat.materialize(plain) is True
    j_true = TransferJob(1, [], [], None, materialized=True)
    assert compat.materialize(j_true) is True
    j_false = TransferJob(1, [], [], None, materialized=False)
    assert compat.materialize(j_false) is False
    class M:
        def materialize(self):
            return 1
    assert compat.materialize(M()) is True


def test_job_result_both_shapes():
    r = compat.job_result(job_id=1, success=True, finished_at=12.0)
    assert r.job_id == 1 and r.success
    assert not hasattr(r, "finished_at")

    @dataclasses.dataclass
    class NewJobResult:
        job_id: int
        success: bool
        finished_at: float = 0.0
    old_cls, old_jr = compat.JobResult, compat._JR
    try:
        compat.JobResult = NewJobResult
        compat._JR = {"job_id", "success", "finished_at"}
        r2 = compat.job_result(job_id=2, success=False, finished_at=9.5)
        assert r2.finished_at == 9.5
    finally:
        compat.JobResult, compat._JR = old_cls, old_jr


def test_stored_event_both_shapes():
    ctx = SimpleNamespace(req_id="r1", get_offload_key_position=lambda k: k[0] * 10)
    ev = compat.stored_event([b"\x01", b"\x02"], "MED", "REM", ctx)
    assert ev.keys == [b"\x01", b"\x02"]
    assert ev.removed is False
    assert ev.req_context is ctx
    assert "req_context" in compat._EV

    @dataclasses.dataclass
    class NewEvent:
        keys: tuple
        medium: object
        removed: bool
        locality: object
        req_id: str
        positions: list
    old_cls, old_ev = compat.OffloadingEvent, compat._EV
    try:
        compat.OffloadingEvent = NewEvent
        compat._EV = {"keys", "medium", "removed", "locality", "req_id", "positions"}
        ev2 = compat.stored_event([b"\x01", b"\x02"], "MED", "REM", ctx)
        assert ev2.req_id == "r1"
        assert ev2.positions == [10, 20]
    finally:
        compat.OffloadingEvent, compat._EV = old_cls, old_ev


def test_prefix_keys_both_shapes():
    k1 = b"a" * 36
    k2 = b"b" * 36
    v035 = ReqContext("r", positions={k2: 2, k1: 1})
    assert compat.prefix_keys(v035) == [k1, k2]
    empty = ReqContext("r2")
    assert compat.prefix_keys(empty) == []
    plain = SimpleNamespace()
    assert compat.prefix_keys(plain) == []
    main = MainReqContext("r3", keys=[k2, k1], positions={k1: 1, k2: 2})
    assert compat.prefix_keys(main) == [k2, k1]


def test_none_hash_and_missing_attr(monkeypatch):
    assert compat.none_hash() == bytes(32)
    from vllm.v1.core import kv_cache_utils
    monkeypatch.setattr(kv_cache_utils, "NONE_HASH", b"\x01\x02", raising=False)
    assert compat.none_hash() == b"\x01\x02"
    monkeypatch.delattr(kv_cache_utils, "NONE_HASH")
    assert compat.none_hash() == b""


def test_primary_view_variants():
    buf = bytearray(16)
    tier_old = SimpleNamespace(_primary_kv_view=buf)
    assert len(compat.primary_view(tier_old)) == 16
    for attr in ["primary_kv_view", "view", "kv_view"]:
        parent = SimpleNamespace(**{attr: buf})
        tier = SimpleNamespace(parent_ctx=parent)
        assert len(compat.primary_view(tier)) == 16
    empty_parent = SimpleNamespace()
    with pytest.raises(RuntimeError):
        compat.primary_view(SimpleNamespace(parent_ctx=empty_parent))
    with pytest.raises(RuntimeError):
        compat.primary_view(SimpleNamespace())
