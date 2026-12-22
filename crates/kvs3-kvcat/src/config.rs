use serde::{Deserialize, Serialize};

fn d_listen() -> String {
    "0.0.0.0:7070".into()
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub listen: String,
    pub s3_endpoint: String,
    pub s3_bucket: String,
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
    pub region: String,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    pub w_avg_bytes_per_s: Option<f64>,
    pub write_burst_bytes: u64,
    pub total_bytes: Option<u64>,
    pub write_static_rate_bytes_s: u64,
    pub dwpd_budget: f64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: d_listen(),
            s3_endpoint: String::new(),
            s3_bucket: String::new(),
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
            region: d_region(),
            access_key: None,
            secret_key: None,
            w_avg_bytes_per_s: None,
            write_burst_bytes: d_burst(),
            total_bytes: None,
            write_static_rate_bytes_s: d_static_write(),
            dwpd_budget: d_dwpd_budget(),
        }
    }
}

impl Config {
    pub fn from_toml_str(s: &str) -> Result<Self, String> {
        toml::from_str(s).map_err(|e| e.to_string())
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

    pub fn validate(&self) -> Result<(), String> {
        if self.s3_endpoint.is_empty() {
            return Err("s3_endpoint is required".into());
        }
        if self.s3_bucket.is_empty() {
            return Err("s3_bucket is required".into());
        }
        if self.kvcat_meta_bucket.is_empty() {
            return Err("kvcat_meta_bucket is required".into());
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let c = Config::default();
        assert_eq!(c.listen, "0.0.0.0:7070");
        assert_eq!(c.hw, 0.85);
        assert!((c.w_avg() - 995_700_000.0).abs() < 2_000_000.0);
        assert!(c.validate().is_err());
        let c2 = Config {
            s3_endpoint: "http://x:9000".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        assert!(c2.validate().is_ok());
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
        assert!(Config::from_toml_str("bad = [").is_err());
    }
}
