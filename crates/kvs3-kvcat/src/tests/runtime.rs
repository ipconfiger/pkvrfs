use super::*;
use crate::config::Config;

#[tokio::test]
async fn simulation_runtime_runs_ticks_deterministically() {
    let env = Env::deterministic(7);
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    let state = Arc::new(KvcatState::new(cfg, None));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let st2 = state.clone();
    let env2 = env.clone();
    let h = tokio::spawn(async move { run(st2, env2, rx).await });
    env.advance_ms(100);
    let _ = tx.send(true);
    tokio::time::timeout(std::time::Duration::from_secs(2), h)
        .await
        .unwrap()
        .unwrap();
    let d = jitter_interval(&env, 1000);
    assert!(d.as_millis() >= 800 && d.as_millis() <= 1200);
}

#[tokio::test]
async fn production_env_runtime_run_defers_to_main_loops() {
    let cfg = Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        ..Default::default()
    };
    let state = Arc::new(KvcatState::new(cfg, None));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let h = tokio::spawn(async move { run(state, Env::production(), rx).await });
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(
        !h.is_finished(),
        "production run waits for shutdown, does not tick"
    );
    let _ = tx.send(true);
    tokio::time::timeout(std::time::Duration::from_secs(1), h)
        .await
        .unwrap()
        .unwrap();
}
