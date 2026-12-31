//! audit: two-window bidirectional audit of kvcat persisted state against the
//! object bucket. Reports deviations present in both windows; exit 0 clean,
//! 1 divergence, 2 unable to complete.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use kvs3_common::key::{object_key, parse_key_id};
use kvs3_common::s3::http1::{HttpConfig, S3Store};
use kvs3_common::s3::sigv4::Credentials;
use kvs3_common::s3::{ListEntry, ObjectStore};
use kvs3_kvcat::state::{NsState, ObjState};
use serde::Serialize;

use kvs3_kvcat::snapshot::load_state;

#[derive(Debug, Clone)]
pub struct AuditError(pub String);

impl std::fmt::Display for AuditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for AuditError {}

#[derive(Clone)]
pub struct CatalogView {
    pub store: Arc<dyn ObjectStore>,
    pub meta_bucket: String,
    pub bucket: String,
    pub ns: String,
}

impl CatalogView {
    /// Load persisted state from the metadata bucket and replay WAL segments,
    /// never trusting live process memory.
    pub async fn load(&self) -> Result<NsState, AuditError> {
        load_state(&self.store, &self.meta_bucket, &self.bucket, &self.ns)
            .await
            .ok_or_else(|| AuditError(format!("no persisted state for ns {}", self.ns)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Deviation {
    Missing(String),
    Orphan(String),
    Mismatch(String),
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub schema: String,
    pub clean: bool,
    pub counts: BTreeMap<String, u64>,
    pub missing: Vec<String>,
    pub orphan: Vec<String>,
    pub mismatch: Vec<String>,
}

impl Report {
    pub fn from_set(devs: BTreeSet<Deviation>) -> Self {
        let mut missing = Vec::new();
        let mut orphan = Vec::new();
        let mut mismatch = Vec::new();
        for d in &devs {
            match d {
                Deviation::Missing(k) => missing.push(k.clone()),
                Deviation::Orphan(k) => orphan.push(k.clone()),
                Deviation::Mismatch(k) => mismatch.push(k.clone()),
            }
        }
        let clean = missing.is_empty() && orphan.is_empty() && mismatch.is_empty();
        let mut counts = BTreeMap::new();
        counts.insert("missing".into(), missing.len() as u64);
        counts.insert("orphan".into(), orphan.len() as u64);
        counts.insert("mismatch".into(), mismatch.len() as u64);
        Self {
            schema: "kvs3-audit/1".into(),
            clean,
            counts,
            missing,
            orphan,
            mismatch,
        }
    }
    pub fn clean() -> Self {
        Self::from_set(BTreeSet::new())
    }
}

pub struct AuditOpts {
    pub window: Duration,
    pub grace_ms: u64,
    pub head_sample: f64,
}

impl Default for AuditOpts {
    fn default() -> Self {
        Self {
            window: Duration::from_secs(120),
            grace_ms: 60_000,
            head_sample: 0.01,
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct CatalogEntry {
    len: u32,
    xxh3: String,
}

fn catalog_maps(
    catalog: &NsState,
    ns: &str,
) -> (BTreeMap<String, CatalogEntry>, BTreeMap<String, u64>) {
    let mut present = BTreeMap::new();
    let mut tomb = BTreeMap::new();
    for (kid, obj) in &catalog.objs {
        let Ok(ok) = parse_key_id(kid) else {
            continue;
        };
        let Ok(key) = object_key(ns, &ok.block_hash, ok.group_idx) else {
            continue;
        };
        match obj.state {
            ObjState::Present => {
                present.insert(
                    key,
                    CatalogEntry {
                        len: obj.len,
                        xxh3: obj.xxh3.clone(),
                    },
                );
            }
            ObjState::Tomb { at_ms } => {
                tomb.insert(key, at_ms);
            }
        }
    }
    (present, tomb)
}

pub fn diff_catalog(
    catalog: &NsState,
    objects: &BTreeMap<String, ListEntry>,
    ns: &str,
    now_ms: u64,
    grace_ms: u64,
) -> BTreeSet<Deviation> {
    let (present, tomb) = catalog_maps(catalog, ns);
    let mut dev = BTreeSet::new();
    for (key, ce) in &present {
        match objects.get(key) {
            None => {
                dev.insert(Deviation::Missing(key.clone()));
            }
            Some(le) => {
                if le.size != ce.len as u64 {
                    dev.insert(Deviation::Mismatch(key.clone()));
                }
            }
        }
    }
    for key in objects.keys() {
        if present.contains_key(key) {
            continue;
        }
        if let Some(at) = tomb.get(key) {
            if now_ms.saturating_sub(*at) < grace_ms {
                continue;
            }
        }
        dev.insert(Deviation::Orphan(key.clone()));
    }
    dev
}

async fn list_all(
    s3: &dyn ObjectStore,
    bucket: &str,
    prefix: &str,
) -> Result<BTreeMap<String, ListEntry>, AuditError> {
    let mut out = BTreeMap::new();
    let mut token: Option<String> = None;
    loop {
        let res = s3
            .list(bucket, Some(prefix), Some(1000), token.as_deref())
            .await
            .map_err(|e| AuditError(format!("list {bucket}/{prefix}: {e}")))?;
        if res.status != 200 {
            let hint = if res.status == 403 {
                " (AccessDenied: check --access-key/--secret-key credentials or set AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY)"
            } else {
                ""
            };
            return Err(AuditError(format!(
                "list {bucket}/{prefix} status {}{hint}",
                res.status
            )));
        }
        for e in res.keys {
            out.insert(e.key.clone(), e);
        }
        match res.next_token {
            Some(t) if Some(&t) != token.as_ref() => token = Some(t),
            _ => break,
        }
    }
    Ok(out)
}

pub async fn audit_once(
    cat: &CatalogView,
    s3: &dyn ObjectStore,
    opts: &AuditOpts,
) -> Result<BTreeSet<Deviation>, AuditError> {
    let catalog = cat.load().await?;
    let prefix = format!("kv/{}/", cat.ns);
    let objects = list_all(s3, &cat.bucket, &prefix).await?;
    let mut dev = diff_catalog(&catalog, &objects, &cat.ns, now_ms(), opts.grace_ms);
    if opts.head_sample > 0.0 {
        let (present, _) = catalog_maps(&catalog, &cat.ns);
        let denom = (1.0 / opts.head_sample).round().max(1.0) as usize;
        for (idx, (key, ce)) in present.iter().enumerate() {
            if idx % denom != 0 || !objects.contains_key(key) {
                continue;
            }
            let head = s3
                .head(&cat.bucket, key)
                .await
                .map_err(|e| AuditError(format!("head {key}: {e}")))?;
            if head.status != 200 {
                dev.insert(Deviation::Missing(key.clone()));
                continue;
            }
            if let Some(x) = head.headers.get("x-amz-meta-kv-xxh3") {
                if !x.is_empty() && x != &ce.xxh3 {
                    dev.insert(Deviation::Mismatch(key.clone()));
                }
            }
            if let Some(cl) = head.headers.get("content-length") {
                if let Ok(n) = cl.parse::<u64>() {
                    if n != ce.len as u64 {
                        dev.insert(Deviation::Mismatch(key.clone()));
                    }
                }
            }
        }
    }
    Ok(dev)
}

pub async fn audit(
    cat: &CatalogView,
    s3: &dyn ObjectStore,
    opts: &AuditOpts,
) -> Result<Report, AuditError> {
    let first = audit_once(cat, s3, opts).await?;
    if first.is_empty() {
        return Ok(Report::clean());
    }
    tokio::time::sleep(opts.window).await;
    let second = audit_once(cat, s3, opts).await?;
    let both: BTreeSet<Deviation> = first.intersection(&second).cloned().collect();
    Ok(Report::from_set(both))
}

pub fn exit_code(res: &Result<Report, AuditError>) -> i32 {
    match res {
        Ok(r) if r.clean => 0,
        Ok(_) => 1,
        Err(_) => 2,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditCli {
    pub s3_endpoint: String,
    pub meta_bucket: String,
    pub bucket: String,
    pub ns: String,
    pub window_s: f64,
    pub grace_s: f64,
    pub head_sample: f64,
    pub out: Option<String>,
    pub access_key: Option<String>,
    pub secret_key: Option<String>,
    pub session_token: Option<String>,
}

impl Default for AuditCli {
    fn default() -> Self {
        Self {
            s3_endpoint: "http://127.0.0.1:9100".to_string(),
            meta_bucket: "meta".to_string(),
            bucket: "kv".to_string(),
            ns: "ns".to_string(),
            window_s: 120.0,
            grace_s: 60.0,
            head_sample: 0.01,
            out: None,
            access_key: None,
            secret_key: None,
            session_token: None,
        }
    }
}

fn parse_cli(args: &[String]) -> Result<AuditCli, String> {
    let mut c = AuditCli::default();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        let val = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .ok_or_else(|| format!("missing value for {arg}"))
        };
        match arg {
            "--s3" | "--endpoint" => c.s3_endpoint = val(&mut i)?,
            "--meta-bucket" => c.meta_bucket = val(&mut i)?,
            "--bucket" => c.bucket = val(&mut i)?,
            "--ns" => c.ns = val(&mut i)?,
            "--window-s" => {
                c.window_s = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --window-s".to_string())?
            }
            "--grace-s" => {
                c.grace_s = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --grace-s".to_string())?
            }
            "--head-sample" => {
                c.head_sample = val(&mut i)?
                    .parse()
                    .map_err(|_| "bad --head-sample".to_string())?
            }
            "--out" => c.out = Some(val(&mut i)?),
            "--access-key" => c.access_key = Some(val(&mut i)?),
            "--secret-key" => c.secret_key = Some(val(&mut i)?),
            "--session-token" => c.session_token = Some(val(&mut i)?),
            other => return Err(format!("unknown argument {other}")),
        }
        i += 1;
    }
    Ok(c)
}

fn nonempty_opt(v: Option<String>) -> Option<String> {
    v.filter(|s| !s.trim().is_empty())
}

fn resolve_credentials(
    cli_ak: Option<String>,
    cli_sk: Option<String>,
    cli_token: Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Credentials, String> {
    let access_key_id = nonempty_opt(cli_ak)
        .or_else(|| nonempty_opt(env("AWS_ACCESS_KEY_ID")))
        .ok_or_else(|| {
            "missing S3 credentials: pass --access-key/--secret-key or set AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY"
                .to_string()
        })?;
    let secret_access_key = nonempty_opt(cli_sk)
        .or_else(|| nonempty_opt(env("AWS_SECRET_ACCESS_KEY")))
        .ok_or_else(|| {
            "missing S3 credentials: pass --secret-key or set AWS_SECRET_ACCESS_KEY".to_string()
        })?;
    let session_token = nonempty_opt(cli_token).or_else(|| nonempty_opt(env("AWS_SESSION_TOKEN")));
    Ok(Credentials {
        access_key_id,
        secret_access_key,
        session_token,
    })
}

pub fn run_cli(args: &[String]) -> i32 {
    let c = match parse_cli(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("audit: {e}");
            return 2;
        }
    };
    let creds = match resolve_credentials(
        c.access_key.clone(),
        c.secret_key.clone(),
        c.session_token.clone(),
        &|k| std::env::var(k).ok(),
    ) {
        Ok(creds) => creds,
        Err(e) => {
            eprintln!("audit: {e}");
            return 2;
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("audit: runtime: {e}");
            return 2;
        }
    };
    rt.block_on(async move {
        let http_cfg = HttpConfig {
            read_timeout: Duration::from_secs(120),
            write_timeout: Duration::from_secs(120),
            total_timeout: None,
            max_idle_per_host: 16,
            ..HttpConfig::default()
        };
        let store: Arc<dyn ObjectStore> = Arc::new(S3Store::with_http_config(
            vec![c.s3_endpoint.trim_end_matches('/').to_string()],
            &c.bucket,
            "us-east-1",
            creds,
            http_cfg,
        ));
        let cat = CatalogView {
            store,
            meta_bucket: c.meta_bucket,
            bucket: c.bucket,
            ns: c.ns,
        };
        let audit_store: Arc<dyn ObjectStore> = cat.store.clone();
        let opts = AuditOpts {
            window: Duration::from_secs_f64(c.window_s.max(0.0)),
            grace_ms: (c.grace_s * 1000.0) as u64,
            head_sample: c.head_sample,
        };
        let res = audit(&cat, audit_store.as_ref(), &opts).await;
        match &res {
            Ok(report) => {
                let text = serde_json::to_string_pretty(report).unwrap_or_else(|_| "{}".into());
                if let Some(path) = c.out.as_deref() {
                    if let Err(e) = std::fs::write(path, &text) {
                        eprintln!("audit: write {path}: {e}");
                        return 2;
                    }
                } else {
                    println!("{text}");
                }
                eprintln!(
                    "audit: clean={} missing={} orphan={} mismatch={}",
                    report.clean,
                    report.counts.get("missing").copied().unwrap_or(0),
                    report.counts.get("orphan").copied().unwrap_or(0),
                    report.counts.get("mismatch").copied().unwrap_or(0)
                );
            }
            Err(e) => {
                eprintln!("audit: error: {e}");
            }
        }
        exit_code(&res)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicBool, Ordering};

    use async_trait::async_trait;

    use kvs3_common::key::key_id;
    use kvs3_common::s3::memory::MemoryStore;
    use kvs3_common::s3::{CallOpts, DeleteResult, GetObject, PutObjectResult, StoreError};
    use kvs3_kvcat::snapshot::{encode_zstd_json, state_key, PersistedNsState};
    use kvs3_kvcat::state::{Class, Durability, Obj};

    fn mk_obj(len: u32, parent: &str, xxh3: &str) -> Obj {
        Obj {
            len,
            pos: 0,
            parent: parent.into(),
            class: Class::Auto,
            xxh3: xxh3.into(),
            t_store: 1,
            t_access: 1,
            hits: 0,
            state: ObjState::Present,
            durability: Durability::Durable,
            seg: String::new(),
            seg_off: 0,
            mac: String::new(),
            gen: 0,
            deleting: false,
            tomb_reason: String::new(),
        }
    }

    async fn meta_store_with(objs: Vec<(String, Obj)>) -> MemoryStore {
        let mut ns = NsState {
            seq: 1,
            state_id: 1,
            ..Default::default()
        };
        for (k, o) in objs {
            ns.objs.insert(k, o);
        }
        ns.rebuild_indexes();
        let view = PersistedNsState::<HashMap<String, Obj>, HashMap<String, u32>> {
            objs: ns.objs.clone(),
            child_count: ns.child_count.clone(),
            claims: HashMap::new(),
            frontier: HashMap::new(),
            log: VecDeque::new(),
            descriptor: None,
            snapshot: None,
            state_id: ns.state_id,
            seq: ns.seq,
            last_snapshot_adds: 0,
            read_enabled: ns.read_enabled,
            write_enabled: ns.write_enabled,
            last_active_ms: ns.last_active_ms,
            truncated: ns.truncated.clone(),
        };
        let compressed = encode_zstd_json(&view).unwrap();
        let store = MemoryStore::new();
        store
            .put(
                "meta",
                &state_key("kv", "ns"),
                &compressed,
                &BTreeMap::new(),
            )
            .await
            .unwrap();
        store
    }

    struct ToggleStore {
        inner: MemoryStore,
        first_done: AtomicBool,
        hide_key: String,
    }

    #[async_trait]
    impl ObjectStore for ToggleStore {
        async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn get_opts(
            &self,
            bucket: &str,
            key: &str,
            opts: &CallOpts,
        ) -> Result<GetObject, StoreError> {
            self.inner.get_opts(bucket, key, opts).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &BTreeMap<String, String>,
        ) -> Result<PutObjectResult, StoreError> {
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            bucket: &str,
            keys: &[String],
        ) -> Result<DeleteResult, StoreError> {
            self.inner.delete_objects(bucket, keys).await
        }
        async fn list(
            &self,
            bucket: &str,
            prefix: Option<&str>,
            max_keys: Option<u32>,
            continuation_token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, StoreError> {
            let mut res = self
                .inner
                .list(bucket, prefix, max_keys, continuation_token)
                .await?;
            if !self.first_done.swap(true, Ordering::SeqCst) {
                res.keys.retain(|e| e.key != self.hide_key);
            }
            Ok(res)
        }
    }

    struct ErrorListStore {
        inner: MemoryStore,
    }

    #[async_trait]
    impl ObjectStore for ErrorListStore {
        async fn get(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
            self.inner.get(bucket, key).await
        }
        async fn put(
            &self,
            bucket: &str,
            key: &str,
            body: &[u8],
            meta: &BTreeMap<String, String>,
        ) -> Result<PutObjectResult, StoreError> {
            self.inner.put(bucket, key, body, meta).await
        }
        async fn head(&self, bucket: &str, key: &str) -> Result<GetObject, StoreError> {
            self.inner.head(bucket, key).await
        }
        async fn delete_objects(
            &self,
            bucket: &str,
            keys: &[String],
        ) -> Result<DeleteResult, StoreError> {
            self.inner.delete_objects(bucket, keys).await
        }
        async fn list(
            &self,
            _bucket: &str,
            _prefix: Option<&str>,
            _max_keys: Option<u32>,
            _continuation_token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, StoreError> {
            Err(StoreError::Http("injected list failure".into()))
        }
    }

    async fn put_obj(store: &MemoryStore, ns: &str, hash: [u8; 32], len: u32, xxh3: &str) {
        let key = object_key(ns, &hash, 0).unwrap();
        let mut meta = BTreeMap::new();
        meta.insert("kv-xxh3".into(), xxh3.to_string());
        store
            .put("kv", &key, &vec![0u8; len as usize], &meta)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn en07_8_missing_orphan_transient_and_list_error() {
        let ha = [1u8; 32];
        let hb = [2u8; 32];
        let hc = [3u8; 32];
        let ka = key_id(&ha, 0).unwrap();
        let kc = key_id(&hc, 0).unwrap();
        let oka = object_key("ns", &ha, 0).unwrap();
        let okb = object_key("ns", &hb, 0).unwrap();
        let okc = object_key("ns", &hc, 0).unwrap();

        let meta = meta_store_with(vec![
            (ka.clone(), mk_obj(100, "-", "aa")),
            (kc.clone(), mk_obj(200, "-", "cc")),
        ])
        .await;
        let meta: Arc<dyn ObjectStore> = Arc::new(meta);
        let cat = CatalogView {
            store: meta,
            meta_bucket: "meta".into(),
            bucket: "kv".into(),
            ns: "ns".into(),
        };

        let objects = MemoryStore::new();
        // Missing A: no object. Orphan B: object not in catalog. Transient C:
        // present on the second list but hidden on the first.
        put_obj(&objects, "ns", hb, 300, "bb").await;
        put_obj(&objects, "ns", hc, 200, "cc").await;
        let toggle = ToggleStore {
            inner: objects,
            first_done: AtomicBool::new(false),
            hide_key: okc.clone(),
        };
        let opts = AuditOpts {
            window: Duration::from_millis(0),
            grace_ms: 60_000,
            head_sample: 0.01,
        };
        let res = audit(&cat, &toggle, &opts).await;
        assert_eq!(exit_code(&res), 1);
        let report = res.unwrap();
        assert_eq!(report.missing, vec![oka.clone()]);
        assert_eq!(report.orphan, vec![okb.clone()]);
        assert!(report.mismatch.is_empty());
        assert_eq!(report.counts.get("missing"), Some(&1));

        // Clean report exit code 0.
        let clean: Result<Report, AuditError> = Ok(Report::clean());
        assert_eq!(exit_code(&clean), 0);

        // List failure must return Err and map to exit code 2.
        let err_store = ErrorListStore {
            inner: MemoryStore::new(),
        };
        let err = audit(&cat, &err_store, &opts).await;
        assert!(err.is_err());
        assert_eq!(exit_code(&err), 2);
    }

    async fn one_shot(
        status: u16,
        body: &'static str,
        expected_ak: Option<&'static str>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let n = sock.read(&mut buf).await.unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let head = req.split("\r\n\r\n").next().unwrap_or("").to_string();
            let ok = expected_ak
                .map(|ak| head.contains(&format!("Credential={ak}/")))
                .unwrap_or(true);
            let (st, body) = if ok {
                (status, body.to_string())
            } else {
                (403, "<Error><Code>AccessDenied</Code></Error>".to_string())
            };
            let resp = format!(
                "HTTP/1.1 {st} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
            vec![head]
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn audit_cli_resolves_credentials_and_explains_403() {
        let cli = parse_cli(&[
            "--endpoint".into(),
            "http://example".into(),
            "--access-key".into(),
            "cli-ak".into(),
            "--secret-key".into(),
            "cli-sk".into(),
            "--session-token".into(),
            "cli-tok".into(),
        ])
        .unwrap();
        assert_eq!(cli.s3_endpoint, "http://example");
        assert_eq!(cli.access_key.as_deref(), Some("cli-ak"));
        assert_eq!(cli.secret_key.as_deref(), Some("cli-sk"));
        assert_eq!(cli.session_token.as_deref(), Some("cli-tok"));
        assert!(parse_cli(&["--unknown".into()]).is_err());
        assert!(parse_cli(&["--access-key".into()]).is_err());

        let env = |k: &str| match k {
            "AWS_ACCESS_KEY_ID" => Some("env-ak".to_string()),
            "AWS_SECRET_ACCESS_KEY" => Some("env-sk".to_string()),
            _ => None,
        };
        let from_env = resolve_credentials(None, None, None, &env).unwrap();
        assert_eq!(from_env.access_key_id, "env-ak");
        assert_eq!(from_env.secret_access_key, "env-sk");
        let cli_wins = resolve_credentials(
            Some("cli-ak".into()),
            Some("cli-sk".into()),
            Some("cli-tok".into()),
            &env,
        )
        .unwrap();
        assert_eq!(cli_wins.access_key_id, "cli-ak");
        assert_eq!(cli_wins.session_token.as_deref(), Some("cli-tok"));
        let missing = resolve_credentials(None, None, None, &|_| None).unwrap_err();
        assert!(missing.contains("credentials"), "{missing}");

        // LIST must sign with the supplied access key, not hardcoded loadgen.
        let creds = Credentials {
            access_key_id: "audit-ak".into(),
            secret_access_key: "audit-sk".into(),
            session_token: None,
        };
        let (endpoint, handle) = one_shot(
            200,
            "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>",
            Some("audit-ak"),
        )
        .await;
        let store = S3Store::with_http_config(
            vec![endpoint],
            "kv",
            "us-east-1",
            creds.clone(),
            HttpConfig::default(),
        );
        let keys = list_all(&store, "kv", "kv/ns/").await.unwrap();
        assert!(keys.is_empty());
        let heads = handle.await.unwrap();
        assert!(heads[0].contains("Credential=audit-ak/"), "{}", heads[0]);

        // A 403 must produce a clear credential hint and exit code 2.
        let (endpoint2, handle2) =
            one_shot(403, "<Error><Code>AccessDenied</Code></Error>", None).await;
        let store2 = S3Store::with_http_config(
            vec![endpoint2],
            "kv",
            "us-east-1",
            creds,
            HttpConfig::default(),
        );
        let err = list_all(&store2, "kv", "kv/ns/").await.unwrap_err();
        assert!(err.0.contains("403"), "{}", err.0);
        assert!(err.0.contains("AccessDenied"), "{}", err.0);
        assert!(err.0.contains("credential"), "{}", err.0);
        let _ = handle2.await.unwrap();
    }
}
