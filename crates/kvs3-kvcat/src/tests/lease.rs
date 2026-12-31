use super::*;
use kvs3_common::s3::memory::MemoryStore;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn memory_conditional_writes_are_atomic() {
    const TASKS: usize = 64;
    const ROUNDS: usize = 1000;
    let store = Arc::new(MemoryStore::new());
    let meta: Arc<BTreeMap<String, String>> = Arc::new(BTreeMap::new());
    for round in 0..ROUNDS {
        // put_if_absent: 64 real spawned tasks race for the same key.
        let absent_key = format!("absent-{round}");
        let mut set = tokio::task::JoinSet::new();
        for i in 0..TASKS {
            let store = store.clone();
            let meta = meta.clone();
            let key = absent_key.clone();
            set.spawn(async move {
                let opts = CallOpts::default();
                store
                    .put_if_absent("b", &key, format!("v{i}").as_bytes(), &meta, &opts)
                    .await
            });
        }
        let mut wins = 0usize;
        while let Some(res) = set.join_next().await {
            if matches!(res.unwrap().unwrap(), CondPut::Written { .. }) {
                wins += 1;
            }
        }
        assert_eq!(wins, 1, "put_if_absent round {round}: {wins} winners");

        // put_if_match: seed once, then 64 real spawned tasks race on its ETag.
        let match_key = format!("match-{round}");
        let seed = store
            .put_if_absent("b", &match_key, b"seed", &meta, &CallOpts::default())
            .await
            .unwrap();
        let etag = match seed {
            CondPut::Written { etag } => etag,
            other => panic!("unexpected seed {other:?}"),
        };
        assert_eq!(
            store
                .put_if_match(
                    "b",
                    &match_key,
                    b"bad",
                    &meta,
                    "\"bad\"",
                    &CallOpts::default()
                )
                .await
                .unwrap(),
            CondPut::Conflict
        );
        let mut set = tokio::task::JoinSet::new();
        for i in 0..TASKS {
            let store = store.clone();
            let meta = meta.clone();
            let key = match_key.clone();
            let etag = etag.clone();
            set.spawn(async move {
                let opts = CallOpts::default();
                store
                    .put_if_match("b", &key, format!("v{i}").as_bytes(), &meta, &etag, &opts)
                    .await
            });
        }
        let mut wins = 0usize;
        while let Some(res) = set.join_next().await {
            if matches!(res.unwrap().unwrap(), CondPut::Written { .. }) {
                wins += 1;
            }
        }
        assert_eq!(wins, 1, "put_if_match round {round}: {wins} winners");
    }

    // Red negative control: a non-atomic check-then-write loop lets multiple
    // concurrent tasks win, proving the concurrency harness above has teeth.
    let control = Arc::new(MemoryStore::new());
    let seen_none = Arc::new(tokio::sync::Barrier::new(TASKS));
    let mut set = tokio::task::JoinSet::new();
    for i in 0..TASKS {
        let control = control.clone();
        let seen_none = seen_none.clone();
        set.spawn(async move {
            let check = control.get_sync("b", "neg").is_none();
            seen_none.wait().await;
            if check {
                // All tasks observed absence before any write: the classic
                // non-atomic check-then-write race produces TASKS winners.
                control.put_sync("b", "neg", format!("v{i}").into_bytes(), BTreeMap::new());
                1usize
            } else {
                0usize
            }
        });
    }
    let mut control_winners = 0usize;
    while let Some(res) = set.join_next().await {
        control_winners += res.unwrap();
    }
    assert_eq!(
        control_winners, TASKS,
        "negative control must show multiple winners, got {control_winners}"
    );
}

#[test]
fn lease_state_validity_and_roles() {
    let mode = LeaseMode::Enforce;
    let ls = LeaseState::new(mode, 7);
    assert_eq!(ls.epoch(), 7);
    assert_eq!(ls.role(), Role::Loading);
    ls.set_role(Role::Active);
    assert!(ls.check(0).is_err(), "expired active is rejected");
    assert_eq!(ls.role(), Role::Suspended);
    ls.set_valid_until(boot_ms() + 10_000);
    assert!(ls.check(0).is_ok());
    assert!(ls.check(11_000).is_err());
    assert_eq!(ls.role(), Role::Active);
    // Warn/off never block writes.
    let warn = LeaseState::new(LeaseMode::Warn, 1);
    assert!(warn.check(0).is_ok());
}

#[tokio::test]
async fn leased_store_blocks_expired_writes_but_allows_reads() {
    let raw = Arc::new(MemoryStore::new());
    let ls = Arc::new(LeaseState::new(LeaseMode::Enforce, 1));
    ls.set_role(Role::Active);
    let store = LeasedStore::new(raw.clone(), ls.clone());
    let meta = BTreeMap::new();
    // Expired: put fails with NotWriter, get still works.
    assert!(matches!(
        store.put("b", "k", b"x", &meta).await,
        Err(StoreError::NotWriter)
    ));
    assert_eq!(store.get("b", "k").await.unwrap().status, 404);
    // Valid: writes pass.
    ls.set_valid_until(boot_ms() + 10_000);
    assert_eq!(store.put("b", "k", b"x", &meta).await.unwrap().status, 200);
    // Within 2 s margin: put allowed, delete rejected.
    ls.set_valid_until(boot_ms() + 1500);
    assert!(store.put("b", "k2", b"y", &meta).await.is_ok());
    assert!(matches!(
        store.delete_objects("b", &["k".into()]).await,
        Err(StoreError::NotWriter)
    ));
}

#[tokio::test]
async fn fencing_probe_passes_on_memory_store() {
    let store = MemoryStore::new();
    let p = probe_fencing(&store, "meta", "bucket").await;
    assert_eq!(p.status, FencingStatus::Ok, "{p:?}");
}

struct UncertainStore;

#[async_trait]
impl ObjectStore for UncertainStore {
    async fn get(&self, _b: &str, _k: &str) -> Result<GetObject, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
    async fn put(
        &self,
        _b: &str,
        _k: &str,
        _body: &[u8],
        _meta: &BTreeMap<String, String>,
    ) -> Result<PutObjectResult, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
    async fn put_if_absent(
        &self,
        _b: &str,
        _k: &str,
        _body: &[u8],
        _meta: &BTreeMap<String, String>,
        _o: &CallOpts,
    ) -> Result<CondPut, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
    async fn head(&self, _b: &str, _k: &str) -> Result<GetObject, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
    async fn delete_objects(&self, _b: &str, _keys: &[String]) -> Result<DeleteResult, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
    async fn list(
        &self,
        _b: &str,
        _prefix: Option<&str>,
        _max: Option<u32>,
        _token: Option<&str>,
    ) -> Result<ListResult, StoreError> {
        Err(StoreError::Uncertain("probe".into()))
    }
}

#[tokio::test]
async fn c018_uncertain_is_transient_for_fencing_probe() {
    let err = StoreError::Uncertain("lost reply".into());
    assert!(transient(&err));
    assert!(crate::persist2::io::is_transient_store_error(&err));
    let p = probe_fencing(&UncertainStore, "meta", "bucket").await;
    assert_eq!(p.status, FencingStatus::Unknown, "{p:?}");
}

use crate::lease::{AcquireError, LeaseClient, RenewOutcome};

#[tokio::test]
async fn lease_acquire_standby_takeover_renew_and_release() {
    let raw = Arc::new(MemoryStore::new());
    let store: Arc<dyn ObjectStore> = raw.clone();
    let lease1 = Arc::new(LeaseState::new(LeaseMode::Enforce, 0));
    lease1.set_clock_ms(Some(10_000));
    let mut c1 = LeaseClient::new(
        store.clone(),
        "meta",
        "bkt",
        "h1",
        "http://a",
        lease1.clone(),
    );
    // First create gets epoch from Unix seconds (>0) and writer role.
    let doc = c1.acquire_once().await.unwrap().unwrap();
    assert!(doc.writer_epoch > 0);
    assert_eq!(lease1.role(), Role::Active);
    let e1 = doc.writer_epoch;
    // Renewal succeeds and advances renewed_at_ms.
    assert_eq!(c1.renew_once().await, RenewOutcome::Active);
    // Second process observes without taking over.
    let lease2 = Arc::new(LeaseState::new(LeaseMode::Enforce, 0));
    lease2.set_clock_ms(Some(11_000));
    let mut c2 = LeaseClient::new(
        store.clone(),
        "meta",
        "bkt",
        "h2",
        "http://b",
        lease2.clone(),
    );
    assert!(matches!(
        c2.acquire_once().await,
        Err(AcquireError::Standby)
    ));
    assert_eq!(lease2.role(), Role::Standby);
    // ETag stays stable for 6 s -> takeover increments epoch.
    lease2.set_clock_ms(Some(11_000 + LEASE_RENEW_MS * 4));
    lease2.set_clock_ms(Some(17_100));
    let doc2 = c2.acquire_once().await.unwrap().unwrap();
    assert_eq!(doc2.writer_epoch, e1 + 1);
    assert_eq!(lease2.role(), Role::Active);
    // Old writer sees Conflict on renew with a foreign nonce -> Lost.
    lease1.set_clock_ms(Some(20_000));
    match c1.renew_once().await {
        RenewOutcome::Lost(cur) => assert_eq!(cur, e1 + 1),
        other => panic!("expected lost, got {other:?}"),
    }
    // Released lease allows immediate takeover.
    c2.release_once().await;
    let lease3 = Arc::new(LeaseState::new(LeaseMode::Enforce, 0));
    lease3.set_clock_ms(Some(21_000));
    let mut c3 = LeaseClient::new(
        store.clone(),
        "meta",
        "bkt",
        "h3",
        "http://c",
        lease3.clone(),
    );
    let doc3 = c3.acquire_once().await.unwrap().unwrap();
    assert_eq!(doc3.writer_epoch, doc2.writer_epoch + 1);
}

#[tokio::test]
async fn deferred_activation_keeps_loading_until_mark_active() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let lease = Arc::new(LeaseState::new(LeaseMode::Enforce, 0));
    lease.set_clock_ms(Some(10_000));
    let mut c = LeaseClient::new(store, "meta", "bkt", "h", "http://a", lease.clone())
        .with_deferred_activation();
    assert!(c.acquire_once().await.unwrap().is_some());
    // C132: acquisition alone must not expose Active writes before the caller
    // finishes authoritative reload.
    assert_eq!(lease.role(), Role::Loading);
    c.mark_active();
    assert_eq!(lease.role(), Role::Active);
}

#[test]
fn fencing_gate_refuses_ha_and_v2_when_degraded_or_unknown() {
    use crate::lease::{fencing_startup_gate, FencingGate, FencingStatus, LeaseMode};
    for st in [FencingStatus::Degraded, FencingStatus::Unknown] {
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Off, true, "v1"),
            FencingGate::Refuse(_)
        ));
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Off, false, "v2"),
            FencingGate::Refuse(_)
        ));
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Off, false, "shadow"),
            FencingGate::Refuse(_)
        ));
        // Default lease=off single-node observe remains allowed.
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Off, false, "v1"),
            FencingGate::AllowObserve(_)
        ));
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Warn, false, "v1"),
            FencingGate::AllowObserve(_)
        ));
        assert!(matches!(
            fencing_startup_gate(st, LeaseMode::Enforce, false, "v1"),
            FencingGate::AllowFlocked(_)
        ));
    }
    assert_eq!(
        fencing_startup_gate(FencingStatus::Ok, LeaseMode::Enforce, true, "v2"),
        FencingGate::Allow
    );
}
