use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const K_WAY: usize = 8;
pub const AGING_TAU_S: f64 = 5.0;
pub const DELTA_POLL_MS: u64 = 1000;
pub const HEARTBEAT_MS: u64 = 1000;
pub const SWITCH_POLL_MS: u64 = 1000;
pub const SWITCH_FILE: &str = "/run/kvs3/disable";
pub const ABSENT_TTL_S: u64 = 600;
pub const CLAIM_TTL_S: u64 = 60;
pub const CATALOG_DOWN_STOP_WRITE_S: u64 = 600;
pub const GRACE_G_S: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NamespaceFields {
    pub model_fp: String,
    pub hash_algo: String,
    pub weights_epoch: String,
    pub weights_version_file: Option<String>,
    pub tenant_partition: Option<String>,
    pub none_hash_fp: Option<String>,
}

/// Default maximum byte size of one packed segment object (256 MiB).
pub const SEGMENT_MAX_BYTES_DEFAULT: u64 = 268_435_456;
/// Default maximum gap (in rows) that may be bridged inside one ranged GET.
pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct IoCfg {
    pub threads: usize,
    pub cpu_list: Option<String>,
    pub connections: usize,
    pub max_inflight_reads: usize,
    pub max_inflight_puts: usize,
    pub get_timeout_ms: u64,
    pub put_timeout_ms: u64,
    pub link_bytes_per_s: u64,
    pub fleet_size: usize,
    /// Maximum rows packed into one segment object. 0/1 disables segment
    /// packing; values >= 2 enable it (plain HTTP transport only).
    pub segment_max_chunks: usize,
    /// Maximum byte size of one packed segment object. 0 is normalized to
    /// 256 MiB by `EngineConfig::parse`.
    pub segment_max_bytes: u64,
    /// Maximum skipped rows bridged by one ranged GET span. 0 means only
    /// contiguous rows are merged.
    pub segment_gap_max_rows: u32,
}

impl Default for IoCfg {
    fn default() -> Self {
        Self {
            threads: 0,
            cpu_list: None,
            connections: 0,
            max_inflight_reads: 0,
            max_inflight_puts: 0,
            get_timeout_ms: 0,
            put_timeout_ms: 0,
            link_bytes_per_s: 0,
            fleet_size: 0,
            segment_max_chunks: 0,
            segment_max_bytes: SEGMENT_MAX_BYTES_DEFAULT,
            segment_gap_max_rows: SEGMENT_GAP_MAX_ROWS_DEFAULT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BreakerCfg {
    pub error_rate: f64,
    pub p99_s: f64,
    pub open_s: f64,
}
impl Default for BreakerCfg {
    fn default() -> Self {
        Self {
            error_rate: 0.05,
            p99_s: 2.0,
            open_s: 30.0,
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_claim_mode() -> String {
    "sync".to_string()
}

fn default_durability() -> String {
    "durable".to_string()
}

/// Default KV class -> durability mapping. `auto` and `session` are treated as
/// disposable temp KV, while `shared` KV keeps durable semantics.
pub fn default_durability_by_class() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("auto".to_string(), "temp".to_string());
    map.insert("session".to_string(), "temp".to_string());
    map.insert("shared".to_string(), "durable".to_string());
    map
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WritePolicyCfg {
    pub admission: String,
    pub min_store_prompt_tokens: u64,
    pub frontier_window_tokens: u64,
    pub session_decode_blocks: bool,
    pub prefix_closed: bool,
    pub static_rate_bytes_s: u64,
    pub max_pending_bytes: u64,
    #[serde(default)]
    pub allow_unclaimed_writes: bool,
    /// Write burst bucket capacity / allowed overdraft. 0 selects
    /// max(static_rate * 4, 4 GiB).
    pub write_burst_bytes: u64,
    /// Enforce the token-bucket write budget on PUT jobs (default true).
    #[serde(default = "default_true")]
    pub enforce_write_budget: bool,
    /// PUT claim strategy: "sync" (default, claim before upload) or
    /// "advisory" (claim concurrently with upload, reconcile afterwards).
    #[serde(default = "default_claim_mode")]
    pub claim_mode: String,
    /// Fallback durability class for PUTs when the key's KV class is not in
    /// `durability_by_class`: "durable" (default) or "temp".
    #[serde(default = "default_durability")]
    pub durability: String,
    /// Per-KV-class durability overrides: keys are `auto`, `session` or
    /// `shared`; values are `durable` or `temp`. Missing keys fall back to
    /// `durability`. Explicit `{}` disables class routing.
    #[serde(default = "default_durability_by_class")]
    pub durability_by_class: BTreeMap<String, String>,
    /// Optional separate bucket for temp-durability objects. When unset, temp
    /// objects are written to `bucket` and only kvcat TTL/grace differ.
    #[serde(default)]
    pub temp_bucket: Option<String>,
}

impl WritePolicyCfg {
    /// Resolve the durability class for a KV class. Unknown and empty classes
    /// use the configured `durability` fallback.
    pub fn durability_for_class(&self, class: &str) -> &str {
        self.durability_by_class
            .get(class)
            .map(String::as_str)
            .unwrap_or(self.durability.as_str())
    }
}

impl Default for WritePolicyCfg {
    fn default() -> Self {
        Self {
            admission: String::new(),
            min_store_prompt_tokens: 0,
            frontier_window_tokens: 0,
            session_decode_blocks: false,
            prefix_closed: false,
            static_rate_bytes_s: 0,
            max_pending_bytes: 0,
            allow_unclaimed_writes: false,
            write_burst_bytes: 0,
            enforce_write_budget: true,
            claim_mode: default_claim_mode(),
            durability: default_durability(),
            durability_by_class: default_durability_by_class(),
            temp_bucket: None,
        }
    }
}

/// Effective transport mode for GET/PUT RDMA use. `mode` in the config (or
/// `KVS3_TRANSPORT_MODE`) resolves to one of these values; legacy
/// `enabled`/`put_enabled` flags are mapped on parse when `mode` is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TransportMode {
    /// Plain HTTP for both GET and PUT; NIXL is never initialized.
    #[default]
    Http,
    /// RDMA GET only; PUT uses plain HTTP.
    Get,
    /// RDMA GET and safe multipart RDMA PUT (with HTTP fallback).
    Rdma,
}

impl TransportMode {
    fn parse_common(s: &str, switch_aliases: bool) -> Result<Self, String> {
        let v = s.trim().to_ascii_lowercase();
        if v == "http" || (switch_aliases && v == "off") {
            Ok(Self::Http)
        } else if v == "get" {
            Ok(Self::Get)
        } else if v == "rdma" || v == "all" || (switch_aliases && v == "on") {
            Ok(Self::Rdma)
        } else if switch_aliases {
            Err(format!(
                "invalid value '{s}': expected http, get or rdma (aliases off/on/all)"
            ))
        } else {
            Err(format!(
                "invalid value '{s}': expected http, get or rdma (alias all)"
            ))
        }
    }

    pub fn parse_config(s: &str) -> Result<Self, String> {
        Self::parse_common(s, false)
    }

    pub fn parse_env(s: &str) -> Result<Self, String> {
        Self::parse_common(s, true)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Get => "get",
            Self::Rdma => "rdma",
        }
    }

    /// Operator gauge encoding used by stats_map / Python metrics:
    /// 0=http, 1=get, 2=rdma.
    pub fn code(self) -> u64 {
        match self {
            Self::Http => 0,
            Self::Get => 1,
            Self::Rdma => 2,
        }
    }
}

fn deserialize_strict_mode<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Present `mode` must be a string; null/number/bool are rejected instead
    // of silently treated as unset.
    String::deserialize(deserializer).map(Some)
}

/// RDMA transport configuration. Disabled by default so existing deployments
/// keep using the plain HTTP path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RdmaConfig {
    /// Explicit transport mode: "http" | "get" | "rdma" (alias "all",
    /// case-insensitive). Resolution overrides enabled/put_enabled when set.
    #[serde(default, deserialize_with = "deserialize_strict_mode")]
    pub mode: Option<String>,
    /// Legacy switch retained for compatibility.
    pub enabled: bool,
    /// Legacy switch: safe multipart RDMA PUT when enabled=true (default true).
    pub put_enabled: bool,
    pub agent_name: Option<String>,
    pub transfer_timeout_ms: u64,
    pub release_margin_ms: u64,
    pub require: bool,
    /// W12: automatically degrade RDMA to plain HTTP after repeated
    /// decline/fallback/uncertain failures. Defaults to true.
    #[serde(default = "default_true")]
    pub adaptive_fallback: bool,
    /// Consecutive RDMA failure threshold that triggers degradation.
    /// 0 disables adaptive fallback.
    pub decline_threshold: u32,
    /// Degraded cooldown in milliseconds before one half-open probe is
    /// allowed. 0 allows an immediate probe on the next RDMA request.
    pub fallback_cooldown_ms: u64,
    /// Resolved effective mode filled by `EngineConfig::parse`.
    #[serde(skip)]
    pub resolved_mode: TransportMode,
}

impl Default for RdmaConfig {
    fn default() -> Self {
        Self {
            mode: None,
            enabled: false,
            put_enabled: true,
            agent_name: None,
            transfer_timeout_ms: 60_000,
            release_margin_ms: 5_000,
            require: false,
            adaptive_fallback: true,
            decline_threshold: 5,
            fallback_cooldown_ms: 30_000,
            resolved_mode: TransportMode::Http,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EngineConfig {
    pub endpoints: Vec<String>,
    pub bucket: String,
    pub region: String,
    pub credentials_file: Option<String>,
    pub mac_key_file: Option<String>,
    pub catalog_token_file: Option<String>,
    pub catalog_meta_bucket: String,
    pub catalog_url: String,
    pub startup_probe: String,
    pub access_mode: String,
    pub namespace: NamespaceFields,
    pub io: IoCfg,
    pub breaker: BreakerCfg,
    pub write_policy: WritePolicyCfg,
    pub tokens_per_chunk: u64,
    pub tp_size: usize,
    pub instance_id: String,
    pub row_bytes: usize,
    pub mla_single_copy: bool,
    #[serde(default)]
    pub rdma: RdmaConfig,
}

impl EngineConfig {
    pub fn parse(json: &str, row_bytes: usize) -> Result<Self, String> {
        let mut cfg: EngineConfig = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if cfg.io.threads == 0 {
            cfg.io.threads = 10;
        }
        if cfg.io.max_inflight_reads == 0 {
            cfg.io.max_inflight_reads = 32;
        }
        if cfg.io.max_inflight_puts == 0 {
            cfg.io.max_inflight_puts = 3;
        }
        if cfg.io.connections == 0 {
            cfg.io.connections = 48;
        }
        if cfg.io.get_timeout_ms == 0 {
            cfg.io.get_timeout_ms = 5000;
        }
        if cfg.io.put_timeout_ms == 0 {
            cfg.io.put_timeout_ms = 20000;
        }
        if cfg.io.link_bytes_per_s == 0 {
            cfg.io.link_bytes_per_s = 11_500_000_000;
        }
        if cfg.io.fleet_size == 0 {
            cfg.io.fleet_size = 1;
        }
        if cfg.io.segment_max_bytes == 0 {
            cfg.io.segment_max_bytes = SEGMENT_MAX_BYTES_DEFAULT;
        }
        if cfg.write_policy.static_rate_bytes_s == 0 {
            cfg.write_policy.static_rate_bytes_s = 125_000_000;
        }
        match cfg.write_policy.claim_mode.as_str() {
            "sync" | "advisory" => {}
            other => {
                return Err(format!(
                    "write_policy.claim_mode must be \"sync\" or \"advisory\" (got \"{other}\")"
                ));
            }
        }
        match cfg.write_policy.durability.as_str() {
            "durable" | "temp" => {}
            other => {
                return Err(format!(
                    "write_policy.durability must be \"durable\" or \"temp\" (got \"{other}\")"
                ));
            }
        }
        for (class, durability) in &cfg.write_policy.durability_by_class {
            if !matches!(class.as_str(), "auto" | "session" | "shared") {
                return Err(format!(
                    "write_policy.durability_by_class key must be auto, session or shared (got \"{class}\")"
                ));
            }
            if !matches!(durability.as_str(), "durable" | "temp") {
                return Err(format!(
                    "write_policy.durability_by_class[{class:?}] must be \"durable\" or \"temp\" (got \"{durability}\")"
                ));
            }
        }
        cfg.write_policy.temp_bucket = cfg
            .write_policy
            .temp_bucket
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // max_pending_bytes == 0 means "unlimited" (Python and engine agree;
        // R2-15). Keep 0 unchanged.
        if cfg.row_bytes == 0 {
            cfg.row_bytes = row_bytes;
        }
        if cfg.tp_size == 0 {
            cfg.tp_size = 1;
        }
        if cfg.region.is_empty() {
            cfg.region = "us-east-1".into();
        }
        if cfg.startup_probe.is_empty() {
            cfg.startup_probe = "warn".into();
        }
        if cfg.catalog_meta_bucket.is_empty() {
            cfg.catalog_meta_bucket = "kvcat-meta".into();
        }
        if !cfg.catalog_url.is_empty() && !cfg.catalog_url.starts_with("http://") {
            return Err("catalog_url must use http:// (TLS is not supported)".into());
        }
        if cfg.endpoints.iter().any(|e| !e.starts_with("http://")) {
            return Err("endpoints must all use http:// (TLS is not supported)".into());
        }
        if cfg.rdma.transfer_timeout_ms == 0 {
            return Err("rdma.transfer_timeout_ms must be >= 1".into());
        }
        if let Some(name) = &cfg.rdma.agent_name {
            if name.is_empty()
                || name.len() > 128
                || !name.bytes().all(|b| (0x20..=0x7e).contains(&b))
            {
                return Err(
                    "rdma.agent_name must be non-empty printable ASCII of at most 128 bytes".into(),
                );
            }
        }
        // Resolve the effective transport mode: explicit mode wins over the
        // legacy enabled/put_enabled flags, then KVS3_TRANSPORT_MODE overrides
        // both. Invalid values fail parse/startup rather than silently falling
        // back to HTTP.
        let mut mode = match cfg.rdma.mode.as_deref() {
            Some(m) => TransportMode::parse_config(m).map_err(|e| format!("rdma.mode: {e}"))?,
            None => {
                if !cfg.rdma.enabled {
                    TransportMode::Http
                } else if cfg.rdma.put_enabled {
                    TransportMode::Rdma
                } else {
                    TransportMode::Get
                }
            }
        };
        if let Some(raw) = std::env::var_os("KVS3_TRANSPORT_MODE") {
            let raw = raw
                .into_string()
                .map_err(|_| "KVS3_TRANSPORT_MODE must be valid UTF-8".to_string())?;
            mode =
                TransportMode::parse_env(&raw).map_err(|e| format!("KVS3_TRANSPORT_MODE: {e}"))?;
        }
        cfg.rdma.resolved_mode = mode;
        cfg.rdma.mode = Some(mode.as_str().to_string());
        Ok(cfg)
    }
}

/// Namespace info parsed from the JSON produced by Python Namespace.to_json().
#[derive(Debug, Clone)]
pub struct NsInfo {
    pub ns_id: String,
    pub fields: Value,
}

impl NsInfo {
    pub fn parse(json: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let ns_id = v
            .get("ns_id")
            .and_then(|x| x.as_str())
            .ok_or("missing ns_id")?
            .to_string();
        let fields = v.get("fields").cloned().ok_or("missing fields")?;
        Ok(Self { ns_id, fields })
    }

    pub fn none_hash_fp(&self) -> Option<String> {
        self.fields
            .get("none_hash_fp")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
    }

    pub fn set_none_hash_fp(&mut self, fp: &str) {
        if let Some(obj) = self.fields.as_object_mut() {
            obj.insert("none_hash_fp".to_string(), Value::String(fp.to_string()));
        }
    }

    pub fn recompute_for_epoch(&mut self, epoch: u64) -> String {
        self.recompute_for_epoch_gen(epoch, "")
    }

    /// Recompute the fenced namespace id for a (epoch, kvcat generation) pair.
    /// The old none_hash_fp is dropped so a new epoch/generation can re-confirm
    /// it (R2-06: mismatch must not be silently carried across generations).
    pub fn recompute_for_epoch_gen(&mut self, epoch: u64, generation: &str) -> String {
        if let Some(obj) = self.fields.as_object_mut() {
            obj.insert(
                "weights_epoch".to_string(),
                Value::String(format!("fenced:{epoch}")),
            );
            if generation.is_empty() {
                obj.remove("kvcat_generation");
            } else {
                obj.insert(
                    "kvcat_generation".to_string(),
                    Value::String(generation.to_string()),
                );
            }
            obj.remove("none_hash_fp");
        }
        let new_id = kvs3_common::ns::ns_id_from_fields(&self.fields);
        self.ns_id = new_id.clone();
        new_id
    }

    pub fn clear_none_hash_fp(&mut self) -> bool {
        match self.fields.as_object_mut() {
            Some(obj) => obj.remove("none_hash_fp").is_some(),
            None => false,
        }
    }

    pub fn weights_version_file(&self) -> Option<&str> {
        self.fields
            .get("weights_version_file")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_parse_defaults() {
        let cfg = EngineConfig::parse(r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"kv-tier1","catalog_url":"http://127.0.0.1:7070"}"#, 4096).unwrap();
        assert_eq!(cfg.io.threads, 10);
        assert_eq!(cfg.io.max_inflight_reads, 32);
        assert_eq!(cfg.io.max_inflight_puts, 3);
        assert_eq!(cfg.io.get_timeout_ms, 5000);
        assert_eq!(cfg.io.put_timeout_ms, 20000);
        assert_eq!(cfg.io.link_bytes_per_s, 11_500_000_000);
        assert_eq!(cfg.io.fleet_size, 1);
        assert_eq!(cfg.io.segment_max_chunks, 0);
        assert_eq!(cfg.io.segment_max_bytes, 268_435_456);
        assert_eq!(cfg.io.segment_gap_max_rows, 4);
        assert_eq!(IoCfg::default().segment_max_chunks, 0);
        assert_eq!(IoCfg::default().segment_max_bytes, 268_435_456);
        assert_eq!(IoCfg::default().segment_gap_max_rows, 4);
        // Explicit segment settings parse; segment_max_bytes=0 normalizes to
        // 256 MiB; segment_gap_max_rows=0 stays 0 (contiguous only).
        let cfg_seg = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","io":{"segment_max_chunks":8,"segment_max_bytes":0,"segment_gap_max_rows":0}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg_seg.io.segment_max_chunks, 8);
        assert_eq!(cfg_seg.io.segment_max_bytes, 268_435_456);
        assert_eq!(cfg_seg.io.segment_gap_max_rows, 0);
        let cfg_seg2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","io":{"segment_max_chunks":1,"segment_max_bytes":1234,"segment_gap_max_rows":9}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg_seg2.io.segment_max_chunks, 1);
        assert_eq!(cfg_seg2.io.segment_max_bytes, 1234);
        assert_eq!(cfg_seg2.io.segment_gap_max_rows, 9);
        assert_eq!(cfg.write_policy.static_rate_bytes_s, 125_000_000);
        assert_eq!(cfg.write_policy.max_pending_bytes, 0);
        assert!(cfg.write_policy.enforce_write_budget);
        assert_eq!(cfg.write_policy.claim_mode, "sync");
        assert_eq!(cfg.write_policy.durability, "durable");
        assert!(cfg.write_policy.temp_bucket.is_none());
        assert_eq!(
            cfg.write_policy.durability_by_class,
            default_durability_by_class()
        );
        assert_eq!(cfg.write_policy.durability_for_class("auto"), "temp");
        assert_eq!(cfg.write_policy.durability_for_class("session"), "temp");
        assert_eq!(cfg.write_policy.durability_for_class("shared"), "durable");
        assert_eq!(cfg.write_policy.durability_for_class("unknown"), "durable");
        assert_eq!(cfg.write_policy.durability_for_class(""), "durable");
        let def_wp = WritePolicyCfg::default();
        assert!(def_wp.enforce_write_budget);
        assert_eq!(def_wp.claim_mode, "sync");
        assert_eq!(def_wp.durability, "durable");
        assert_eq!(def_wp.durability_by_class, default_durability_by_class());
        assert!(def_wp.temp_bucket.is_none());
        assert_eq!(cfg.row_bytes, 4096);
        assert_eq!(cfg.tp_size, 1);
        assert_eq!(cfg.region, "us-east-1");
        assert_eq!(cfg.startup_probe, "warn");
        assert!(!cfg.rdma.enabled);
        assert!(cfg.rdma.put_enabled);
        assert_eq!(cfg.rdma.resolved_mode, TransportMode::Http);
        assert_eq!(cfg.rdma.mode.as_deref(), Some("http"));
        assert!(cfg.rdma.agent_name.is_none());
        assert_eq!(cfg.rdma.transfer_timeout_ms, 60_000);
        assert_eq!(cfg.rdma.release_margin_ms, 5_000);
        assert!(!cfg.rdma.require);
        assert!(cfg.rdma.adaptive_fallback);
        assert_eq!(cfg.rdma.decline_threshold, 5);
        assert_eq!(cfg.rdma.fallback_cooldown_ms, 30_000);
        let cfg_rdma_adaptive = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"adaptive_fallback":false,"decline_threshold":0,"fallback_cooldown_ms":0}}"#,
            64,
        )
        .unwrap();
        assert!(!cfg_rdma_adaptive.rdma.adaptive_fallback);
        assert_eq!(cfg_rdma_adaptive.rdma.decline_threshold, 0);
        assert_eq!(cfg_rdma_adaptive.rdma.fallback_cooldown_ms, 0);
        let cfg_rdma_adaptive2 = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"adaptive_fallback":true,"decline_threshold":7,"fallback_cooldown_ms":1234}}"#,
            64,
        )
        .unwrap();
        assert!(cfg_rdma_adaptive2.rdma.adaptive_fallback);
        assert_eq!(cfg_rdma_adaptive2.rdma.decline_threshold, 7);
        assert_eq!(cfg_rdma_adaptive2.rdma.fallback_cooldown_ms, 1234);
        let def_rdma = RdmaConfig::default();
        assert!(def_rdma.adaptive_fallback);
        assert_eq!(def_rdma.decline_threshold, 5);
        assert_eq!(def_rdma.fallback_cooldown_ms, 30_000);
        assert!(EngineConfig::parse("not json", 1).is_err());
        // RDMA config parse, defaults and validation.
        let cfg_rdma = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"enabled":true,"agent_name":"agent-1","transfer_timeout_ms":123,"release_margin_ms":7,"require":true}}"#,
            64,
        )
        .unwrap();
        assert!(cfg_rdma.rdma.enabled);
        assert_eq!(cfg_rdma.rdma.agent_name.as_deref(), Some("agent-1"));
        assert_eq!(cfg_rdma.rdma.transfer_timeout_ms, 123);
        assert_eq!(cfg_rdma.rdma.release_margin_ms, 7);
        assert!(cfg_rdma.rdma.require);
        for bad in [
            r#"{"rdma":{"transfer_timeout_ms":0}}"#,
            r#"{"rdma":{"agent_name":""}}"#,
            r#"{"rdma":{"agent_name":"a b\u0001"}}"#,
        ] {
            let base: Value = serde_json::from_str(bad).unwrap();
            let mut v = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1"});
            for (k, val) in base.as_object().unwrap() {
                v[k] = val.clone();
            }
            assert!(EngineConfig::parse(&v.to_string(), 64).is_err(), "{bad}");
        }
        let long_agent = "x".repeat(129);
        let v_bad = json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"agent_name":long_agent}});
        assert!(EngineConfig::parse(&v_bad.to_string(), 64).is_err());
        let v_nonascii =
            json!({"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"agent_name":"中"}});
        assert!(EngineConfig::parse(&v_nonascii.to_string(), 64).is_err());
        // Legacy enabled/put_enabled mapping and explicit mode precedence.
        let mode_cfg = |rdma: Value| -> TransportMode {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "rdma": rdma,
            });
            EngineConfig::parse(&v.to_string(), 64)
                .unwrap()
                .rdma
                .resolved_mode
        };
        assert_eq!(mode_cfg(json!({})), TransportMode::Http);
        assert_eq!(mode_cfg(json!({"enabled": false})), TransportMode::Http);
        assert_eq!(
            mode_cfg(json!({"enabled": false, "put_enabled": true})),
            TransportMode::Http
        );
        assert_eq!(mode_cfg(json!({"enabled": true})), TransportMode::Rdma);
        assert_eq!(
            mode_cfg(json!({"enabled": true, "put_enabled": true})),
            TransportMode::Rdma
        );
        assert_eq!(
            mode_cfg(json!({"enabled": true, "put_enabled": false})),
            TransportMode::Get
        );
        assert_eq!(
            mode_cfg(json!({"mode": "http", "enabled": true, "put_enabled": true})),
            TransportMode::Http
        );
        assert_eq!(
            mode_cfg(json!({"mode": "get", "enabled": true, "put_enabled": true})),
            TransportMode::Get
        );
        assert_eq!(
            mode_cfg(json!({"mode": "rdma", "enabled": false, "put_enabled": false})),
            TransportMode::Rdma
        );
        assert_eq!(mode_cfg(json!({"mode": "ALL"})), TransportMode::Rdma);
        let all_cfg = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"mode":"all"}}"#,
            64,
        )
        .unwrap();
        assert_eq!(all_cfg.rdma.mode.as_deref(), Some("rdma"));
        for bad in [
            json!("bogus"),
            json!(""),
            json!("on"),
            json!(5),
            json!(null),
        ] {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "rdma": {"mode": bad},
            });
            assert!(EngineConfig::parse(&v.to_string(), 64).is_err(), "{bad}");
        }
        assert_eq!(
            TransportMode::parse_config("GET").unwrap(),
            TransportMode::Get
        );
        assert_eq!(
            TransportMode::parse_env("off").unwrap(),
            TransportMode::Http
        );
        assert_eq!(TransportMode::parse_env("on").unwrap(), TransportMode::Rdma);
        assert!(TransportMode::parse_config("on").is_err());
        assert_eq!(TransportMode::Rdma.as_str(), "rdma");
        assert_eq!(TransportMode::Http.code(), 0);
        assert_eq!(TransportMode::Get.code(), 1);
        assert_eq!(TransportMode::Rdma.code(), 2);
        let none_mode = RdmaConfig::default();
        assert_eq!(none_mode.resolved_mode, TransportMode::Http);
        assert_eq!(none_mode.mode, None);
        let cfg2 = EngineConfig::parse(r#"{"row_bytes":8,"tp_size":4,"region":"eu-west-1","startup_probe":"fail","io":{"threads":2}}"#, 4096).unwrap();
        assert_eq!(cfg2.row_bytes, 8);
        assert_eq!(cfg2.tp_size, 4);
        assert_eq!(cfg2.io.threads, 2);
        assert_eq!(cfg2.region, "eu-west-1");
        assert_eq!(cfg2.startup_probe, "fail");
        assert_eq!(BreakerCfg::default().open_s, 30.0);
        // Write budget/claim mode parsing: explicit values and validation.
        let cfg_wp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"enforce_write_budget":false,"claim_mode":"advisory"}}"#,
            64,
        )
        .unwrap();
        assert!(!cfg_wp.write_policy.enforce_write_budget);
        assert_eq!(cfg_wp.write_policy.claim_mode, "advisory");
        let cfg_wp_sync = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"enforce_write_budget":true,"claim_mode":"sync"}}"#,
            64,
        )
        .unwrap();
        assert!(cfg_wp_sync.write_policy.enforce_write_budget);
        assert_eq!(cfg_wp_sync.write_policy.claim_mode, "sync");
        for bad_mode in ["bogus", "", "SYNC", "advisory "] {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "write_policy": {"claim_mode": bad_mode},
            });
            let err = EngineConfig::parse(&v.to_string(), 64)
                .expect_err("invalid claim_mode must fail")
                .to_string();
            assert!(err.contains("claim_mode"), "{err}");
        }
        // Durability class validation and temp_bucket normalization.
        let cfg_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"temp","temp_bucket":"  temp-b  "}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg_temp.write_policy.durability, "temp");
        assert_eq!(cfg_temp.write_policy.temp_bucket.as_deref(), Some("temp-b"));
        let cfg_blank_temp = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"temp_bucket":"   "}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg_blank_temp.write_policy.durability, "durable");
        assert!(cfg_blank_temp.write_policy.temp_bucket.is_none());
        for bad_dur in ["", "DURABLE", "Durable", "ephemeral", "durable "] {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "write_policy": {"durability": bad_dur},
            });
            let err = EngineConfig::parse(&v.to_string(), 64)
                .expect_err("invalid durability must fail")
                .to_string();
            assert!(err.contains("durability"), "{err}");
        }
        // durability_by_class: default map, explicit override, empty map
        // fallback, and validation of class keys/values.
        let cfg_map = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"durable","durability_by_class":{"auto":"durable","shared":"temp"}}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg_map.write_policy.durability_for_class("auto"), "durable");
        assert_eq!(cfg_map.write_policy.durability_for_class("shared"), "temp");
        assert_eq!(
            cfg_map.write_policy.durability_for_class("session"),
            "durable"
        );
        let cfg_empty_map = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","write_policy":{"durability":"temp","durability_by_class":{}}}"#,
            64,
        )
        .unwrap();
        assert!(cfg_empty_map.write_policy.durability_by_class.is_empty());
        assert_eq!(
            cfg_empty_map.write_policy.durability_for_class("auto"),
            "temp"
        );
        assert_eq!(
            cfg_empty_map.write_policy.durability_for_class("shared"),
            "temp"
        );
        for bad_class in ["other", "AUTO", "", "auto "] {
            let mut m = serde_json::Map::new();
            m.insert(bad_class.to_string(), json!("temp"));
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "write_policy": {"durability_by_class": Value::Object(m)},
            });
            let err = EngineConfig::parse(&v.to_string(), 64)
                .expect_err("invalid durability_by_class key must fail")
                .to_string();
            assert!(err.contains("durability_by_class"), "{err}");
        }
        for bad_value in ["DURABLE", "TEMP", "ephemeral", ""] {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "write_policy": {"durability_by_class": {"auto": bad_value}},
            });
            let err = EngineConfig::parse(&v.to_string(), 64)
                .expect_err("invalid durability_by_class value must fail")
                .to_string();
            assert!(err.contains("durability_by_class"), "{err}");
        }
        for bad_type in [
            json!({"auto": true}),
            json!({"auto": 1}),
            json!([]),
            json!("auto=temp"),
        ] {
            let v = json!({
                "endpoints": ["http://127.0.0.1:9100"],
                "bucket": "b1",
                "write_policy": {"durability_by_class": bad_type},
            });
            assert!(EngineConfig::parse(&v.to_string(), 64).is_err());
        }
    }

    #[test]
    fn ns_info_parse_and_epoch() {
        let mut ns =
            NsInfo::parse(r#"{"ns_id":"abc","fields":{"weights_epoch":"fenced","model_fp":"aa"}}"#)
                .unwrap();
        assert_eq!(ns.ns_id, "abc");
        assert_eq!(ns.none_hash_fp(), None);
        ns.set_none_hash_fp("ff");
        assert_eq!(ns.none_hash_fp().as_deref(), Some("ff"));
        let new_id = ns.recompute_for_epoch(3);
        assert_ne!(new_id, "abc");
        assert_eq!(ns.fields["weights_epoch"], json!("fenced:3"));
        let ns2 = NsInfo::parse(r#"{"ns_id":"x","fields":{}}"#).unwrap();
        assert_eq!(ns2.none_hash_fp(), None);
        assert_eq!(ns2.fields["none_hash_fp"], Value::Null);
        assert!(NsInfo::parse("{}").is_err());
        assert!(NsInfo::parse(r#"{"ns_id":"a"}"#).is_err());
        let mut ns3 = NsInfo {
            ns_id: "a".into(),
            fields: json!("not-object"),
        };
        assert_eq!(
            ns3.recompute_for_epoch(1),
            kvs3_common::ns::ns_id_from_fields(&json!("not-object"))
        );
        assert_eq!(ns3.none_hash_fp(), None);
    }

    // Environment override tests run in a child test process so setting the
    // process-wide variable cannot race with other EngineConfig::parse tests.
    const ENV_HELPER: &str = "transport_mode_env_child_helper";
    const ENV_BAD_HELPER: &str = "transport_mode_env_child_invalid_helper";

    #[test]
    #[ignore]
    fn transport_mode_env_child_helper() {
        let Ok(raw) = std::env::var("KVS3_TRANSPORT_MODE") else {
            // Helper invoked directly (e.g. --ignored): parent sets the env.
            return;
        };
        let cfg = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"enabled":false}}"#,
            64,
        )
        .expect("parse with env override");
        let expected = match raw.to_ascii_lowercase().as_str() {
            "get" => TransportMode::Get,
            "rdma" | "all" | "on" => TransportMode::Rdma,
            "http" | "off" => TransportMode::Http,
            other => panic!("unexpected mode {other}"),
        };
        assert_eq!(cfg.rdma.resolved_mode, expected);
        assert_eq!(cfg.rdma.mode.as_deref(), Some(expected.as_str()));
    }

    #[test]
    #[ignore]
    fn transport_mode_env_child_invalid_helper() {
        if std::env::var("KVS3_TEST_EXPECT_ERR").is_err() {
            return;
        }
        let res = EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:9100"],"bucket":"b1","rdma":{"mode":"http"}}"#,
            64,
        );
        let err = res.expect_err("invalid env mode must fail").to_string();
        assert!(err.contains("KVS3_TRANSPORT_MODE"), "{err}");
    }

    fn run_env_child(helper: &str, mode: &str, expect_err: bool) {
        let exe = std::env::current_exe().unwrap();
        let mut cmd = std::process::Command::new(exe);
        cmd.arg(helper)
            .arg("--ignored")
            .arg("--nocapture")
            .env("KVS3_TRANSPORT_MODE", mode);
        if expect_err {
            cmd.env("KVS3_TEST_EXPECT_ERR", "1");
        } else {
            cmd.env_remove("KVS3_TEST_EXPECT_ERR");
        }
        let output = cmd.output().expect("spawn child test");
        assert!(
            output.status.success(),
            "child {helper} mode={mode} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn transport_mode_env_override_and_invalid_values() {
        for mode in ["get", "rdma", "all", "on", "off", "http"] {
            run_env_child(ENV_HELPER, mode, false);
        }
        for bad in ["bogus", "", "enable"] {
            run_env_child(ENV_BAD_HELPER, bad, true);
        }
    }
}
