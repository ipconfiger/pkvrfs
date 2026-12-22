#![allow(dead_code)]

mod admin;
mod api;
mod config;
mod dwpd;
mod gc;
mod reconcile;
mod shares;
mod snapshot;
mod state;

use std::sync::Arc;
use std::time::Duration;

use kvs3_common::s3::http1::S3Store;
use kvs3_common::s3::sigv4::Credentials;
use kvs3_common::s3::ObjectStore;

use crate::api::{router, AppState};
use crate::config::Config;
use crate::state::{real_now_ms, KvcatState};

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
    let s3: Arc<dyn ObjectStore> = Arc::new(S3Store::new(
        vec![cfg.s3_endpoint.trim_end_matches('/').to_string()],
        &cfg.s3_bucket,
        &cfg.region,
        creds,
    ));
    let state = Arc::new(KvcatState::new(cfg.clone(), Some(s3)));
    let loaded = snapshot::load_all_persisted(&state).await;
    println!("kvcat loaded {loaded} persisted namespace(s)");
    match state.load_epoch().await {
        Ok(e) => println!("kvcat epoch {e}"),
        Err(e) => {
            eprintln!("epoch load failed: {e}");
            std::process::exit(2);
        }
    }

    // GC loop.
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                interval.tick().await;
                let _ = gc::gc_tick(&st, real_now_ms()).await;
            }
        });
    }
    // Persistence loop (5 min).
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(300));
            interval.tick().await;
            loop {
                interval.tick().await;
                let errs = snapshot::persist_all(&st, real_now_ms()).await;
                for e in errs {
                    eprintln!("persist error: {e}");
                }
            }
        });
    }
    // Write meter / DWPD calibration loop (60 s).
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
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
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(3600));
            interval.tick().await;
            loop {
                interval.tick().await;
                let _ = reconcile::reconcile_all(&st, real_now_ms()).await;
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
            let reconciled = reconcile::reconcile_all(&st, real_now_ms()).await;
            println!("kvcat startup reconcile: {} namespace(s)", reconciled.len());
        });
    }
    axum::serve(listener, app).await.expect("serve kvcat");
}
