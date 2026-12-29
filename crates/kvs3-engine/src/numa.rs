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
        crate::logging::log_raw(format!("kvs3-engine: numa thread bind failed: {e}"));
    }
    res
}

/// Choose the NUMA node for kvs3-io threads: slot region when >=60% of sampled
/// pages live on one node, otherwise the NIC's node (DP-12).
pub fn resolve_node(nic_node: Option<usize>, slot_hist: Option<&[(usize, u64)]>) -> Option<usize> {
    if let Some(hist) = slot_hist {
        let total: u64 = hist.iter().map(|(_, c)| *c).sum();
        if total > 0 {
            if let Some((node, count)) = hist.iter().max_by_key(|(_, c)| *c) {
                if *count as f64 >= 0.6 * total as f64 {
                    return Some(*node);
                }
            }
        }
    }
    nic_node
}

/// CPUs of \`node\` intersected with the process allowed set, minus cpus
/// explicitly pinned by worker children. Returns None when fewer than
/// \`threads\` CPUs remain.
pub fn choose_cpus(
    node: usize,
    allowed: &[usize],
    excluded: &std::collections::HashSet<usize>,
    threads: usize,
) -> Option<Vec<usize>> {
    let mut cpus: Vec<usize> = allowed
        .iter()
        .copied()
        .filter(|c| !excluded.contains(c))
        .filter(|c| cpu_belongs_to_node(*c, node))
        .collect();
    cpus.sort_unstable();
    (cpus.len() >= threads.max(1)).then_some(cpus)
}

#[cfg(target_os = "linux")]
fn cpu_belongs_to_node(cpu: usize, node: usize) -> bool {
    let path = format!("/sys/devices/system/node/node{node}/cpulist");
    let Ok(text) = std::fs::read_to_string(path) else {
        return true;
    };
    for part in text.trim().split(',') {
        if part.is_empty() {
            continue;
        }
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
                if (a..=b).contains(&cpu) {
                    return true;
                }
            }
        } else if part.parse::<usize>() == Ok(cpu) {
            return true;
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn cpu_belongs_to_node(_cpu: usize, _node: usize) -> bool {
    true
}

/// Read the NUMA node of a network interface from sysfs (bond -> lower_*).
#[cfg(target_os = "linux")]
pub fn numa_node_of_iface(root: &std::path::Path, iface: &str) -> Option<usize> {
    let dir = root.join(iface);
    let dev = dir.join("device");
    if let Ok(text) = std::fs::read_to_string(dev.join("numa_node")) {
        if let Ok(n) = text.trim().parse::<i64>() {
            if n >= 0 {
                return Some(n as usize);
            }
        }
    }
    // Bond/bridge lower interfaces.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("lower_") {
                let lower = name.trim_start_matches("lower_");
                if let Ok(text) = std::fs::read_to_string(root.join(lower).join("device/numa_node"))
                {
                    if let Ok(n) = text.trim().parse::<i64>() {
                        if n >= 0 {
                            return Some(n as usize);
                        }
                    }
                }
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn iface_of_local(ep: std::net::SocketAddr) -> Option<String> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect(ep).ok()?;
    let local = match sock.local_addr().ok()? {
        std::net::SocketAddr::V4(a) => a,
        _ => return None,
    };
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills head; freed below via freeifaddrs.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {
        return None;
    }
    let mut found = None;
    let mut cur = head;
    while !cur.is_null() {
        // SAFETY: cur points to a valid ifaddrs entry from getifaddrs.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_addr.is_null() {
            let sa = unsafe { &*ifa.ifa_addr };
            if sa.sa_family as i32 == libc::AF_INET {
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                if sin.sin_addr.s_addr == u32::from(*local.ip()).to_be() {
                    let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) };
                    found = Some(name.to_string_lossy().to_string());
                    break;
                }
            }
        }
        cur = ifa.ifa_next;
    }
    unsafe { libc::freeifaddrs(head) };
    found
}

#[cfg(target_os = "linux")]
fn sample_node_of_page(addr: usize) -> Option<usize> {
    let mut page = addr as *mut libc::c_void;
    let mut status: libc::c_int = 0;
    // SAFETY: move_pages with nodes=NULL queries the current node of page.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_move_pages,
            0,
            1usize,
            &mut page,
            std::ptr::null_mut::<*mut libc::c_int>(),
            &mut status,
            0,
        )
    };
    if rc == 1 && status >= 0 {
        Some(status as usize)
    } else {
        None
    }
}

/// Automatic CPU set for kvs3-io threads: NIC node unless slot region pages
/// majority votes for another node (DP-12). Returns None on any lookup failure.
#[cfg(target_os = "linux")]
pub fn auto_cpus(
    ep: std::net::SocketAddr,
    region: &crate::slots::SlotRegion,
    threads: usize,
) -> Option<Vec<usize>> {
    let iface = iface_of_local(ep)?;
    let nic_node = numa_node_of_iface(std::path::Path::new("/sys/class/net"), &iface);
    let mut hist_map = std::collections::HashMap::<usize, u64>::new();
    let blocks = region.blocks_2m().min(512);
    let addr0 = region.slot_addr(0).ok()?;
    for i in 0..blocks {
        let addr = addr0 + i * (2 * 1024 * 1024);
        if let Some(n) = sample_node_of_page(addr) {
            *hist_map.entry(n).or_insert(0) += 1;
        }
    }
    let hist: Vec<(usize, u64)> = hist_map.into_iter().collect();
    let node = resolve_node(nic_node, (!hist.is_empty()).then_some(hist.as_slice()))?;
    let allowed = allowed_cpus().ok()?;
    let excluded = std::collections::HashSet::new();
    choose_cpus(node, &allowed, &excluded, threads)
}

#[cfg(not(target_os = "linux"))]
pub fn auto_cpus(
    _ep: std::net::SocketAddr,
    _region: &crate::slots::SlotRegion,
    _threads: usize,
) -> Option<Vec<usize>> {
    None
}

#[cfg(test)]
#[path = "tests/numa.rs"]
mod tests;
