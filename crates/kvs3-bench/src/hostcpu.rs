use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadSample {
    pub tid: u32,
    pub comm: String,
    pub cpu_s: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub ts_unix_ms: u64,
    pub clk_tck: u64,
    pub host_total_ticks: u64,
    pub host_idle_ticks: u64,
    pub host_nonidle_ticks: u64,
    pub host_nonidle_s: f64,
    pub proc_pid: Option<u32>,
    pub proc_cpu_s: Option<f64>,
    pub proc_minflt: Option<u64>,
    pub proc_majflt: Option<u64>,
    pub retrans_segs: u64,
    pub tcp_out_segs: u64,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub threads: Vec<ThreadSample>,
}

fn clk_tck() -> u64 {
    // SAFETY: sysconf is thread-safe and takes a constant name.
    let v = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if v > 0 {
        v as u64
    } else {
        100
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn read_trim(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

fn parse_host_stat() -> io::Result<(u64, u64, u64)> {
    let text = fs::read_to_string("/proc/stat")?;
    let line = text
        .lines()
        .find(|l| l.starts_with("cpu "))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing cpu line"))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|s| s.parse::<u64>().ok())
        .collect();
    if vals.len() < 4 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "short cpu line"));
    }
    let total: u64 = vals.iter().take(8).sum();
    let idle = vals[3] + vals.get(4).copied().unwrap_or(0);
    Ok((total, idle, total.saturating_sub(idle)))
}

struct ProcStat {
    comm: String,
    cpu_ticks: u64,
    minflt: u64,
    majflt: u64,
}

fn parse_proc_stat_file(path: &str) -> io::Result<ProcStat> {
    let text = fs::read_to_string(path)?;
    let open = text
        .find('(')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no comm start"))?;
    let close = text
        .rfind(')')
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no comm end"))?;
    if close <= open {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bad comm delimiters",
        ));
    }
    let comm = text[open + 1..close].to_string();
    let rest: Vec<&str> = text[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state); field N is rest[N - 3].
    let get = |field: usize| -> io::Result<u64> {
        let idx = field - 3;
        rest.get(idx)
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing stat field"))
    };
    let minflt = get(10)?;
    let majflt = get(12)?;
    let utime = get(14)?;
    let stime = get(15)?;
    Ok(ProcStat {
        comm,
        cpu_ticks: utime.saturating_add(stime),
        minflt,
        majflt,
    })
}

fn parse_snmp() -> (u64, u64) {
    let Ok(text) = fs::read_to_string("/proc/net/snmp") else {
        return (0, 0);
    };
    let lines: Vec<&str> = text.lines().collect();
    for pair in lines.windows(2) {
        let (hdr, val) = (pair[0], pair[1]);
        if !hdr.starts_with("Tcp:") || !val.starts_with("Tcp:") {
            continue;
        }
        let names: Vec<&str> = hdr.split_whitespace().collect();
        let nums: Vec<&str> = val.split_whitespace().collect();
        let mut retrans = 0u64;
        let mut out = 0u64;
        for (i, name) in names.iter().enumerate().skip(1) {
            let Some(v) = nums.get(i).and_then(|s| s.parse::<u64>().ok()) else {
                continue;
            };
            if *name == "RetransSegs" {
                retrans = v;
            } else if *name == "OutSegs" {
                out = v;
            }
        }
        return (retrans, out);
    }
    (0, 0)
}

fn parse_loadavg() -> (f64, f64, f64) {
    let Ok(text) = fs::read_to_string("/proc/loadavg") else {
        return (0.0, 0.0, 0.0);
    };
    let vals: Vec<f64> = text
        .split_whitespace()
        .take(3)
        .filter_map(|s| s.parse::<f64>().ok())
        .collect();
    (
        vals.first().copied().unwrap_or(0.0),
        vals.get(1).copied().unwrap_or(0.0),
        vals.get(2).copied().unwrap_or(0.0),
    )
}

fn list_threads(pid: u32, clk: u64) -> Vec<ThreadSample> {
    let task_dir = format!("/proc/{pid}/task");
    let Ok(rd) = fs::read_dir(&task_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let Ok(tid) = ent.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let path = format!("{task_dir}/{tid}/stat");
        if let Ok(st) = parse_proc_stat_file(&path) {
            out.push(ThreadSample {
                tid,
                comm: st.comm,
                cpu_s: st.cpu_ticks as f64 / clk as f64,
            });
        }
    }
    out.sort_by_key(|t| t.tid);
    out
}

pub fn snapshot(pid: Option<u32>) -> io::Result<Snapshot> {
    let clk = clk_tck();
    let (total, idle, nonidle) = parse_host_stat()?;
    let (retrans, out_segs) = parse_snmp();
    let (l1, l5, l15) = parse_loadavg();
    let target_pid = pid.unwrap_or_else(std::process::id);
    let pstat = parse_proc_stat_file(&format!("/proc/{target_pid}/stat")).ok();
    Ok(Snapshot {
        ts_unix_ms: now_ms(),
        clk_tck: clk,
        host_total_ticks: total,
        host_idle_ticks: idle,
        host_nonidle_ticks: nonidle,
        host_nonidle_s: nonidle as f64 / clk as f64,
        proc_pid: pid.or(Some(target_pid)),
        proc_cpu_s: pstat.as_ref().map(|p| p.cpu_ticks as f64 / clk as f64),
        proc_minflt: pstat.as_ref().map(|p| p.minflt),
        proc_majflt: pstat.as_ref().map(|p| p.majflt),
        retrans_segs: retrans,
        tcp_out_segs: out_segs,
        load1: l1,
        load5: l5,
        load15: l15,
        threads: if pid.is_some() {
            list_threads(target_pid, clk)
        } else {
            Vec::new()
        },
    })
}

/// Canonical JSON: object keys sorted lexicographically, no whitespace.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Array(a) => {
            let parts: Vec<String> = a.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical_json(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn sha256_hex16(bytes: &[u8]) -> String {
    let d = Sha256::digest(bytes);
    hex::encode(&d[..8])
}

fn count_online(list: &str) -> u64 {
    let mut n = 0u64;
    for part in list.trim().split(',') {
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.parse::<u64>(), b.parse::<u64>()) {
                if b >= a {
                    n += b - a + 1;
                }
            }
        } else if part.parse::<u64>().is_ok() {
            n += 1;
        }
    }
    n
}

fn cpuinfo_field(name: &str) -> Option<String> {
    let text = fs::read_to_string("/proc/cpuinfo").ok()?;
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn nic_irq_affinity_hash(ifname: &str) -> String {
    let Ok(ints) = fs::read_to_string("/proc/interrupts") else {
        return sha256_hex16(b"");
    };
    let mut affinities = BTreeSet::new();
    for line in ints.lines() {
        let after = line.split(':').next().unwrap_or("");
        if !line.contains(ifname) {
            continue;
        }
        let irq = after.trim();
        if irq.is_empty() || !irq.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some(a) = read_trim(&format!("/proc/irq/{irq}/smp_affinity")) {
            affinities.insert(format!("{irq}:{a}"));
        }
    }
    let joined = affinities.into_iter().collect::<Vec<_>>().join(";");
    sha256_hex16(joined.as_bytes())
}

fn collect_nics() -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/class/net") else {
        return out;
    };
    let mut names: Vec<String> = rd
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != "lo")
        .collect();
    names.sort();
    for name in names {
        let base = format!("/sys/class/net/{name}");
        let dev = format!("{base}/device");
        let mut driver = String::new();
        let mut pci_id = String::new();
        if let Ok(ue) = fs::read_to_string(format!("{dev}/uevent")) {
            for line in ue.lines() {
                if let Some(v) = line.strip_prefix("DRIVER=") {
                    driver = v.trim().to_string();
                } else if let Some(v) = line.strip_prefix("PCI_ID=") {
                    pci_id = v.trim().to_string();
                }
            }
        }
        let firmware_version = read_trim(&format!("{dev}/firmware_version")).unwrap_or_default();
        let modalias = read_trim(&format!("{dev}/modalias")).unwrap_or_default();
        let speed = read_trim(&format!("{base}/speed"))
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|v| *v > 0);
        let mtu = read_trim(&format!("{base}/mtu")).and_then(|s| s.parse::<u64>().ok());
        let mut queues = 0u64;
        if let Ok(rdq) = fs::read_dir(format!("{base}/queues")) {
            for ent in rdq.flatten() {
                let n = ent.file_name().to_string_lossy().to_string();
                if n.starts_with("rx-") || n.starts_with("tx-") {
                    queues += 1;
                }
            }
        }
        out.push(json!({
            "driver": driver,
            "pci_id": pci_id,
            "modalias": modalias,
            "firmware_version": firmware_version,
            "speed_mbps": speed,
            "mtu": mtu,
            "queues": queues,
            "irq_affinity_hash": nic_irq_affinity_hash(&name),
        }));
    }
    out
}

fn collect_disks() -> Vec<String> {
    let mut models = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/block") else {
        return models;
    };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if name.starts_with("loop")
            || name.starts_with("ram")
            || name.starts_with("zram")
            || name.starts_with("dm-")
            || name.starts_with("sr")
            || name.starts_with("fd")
        {
            continue;
        }
        if let Some(m) = read_trim(&format!("/sys/block/{name}/device/model")) {
            if !m.is_empty() {
                models.push(m);
            }
        }
    }
    models.sort();
    models
}

fn shm_space() -> u64 {
    let path = b"/dev/shm\0";
    let mut buf: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: path is NUL-terminated; buf is a valid statvfs pointer.
    let rc = unsafe { libc::statvfs(path.as_ptr() as *const libc::c_char, &mut buf) };
    if rc != 0 {
        return 0;
    }
    buf.f_blocks as u64 * buf.f_frsize as u64
}

/// Build the environment fingerprint per verification.md §2.2.
/// Hostname, addresses and serial numbers are deliberately excluded.
pub fn build_fingerprint() -> Value {
    let governor = read_trim("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor");
    let turbo = read_trim("/sys/devices/system/cpu/intel_pstate/no_turbo")
        .or_else(|| read_trim("/sys/devices/system/cpu/cpufreq/boost"));
    let kernel_release = read_trim("/proc/sys/kernel/osrelease");
    let kernel_cmdline = read_trim("/proc/cmdline");
    let numa_nodes = read_trim("/sys/devices/system/node/online")
        .map(|s| count_online(&s))
        .unwrap_or(0);
    let online_cores = read_trim("/sys/devices/system/cpu/online")
        .map(|s| count_online(&s))
        .unwrap_or(0);
    let cpu_count = fs::read_to_string("/proc/cpuinfo")
        .map(|t| t.lines().filter(|l| l.starts_with("processor")).count() as u64)
        .unwrap_or(0);
    let cores = if online_cores > 0 {
        online_cores
    } else {
        cpu_count
    };
    let shm_total = shm_space();
    let rustfs_version = std::env::var("KVS3_RUSTFS_VERSION").unwrap_or_default();
    let rustfs_env_sha256 = std::env::var("KVS3_RUSTFS_ENV_FILE")
        .ok()
        .and_then(|p| fs::read(p).ok())
        .map(|b| hex::encode(Sha256::digest(&b)));
    let disks = collect_disks();
    let disk_count = disks.len();
    json!({
        "cpu_model": cpuinfo_field("model name").unwrap_or_default(),
        "cpu_microcode": cpuinfo_field("microcode").unwrap_or_default(),
        "cores": cores,
        "numa_nodes": numa_nodes,
        "governor": governor,
        "turbo": turbo,
        "kernel_release": kernel_release,
        "kernel_cmdline": kernel_cmdline,
        "nics": collect_nics(),
        "tcp_rmem": read_trim("/proc/sys/net/ipv4/tcp_rmem").unwrap_or_default(),
        "tcp_wmem": read_trim("/proc/sys/net/ipv4/tcp_wmem").unwrap_or_default(),
        "tcp_congestion_control": read_trim("/proc/sys/net/ipv4/tcp_congestion_control").unwrap_or_default(),
        "thp": read_trim("/sys/kernel/mm/transparent_hugepage/enabled").unwrap_or_default(),
        "dev_shm_bytes": shm_total,
        "rustfs_version": rustfs_version,
        "rustfs_env_sha256": rustfs_env_sha256,
        "disks": disks,
        "disk_count": disk_count,
    })
}

pub fn env_id(record: &Value) -> String {
    sha256_hex16(canonical_json(record).as_bytes())
}

/// Busy loop helper used by EN06-7 self-test. Returns (cpu_s, elapsed_s, error).
pub fn busy_selftest(seconds: f64) -> io::Result<(f64, f64, f64)> {
    let clk = clk_tck();
    let st0 = parse_proc_stat_file("/proc/self/stat")?;
    let t0 = Instant::now();
    let deadline = Duration::from_secs_f64(seconds.max(0.01));
    let mut acc: u64 = 0;
    while t0.elapsed() < deadline {
        for i in 0..100_000u64 {
            acc = std::hint::black_box(acc.wrapping_add(i.rotate_left(7)));
        }
    }
    let elapsed = t0.elapsed().as_secs_f64();
    let st1 = parse_proc_stat_file("/proc/self/stat")?;
    std::hint::black_box(acc);
    let cpu_s = (st1.cpu_ticks.saturating_sub(st0.cpu_ticks)) as f64 / clk as f64;
    let error = (cpu_s - elapsed).abs() / elapsed.max(1e-9);
    Ok((cpu_s, elapsed, error))
}

/// Format a kvs3-result/1 record (shared by hoststat modes).
#[allow(clippy::too_many_arguments)]
pub fn result_record(
    scenario: &str,
    gate: &str,
    path: &str,
    build_id: &str,
    artifact_sha256: &str,
    env: &str,
    started_at: &str,
    warmup_s: f64,
    measure_s: f64,
    valid: bool,
    invalid: Vec<String>,
    metrics: Value,
    asserts: Vec<Value>,
) -> Value {
    json!({
        "schema": "kvs3-result/1",
        "scenario": scenario,
        "gate": gate,
        "path": path,
        "build_id": build_id,
        "artifact_sha256": artifact_sha256,
        "env": env,
        "started_at": started_at,
        "warmup_s": warmup_s,
        "measure_s": measure_s,
        "valid": valid,
        "invalid": invalid,
        "metrics": metrics,
        "asserts": asserts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_without_whitespace() {
        let v = json!({"b": 1, "a": {"y": [2, 1], "x": "z"}});
        assert_eq!(canonical_json(&v), r#"{"a":{"x":"z","y":[2,1]},"b":1}"#);
    }

    #[test]
    fn snapshot_reads_host_and_process() {
        let s = snapshot(None).unwrap();
        assert!(s.host_total_ticks > 0);
        assert!(s.proc_cpu_s.is_some());
        assert!(s.clk_tck > 0);
    }

    #[test]
    fn fingerprint_is_stable_and_hides_hostname() {
        let f1 = build_fingerprint();
        let f2 = build_fingerprint();
        let c1 = canonical_json(&f1);
        assert_eq!(c1, canonical_json(&f2));
        assert!(!c1.contains("hostname"));
        assert_eq!(env_id(&f1).len(), 16);
    }
}
