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
mod tests {
    use super::*;

    #[test]
    fn w_avg_formula() {
        let w = compute_w_avg(20.0, 7.68e12, 1.0, 0.7, 1.25);
        assert!((w - 995_500_000.0).abs() < 1_000_000.0);
        assert_eq!(compute_w_avg(0.0, 1.0, 1.0, 1.0, 1.0), 0.0);
        assert_eq!(compute_w_avg(1.0, 1.0, 1.0, 1.0, 0.0), 0.0);
    }

    #[test]
    fn token_bucket_basics() {
        let mut b = TokenBucket::new(1000.0, 2000.0, 0);
        assert_eq!(b.available(0), 2000.0);
        assert!(b.try_take(1500, 0));
        assert!(!b.try_take(600, 0));
        assert!(b.try_take(500, 0));
        // refill 1s -> +1000 clamped at capacity
        assert_eq!(b.available(1000), 1000.0);
        assert!(b.try_take(1000, 1000));
        assert_eq!(b.available(10000), 2000.0);
        b.set_rate(500.0, 10000);
        assert_eq!(b.rate, 500.0);
        b.set_rate(-1.0, 10000);
        assert_eq!(b.rate, 0.0);
        // going backwards in time does not refill
        assert_eq!(b.available(9000), 2000.0);
    }

    #[test]
    fn smart_log_parsing() {
        let text = "SMART/Health Information (NVMe Log 0x02)\nData Units Written: 1,234,567 [631 GB]\ndata_units_written : 42\nTemperature: 30 C\n";
        let vals = parse_smart_log(text);
        assert_eq!(vals, vec![1_234_567, 42]);
        assert_eq!(smart_log_bytes(&vals), (1_234_567 + 42) * NVME_UNIT_BYTES);
        assert!(parse_smart_log("nothing here").is_empty());
        assert!(parse_smart_log("Data Units Written: n/a").is_empty());
        assert_eq!(
            parse_smart_log("Data Units Written: 12\nData Units Written: 34"),
            vec![12, 34]
        );
    }

    #[test]
    fn tracker_windows_and_calibration() {
        let mut tr = DwpdTracker::new();
        assert_eq!(tr.bytes_in_window(1000, 1000), 0);
        let day = 24 * 3600 * 1000u64;
        tr.record(0, 1000);
        tr.record(day / 2, 1000 + 500);
        tr.record(day, 1000 + 1000);
        assert_eq!(tr.bytes_24h(day), 1000);
        assert_eq!(tr.bytes_7d(day), 1000);
        // Short history scales linearly.
        let mut tr2 = DwpdTracker::new();
        tr2.record(0, 0);
        tr2.record(3600 * 1000, 100);
        assert_eq!(tr2.bytes_in_window(3600 * 1000, 24 * 3600 * 1000), 100);
        assert_eq!(tr2.bytes_24h(3600 * 1000), 100);
        // Window fully covered by a sample older than start.
        tr2.record(day + 3600 * 1000, 200);
        let got = tr2.bytes_in_window(day + 3600 * 1000, day);
        assert_eq!(got, 100);
        // Out-of-order timestamp ignored.
        tr2.record(0, 999);
        // zero total and budget alert.
        assert_eq!(tr2.dwpd_24h(day + 3600 * 1000, 0), 0.0);
        let mut tr3 = DwpdTracker::new();
        tr3.record(0, 0);
        tr3.record(day, 2000);
        assert!(!tr3.seven_day_alert(day, 1000, 1.0));
        assert!(tr3.seven_day_alert(day, 100, 1.0));
        let mut tr4 = DwpdTracker::new();
        tr4.record(0, 0);
        tr4.record(7 * day, 7 * 1200);
        assert!(!tr4.seven_day_alert(7 * day, 1000, 1.0));
        tr4.record(7 * day + 1, 7 * 1200 + 1);
        assert!(tr4.seven_day_alert(7 * day + 2, 1000, 1.0));

        let mut bucket = TokenBucket::new(1000.0, 100_000.0, 0);
        let mut tr5 = DwpdTracker::new();
        tr5.record(0, 0);
        // 2 DWPD over one day with total_bytes = 1000 -> 2000 bytes/24h
        let actual = tr5.calibrate(day, 2000, 1000, 1000.0, 1.0, &mut bucket);
        assert!((actual - 2.0).abs() < 0.001);
        assert!((bucket.rate - 500.0).abs() < 1e-6);
        // Under budget restores base rate.
        let mut bucket2 = TokenBucket::new(100.0, 1000.0, 0);
        let mut tr6 = DwpdTracker::new();
        tr6.record(0, 0);
        let actual = tr6.calibrate(day, 500, 1000, 1000.0, 1.0, &mut bucket2);
        assert!((actual - 0.5).abs() < 0.001);
        assert_eq!(bucket2.rate, 1000.0);
        assert_eq!(tr6.last_dwpd, actual);
    }

    #[tokio::test]
    async fn ms07_mock_readout_interfaces() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let (path, body) = if req.contains("/_mock/usage") {
                    ("usage", r#"{"ratio":0.91}"#.to_string())
                } else if req.contains("/_mock/write_bytes") {
                    ("wb", r#"{"data_units_written":[10,20,30]}"#.to_string())
                } else {
                    ("other", "{}".to_string())
                };
                let _ = path;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let url = format!("http://{addr}");
        assert_eq!(read_mock_usage(&url).await.unwrap(), 0.91);
        assert_eq!(read_mock_write_bytes(&url).await.unwrap(), vec![10, 20, 30]);
        let cfg = crate::config::Config {
            s3_endpoint: url.clone(),
            usage_source: "mock".into(),
            write_meter_source: "mock".into(),
            volumes: vec![],
            ..Default::default()
        };
        assert_eq!(read_usage(&cfg).await.unwrap(), 0.91);
        assert_eq!(read_write_meter(&cfg).await.unwrap(), 60 * NVME_UNIT_BYTES);
        // Error paths for non-200 / malformed JSON.
        let bad = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_addr = bad.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = bad.accept().await else {
                    break;
                };
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let body = "{}";
                let resp = format!(
                    "HTTP/1.1 500 Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let bad_url = format!("http://{bad_addr}");
        assert!(read_mock_usage(&bad_url).await.is_err());
        assert!(read_mock_write_bytes(&bad_url).await.is_err());
        // statvfs source with empty volumes returns 0.
        let stat_cfg = crate::config::Config {
            usage_source: "statvfs".into(),
            volumes: vec![],
            ..Default::default()
        };
        assert_eq!(read_usage(&stat_cfg).await.unwrap(), 0.0);
        let stat_cfg2 = crate::config::Config {
            usage_source: "statvfs".into(),
            volumes: vec!["/".into()],
            ..Default::default()
        };
        assert!(read_usage(&stat_cfg2).await.unwrap() >= 0.0);
        sleep_secs(0).await;
    }

    #[test]
    fn statvfs_on_root() {
        let (used, total) = statvfs_ratio("/").unwrap();
        assert!(total > 0.0 && used <= total);
        assert!(statvfs_ratio("/definitely/not/here").is_none());
        assert!(statvfs_ratio("bad\0path").is_none());
    }
}
