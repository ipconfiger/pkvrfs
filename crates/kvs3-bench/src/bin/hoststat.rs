#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("hoststat requires Linux (/proc)");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn iso8601(secs: u64) -> String {
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

#[cfg(target_os = "linux")]
fn now_iso() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    iso8601(secs)
}

#[cfg(target_os = "linux")]
fn main() {
    use kvs3_bench::hostcpu;
    use serde_json::json;
    use std::io::Write;
    use std::time::{Duration, Instant};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let mut opt = std::collections::BTreeMap::new();
    let mut flags = std::collections::BTreeSet::new();
    let mut i = 1;
    while i < args.len() {
        let a = &args[i];
        if let Some(name) = a.strip_prefix("--") {
            if let Some((k, v)) = name.split_once('=') {
                opt.insert(k.to_string(), v.to_string());
            } else if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                opt.insert(name.to_string(), args[i + 1].clone());
                i += 1;
            } else {
                flags.insert(name.to_string());
            }
        }
        i += 1;
    }
    let opt_u64 = |k: &str, d: u64| opt.get(k).and_then(|s| s.parse().ok()).unwrap_or(d);
    let opt_f64 = |k: &str, d: f64| opt.get(k).and_then(|s| s.parse().ok()).unwrap_or(d);
    let opt_str = |k: &str, d: &str| opt.get(k).cloned().unwrap_or_else(|| d.to_string());
    let build_id = option_env!("KVS3_BUILD_ID")
        .unwrap_or("unknown")
        .to_string();

    match cmd {
        "fingerprint" | "env" => {
            let record = hostcpu::build_fingerprint();
            let canonical = hostcpu::canonical_json(&record);
            let env = hostcpu::env_id(&record);
            let mut path = None;
            if let Some(dir) = opt.get("out-dir") {
                if let Err(e) = std::fs::create_dir_all(dir) {
                    eprintln!("hoststat: create {}: {e}", dir);
                    std::process::exit(1);
                }
                let p = format!("{dir}/{env}.json");
                if let Err(e) = std::fs::write(&p, canonical.as_bytes()) {
                    eprintln!("hoststat: write {p}: {e}");
                    std::process::exit(1);
                }
                path = Some(p);
            }
            let out = json!({"env": env, "path": path, "record": record});
            println!("{}", serde_json::to_string(&out).unwrap());
        }
        "snapshot" => {
            let pid = opt.get("pid").and_then(|s| s.parse::<u32>().ok());
            match hostcpu::snapshot(pid) {
                Ok(s) => println!("{}", serde_json::to_string(&s).unwrap()),
                Err(e) => {
                    eprintln!("hoststat: snapshot failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        "selftest" => {
            let seconds = opt_f64("seconds", 2.0);
            match hostcpu::busy_selftest(seconds) {
                Ok((cpu_s, elapsed_s, error)) => {
                    let pass = error <= 0.02;
                    let rec = hostcpu::build_fingerprint();
                    let env = hostcpu::env_id(&rec);
                    let metrics = json!({
                        "cpu_s": {"value": cpu_s, "unit": "s", "better": "lower", "n": 1, "cv": 0.0},
                        "elapsed_s": {"value": elapsed_s, "unit": "s", "better": "lower", "n": 1, "cv": 0.0},
                        "cpu_error": {"value": error, "unit": "ratio", "better": "lower", "n": 1, "cv": 0.0},
                    });
                    let asserts =
                        vec![json!({"id": "EN06-7", "op": "<=", "limit": 0.02, "pass": pass})];
                    let doc = hostcpu::result_record(
                        "hoststat-busy",
                        "EN-06",
                        "loopback",
                        &build_id,
                        "",
                        &env,
                        &now_iso(),
                        0.0,
                        seconds,
                        pass,
                        if pass {
                            Vec::new()
                        } else {
                            vec!["cpu_error>2%".to_string()]
                        },
                        metrics,
                        asserts,
                    );
                    let text = serde_json::to_string(&doc).unwrap();
                    if let Some(out) = opt.get("out") {
                        let _ = std::fs::write(out, text.as_bytes());
                    }
                    println!("{text}");
                    if !pass {
                        std::process::exit(1);
                    }
                }
                Err(e) => {
                    eprintln!("hoststat: selftest failed: {e}");
                    std::process::exit(1);
                }
            }
        }
        "measure" => {
            let seconds = opt_f64("seconds", 5.0);
            let idle_seconds = opt_f64("idle-seconds", 10.0);
            let pid = opt.get("pid").and_then(|s| s.parse::<u32>().ok());
            let peer_pid = opt.get("peer-pid").and_then(|s| s.parse::<u32>().ok());
            let bytes = opt_u64("bytes", 0) as f64;
            let rows = opt_u64("rows", 0) as f64;
            let scenario = opt_str("scenario", "hoststat");
            let gate = opt_str("gate", "GN-03");
            let path = opt_str("path", "loopback");
            // Idle baseline: non-idle host CPU seconds per wall second.
            let idle_rate = if idle_seconds > 0.0 {
                let a = hostcpu::snapshot(pid).ok();
                let t0 = Instant::now();
                std::thread::sleep(Duration::from_secs_f64(idle_seconds));
                let wall = t0.elapsed().as_secs_f64();
                let b = hostcpu::snapshot(pid).ok();
                match (a, b) {
                    (Some(a), Some(b)) if wall > 0.0 => {
                        (b.host_nonidle_s - a.host_nonidle_s).max(0.0) / wall
                    }
                    _ => 0.0,
                }
            } else {
                0.0
            };
            let s0 = hostcpu::snapshot(pid);
            let p0 = peer_pid.and_then(|p| hostcpu::snapshot(Some(p)).ok());
            let t0 = Instant::now();
            std::thread::sleep(Duration::from_secs_f64(seconds.max(0.05)));
            let wall = t0.elapsed().as_secs_f64();
            let s1 = hostcpu::snapshot(pid);
            let p1 = peer_pid.and_then(|p| hostcpu::snapshot(Some(p)).ok());
            let (Ok(s0), Ok(s1)) = (s0, s1) else {
                eprintln!("hoststat: snapshot failed");
                std::process::exit(1);
            };
            let host_delta_s = (s1.host_nonidle_s - s0.host_nonidle_s).max(0.0);
            let mut host_cpu_s = (host_delta_s - idle_rate * wall).max(0.0);
            if let (Some(p0), Some(p1)) = (&p0, &p1) {
                let peer_cpu =
                    (p1.proc_cpu_s.unwrap_or(0.0) - p0.proc_cpu_s.unwrap_or(0.0)).max(0.0);
                host_cpu_s = (host_cpu_s - peer_cpu).max(0.0);
            }
            let proc_cpu_s = (s1.proc_cpu_s.unwrap_or(0.0) - s0.proc_cpu_s.unwrap_or(0.0)).max(0.0);
            let minflt = s1
                .proc_minflt
                .unwrap_or(0)
                .saturating_sub(s0.proc_minflt.unwrap_or(0));
            let gb = bytes / 1e9;
            let per_gb = |v: f64| if gb > 0.0 { v / gb } else { 0.0 };
            let metrics = json!({
                "cpu_s_per_gb_host": {"value": per_gb(host_cpu_s), "unit": "s/GB", "better": "lower", "n": 1, "cv": 0.0},
                "cpu_s_per_gb_engine": {"value": per_gb(proc_cpu_s), "unit": "s/GB", "better": "lower", "n": 1, "cv": 0.0},
                "minflt_per_row": {"value": if rows > 0.0 { minflt as f64 / rows } else { 0.0 }, "unit": "faults/row", "better": "lower", "n": 1, "cv": 0.0},
            });
            let rec = hostcpu::build_fingerprint();
            let env = hostcpu::env_id(&rec);
            let doc = hostcpu::result_record(
                &scenario,
                &gate,
                &path,
                &build_id,
                &opt_str("artifact-sha256", ""),
                &env,
                &now_iso(),
                0.0,
                wall,
                true,
                Vec::new(),
                metrics,
                Vec::new(),
            );
            let text = serde_json::to_string(&doc).unwrap();
            if let Some(out) = opt.get("out") {
                let _ = std::fs::write(out, text.as_bytes());
            }
            println!("{text}");
            let _ = std::io::stdout().flush();
        }
        _ => {
            eprintln!(
                "usage: hoststat <fingerprint|snapshot|selftest|measure> [options]\n  fingerprint [--out-dir DIR]\n  snapshot [--pid PID]\n  selftest [--seconds S] [--out FILE]\n  measure [--scenario NAME] [--gate G] [--path P] [--bytes N] [--rows N] [--seconds S] [--idle-seconds S] [--pid PID] [--peer-pid PID] [--out FILE]"
            );
            std::process::exit(2);
        }
    }
}
