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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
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
}

/// RDMA GET transport configuration. Disabled by default so existing
/// deployments keep using the plain HTTP path.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RdmaConfig {
    pub enabled: bool,
    pub agent_name: Option<String>,
    pub transfer_timeout_ms: u64,
    pub release_margin_ms: u64,
    pub require: bool,
}

impl Default for RdmaConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            agent_name: None,
            transfer_timeout_ms: 60_000,
            release_margin_ms: 5_000,
            require: false,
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
        if cfg.write_policy.static_rate_bytes_s == 0 {
            cfg.write_policy.static_rate_bytes_s = 125_000_000;
        }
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
        assert_eq!(cfg.write_policy.static_rate_bytes_s, 125_000_000);
        assert_eq!(cfg.write_policy.max_pending_bytes, 0);
        assert_eq!(cfg.row_bytes, 4096);
        assert_eq!(cfg.tp_size, 1);
        assert_eq!(cfg.region, "us-east-1");
        assert_eq!(cfg.startup_probe, "warn");
        assert!(!cfg.rdma.enabled);
        assert!(cfg.rdma.agent_name.is_none());
        assert_eq!(cfg.rdma.transfer_timeout_ms, 60_000);
        assert_eq!(cfg.rdma.release_margin_ms, 5_000);
        assert!(!cfg.rdma.require);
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
        let cfg2 = EngineConfig::parse(r#"{"row_bytes":8,"tp_size":4,"region":"eu-west-1","startup_probe":"fail","io":{"threads":2}}"#, 4096).unwrap();
        assert_eq!(cfg2.row_bytes, 8);
        assert_eq!(cfg2.tp_size, 4);
        assert_eq!(cfg2.io.threads, 2);
        assert_eq!(cfg2.region, "eu-west-1");
        assert_eq!(cfg2.startup_probe, "fail");
        assert_eq!(BreakerCfg::default().open_s, 30.0);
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
}
