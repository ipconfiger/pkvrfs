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
#[path = "tests/numa.rs"]
mod tests;
