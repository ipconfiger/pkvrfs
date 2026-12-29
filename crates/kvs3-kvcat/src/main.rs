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
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    config_path = v.clone();
                }
            }
            "--check-config" => check_config = true,
            "--strict" => strict = true,
            "--print-features" => print_features = true,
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
    let state = Arc::new(KvcatState::new(cfg.clone(), Some(s3)));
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
            let mut interval = tokio::time::interval(Duration::from_secs(60));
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

    let app = router(Arc::new(AppState {
        state: state.clone(),
    }));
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
}
