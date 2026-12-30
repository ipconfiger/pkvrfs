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

/// Verdict for a metered source (AV-05).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict<T> {
    Ok(T),
    Degraded { value: T, failed: usize },
    Failed { reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeterState {
    Ok,
    Degraded,
    Failed,
}

/// Judge a source aggregate: zero sources = Failed; failed <= total/10 is
/// Degraded (tolerated while other disks still report); a larger failure
/// lasting >= 30 s is Failed.
pub fn judge(total: usize, failed: usize, stale_ms: u64) -> MeterState {
    if total == 0 {
        MeterState::Failed
    } else if failed == 0 {
        MeterState::Ok
    } else if failed <= total / 10 {
        MeterState::Degraded
    } else if stale_ms >= 30_000 {
        MeterState::Failed
    } else {
        MeterState::Degraded
    }
}

/// Parse `/sys/dev/block/{major}:{minor}/stat` field 7 (write sectors, 512 B).
pub fn parse_sysfs_write_sectors(text: &str) -> Option<u64> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    // Linux block stat has 11 fields; field 7 is writes_completed (index 6)
    // and field 7 in 1-based documentation of read/write sectors is index 6
    // (sectors written) in block/stat: fields are reads, read_sectors,
    // read_ticks, writes, write_sectors, ... (index 6 = write_sectors).
    if fields.len() < 7 {
        return None;
    }
    fields.get(6)?.parse::<u64>().ok()
}

fn block_stat_path(dev: &str) -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    // Mount-derived sources (and smart_devices templates) use the kernel
    // "major:minor" form. Resolve it directly through sysfs, which works even
    // with PrivateDevices=yes (no /dev node needed).
    if let Some((maj, min)) = dev.split_once(':') {
        let major = maj.trim().parse::<u32>().ok()?;
        let minor = min.trim().parse::<u32>().ok()?;
        return Some((major, minor));
    }
    let name = dev.strip_prefix("/dev/").unwrap_or(dev);
    let st = std::fs::metadata(format!("/dev/{name}"))
        .or_else(|_| std::fs::metadata(dev))
        .ok()?;
    let rdev = st.rdev();
    let major = ((rdev >> 8) & 0xfff) as u32 | ((rdev >> 32) & !0xfff) as u32;
    let minor = (rdev & 0xff) as u32 | ((rdev >> 12) & !0xff) as u32;
    Some((major, minor))
}

pub fn read_sysfs_write_bytes(dev: &str) -> Result<u64, String> {
    let (major, minor) =
        block_stat_path(dev).ok_or_else(|| format!("no block device for {dev}"))?;
    let path = format!("/sys/dev/block/{major}:{minor}/stat");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let sectors = parse_sysfs_write_sectors(&text).ok_or_else(|| format!("short stat {path}"))?;
    Ok(sectors.saturating_mul(512))
}

fn device_for_volume(vol: &str) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let st = std::fs::metadata(vol).ok()?;
    let rdev = st.dev();
    let major = ((rdev >> 8) & 0xfff) as u32 | ((rdev >> 32) & !0xfff) as u32;
    let minor = (rdev & 0xff) as u32 | ((rdev >> 12) & !0xff) as u32;
    if major == 0 && minor == 0 {
        return None;
    }
    Some(format!("{major}:{minor}"))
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
        let mut devices = cfg.parsed_features.smart_devices.clone();
        if devices.is_empty() {
            for v in cfg.usage_volumes() {
                if let Some(d) = device_for_volume(&v) {
                    devices.push(d);
                }
            }
        }
        if devices.is_empty() {
            return Err("no smart_devices and no derivable volume device".into());
        }
        let res = tokio::task::spawn_blocking(move || {
            let mut total = 0u64;
            let mut errors = 0usize;
            for d in &devices {
                match read_sysfs_write_bytes(d) {
                    Ok(v) => total = total.saturating_add(v),
                    Err(_) => errors += 1,
                }
            }
            if errors > devices.len() / 10 {
                Err(format!(
                    "write meter failed on {errors}/{} devices",
                    devices.len()
                ))
            } else {
                Ok(total)
            }
        })
        .await
        .map_err(|e| e.to_string())?;
        res
    }
}

/// Read usage ratio from statvfs mounts or mocks3.
pub async fn read_usage(cfg: &crate::config::Config) -> Result<f64, String> {
    if cfg.usage_source == "mock" || cfg.parsed_features.usage_source == "mock" {
        return read_mock_usage_timeout(&cfg.s3_endpoint, cfg.s3_timeout_ms).await;
    }
    let vols = cfg.usage_volumes();
    if vols.is_empty() {
        return Ok(0.0);
    }
    let mut total = 0.0f64;
    let mut used = 0.0f64;
    let mut failed = 0usize;
    for vol in &vols {
        if let Some((u, f)) = statvfs_ratio(vol) {
            used += u;
            total += f;
        } else {
            failed += 1;
        }
    }
    if total <= 0.0 || failed > vols.len() / 10 {
        return Err(format!(
            "usage read failed on {failed}/{} volumes",
            vols.len()
        ));
    }
    Ok((used / total).clamp(0.0, 1.0))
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

/// Device identity for a mount point (st_dev).
pub fn volume_dev(path: &str) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).ok().map(|m| m.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Tracks each volume's device at startup so an unmounted mount point (which
/// silently returns its parent filesystem) is detected as a failed source.
///
/// AV05-U4 semantics: a device that changes mid-run, or a startup device
/// equal to `/` when other volumes differ, is treated as failed.
#[derive(Debug, Clone, Default)]
pub struct UsageTracker {
    pub devs: std::collections::HashMap<String, u64>,
    root_dev: Option<u64>,
    mixed_with_root: bool,
}

impl UsageTracker {
    pub fn new(volumes: &[String]) -> Self {
        let root_dev = volume_dev("/");
        let mut devs = std::collections::HashMap::new();
        for v in volumes {
            if let Some(d) = volume_dev(v) {
                devs.insert(v.clone(), d);
            }
        }
        let any_diff = root_dev
            .map(|r| devs.values().any(|&d| d != r))
            .unwrap_or(false);
        Self {
            devs,
            root_dev,
            mixed_with_root: any_diff,
        }
    }

    pub fn check(&self, vol: &str) -> bool {
        let Some(&d) = self.devs.get(vol) else {
            return false;
        };
        if volume_dev(vol) != Some(d) {
            return false;
        }
        if self.mixed_with_root && Some(d) == self.root_dev {
            return false;
        }
        true
    }
}

/// Accounted usage ratio for an off-host standby (AV-05 §5):
/// calibrated usage plus accounted-byte delta times EC factor.
pub fn accounted_ratio(
    calibrated_used: f64,
    calibrated_accounted: u64,
    current_accounted: u64,
    ec: f64,
    total: f64,
) -> f64 {
    if total <= 0.0 {
        return 1.0;
    }
    let delta = current_accounted as f64 - calibrated_accounted as f64;
    ((calibrated_used + delta * ec.max(1.0)) / total).clamp(0.0, 1.0)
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
