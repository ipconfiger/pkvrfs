# Changelog

All notable changes to kvs3 are documented here. Each release records the six
required sections: default-value flips, new switches, format/protocol changes,
upgrade order, minimum rollback version, and known issues.

## Unreleased (R5.x)

### 默认值翻转 / Default flips
- CS-04: default `durability_by_class` is now `durable` for `auto`, `session`
  and `shared` (R5.2).

### 新开关 / New switches
- Tier features: `admission_bw`, `write_partial_grant`, `hot_ready`,
  `catalog_urls`, `control_tls`, `control_tls_ca`, `tentative_wait_ms`,
  `endpoint_health`, `get_retries`, `seg2_read`/`seg2_write`.

### 格式与协议变化 / Format and protocol changes
- SE-05: signed hints v2 add `v` and `rid`; rid-bound replay protection.
- AV-07/AV-12: `catalog_urls` supports multiple endpoints and https; instance
  identities use stable `{prefix}-{host}-{dp}` ids with instance tokens.
- EN-26: `schema/config.json` is the single source for tier config keys.

### 升级次序 / Upgrade order
- Upgrade `_native` and Python tier together. Upgrade all engines to signed
  hint v2 before upgrading the gateway. Rotate fleet keys with `begin`, wait
  for acknowledgements, then `finish`.

### 可回退到的最低版本 / Minimum rollback version
- Roll back to the previous signed R5.x release; restore default durable
  templates together with the binary. Do not downgrade across the v2 hint
  protocol without first disabling signed hints.

### 已知问题 / Known issues
- KV-cache shared-memory files can outlive `kill -9`; `kvs3 serve` only sweeps
  files for its own `KVS3_ENGINE_ID`. Legacy random engine ids are listed but
  not deleted.
