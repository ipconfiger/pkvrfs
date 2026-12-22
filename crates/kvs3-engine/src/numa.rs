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

/// Bind the calling OS thread to the given CPUs. Returns an error on unsupported platforms.
#[cfg(target_os = "linux")]
pub fn bind_current_thread(cpus: &[usize]) -> Result<(), String> {
    if cpus.is_empty() {
        return Err("no cpus to bind".into());
    }
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_ZERO(&mut set);
        for &c in cpus {
            if c >= 1024 {
                return Err(format!("cpu index too large: {c}"));
            }
            libc::CPU_SET(c, &mut set);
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
pub fn bind_current_thread(_cpus: &[usize]) -> Result<(), String> {
    Err("thread binding only supported on linux".into())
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
    fn binding_errors() {
        assert!(bind_current_thread(&[]).is_err());
        assert!(bind_current_thread(&[2000]).is_err());
        // Binding to an existing CPU range should succeed or fail due to container cpuset;
        // just ensure it does not panic.
        let _ = bind_current_thread(&[0]);
    }
}
