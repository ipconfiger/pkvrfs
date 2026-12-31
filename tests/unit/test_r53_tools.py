"""EN-22/EN-25/EN-28/EN-19 Python tools and mock contract tests."""
from __future__ import annotations

import json
import logging
import os
import sys
import threading
import time
from pathlib import Path

import pytest

from conftest import tier_cfg_dict, make_job, make_key, make_req_ctx, build_tier
from kvs3 import obslog
from kvs3.tools import describe, logs, probe, serve


# ---------------------------------------------------------------------------
# EN-28 serve / probe
# ---------------------------------------------------------------------------
def test_en28_sweep_and_probe(tmp_path):
    shm = tmp_path / "shm"
    shm.mkdir()
    eid = "host-a"
    stale = shm / f"vllm_offload_{eid}.mmap"
    stale.write_bytes(b"x" * 4096)
    keep = shm / "vllm_offload_other.mmap"
    keep.write_bytes(b"x")
    proc = tmp_path / "proc"
    proc.mkdir()
    freed = serve.sweep_stale_shm(eid, str(shm), str(proc))
    assert freed > 0 and not stale.exists() and keep.exists()
    # A live holder blocks cleanup and raises Busy.
    stale.write_bytes(b"x" * 4096)
    d = proc / "123"
    d.mkdir()
    (d / "maps").write_text(f"7f00-7f01 rw-s 00000000 00:01 {stale}\n")
    with pytest.raises(serve.Busy) as ei:
        serve.sweep_stale_shm(eid, str(shm), str(proc))
    assert ei.value.holders == [123]
    os.unlink(d / "maps")
    (d / "maps").write_text("")
    serve.sweep_stale_shm(eid, str(shm), str(proc))

    # prepare_serve validation and lock behavior.
    env = {"KVS3_ENGINE_ID": "bad id!"}
    code, argv = serve.prepare_serve([], env=env, shm=str(shm),
                                     state_dir=str(tmp_path / "state"),
                                     hold_marker=str(tmp_path / "nohold"))
    assert code == 78 and argv is None
    env = {"KVS3_ENGINE_ID": eid}
    code, argv = serve.prepare_serve(["--port", "8001"], env=env, shm=str(shm),
                                     state_dir=str(tmp_path / "state"))
    assert code == 0 and argv and argv[:2] == ["vllm", "serve"]
    assert "--port" in argv and "8001" in argv
    state = probe.read_state(str(tmp_path / "state"))
    assert state and state["port"] == 8001 and state["engine_id"] == eid
    # Second instance on same engine id is refused with 75.
    code2, _ = serve.prepare_serve([], env=env, shm=str(shm),
                                   state_dir=str(tmp_path / "state2"))
    assert code2 == 75


def test_en28_probe_truth_table_and_drain(tmp_path):
    state_dir = str(tmp_path / "state")
    now = [0.0]
    http_state = {"mode": "ok"}
    calls = {"deep": 0}

    def http_get(url, timeout=2.0):
        if url.endswith("/metrics"):
            if http_state["mode"] == "drain_done":
                return 200, ("vllm:num_requests_running 0\nvllm:num_requests_waiting 0\n"
                             "vllm:kv_offload_rustfs_ready 1\n"
                             "vllm:kv_offload_rustfs_miss_only 0\n")
            if http_state["mode"] == "drain_busy":
                return 200, "vllm:num_requests_running 2\nvllm:num_requests_waiting 1\n"
            return 200, ("vllm:kv_offload_rustfs_ready 1\n"
                         "vllm:kv_offload_rustfs_miss_only 0\n")
        if "/health_generate" in url:
            calls["deep"] += 1
            m = http_state["mode"]
            if m == "deep_ok":
                return 200, "ok"
            if m == "deep_timeout":
                return 503, "probe_timeout"
            if m == "deep_error":
                raise RuntimeError("internal bug")
            return 200, "ok"
        if url.endswith("/health"):
            if http_state["mode"] == "health503":
                return 503, ""
            return 200, "ok"
        return 404, ""

    def now_fn():
        return now[0]

    # Missing state -> unknown (3, C212 CLI contract).
    assert probe.probe_live(state_dir, now_fn=now_fn) == 3
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e",
                            freed=0, now=0.0)
    # Not listening before startup timeout -> live 0.
    assert probe.probe_live(state_dir, now_fn=now_fn, is_listening=lambda p: False,
                            pid_alive=lambda p: True) == 0
    now[0] = 2000.0
    assert probe.probe_live(state_dir, now_fn=now_fn, is_listening=lambda p: False,
                            pid_alive=lambda p: True) == 10
    now[0] = 10.0
    # Ready needs a successful deep probe; health 200 + deep ok -> 0.
    http_state["mode"] = "deep_ok"
    assert probe.probe_ready(state_dir, http_get=http_get) == 0
    # Tier probe uses engine ready/miss_only metrics.
    assert probe.probe_tier(state_dir, http_get=http_get) == 0
    assert probe.probe_ready(state_dir, http_get=lambda u, t=2.0: (503, "")) == 10
    assert probe.probe_ready(state_dir, http_get=lambda u, t=2.0: (_ for _ in ()).throw(RuntimeError())) == 10
    # Draining makes ready false (timeout with advancing clock).
    def sleep_adv(s):
        now[0] += max(float(s), 0.05)
    assert serve.drain(8000, timeout=0.1, state_dir=state_dir, http_get=http_get,
                       sleep_fn=sleep_adv, now_fn=lambda: now[0]) == 10
    assert probe.probe_ready(state_dir, http_get=http_get) == 10

    # Deep timeout: blocked 121 s is still live; >=180 s without any result dies.
    http_state["mode"] = "deep_timeout"
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e",
                            freed=0, now=0.0)
    now[0] = 0.0
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 0
    now[0] = 121.0
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 0
    now[0] = 181.0
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 10
    # Successful deep probe resets timeout.
    http_state["mode"] = "deep_ok"
    now[0] = 250.0
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 0
    st = probe.read_state(state_dir)
    assert st["deep_first_timeout_at"] is None
    # Internal probe exception returns unknown (3, not 10).
    http_state["mode"] = "deep_error"
    st["last_probe_at"] = None
    probe.write_state(state_dir, st)
    now[0] = 300.0
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 3
    # 503 /health is dead.
    http_state["mode"] = "health503"
    assert probe.probe_live(state_dir, now_fn=now_fn, http_get=http_get,
                            is_listening=lambda p: True, pid_alive=lambda p: True) == 10
    # Drain completes once running/waiting both hit zero.
    http_state["mode"] = "drain_done"
    assert serve.drain(8000, timeout=1.0, state_dir=state_dir, http_get=http_get,
                       sleep_fn=sleep_adv, now_fn=lambda: now[0]) == 0
    # CLI dispatch.
    assert probe.main(["tier", "--state-dir", state_dir],
                      http_get=http_get) == 0


def _full_vllm_config(creds_file: str) -> dict:
    cfg = {
        "kv_connector": "OffloadingConnector",
        "kv_role": "kv_both",
        "kv_load_failure_policy": "recompute",
        "kv_connector_extra_config": {
            "spec_name": "TieringOffloadingSpec",
            "cpu_bytes_to_use": 4096,
            "secondary_tiers": [tier_cfg_dict(creds_file)],
        },
    }
    cfg["kv_connector_extra_config"]["secondary_tiers"][0]["instance_id"] = ""
    return cfg


def test_en28_prepare_serve_full_vllm_config_injects_identity(tmp_path, creds_file):
    full = _full_vllm_config(creds_file)
    cfgp = tmp_path / "vllm-config.json"
    cfgp.write_text(json.dumps(full), encoding="utf-8")
    shm = tmp_path / "shm"
    shm.mkdir()
    state_dir = tmp_path / "state"
    env = {
        "KVS3_ENGINE_ID": "eng-c198",
        "KVS3_VLLM_CONFIG": str(cfgp),
        "KVS3_VLLM_BIN": "/opt/fake/vllm",
    }
    code, argv = serve.prepare_serve(
        ["--port", "8012"], env=env, shm=str(shm), state_dir=str(state_dir))
    assert code == 0 and argv
    assert argv[0] == "/opt/fake/vllm" and argv[1] == "serve"
    i = argv.index("--kv-transfer-config")
    payload = json.loads(argv[i + 1])
    assert payload["engine_id"] == "eng-c198"
    assert payload["kv_connector_extra_config"]["secondary_tiers"][0]["instance_id"] == "eng-c198"
    assert "--enable-prefix-caching" in argv
    assert argv[argv.index("--prefix-caching-hash-algo") + 1] == "sha256_cbor"
    assert "--port" in argv and argv[argv.index("--port") + 1] == "8012"
    state = probe.read_state(str(state_dir))
    assert state and state["port"] == 8012
    assert state["tier_ready"] is False
    # Existing explicit vLLM flags are not duplicated.
    shm2 = tmp_path / "shm2"
    shm2.mkdir()
    env2 = dict(env, KVS3_ENGINE_ID="eng-c198-b")
    code2, argv2 = serve.prepare_serve(
        ["--port", "8013", "--kv-transfer-config", "{}", "--enable-prefix-caching",
         "--prefix-caching-hash-algo", "sha256_cbor"],
        env=env2, shm=str(shm2), state_dir=str(tmp_path / "state2"))
    assert code2 == 0 and argv2
    assert argv2.count("--enable-prefix-caching") == 1
    assert argv2.count("--prefix-caching-hash-algo") == 1
    assert argv2.count("--kv-transfer-config") == 1
    # Invalid config returns 78 and releases the engine lock for a retry.
    badp = tmp_path / "bad.json"
    badp.write_text(json.dumps({"kv_connector_extra_config": {
        "secondary_tiers": [{"type": "RustFSKVTier"}]}}), encoding="utf-8")
    shm3 = tmp_path / "shm3"
    shm3.mkdir()
    bad_env = {"KVS3_ENGINE_ID": "eng-retry", "KVS3_VLLM_CONFIG": str(badp)}
    code3, argv3 = serve.prepare_serve(
        [], env=bad_env, shm=str(shm3), state_dir=str(tmp_path / "state3"))
    assert code3 == 78 and argv3 is None
    good_env = {"KVS3_ENGINE_ID": "eng-retry", "KVS3_VLLM_CONFIG": str(cfgp)}
    code4, argv4 = serve.prepare_serve(
        [], env=good_env, shm=str(shm3), state_dir=str(tmp_path / "state3"))
    assert code4 == 0 and argv4


def test_en28_rootfs_serve_wrapper_matches_package(tmp_path, creds_file, monkeypatch):
    import importlib.machinery
    import importlib.util
    root = Path(__file__).resolve().parents[2]
    script = root / "deploy" / "docker" / "rootfs" / "opt" / "kvs3" / "bin" / "kvs3-serve"
    spec = importlib.util.spec_from_loader(
        "rootfs_kvs3_serve", importlib.machinery.SourceFileLoader("rootfs_kvs3_serve", str(script)))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    cfgp = tmp_path / "vllm-config.json"
    cfgp.write_text(json.dumps(_full_vllm_config(creds_file)), encoding="utf-8")
    monkeypatch.setenv("KVS3_VLLM_CONFIG", str(cfgp))
    monkeypatch.setenv("KVS3_ENGINE_ID", "eng-rootfs")
    monkeypatch.delenv("KVS3_CONFIG_FILE", raising=False)
    args = mod.rewrite_args(["--port", "8125"])
    i = args.index("--kv-transfer-config")
    payload = json.loads(args[i + 1])
    assert payload["engine_id"] == "eng-rootfs"
    assert payload["kv_connector_extra_config"]["secondary_tiers"][0]["instance_id"] == "eng-rootfs"
    assert "--enable-prefix-caching" in args
    assert mod.parse_port(args) == 8125


def test_probe_tier_updates_state_and_fallback(tmp_path):
    state_dir = str(tmp_path / "state")
    serve.write_serve_state(state_dir, pid=os.getpid(), port=8000, engine_id="e",
                            freed=0, now=0.0)
    def http_ok(url, timeout=2.0):
        return 200, "vllm:kv_offload_rustfs_ready 1\nvllm:kv_offload_rustfs_miss_only 0\n"
    assert probe.probe_tier(state_dir, http_get=http_ok) == 0
    assert probe.read_state(state_dir)["tier_ready"] is True
    def http_bad(url, timeout=2.0):
        raise RuntimeError("metrics down")
    assert probe.probe_tier(state_dir, http_get=http_bad) == 0  # state fallback
    assert probe.probe_tier(str(tmp_path / "missing"), http_get=http_bad) == 3
    def http_not_ready(url, timeout=2.0):
        return 200, "vllm:kv_offload_rustfs_ready 0\nvllm:kv_offload_rustfs_miss_only 0\n"
    assert probe.probe_tier(state_dir, http_get=http_not_ready) == 10
    assert probe.read_state(state_dir)["tier_ready"] is False


def test_drain_optional_port_and_state_update(tmp_path):
    state_dir = tmp_path / "state"
    serve.write_serve_state(str(state_dir), pid=os.getpid(), port=8111,
                            engine_id="e", freed=0, now=0.0)
    calls = []
    def http_done(url, timeout=2.0):
        calls.append(url)
        return 200, "vllm:num_requests_running 0\nvllm:num_requests_waiting 0\n"
    rc = serve.drain(timeout=0.1, state_dir=str(state_dir), http_get=http_done)
    assert rc == 0 and calls and calls[0].startswith("http://127.0.0.1:8111/")
    st = probe.read_state(str(state_dir))
    assert st["draining"] is True and st["tier_ready"] is False
    assert serve.resolve_port(None, state_dir=str(tmp_path / "none"),
                              env={"VLLM_PORT": "9123"}) == 9123
    assert serve.resolve_port(None, state_dir=str(tmp_path / "none"), env={}) == 8000
    serve.write_serve_state(str(state_dir), pid=os.getpid(), port=8111,
                            engine_id="e", freed=0, now=0.0)
    calls.clear()
    assert serve.main(["drain", "--timeout", "0.1", "--state-dir", str(state_dir)],
                      http_get=http_done) == 0
    assert calls and "8111" in calls[0]
    assert probe.read_state(str(state_dir))["draining"] is True


# ---------------------------------------------------------------------------
# EN-25 describe
# ---------------------------------------------------------------------------
def test_en25_describe_outputs_keyspace_and_metadata(capsys):
    data = describe.describe()
    for key in ("config", "features", "metrics", "log_events", "exit_codes", "keyspace"):
        assert key in data
    paths = {e["path"] for e in data["config"]}
    assert "io.max_inflight_reads" in paths and "read_policy.gamma" in paths
    assert any(m["name"] == "lookup_decisions_total" for m in data["metrics"])
    assert "load_done" in data["log_events"]
    ks = data["keyspace"]
    assert ks["ports"]["kvcat"] == 7070
    ids = {f["id"] for f in ks["families"]}
    assert {"row", "lease", "rules"} <= ids
    assert describe.main(["--pretty"]) == 0
    out = json.loads(capsys.readouterr().out)
    assert out["schema"] == 1
    missing = describe.main(["--keyspace", "/nonexistent/keyspace.toml"])
    assert missing == 2


# ---------------------------------------------------------------------------
# EN-22 obslog / logs
# ---------------------------------------------------------------------------
def test_en22_obslog_bridge_fields_filter_and_limiter(monkeypatch, tmp_path, capsys):
    rid = "chatcmpl-00000000000000000000000000000000-deadbeef"
    r16 = obslog.req16(rid)
    assert len(r16) == 16 and r16 == obslog.req16(rid)
    pass
    kv = obslog.filter_kv("config_note", {
        "kind": "clamped", "path": "x", "bogus": "drop",
        "detail": "a" + chr(10) + "bbbb" + "x" * 100,
    })
    assert kv["kind"] == "clamped" and "bogus" not in kv
    assert chr(10) not in kv["detail"] and len(kv["detail"]) <= 64
    assert len(obslog.filter_kv("tier_layout", {f"k{i}": i for i in range(20)})) <= 12

    # Native bridge receives event/level/msg/req16/kv and swallows exceptions.
    sent = []
    class Native:
        @staticmethod
        def log_event(event, level, **kw):
            sent.append((event, level, kw))
    import kvs3
    monkeypatch.setattr(kvs3, "_native", Native, raising=False)
    handler = obslog.ObsLogHandler()
    rec = logging.LogRecord("kvs3.tier", logging.INFO, __file__, 1,
                            "tier message", (), None)
    rec.event = "tier_layout"
    rec.req16 = r16
    rec.kv = {"tokens_per_chunk": 64, "bogus": 1}
    handler.emit(rec)
    assert sent and sent[0][0] == "tier_layout"
    assert sent[0][2]["req16"] == r16
    assert sent[0][2]["kv"] == {"tokens_per_chunk": 64}
    # Handler exceptions are swallowed.
    class Bad:
        @staticmethod
        def log_event(*a, **k):
            raise RuntimeError("boom")
    monkeypatch.setattr(kvs3, "_native", Bad, raising=False)
    handler.emit(rec)

    # Fallback text + per-event/endpoint modulo limiter.
    limiter = obslog.ModuloLimiter(1.0)
    assert limiter.admit("x", 0, now=0.0) == 0
    assert limiter.admit("x", 0, now=0.5) is None
    assert limiter.pending("x", 0) == 1
    assert limiter.admit("x", 0, now=1.1) == 1
    assert limiter.admit("x", 1, now=1.2) == 0
    fb = obslog.ObsLogHandler(fallback=True, limiter=obslog.ModuloLimiter(1.0))
    monkeypatch.setattr(kvs3, "_native", object(), raising=False)
    fb.emit(rec)
    fb.emit(rec)
    captured = capsys.readouterr().err.strip().splitlines()
    assert len(captured) == 1
    line = json.loads(captured[0])
    assert line["event"] == "tier_layout" and line["req16"] == r16

    # kvs3 logs filters JSON lines by req16 computed from request id.
    lines = [
        json.dumps({"event": "load_done", "req16": r16, "msg": "a"}),
        json.dumps({"event": "load_done", "req16": "other", "msg": "b"}),
        "not json",
    ]
    filtered = list(logs.filter_lines(lines, req=rid))
    assert len(filtered) == 1 and '"a"' in filtered[0]
    p = tmp_path / "in.log"
    p.write_text("\n".join(lines) + "\n")
    out_path = tmp_path / "out.log"
    with open(out_path, "w", encoding="utf-8") as out:
        assert logs.main(["--req", rid, "--file", str(p)], stdout=out) == 0
    assert "a" in out_path.read_text() and "b" not in out_path.read_text()

    # install_logging sets propagate=False when native log_event exists.
    lgs = [logging.getLogger("kvs3")] + [logging.getLogger(n) for n in
                                         ("kvs3.tier", "kvs3.weights", "kvs3.compat")]
    old = [(lg, lg.propagate, list(lg.handlers)) for lg in lgs]
    try:
        monkeypatch.setattr(kvs3, "_native", Native, raising=False)
        obslog.install_logging()
        assert all(lg.propagate is False for lg in lgs)
    finally:
        for lg, prop, hs in old:
            lg.propagate = prop
            lg.handlers = hs


# ---------------------------------------------------------------------------
# EN-19 mock snapshot + semantics
# ---------------------------------------------------------------------------
def test_en19_mock_matches_vllm_snapshot():
    import importlib.util
    root = Path(__file__).resolve().parents[2]
    spec = importlib.util.spec_from_file_location("vllm_symbols", root / "ci" / "vllm_symbols.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    snap = json.loads((root / "tests" / "vllm_contract" / "symbols" /
                       "vllm-0.35.0.json").read_text(encoding="utf-8"))["symbols"]
    for name in (
        "vllm.v1.kv_offload.tiering.base.ReqContext",
        "vllm.v1.kv_offload.tiering.base.JobResult",
        "vllm.v1.kv_offload.base.OffloadingEvent",
        "vllm.v1.kv_offload.tiering.base.SecondaryTierRequestContext",
        "vllm.v1.kv_offload.base.LookupResult",
        "vllm.distributed.kv_transfer.kv_connector.v1.offloading.metrics.OffloadingConnectorStats",
        "vllm.v1.kv_offload.tiering.base.SecondaryTierManager",
    ):
        assert mod.describe_symbol(name) == snap[name], name


def test_en19_reset_release_and_events_semantics(monkeypatch, creds_file):
    from vllm.v1.kv_offload.tiering.base import Completion
    tier, eng, _ = build_tier(monkeypatch, creds_file)
    k1, k2 = make_key(1), make_key(2)
    ctx = make_req_ctx("reset-req", positions={k1: 4, k2: 8})
    tier.on_new_request(ctx)
    tier.submit_load(make_job(1, [k1, k2], ctx=ctx))
    # Reset with in-flight jobs does not assert and clears deferred events.
    tier.drain_jobs()
    assert tier._rel == {}
    # Deferred release token reported before completion finally sets event.
    tier.submit_load(make_job(2, [k1, k2], ctx=ctx))
    eng.polled.append(Completion(2, [True, False], bytes=64, seconds=0.1,
                                 release_token=9))
    eng.released.append(9)
    done = tier.get_finished_jobs()
    assert done and done[0].success is False
    assert tier._rel == {}
    # Events: successful written row emits; existing-only skipped emits nothing.
    tier._events = []
    ctx_s = make_req_ctx("ev-req", positions={k1: 4, k2: 8},
                         kv_transfer_params={"kvs3": {"class": "shared"}},
                         num_prompt_tokens=20)
    tier.on_new_request(ctx_s)
    eng.present = set()
    tier.submit_store(make_job(3, [k1], ctx=ctx_s))
    eng.polled.append(Completion(3, [True], bytes=64, seconds=0.1, failures=(0,)))
    tier.get_finished_jobs()
    events = tier.take_events()
    assert len(events) == 1 and events[0].keys == [k1]
def test_en30_legal_and_pyproject():
    import tomllib
    from pathlib import Path
    root = Path(__file__).resolve().parents[2]
    lic = (root / "LICENSE").read_text(encoding="utf-8")
    assert "Apache License" in lic and "Version 2.0" in lic
    notice = (root / "NOTICE").read_text(encoding="utf-8")
    assert notice.startswith("kvs3 third-party notices")
    assert "kvs3-engine 0.1.0: Apache-2.0" in notice
    cl = (root / "CHANGELOG.md").read_text(encoding="utf-8")
    for needle in ("默认值翻转", "新开关", "格式与协议", "升级次序", "可回退", "已知问题"):
        assert needle in cl
    py = tomllib.loads((root / "pyproject.toml").read_text(encoding="utf-8"))
    proj = py["project"]
    assert "version" not in proj and proj["dynamic"] == ["version"]
    assert "Apache-2.0" in str(proj.get("license"))
    assert any("Apache" in c for c in proj.get("classifiers", []))



def test_c203_hold_marker_compat_and_entrypoint_default(tmp_path, capsys, monkeypatch):
    shm = tmp_path / "shm"
    shm.mkdir()
    stale = shm / "vllm_offload_old.mmap"
    stale.write_bytes(b"x")
    marker = tmp_path / "hold"
    marker.write_text("1", encoding="utf-8")
    # Invalid/absent engine id with hold marker: warn, random valid id, no cleanup.
    for env in ({"KVS3_ENGINE_ID": "bad id!"}, {}):
        code, argv = serve.prepare_serve(
            ["--port", "8001"], env=env, shm=str(shm),
            state_dir=str(tmp_path / "st"), hold_marker=str(marker))
        err = capsys.readouterr().err
        assert code == 0 and argv
        assert "hold compatibility" in err
        state = probe.read_state(str(tmp_path / "st"))
        assert serve.ENGINE_ID_RE.match(state["engine_id"])
        assert stale.exists()  # cleanup skipped in hold compatibility mode
    # Without the marker an invalid id still returns 78.
    code2, argv2 = serve.prepare_serve(
        [], env={"KVS3_ENGINE_ID": "bad id!"}, shm=str(shm),
        state_dir=str(tmp_path / "st2"), hold_marker=str(tmp_path / "nohold"))
    assert code2 == 78 and argv2 is None
    # Default command in the rootfs entrypoint is serve, not hold.
    root = Path(__file__).resolve().parents[2]
    entry = (root / "deploy" / "docker" / "rootfs" / "usr" / "local" / "bin"
             / "kvs3-entrypoint").read_text(encoding="utf-8")
    assert "set -- serve" in entry and "set -- hold" not in entry


def test_c203_rootfs_kvs3_hold_writes_and_removes_marker(tmp_path):
    import signal
    import subprocess
    import time
    root = Path(__file__).resolve().parents[2]
    kvs3 = str(root / "deploy" / "docker" / "rootfs" / "usr" / "local" / "bin" / "kvs3")
    state_dir = tmp_path / "run"
    env = dict(os.environ, KVS3_SERVE_STATE_DIR=str(state_dir))
    # A sibling process that is not a descendant of "kvs3 hold" must survive
    # termination: a host-side hold must never broadcast SIGTERM to unrelated
    # processes (incident 2026-12-30 killed the whole desktop session).
    sentinel = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    proc = subprocess.Popen([sys.executable, kvs3, "hold"], env=env)
    marker = state_dir / "hold"
    try:
        deadline = time.time() + 3.0
        while not marker.exists() and time.time() < deadline:
            time.sleep(0.02)
        assert marker.exists()
    finally:
        proc.send_signal(signal.SIGTERM)
        rc = proc.wait(timeout=5.0)
    try:
        assert rc == 0
        assert not marker.exists()
        assert sentinel.poll() is None, "hold signalled unrelated sibling process"
    finally:
        sentinel.terminate()
        sentinel.wait(timeout=5.0)

