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
#[serde(default, deny_unknown_fields)]
pub struct NamespaceFields {
    pub model_fp: String,
    pub hash_algo: String,
    pub weights_epoch: String,
    pub weights_version_file: Option<String>,
    pub tenant_partition: Option<String>,
}

/// Default maximum byte size of one packed segment object (256 MiB).
pub const SEGMENT_MAX_BYTES_DEFAULT: u64 = 268_435_456;
/// Default maximum gap (in rows) that may be bridged inside one ranged GET.
pub const SEGMENT_GAP_MAX_ROWS_DEFAULT: u32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
            threads: 10,
            cpu_list: None,
            connections: 48,
            max_inflight_reads: 32,
            max_inflight_puts: 3,
            get_timeout_ms: 5000,
            put_timeout_ms: 20000,
            link_bytes_per_s: 11_500_000_000,
            fleet_size: 1,
            segment_max_chunks: 0,
            segment_max_bytes: SEGMENT_MAX_BYTES_DEFAULT,
            segment_gap_max_rows: SEGMENT_GAP_MAX_ROWS_DEFAULT,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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

/// Default KV class -> durability mapping (CS-04 all-durable default).
pub fn default_durability_by_class() -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("auto".to_string(), "durable".to_string());
    map.insert("session".to_string(), "durable".to_string());
    map.insert("shared".to_string(), "durable".to_string());
    map
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
            admission: "second_hit".to_string(),
            min_store_prompt_tokens: 2048,
            frontier_window_tokens: 32768,
            session_decode_blocks: false,
            prefix_closed: true,
            static_rate_bytes_s: 125_000_000,
            max_pending_bytes: 8_589_934_592,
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

/// Python tier-only backpressure block retained for strict config parsing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackpressureCfg {
    pub backpressure_cls: String,
    pub policy_cls: String,
    pub high_water_s: f64,
    pub low_water_s: f64,
    pub failure_threshold: Option<u64>,
}

/// RDMA transport configuration. Disabled by default so existing deployments
/// keep using the plain HTTP path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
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
            mode: "ttft".to_string(),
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
    pub rdma_capi_path: Option<String>,
    pub rdma_server_timeout_s: Option<u32>,
    pub mac_v2: Option<String>,
    pub mac_key_prev_file: Option<String>,
    pub segment_v1_unsafe: Option<bool>,
    pub rdma_unsafe: Option<bool>,
    pub prefetch_unsafe: Option<bool>,
    pub fenced_unversioned_unsafe: Option<bool>,
    pub fp_verify: Option<String>,
    pub catalog_urls: Option<Vec<String>>,
    pub control_tls: Option<String>,
    pub control_tls_ca: Option<String>,
    pub log_level: Option<String>,
}

impl FeaturesCfg {
    pub fn segment_v1_unsafe(&self) -> bool {
        self.segment_v1_unsafe.unwrap_or(false)
    }
    pub fn rdma_unsafe(&self) -> bool {
        self.rdma_unsafe.unwrap_or(false)
    }
    pub fn fenced_unversioned_unsafe(&self) -> bool {
        self.fenced_unversioned_unsafe.unwrap_or(false)
    }
    /// CS-01 default is "on".
    pub fn fp_verify(&self) -> &str {
        self.fp_verify.as_deref().unwrap_or("on")
    }
    pub fn rdma_capi_path(&self) -> &str {
        self.rdma_capi_path.as_deref().unwrap_or("")
    }
    pub fn rdma_server_timeout_s(&self) -> u32 {
        self.rdma_server_timeout_s.unwrap_or(10).clamp(1, 60)
    }
    pub fn mac_key_prev_file(&self) -> &str {
        self.mac_key_prev_file.as_deref().unwrap_or("")
    }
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
        let seg2_read = f.seg2_read.unwrap_or(false) && read_v2;
        let seg2_write = seg2_read && f.seg2_write.unwrap_or(false);
        Self {
            read_v2,
            read_stop,
            admission_v2,
            endpoint_on: endpoint_mode == "on",
            endpoint_observe: endpoint_mode == "observe",
            get_retries: f.get_retries.unwrap_or(0).min(3),
            tentative_wait_ms: f.tentative_wait_ms.unwrap_or(300).min(2000) as u64,
            rcv_lowat: f.rcv_lowat.unwrap_or(false),
            prefault: f.prefault.unwrap_or(false),
            cpu_auto_numa: f.cpu_auto_numa.unwrap_or(false),
            write_partial_grant: f.write_partial_grant.unwrap_or(false),
            hot_ready: f.hot_ready.unwrap_or(false),
            seg2_read,
            seg2_write,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineConfig {
    #[serde(rename = "type")]
    pub config_type: Option<String>,
    pub module_path: Option<String>,
    pub locality: Option<String>,
    pub access_mode: String,
    pub enable_kv_events: bool,
    pub backpressure: Option<BackpressureCfg>,
    pub trust_client_hints: Option<String>,
    pub gateway_hmac_key_file: Option<String>,
    pub allow_hybrid: bool,
    pub endpoints: Vec<String>,
    pub bucket: String,
    pub region: String,
    pub credentials_file: Option<String>,
    pub mac_key_file: Option<String>,
    pub catalog_token_file: Option<String>,
    pub catalog_meta_bucket: String,
    pub catalog_url: String,
    pub startup_probe: String,
    pub namespace: NamespaceFields,
    pub io: IoCfg,
    pub breaker: BreakerCfg,
    pub write_policy: WritePolicyCfg,
    pub tokens_per_chunk: u64,
    pub tp_size: usize,
    pub instance_id: String,
    pub row_bytes: usize,
    pub mla_single_copy: bool,
    pub rdma: RdmaConfig,
    pub read_policy: ReadPolicyCfg,
    pub features: FeaturesCfg,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            config_type: None,
            module_path: None,
            locality: None,
            access_mode: "readwrite".to_string(),
            enable_kv_events: false,
            backpressure: None,
            trust_client_hints: None,
            gateway_hmac_key_file: None,
            allow_hybrid: false,
            endpoints: Vec::new(),
            bucket: String::new(),
            region: "us-east-1".to_string(),
            credentials_file: None,
            mac_key_file: None,
            catalog_token_file: None,
            catalog_meta_bucket: "kvcat-meta".to_string(),
            catalog_url: String::new(),
            startup_probe: "warn".to_string(),
            namespace: NamespaceFields::default(),
            io: IoCfg::default(),
            breaker: BreakerCfg::default(),
            write_policy: WritePolicyCfg::default(),
            tokens_per_chunk: 0,
            tp_size: 1,
            instance_id: String::new(),
            row_bytes: 0,
            mla_single_copy: false,
            rdma: RdmaConfig::default(),
            read_policy: ReadPolicyCfg::default(),
            features: FeaturesCfg::default(),
        }
    }
}

impl EngineConfig {
    pub fn parse(json: &str, row_bytes: usize) -> Result<Self, String> {
        let raw: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if !raw.is_object() {
            return Err("config: expected object".into());
        }
        // Python TierConfig.parse requires prefill_cost whenever read_policy is
        // present and requires both cost keys when prefill_cost is present.
        if let Some(rp) = raw.get("read_policy").and_then(Value::as_object) {
            let pc = rp
                .get("prefill_cost")
                .and_then(Value::as_object)
                .ok_or_else(|| "read_policy.prefill_cost: is required".to_string())?;
            for k in ["a_s_per_tok", "b_s_per_tok2"] {
                if !pc.contains_key(k) {
                    return Err(format!("read_policy.prefill_cost.{k}: is required"));
                }
            }
        }
        let mut cfg: EngineConfig = serde_json::from_value(raw).map_err(|e| e.to_string())?;

        // Python tier-only compatibility fields (validated if present).
        if let Some(t) = cfg.config_type.as_deref() {
            if t != "RustFSKVTier" {
                return Err(format!("type: must be RustFSKVTier (got {t:?})"));
            }
        }
        if let Some(m) = cfg.module_path.as_deref() {
            if m != "kvs3.vllm_tier" {
                return Err(format!("module_path: must be kvs3.vllm_tier (got {m:?})"));
            }
        }
        if let Some(l) = cfg.locality.as_deref() {
            if !matches!(l, "LOCAL" | "REMOTE") {
                return Err(format!("locality: must be LOCAL or REMOTE (got {l:?})"));
            }
        }
        if !matches!(cfg.access_mode.as_str(), "read" | "write" | "readwrite") {
            return Err(format!(
                "access_mode: must be read, write or readwrite (got {:?})",
                cfg.access_mode
            ));
        }
        if let Some(bp) = &cfg.backpressure {
            if bp.backpressure_cls != "EMABackpressureDetector" {
                return Err(
                    "backpressure.backpressure_cls: must be EMABackpressureDetector".into(),
                );
            }
            if bp.policy_cls != "ThrottledDropPolicy" {
                return Err("backpressure.policy_cls: must be ThrottledDropPolicy".into());
            }
            if !bp.high_water_s.is_finite() || bp.high_water_s <= 0.0 {
                return Err("backpressure.high_water_s: must be > 0".into());
            }
            if !bp.low_water_s.is_finite()
                || bp.low_water_s < 0.0
                || bp.low_water_s > bp.high_water_s
            {
                return Err("backpressure.low_water_s: must be <= high_water_s".into());
            }
            if bp.failure_threshold == Some(0) {
                return Err("backpressure.failure_threshold: must be >= 1".into());
            }
        }
        if let Some(t) = cfg.trust_client_hints.as_deref() {
            if !matches!(t, "signed" | "all" | "none") {
                return Err("trust_client_hints: must be signed, all or none".into());
            }
        }
        if let Some(p) = cfg.gateway_hmac_key_file.as_deref() {
            if p.is_empty() {
                return Err("gateway_hmac_key_file: must be a non-empty string or null".into());
            }
        }

        // Python-generated engine values default to non-empty endpoints; the
        // reviewer-visible bug was accepting endpoints=[].
        if cfg.endpoints.is_empty() {
            return Err("endpoints: must be a non-empty list".into());
        }
        for (i, ep) in cfg.endpoints.iter().enumerate() {
            if !valid_endpoint(ep) {
                return Err(format!(
                    "endpoints[{i}]: must look like http://host[:port] without path (TLS/https is not supported): {ep:?}"
                ));
            }
        }
        if !valid_bucket(&cfg.bucket) {
            return Err(format!("bucket: invalid S3 bucket name ({:?})", cfg.bucket));
        }
        if cfg.region.is_empty() {
            return Err("region: must be a non-empty string".into());
        }
        for (name, val) in [
            ("credentials_file", &cfg.credentials_file),
            ("mac_key_file", &cfg.mac_key_file),
            ("catalog_token_file", &cfg.catalog_token_file),
        ] {
            if let Some(v) = val.as_deref() {
                if v.is_empty() {
                    return Err(format!("{name}: must be a non-empty string or null"));
                }
            }
        }
        if !valid_catalog_url(&cfg.catalog_url) {
            return Err(format!(
                "catalog_url: must look like http:// or https:// host:port without trailing slash ({:?})",
                cfg.catalog_url
            ));
        }
        if !matches!(cfg.startup_probe.as_str(), "warn" | "fail") {
            return Err("startup_probe: must be warn or fail".into());
        }
        if !valid_bucket(&cfg.catalog_meta_bucket) {
            return Err("catalog_meta_bucket: invalid S3 bucket name".into());
        }

        // namespace: reject unknown keys via serde; validate known fields.
        if cfg.namespace.model_fp.is_empty() {
            return Err("namespace.model_fp: is required".into());
        }
        if cfg.namespace.hash_algo != "sha256_cbor" {
            return Err("namespace.hash_algo: must be sha256_cbor".into());
        }
        if !matches!(cfg.namespace.weights_epoch.as_str(), "static" | "fenced") {
            return Err("namespace.weights_epoch: must be static or fenced".into());
        }
        if let Some(wvf) = cfg.namespace.weights_version_file.as_deref() {
            if wvf.is_empty() {
                return Err(
                    "namespace.weights_version_file: must be a non-empty string or null".into(),
                );
            }
        }

        // io ranges mirror Python TierConfig.parse. Omitted fields use the
        // Python defaults from IoCfg::default; explicit zeros are rejected
        // (except segment_max_bytes=0 which Python normalizes).
        let io = &mut cfg.io;
        if io.threads < 1 || io.threads > 64 {
            return Err(format!(
                "io.threads: out of range [1, 64] (got {})",
                io.threads
            ));
        }
        if io.connections < 1 || io.connections > 4096 {
            return Err(format!(
                "io.connections: out of range [1, 4096] (got {})",
                io.connections
            ));
        }
        if io.max_inflight_reads < 1 || io.max_inflight_reads > 256 {
            return Err(format!(
                "io.max_inflight_reads: out of range [1, 256] (got {})",
                io.max_inflight_reads
            ));
        }
        if io.max_inflight_puts < 1 {
            return Err("io.max_inflight_puts: out of range >= 1".into());
        }
        if !(100..=60000).contains(&io.get_timeout_ms) {
            return Err(format!(
                "io.get_timeout_ms: out of range [100, 60000] (got {})",
                io.get_timeout_ms
            ));
        }
        if !(100..=120000).contains(&io.put_timeout_ms) {
            return Err(format!(
                "io.put_timeout_ms: out of range [100, 120000] (got {})",
                io.put_timeout_ms
            ));
        }
        if io.link_bytes_per_s < 1 {
            return Err("io.link_bytes_per_s: out of range >= 1".into());
        }
        if io.fleet_size < 1 {
            return Err("io.fleet_size: out of range >= 1".into());
        }
        if io.segment_max_bytes == 0 {
            io.segment_max_bytes = SEGMENT_MAX_BYTES_DEFAULT;
        }
        if let Some(spec) = io.cpu_list.as_deref() {
            match parse_cpu_count(spec) {
                Some(n) if n >= io.threads => {}
                Some(_) => {
                    return Err("io.cpu_list: must contain at least io.threads cores".into());
                }
                None => return Err(format!("io.cpu_list: invalid cpu list ({spec:?})")),
            }
        }
        let puts_limit = io.max_inflight_puts.min(28 / io.fleet_size).max(1);
        io.max_inflight_puts = puts_limit;

        // breaker ranges.
        let br = &cfg.breaker;
        if !br.error_rate.is_finite() || !(0.0..=1.0).contains(&br.error_rate) {
            return Err("breaker.error_rate: out of range [0.0, 1.0]".into());
        }
        if !br.p99_s.is_finite() || br.p99_s <= 0.0 {
            return Err("breaker.p99_s: must be > 0".into());
        }
        if !br.open_s.is_finite() || br.open_s <= 0.0 {
            return Err("breaker.open_s: must be > 0".into());
        }

        // read_policy ranges (Python clamps gamma to 0.95*beta).
        let rp = &mut cfg.read_policy;
        if !matches!(rp.mode.as_str(), "ttft" | "throughput") {
            return Err("read_policy.mode: must be ttft or throughput".into());
        }
        if !rp.gamma.is_finite() || rp.gamma < 0.8 {
            return Err("read_policy.gamma: out of range >= 0.8".into());
        }
        if !rp.deadline_beta.is_finite() || rp.deadline_beta <= 0.0 {
            return Err("read_policy.deadline_beta: must be > 0".into());
        }
        let gamma_cap = 0.95 * rp.deadline_beta;
        if rp.gamma > gamma_cap {
            rp.gamma = gamma_cap;
        }
        if rp.deadline_cap_ms < 1 || rp.deadline_cap_ms > 50_000 {
            return Err("read_policy.deadline_cap_ms: must be in [1, 50000]".into());
        }
        if rp.deadline_floor_ms > rp.deadline_cap_ms {
            return Err("read_policy.deadline_floor_ms: must be <= deadline_cap_ms".into());
        }
        if !rp.ttft_budget_s.is_finite() || rp.ttft_budget_s <= 0.0 {
            return Err("read_policy.ttft_budget_s: must be > 0".into());
        }
        if !rp.t_fixed_s.is_finite() || rp.t_fixed_s < 0.0 {
            return Err("read_policy.t_fixed_s: out of range >= 0".into());
        }
        if !rp.h2d_bytes_per_s_per_gpu.is_finite() || rp.h2d_bytes_per_s_per_gpu < 1.0 {
            return Err("read_policy.h2d_bytes_per_s_per_gpu: out of range >= 1".into());
        }
        if rp.prefetch_window != 0 {
            return Err(
                "read_policy.prefetch_window: scratch prefetch was removed (DP-17); the key is kept for compatibility and must be 0"
                    .into(),
            );
        }
        if !rp.prefill_cost.a_s_per_tok.is_finite()
            || rp.prefill_cost.a_s_per_tok < 0.0
            || !rp.prefill_cost.b_s_per_tok2.is_finite()
            || rp.prefill_cost.b_s_per_tok2 < 0.0
        {
            return Err("read_policy.prefill_cost: values must be >= 0".into());
        }

        // write_policy ranges/validation.
        let wp = &mut cfg.write_policy;
        if !matches!(wp.admission.as_str(), "second_hit" | "always") {
            return Err("write_policy.admission: must be second_hit or always".into());
        }
        match wp.claim_mode.as_str() {
            "sync" | "advisory" => {}
            other => {
                return Err(format!(
                    "write_policy.claim_mode must be \"sync\" or \"advisory\" (got \"{other}\")"
                ));
            }
        }
        match wp.durability.as_str() {
            "durable" | "temp" => {}
            other => {
                return Err(format!(
                    "write_policy.durability must be \"durable\" or \"temp\" (got \"{other}\")"
                ));
            }
        }
        for (class, durability) in &wp.durability_by_class {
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
        if wp.static_rate_bytes_s < 1 {
            return Err("write_policy.static_rate_bytes_s: out of range >= 1".into());
        }
        wp.temp_bucket = wp
            .temp_bucket
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // rdma validation + mode resolution.
        if cfg.rdma.transfer_timeout_ms < 1 {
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

        // Derive runtime layout fields (Python to_json emits derived keys; the
        // constructor row_bytes argument remains the fallback for callers that
        // omit the derived key).
        if cfg.row_bytes == 0 {
            cfg.row_bytes = row_bytes;
        }
        if cfg.tp_size == 0 {
            return Err("tp_size: out of range >= 1".into());
        }
        if cfg.tokens_per_chunk == 0 {
            cfg.tokens_per_chunk = 1;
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
        let allowed_url = |u: &str| {
            (u.starts_with("http://") || (tls_on && u.starts_with("https://")))
                && valid_catalog_url(u)
        };
        if !allowed_url(&cfg.catalog_url) {
            if cfg.catalog_url.starts_with("https://") && !tls_on {
                return Err(
                    "catalog_url uses https:// but features.control_tls is off; set control_tls=on"
                        .into(),
                );
            }
            return Err("catalog_url must use http:// or https:// host:port".into());
        }
        if let Some(urls) = &cfg.features.catalog_urls {
            if urls.len() > 8 {
                return Err("features.catalog_urls allows at most 8 endpoints".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            for u in urls {
                if !allowed_url(u) {
                    return Err(format!(
                        "features.catalog_urls entry {u} requires http:// or https:// host:port with control_tls=on"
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
        if let Some(v) = cfg.features.mac_v2.as_deref() {
            if !matches!(v, "off" | "write" | "require") {
                crate::logging::log_raw(format!(
                    "kvs3-engine: unknown features.mac_v2 '{v}', using off"
                ));
            } else if v != "off"
                && cfg.mac_key_file.is_none()
                && std::env::var_os("KVS3_MAC_KEY").is_none()
            {
                return Err(
                    "features.mac_v2: write/require requires mac_key_file or KVS3_MAC_KEY".into(),
                );
            }
        }
        if let Some(level) = cfg.features.log_level.as_deref() {
            if !matches!(level, "debug" | "info" | "warn" | "error") {
                crate::logging::log_raw(format!(
                    "kvs3-engine: unknown features.log_level '{level}', using info"
                ));
            }
        }
        let fp_verify = cfg.features.fp_verify();
        if !matches!(fp_verify, "off" | "on" | "strict") {
            return Err("features.fp_verify: must be off, on or strict".into());
        }
        if cfg.namespace.weights_epoch == "fenced" && fp_verify == "off" {
            return Err(
                "features.fp_verify: off is not allowed with namespace.weights_epoch=fenced".into(),
            );
        }
        Ok(cfg)
    }
}

fn valid_endpoint(ep: &str) -> bool {
    let Some(rest) = ep.strip_prefix("http://") else {
        return false;
    };
    !rest.is_empty() && !rest.contains('/') && !rest.chars().any(char::is_whitespace)
}

fn valid_catalog_url(u: &str) -> bool {
    let rest = u
        .strip_prefix("http://")
        .or_else(|| u.strip_prefix("https://"))
        .unwrap_or("");
    if rest.is_empty() || rest.contains('/') || rest.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((host, port)) = rest.rsplit_once(':') else {
        return false;
    };
    !host.is_empty() && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit())
}

fn valid_bucket(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 3 || b.len() > 63 {
        return false;
    }
    let ok_edge = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    if !ok_edge(b[0]) || !ok_edge(b[b.len() - 1]) {
        return false;
    }
    b[1..b.len() - 1]
        .iter()
        .all(|&c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn parse_cpu_count(spec: &str) -> Option<usize> {
    if spec.trim().is_empty() {
        return None;
    }
    let mut seen = std::collections::BTreeSet::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        if let Some((a, b)) = part.split_once('-') {
            if !a.bytes().all(|c| c.is_ascii_digit()) || !b.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let lo: usize = a.parse().ok()?;
            let hi: usize = b.parse().ok()?;
            if lo > hi || hi - lo > 100_000 {
                return None;
            }
            for c in lo..=hi {
                seen.insert(c);
            }
        } else {
            if !part.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            seen.insert(part.parse::<usize>().ok()?);
        }
    }
    Some(seen.len())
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
