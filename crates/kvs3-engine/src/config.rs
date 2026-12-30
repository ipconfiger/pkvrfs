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

/// Read policy thresholds/coefficients (data-plane DP-03/DP-04). Mirrors the
/// JSON sent by the Python tier.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PrefillCostCfg {
    pub a_s_per_tok: f64,
    pub b_s_per_tok2: f64,
}

impl Default for PrefillCostCfg {
    fn default() -> Self {
        Self {
            a_s_per_tok: 0.0,
            b_s_per_tok2: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ReadPolicyCfg {
    pub mode: String,
    pub gamma: f64,
    pub min_load_tokens: u64,
    pub deadline_beta: f64,
    pub deadline_floor_ms: u64,
    pub deadline_cap_ms: u64,
    pub ttft_budget_s: f64,
    pub t_fixed_s: f64,
    pub h2d_bytes_per_s_per_gpu: f64,
    pub prefill_cost: PrefillCostCfg,
    pub prefetch_window: u64,
}

impl Default for ReadPolicyCfg {
    fn default() -> Self {
        Self {
            mode: String::new(),
            gamma: 0.85,
            min_load_tokens: 2048,
            deadline_beta: 1.0,
            deadline_floor_ms: 300,
            deadline_cap_ms: 20_000,
            ttft_budget_s: 10.0,
            t_fixed_s: 0.05,
            h2d_bytes_per_s_per_gpu: 25_000_000_000.0,
            prefill_cost: PrefillCostCfg::default(),
            prefetch_window: 0,
        }
    }
}

/// Feature switches (data-plane §1.4 / §3.6). Unknown values fall back to the
/// defaults instead of failing startup (ADR-19 tolerant container).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FeaturesCfg {
    pub read_exec: Option<String>,
    pub read_stop: Option<bool>,
    pub admission_bw: Option<String>,
    pub endpoint_health: Option<String>,
    pub get_retries: Option<u32>,
    pub tentative_wait_ms: Option<u32>,
    pub rcv_lowat: Option<bool>,
    pub prefault: Option<bool>,
    pub cpu_auto_numa: Option<bool>,
    pub write_partial_grant: Option<bool>,
    pub hot_ready: Option<bool>,
    pub seg2_read: Option<bool>,
    pub seg2_write: Option<bool>,
    pub rdma: Option<String>,
    pub mac_v2: Option<String>,
    pub catalog_urls: Option<Vec<String>>,
    pub control_tls: Option<String>,
    pub control_tls_ca: Option<String>,
}

/// Resolved, read-only feature decisions used on hot paths.
#[derive(Debug, Clone, Copy)]
pub struct Feat {
    pub read_v2: bool,
    pub read_stop: bool,
    pub admission_v2: bool,
    pub endpoint_on: bool,
    pub endpoint_observe: bool,
    pub get_retries: u32,
    pub tentative_wait_ms: u64,
    pub rcv_lowat: bool,
    pub prefault: bool,
    pub cpu_auto_numa: bool,
    pub write_partial_grant: bool,
    pub hot_ready: bool,
    pub seg2_read: bool,
    pub seg2_write: bool,
}

impl Feat {
    /// Resolve configuration strings once at EngineConfig::parse time.
    pub fn resolve(f: &FeaturesCfg, cfg: &EngineConfig) -> Self {
        let rdma_http = cfg.rdma.resolved_mode == TransportMode::Http;
        let seg_max_ok = cfg.io.segment_max_chunks < 2;
        let req_v2 = f.read_exec.as_deref() == Some("v2");
        let read_v2 = req_v2 && rdma_http && seg_max_ok;
        let read_stop = read_v2 && f.read_stop.unwrap_or(false);
        let admission_v2 = read_v2 && read_stop && f.admission_bw.as_deref() == Some("v2");
        let endpoint_mode = match f.endpoint_health.as_deref() {
            Some("on") => "on",
            Some("observe") => "observe",
            Some("off") => "off",
            _ => "observe",
        };
        Self {
            read_v2,
            read_stop,
            admission_v2,
            endpoint_on: endpoint_mode == "on",
            endpoint_observe: endpoint_mode == "observe",
            get_retries: f.get_retries.unwrap_or(0).min(3),
            tentative_wait_ms: f.tentative_wait_ms.unwrap_or(300) as u64,
            rcv_lowat: f.rcv_lowat.unwrap_or(false),
            prefault: f.prefault.unwrap_or(false),
            cpu_auto_numa: f.cpu_auto_numa.unwrap_or(false),
            write_partial_grant: f.write_partial_grant.unwrap_or(false),
            hot_ready: f.hot_ready.unwrap_or(false),
            seg2_read: f.seg2_read.unwrap_or(false),
            seg2_write: f.seg2_read.unwrap_or(false) && f.seg2_write.unwrap_or(false),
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
    #[serde(default)]
    pub read_policy: ReadPolicyCfg,
    #[serde(default)]
    pub features: FeaturesCfg,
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
        let tls_on = match cfg.features.control_tls.as_deref() {
            None | Some("off") => false,
            Some("on") => true,
            Some(other) => {
                crate::logging::log_raw(format!(
                    "kvs3-engine: unknown features.control_tls '{other}', treating as off"
                ));
                false
            }
        };
        let allowed_url =
            |u: &str| u.starts_with("http://") || (tls_on && u.starts_with("https://"));
        if !cfg.catalog_url.is_empty() && !allowed_url(&cfg.catalog_url) {
            if cfg.catalog_url.starts_with("https://") {
                return Err(
                    "catalog_url uses https:// but features.control_tls is off; set control_tls=on"
                        .into(),
                );
            }
            return Err("catalog_url must use http:// or https://".into());
        }
        if let Some(urls) = &cfg.features.catalog_urls {
            if urls.len() > 8 {
                return Err("features.catalog_urls allows at most 8 endpoints".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            for u in urls {
                if !allowed_url(u) {
                    return Err(format!(
                        "features.catalog_urls entry {u} requires http:// or https:// with control_tls=on"
                    ));
                }
                if !seen.insert(u.trim_end_matches('/').to_string()) {
                    return Err(format!("features.catalog_urls duplicate endpoint: {u}"));
                }
            }
        }
        if tls_on {
            if let Some(ca) = cfg.features.control_tls_ca.as_deref() {
                if !ca.trim().is_empty() && std::fs::read(ca).is_err() {
                    return Err(format!("features.control_tls_ca {ca} is not readable"));
                }
            }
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
        if cfg.read_policy.deadline_floor_ms == 0 {
            cfg.read_policy.deadline_floor_ms = 300;
        }
        if cfg.read_policy.deadline_cap_ms == 0 {
            cfg.read_policy.deadline_cap_ms = 20_000;
        }
        if cfg.read_policy.h2d_bytes_per_s_per_gpu <= 0.0 {
            cfg.read_policy.h2d_bytes_per_s_per_gpu = 25_000_000_000.0;
        }
        // Breaker::p99_s remains parseable but is ignored when endpoint health
        // is enforced (DP-06, ADR-06); keep the value for the default path.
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

    /// CS-05 fenced namespace identity: epoch, kvcat generation, version and
    /// recomputed model fingerprint all enter the namespace id.
    pub fn recompute_weights_id(&mut self, id: &crate::fence::WeightsId) -> String {
        if let Some(obj) = self.fields.as_object_mut() {
            obj.insert(
                "weights_epoch".to_string(),
                Value::String(format!("fenced:{}", id.epoch)),
            );
            if id.gen.is_empty() {
                obj.remove("kvcat_generation");
            } else {
                obj.insert(
                    "kvcat_generation".to_string(),
                    Value::String(id.gen.clone()),
                );
            }
            if id.version.is_empty() {
                obj.remove("weights_version");
            } else {
                obj.insert(
                    "weights_version".to_string(),
                    Value::String(id.version.clone()),
                );
            }
            if id.fp.is_empty() {
                obj.remove("model_fp");
            } else {
                obj.insert("model_fp".to_string(), Value::String(id.fp.clone()));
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
#[path = "tests/config.rs"]
mod tests;
