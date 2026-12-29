use std::collections::VecDeque;
use std::time::Duration;

use kvs3_common::s3::http1::HttpClient;

pub const NVME_UNIT_BYTES: u64 = 1000 * 512;

pub fn compute_w_avg(n_drives: f64, cap_bytes: f64, dwpd: f64, eta: f64, k_ec: f64) -> f64 {
    if k_ec <= 0.0 || n_drives <= 0.0 {
        return 0.0;
    }
    n_drives * cap_bytes * dwpd * eta / (k_ec * 86400.0)
}

/// Global write token bucket with burst capacity.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    pub rate: f64,
    pub capacity: f64,
    pub tokens: f64,
    pub last_ms: u64,
}

impl TokenBucket {
    pub fn new(rate: f64, capacity: f64, now_ms: u64) -> Self {
        Self {
            rate,
            capacity,
            tokens: capacity,
            last_ms: now_ms,
        }
    }

    pub fn refill(&mut self, now_ms: u64) {
        if now_ms > self.last_ms {
            let elapsed_s = (now_ms - self.last_ms) as f64 / 1000.0;
            self.tokens = (self.tokens + self.rate * elapsed_s).min(self.capacity);
            self.last_ms = now_ms;
        }
    }

    pub fn try_take(&mut self, bytes: u64, now_ms: u64) -> bool {
        self.refill(now_ms);
        let b = bytes as f64;
        if b <= self.tokens {
            self.tokens -= b;
            true
        } else {
            false
        }
    }

    pub fn set_rate(&mut self, rate: f64, now_ms: u64) {
        self.refill(now_ms);
        self.rate = rate.max(0.0);
    }

    pub fn available(&mut self, now_ms: u64) -> f64 {
        self.refill(now_ms);
        self.tokens
    }
}

/// Parse nvme smart-log text (one or more drives) for data_units_written values.
pub fn parse_smart_log(text: &str) -> Vec<u64> {
    let mut out = Vec::new();
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("data_units_written") || lower.contains("data units written") {
            if let Some(colon) = line.find(':') {
                let rest = line[colon + 1..].trim();
                let digits: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == ',')
                    .filter(|c| *c != ',')
                    .collect();
                if let Ok(v) = digits.parse::<u64>() {
                    out.push(v);
                }
            }
        }
    }
    out
}

pub fn read_nvme_smart_logs(devices: &[String]) -> Vec<u64> {
    let mut out = Vec::new();
    for dev in devices {
        if let Ok(res) = std::process::Command::new("nvme")
            .arg("smart-log")
            .arg(dev)
            .output()
        {
            if res.status.success() {
                let text = String::from_utf8_lossy(&res.stdout);
                out.extend(parse_smart_log(&text));
            }
        }
    }
    out
}

pub fn smart_log_bytes(values: &[u64]) -> u64 {
    values.iter().sum::<u64>().saturating_mul(NVME_UNIT_BYTES)
}

/// Sliding-window write history for 24h DWPD and 7-day budget checks.
#[derive(Debug, Default)]
pub struct DwpdTracker {
    samples: VecDeque<(u64, u64)>,
    pub last_dwpd: f64,
}

impl DwpdTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, now_ms: u64, cumulative_bytes: u64) {
        if let Some((ts, _)) = self.samples.back() {
            if *ts > now_ms {
                return;
            }
        }
        self.samples.push_back((now_ms, cumulative_bytes));
        let cutoff = now_ms.saturating_sub(7 * 24 * 3600 * 1000);
        while self.samples.len() > 1 && self.samples[1].0 <= cutoff {
            self.samples.pop_front();
        }
    }

    pub fn bytes_in_window(&self, now_ms: u64, window_ms: u64) -> u64 {
        let Some(&(last_ts, last_cum)) = self.samples.back() else {
            return 0;
        };
        if now_ms > last_ts {
            // no update since last sample; treat cumulative as unchanged
        }
        let start = now_ms.saturating_sub(window_ms);
        if let Some((_, base_cum)) = self.samples.iter().rev().find(|(ts, _)| *ts <= start) {
            return last_cum.saturating_sub(*base_cum);
        }
        let (first_ts, first_cum) = *self.samples.front().unwrap();
        let elapsed = last_ts.saturating_sub(first_ts);
        if elapsed == 0 {
            return 0;
        }
        let delta = last_cum.saturating_sub(first_cum) as f64;
        let window = window_ms.min(elapsed) as f64;
        (delta * window / elapsed as f64) as u64
    }

    pub fn bytes_24h(&self, now_ms: u64) -> u64 {
        self.bytes_in_window(now_ms, 24 * 3600 * 1000)
    }

    pub fn bytes_7d(&self, now_ms: u64) -> u64 {
        self.bytes_in_window(now_ms, 7 * 24 * 3600 * 1000)
    }

    pub fn dwpd_24h(&self, now_ms: u64, total_bytes: u64) -> f64 {
        if total_bytes == 0 {
            return 0.0;
        }
        self.bytes_24h(now_ms) as f64 / total_bytes as f64
    }

    pub fn seven_day_alert(&self, now_ms: u64, total_bytes: u64, dwpd_budget: f64) -> bool {
        let budget_bytes = total_bytes as f64 * dwpd_budget * 7.0;
        budget_bytes > 0.0 && (self.bytes_7d(now_ms) as f64) > budget_bytes * 1.2
    }

    /// Record a new meter reading, compute actual DWPD and adjust the bucket rate
    /// downward when over budget.
    pub fn calibrate(
        &mut self,
        now_ms: u64,
        cumulative_bytes: u64,
        total_bytes: u64,
        base_w_avg: f64,
        dwpd_budget: f64,
        bucket: &mut TokenBucket,
    ) -> f64 {
        self.record(now_ms, cumulative_bytes);
        let actual = self.dwpd_24h(now_ms, total_bytes);
        self.last_dwpd = actual;
        if actual > dwpd_budget && actual > 0.0 {
            let new_rate = base_w_avg * dwpd_budget / actual;
            bucket.set_rate(new_rate, now_ms);
        } else {
            bucket.set_rate(base_w_avg, now_ms);
        }
        actual
    }
}

async fn fetch_mock_json_timeout(
    endpoint: &str,
    path: &str,
    timeout_ms: u64,
) -> Result<serde_json::Value, String> {
    let mut cfg = kvs3_common::s3::http1::HttpConfig::default();
    let t = Duration::from_millis(timeout_ms.max(1));
    cfg.connect_timeout = t.min(Duration::from_secs(10));
    cfg.read_timeout = t;
    cfg.write_timeout = t;
    let client = HttpClient::with_config(cfg);
    let base = endpoint.trim_end_matches('/');
    let url = format!("{base}{path}");
    let resp = client
        .request("GET", &url, &std::collections::BTreeMap::new(), None)
        .await
        .map_err(|e| e.to_string())?;
    if resp.status != 200 {
        return Err(format!("status {}", resp.status));
    }
    serde_json::from_slice(&resp.body).map_err(|e| e.to_string())
}

pub async fn read_mock_write_bytes(endpoint: &str) -> Result<Vec<u64>, String> {
    read_mock_write_bytes_timeout(endpoint, 10_000).await
}

pub async fn read_mock_write_bytes_timeout(
    endpoint: &str,
    timeout_ms: u64,
) -> Result<Vec<u64>, String> {
    let v = fetch_mock_json_timeout(endpoint, "/_mock/write_bytes", timeout_ms).await?;
    let arr = v
        .get("data_units_written")
        .and_then(|x| x.as_array())
        .ok_or("missing data_units_written")?;
    Ok(arr.iter().filter_map(|x| x.as_u64()).collect())
}

pub async fn read_mock_usage(endpoint: &str) -> Result<f64, String> {
    read_mock_usage_timeout(endpoint, 10_000).await
}

pub async fn read_mock_usage_timeout(endpoint: &str, timeout_ms: u64) -> Result<f64, String> {
    let v = fetch_mock_json_timeout(endpoint, "/_mock/usage", timeout_ms).await?;
    v.get("ratio")
        .and_then(|x| x.as_f64())
        .ok_or_else(|| "missing ratio".to_string())
}

/// Poll write meter source and return total written bytes (sum over drives).
pub async fn read_write_meter(cfg: &crate::config::Config) -> Result<u64, String> {
    if cfg.write_meter_source == "mock" {
        let vals = read_mock_write_bytes(&cfg.s3_endpoint).await?;
        Ok(smart_log_bytes(&vals))
    } else {
        let devices: Vec<String> = cfg.volumes.clone();
        let vals = tokio::task::spawn_blocking(move || read_nvme_smart_logs(&devices))
            .await
            .map_err(|e| e.to_string())?;
        Ok(smart_log_bytes(&vals))
    }
}

/// Read usage ratio from statvfs mounts or mocks3.
pub async fn read_usage(cfg: &crate::config::Config) -> Result<f64, String> {
    if cfg.usage_source == "mock" {
        return read_mock_usage_timeout(&cfg.s3_endpoint, cfg.s3_timeout_ms).await;
    }
    if cfg.volumes.is_empty() {
        return Ok(0.0);
    }
    let mut total = 0.0f64;
    let mut used = 0.0f64;
    for vol in &cfg.volumes {
        if let Some((u, f)) = statvfs_ratio(vol) {
            used += u;
            total += f;
        }
    }
    if total <= 0.0 {
        Ok(0.0)
    } else {
        Ok((used / total).clamp(0.0, 1.0))
    }
}

pub fn statvfs_total(cfg: &crate::config::Config) -> Option<u64> {
    let mut total = 0u64;
    for vol in &cfg.volumes {
        if let Some((_, t)) = statvfs_ratio(vol) {
            total += t as u64;
        }
    }
    if total > 0 {
        Some(total)
    } else {
        None
    }
}

pub fn statvfs_ratio(path: &str) -> Option<(f64, f64)> {
    use std::ffi::CString;
    let c = CString::new(path).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return None;
    }
    let total = st.f_blocks as f64 * st.f_frsize as f64;
    let avail = st.f_bavail as f64 * st.f_frsize as f64;
    if total <= 0.0 {
        return None;
    }
    Some((total - avail, total))
}

pub async fn sleep_secs(secs: u64) {
    tokio::time::sleep(Duration::from_secs(secs)).await;
}

#[cfg(test)]
#[path = "tests/dwpd.rs"]
mod tests;
