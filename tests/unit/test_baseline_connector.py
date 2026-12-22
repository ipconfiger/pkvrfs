from types import SimpleNamespace

from kvs3 import registry
from kvs3.baseline import NormalizedObjTier
from kvs3.connector import KvS3OffloadingConnector


def test_normalized_obj_tier_path():
    t = NormalizedObjTier(None, None, base_path="//a///b/")
    assert t._file_mapper.base_path == "a/b"
    t2 = NormalizedObjTier(None, None)
    assert t2._file_mapper.base_path == "kv/model"


def test_connector_may_load_async():
    registry.clear()
    conn = KvS3OffloadingConnector()
    req = SimpleNamespace(block_hashes=[b"abcd"], num_prompt_tokens=100)
    assert conn.may_load_async(req) is False
    class Tier:
        def likely_cold_hit(self, hashes, n):
            return hashes[0] == b"abcd" and n == 100
    registry.set_tier(Tier())
    try:
        assert conn.may_load_async(req) is True
        assert conn.may_load_async(SimpleNamespace(block_hashes=[b"x"], num_prompt_tokens=100)) is False
        registry.set_tier(SimpleNamespace())
        assert conn.may_load_async(req) is False
    finally:
        registry.clear()
