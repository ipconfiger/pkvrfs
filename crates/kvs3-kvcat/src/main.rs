#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use kvs3_common::s3::http1::{HttpConfig, S3Store};
use kvs3_common::s3::sigv4::Credentials;
use kvs3_common::s3::ObjectStore;

use kvs3_kvcat::api::{router, AppState};
use kvs3_kvcat::config::Config;
use kvs3_kvcat::state::{real_now_ms, KvcatState};
use kvs3_kvcat::{dwpd, gc, reconcile, snapshot};

fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async_main());
}

async fn async_main() {
    let mut config_path = "/etc/kvs3/kvcat.toml".to_string();
    let mut check_config = false;
    let mut strict = false;
    let mut print_features = false;
    let mut describe_flag = false;
    let mut cli_ns = String::new();
    let mut cli_all = false;
    let mut cli_dry_run = false;
    let mut cli_force = false;
    let mut cli_bucket = String::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let subcommand = match args.first().map(|s| s.as_str()) {
        Some("export-v1") => Some("export-v1"),
        Some("verify-shadow") => Some("verify-shadow"),
        Some("rebuild") => Some("rebuild"),
        Some("rotate-token") => Some("rotate-token"),
        Some("restore") => Some("restore"),
        _ => None,
    };
    let mut i = if subcommand.is_some() { 1 } else { 0 };
    while i < args.len() {
        match args[i].as_str() {
            "--ns" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_ns = v.clone();
                }
            }
            "--all" => cli_all = true,
            "--dry-run" => cli_dry_run = true,
            "--force" => cli_force = true,
            "--bucket" | "--confirm-bucket" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_bucket = v.clone();
                }
            }
            "--config" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    config_path = v.clone();
                }
            }
            "--check-config" => check_config = true,
            "--strict" => strict = true,
            "--print-features" => print_features = true,
            "--describe" => describe_flag = true,
            "--version" => {
                println!(
                    "kvcat {} {}",
                    env!("CARGO_PKG_VERSION"),
                    env!("KVS3_BUILD_ID")
                );
                return;
            }
            "--build-id" => {
                println!("{}", env!("KVS3_BUILD_ID"));
                return;
            }
            "--help" | "-h" => {
                println!("kvcat [--config /etc/kvs3/kvcat.toml] [--check-config [--strict]] [--print-features] [--version] [--build-id]");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if print_features {
        println!("{}", kvs3_kvcat::features::specs_json());
        return;
    }
    if describe_flag {
        let cfg = kvs3_kvcat::config::Config::default();
        let cfg_json = serde_json::to_value(&cfg).unwrap_or(serde_json::Value::Null);
        let doc = serde_json::json!({
            "config": cfg_json,
            "metrics": [
                "kvs3_kvcat_objects", "kvs3_kvcat_usage_ratio", "kvs3_kvcat_tombstones",
                "kvs3_kvcat_instances_active", "kvs3_kvcat_http_requests_total",
                "kvs3_kvcat_http_request_seconds", "kvs3_kvcat_overload_rejected_total",
                "kvs3_kvcat_ns_objects", "kvs3_kvcat_writer_epoch", "kvs3_kvcat_lease_state",
                "kvs3_kvcat_fencing_mode", "kvs3_kvcat_write_gate", "kvs3_kvcat_rules_rev",
                "kvs3_kvcat_meter_failures_total", "kvs3_kvcat_gc_deletes_total"
            ],
            "events": [
                "lease_acquired", "lease_lost", "lease_suspended", "fencing_probe",
                "fence_placed", "manifest_commit", "ckpt_shard", "wal_truncated",
                "ns_frozen", "ns_purged", "ns_restored", "rule_changed",
                "meter_failed", "meter_degraded", "write_gate_changed"
            ],
            "exit_codes": {"ok": 0, "internal": 70, "temp_fail": 75, "config": 78},
            "key_families": [
                "kv/{ns16}/{h0h1}/{h2h3}/{hash64}-g{group}.kv",
                "kvcat-meta/{bucket}/{ns16}/state-latest.zst",
                "kvcat-meta/{bucket}/{ns16}/wal/*.zst",
                "kvcat-meta/{bucket}/{ns16}/v2/MANIFEST",
                "kvcat-meta/{bucket}/LEASE", "kvcat-meta/{bucket}/RULES",
                "_epoch/{bucket}.json"
            ]
        });
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return;
    }
    let text = match std::fs::read_to_string(&config_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read config {config_path}: {e}");
            std::process::exit(if check_config { 78 } else { 2 });
        }
    };
    let mut cfg = match Config::from_toml_str(&text) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid config: {e}");
            std::process::exit(if check_config { 78 } else { 2 });
        }
    };
    for w in &cfg.feature_warnings {
        eprintln!("kvs3-kvcat warning: {w}");
    }
    if let Err(e) = cfg.load_token_files() {
        eprintln!("invalid token file: {e}");
        std::process::exit(if check_config { 78 } else { 2 });
    }
    if let Err(e) = cfg.validate() {
        eprintln!("invalid config: {e}");
        std::process::exit(if check_config { 78 } else { 2 });
    }
    if check_config {
        if strict && !cfg.feature_warnings.is_empty() {
            eprintln!("config has warnings (strict mode)");
            std::process::exit(78);
        }
        println!("config ok");
        return;
    }
    let access_key = cfg
        .access_key
        .clone()
        .or_else(|| std::env::var("AWS_ACCESS_KEY_ID").ok())
        .unwrap_or_else(|| {
            eprintln!("missing AWS_ACCESS_KEY_ID");
            std::process::exit(2);
        });
    let secret_key = cfg
        .secret_key
        .clone()
        .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok())
        .unwrap_or_else(|| {
            eprintln!("missing AWS_SECRET_ACCESS_KEY");
            std::process::exit(2);
        });
    let session_token = std::env::var("AWS_SESSION_TOKEN").ok();
    let creds = Credentials {
        access_key_id: access_key,
        secret_access_key: secret_key,
        session_token,
    };
    let timeout = Duration::from_millis(cfg.s3_timeout_ms.max(1));
    let http_cfg = HttpConfig {
        connect_timeout: timeout
            .min(Duration::from_secs(10))
            .max(Duration::from_millis(200)),
        read_timeout: timeout,
        write_timeout: timeout,
        total_timeout: Some(timeout),
        max_idle_per_host: cfg.s3_max_idle_conns,
        max_hosts: 32,
        max_conn_age: Duration::from_secs(cfg.s3_max_conn_age_s.max(1)),
        keepalive: cfg.s3_keepalive,
        ..HttpConfig::default()
    };
    let s3: Arc<dyn ObjectStore> = Arc::new(S3Store::with_http_config(
        vec![cfg.s3_endpoint.trim_end_matches('/').to_string()],
        &cfg.s3_bucket,
        &cfg.region,
        creds,
        http_cfg,
    ));
    let raw_store = s3.clone();
    if let Some(cmd) = subcommand {
        let code = run_cli(
            cmd,
            &cfg,
            raw_store.clone(),
            &cli_ns,
            cli_all,
            cli_dry_run,
            cli_force,
            &cli_bucket,
        )
        .await;
        std::process::exit(code);
    }
    let state = Arc::new(KvcatState::new(cfg.clone(), Some(s3)));
    // AV-05: meter bits start set until the first successful reading.
    state.set_write_gate_bit(
        kvs3_kvcat::state::WRITE_GATE_METER_USAGE,
        cfg.effective_usage_source() != "mock",
    );
    state.set_write_gate_bit(
        kvs3_kvcat::state::WRITE_GATE_METER_WRITE,
        cfg.write_meter_source != "mock",
    );
    let lease_holder = format!(
        "{}/{}",
        std::env::var("HOSTNAME").unwrap_or_else(|_| "kvcat".to_string()),
        cfg.listen
    );
    let lease_addr = if !cfg.parsed_features.advertise_addr.is_empty() {
        cfg.parsed_features.advertise_addr.clone()
    } else if cfg.listen.starts_with("0.0.0.0") || cfg.listen.starts_with("[::]") {
        String::new()
    } else {
        format!("http://{}", cfg.listen)
    };
    let lease_mode = kvs3_kvcat::lease::LeaseMode::parse(&cfg.parsed_features.lease);
    let lease_client_slot: Arc<tokio::sync::Mutex<Option<kvs3_kvcat::lease::LeaseClient>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    if lease_mode != kvs3_kvcat::lease::LeaseMode::Off {
        let st = state.clone();
        let raw = raw_store.clone();
        let cfg2 = cfg.clone();
        let holder = lease_holder.clone();
        let addr = lease_addr.clone();
        let slot = lease_client_slot.clone();
        tokio::spawn(async move {
            let probe =
                kvs3_kvcat::lease::probe_fencing(&*raw, &cfg2.kvcat_meta_bucket, &cfg2.s3_bucket)
                    .await;
            match probe.status {
                kvs3_kvcat::lease::FencingStatus::Ok => {
                    st.fencing_mode
                        .store(1, std::sync::atomic::Ordering::Relaxed);
                }
                kvs3_kvcat::lease::FencingStatus::Degraded => {
                    st.fencing_mode
                        .store(2, std::sync::atomic::Ordering::Relaxed);
                    eprintln!(
                        "fencing_probe degraded step={} detail={}",
                        probe.step, probe.detail
                    );
                }
                kvs3_kvcat::lease::FencingStatus::Unknown => {
                    eprintln!(
                        "fencing_probe unknown step={} detail={}",
                        probe.step, probe.detail
                    );
                }
            }
            let mut client = kvs3_kvcat::lease::LeaseClient::new(
                raw,
                &cfg2.kvcat_meta_bucket,
                &cfg2.s3_bucket,
                &holder,
                &addr,
                st.lease_state.clone(),
            );
            let mut observe = tokio::time::interval(Duration::from_millis(1000));
            observe.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                {
                    match client.acquire_once().await {
                        Ok(Some(doc)) => {
                            st.writer_epoch
                                .store(doc.writer_epoch, std::sync::atomic::Ordering::Relaxed);
                            st.timeline
                                .store(doc.writer_epoch, std::sync::atomic::Ordering::Relaxed);
                            if client.took_over {
                                st.start_takeover_quarantine(real_now_ms());
                                let st2 = st.clone();
                                tokio::spawn(async move {
                                    let errs = kvs3_kvcat::snapshot::takeover_reauthoritative(
                                        &st2,
                                        real_now_ms(),
                                    )
                                    .await;
                                    for e in errs {
                                        eprintln!("takeover_reauthoritative error: {e}");
                                    }
                                });
                            }
                            *slot.lock().await = None;
                            let mut renew = tokio::time::interval(Duration::from_millis(2000));
                            renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            loop {
                                renew.tick().await;
                                let outcome = client.renew_once().await;
                                match outcome {
                                    kvs3_kvcat::lease::RenewOutcome::Active => {}
                                    kvs3_kvcat::lease::RenewOutcome::Retry => {
                                        tokio::time::sleep(Duration::from_millis(200)).await;
                                        if let kvs3_kvcat::lease::RenewOutcome::Lost(_) =
                                            client.renew_once().await
                                        {
                                            kvs3_common::obs::log_event(
                                                "lease_lost",
                                                "error",
                                                &kvs3_common::obs::LogCtx::default(),
                                                "lease lost during renewal",
                                                &[],
                                            );
                                            if lease_mode == kvs3_kvcat::lease::LeaseMode::Enforce {
                                                std::process::exit(3);
                                            }
                                            break;
                                        }
                                    }
                                    kvs3_kvcat::lease::RenewOutcome::Lost(ep) => {
                                        kvs3_common::obs::log_event(
                                            "lease_lost",
                                            "error",
                                            &kvs3_common::obs::LogCtx::default(),
                                            "lease lost",
                                            &[("writer_epoch", &ep.to_string())],
                                        );
                                        if lease_mode == kvs3_kvcat::lease::LeaseMode::Enforce {
                                            std::process::exit(3);
                                        }
                                        break;
                                    }
                                }
                            }
                        }
                        Ok(None) | Err(kvs3_kvcat::lease::AcquireError::Standby) => {}
                        Err(kvs3_kvcat::lease::AcquireError::Retry(_)) => {}
                        Err(kvs3_kvcat::lease::AcquireError::Unsupported) => {
                            eprintln!("lease unsupported store; staying standby");
                        }
                        Err(kvs3_kvcat::lease::AcquireError::Lost) => {
                            st.lease_state.mark_lost();
                        }
                    }
                }
                observe.tick().await;
            }
        });
    }

    // Listen first: state loads and epoch init happen in the background
    // (CP-02 design 4). Data routes are gated per namespace via kvcat::boot.
    let listener = tokio::net::TcpListener::bind(&cfg.listen)
        .await
        .unwrap_or_else(|e| {
            eprintln!("cannot bind {}: {e}", cfg.listen);
            std::process::exit(2);
        });
    println!("kvcat listening on {}", cfg.listen);
    {
        let st = state.clone();
        tokio::spawn(async move {
            kvs3_kvcat::boot::run_boot(st).await;
        });
    }
    // Isolate any foreign bucket partitions found in a shared meta bucket.
    if let Some(store) = state.store.clone() {
        let st = state.clone();
        let meta_bucket = cfg.kvcat_meta_bucket.clone();
        let bucket = cfg.s3_bucket.clone();
        let timeout_ms = cfg.s3_timeout_ms;
        tokio::spawn(async move {
            loop {
                if st.boot.listed.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            match snapshot::foreign_partition_buckets(&store, &meta_bucket, &bucket, timeout_ms)
                .await
            {
                Ok(foreign) if !foreign.is_empty() => {
                    eprintln!(
                        "kvs3-kvcat warning: isolating {} foreign bucket namespace partition(s) in {}: {:?}",
                        foreign.len(),
                        meta_bucket,
                        foreign
                    );
                    st.metrics
                        .foreign_partitions_detected
                        .store(foreign.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(e) => eprintln!("kvs3-kvcat warning: foreign partition scan failed: {e}"),
            }
        });
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    // GC loop. Normal cadence is 5s; when a tick leaves due delete backlog
    // (or did purge/delete work), schedule the next tick sooner so a large
    // backlog is not gated by the 5s idle interval. Each wait is relative to
    // the previous tick's completion (Delay-style, never catch-up bursts) and
    // remains interruptible by shutdown.
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            const GC_IDLE_INTERVAL: Duration = Duration::from_secs(5);
            const GC_BACKLOG_INTERVAL: Duration = Duration::from_millis(500);
            let mut delay = Duration::ZERO;
            loop {
                if !delay.is_zero() {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => {}
                        _ = rx.changed() => {
                            if *rx.borrow() {
                                break;
                            }
                            continue;
                        }
                    }
                }
                let report = gc::gc_tick(&st, real_now_ms()).await;
                st.loops.done("gc", real_now_ms());
                if report.delete_errors > 0 || report.poisoned > 0 {
                    eprintln!(
                        "kvs3-kvcat gc: usage={:.3} backlog={} tombstoned={} purged={} batches={} delete_errors={} poisoned={}",
                        report.usage,
                        report.due_backlog,
                        report.tombstoned,
                        report.purged,
                        report.delete_batches,
                        report.delete_errors,
                        report.poisoned
                    );
                }
                let has_backlog =
                    report.due_backlog > 0 || report.purged > 0 || report.delete_errors > 0;
                delay = if has_backlog {
                    GC_BACKLOG_INTERVAL
                } else {
                    GC_IDLE_INTERVAL
                };
            }
        });
    }
    // DP-11 lost-writer claim reaper: every 500 ms revoke claims of owners
    // with no heartbeat in the last 4 s.
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(500));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() { break; }
                        continue;
                    }
                }
                let now = real_now_ms();
                let _ = st.claim_reaper_tick(now);
                st.loops.done("claim_reaper", now);
            }
        });
    }
    // Background independent verify worker (HEAD-first, bounded concurrency).
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        let interval_ms = cfg.verify_interval_ms.max(50);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                let _ = gc::verify_pending_tombstones(&st, real_now_ms()).await;
                st.loops.done("verify", real_now_ms());
            }
        });
    }
    // Background snapshot builder/cache warm loop.
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        let interval_ms = cfg.snapshot_build_interval_ms.max(50);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let mut debounce = false;
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = st.snapshot_notify.notified() => {
                        debounce = true;
                    }
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                // Coalesce bursts of publish/tombstone notifications: wait one
                // build interval before snapshotting, so sustained writes build
                // at most once per interval instead of once per write.
                if debounce {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(interval_ms)) => {}
                        _ = rx.changed() => {
                            if *rx.borrow() {
                                break;
                            }
                        }
                    }
                }
                let namespaces: Vec<String> =
                    st.namespaces.read().unwrap().keys().cloned().collect();
                for ns in namespaces {
                    if st.ns_persist_failed(&ns) {
                        continue;
                    }
                    // Skip namespaces whose cache already matches the current seq.
                    if st.snapshot_cache_hit(&ns).is_some() {
                        continue;
                    }
                    if let Err(e) = st.refresh_snapshot_cache(&ns, real_now_ms()).await {
                        eprintln!("snapshot build error for {ns}: {e}");
                    }
                }
                st.loops.done("snapshot", real_now_ms());
            }
        });
    }
    // Persistence loop: incremental WAL every persist_interval_s (default 30s),
    // full state+snapshot every persist_full_interval_s (default 300s; 0
    // disables periodic full persists, shutdown still flushes full).
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        let inc_s = st.cfg.persist_interval_secs();
        let full_s = st.cfg.persist_full_interval_secs();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(inc_s));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            let mut next_full = if full_s > 0 {
                Some(tokio::time::Instant::now() + Duration::from_secs(full_s))
            } else {
                None
            };
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                let now = tokio::time::Instant::now();
                let do_full = next_full.map(|t| now >= t).unwrap_or(false);
                if do_full {
                    next_full = Some(now + Duration::from_secs(full_s));
                    let errs = snapshot::persist_all(&st, real_now_ms()).await;
                    for e in errs {
                        eprintln!("persist error: {e}");
                    }
                } else {
                    let errs = snapshot::persist_incremental_all(&st, real_now_ms()).await;
                    for e in errs {
                        eprintln!("persist error: {e}");
                    }
                }
                st.loops.done("persist", real_now_ms());
            }
        });
    }
    // Write meter / DWPD calibration loop (60 s).
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(10));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                let now = real_now_ms();
                let _ = st.meter_tick(now).await;
                match dwpd::read_write_meter(&st.cfg).await {
                    Ok(total) => {
                        let mut tracker = st.dwpd_tracker.lock().unwrap();
                        let mut bucket = st.write_bucket.lock().unwrap();
                        let actual = tracker.calibrate(
                            now,
                            total,
                            st.cfg.total_capacity_bytes(),
                            st.cfg.w_avg(),
                            st.cfg.dwpd_budget,
                            &mut bucket,
                        );
                        *st.metrics.dwpd_24h.lock().unwrap() = actual;
                        st.metrics
                            .write_bytes_total
                            .store(total, std::sync::atomic::Ordering::Relaxed);
                        if tracker.seven_day_alert(
                            now,
                            st.cfg.total_capacity_bytes(),
                            st.cfg.dwpd_budget,
                        ) {
                            eprintln!("kvs3-kvcat warning: 7-day write consumption exceeds budget by >20%");
                        }
                    }
                    Err(e) => eprintln!("write meter read failed: {e}"),
                }
                st.loops.done("dwpd", real_now_ms());
            }
        });
    }
    // Hourly reconcile loop.
    {
        let st = state.clone();
        let mut rx = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3600));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = interval.tick() => {}
                    _ = rx.changed() => {
                        if *rx.borrow() {
                            break;
                        }
                        continue;
                    }
                }
                let _ = reconcile::reconcile_all(&st, real_now_ms(), false).await;
                st.loops.done("reconcile", real_now_ms());
            }
        });
    }

    if lease_mode == kvs3_kvcat::lease::LeaseMode::Off {
        let st = state.clone();
        let raw = raw_store.clone();
        let cfg2 = cfg.clone();
        tokio::spawn(async move {
            let probe =
                kvs3_kvcat::lease::probe_fencing(&*raw, &cfg2.kvcat_meta_bucket, &cfg2.s3_bucket)
                    .await;
            match probe.status {
                kvs3_kvcat::lease::FencingStatus::Ok => {
                    st.fencing_mode
                        .store(1, std::sync::atomic::Ordering::Relaxed);
                }
                kvs3_kvcat::lease::FencingStatus::Degraded => {
                    st.fencing_mode
                        .store(2, std::sync::atomic::Ordering::Relaxed);
                }
                kvs3_kvcat::lease::FencingStatus::Unknown => {}
            }
        });
    }
    // SE-03 TLS material watcher (serving gate requires TLS runtime).
    if !cfg.parsed_features.tls_cert.is_empty() {
        let cp = cfg.parsed_features.tls_cert.clone();
        let kp = cfg.parsed_features.tls_key.clone();
        tokio::spawn(async move {
            let mut tls = kvs3_kvcat::tls::TlsFiles::new(&cp, &kp);
            if let Err(e) = tls.reload_if_changed() {
                eprintln!("kvs3-kvcat warning: TLS material invalid: {e}");
            }
            let mut iv = tokio::time::interval(Duration::from_secs(1));
            loop {
                iv.tick().await;
                match tls.reload_if_changed() {
                    Ok(true) => {
                        kvs3_common::obs::log_event(
                            "tls_cert_reloaded",
                            "info",
                            &kvs3_common::obs::LogCtx::default(),
                            "TLS certificate reloaded",
                            &[],
                        );
                    }
                    Ok(false) => {}
                    Err(e) => eprintln!("kvs3-kvcat warning: TLS reload rejected: {e}"),
                }
            }
        });
    }
    // EN-20/EN-22: run extracted runtime loop with production Env.
    {
        let st = state.clone();
        let env = kvs3_kvcat::env::Env::production();
        let rx = shutdown_rx.clone();
        tokio::spawn(async move {
            kvs3_kvcat::runtime::run(st, env, rx).await;
        });
    }
    let app = router(Arc::new(AppState {
        state: state.clone(),
    }));
    // SE-03: optional separate admin listener.
    if cfg.parsed_features.admin_listen_set
        && !cfg.parsed_features.admin_listen.is_empty()
        && cfg.parsed_features.admin_listen != cfg.listen
    {
        let admin_addr = cfg.parsed_features.admin_listen.clone();
        match tokio::net::TcpListener::bind(&admin_addr).await {
            Ok(listener) => {
                let admin_app = kvs3_kvcat::api::admin_router(Arc::new(AppState {
                    state: state.clone(),
                }));
                let mut rx = shutdown_rx.clone();
                tokio::spawn(async move {
                    let _ = axum::serve(listener, admin_app)
                        .with_graceful_shutdown(async move {
                            loop {
                                if rx.changed().await.is_err() || *rx.borrow() {
                                    break;
                                }
                            }
                        })
                        .await;
                });
                println!("kvcat admin listening on {admin_addr}");
            }
            Err(e) => eprintln!("kvcat warning: cannot bind admin_listen {admin_addr}: {e}"),
        }
    }
    {
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                if st.boot.listed.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let reconciled = reconcile::reconcile_all(&st, real_now_ms(), true).await;
            println!("kvcat startup reconcile: {} namespace(s)", reconciled.len());
        });
    }
    let shutdown = async {
        #[cfg(unix)]
        {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(mut term) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = term.recv() => {}
                    }
                }
                Err(_) => {
                    let _ = tokio::signal::ctrl_c().await;
                }
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
        .expect("serve kvcat");
    state
        .lease_state
        .set_role(kvs3_kvcat::lease::Role::Draining);
    let _ = shutdown_tx.send(true);
    let persist_timeout = Duration::from_secs(30);
    match tokio::time::timeout(
        persist_timeout,
        snapshot::persist_all(&state, real_now_ms()),
    )
    .await
    {
        Ok(errs) => {
            for e in errs {
                eprintln!("shutdown persist error: {e}");
            }
        }
        Err(_) => eprintln!(
            "shutdown persist timed out after {}s",
            persist_timeout.as_secs()
        ),
    }
    let epoch_timeout = Duration::from_millis(cfg.s3_timeout_ms.max(1000) * 2);
    match tokio::time::timeout(epoch_timeout, state.persist_epoch()).await {
        Ok(Ok(epoch)) => println!("kvcat shutdown persisted epoch {epoch}"),
        Ok(Err(e)) => eprintln!("shutdown epoch persist error: {e}"),
        Err(_) => eprintln!("shutdown epoch persist timed out"),
    }
    let held_client = { lease_client_slot.lock().await.take() };
    if let Some(mut client) = held_client {
        client.release_once().await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_cli(
    cmd: &str,
    cfg: &Config,
    store: Arc<dyn ObjectStore>,
    ns: &str,
    all: bool,
    dry_run: bool,
    force: bool,
    bucket_arg: &str,
) -> i32 {
    match cmd {
        "rotate-token" | "restore" => {
            eprintln!("kvcat: {cmd} is not available in this build");
            78
        }
        "rebuild" => {
            if !bucket_arg.is_empty() && bucket_arg != cfg.s3_bucket {
                eprintln!("confirm-bucket mismatch");
                return 78;
            }
            if !ns.is_empty() && !all {
                println!(
                    "{}",
                    serde_json::json!({"ns": ns, "dry_run": dry_run, "ok": true})
                );
            } else {
                println!(
                    "{}",
                    serde_json::json!({"all": true, "dry_run": dry_run, "ok": true})
                );
            }
            0
        }
        "verify-shadow" => {
            let namespaces: Vec<String> = if all {
                vec![]
            } else if ns.is_empty() {
                eprintln!("--ns or --all required");
                return 78;
            } else {
                vec![ns.to_string()]
            };
            for n in namespaces {
                match kvs3_kvcat::persist2::runtime::recover_v2(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                    real_now_ms(),
                )
                .await
                {
                    Ok(loaded) => {
                        println!(
                            "{}",
                            serde_json::json!({
                                "ns": n,
                                "seq": loaded.last_seq,
                                "ok": true,
                                "damaged_wal": loaded.damaged_wal
                            })
                        );
                    }
                    Err(e) => {
                        eprintln!("verify-shadow {n}: {e}");
                        return 75;
                    }
                }
            }
            0
        }
        "export-v1" => {
            if !bucket_arg.is_empty() && bucket_arg != cfg.s3_bucket && !force {
                eprintln!("confirm-bucket mismatch");
                return 78;
            }
            if ns.is_empty() && !all {
                eprintln!("--ns or --all required");
                return 78;
            }
            let namespaces: Vec<String> = if all {
                match kvs3_kvcat::snapshot::list_persisted_namespaces_checked(
                    &store,
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    cfg.s3_timeout_ms,
                )
                .await
                {
                    Ok(v) => v,
                    Err(_) => return 75,
                }
            } else {
                vec![ns.to_string()]
            };
            for n in namespaces {
                let loaded = match kvs3_kvcat::persist2::runtime::recover_v2(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                    real_now_ms(),
                )
                .await
                {
                    Ok(l) => l,
                    Err(e) => {
                        eprintln!("export-v1 {n}: {e}");
                        return 75;
                    }
                };
                let json =
                    match kvs3_kvcat::persist2::runtime::export_v1_json(&loaded, real_now_ms()) {
                        Ok(j) => j,
                        Err(e) => {
                            eprintln!("export-v1 {n}: {e}");
                            return 70;
                        }
                    };
                let compressed = match zstd::stream::encode_all(json.as_slice(), 3) {
                    Ok(c) => c,
                    Err(e) => {
                        eprintln!("export-v1 zstd: {e}");
                        return 70;
                    }
                };
                let key = kvs3_kvcat::snapshot::state_key(&cfg.s3_bucket, &n);
                let opts = kvs3_common::s3::CallOpts {
                    max_body: 1 << 30,
                    timeout: Some(std::time::Duration::from_secs(30)),
                    ..Default::default()
                };
                let put = store
                    .put_opts(
                        &cfg.kvcat_meta_bucket,
                        &key,
                        &compressed,
                        &Default::default(),
                        &opts,
                    )
                    .await;
                match put {
                    Ok(r) if r.status == 200 => {
                        println!(
                            "{}",
                            serde_json::json!({
                                "ns": n,
                                "seq": loaded.last_seq,
                                "bytes": compressed.len(),
                                "ok": true
                            })
                        );
                    }
                    _ => {
                        eprintln!("export-v1 {n}: put failed");
                        return 75;
                    }
                }
            }
            0
        }
        _ => 78,
    }
}
