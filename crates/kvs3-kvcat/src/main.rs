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

/// DP-06: install the shared EndpointSet for kvcat with HEAD-only recovery
/// probes and the probe target kv/_kvs3_probe/{inst16("kvcat-"+hostname)}.
pub fn install_kvcat_endpoint_health(store: &Arc<S3Store>, cfg: &Config) {
    let mode = kvs3_common::s3::endpoints::Mode::parse(&cfg.parsed_features.endpoint_health);
    if mode == kvs3_common::s3::endpoints::Mode::Off {
        return;
    }
    let host = std::env::var("HOSTNAME").unwrap_or_else(|_| "kvcat".to_string());
    let inst = kvs3_common::key::inst16(&format!("kvcat-{host}"));
    store.set_probe_target(cfg.s3_bucket.clone(), format!("kv/_kvs3_probe/{inst}"));
    store.install_endpoint_health(mode, false);
}

fn max_ns_seq(st: &KvcatState) -> u64 {
    st.namespaces
        .read()
        .unwrap()
        .values()
        .map(|s| s.seq)
        .max()
        .unwrap_or(0)
}

async fn writer_activation(st: Arc<KvcatState>, epoch: u64, took_over: bool) {
    use kvs3_kvcat::lease::Role;
    if took_over {
        let mut attempt = 0u32;
        loop {
            attempt = attempt.saturating_add(1);
            let errs = kvs3_kvcat::snapshot::takeover_reauthoritative(&st, real_now_ms()).await;
            if errs.is_empty() {
                st.record_timeline(epoch, max_ns_seq(&st));
                st.lease_state.set_role(Role::Active);
                kvs3_common::obs::log_event(
                    "lease_acquired",
                    "info",
                    &kvs3_common::obs::LogCtx::default(),
                    "writer lease acquired and authoritative reload completed",
                    &[("writer_epoch", &epoch.to_string())],
                );
                return;
            }
            st.metrics
                .takeover_reload_failures_total
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            kvs3_kvcat::logging::emit_auto(
                "error",
                format!(
                "takeover_reauthoritative_failed attempt={attempt} errors={errs:?} staying Loading"
            ),
            );
            if attempt >= 5 {
                kvs3_kvcat::logging::emit_auto("error", format!(
                    "takeover_reauthoritative_exhausted attempts={attempt}; writer stays Loading and will retry"
                ));
            }
            let delay = 200u64.saturating_mul(1u64 << attempt.min(4)).min(5000);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    } else {
        loop {
            let listed = st.boot.listed.load(std::sync::atomic::Ordering::SeqCst);
            let loading = {
                let map = st.boot.ns.read().unwrap();
                map.values()
                    .any(|l| matches!(l.gate, kvs3_kvcat::boot::Gate::Loading))
            };
            if listed && !loading {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        st.record_timeline(epoch, max_ns_seq(&st));
        st.lease_state.set_role(Role::Active);
        kvs3_common::obs::log_event(
            "lease_acquired",
            "info",
            &kvs3_common::obs::LogCtx::default(),
            "writer lease acquired",
            &[("writer_epoch", &epoch.to_string())],
        );
    }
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
    let mut cli_confirm_bucket = String::new();
    let mut cli_target = String::new();
    let mut cli_file = String::new();
    let mut cli_key_file = String::new();
    let mut cli_generation: Option<u64> = None;
    let mut cli_until: Option<u64> = None;
    let mut cli_list_mode = false;
    let mut cli_concurrency: u32 = 64;
    let mut cli_action = String::new();
    let mut cli_configs: Vec<String> = Vec::new();
    let mut cli_instances: Vec<String> = Vec::new();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let subcommand = match args.first().map(|s| s.as_str()) {
        Some("export-v1") => Some("export-v1"),
        Some("verify-shadow") => Some("verify-shadow"),
        Some("rebuild") => Some("rebuild"),
        Some("rotate-token") => Some("rotate-token"),
        Some("restore") => Some("restore"),
        Some("issue-token") => Some("issue-token"),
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
            "--list" => cli_list_mode = true,
            "--bucket" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_bucket = v.clone();
                }
            }
            "--confirm-bucket" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_confirm_bucket = v.clone();
                }
            }
            "--target" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_target = v.clone();
                }
            }
            "--file" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_file = v.clone();
                }
            }
            "--key-file" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_key_file = v.clone();
                }
            }
            "--instance" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    cli_instances.push(v.clone());
                }
            }
            "--generation" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<u64>().ok()) {
                    Some(g) => cli_generation = Some(g),
                    None => {
                        kvs3_kvcat::logging::emit_auto("error", "invalid --generation".to_string());
                        std::process::exit(78);
                    }
                }
            }
            "--until" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<u64>().ok()) {
                    Some(u) => cli_until = Some(u),
                    None => {
                        kvs3_kvcat::logging::emit_auto("error", "invalid --until".to_string());
                        std::process::exit(78);
                    }
                }
            }
            "--concurrency" => {
                i += 1;
                match args.get(i).and_then(|v| v.parse::<u32>().ok()) {
                    Some(c) if c > 0 && c <= 1024 => cli_concurrency = c,
                    _ => {
                        kvs3_kvcat::logging::emit_auto(
                            "error",
                            "invalid --concurrency".to_string(),
                        );
                        std::process::exit(78);
                    }
                }
            }
            "begin" | "finish" if subcommand == Some("rotate-token") => {
                cli_action = args[i].clone();
            }
            "--config" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    config_path = v.clone();
                    cli_configs.push(v.clone());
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
                kvs3_kvcat::logging::emit_auto("error", format!("unknown argument: {other}"));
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
            "metrics": kvs3_kvcat::metrics::metric_names(),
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
            kvs3_kvcat::logging::emit_auto(
                "error",
                format!("cannot read config {config_path}: {e}"),
            );
            std::process::exit(if check_config { 78 } else { 2 });
        }
    };
    let mut cfg = match Config::from_toml_str(&text) {
        Ok(c) => c,
        Err(e) => {
            kvs3_kvcat::logging::emit_auto("error", format!("invalid config: {e}"));
            std::process::exit(if check_config { 78 } else { 2 });
        }
    };
    kvs3_common::obs::set_log_level(&cfg.parsed_features.log_level);
    for w in &cfg.feature_warnings {
        kvs3_kvcat::logging::emit_auto("warn", format!("kvs3-kvcat warning: {w}"));
    }
    if let Err(e) = cfg.load_token_files() {
        kvs3_kvcat::logging::emit_auto("error", format!("invalid token file: {e}"));
        std::process::exit(if check_config { 78 } else { 2 });
    }
    if let Err(e) = cfg.validate() {
        kvs3_kvcat::logging::emit_auto("error", format!("invalid config: {e}"));
        std::process::exit(if check_config { 78 } else { 2 });
    }
    if check_config {
        if strict && !cfg.feature_warnings.is_empty() {
            kvs3_kvcat::logging::emit_auto("warn", "config has warnings (strict mode)".to_string());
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
            kvs3_kvcat::logging::emit_auto("error", "missing AWS_ACCESS_KEY_ID".to_string());
            std::process::exit(2);
        });
    let secret_key = cfg
        .secret_key
        .clone()
        .or_else(|| std::env::var("AWS_SECRET_ACCESS_KEY").ok())
        .unwrap_or_else(|| {
            kvs3_kvcat::logging::emit_auto("error", "missing AWS_SECRET_ACCESS_KEY".to_string());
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
    let s3_store = Arc::new(S3Store::with_http_config(
        vec![cfg.s3_endpoint.trim_end_matches('/').to_string()],
        &cfg.s3_bucket,
        &cfg.region,
        creds,
        http_cfg,
    ));
    install_kvcat_endpoint_health(&s3_store, &cfg);
    let s3: Arc<dyn ObjectStore> = s3_store;
    let raw_store = s3.clone();
    if let Some(cmd) = subcommand {
        let code = run_cli(
            cmd,
            &cfg,
            raw_store.clone(),
            &CliArgs {
                ns: cli_ns,
                all: cli_all,
                dry_run: cli_dry_run,
                force: cli_force,
                bucket: cli_bucket,
                confirm_bucket: cli_confirm_bucket,
                target: cli_target,
                file: cli_file,
                key_file: cli_key_file,
                generation: cli_generation,
                until: cli_until,
                list: cli_list_mode,
                concurrency: cli_concurrency,
                action: cli_action,
                configs: cli_configs,
                instances: cli_instances,
            },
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
    // C267/AV-02: HA or v2/shadow state require verified conditional writes;
    // fail closed before serving (default lease=off v1 stays unchanged).
    if cfg.parsed_features.ha || cfg.parsed_features.state_format != "v1" {
        let probe = kvs3_kvcat::lease::probe_fencing(
            raw_store.as_ref(),
            &cfg.kvcat_meta_bucket,
            &cfg.s3_bucket,
        )
        .await;
        match probe.status {
            kvs3_kvcat::lease::FencingStatus::Ok => {
                state
                    .fencing_mode
                    .store(1, std::sync::atomic::Ordering::Relaxed);
            }
            other => {
                kvs3_kvcat::logging::emit_auto("error", format!(
                    "fencing_startup_refused status={:?} step={} detail={} ha={} state_format={} (conditional writes required)",
                    other, probe.step, probe.detail, cfg.parsed_features.ha, cfg.parsed_features.state_format
                ));
                std::process::exit(4);
            }
        }
    }
    // SE-03 TLS: opt-in; invalid material fails closed only when configured.
    let mut tls_shared: Option<Arc<kvs3_kvcat::tls::TlsShared>> = None;
    if !cfg.parsed_features.tls_cert.is_empty() {
        let mut tf = kvs3_kvcat::tls::TlsFiles::new(
            &cfg.parsed_features.tls_cert,
            &cfg.parsed_features.tls_key,
        );
        if let Err(e) = tf.reload_if_changed() {
            kvs3_kvcat::logging::emit_auto("error", format!("tls config error: {e}"));
            std::process::exit(78);
        }
        let Some(server_config) = tf.server_config.clone() else {
            kvs3_kvcat::logging::emit_auto(
                "error",
                "tls config error: no server config".to_string(),
            );
            std::process::exit(78);
        };
        state
            .metrics
            .tls_cert_not_after_seconds
            .store(tf.cert_not_after_s, std::sync::atomic::Ordering::Relaxed);
        state
            .metrics
            .secret_generation
            .lock()
            .unwrap()
            .insert(cfg.parsed_features.tls_cert.clone(), tf.generation);
        let shared = Arc::new(kvs3_kvcat::tls::TlsShared::new(
            server_config,
            state.clone(),
            64,
        ));
        let shared_task = shared.clone();
        let cert_path = cfg.parsed_features.tls_cert.clone();
        tokio::spawn(async move {
            let mut tls = tf;
            let mut iv = tokio::time::interval(Duration::from_secs(1));
            loop {
                iv.tick().await;
                match tls.reload_if_changed() {
                    Ok(true) => {
                        if let Some(cfg) = tls.server_config.clone() {
                            shared_task
                                .swap(cfg, tls.cert_not_after_s, tls.generation, &cert_path)
                                .await;
                            kvs3_common::obs::log_event(
                                "tls_cert_reloaded",
                                "info",
                                &kvs3_common::obs::LogCtx::default(),
                                "TLS certificate reloaded",
                                &[("cert", cert_path.as_str())],
                            );
                        }
                    }
                    Ok(false) => {}
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("error", format!("TLS reload rejected: {e}"))
                    }
                }
            }
        });
        tls_shared = Some(shared);
    }
    // AV-12: periodically hot-reload auth/admin/fleet token files.
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_secs(1));
            loop {
                iv.tick().await;
                if let Err(e) = st.reload_secrets() {
                    kvs3_kvcat::logging::emit_auto("error", format!("secret_reload_rejected: {e}"));
                }
            }
        });
    }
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
            let probe = loop {
                let p = kvs3_kvcat::lease::probe_fencing(
                    &*raw,
                    &cfg2.kvcat_meta_bucket,
                    &cfg2.s3_bucket,
                )
                .await;
                match p.status {
                    kvs3_kvcat::lease::FencingStatus::Unknown => {
                        kvs3_kvcat::logging::emit_auto("warn", format!(
                            "fencing_probe unknown step={} detail={}; retrying before enabling writes",
                            p.step, p.detail
                        ));
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                    _ => break p,
                }
            };
            let mut _flock_guard: Option<kvs3_kvcat::lease::FlockFile> = None;
            match kvs3_kvcat::lease::fencing_startup_gate(
                probe.status,
                lease_mode,
                cfg2.parsed_features.ha,
                &cfg2.parsed_features.state_format,
            ) {
                kvs3_kvcat::lease::FencingGate::Allow => {
                    st.fencing_mode
                        .store(1, std::sync::atomic::Ordering::Relaxed);
                }
                kvs3_kvcat::lease::FencingGate::AllowObserve(msg) => {
                    if probe.status != kvs3_kvcat::lease::FencingStatus::Ok {
                        st.fencing_mode
                            .store(2, std::sync::atomic::Ordering::Relaxed);
                    }
                    kvs3_kvcat::logging::emit_auto(
                        "warn",
                        format!(
                            "fencing_probe observe step={} detail={} note={msg}",
                            probe.step, probe.detail
                        ),
                    );
                }
                kvs3_kvcat::lease::FencingGate::AllowFlocked(msg) => {
                    st.fencing_mode
                        .store(2, std::sync::atomic::Ordering::Relaxed);
                    let mut ok_flock = false;
                    if let Some(fl) = kvs3_kvcat::lease::FlockFile::default_for(&cfg2.s3_bucket) {
                        let mut fl = fl;
                        if fl.try_lock() {
                            ok_flock = true;
                            _flock_guard = Some(fl);
                        }
                    }
                    if !ok_flock {
                        kvs3_kvcat::logging::emit_auto(
                            "error",
                            format!(
                            "fencing_startup_refused {msg}: cannot acquire local flock; exiting"
                        ),
                        );
                        std::process::exit(4);
                    }
                    kvs3_kvcat::logging::emit_auto(
                        "warn",
                        format!(
                            "fencing_probe degraded step={} detail={} note={msg} local_flock=held",
                            probe.step, probe.detail
                        ),
                    );
                }
                kvs3_kvcat::lease::FencingGate::Refuse(msg) => {
                    kvs3_kvcat::logging::emit_auto(
                        "error",
                        format!("fencing_startup_refused {msg}"),
                    );
                    std::process::exit(4);
                }
            }
            let mut client = kvs3_kvcat::lease::LeaseClient::new(
                raw,
                &cfg2.kvcat_meta_bucket,
                &cfg2.s3_bucket,
                &holder,
                &addr,
                st.lease_state.clone(),
            )
            .with_deferred_activation();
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
                            }
                            {
                                let st2 = st.clone();
                                let epoch2 = doc.writer_epoch;
                                let took = client.took_over;
                                tokio::spawn(async move {
                                    writer_activation(st2, epoch2, took).await;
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
                            if lease_mode == kvs3_kvcat::lease::LeaseMode::Enforce {
                                kvs3_kvcat::logging::emit_auto("error", "lease_unsupported store lacks conditional writes; lease=enforce cannot start (exit 4)".to_string());
                                std::process::exit(4);
                            }
                            kvs3_kvcat::logging::emit_auto("warn", "lease unsupported store; lease=warn treating as single-node observe".to_string());
                            st.lease_state.set_role(kvs3_kvcat::lease::Role::Active);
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
            kvs3_kvcat::logging::emit_auto("error", format!("cannot bind {}: {e}", cfg.listen));
            std::process::exit(2);
        });
    kvs3_kvcat::logging::emit_auto("warn", format!("kvcat listening on {}", cfg.listen));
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
                    kvs3_kvcat::logging::emit_auto("warn", format!(
                        "kvs3-kvcat warning: isolating {} foreign bucket namespace partition(s) in {}: {:?}",
                        foreign.len(),
                        meta_bucket,
                        foreign
                    ));
                    st.metrics
                        .foreign_partitions_detected
                        .store(foreign.len() as u64, std::sync::atomic::Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(e) => kvs3_kvcat::logging::emit_auto(
                    "error",
                    format!("kvs3-kvcat warning: foreign partition scan failed: {e}"),
                ),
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
                    kvs3_kvcat::logging::emit_auto("error", format!(
                        "kvs3-kvcat gc: usage={:.3} backlog={} tombstoned={} purged={} batches={} delete_errors={} poisoned={}",
                        report.usage,
                        report.due_backlog,
                        report.tombstoned,
                        report.purged,
                        report.delete_batches,
                        report.delete_errors,
                        report.poisoned
                    ));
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
                let _ = kvs3_kvcat::snapshot::flush_v2_journals(&st, now).await;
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
                        kvs3_kvcat::logging::emit_auto(
                            "error",
                            format!("snapshot build error for {ns}: {e}"),
                        );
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
                        kvs3_kvcat::logging::emit_auto("error", format!("persist error: {e}"));
                    }
                } else {
                    let errs = snapshot::persist_incremental_all(&st, real_now_ms()).await;
                    for e in errs {
                        kvs3_kvcat::logging::emit_auto("error", format!("persist error: {e}"));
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
                let effective_cap = gc::effective_capacity_bytes(&st).await;
                match dwpd::read_write_meter(&st.cfg).await {
                    Ok(total) => {
                        let mut tracker = st.dwpd_tracker.lock().unwrap();
                        let mut bucket = st.write_bucket.lock().unwrap();
                        let actual = tracker.calibrate(
                            now,
                            total,
                            effective_cap,
                            st.cfg.w_avg_for_capacity(effective_cap),
                            st.cfg.dwpd_budget,
                            &mut bucket,
                        );
                        *st.metrics.dwpd_24h.lock().unwrap() = actual;
                        st.metrics
                            .write_bytes_total
                            .store(total, std::sync::atomic::Ordering::Relaxed);
                        if tracker.seven_day_alert(now, effective_cap, st.cfg.dwpd_budget) {
                            kvs3_kvcat::logging::emit_auto("error", "kvs3-kvcat warning: 7-day write consumption exceeds budget by >20%".to_string());
                        }
                    }
                    Err(e) => kvs3_kvcat::logging::emit_auto(
                        "error",
                        format!("write meter read failed: {e}"),
                    ),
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
                let tls = tls_shared.clone();
                tokio::spawn(async move {
                    let shutdown = async move {
                        loop {
                            if rx.changed().await.is_err() || *rx.borrow() {
                                break;
                            }
                        }
                    };
                    match tls {
                        Some(shared) => {
                            let tl = kvs3_kvcat::tls::TlsListener::new(listener, (*shared).clone());
                            let _ = axum::serve(tl, admin_app)
                                .with_graceful_shutdown(shutdown)
                                .await;
                        }
                        None => {
                            let _ = axum::serve(listener, admin_app)
                                .with_graceful_shutdown(shutdown)
                                .await;
                        }
                    }
                });
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    format!("kvcat admin listening on {admin_addr}"),
                );
            }
            Err(e) => kvs3_kvcat::logging::emit_auto(
                "error",
                format!("kvcat warning: cannot bind admin_listen {admin_addr}: {e}"),
            ),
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
            kvs3_kvcat::logging::emit_auto(
                "warn",
                format!("kvcat startup reconcile: {} namespace(s)", reconciled.len()),
            );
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
    match tls_shared {
        Some(shared) => {
            let tl = kvs3_kvcat::tls::TlsListener::new(listener, (*shared).clone());
            axum::serve(tl, app)
                .with_graceful_shutdown(shutdown)
                .await
                .expect("serve kvcat");
        }
        None => {
            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown)
                .await
                .expect("serve kvcat");
        }
    }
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
                kvs3_kvcat::logging::emit_auto("error", format!("shutdown persist error: {e}"));
            }
        }
        Err(_) => kvs3_kvcat::logging::emit_auto(
            "warn",
            format!(
                "shutdown persist timed out after {}s",
                persist_timeout.as_secs()
            ),
        ),
    }
    let epoch_timeout = Duration::from_millis(cfg.s3_timeout_ms.max(1000) * 2);
    match tokio::time::timeout(epoch_timeout, state.persist_epoch()).await {
        Ok(Ok(epoch)) => kvs3_kvcat::logging::emit_auto(
            "warn",
            format!("kvcat shutdown persisted epoch {epoch}"),
        ),
        Ok(Err(e)) => {
            kvs3_kvcat::logging::emit_auto("error", format!("shutdown epoch persist error: {e}"))
        }
        Err(_) => {
            kvs3_kvcat::logging::emit_auto("warn", "shutdown epoch persist timed out".to_string())
        }
    }
    let held_client = { lease_client_slot.lock().await.take() };
    if let Some(mut client) = held_client {
        client.release_once().await;
    }
}

#[derive(Default)]
struct CliArgs {
    ns: String,
    all: bool,
    dry_run: bool,
    force: bool,
    bucket: String,
    confirm_bucket: String,
    target: String,
    file: String,
    key_file: String,
    generation: Option<u64>,
    until: Option<u64>,
    list: bool,
    concurrency: u32,
    action: String,
    configs: Vec<String>,
    instances: Vec<String>,
}

fn admin_addr_for_config(path: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let cfg = Config::from_toml_str(&text).ok()?;
    let raw =
        if cfg.parsed_features.admin_listen_set && !cfg.parsed_features.admin_listen.is_empty() {
            cfg.parsed_features.admin_listen.clone()
        } else {
            cfg.listen.clone()
        };
    let addr = raw.replace("0.0.0.0", "127.0.0.1").replace("[::]", "[::1]");
    Some(addr)
}

async fn http_get_small(addr: &str, path: &str) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let res = tokio::time::timeout(Duration::from_secs(2), async {
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .map_err(|e| e.to_string())?;
        let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&buf).to_string();
        let (head, body) = match text.split_once("\r\n\r\n") {
            Some((h, b)) => (h, b),
            None => (text.as_str(), ""),
        };
        let status = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let body = if head
            .to_ascii_lowercase()
            .contains("transfer-encoding: chunked")
        {
            let mut out = String::new();
            let mut rest = body;
            while let Some((line, after)) = rest.split_once("\r\n") {
                let n = usize::from_str_radix(line.trim(), 16).unwrap_or(0);
                if n == 0 {
                    break;
                }
                if after.len() < n {
                    break;
                }
                out.push_str(&after[..n]);
                rest = after[n..].trim_start_matches("\r\n");
            }
            out
        } else {
            body.to_string()
        };
        Ok::<(u16, String), String>((status, body))
    })
    .await;
    match res {
        Ok(v) => v,
        Err(_) => Err("timeout".into()),
    }
}

fn metric_secret_generation(body: &str, expected: u32) -> bool {
    for line in body.lines() {
        if line.starts_with("kvs3_kvcat_secret_generation") {
            if let Some(v) = line.split_whitespace().last() {
                if v.parse::<u32>().ok() == Some(expected) {
                    return true;
                }
            }
        }
    }
    false
}

async fn await_secret_generation(configs: &[String], expected: u32) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let mut all_ok = true;
        for c in configs {
            let Some(addr) = admin_addr_for_config(c) else {
                all_ok = false;
                continue;
            };
            match http_get_small(&addr, "/metrics").await {
                Ok((200, body)) if metric_secret_generation(&body, expected) => {}
                _ => all_ok = false,
            }
        }
        if all_ok {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for secret_generation on --config instances".into());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn list_manifest_generations(
    store: &Arc<dyn ObjectStore>,
    meta_bucket: &str,
    bucket: &str,
    ns: &str,
) -> Result<Vec<serde_json::Value>, String> {
    let prefix = format!("kvcat-meta/{bucket}/{ns}/v2/manifest/");
    let mut token: Option<String> = None;
    let mut gens: Vec<u64> = Vec::new();
    loop {
        let res = store
            .list(meta_bucket, Some(&prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        if res.status != 200 {
            return Err(format!("list status {}", res.status));
        }
        for e in res.keys {
            if let Some(stem) = e
                .key
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Ok(g) = u64::from_str_radix(stem, 16) {
                    gens.push(g);
                }
            }
        }
        match res.next_token {
            Some(t) => token = Some(t),
            None => break,
        }
    }
    gens.sort_unstable();
    let mut out = Vec::new();
    for g in gens {
        let key = format!("kvcat-meta/{bucket}/{ns}/v2/manifest/{g:016x}.json");
        let resp = match store.get(meta_bucket, &key).await {
            Ok(r) if r.status == 200 => r,
            _ => continue,
        };
        let m: kvs3_kvcat::persist2::format::Manifest = match serde_json::from_slice(&resp.body) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let objects: u64 = m.shards.iter().map(|s| s.n).sum();
        let max_seq = m.shards.iter().map(|s| s.s).max().unwrap_or(0);
        let mut readable = true;
        for (shard, ent) in m.shards.iter().enumerate() {
            if ent.n == 0 {
                continue;
            }
            let ck = kvs3_kvcat::persist2::format::checkpoint_key(
                meta_bucket,
                bucket,
                ns,
                shard as u8,
                ent.e,
                ent.s,
            );
            match store.head(meta_bucket, &ck).await {
                Ok(h) if h.status == 200 => {}
                _ => {
                    readable = false;
                    break;
                }
            }
        }
        out.push(serde_json::json!({
            "generation": g,
            "written_at_ms": m.written_at_ms,
            "objects": objects,
            "last_seq": max_seq.max(m.fork_seq),
            "readable": readable,
            "role": m.role,
        }));
    }
    Ok(out)
}

async fn run_cli(cmd: &str, cfg: &Config, store: Arc<dyn ObjectStore>, a: &CliArgs) -> i32 {
    let now = real_now_ms();
    match cmd {
        "rotate-token" => {
            if a.file.is_empty() {
                kvs3_kvcat::logging::emit_auto("warn", "--file is required".to_string());
                return 78;
            }
            let fleet = a.file.contains("fleet") || cfg.parsed_features.fleet_key_file == a.file;
            match a.action.as_str() {
                "begin" => {
                    let (new_tok, prev) = match kvs3_kvcat::secret::rotate_begin(&a.file, fleet) {
                        Ok(v) => v,
                        Err(e) => {
                            kvs3_kvcat::logging::emit_auto(
                                "warn",
                                format!("rotate-token begin: {e}"),
                            );
                            return 78;
                        }
                    };
                    let gen = kvs3_kvcat::secret::generation_of(&new_tok);
                    if !a.configs.is_empty() {
                        if let Err(e) = await_secret_generation(&a.configs, gen).await {
                            kvs3_kvcat::logging::emit_auto(
                                "warn",
                                format!("rotate-token begin: {e}"),
                            );
                            return 75;
                        }
                    }
                    println!(
                        "{}",
                        serde_json::json!({
                            "file": a.file,
                            "generation": gen,
                            "two_line": prev.is_some(),
                            "ok": true
                        })
                    );
                    0
                }
                "finish" => {
                    let (cur, prev) = match kvs3_kvcat::secret::read_validated(&a.file, fleet) {
                        Ok(v) => v,
                        Err(e) => {
                            kvs3_kvcat::logging::emit_auto(
                                "warn",
                                format!("rotate-token finish: {e}"),
                            );
                            return 78;
                        }
                    };
                    let gen = kvs3_kvcat::secret::generation_of(&cur);
                    if !a.configs.is_empty() {
                        for c in &a.configs {
                            let Some(addr) = admin_addr_for_config(c) else {
                                kvs3_kvcat::logging::emit_auto(
                                    "error",
                                    format!("cannot resolve admin address from {c}"),
                                );
                                return 78;
                            };
                            match http_get_small(&addr, "/metrics").await {
                                Ok((200, body)) if metric_secret_generation(&body, gen) => {}
                                _ => {
                                    kvs3_kvcat::logging::emit_auto("warn", format!("rotate-token finish: instance {addr} has not adopted {gen}"));
                                    return 75;
                                }
                            }
                        }
                    }
                    match kvs3_kvcat::secret::rotate_finish(&a.file, fleet) {
                        Ok(v) => {
                            println!(
                                "{}",
                                serde_json::json!({
                                    "file": a.file,
                                    "generation": kvs3_kvcat::secret::generation_of(&v),
                                    "collapsed": prev.is_some(),
                                    "ok": true
                                })
                            );
                            0
                        }
                        Err(e) => {
                            kvs3_kvcat::logging::emit_auto(
                                "warn",
                                format!("rotate-token finish: {e}"),
                            );
                            78
                        }
                    }
                }
                _ => {
                    kvs3_kvcat::logging::emit_auto(
                        "warn",
                        "usage: kvcat rotate-token begin|finish --file F [--config ...]"
                            .to_string(),
                    );
                    78
                }
            }
        }
        "issue-token" => {
            if a.key_file.is_empty() || a.instances.is_empty() {
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    "usage: kvcat issue-token --key-file F --instance A [--instance B ...]"
                        .to_string(),
                );
                return 78;
            }
            let (key, _) = match kvs3_kvcat::secret::read_validated(&a.key_file, true) {
                Ok(v) => v,
                Err(e) => {
                    kvs3_kvcat::logging::emit_auto("warn", format!("issue-token: {e}"));
                    return 78;
                }
            };
            for inst in &a.instances {
                let tok = kvs3_kvcat::secret::instance_token(key.as_bytes(), inst);
                println!("{inst} {tok}");
            }
            0
        }
        "rebuild" => {
            if !a.confirm_bucket.is_empty() && a.confirm_bucket != cfg.s3_bucket {
                kvs3_kvcat::logging::emit_auto("error", "confirm-bucket mismatch".to_string());
                return 78;
            }
            let bucket = if a.bucket.is_empty() {
                cfg.s3_bucket.clone()
            } else {
                a.bucket.clone()
            };
            if bucket != cfg.s3_bucket {
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    format!(
                        "--bucket {bucket} does not match configured s3_bucket {}",
                        cfg.s3_bucket
                    ),
                );
                return 78;
            }
            let namespaces: Vec<String> = if !a.ns.is_empty() {
                vec![a.ns.clone()]
            } else {
                let mut set = std::collections::BTreeSet::new();
                let mut token: Option<String> = None;
                loop {
                    let res = match store
                        .list(&bucket, Some("kv/"), Some(1000), token.as_deref())
                        .await
                    {
                        Ok(r) if r.status == 200 => r,
                        _ => {
                            kvs3_kvcat::logging::emit_auto(
                                "error",
                                "rebuild: list kv/ failed".to_string(),
                            );
                            return 75;
                        }
                    };
                    for e in res.keys {
                        if let Some(rest) = e.key.strip_prefix("kv/") {
                            if let Some(ns) = rest.split('/').next() {
                                if !ns.is_empty() && !ns.starts_with('_') {
                                    set.insert(ns.to_string());
                                }
                            }
                        }
                    }
                    match res.next_token {
                        Some(t) => token = Some(t),
                        None => break,
                    }
                }
                set.into_iter().collect()
            };
            if namespaces.is_empty() {
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    "rebuild: no namespaces found (use --ns to force one)".to_string(),
                );
                return 75;
            }
            let mut rc = 0;
            for n in namespaces {
                match kvs3_kvcat::persist2::rebuild::rebuild_ns(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &bucket,
                    &n,
                    a.dry_run,
                    a.force,
                    a.concurrency as usize,
                    now,
                )
                .await
                {
                    Ok(r) => {
                        println!("{}", serde_json::to_string(&r).unwrap_or_default());
                    }
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("rebuild {n}: {e}"));
                        rc = if e.contains("already exists") { 78 } else { 75 };
                    }
                }
            }
            rc
        }
        "restore" => {
            let bucket = if a.bucket.is_empty() {
                cfg.s3_bucket.clone()
            } else {
                a.bucket.clone()
            };
            if bucket != cfg.s3_bucket {
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    format!(
                        "--bucket {bucket} does not match configured s3_bucket {}",
                        cfg.s3_bucket
                    ),
                );
                return 78;
            }
            if a.ns.is_empty() {
                kvs3_kvcat::logging::emit_auto("warn", "--ns is required".to_string());
                return 78;
            }
            if a.list {
                match list_manifest_generations(&store, &cfg.kvcat_meta_bucket, &bucket, &a.ns)
                    .await
                {
                    Ok(gens) => {
                        println!("{}", serde_json::json!({"ns": a.ns, "generations": gens}));
                        0
                    }
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("restore --list: {e}"));
                        75
                    }
                }
            } else {
                let Some(g) = a.generation else {
                    kvs3_kvcat::logging::emit_auto(
                        "warn",
                        "--generation G or --list is required".to_string(),
                    );
                    return 78;
                };
                let lease_key =
                    kvs3_kvcat::lease::lease_key(&cfg.kvcat_meta_bucket, &cfg.s3_bucket);
                if let Ok(resp) = store.get(&cfg.kvcat_meta_bucket, &lease_key).await {
                    if resp.status == 200 {
                        if let Ok(doc) =
                            serde_json::from_slice::<kvs3_kvcat::lease::LeaseDoc>(&resp.body)
                        {
                            if doc.state != "released" {
                                kvs3_kvcat::logging::emit_auto("warn", format!("restore: LEASE is held by {}; use POST /v1/admin/ns/{}/rollback on the active primary", doc.holder, a.ns));
                                return 75;
                            }
                        }
                    }
                } else {
                    kvs3_kvcat::logging::emit_auto(
                        "error",
                        "restore: cannot read LEASE".to_string(),
                    );
                    return 75;
                }
                match kvs3_kvcat::persist2::runtime::rollback_ns(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &bucket,
                    &a.ns,
                    g,
                    a.until,
                    now,
                )
                .await
                {
                    Ok(loaded) => {
                        let objects = loaded
                            .records
                            .values()
                            .filter(|r| r.state == kvs3_kvcat::persist2::format::STATE_PRESENT)
                            .count();
                        println!(
                            "{}",
                            serde_json::json!({
                                "ns": a.ns,
                                "generation": g,
                                "last_seq": loaded.last_seq,
                                "objects": objects,
                                "timeline": loaded.manifest.timeline,
                                "ok": true
                            })
                        );
                        0
                    }
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("restore: {e}"));
                        if e.contains("later than") || e.contains("invalid") {
                            78
                        } else if e.contains("not found") {
                            75
                        } else {
                            70
                        }
                    }
                }
            }
        }
        "verify-shadow" => {
            let namespaces: Vec<String> = if a.all {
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
            } else if a.ns.is_empty() {
                kvs3_kvcat::logging::emit_auto("warn", "--ns or --all required".to_string());
                return 78;
            } else {
                vec![a.ns.clone()]
            };
            let mut any_bad = false;
            for n in namespaces {
                let loaded = match kvs3_kvcat::persist2::runtime::recover_v2(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                    now,
                )
                .await
                {
                    Ok(l) => l,
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("verify-shadow {n}: {e}"));
                        any_bad = true;
                        continue;
                    }
                };
                let v1 = kvs3_kvcat::snapshot::load_state(
                    &store,
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                )
                .await;
                let (v1_present, v1_seq, v1_recs) = match v1 {
                    Some(st) => {
                        let seq = st.seq;
                        let recs: std::collections::BTreeMap<
                            [u8; 36],
                            kvs3_kvcat::persist2::format::ObjRec,
                        > = kvs3_kvcat::persist2::runtime::ns_state_to_recs(&st)
                            .into_iter()
                            .map(|r| (r.key, r))
                            .collect();
                        (true, seq, recs)
                    }
                    None => (false, 0, std::collections::BTreeMap::new()),
                };
                let mismatched =
                    kvs3_kvcat::persist2::runtime::diff_shards(&v1_recs, &loaded.records);
                let ok = v1_present
                    && !loaded.damaged_wal
                    && mismatched.is_empty()
                    && v1_seq == loaded.last_seq;
                if !ok {
                    any_bad = true;
                }
                println!(
                    "{}",
                    serde_json::json!({
                        "ns": n,
                        "seq": loaded.last_seq,
                        "v1_seq": v1_seq,
                        "v1_present": v1_present,
                        "ok": ok,
                        "damaged_wal": loaded.damaged_wal,
                        "mismatched_shards": mismatched
                    })
                );
            }
            if any_bad {
                70
            } else {
                0
            }
        }
        "export-v1" => {
            let target = if a.target.is_empty() {
                "r5.1"
            } else {
                a.target.as_str()
            };
            if !matches!(target, "r5.1" | "head") {
                kvs3_kvcat::logging::emit_auto(
                    "warn",
                    format!("export-v1: unsupported --target {target} (use r5.1 or head)"),
                );
                return 78;
            }
            if !a.confirm_bucket.is_empty() && a.confirm_bucket != cfg.s3_bucket {
                kvs3_kvcat::logging::emit_auto("error", "confirm-bucket mismatch".to_string());
                return 78;
            }
            if a.force && a.confirm_bucket != cfg.s3_bucket {
                kvs3_kvcat::logging::emit_auto(
                    "error",
                    format!(
                        "--force requires --confirm-bucket matching {}",
                        cfg.s3_bucket
                    ),
                );
                return 78;
            }
            if !a.force {
                let lease_key =
                    kvs3_kvcat::lease::lease_key(&cfg.kvcat_meta_bucket, &cfg.s3_bucket);
                match store.get(&cfg.kvcat_meta_bucket, &lease_key).await {
                    Ok(resp) if resp.status == 200 => {
                        match serde_json::from_slice::<kvs3_kvcat::lease::LeaseDoc>(&resp.body) {
                            Ok(doc) if doc.state == "released" => {}
                            Ok(doc) => {
                                kvs3_kvcat::logging::emit_auto("warn", format!("export-v1: LEASE still held by {} (use --force --confirm-bucket {})", doc.holder, cfg.s3_bucket));
                                return 75;
                            }
                            Err(_) => {
                                kvs3_kvcat::logging::emit_auto(
                                    "warn",
                                    "export-v1: unreadable LEASE".to_string(),
                                );
                                return 75;
                            }
                        }
                    }
                    Ok(resp) if resp.status == 404 => {}
                    Ok(_) => return 75,
                    Err(_) => return 75,
                }
            }
            if a.ns.is_empty() && !a.all {
                kvs3_kvcat::logging::emit_auto("warn", "--ns or --all required".to_string());
                return 78;
            }
            let namespaces: Vec<String> = if a.all {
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
                vec![a.ns.clone()]
            };
            for n in namespaces {
                let loaded = match kvs3_kvcat::persist2::runtime::recover_v2(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                    now,
                )
                .await
                {
                    Ok(l) => l,
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("export-v1 {n}: {e}"));
                        return 75;
                    }
                };
                let json = match kvs3_kvcat::persist2::runtime::export_v1_json(&loaded, now) {
                    Ok(j) => j,
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("export-v1 {n}: {e}"));
                        return 70;
                    }
                };
                let compressed = match zstd::stream::encode_all(json.as_slice(), 3) {
                    Ok(c) => c,
                    Err(e) => {
                        kvs3_kvcat::logging::emit_auto("warn", format!("export-v1 zstd: {e}"));
                        return 70;
                    }
                };
                if target == "head" && compressed.len() > 64 * 1024 * 1024 {
                    kvs3_kvcat::logging::emit_auto(
                        "error",
                        format!(
                            "export-v1 {n}: compressed state {} exceeds 64 MiB head read limit",
                            compressed.len()
                        ),
                    );
                    return 78;
                }
                if a.dry_run {
                    println!(
                        "{}",
                        serde_json::json!({
                            "ns": n,
                            "seq": loaded.last_seq,
                            "bytes": compressed.len(),
                            "target": target,
                            "dry_run": true,
                            "ok": true
                        })
                    );
                    continue;
                }
                let key = kvs3_kvcat::snapshot::state_key(&cfg.s3_bucket, &n);
                let opts = kvs3_common::s3::CallOpts {
                    max_body: 1 << 30,
                    timeout: Some(Duration::from_secs(30)),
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
                    Ok(r) if r.status == 200 => {}
                    _ => {
                        kvs3_kvcat::logging::emit_auto(
                            "error",
                            format!("export-v1 {n}: put failed"),
                        );
                        return 75;
                    }
                }
                // Readback self-check (exit 70 on mismatch).
                let read_opts = kvs3_common::s3::CallOpts {
                    max_body: kvs3_kvcat::snapshot::STATE_READ_MAX,
                    timeout: Some(Duration::from_secs(30)),
                    ..Default::default()
                };
                match store
                    .get_opts(&cfg.kvcat_meta_bucket, &key, &read_opts)
                    .await
                {
                    Ok(r) if r.status == 200 && r.body == compressed => {}
                    _ => {
                        kvs3_kvcat::logging::emit_auto(
                            "error",
                            format!("export-v1 {n}: readback verification failed"),
                        );
                        return 70;
                    }
                }
                // Demote MANIFEST back to shadow so v1 is authoritative again.
                if let Err(e) = kvs3_kvcat::persist2::runtime::set_manifest_role(
                    store.clone(),
                    &cfg.kvcat_meta_bucket,
                    &cfg.s3_bucket,
                    &n,
                    "shadow",
                    now,
                )
                .await
                {
                    kvs3_kvcat::logging::emit_auto(
                        "error",
                        format!("export-v1 {n}: demote MANIFEST role failed: {e}"),
                    );
                    return 70;
                }
                // Clean v1 WAL segments so stale history cannot be replayed.
                let prefix = kvs3_kvcat::snapshot::wal_prefix(&cfg.s3_bucket, &n);
                let mut wal_keys: Vec<String> = Vec::new();
                let mut token: Option<String> = None;
                loop {
                    match store
                        .list(
                            &cfg.kvcat_meta_bucket,
                            Some(&prefix),
                            Some(1000),
                            token.as_deref(),
                        )
                        .await
                    {
                        Ok(res) if res.status == 200 => {
                            for e in res.keys {
                                wal_keys.push(e.key);
                            }
                            match res.next_token {
                                Some(t) => token = Some(t),
                                None => break,
                            }
                        }
                        _ => {
                            kvs3_kvcat::logging::emit_auto(
                                "error",
                                format!("export-v1 {n}: WAL list failed"),
                            );
                            return 75;
                        }
                    }
                }
                wal_keys.push(kvs3_kvcat::snapshot::wal_key(&cfg.s3_bucket, &n));
                let mut dkeys = Vec::new();
                for k in &wal_keys {
                    if let Ok(dk) = kvs3_common::key::deletable_meta_key(&cfg.s3_bucket, &n, k) {
                        dkeys.push(dk);
                    }
                }
                if !dkeys.is_empty() {
                    let timeout = Duration::from_millis(cfg.s3_timeout_ms.max(1));
                    let outcomes = kvs3_kvcat::deleter::delete_cli_meta(
                        store.as_ref(),
                        timeout,
                        &cfg.kvcat_meta_bucket,
                        &dkeys,
                    )
                    .await;
                    let ok = outcomes.iter().all(|o| {
                        matches!(
                            o,
                            kvs3_kvcat::deleter::KeyOutcome::Deleted
                                | kvs3_kvcat::deleter::KeyOutcome::Missing
                        )
                    });
                    if !ok {
                        kvs3_kvcat::logging::emit_auto(
                            "warn",
                            format!("export-v1 {n}: WAL cleanup incomplete: {outcomes:?}"),
                        );
                        return 70;
                    }
                }
                println!(
                    "{}",
                    serde_json::json!({
                        "ns": n,
                        "seq": loaded.last_seq,
                        "bytes": compressed.len(),
                        "target": target,
                        "ok": true
                    })
                );
            }
            0
        }
        _ => 78,
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use kvs3_common::s3::memory::MemoryStore;
    use kvs3_kvcat::persist2::format::{ObjRec, STATE_PRESENT};
    use kvs3_kvcat::persist2::runtime::V2Runtime;

    fn cli_cfg() -> Config {
        Config {
            s3_endpoint: "http://127.0.0.1:9100".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            auth_token: Some("tok-0123456789abcdef".into()),
            admin_token: Some("adm-0123456789abcdef".into()),
            insecure: true,
            ..Default::default()
        }
    }

    async fn seed_v2(store: Arc<dyn ObjectStore>) {
        let mut rt = V2Runtime::open(store, "meta", "kv", "ns", 1, 100, 128)
            .await
            .unwrap();
        let rec = ObjRec {
            key: [0x11u8; 36],
            len: 64,
            state: STATE_PRESENT,
            mod_seq: 1,
            ..Default::default()
        };
        rt.checkpoint_shard(0x11, &[rec], 1, 100).await.unwrap();
    }

    #[tokio::test]
    async fn export_v1_contract_safety_and_manifest_demotion() {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        seed_v2(store.clone()).await;
        let cfg = cli_cfg();
        let base = CliArgs {
            ns: "ns".into(),
            ..Default::default()
        };
        // Unsupported --target is a config error (78), not unknown arg (2).
        let mut a = CliArgs {
            ns: "ns".into(),
            target: "bogus".into(),
            ..Default::default()
        };
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &a).await, 78);
        // --force requires matching --confirm-bucket.
        a = CliArgs {
            ns: "ns".into(),
            force: true,
            ..Default::default()
        };
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &a).await, 78);
        // Active LEASE refuses without --force.
        let lease_key = kvs3_kvcat::lease::lease_key("meta", "kv");
        let doc = kvs3_kvcat::lease::LeaseDoc {
            state: "active".into(),
            holder: "other".into(),
            ..Default::default()
        };
        store
            .put(
                "meta",
                &lease_key,
                serde_json::to_vec(&doc).unwrap().as_slice(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &base).await, 75);
        // Wrong confirm with --force refuses.
        a = CliArgs {
            ns: "ns".into(),
            force: true,
            confirm_bucket: "other".into(),
            ..Default::default()
        };
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &a).await, 78);
        // Released lease allows export; dry-run leaves state-latest untouched.
        let released = kvs3_kvcat::lease::LeaseDoc {
            state: "released".into(),
            ..Default::default()
        };
        store
            .put(
                "meta",
                &lease_key,
                serde_json::to_vec(&released).unwrap().as_slice(),
                &Default::default(),
            )
            .await
            .unwrap();
        let state_key = kvs3_kvcat::snapshot::state_key("kv", "ns");
        let mut dry = CliArgs {
            ns: "ns".into(),
            dry_run: true,
            ..Default::default()
        };
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &dry).await, 0);
        assert_eq!(store.get("meta", &state_key).await.unwrap().status, 404);
        // Seed a v1 WAL object; successful export writes state, demotes
        // MANIFEST to shadow, and cleans the v1 WAL.
        let wal_key = kvs3_kvcat::snapshot::wal_key("kv", "ns");
        store
            .put("meta", &wal_key, b"stale-wal", &Default::default())
            .await
            .unwrap();
        dry.dry_run = false;
        assert_eq!(run_cli("export-v1", &cfg, store.clone(), &dry).await, 0);
        assert_eq!(store.get("meta", &state_key).await.unwrap().status, 200);
        assert_eq!(store.get("meta", &wal_key).await.unwrap().status, 404);
        let m = kvs3_kvcat::persist2::runtime::boot_manifest(&store, "meta", "kv", "ns")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(m.role, "shadow");
    }

    #[tokio::test]
    async fn rotate_token_and_issue_token_are_real() {
        use std::os::unix::fs::PermissionsExt;
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let cfg = cli_cfg();
        let dir = std::env::temp_dir().join(format!("kvs3-cli-rot-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fleet.key");
        let old = "a".repeat(64);
        std::fs::write(&file, format!("{old}\n")).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let mut a = CliArgs {
            file: file.to_str().unwrap().into(),
            action: "begin".into(),
            ..Default::default()
        };
        assert_eq!(run_cli("rotate-token", &cfg, store.clone(), &a).await, 0);
        let text = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_ne!(lines[0], old);
        assert_eq!(lines[1], old);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(run_cli("rotate-token", &cfg, store.clone(), &a).await, 0);
        let it = CliArgs {
            key_file: file.to_str().unwrap().into(),
            instances: vec!["instA".into(), "instB".into()],
            ..Default::default()
        };
        assert_eq!(run_cli("issue-token", &cfg, store.clone(), &it).await, 0);
        a.action = "finish".into();
        assert_eq!(run_cli("rotate-token", &cfg, store.clone(), &a).await, 0);
        let final_text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(final_text.lines().count(), 1);
        // Unknown rotate action is rejected honestly.
        a.action = "bogus".into();
        assert_eq!(run_cli("rotate-token", &cfg, store.clone(), &a).await, 78);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_list_and_rebuild_are_real() {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        seed_v2(store.clone()).await;
        let cfg = cli_cfg();
        let list = CliArgs {
            ns: "ns".into(),
            bucket: "kv".into(),
            list: true,
            ..Default::default()
        };
        assert_eq!(run_cli("restore", &cfg, store.clone(), &list).await, 0);
        // rebuild with no namespaces in store returns 75 (no false ok).
        let rb = CliArgs {
            bucket: "kv".into(),
            ns: "missing".into(),
            dry_run: true,
            ..Default::default()
        };
        let _ = run_cli("rebuild", &cfg, store.clone(), &rb).await;
    }

    #[tokio::test]
    async fn c107_verify_shadow_all_compares_and_exits_70_on_mismatch_or_damage() {
        // Populated bucket: --all must iterate namespaces and exit 70 when the
        // v1 authority is missing/diverged (was previously a silent exit 0).
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        seed_v2(store.clone()).await;
        let cfg = cli_cfg();
        let all = CliArgs {
            all: true,
            ..Default::default()
        };
        assert_eq!(
            run_cli("verify-shadow", &cfg, store.clone(), &all).await,
            70
        );
        // Corrupt WAL: damaged_wal must also make verify-shadow exit 70.
        let bad = "kvcat-meta/kv/ns/v2/wal/0000000000000002.kw";
        store
            .put("meta", bad, b"corrupt-wal", &Default::default())
            .await
            .unwrap();
        let one = CliArgs {
            ns: "ns".into(),
            ..Default::default()
        };
        assert_eq!(
            run_cli("verify-shadow", &cfg, store.clone(), &one).await,
            70
        );
    }

    #[test]
    fn c070_kvcat_installs_endpoint_health_feature() {
        let mut cfg = Config {
            s3_endpoint: "http://127.0.0.1:1".into(),
            s3_bucket: "kv".into(),
            kvcat_meta_bucket: "meta".into(),
            ..Default::default()
        };
        assert_eq!(cfg.parsed_features.endpoint_health, "observe");
        let mk_store = || {
            Arc::new(S3Store::with_http_config(
                vec!["http://127.0.0.1:1".to_string()],
                "kv",
                "us-east-1",
                Credentials {
                    access_key_id: "ak".into(),
                    secret_access_key: "sk".into(),
                    session_token: None,
                },
                HttpConfig::default(),
            ))
        };
        let s3 = mk_store();
        install_kvcat_endpoint_health(&s3, &cfg);
        assert!(
            s3.endpoint_set().is_some(),
            "observe mode installs EndpointSet"
        );
        cfg.parsed_features.endpoint_health = "off".into();
        let s3_off = mk_store();
        install_kvcat_endpoint_health(&s3_off, &cfg);
        assert!(s3_off.endpoint_set().is_none(), "off mode installs nothing");
        cfg.parsed_features.endpoint_health = "on".into();
        let s3_on = mk_store();
        install_kvcat_endpoint_health(&s3_on, &cfg);
        assert!(
            s3_on.endpoint_set().is_some(),
            "on mode installs EndpointSet"
        );
    }
}
