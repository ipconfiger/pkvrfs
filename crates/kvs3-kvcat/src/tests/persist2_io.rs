use super::*;
use crate::persist2::format::ShardRec;
use crate::persist2::wal::{WalHeader, WalRecord, REC_PUT};
use kvs3_common::s3::memory::MemoryStore;

#[tokio::test]
async fn frozen_wal_append_readback_and_conflict() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let io = NsIo::new(store.clone(), "meta", "bkt", "ns", 3, 42);
    let hdr = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 3,
        wal_id: 1,
        first_seq: 1,
        last_seq: 1,
        nonce: 42,
        prev_crc: 0,
        records: 1,
    };
    let rec = WalRecord {
        kind: REC_PUT,
        flags: 0,
        seq: 1,
        at_ms: 10,
        payload: vec![1, 2, 3],
    };
    let (bytes, crc) = crate::persist2::codec::encode_wal_body(&hdr, &[rec]).unwrap();
    let seg = FrozenSeg {
        wal_id: 1,
        key: io.paths.wal(1),
        bytes: Bytes::from(bytes.clone()),
        nonce: 42,
        crc,
        first_seq: 1,
        last_seq: 1,
        writer_epoch: 3,
    };
    assert_eq!(io.append(&seg).await, Append::Durable);
    // Retried same bytes on conflict is recognized as durable.
    assert_eq!(io.append(&seg).await, Append::Durable);
    // Different writer on same wal_id is Occupied.
    let other = NsIo::new(store.clone(), "meta", "bkt", "ns", 4, 99);
    let h2 = WalHeader {
        nonce: 99,
        ..hdr.clone()
    };
    let (b2, c2) = crate::persist2::codec::encode_wal_body(&h2, &[]).unwrap();
    let seg2 = FrozenSeg {
        wal_id: 1,
        key: other.paths.wal(1),
        bytes: Bytes::from(b2),
        nonce: 99,
        crc: c2,
        first_seq: 1,
        last_seq: 1,
        writer_epoch: 4,
    };
    assert!(matches!(other.append(&seg2).await, Append::Occupied(_)));
    let (segs, end) = io.read_wal(1, 10).await;
    assert_eq!(segs.len(), 1);
    assert!(matches!(end, WalEnd::Clean { next_id: 2, .. }));
    let _ = ShardRec::default();
}

#[tokio::test]
async fn read_wal_detects_gap_beyond_one_id() {
    let mem = Arc::new(MemoryStore::new());
    let store: Arc<dyn ObjectStore> = mem.clone();
    let io = NsIo::new(store.clone(), "meta", "bkt", "ns", 1, 7);
    // Segment 3 exists, 1 and 2 are missing -> gap (look-ahead > 1).
    let hdr = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 1,
        wal_id: 3,
        first_seq: 1,
        last_seq: 1,
        nonce: 7,
        prev_crc: 0,
        records: 0,
    };
    let (bytes, _) = crate::persist2::codec::encode_wal_body(&hdr, &[]).unwrap();
    mem.put_sync("meta", &io.paths.wal(3), bytes, BTreeMap::new());
    let (segs, end) = io.read_wal(1, 10).await;
    assert!(segs.is_empty());
    assert!(matches!(end, WalEnd::Damaged { .. }), "gap must be damaged");
}

#[tokio::test]
async fn read_wal_retries_transient_get_then_recovers() {
    struct RetryStore {
        mem: Arc<MemoryStore>,
        target: String,
        fails: std::sync::atomic::AtomicUsize,
    }
    #[async_trait::async_trait]
    impl ObjectStore for RetryStore {
        async fn get(
            &self,
            bucket: &str,
            key: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            if key == self.target
                && self
                    .fails
                    .fetch_update(
                        std::sync::atomic::Ordering::SeqCst,
                        std::sync::atomic::Ordering::SeqCst,
                        |v| v.checked_sub(1),
                    )
                    .is_ok()
            {
                return Err(kvs3_common::s3::StoreError::Timeout(
                    "injected transient".into(),
                ));
            }
            self.mem.get(bucket, key).await
        }
        async fn put(
            &self,
            b: &str,
            k: &str,
            body: &[u8],
            meta: &BTreeMap<String, String>,
        ) -> Result<kvs3_common::s3::PutObjectResult, kvs3_common::s3::StoreError> {
            self.mem.put(b, k, body, meta).await
        }
        async fn head(
            &self,
            b: &str,
            k: &str,
        ) -> Result<kvs3_common::s3::GetObject, kvs3_common::s3::StoreError> {
            self.mem.head(b, k).await
        }
        async fn delete_objects(
            &self,
            b: &str,
            keys: &[String],
        ) -> Result<kvs3_common::s3::DeleteResult, kvs3_common::s3::StoreError> {
            self.mem.delete_objects(b, keys).await
        }
        async fn list(
            &self,
            b: &str,
            prefix: Option<&str>,
            max: Option<u32>,
            token: Option<&str>,
        ) -> Result<kvs3_common::s3::ListResult, kvs3_common::s3::StoreError> {
            self.mem.list(b, prefix, max, token).await
        }
    }
    let mem = Arc::new(MemoryStore::new());
    let hdr = WalHeader {
        format: 1,
        min_reader: 1,
        features: 0,
        writer_epoch: 1,
        wal_id: 1,
        first_seq: 1,
        last_seq: 1,
        nonce: 7,
        prev_crc: 0,
        records: 0,
    };
    let (bytes, _) = crate::persist2::codec::encode_wal_body(&hdr, &[]).unwrap();
    let key = NsIo::new(mem.clone(), "meta", "bkt", "ns", 1, 7)
        .paths
        .wal(1);
    mem.put_sync("meta", &key, bytes, BTreeMap::new());
    let retry: Arc<dyn ObjectStore> = Arc::new(RetryStore {
        mem: mem.clone(),
        target: key,
        fails: std::sync::atomic::AtomicUsize::new(1),
    });
    let io = NsIo::new(retry, "meta", "bkt", "ns", 1, 7);
    let (segs, end) = io.read_wal(1, 10).await;
    assert_eq!(
        segs.len(),
        1,
        "one transient GET must be retried, not truncate"
    );
    assert!(matches!(end, WalEnd::Clean { next_id: 2, .. }));
}
