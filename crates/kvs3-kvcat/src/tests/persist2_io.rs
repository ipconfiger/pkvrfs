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
