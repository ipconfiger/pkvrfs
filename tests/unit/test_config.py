import json
import os
import stat

import pytest

from kvs3.config import ConfigError, TierConfig, load_credentials, parse_cpu_list
from conftest import make_cfg, tier_cfg_dict


def test_defaults_and_to_json(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    data = json.loads(cfg.to_json())
    # EN-26: to_json contains only engine/both keys, derived values and features.
    assert "type" not in data and "backpressure" not in data
    assert data["io"]["threads"] == 10
    assert data["io"]["segment_max_chunks"] == 0
    assert data["io"]["segment_max_bytes"] == 268435456
    assert data["io"]["segment_gap_max_rows"] == 4
    assert cfg.io.segment_max_chunks == 0
    assert cfg.io.segment_max_bytes == 268435456
    assert cfg.io.segment_gap_max_rows == 4
    assert data["read_policy"]["prefill_cost"]["a_s_per_tok"] == 5e-5
    assert "prefetch_window" not in data["read_policy"]
    assert cfg.read_policy.prefetch_window == 0
    assert cfg.deadline_cap_s == 20.0
    assert data["tokens_per_chunk"] == 0
    assert data["write_policy"]["allow_unclaimed_writes"] is False
    assert "backpressure" not in data
    assert cfg.backpressure.failure_threshold is None
    assert data["namespace"]["weights_version_file"] is None
    # Optional native keys default.
    d = tier_cfg_dict(creds_file)
    for k in ["type", "module_path", "locality", "access_mode", "enable_kv_events", "region", "startup_probe"]:
        d.pop(k, None)
    d["namespace"].pop("weights_epoch")
    d["namespace"].pop("tenant_partition")
    d.pop("io")
    d.pop("breaker")
    d.pop("read_policy")
    d["read_policy"] = {"prefill_cost": {"a_s_per_tok": 1.0, "b_s_per_tok2": 2.0}}
    d.pop("write_policy")
    cfg2 = TierConfig.parse(d)
    assert cfg2.locality == "REMOTE"
    assert cfg2.access_mode == "readwrite"
    assert cfg2.enable_kv_events is False
    assert cfg2.region == "us-east-1"
    assert cfg2.startup_probe == "warn"
    assert cfg2.namespace.weights_epoch == "static"
    assert cfg2.namespace.tenant_partition is None
    assert cfg2.read_policy.mode == "ttft"
    assert cfg2.read_policy.prefetch_window == 0


def test_io_segment_config_fields(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.io.segment_max_chunks == 0
    assert cfg.io.segment_max_bytes == 268435456
    assert cfg.io.segment_gap_max_rows == 4
    data = json.loads(cfg.to_json())
    assert data["io"]["segment_max_chunks"] == 0
    assert data["io"]["segment_max_bytes"] == 268435456
    assert data["io"]["segment_gap_max_rows"] == 4
    # Explicit values (including 0 for bytes/gap) round-trip through to_json.
    cfg2 = TierConfig.parse(tier_cfg_dict(
        creds_file,
        io={"segment_max_chunks": 8, "segment_max_bytes": 1048576, "segment_gap_max_rows": 0},
        features={"segment_v1_unsafe": True},
    ))
    assert cfg2.io.segment_max_chunks == 8
    assert cfg2.io.segment_max_bytes == 1048576
    assert cfg2.io.segment_gap_max_rows == 0
    data2 = json.loads(cfg2.to_json())
    assert data2["io"]["segment_max_chunks"] == 8
    assert data2["io"]["segment_max_bytes"] == 1048576
    assert data2["io"]["segment_gap_max_rows"] == 0
    # zero_is_default: Python normalizes 0 to the schema default before the
    # engine sees it (EN-26 parity).
    cfg3 = TierConfig.parse(tier_cfg_dict(creds_file, io={"segment_max_bytes": 0}))
    assert cfg3.io.segment_max_bytes == 268435456
    assert json.loads(cfg3.to_json())["io"]["segment_max_bytes"] == 268435456
    # Invalid types and negative values are rejected for every field.
    for key in ("segment_max_chunks", "segment_max_bytes", "segment_gap_max_rows"):
        for bad in (-1, True, 1.5, "4", None):
            d = tier_cfg_dict(creds_file)
            d["io"][key] = bad
            with pytest.raises(ConfigError) as ei:
                TierConfig.parse(d)
            assert f"io.{key}" in str(ei.value)


def test_read_policy_prefetch_window(creds_file):
    c = TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"prefetch_window": 0}))
    assert c.read_policy.prefetch_window == 0
    assert "prefetch_window" not in json.loads(c.to_json())["read_policy"]
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(tier_cfg_dict(creds_file, read_policy={"prefetch_window": 4}))
    assert "removed" in str(ei.value) or "prefetch_window" in str(ei.value)
    for bad in (-1, True, "4", 1.5, None):
        d = tier_cfg_dict(creds_file, read_policy={"prefetch_window": bad})
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert "prefetch_window" in str(ei.value)


def test_credentials_env_and_file(creds_file, monkeypatch):
    cfg = make_cfg(creds_file)
    creds = load_credentials(cfg)
    assert creds["access_key_id"] == "ak"
    # Environment fallback when no credentials_file.
    monkeypatch.setenv("AWS_ACCESS_KEY_ID", "envak")
    monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "envsk")
    monkeypatch.setenv("AWS_SESSION_TOKEN", "tok")
    d = tier_cfg_dict(creds_file)
    d["credentials_file"] = None
    cfg2 = TierConfig.parse(d)
    c2 = load_credentials(cfg2)
    assert c2 == {"access_key_id": "envak", "secret_access_key": "envsk", "session_token": "tok"}
    monkeypatch.delenv("AWS_ACCESS_KEY_ID")
    monkeypatch.delenv("AWS_SECRET_ACCESS_KEY")
    d2 = tier_cfg_dict(creds_file)
    d2["credentials_file"] = None
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)
    # load_credentials with no file and no env raises.
    d3 = tier_cfg_dict(creds_file)
    d3["credentials_file"] = None
    cfg3 = TierConfig.parse(d3, require_credentials_file=False)
    with pytest.raises(ConfigError):
        load_credentials(cfg3)
    # Empty env vars still fail parse.
    monkeypatch.setenv("AWS_ACCESS_KEY_ID", "")
    monkeypatch.setenv("AWS_SECRET_ACCESS_KEY", "")
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)


def test_credentials_file_validation(creds_file, tmp_path):
    # bad permissions
    p = tmp_path / "badperm.json"
    p.write_text("{}")
    os.chmod(p, 0o644)
    d = tier_cfg_dict(creds_file)
    d["credentials_file"] = str(p)
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "0600" in str(ei.value)
    # directory instead of file
    d["credentials_file"] = str(tmp_path)
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "regular file" in str(ei.value)
    # missing file
    d["credentials_file"] = str(tmp_path / "missing.json")
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "cannot stat" in str(ei.value)
    # non-empty string requirement
    d["credentials_file"] = ""
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    # owner mismatch branch simulated via monkeypatch
    import kvs3.config as cfgmod
    monkeypatch_uid = os.geteuid() + 1
    orig = cfgmod.os.geteuid
    try:
        cfgmod.os.geteuid = lambda: monkeypatch_uid
        d = tier_cfg_dict(creds_file)
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert "owned" in str(ei.value)
    finally:
        cfgmod.os.geteuid = orig


def test_unknown_keys_top_and_nested(creds_file):
    d = tier_cfg_dict(creds_file)
    d["bogus"] = 1
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "unknown key" in str(ei.value) and "got 1" in str(ei.value)
    for section in ["backpressure", "namespace", "io", "breaker", "read_policy", "write_policy"]:
        d = tier_cfg_dict(creds_file)
        d[section]["zzz"] = 1
        with pytest.raises(ConfigError):
            TierConfig.parse(d)
    d = tier_cfg_dict(creds_file)
    d["read_policy"]["prefill_cost"]["zzz"] = 1
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    with pytest.raises(ConfigError):
        TierConfig.parse([])
    for section in ["backpressure", "namespace", "io", "breaker", "read_policy", "write_policy"]:
        d = tier_cfg_dict(creds_file)
        d[section] = []
        with pytest.raises(ConfigError):
            TierConfig.parse(d)


def test_required_sections_and_enums(creds_file):
    cases = []
    def case(mut):
        d = tier_cfg_dict(creds_file)
        mut(d)
        cases.append(d)
    case(lambda d: d.pop("backpressure"))
    case(lambda d: d.pop("namespace"))
    case(lambda d: d.pop("namespace")["model_fp"] if False else d["namespace"].pop("model_fp"))
    case(lambda d: d["namespace"].pop("hash_algo"))
    case(lambda d: d["read_policy"].pop("prefill_cost"))
    case(lambda d: d["read_policy"]["prefill_cost"].pop("a_s_per_tok"))
    case(lambda d: d["read_policy"]["prefill_cost"].pop("b_s_per_tok2"))
    case(lambda d: d["backpressure"].pop("high_water_s"))
    for d in cases:
        with pytest.raises(ConfigError):
            TierConfig.parse(d)
    bad_values = [
        ("type", "Other"), ("module_path", "x"), ("locality", "MARS"), ("access_mode", "rw"),
        ("enable_kv_events", "yes"), ("startup_probe", "maybe"),
        ("endpoints", []), ("endpoints", ["ftp://x"]), ("endpoints", ["http://x/path"]), ("endpoints", [5]),
        ("bucket", "AB"), ("bucket", "a"), ("bucket", "-abc"), ("bucket", 5), ("region", ""), ("region", 5),
        ("catalog_url", "http://host/path"), ("catalog_url", "ftp://h:1"), ("catalog_url", "http://h"),
        ("credentials_file", 5),
    ]
    for k, v in bad_values:
        d = tier_cfg_dict(creds_file)
        d[k] = v
        with pytest.raises(ConfigError):
            TierConfig.parse(d)
    for section, key, val in [
        ("backpressure", "backpressure_cls", "X"), ("backpressure", "policy_cls", "X"),
        ("backpressure", "high_water_s", 0), ("backpressure", "high_water_s", "x"),
        ("backpressure", "low_water_s", 0.1), ("backpressure", "failure_threshold", 0),
        ("backpressure", "failure_threshold", True),
        ("namespace", "model_fp", "zzzz"), ("namespace", "model_fp", 5),
        ("namespace", "hash_algo", "sha256"), ("namespace", "weights_epoch", "x"),
        ("namespace", "tenant_partition", 5),
        ("namespace", "weights_version_file", ""), ("namespace", "weights_version_file", 5),
        ("io", "threads", 0), ("io", "threads", 65), ("io", "threads", True), ("io", "threads", "x"),
        ("io", "cpu_list", 5), ("io", "connections", 0), ("io", "connections", 5000),
        ("io", "max_inflight_reads", 0), ("io", "max_inflight_reads", 257),
        ("io", "max_inflight_puts", 0),
        ("io", "get_timeout_ms", 99), ("io", "put_timeout_ms", 120001),
        ("io", "link_bytes_per_s", 0), ("io", "fleet_size", 0),
        ("breaker", "error_rate", 1.1), ("breaker", "error_rate", "x"),
        ("breaker", "p99_s", 0), ("breaker", "open_s", 0),
        ("read_policy", "mode", "x"), ("read_policy", "gamma", 0.5), ("read_policy", "gamma", "x"),
        ("read_policy", "min_load_tokens", -1), ("read_policy", "deadline_beta", 0),
        ("read_policy", "deadline_floor_ms", -1), ("read_policy", "deadline_cap_ms", 0),
        ("read_policy", "deadline_cap_ms", 50001), ("read_policy", "deadline_floor_ms", 30000),
        ("read_policy", "ttft_budget_s", 0), ("read_policy", "t_fixed_s", -1),
        ("read_policy", "h2d_bytes_per_s_per_gpu", 0),
        ("read_policy", "prefill_cost", {"a_s_per_tok": -1, "b_s_per_tok2": 0}),
        ("read_policy", "prefill_cost", {"a_s_per_tok": 1, "b_s_per_tok2": -1}),
        ("write_policy", "admission", "x"), ("write_policy", "min_store_prompt_tokens", -1),
        ("write_policy", "frontier_window_tokens", -1), ("write_policy", "session_decode_blocks", 1),
        ("write_policy", "prefix_closed", "yes"), ("write_policy", "static_rate_bytes_s", 0),
        ("write_policy", "max_pending_bytes", -1),
        ("write_policy", "max_pending_bytes", True),
        ("write_policy", "allow_unclaimed_writes", "yes"),
    ]:
        d = tier_cfg_dict(creds_file)
        d[section][key] = val
        with pytest.raises(ConfigError):
            TierConfig.parse(d)
    for k, v in [("trust_client_hints", "bogus"), ("gateway_hmac_key_file", ""),
                 ("gateway_hmac_key_file", 5), ("allow_hybrid", "yes"),
                 ("instance_id", 5), ("mac_key_file", ""), ("mac_key_file", 5)]:
        d = tier_cfg_dict(creds_file)
        d[k] = v
        with pytest.raises(ConfigError):
            TierConfig.parse(d)


def test_inflight_puts_fleet_rule_and_deadline_floor_cap(creds_file):
    d = tier_cfg_dict(creds_file)
    d["io"]["fleet_size"] = 10
    d["io"]["max_inflight_puts"] = 3
    c = TierConfig.parse(d)
    assert c.io.max_inflight_puts == 2
    assert any(n.kind == "clamped" and n.path == "io.max_inflight_puts" for n in c.notes)
    d = tier_cfg_dict(creds_file)
    d["io"]["fleet_size"] = 10
    d["io"]["max_inflight_puts"] = 2
    c2 = TierConfig.parse(d)
    assert c2.io.max_inflight_puts == 2
    d = tier_cfg_dict(creds_file)
    d["io"]["fleet_size"] = 100
    d["io"]["max_inflight_puts"] = 3
    c3 = TierConfig.parse(d)
    assert c3.io.max_inflight_puts == 1
    assert any(n.path == "io.max_inflight_puts" for n in c3.notes)
    d = tier_cfg_dict(creds_file)
    d["io"]["fleet_size"] = 1
    d["io"]["max_inflight_puts"] = 29
    c4 = TierConfig.parse(d)
    assert c4.io.max_inflight_puts == 28
    d = tier_cfg_dict(creds_file)
    d["read_policy"]["deadline_cap_ms"] = 50000
    d["read_policy"]["deadline_floor_ms"] = 400
    TierConfig.parse(d)


def test_cpu_list_parsing_and_validation(creds_file):
    assert parse_cpu_list("32-41") == list(range(32, 42))
    assert parse_cpu_list("0-2,2,5") == [0, 1, 2, 5]
    assert parse_cpu_list(" 7 ") == [7]
    for bad in ["", "  ", "1-", "-1", "5-1", "a", "1,,2", "1-2-3"]:
        with pytest.raises(ConfigError):
            parse_cpu_list(bad)
    d = tier_cfg_dict(creds_file)
    d["io"]["cpu_list"] = "0-4"
    d["io"]["threads"] = 5
    TierConfig.parse(d)
    d["io"]["threads"] = 6
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "at least io.threads" in str(ei.value)
    d["io"]["cpu_list"] = "bad"
    d["io"]["threads"] = 1
    with pytest.raises(ConfigError):
        TierConfig.parse(d)
    # Good optional settings exercise write/read modes.
    d = tier_cfg_dict(creds_file, access_mode="read", enable_kv_events=True,
                      read_policy={"mode": "throughput"},
                      write_policy={"admission": "always", "session_decode_blocks": True,
                                    "prefix_closed": False},
                      features={"fenced_unversioned_unsafe": True},
                      namespace={"weights_epoch": "fenced", "tenant_partition": "tenant-a"})
    c = TierConfig.parse(d)
    assert c.access_mode == "read"
    assert c.read_policy.mode == "throughput"
    assert c.write_policy.admission == "always"
    assert c.namespace.tenant_partition == "tenant-a"
    assert c.enable_kv_events is True
    # Optional allow_unclaimed_writes, weights_version_file, trust settings.
    d2 = tier_cfg_dict(creds_file, trust_client_hints="all", allow_hybrid=True,
                       instance_id="inst-x", mac_key_file=None,
                       write_policy={"allow_unclaimed_writes": True, "max_pending_bytes": 0},
                       namespace={"weights_version_file": "/run/kvs3/weights-version"})
    c2 = TierConfig.parse(d2)
    assert c2.write_policy.allow_unclaimed_writes is True
    assert c2.write_policy.max_pending_bytes == 0
    assert c2.namespace.weights_version_file == "/run/kvs3/weights-version"
    assert c2.trust_client_hints == "all" and c2.allow_hybrid is True and c2.instance_id == "inst-x"
    data2 = json.loads(c2.to_json())
    assert data2["write_policy"]["allow_unclaimed_writes"] is True
    assert data2["namespace"]["weights_version_file"] == "/run/kvs3/weights-version"
    # Explicit failure_threshold present is preserved.
    d3 = tier_cfg_dict(creds_file)
    d3["backpressure"]["failure_threshold"] = 3
    c3 = TierConfig.parse(d3)
    assert c3.backpressure.failure_threshold == 3
    assert "backpressure" not in json.loads(c3.to_json())


def test_catalog_token_file_and_meta_bucket_validation(creds_file, tmp_path, monkeypatch):
    tok = tmp_path / "token"
    tok.write_text("secret-token\n")
    os.chmod(tok, 0o600)
    d = tier_cfg_dict(creds_file)
    d["catalog_token_file"] = str(tok)
    d["catalog_meta_bucket"] = "kvcat-meta-x"
    c = TierConfig.parse(d)
    assert TierConfig.parse(d, check_credentials_file=False).catalog_token_file == str(tok)
    assert c.catalog_token_file == str(tok)
    assert c.catalog_meta_bucket == "kvcat-meta-x"
    for bad_tok in ("", 123):
        d2 = tier_cfg_dict(creds_file)
        d2["catalog_token_file"] = bad_tok
        with pytest.raises(ConfigError):
            TierConfig.parse(d2)
    d2 = tier_cfg_dict(creds_file)
    d2["catalog_token_file"] = str(tmp_path / "missing")
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)
    d2 = tier_cfg_dict(creds_file)
    d2["catalog_token_file"] = str(tmp_path)
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)
    os.chmod(tok, 0o644)
    d2 = tier_cfg_dict(creds_file)
    d2["catalog_token_file"] = str(tok)
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)
    os.chmod(tok, 0o600)
    monkeypatch.setattr(os, "getuid", lambda: os.stat(tok).st_uid + 1)
    d2 = tier_cfg_dict(creds_file)
    d2["catalog_token_file"] = str(tok)
    with pytest.raises(ConfigError):
        TierConfig.parse(d2)
    for bad_bucket in ("", "Bad_Bucket"):
        d2 = tier_cfg_dict(creds_file)
        d2["catalog_meta_bucket"] = bad_bucket
        with pytest.raises(ConfigError):
            TierConfig.parse(d2)


def test_rdma_config_defaults_to_json_and_overrides(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.rdma.enabled is False
    assert cfg.rdma.put_enabled is True
    assert cfg.rdma.mode == "http"
    assert cfg.rdma.agent_name is None
    assert cfg.rdma.transfer_timeout_ms == 60000
    assert cfg.rdma.release_margin_ms == 5000
    assert cfg.rdma.require is False
    assert cfg.rdma.adaptive_fallback is True
    assert cfg.rdma.decline_threshold == 5
    assert cfg.rdma.fallback_cooldown_ms == 30000
    data = json.loads(cfg.to_json())
    assert data["rdma"] == {
        "enabled": False,
        "put_enabled": True,
        "mode": "http",
        "agent_name": None,
        "transfer_timeout_ms": 60000,
        "release_margin_ms": 5000,
        "require": False,
        "adaptive_fallback": True,
        "decline_threshold": 5,
        "fallback_cooldown_ms": 30000,
    }
    d = tier_cfg_dict(creds_file, features={"rdma_unsafe": True}, rdma={
        "enabled": True,
        "put_enabled": True,
        "mode": "ALL",
        "agent_name": "agent-1",
        "transfer_timeout_ms": 123,
        "release_margin_ms": 7,
        "require": True,
        "adaptive_fallback": False,
        "decline_threshold": 2,
        "fallback_cooldown_ms": 0,
    })
    cfg2 = TierConfig.parse(d)
    assert cfg2.rdma.enabled is True
    assert cfg2.rdma.put_enabled is True
    assert cfg2.rdma.mode == "rdma"
    assert cfg2.rdma.agent_name == "agent-1"
    assert cfg2.rdma.transfer_timeout_ms == 123
    assert cfg2.rdma.release_margin_ms == 7
    assert cfg2.rdma.require is True
    assert cfg2.rdma.adaptive_fallback is False
    assert cfg2.rdma.decline_threshold == 2
    assert cfg2.rdma.fallback_cooldown_ms == 0
    assert json.loads(cfg2.to_json())["rdma"] == {
        "enabled": True,
        "put_enabled": True,
        "mode": "rdma",
        "agent_name": "agent-1",
        "transfer_timeout_ms": 123,
        "release_margin_ms": 7,
        "require": True,
        "adaptive_fallback": False,
        "decline_threshold": 2,
        "fallback_cooldown_ms": 0,
    }
    # Explicit put_enabled false serializes and resolves legacy mode=get.
    d_put_off = tier_cfg_dict(creds_file, features={"rdma_unsafe": True}, rdma={
        "enabled": True,
        "put_enabled": False,
    })
    cfg_put_off = TierConfig.parse(d_put_off)
    assert cfg_put_off.rdma.put_enabled is False
    assert cfg_put_off.rdma.mode == "get"
    assert json.loads(cfg_put_off.to_json())["rdma"]["put_enabled"] is False
    # Only enabled given: nested keys keep defaults.
    d3 = tier_cfg_dict(creds_file, features={"rdma_unsafe": True})
    d3["rdma"] = {"enabled": True}
    cfg3 = TierConfig.parse(d3)
    assert cfg3.rdma.enabled is True
    assert cfg3.rdma.put_enabled is True
    assert cfg3.rdma.mode == "rdma"
    assert cfg3.rdma.agent_name is None
    assert cfg3.rdma.transfer_timeout_ms == 60000
    assert cfg3.rdma.release_margin_ms == 5000
    assert cfg3.rdma.require is False
    assert cfg3.rdma.adaptive_fallback is True
    assert cfg3.rdma.decline_threshold == 5
    assert cfg3.rdma.fallback_cooldown_ms == 30000

    # Boundary values accepted (0 disables adaptive fallback threshold/cooldown).
    d4 = tier_cfg_dict(creds_file)
    d4["rdma"] = {
        "agent_name": "a" * 128,
        "transfer_timeout_ms": 1,
        "release_margin_ms": 0,
        "adaptive_fallback": False,
        "decline_threshold": 0,
        "fallback_cooldown_ms": 0,
    }
    cfg4 = TierConfig.parse(d4)
    assert cfg4.rdma.agent_name == "a" * 128
    assert cfg4.rdma.transfer_timeout_ms == 1
    assert cfg4.rdma.release_margin_ms == 0
    assert cfg4.rdma.mode == "http"
    assert cfg4.rdma.put_enabled is True
    assert cfg4.rdma.adaptive_fallback is False
    assert cfg4.rdma.decline_threshold == 0
    assert cfg4.rdma.fallback_cooldown_ms == 0


def test_transport_mode_resolution_and_env_override(creds_file, monkeypatch):
    monkeypatch.delenv("KVS3_TRANSPORT_MODE", raising=False)

    def parse_mode(rdma):
        d = tier_cfg_dict(creds_file, rdma=rdma, features={"rdma_unsafe": True})
        return TierConfig.parse(d).rdma.mode

    # Legacy enabled/put_enabled mapping when mode is absent.
    assert parse_mode({}) == "http"
    assert parse_mode({"enabled": False}) == "http"
    assert parse_mode({"enabled": False, "put_enabled": True}) == "http"
    assert parse_mode({"enabled": True}) == "rdma"
    assert parse_mode({"enabled": True, "put_enabled": True}) == "rdma"
    assert parse_mode({"enabled": True, "put_enabled": False}) == "get"
    # Explicit mode wins over conflicting legacy flags, case-insensitive and
    # accepting the "rdma" alias "all".
    assert parse_mode({"mode": "http", "enabled": True, "put_enabled": True}) == "http"
    assert parse_mode({"mode": "get", "enabled": True, "put_enabled": True}) == "get"
    assert parse_mode({"mode": "rdma", "enabled": False, "put_enabled": False}) == "rdma"
    assert parse_mode({"mode": "ALL"}) == "rdma"
    assert parse_mode({"mode": " RdMa "}) == "rdma"
    # Environment override replaces config mode.
    for env_val, expected in [
        ("http", "http"),
        ("off", "http"),
        ("get", "get"),
        ("rdma", "rdma"),
        ("on", "rdma"),
        ("all", "rdma"),
        (" RDMA ", "rdma"),
    ]:
        monkeypatch.setenv("KVS3_TRANSPORT_MODE", env_val)
        d = tier_cfg_dict(creds_file, rdma={"mode": "http", "enabled": True},
                          features={"rdma_unsafe": True})
        cfg = TierConfig.parse(d)
        assert cfg.rdma.mode == expected, env_val
        assert json.loads(cfg.to_json())["rdma"]["mode"] == expected
    # Invalid config mode values fail explicitly.
    for bad in ["bogus", "", "off", "on", 5, None, True]:
        monkeypatch.delenv("KVS3_TRANSPORT_MODE", raising=False)
        d = tier_cfg_dict(creds_file, rdma={"mode": bad})
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert "rdma.mode" in str(ei.value)
    # Invalid environment values fail explicitly even with valid config mode.
    for bad in ["bogus", "", "enable"]:
        monkeypatch.setenv("KVS3_TRANSPORT_MODE", bad)
        d = tier_cfg_dict(creds_file, rdma={"mode": "http"},
                          features={"rdma_unsafe": True})
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert "KVS3_TRANSPORT_MODE" in str(ei.value)
    monkeypatch.delenv("KVS3_TRANSPORT_MODE", raising=False)


def test_rdma_config_validation(creds_file):
    d = tier_cfg_dict(creds_file)
    d["rdma"] = {"zzz": 1}
    with pytest.raises(ConfigError) as ei:
        TierConfig.parse(d)
    assert "rdma.zzz" in str(ei.value)
    for bad in [[], 5, "x", None]:
        d = tier_cfg_dict(creds_file)
        d["rdma"] = bad
        with pytest.raises(ConfigError):
            TierConfig.parse(d)
    for bad in ["", "x" * 129, "中文", "bad\x01name", 5, True]:
        d = tier_cfg_dict(creds_file)
        d["rdma"] = {"agent_name": bad}
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(d)
        assert "rdma.agent_name" in str(ei.value)
    for key, bad in [
        ("enabled", "yes"),
        ("enabled", 1),
        ("transfer_timeout_ms", 0),
        ("transfer_timeout_ms", True),
        ("transfer_timeout_ms", "x"),
        ("release_margin_ms", -1),
        ("release_margin_ms", True),
        ("release_margin_ms", "x"),
        ("require", 1),
        ("require", "no"),
        ("put_enabled", 1),
        ("put_enabled", "no"),
        ("mode", 5),
        ("mode", "bogus"),
        ("adaptive_fallback", 1),
        ("adaptive_fallback", "true"),
        ("adaptive_fallback", None),
        ("decline_threshold", -1),
        ("decline_threshold", True),
        ("decline_threshold", "5"),
        ("decline_threshold", 1.5),
        ("decline_threshold", None),
        ("fallback_cooldown_ms", -1),
        ("fallback_cooldown_ms", False),
        ("fallback_cooldown_ms", "30000"),
        ("fallback_cooldown_ms", 1.5),
        ("fallback_cooldown_ms", None),
    ]:
        d = tier_cfg_dict(creds_file)
        d["rdma"] = {key: bad}
        with pytest.raises(ConfigError):
            TierConfig.parse(d)

def test_write_policy_budget_and_claim_mode(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.write_policy.enforce_write_budget is True
    assert cfg.write_policy.claim_mode == "sync"
    assert cfg.write_policy.durability == "durable"
    assert cfg.write_policy.temp_bucket is None
    data = json.loads(cfg.to_json())
    assert data["write_policy"]["enforce_write_budget"] is True
    assert data["write_policy"]["claim_mode"] == "sync"
    # Defaults also apply when write_policy is omitted entirely.
    d = tier_cfg_dict(creds_file)
    d.pop("write_policy")
    omitted = TierConfig.parse(d)
    assert omitted.write_policy.enforce_write_budget is True
    assert omitted.write_policy.claim_mode == "sync"
    # Explicit settings round-trip through to_json.
    cfg2 = TierConfig.parse(tier_cfg_dict(
        creds_file,
        write_policy={"enforce_write_budget": False, "claim_mode": "advisory"},
    ))
    assert cfg2.write_policy.enforce_write_budget is False
    assert cfg2.write_policy.claim_mode == "advisory"
    data2 = json.loads(cfg2.to_json())
    assert data2["write_policy"]["enforce_write_budget"] is False
    assert data2["write_policy"]["claim_mode"] == "advisory"
    # Invalid types / unknown enum values are rejected.
    for key, val in [("claim_mode", 1), ("claim_mode", "loose"),
                     ("enforce_write_budget", 1), ("enforce_write_budget", "true")]:
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"][key] = val
        with pytest.raises(ConfigError):
            TierConfig.parse(bad)


def test_write_policy_durability_and_temp_bucket(creds_file):
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.write_policy.durability == "durable"
    assert cfg.write_policy.temp_bucket is None
    data = json.loads(cfg.to_json())
    assert data["write_policy"]["durability"] == "durable"
    assert data["write_policy"]["temp_bucket"] is None
    # Explicit temp durability and temp bucket round-trip.
    cfg2 = TierConfig.parse(tier_cfg_dict(
        creds_file,
        write_policy={"durability": "temp", "temp_bucket": "  kv-temp  "},
    ))
    assert cfg2.write_policy.durability == "temp"
    assert cfg2.write_policy.temp_bucket == "kv-temp"
    data2 = json.loads(cfg2.to_json())
    assert data2["write_policy"]["durability"] == "temp"
    assert data2["write_policy"]["temp_bucket"] == "kv-temp"
    # Explicit durable + null temp bucket also accepted.
    cfg3 = TierConfig.parse(tier_cfg_dict(
        creds_file,
        write_policy={"durability": "durable", "temp_bucket": None},
    ))
    assert cfg3.write_policy.durability == "durable"
    assert cfg3.write_policy.temp_bucket is None
    # Invalid durability values (wrong type or not durable/temp).
    for bad_dur in ("", "DURABLE", "temp ", "ephemeral", -1, 1, True, None):
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"]["durability"] = bad_dur
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(bad)
        assert "write_policy.durability" in str(ei.value)
    # temp_bucket must be null or a non-empty string.
    for bad_bucket in ("", "   ", 5, True, -1, []):
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"]["temp_bucket"] = bad_bucket
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(bad)
        assert "write_policy.temp_bucket" in str(ei.value)


def test_write_policy_durability_by_class(creds_file):
    expected_default = {"auto": "durable", "session": "durable", "shared": "durable"}
    cfg = TierConfig.parse(tier_cfg_dict(creds_file))
    assert cfg.write_policy.durability_by_class == expected_default
    data = json.loads(cfg.to_json())
    assert data["write_policy"]["durability_by_class"] == expected_default
    # Default maps are independent dict copies per parsed config.
    cfg_other = TierConfig.parse(tier_cfg_dict(creds_file))
    cfg_other.write_policy.durability_by_class["auto"] = "temp"
    assert cfg.write_policy.durability_by_class["auto"] == "durable"

    # Explicit override map round-trips through to_json.
    override = {"auto": "durable", "session": "durable", "shared": "temp"}
    cfg2 = TierConfig.parse(tier_cfg_dict(
        creds_file, write_policy={"durability_by_class": override},
    ))
    assert cfg2.write_policy.durability_by_class == override
    data2 = json.loads(cfg2.to_json())
    assert data2["write_policy"]["durability_by_class"] == override

    # Empty map is valid and means fall back to write_policy.durability.
    cfg3 = TierConfig.parse(tier_cfg_dict(
        creds_file,
        write_policy={"durability": "temp", "durability_by_class": {}},
    ))
    assert cfg3.write_policy.durability_by_class == {}
    assert json.loads(cfg3.to_json())["write_policy"]["durability_by_class"] == {}

    # Mapping itself must be a dict (not list/bool/string/null).
    for bad_map in ([], "auto=temp", True, 1, None):
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"]["durability_by_class"] = bad_map
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(bad)
        assert "write_policy.durability_by_class" in str(ei.value)

    # Keys must be strings in auto/session/shared.
    for bad_key in ("other", "AUTO", "", 1, True, None):
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"]["durability_by_class"] = {bad_key: "temp"}
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(bad)
        assert "write_policy.durability_by_class" in str(ei.value)

    # Values must be strings durable/temp (reject bool/int/unknown).
    for bad_dur in ("DURABLE", "ephemeral", "", True, 1, None, []):
        bad = tier_cfg_dict(creds_file)
        bad["write_policy"]["durability_by_class"] = {"auto": bad_dur}
        with pytest.raises(ConfigError) as ei:
            TierConfig.parse(bad)
        assert "write_policy.durability_by_class.auto" in str(ei.value)
