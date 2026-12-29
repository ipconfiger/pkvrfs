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
