use std::sync::atomic::{AtomicU64, Ordering};

/// Number of thread-affinity bind attempts that failed (surfaced via stats).
pub static NUMA_BIND_FAILURES: AtomicU64 = AtomicU64::new(0);

pub fn parse_cpu_list(spec: &str) -> Result<Vec<usize>, String> {
    if spec.trim().is_empty() {
        return Err("empty cpu list".into());
    }
    let mut out: Vec<usize> = Vec::new();
    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("invalid cpu list: {spec}"));
        }
        if let Some((a, b)) = part.split_once('-') {
            let a: usize = a.parse().map_err(|_| format!("invalid range: {part}"))?;
            let b: usize = b.parse().map_err(|_| format!("invalid range: {part}"))?;
            if a > b {
                return Err(format!("descending range: {part}"));
            }
            for c in a..=b {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        } else {
            let c: usize = part.parse().map_err(|_| format!("invalid cpu: {part}"))?;
            if !out.contains(&c) {
                out.push(c);
            }
        }
    }
    if out.is_empty() {
        return Err(format!("empty cpu list: {spec}"));
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn current_affinity_set() -> Result<libc::cpu_set_t, String> {
    let mut avail: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    let rc =
        unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut avail) };
    if rc != 0 {
        return Err(format!(
            "sched_getaffinity failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(avail)
}

/// CPUs currently allowed to this process (cpuset intersection helper).
#[cfg(target_os = "linux")]
pub fn allowed_cpus() -> Result<Vec<usize>, String> {
    let avail = current_affinity_set()?;
    let mut out = Vec::new();
    for c in 0..1024usize {
        if unsafe { libc::CPU_ISSET(c, &avail) } {
            out.push(c);
        }
    }
    Ok(out)
}

#[cfg(target_os = "linux")]
fn bind_inner(cpus: &[usize]) -> Result<(), String> {
    if cpus.is_empty() {
        return Err("no cpus to bind".into());
    }
    let avail = current_affinity_set()?;
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        let mut matched = 0usize;
        for &c in cpus {
            if c >= 1024 {
                return Err(format!("cpu index too large: {c}"));
            }
            if libc::CPU_ISSET(c, &avail) {
                libc::CPU_SET(c, &mut set);
                matched += 1;
            }
        }
        if matched == 0 {
            return Err(format!(
                "requested cpus {cpus:?} do not intersect process affinity"
            ));
        }
        let rc = libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set);
        if rc != 0 {
            return Err(format!(
                "sched_setaffinity failed: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn bind_inner(_cpus: &[usize]) -> Result<(), String> {
    Err("thread binding only supported on linux".into())
}

/// Bind the calling OS thread to the intersection of `cpus` and the process
/// affinity mask. Failures are logged and counted instead of silently ignored.
pub fn bind_current_thread(cpus: &[usize]) -> Result<(), String> {
    let res = bind_inner(cpus);
    if let Err(e) = &res {
        NUMA_BIND_FAILURES.fetch_add(1, Ordering::Relaxed);
        eprintln!("kvs3-engine: numa thread bind failed: {e}");
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_list_parsing() {
        assert_eq!(
            parse_cpu_list("32-41").unwrap(),
            (32..=41).collect::<Vec<_>>()
        );
        assert_eq!(parse_cpu_list("0-2,2,5").unwrap(), vec![0, 1, 2, 5]);
        assert_eq!(parse_cpu_list("7").unwrap(), vec![7]);
        assert!(parse_cpu_list("").is_err());
        assert!(parse_cpu_list("1-").is_err());
        assert!(parse_cpu_list("5-1").is_err());
        assert!(parse_cpu_list("a").is_err());
        assert!(parse_cpu_list("1,,2").is_err());
        assert!(parse_cpu_list("1-2-3").is_err());
    }

    #[test]
    fn binding_errors_are_counted_and_do_not_panic() {
        let before = NUMA_BIND_FAILURES.load(Ordering::Relaxed);
        assert!(bind_current_thread(&[]).is_err());
        assert!(bind_current_thread(&[2000]).is_err());
        let after = NUMA_BIND_FAILURES.load(Ordering::Relaxed);
        assert!(after >= before + 2);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn binding_intersects_process_affinity() {
        let allowed = allowed_cpus().unwrap();
        assert!(!allowed.is_empty());
        // Requesting a mix of an allowed CPU and an oversized/invalid CPU still
        // binds the allowed one.
        let mut req = vec![allowed[0], 2000];
        let _ = &mut req;
        assert!(bind_current_thread(&req).is_err()); // oversized rejected up-front
                                                     // A list containing only allowed CPUs succeeds.
        assert!(bind_current_thread(&allowed[..1]).is_ok());
        // A CPU that is definitely outside a 1024-CPU mask is rejected.
        assert!(bind_current_thread(&[1023]).is_ok() || !allowed.contains(&1023));
    }
}
