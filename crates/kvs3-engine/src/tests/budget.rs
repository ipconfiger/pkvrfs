use super::*;

fn cfg() -> EngineConfig {
    EngineConfig {
        io: crate::config::IoCfg {
            link_bytes_per_s: 11_500_000_000,
            fleet_size: 4,
            ..Default::default()
        },
        write_policy: crate::config::WritePolicyCfg {
            static_rate_bytes_s: 1000,
            write_burst_bytes: 4000,
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn read_demand_uses_real_backlog_and_ema_floor() {
    let mut b = Budget::new(&cfg(), 0);
    // Idle reports zero demand.
    assert_eq!(b.read_demand_bytes_per_s(), 0.0);
    b.update_read_demand(0, None);
    assert_eq!(b.read_demand_bytes_per_s(), 0.0);
    // 2 MiB queued with 1 s remaining deadline reports 2 MiB/s.
    b.inflight_read_bytes = 1024;
    b.update_read_demand(2_000_000, Some(1.0));
    assert!((b.read_demand_bytes_per_s() - 2_001_024.0).abs() < 1.0);
    // Shorter deadline (clamped to 0.2 s) raises the rate.
    b.update_read_demand(1_000_000, Some(0.01));
    assert!((b.read_demand_bytes_per_s() - (1_001_024.0 / 0.2)).abs() < 1.0);
    // EMA acts as a lower bound when backlog is present.
    let mut b2 = Budget::new(&cfg(), 0);
    b2.on_get_bytes(10_000_000);
    b2.sample_tick(1000);
    let ema = b2.ema;
    assert!(ema > 0.0);
    b2.update_read_demand(10, Some(1.0));
    assert!((b2.read_demand_bytes_per_s() - ema).abs() < 1e-6);
    // But idle never reports the EMA floor.
    b2.inflight_read_bytes = 0;
    b2.update_read_demand(0, None);
    assert_eq!(b2.read_demand_bytes_per_s(), 0.0);
}

#[test]
fn idle_share_uses_grant_and_fallback() {
    let mut b = Budget::new(&cfg(), 0);
    // Before heartbeat falls back to C/N.
    assert_eq!(b.b_share(), 11_500_000_000.0 / 4.0);
    assert_eq!(b.q_max(), b.b_share());
    b.on_heartbeat_ok(500.0, 100.0, true, 1000);
    // Not saturated returns the grant.
    assert_eq!(b.b_share(), 500.0);
    // Saturated window shrinks toward EMA but floors at grant*0.25.
    b.on_get_bytes(300);
    b.sample_tick(2000);
    assert!(b.ema > 0.0 && b.ema < 500.0);
    // Saturated window with a non-empty EMA uses max(ema, grant*0.25).
    let ema = b.ema;
    b.on_get_bytes(300);
    b.note_read_blocked();
    b.sample_tick(3000);
    assert!(b.saturated);
    assert!(b.ema > 0.0);
    assert!((b.b_share() - b.ema.max(125.0)).abs() < 1e-9);
    assert!(b.b_share() >= 125.0 && b.b_share() <= 500.0);
    let _ = ema;
    // Saturated with an empty window floors at grant*0.25.
    b.note_read_blocked();
    b.sample_tick(4000);
    assert_eq!(b.b_share(), 125.0);
    // EMA above grant clamps to grant.
    let mut b2 = Budget::new(&cfg(), 0);
    b2.on_heartbeat_ok(100.0, 100.0, true, 1000);
    b2.on_get_bytes(10000);
    b2.sample_tick(2000);
    b2.on_get_bytes(10000);
    b2.note_read_blocked();
    b2.sample_tick(3000);
    assert_eq!(b2.b_share(), 100.0);
    // Unreachable catalog falls back to C/N.
    b2.on_catalog_unreachable(4000);
    assert!(!b2.reachable);
    assert_eq!(b2.b_share(), 11_500_000_000.0 / 4.0);
    // sample_tick with no elapsed does nothing; empty window decays ema.
    b2.last_tick_ms = 4000;
    b2.sample_tick(4000);
    b2.sample_tick(5000);
    assert!(b2.ema < 10000.0);
}

#[test]
fn write_bucket_limits_and_allows_job_overdraft() {
    let mut b = Budget::new(&cfg(), 0);
    // Capacity/overdraft is 4000.
    assert_eq!(b.available_write(0), 4000.0);
    assert!(b.try_take_write(3000, 0));
    assert!(b.try_take_write(4000, 0));
    // Debt is now -3000, still within overdraft (>= -4000) for 1000 more.
    assert!(b.try_take_write(1000, 0));
    assert!(!b.try_take_write(1, 0));
    // C032: the job admitted at the exact overdraft boundary leaves a
    // sub-row epsilon so its upload rechecks still observe write_ready=true;
    // no further write can be admitted.
    assert!(b.write_ready(0));
    // Heartbeat updates rate; refill after 1s.
    b.on_heartbeat_ok(500.0, 2000.0, true, 1000);
    assert_eq!(b.write_rate, 2000.0);
    // One second of refill at the old rate moved debt from about -4000 to
    // about -3000 (the C032 sub-row epsilon remains).
    assert!((b.write_tokens + 3000.0).abs() < 1e-2);
    assert!(b.try_take_write(1000, 2000));
    // Write disabled by heartbeat.
    b.on_heartbeat_ok(500.0, 2000.0, false, 2000);
    assert!(!b.write_ready(2000));
    assert!(!b.try_take_write(1, 2000));
    // Re-enabled, auto stop blocks writes.
    b.on_heartbeat_ok(500.0, 2000.0, true, 3000);
    b.write_auto_stopped = true;
    assert!(!b.write_ready(3000));
    assert!(!b.try_take_write(1, 3000));
    // Catalog unreachable uses static rate fallback.
    b.write_auto_stopped = false;
    b.on_catalog_unreachable(4000);
    assert_eq!(b.write_rate, 1000.0);
    assert!(b.write_ready(5000));
}

#[test]
fn zero_grant_bootstraps_from_link_and_active_instances() {
    let c = cfg();
    let mut b = Budget::new(&c, 0);
    b.on_heartbeat_ok_with_link(0.0, 10_000.0, 2, 100.0, true, 1000);
    assert_eq!(b.b_share(), 5000.0);
    // A positive server grant is used verbatim.
    b.on_heartbeat_ok_with_link(900.0, 10_000.0, 2, 100.0, true, 2000);
    assert_eq!(b.b_share(), 900.0);
}

#[test]
fn refund_write_refills_caps_and_never_leaks() {
    let mut b = Budget::new(&cfg(), 0);
    // Capacity/overdraft is 4000, tokens start at capacity.
    assert!(b.try_take_write(3000, 0));
    assert!((b.available_write(0) - 1000.0).abs() < 1e-6);
    // Refund without elapsed time restores the exact amount.
    b.refund_write(2000, 0);
    assert!((b.available_write(0) - 3000.0).abs() < 1e-6);
    // Refund never exceeds capacity.
    b.refund_write(10_000, 0);
    assert!((b.available_write(0) - 4000.0).abs() < 1e-6);
    // Refill happens before the refund is clamped to capacity.
    assert!(b.try_take_write(2000, 0));
    b.refund_write(3000, 1000);
    // After 1s at 1000 B/s: 0 - ... tokens = (2000 + 1000 + 3000).min(4000)=4000.
    assert!((b.available_write(1000) - 4000.0).abs() < 1e-6);
    // Zero refund is a no-op.
    b.refund_write(0, 5000);
    assert!((b.write_tokens - 4000.0).abs() < 1e-6);
}

#[test]
fn default_burst_is_large_enough_for_large_jobs() {
    let mut c = cfg();
    c.write_policy.write_burst_bytes = 0;
    let mut b = Budget::new(&c, 0);
    assert!(b.write_capacity >= 4.0 * 1024.0 * 1024.0 * 1024.0);
    // A 2.7 GiB job (128 x 20 MiB) fits the default burst.
    let job = 128u64 * 20 * 1024 * 1024;
    assert!(b.try_take_write(job, 0));
    // A second job can still proceed via overdraft (up to capacity).
    assert!(b.write_ready(0));
}
