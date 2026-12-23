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
            "--help" | "-h" => {
                println!("kvcat [--config /etc/kvs3/kvcat.toml]");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let text = std::fs::read_to_string(&config_path).unwrap_or_else(|e| {
        eprintln!("cannot read config {config_path}: {e}");
        std::process::exit(2);
    });
    let mut cfg = Config::from_toml_str(&text).unwrap_or_else(|e| {
        eprintln!("invalid config: {e}");
        std::process::exit(2);
    });
    if let Err(e) = cfg.load_token_files() {
        eprintln!("invalid token file: {e}");
        std::process::exit(2);
    }
    if let Err(e) = cfg.validate() {
        eprintln!("invalid config: {e}");
        std::process::exit(2);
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
    let mut loaded = 0usize;
    let mut load_err = String::new();
    let mut backoff = 1u64;
    for attempt in 0..12 {
        match snapshot::load_all_persisted_checked(&state).await {
            Ok(n) => {
                loaded = n;
                load_err.clear();
                break;
            }
            Err(e) => {
                eprintln!("kvcat state load attempt {} failed: {e}", attempt + 1);
                load_err = e;
                if load_err.contains("403") || attempt == 11 {
                    eprintln!("kvcat state load failed permanently: {load_err}");
                    std::process::exit(2);
                }
                tokio::time::sleep(Duration::from_secs(backoff)).await;
                backoff = (backoff * 2).min(30);
            }
        }
    }
    println!("kvcat loaded {loaded} persisted namespace(s)");
    let mut epoch_backoff = 1u64;
    for attempt in 0..12 {
        match state.load_epoch().await {
            Ok(e) => {
                let (_, gen) = state.epoch_info();
                println!("kvcat epoch {e} generation {gen}");
                break;
            }
            Err(e) => {
                eprintln!("epoch load attempt {} failed: {e}", attempt + 1);
                if e.contains("403") || e.contains("belongs to bucket") || attempt == 11 {
                    eprintln!("epoch load failed: {e}");
                    std::process::exit(2);
                }
                tokio::time::sleep(Duration::from_secs(epoch_backoff)).await;
                epoch_backoff = (epoch_backoff * 2).min(30);
            }
        }
    }

    // Isolate any foreign bucket partitions found in a shared meta bucket.
    if let Some(store) = state.store.clone() {
        match snapshot::foreign_partition_buckets(
            &store,
            &cfg.kvcat_meta_bucket,
            &cfg.s3_bucket,
            cfg.s3_timeout_ms,
        )
        .await
        {
            Ok(foreign) if !foreign.is_empty() => {
                eprintln!(
                    "kvs3-kvcat warning: isolating {} foreign bucket namespace partition(s) in {}: {:?}",
                    foreign.len(),
                    cfg.kvcat_meta_bucket,
                    foreign
                );
                state
                    .metrics
                    .foreign_partitions_detected
                    .store(foreign.len() as u64, std::sync::atomic::Ordering::Relaxed);
            }
            Ok(_) => {}
            Err(e) => eprintln!("kvs3-kvcat warning: foreign partition scan failed: {e}"),
        }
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
            }
        });
    }

    let app = router(Arc::new(AppState {
        state: state.clone(),
    }));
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
