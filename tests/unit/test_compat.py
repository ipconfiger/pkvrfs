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
    j_true = TransferJob(1, [], [], None)
    assert compat.materialize(j_true) is True
    j_false = TransferJob(1, [], [], None)
    j_false._materialized = False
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
    assert len(compat.none_hash()) == 32 and compat.none_hash() != bytes(32)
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

def test_finished_at_clock_domain():
    assert compat.finished_at_to_monotonic(None) is None
    assert compat.finished_at_to_monotonic(9.5) == 9.5
    # Engine finished_at is already CLOCK_MONOTONIC seconds: pass through.
    assert compat.finished_at_to_monotonic(1234567890.5) == 1234567890.5


def test_prefix_keys_filters_unaligned_chunk_boundaries():
    from types import SimpleNamespace
    k1, k2, k3 = b"a" * 36, b"b" * 36, b"c" * 36
    ctx = SimpleNamespace(_offload_key_positions={k1: 4, k2: 6, k3: 8},
                          get_offload_key_position=lambda k: ctx._offload_key_positions.get(k))
    assert compat.prefix_keys(ctx, 4) == [k1, k3]
    assert compat.prefix_keys(ctx, 0) == [k1, k2, k3]
    # Context without get_offload_key_position keeps raw keys when filtering.
    ctx_nogetter = SimpleNamespace(get_prefix_keys=lambda _x: [k1, k2])
    assert compat.prefix_keys(ctx_nogetter, 4) == [k1, k2]


def test_spec_helpers_real_and_legacy_shapes():
    from types import SimpleNamespace
    import warnings
    from vllm.v1.kv_offload.tiering.base import (
        CacheConfig, CacheGroupConfig, OffloadingConfig, ParallelConfig, TieringOffloadingSpec,
    )
    cfg = OffloadingConfig(
        parallel=ParallelConfig(tp_size=4),
        engine_id="engine-1",
        cache=CacheConfig(groups=[CacheGroupConfig(tokens_per_block=16)]),
    )
    spec = TieringOffloadingSpec(cfg, blocks_per_chunk=2, replicated_layout=True)
    assert compat.spec_tp_size(spec) == 4
    assert compat.spec_mla_single_copy(spec) is True
    assert compat.spec_tokens_per_chunk(spec) == 32
    assert compat.spec_sliding_groups(spec) == ()
    iid = compat.spec_instance_id(spec)
    assert iid and len(iid) <= 64 and all(c.isalnum() or c in "._-" for c in iid)
    assert compat.spec_instance_id(spec, "explicit") == "explicit"
    assert compat.spec_instance_id(spec, "gpu01:0").startswith("gpu01-0-")
    # Config.groups and dict groups branches.
    cfg2 = SimpleNamespace(
        parallel=SimpleNamespace(tp_size=2),
        groups=[{"group_id": 2, "tokens_per_block": 8, "sliding_window_size_in_chunks": 1}],
        cache=None,
    )
    spec2 = SimpleNamespace(config=cfg2, blocks_per_chunk=1, replicated_layout=False)
    assert compat.spec_tp_size(spec2) == 2
    assert compat.spec_tokens_per_chunk(spec2) == 8
    assert compat.spec_sliding_groups(spec2) == (2,)
    # Mixed tokens_per_block values are rejected.
    cfg3 = SimpleNamespace(parallel=ParallelConfig(tp_size=1), cache=CacheConfig(groups=[
        CacheGroupConfig(group_id=0, tokens_per_block=16),
        CacheGroupConfig(group_id=1, tokens_per_block=32),
    ]))
    spec3 = SimpleNamespace(config=cfg3, blocks_per_chunk=1, replicated_layout=False)
    with pytest.raises(ValueError):
        compat.spec_tokens_per_chunk(spec3)
    # Legacy shapes warn and fall back.
    legacy = SimpleNamespace(tp_size=3, mla_single_copy=True, tokens_per_chunk=12, bounds=None)
    with pytest.warns(None) if False else warnings.catch_warnings():
        warnings.simplefilter("ignore")
        assert compat.spec_tp_size(legacy) == 3
        assert compat.spec_mla_single_copy(legacy) is True
        assert compat.spec_tokens_per_chunk(legacy) == 12
        legacy2 = SimpleNamespace(tokens_per_hash=5)
        assert compat.spec_tokens_per_chunk(legacy2) == 5
        legacy3 = SimpleNamespace()
        assert compat.spec_tokens_per_chunk(legacy3) == 64
        assert compat.spec_mla_single_copy(legacy3) is False
    with pytest.raises(ValueError):
        compat.spec_tp_size(SimpleNamespace())


def test_backpressure_config_public_and_missing():
    from types import SimpleNamespace
    import warnings
    det = SimpleNamespace(high_water_s=0.05, low_water_s=0.025, failure_threshold=3)
    bp = compat.backpressure_config(det)
    assert bp["high_water_s"] == 0.05 and bp["failure_threshold"] == 3
    assert compat.backpressure_config(None) is None
    det2 = SimpleNamespace(high_water_s=0.1, low_water_s=0.05, failure_threshold=0)
    assert compat.backpressure_config(det2)["failure_threshold"] is None
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        assert compat.backpressure_config(object()) is None


def test_primary_view_rejects_missing_and_materialize_none():
    assert compat.materialize(SimpleNamespace(materialize=None)) is True

def test_spec_helper_remaining_branches():
    from types import SimpleNamespace
    import warnings
    # job_result with finished_at supported by JobResult but omitted in kwargs.
    @dataclasses.dataclass
    class MainJR:
        job_id: int
        success: bool
        finished_at: float = 0.0
    old_cls, old_jr = compat.JobResult, compat._JR
    try:
        compat.JobResult = MainJR
        compat._JR = {"job_id", "success", "finished_at"}
        r = compat.job_result(job_id=1, success=True)
        assert r.finished_at == 0.0
    finally:
        compat.JobResult, compat._JR = old_cls, old_jr
    # spec_groups: cfg present with no groups and no cache; group missing tokens_per_block.
    spec = SimpleNamespace(config=SimpleNamespace(), tokens_per_chunk=5)
    assert compat.spec_groups(spec) == []
    assert compat.spec_tokens_per_chunk(spec) == 5
    spec_g = SimpleNamespace(config=SimpleNamespace(groups=[SimpleNamespace(tokens_per_block=None)]),
                             tokens_per_chunk=6)
    assert compat.spec_tokens_per_chunk(spec_g) == 6
    # config.cache.tokens_per_hash branch.
    spec_tph = SimpleNamespace(config=SimpleNamespace(cache=SimpleNamespace(tokens_per_hash=7)))
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        assert compat.spec_tokens_per_chunk(spec_tph) == 7
    # cfg.replicated_layout branch.
    spec_r = SimpleNamespace(replicated_layout=None, mla_single_copy=None,
                             config=SimpleNamespace(replicated_layout=True, parallel=SimpleNamespace(tp_size=1)))
    assert compat.spec_mla_single_copy(spec_r) is True


