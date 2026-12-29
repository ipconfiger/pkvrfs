use serde::{Deserialize, Serialize};

fn d_listen() -> String {
    "127.0.0.1:7070".into()
}
fn d_usage_source() -> String {
    "statvfs".into()
}
fn d_write_meter_source() -> String {
    "smart_log".into()
}
fn d_hw() -> f64 {
    0.85
}
fn d_lw() -> f64 {
    0.75
}
fn d_ew() -> f64 {
    0.92
}
fn d_grace() -> u64 {
    60
}
fn d_temp_ttl_s() -> u64 {
    3600
}
fn d_temp_grace_s() -> u64 {
    60
}

fn deserialize_temp_bucket<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<String>::deserialize(deserializer)?;
    Ok(raw
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .map(str::to_string))
}
fn d_link() -> u64 {
    11_500_000_000
}
fn d_region() -> String {
    "us-east-1".into()
}
fn d_burst() -> u64 {
    2_000_000_000_000
}
fn d_static_write() -> u64 {
    125_000_000
}
fn d_dwpd_budget() -> f64 {
    1.0
}
fn d_s3_timeout_ms() -> u64 {
    10_000
}
fn d_delta_log_capacity() -> usize {
    8_000
}
fn d_verify_max_queue() -> usize {
    4_096
}
fn d_verify_max_attempts() -> u32 {
    5
}
fn d_true() -> bool {
    true
}
fn d_s3_max_idle() -> usize {
    16
}
fn d_s3_max_conn_age_s() -> u64 {
    55
}
fn d_trash_grace_s() -> u64 {
    300
}
fn d_ns_reclaim_idle_s() -> u64 {
    3600
}
fn d_verify_concurrency() -> usize {
    4
}
fn d_verify_interval_ms() -> u64 {
    1000
}
fn d_verify_timeout_ms() -> u64 {
    5000
}
fn d_snapshot_build_interval_ms() -> u64 {
    500
}
fn d_gc_max_tombstones() -> usize {
    2000
}
fn d_gc_max_purges_per_tick() -> usize {
    2000
}
fn d_gc_delete_concurrency() -> usize {
    4
}
fn d_gc_delete_batch_keys() -> usize {
    500
}
fn d_delta_resync_max_keys() -> usize {
    100_000
}
fn d_persist_interval_s() -> u64 {
    30
}
fn d_persist_full_interval_s() -> u64 {
    300
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub listen: String,
    pub s3_endpoint: String,
    pub s3_bucket: String,
    /// Optional separate bucket for temp-durability objects. None/empty keeps
    /// temp objects in s3_bucket (only TTL/grace behavior differs).
    #[serde(default, deserialize_with = "deserialize_temp_bucket")]
    pub temp_bucket: Option<String>,
    /// Temp durability TTL in seconds (0 disables TTL expiry).
    #[serde(default = "d_temp_ttl_s")]
    pub temp_ttl_s: u64,
    /// Purge grace in seconds for temp tombstones (0 purges immediately).
    #[serde(default = "d_temp_grace_s")]
    pub temp_grace_s: u64,
    pub kvcat_meta_bucket: String,
    pub usage_source: String,
    pub write_meter_source: String,
    pub volumes: Vec<String>,
    pub hw: f64,
    pub lw: f64,
    pub ew: f64,
    pub grace_s: u64,
    pub link_bytes_per_s: u64,
    pub auth_token: Option<String>,
    pub auth_token_file: Option<String>,
    pub admin_token: Option<String>,
    pub admin_token_file: Option<String>,
    #[serde(default)]
    pub insecure: bool,
    pub region: String,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    pub w_avg_bytes_per_s: Option<f64>,
    pub write_burst_bytes: u64,
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub bucket_quota_bytes: Option<u64>,
    pub write_static_rate_bytes_s: u64,
    pub dwpd_budget: f64,
    #[serde(default)]
    pub ec_factor: Option<f64>,
    #[serde(default = "d_s3_timeout_ms")]
    pub s3_timeout_ms: u64,
    #[serde(default = "d_delta_log_capacity")]
    pub delta_log_capacity: usize,
    #[serde(default = "d_true")]
    pub verify_enabled: bool,
    #[serde(default = "d_verify_max_queue")]
    pub verify_max_queue: usize,
    #[serde(default = "d_verify_max_attempts")]
    pub verify_max_attempts: u32,
    #[serde(default = "d_verify_concurrency")]
    pub verify_concurrency: usize,
    #[serde(default = "d_verify_interval_ms")]
    pub verify_interval_ms: u64,
    #[serde(default = "d_verify_timeout_ms")]
    pub verify_timeout_ms: u64,
    #[serde(default = "d_snapshot_build_interval_ms")]
    pub snapshot_build_interval_ms: u64,
    #[serde(default = "d_gc_max_tombstones")]
    pub gc_max_tombstones_per_tick: usize,
    #[serde(default = "d_gc_max_purges_per_tick")]
    pub gc_max_purges_per_tick: usize,
    /// Maximum number of concurrent S3 DeleteObjects batches within one GC
    /// tick (1 = legacy serial delete loop).
    #[serde(default = "d_gc_delete_concurrency")]
    pub gc_delete_concurrency: usize,
    /// Keys per S3 DeleteObjects batch during due-tombstone purge.
    #[serde(default = "d_gc_delete_batch_keys")]
    pub gc_delete_batch_keys: usize,
    /// Maximum number of distinct keys that a merged delta may contain
    /// before kvcat answers 410 (too_far_behind) so clients reload the binary
    /// snapshot instead of merging/serializing an oversized delta. 0 disables.
    #[serde(default = "d_delta_resync_max_keys")]
    pub delta_resync_max_keys: usize,
    #[serde(default = "d_trash_grace_s")]
    pub trash_grace_s: u64,
    #[serde(default = "d_ns_reclaim_idle_s")]
    pub ns_reclaim_idle_s: u64,
    #[serde(default = "d_s3_max_idle")]
    pub s3_max_idle_conns: usize,
    #[serde(default = "d_true")]
    pub s3_keepalive: bool,
    #[serde(default = "d_s3_max_conn_age_s")]
    pub s3_max_conn_age_s: u64,
    /// Incremental (WAL) persistence interval in seconds. 0 falls back to the
    /// default (30s) to avoid a busy persistence loop.
    #[serde(default = "d_persist_interval_s")]
    pub persist_interval_s: u64,
    /// Full state-latest persistence interval in seconds. 0 disables periodic
    /// full persists (incremental WAL only; shutdown still flushes full).
    #[serde(default = "d_persist_full_interval_s")]
    pub persist_full_interval_s: u64,
    /// Raw `[features]` table (CP-01). Unknown keys warn, wrong types fail.
    #[serde(default)]
    pub features: toml::Table,
    /// Typed features parsed from `features` (not serialized).
    #[serde(skip)]
    pub parsed_features: crate::features::Features,
    /// Non-fatal feature warnings collected during parsing.
    #[serde(skip)]
    pub feature_warnings: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: d_listen(),
            s3_endpoint: String::new(),
            s3_bucket: String::new(),
            temp_bucket: None,
            temp_ttl_s: d_temp_ttl_s(),
            temp_grace_s: d_temp_grace_s(),
            kvcat_meta_bucket: String::new(),
            usage_source: d_usage_source(),
            write_meter_source: d_write_meter_source(),
            volumes: Vec::new(),
            hw: d_hw(),
            lw: d_lw(),
            ew: d_ew(),
            grace_s: d_grace(),
            link_bytes_per_s: d_link(),
            auth_token: None,
            auth_token_file: None,
            admin_token: None,
            admin_token_file: None,
            insecure: false,
            region: d_region(),
            access_key: None,
            secret_key: None,
            w_avg_bytes_per_s: None,
            write_burst_bytes: d_burst(),
            total_bytes: None,
            bucket_quota_bytes: None,
            write_static_rate_bytes_s: d_static_write(),
            dwpd_budget: d_dwpd_budget(),
            ec_factor: None,
            s3_timeout_ms: d_s3_timeout_ms(),
            delta_log_capacity: d_delta_log_capacity(),
            verify_enabled: true,
            verify_max_queue: d_verify_max_queue(),
            verify_max_attempts: d_verify_max_attempts(),
            verify_concurrency: d_verify_concurrency(),
            verify_interval_ms: d_verify_interval_ms(),
            verify_timeout_ms: d_verify_timeout_ms(),
            snapshot_build_interval_ms: d_snapshot_build_interval_ms(),
            gc_max_tombstones_per_tick: d_gc_max_tombstones(),
            gc_max_purges_per_tick: d_gc_max_purges_per_tick(),
            gc_delete_concurrency: d_gc_delete_concurrency(),
            gc_delete_batch_keys: d_gc_delete_batch_keys(),
            delta_resync_max_keys: d_delta_resync_max_keys(),
            trash_grace_s: d_trash_grace_s(),
            ns_reclaim_idle_s: d_ns_reclaim_idle_s(),
            s3_max_idle_conns: d_s3_max_idle(),
            s3_keepalive: true,
            s3_max_conn_age_s: d_s3_max_conn_age_s(),
            persist_interval_s: d_persist_interval_s(),
            persist_full_interval_s: d_persist_full_interval_s(),
            features: toml::Table::new(),
            parsed_features: crate::features::Features::default(),
            feature_warnings: Vec::new(),
        }
    }
}

impl Config {
    pub fn from_toml_str(s: &str) -> Result<Self, String> {
        let mut cfg: Self = toml::from_str(s).map_err(|e| e.to_string())?;
        // Empty/whitespace-only temp_bucket is treated as unset.
        cfg.temp_bucket = cfg
            .temp_bucket
            .as_deref()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(str::to_string);
        let (parsed, warnings) = crate::features::parse(&cfg.features)?;
        cfg.parsed_features = parsed;
        cfg.feature_warnings = warnings;
        Ok(cfg)
    }

    pub fn unknown_feature_warnings(&self) -> usize {
        self.feature_warnings
            .iter()
            .filter(|w| w.starts_with("config_unknown_feature"))
            .count()
    }

    pub fn total_capacity_bytes(&self) -> u64 {
        self.total_bytes.unwrap_or(20 * 7_680_000_000_000u64)
    }

    pub fn w_avg(&self) -> f64 {
        self.w_avg_bytes_per_s.unwrap_or_else(|| {
            // 20 x 7.68 TB x 1 DWPD x 0.7 / (1.25 x 86400) ~= 1.0 GB/s
            20.0 * 7.68e12 * self.dwpd_budget * 0.7 / (1.25 * 86400.0)
        })
    }

    pub fn ec_factor(&self) -> f64 {
        self.ec_factor.unwrap_or(1.25).max(1.0)
    }

    /// Effective incremental WAL cadence in seconds. 0 means the default (30s).
    pub fn persist_interval_secs(&self) -> u64 {
        if self.persist_interval_s == 0 {
            d_persist_interval_s()
        } else {
            self.persist_interval_s
        }
    }

    /// Full state-latest cadence in seconds. 0 disables periodic full persists.
    pub fn persist_full_interval_secs(&self) -> u64 {
        self.persist_full_interval_s
    }

    /// Load token files into memory (called by main before serving).
    pub fn load_token_files(&mut self) -> Result<(), String> {
        if let Some(path) = self.auth_token_file.clone() {
            self.auth_token = Some(read_token_file(&path)?);
        }
        if let Some(path) = self.admin_token_file.clone() {
            self.admin_token = Some(read_token_file(&path)?);
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.insecure {
            let data_tok = self
                .auth_token
                .as_deref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let admin_tok = self
                .admin_token
                .as_deref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if data_tok.is_none() && self.auth_token_file.is_none() {
                return Err(
                    "auth_token or auth_token_file is required (use insecure=true only for tests)"
                        .into(),
                );
            }
            if admin_tok.is_none() && self.admin_token_file.is_none() {
                return Err(
                    "admin_token or admin_token_file is required and must differ from data token"
                        .into(),
                );
            }
            if let (Some(d), Some(a)) = (data_tok.as_ref(), admin_tok.as_ref()) {
                if d == a {
                    return Err("admin token must differ from data token".into());
                }
            }
        }
        if self.s3_endpoint.is_empty() {
            return Err("s3_endpoint is required".into());
        }
        if self.s3_bucket.is_empty() {
            return Err("s3_bucket is required".into());
        }
        if self.kvcat_meta_bucket.is_empty() {
            return Err("kvcat_meta_bucket is required".into());
        }
        for (name, v) in [
            ("hw", self.hw),
            ("lw", self.lw),
            ("ew", self.ew),
            ("dwpd_budget", self.dwpd_budget),
        ] {
            if !v.is_finite() {
                return Err(format!("{name} must be finite"));
            }
        }
        if let Some(v) = self.w_avg_bytes_per_s {
            if !v.is_finite() {
                return Err("w_avg_bytes_per_s must be finite".into());
            }
        }
        if let Some(v) = self.ec_factor {
            if !v.is_finite() {
                return Err("ec_factor must be finite".into());
            }
        }
        if !(0.0..=1.0).contains(&self.hw)
            || !(0.0..=1.0).contains(&self.lw)
            || !(0.0..=1.0).contains(&self.ew)
        {
            return Err("watermarks must be in [0,1]".into());
        }
        if !(self.lw <= self.hw && self.hw <= self.ew) {
            return Err("watermarks must satisfy lw <= hw <= ew".into());
        }
        if self.link_bytes_per_s == 0 {
            return Err("link_bytes_per_s must be > 0".into());
        }
        if self.s3_timeout_ms == 0 {
            return Err("s3_timeout_ms must be > 0".into());
        }
        if self.delta_log_capacity == 0 {
            return Err("delta_log_capacity must be > 0".into());
        }
        if self.verify_concurrency == 0 {
            return Err("verify_concurrency must be > 0".into());
        }
        if self.verify_max_queue == 0 {
            return Err("verify_max_queue must be >= 1".into());
        }
        if self.dwpd_budget < 0.0 {
            return Err("dwpd_budget must be >= 0".into());
        }
        if self.gc_max_tombstones_per_tick == 0 || self.gc_max_tombstones_per_tick > 1_000_000 {
            return Err("gc_max_tombstones_per_tick must be in 1..=1000000".into());
        }
        if self.gc_max_purges_per_tick == 0 || self.gc_max_purges_per_tick > 1_000_000 {
            return Err("gc_max_purges_per_tick must be in 1..=1000000".into());
        }
        if self.gc_delete_concurrency == 0 || self.gc_delete_concurrency > 16 {
            return Err("gc_delete_concurrency must be in 1..=16".into());
        }
        if !(100..=1000).contains(&self.gc_delete_batch_keys) {
            return Err("gc_delete_batch_keys must be in 100..=1000".into());
        }
        if self.delta_resync_max_keys > 1_000_000 {
            return Err("delta_resync_max_keys must be in 0..=1000000 (0 disables)".into());
        }
        if !matches!(self.usage_source.as_str(), "statvfs" | "accounted" | "mock") {
            return Err("usage_source must be statvfs, accounted or mock".into());
        }
        if !matches!(self.write_meter_source.as_str(), "smart_log" | "mock") {
            return Err("write_meter_source must be smart_log or mock".into());
        }
        Ok(())
    }
}

fn read_token_file(path: &str) -> Result<String, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let st = std::fs::metadata(path).map_err(|e| format!("token file {path}: {e}"))?;
        if !st.is_file() {
            return Err(format!("token file {path}: not a regular file"));
        }
        if st.permissions().mode() & 0o777 != 0o600 {
            return Err(format!("token file {path}: permissions must be 0600"));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("token file {path}: {e}"))?;
    let tok = text.trim().to_string();
    if tok.is_empty() {
        return Err(format!("token file {path}: empty token"));
    }
    Ok(tok)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c = Config::default();
        assert_eq!(c.listen, "127.0.0.1:7070");
        assert_eq!(c.hw, 0.85);
        assert!(c.temp_bucket.is_none());
        assert_eq!(c.temp_ttl_s, 3600);
        assert_eq!(c.temp_grace_s, 60);
        assert_eq!(c.persist_interval_s, 30);
        assert_eq!(c.persist_full_interval_s, 300);
        assert_eq!(c.persist_interval_secs(), 30);
        assert_eq!(c.persist_full_interval_secs(), 300);
        assert!((c.w_avg() - 995_700_000.0).abs() < 2_000_000.0);
        assert!(c.validate().is_err());
        let c2 = Config {
            s3_endpoint: "http://x:9000".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            auth_token: Some("tok".into()),
            admin_token: Some("admin".into()),
            ..Default::default()
        };
        assert!(c2.validate().is_ok());
        let missing_admin = Config {
            admin_token: None,
            ..c2.clone()
        };
        assert!(missing_admin.validate().is_err());
        let same_tokens = Config {
            admin_token: Some("tok".into()),
            ..c2.clone()
        };
        assert!(same_tokens.validate().unwrap_err().contains("differ"));
        let insecure = Config {
            insecure: true,
            ..c2.clone()
        };
        assert!(insecure.validate().is_ok());
        let no_tok = Config {
            auth_token: None,
            ..c2.clone()
        };
        assert!(no_tok.validate().unwrap_err().contains("auth_token"));
        assert_eq!(c2.total_capacity_bytes(), 20 * 7_680_000_000_000);
        let c3 = Config {
            total_bytes: Some(100),
            w_avg_bytes_per_s: Some(5.0),
            ..c2.clone()
        };
        assert_eq!(c3.total_capacity_bytes(), 100);
        assert_eq!(c3.w_avg(), 5.0);
        let mut bad = c2.clone();
        bad.hw = 0.5;
        bad.lw = 0.6;
        assert!(bad.validate().unwrap_err().contains("lw <= hw"));
        bad = c2.clone();
        bad.ew = 1.2;
        assert!(bad.validate().is_err());
        bad = c2.clone();
        bad.link_bytes_per_s = 0;
        assert!(bad.validate().is_err());
        let parsed = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n",
        )
        .unwrap();
        assert_eq!(parsed.s3_endpoint, "http://x");
        assert_eq!(parsed.s3_timeout_ms, 10_000);
        assert_eq!(parsed.delta_log_capacity, 8_000);
        assert_eq!(parsed.delta_resync_max_keys, 100_000);
        assert_eq!(parsed.gc_max_tombstones_per_tick, 2000);
        assert_eq!(parsed.gc_max_purges_per_tick, 2000);
        assert_eq!(parsed.gc_delete_concurrency, 4);
        assert_eq!(parsed.gc_delete_batch_keys, 500);
        assert_eq!(parsed.s3_max_idle_conns, 16);
        assert_eq!(parsed.persist_interval_s, 30);
        assert_eq!(parsed.persist_full_interval_s, 300);
        assert!(parsed.temp_bucket.is_none());
        assert_eq!(parsed.temp_ttl_s, 3600);
        assert_eq!(parsed.temp_grace_s, 60);
        let custom = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ns3_timeout_ms=2500\ndelta_log_capacity=17\ns3_max_idle_conns=4\n",
        )
        .unwrap();
        assert_eq!(custom.s3_timeout_ms, 2500);
        assert_eq!(custom.delta_log_capacity, 17);
        assert_eq!(custom.s3_max_idle_conns, 4);
        // Persistence cadence overrides and 0-interval handling.
        let custom_persist = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\npersist_interval_s=15\npersist_full_interval_s=600\n",
        )
        .unwrap();
        assert_eq!(custom_persist.persist_interval_s, 15);
        assert_eq!(custom_persist.persist_full_interval_s, 600);
        assert_eq!(custom_persist.persist_interval_secs(), 15);
        assert_eq!(custom_persist.persist_full_interval_secs(), 600);
        let zero_inc = Config {
            persist_interval_s: 0,
            ..c2.clone()
        };
        assert_eq!(zero_inc.persist_interval_secs(), 30);
        let zero_full = Config {
            persist_full_interval_s: 0,
            ..c2.clone()
        };
        assert_eq!(zero_full.persist_full_interval_secs(), 0);
        assert!(zero_full.validate().is_ok());
        // GC / delta resync bounds: 0 disables only delta_resync_max_keys.
        let mut lc = c2.clone();
        lc.delta_resync_max_keys = 0;
        assert!(lc.validate().is_ok());
        lc.delta_resync_max_keys = 1_000_000;
        assert!(lc.validate().is_ok());
        lc.delta_resync_max_keys = 1_000_001;
        assert!(lc.validate().is_err());
        let mut gc = c2.clone();
        gc.gc_max_tombstones_per_tick = 0;
        assert!(gc.validate().is_err());
        gc.gc_max_tombstones_per_tick = 1_000_001;
        assert!(gc.validate().is_err());
        gc.gc_max_tombstones_per_tick = 1;
        assert!(gc.validate().is_ok());
        gc.gc_max_purges_per_tick = 0;
        assert!(gc.validate().is_err());
        gc.gc_max_purges_per_tick = 1_000_001;
        assert!(gc.validate().is_err());
        gc.gc_max_purges_per_tick = 1_000_000;
        assert!(gc.validate().is_ok());
        gc.gc_delete_concurrency = 0;
        assert!(gc.validate().unwrap_err().contains("gc_delete_concurrency"));
        gc.gc_delete_concurrency = 17;
        assert!(gc.validate().is_err());
        gc.gc_delete_concurrency = 1;
        assert!(gc.validate().is_ok());
        gc.gc_delete_concurrency = 16;
        assert!(gc.validate().is_ok());
        gc.gc_delete_batch_keys = 99;
        assert!(gc.validate().unwrap_err().contains("gc_delete_batch_keys"));
        gc.gc_delete_batch_keys = 1001;
        assert!(gc.validate().is_err());
        gc.gc_delete_batch_keys = 100;
        assert!(gc.validate().is_ok());
        gc.gc_delete_batch_keys = 1000;
        assert!(gc.validate().is_ok());
        let custom_temp = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ntemp_bucket=\" temp-b \"\ntemp_ttl_s=60\ntemp_grace_s=0\n",
        )
        .unwrap();
        assert_eq!(custom_temp.temp_bucket.as_deref(), Some("temp-b"));
        assert_eq!(custom_temp.temp_ttl_s, 60);
        assert_eq!(custom_temp.temp_grace_s, 0);
        let blank_temp = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ntemp_bucket=\"  \"\n",
        )
        .unwrap();
        assert!(blank_temp.temp_bucket.is_none());
        let custom_gc = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\ngc_delete_concurrency=2\ngc_delete_batch_keys=1000\n",
        )
        .unwrap();
        assert_eq!(custom_gc.gc_delete_concurrency, 2);
        assert_eq!(custom_gc.gc_delete_batch_keys, 1000);
        // Unknown keys are rejected (deny_unknown_fields).
        assert!(Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\nunknown_key=1\n"
        )
        .is_err());
        assert!(Config::from_toml_str("bad = [").is_err());
    }

    #[test]
    fn features_and_new_validation() {
        let parsed = Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n[features]\nsegment_v1_unsafe=true\nfoo=1\n",
        )
        .unwrap();
        assert!(parsed.parsed_features.segment_v1_unsafe);
        assert!(!parsed.parsed_features.legacy_epoch_import);
        assert_eq!(parsed.unknown_feature_warnings(), 1);
        assert!(Config::from_toml_str(
            "s3_endpoint=\"http://x\"\ns3_bucket=\"b\"\nkvcat_meta_bucket=\"m\"\n[features]\nsegment_v1_unsafe=\"yes\"\n"
        )
        .is_err());
        let base = Config {
            s3_endpoint: "http://x".into(),
            s3_bucket: "b".into(),
            kvcat_meta_bucket: "m".into(),
            insecure: true,
            ..Default::default()
        };
        assert!(base.validate().is_ok());
        let mut bad = base.clone();
        bad.write_meter_source = "bogus".into();
        assert!(bad.validate().is_err());
        bad = base.clone();
        bad.verify_max_queue = 0;
        assert!(bad.validate().is_err());
        bad = base.clone();
        bad.hw = f64::NAN;
        assert!(bad.validate().is_err());
        bad = base.clone();
        bad.w_avg_bytes_per_s = Some(f64::INFINITY);
        assert!(bad.validate().is_err());
        bad = base;
        bad.dwpd_budget = f64::NAN;
        assert!(bad.validate().is_err());
    }
}
