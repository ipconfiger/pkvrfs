from types import SimpleNamespace

from kvs3 import registry
from kvs3.baseline import NormalizedObjTier
from kvs3.connector import KvS3OffloadingConnector


def test_normalized_obj_tier_path():
    t = NormalizedObjTier(None, None, "RustFSKVTier", {}, base_path="//a///b/")
    assert t._file_mapper.base_path == "a/b"
    t2 = NormalizedObjTier(None, None, "RustFSKVTier", {})
    assert t2._file_mapper.base_path == "kv/model"


def test_connector_may_load_async():
    registry.clear()
    conn = KvS3OffloadingConnector(None, None, None)
    req = SimpleNamespace(block_hashes=[b"abcd"], num_prompt_tokens=100)
    assert conn.may_load_async(req) is False
    calls = []
    class Tier:
        def may_load_cold(self, request, cached_tokens_fn):
            calls.append((request, cached_tokens_fn(request)))
            return request.block_hashes[0] == b"abcd"
    class KCM:
        def get_num_cached_tokens(self, request):
            return 64
    conn._kv_cache_manager = KCM()
    registry.set_tier(Tier())
    try:
        assert conn.may_load_async(req) is True
        assert conn.may_load_async(SimpleNamespace(block_hashes=[b"x"])) is False
        assert calls and calls[0][1] == 64
        registry.set_tier(SimpleNamespace())
        assert conn.may_load_async(req) is False
    finally:
        registry.clear()
