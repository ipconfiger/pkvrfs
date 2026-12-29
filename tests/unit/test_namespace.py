import json

import pytest

from kvs3.namespace import Namespace, canonical_json, key_to_kid
from conftest import make_cfg, make_key, make_req_ctx, make_spec


def test_canonical_json_and_key_to_kid():
    assert canonical_json({"b": 1, "a": {"y": [2, 1], "x": "z"}}) == '{"a":{"x":"z","y":[2,1]},"b":1}'
    k = make_key(5, group=3)
    kid = key_to_kid(k)
    assert kid.endswith("-g3")
    assert len(kid.split("-g")[0]) == 64
    with pytest.raises(ValueError):
        key_to_kid(b"ab")


def test_namespace_build_deterministic_and_sensitive(creds_file):
    spec = make_spec()
    cfg = make_cfg(creds_file)
    ns1 = Namespace.build(spec, cfg)
    ns2 = Namespace.build(spec, cfg)
    assert ns1.ns_id == ns2.ns_id
    assert len(ns1.ns_id) == 16
    f = ns1.fields
    assert f["model_fp"] == "a1b2c3d4e5f60718"
    assert f["hash_algo"] == "sha256_cbor"
    assert f["worker_kv_bytes_per_block"] == 64
    assert f["vllm_minor"] == "0.35"
    assert f["tier_fmt"] == 1
    assert f["weights_epoch"] == "static"
    assert f["tenant_partition"] is None
    assert f["kv_cache_layout"] == "direct"
    # Any field change changes ns_id.
    cfg2 = make_cfg(creds_file, namespace={"model_fp": "fedcba9876543210"})
    ns3 = Namespace.build(spec, cfg2)
    assert ns3.ns_id != ns1.ns_id
    # Different spec model or layout changes ns_id.
    spec2 = make_spec(model_name="other")
    assert Namespace.build(spec2, cfg).ns_id != ns1.ns_id
    spec3 = make_spec(kv_cache_layout="canonical")
    assert Namespace.build(spec3, cfg).fields["kv_cache_layout"] == "canonical"
    # Fenced epoch changes weights_epoch and ns_id.
    cfgf = make_cfg(creds_file, namespace={"weights_epoch": "fenced"},
                    features={"fenced_unversioned_unsafe": True})
    nsf0 = Namespace.build(spec, cfgf)
    nsf1 = Namespace.build(spec, cfgf, epoch=2)
    assert nsf0.fields["weights_epoch"] == "fenced"
    assert nsf1.fields["weights_epoch"] == "fenced:2"
    assert nsf0.ns_id != nsf1.ns_id
    # Descriptor and to_json.
    desc = ns1.descriptor("inst-1", "2026-12-20T00:00:00Z")
    assert desc["ns_id"] == ns1.ns_id
    assert desc["fmt"] == 1
    assert desc["created_by"] == "inst-1"
    assert desc["fields"] == ns1.fields
    parsed = json.loads(ns1.to_json())
    assert parsed["ns_id"] == ns1.ns_id
    assert parsed["fields"] == ns1.fields
    # Missing kv_cache_layout uses default; missing block_size_bytes uses cfg.row_bytes.
    class MinimalSpec:
        blocks_per_chunk = 1
        model_name = "minimal"
        kv_cache_groups = []
    cfg_row = make_cfg(creds_file)
    cfg_row.row_bytes = 32
    ns_min = Namespace.build(MinimalSpec(), cfg_row)
    assert ns_min.fields["worker_kv_bytes_per_block"] == 32
    assert ns_min.fields["kv_cache_layout"] == "direct"
    # Optional fenced weights version file is carried into fields.
    cfg_v = make_cfg(creds_file, namespace={"weights_version_file": "/run/kvs3/weights-version"})
    ns_v = Namespace.build(spec, cfg_v)
    assert ns_v.fields["weights_version_file"] == "/run/kvs3/weights-version"


def test_parents_mapping(creds_file):
    cfg = make_cfg(creds_file)
    ns = Namespace.build(make_spec(), cfg)
    k1, k2, k3 = make_key(1), make_key(2), make_key(3)
    ctx = make_req_ctx("r", positions={k1: 4, k2: 8, k3: 12})
    assert ns.parents(ctx, [k3, k1, k2]) == [k2, b"", k1]
    # Keys not in prefix order get empty parent.
    assert ns.parents(ctx, [k2, make_key(9)])[1] == b""
    assert ns.parents(ctx, []) == []
    # Multi-group keys form independent parent chains (no cross-group parent).
    g0a, g0b = make_key(1, group=0), make_key(2, group=0)
    g1a, g1b = make_key(1, group=1), make_key(2, group=1)
    ctx_g = make_req_ctx("rg", positions={g0a: 4, g1a: 4, g0b: 8, g1b: 8})
    assert ns.parents(ctx_g, [g1b, g0b, g0a, g1a]) == [g1a, g0a, b"", b""]
    # Sliding-window/recurrent groups carry no parent dependency.
    cfg_slide = make_cfg(creds_file)
    cfg_slide.sliding_groups = (1,)
    ns_slide = Namespace.build(make_spec(), cfg_slide)
    assert ns_slide.parents(ctx_g, [g1b, g0b]) == [b"", g0a]


def test_namespace_real_vllm_config_fields(creds_file, monkeypatch):
    import sys
    from types import SimpleNamespace
    from conftest import make_cfg, make_spec
    cfg = make_cfg(creds_file)
    spec = make_spec()
    spec.config = SimpleNamespace(worker_kv_bytes_per_block=123, kv_cache_layout="canonical-v2")
    ns = Namespace.build(spec, cfg)
    assert ns.fields["worker_kv_bytes_per_block"] == 123
    assert ns.fields["kv_cache_layout"] == "canonical-v2"
    # vllm.__version__ path.
    import vllm
    monkeypatch.setattr(vllm, "__version__", "1.2.3", raising=False)
    ns2 = Namespace.build(make_spec(), cfg)
    assert ns2.fields["vllm_minor"] == "1.2"
    # ImportError fallback path.
    monkeypatch.setitem(sys.modules, "vllm", None)
    ns3 = Namespace.build(make_spec(), cfg)
    assert ns3.fields["vllm_minor"] == "0.35"
    # Explicit spec.vllm_minor wins.
    spec_v = make_spec()
    spec_v.vllm_minor = "0.99"
    assert Namespace.build(spec_v, cfg).fields["vllm_minor"] == "0.99"
