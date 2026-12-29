"""EN-19 semantic release/reset cases (deferred release tokens)."""
from __future__ import annotations

from types import SimpleNamespace

import driver as drv


class ReleasedProxy(drv.EngineProxy):
    def __init__(self, inner):
        super().__init__(inner)
        self.tokens = []

    def released_tokens(self):
        out, self.tokens = self.tokens, []
        return out


def test_release_a_event_set_when_token_reported(env, engine_kind):
    handles = {}

    def wrap(inner):
        proxy = ReleasedProxy(inner)
        handles["proxy"] = proxy
        return proxy

    d = env.make_driver(instance_id="release-a", engine_wrap=wrap)
    tier = d.tier
    ev = tier._release_event(SimpleNamespace(release_token=4242))
    assert ev is not None and not ev.is_set()
    handles["proxy"].tokens.append(4242)
    tier.get_finished_jobs()
    assert ev.is_set(), "release token from engine must set deferred event"
    assert 4242 not in tier._rel


def test_release_b_unreleased_token_survives_other_completions(env, engine_kind):
    handles = {}

    def wrap(inner):
        proxy = ReleasedProxy(inner)
        handles["proxy"] = proxy
        return proxy

    d = env.make_driver(instance_id="release-b", engine_wrap=wrap)
    tier = d.tier
    ev = tier._release_event(SimpleNamespace(release_token=99))
    handles["proxy"].tokens.append(100)
    tier.get_finished_jobs()
    assert not ev.is_set() and 99 in tier._rel
    handles["proxy"].tokens.append(99)
    tier.get_finished_jobs()
    assert ev.is_set()
