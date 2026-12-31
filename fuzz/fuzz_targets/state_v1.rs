#![no_main]

use arbitrary::{Arbitrary, Unstructured};
use kvs3_common::proto::{Delta, ObjMeta};
use kvs3_kvcat::snapshot::{apply_wal_to_ns, PersistedWal};
use kvs3_kvcat::state::fuzz_api::{check_rebuild_consistency, decode_state_json};
use libfuzzer_sys::fuzz_target;

const MAX_DELTAS: usize = 8;
const MAX_ADDS: usize = 8;
const MAX_REMOVES: usize = 16;

#[derive(Debug, arbitrary::Arbitrary)]
struct MetaSpec {
    key: String,
    len: u32,
    pos: u32,
    parent: String,
    class: u8,
    xxh3: String,
    durability: u8,
    seg: String,
    seg_off: u32,
    mac: String,
}

#[derive(Debug, arbitrary::Arbitrary)]
struct DeltaSpec {
    adds: Vec<MetaSpec>,
    removes: Vec<String>,
}

#[derive(Debug, arbitrary::Arbitrary)]
struct WalSpec {
    deltas: Vec<DeltaSpec>,
}

fn to_meta(m: MetaSpec) -> ObjMeta {
    ObjMeta {
        key: m.key,
        len: m.len,
        pos: m.pos,
        parent: m.parent,
        class: match m.class % 3 {
            0 => "auto".into(),
            1 => "session".into(),
            _ => "shared".into(),
        },
        xxh3: m.xxh3,
        durability: if m.durability % 2 == 0 {
            String::new()
        } else {
            "temp".into()
        },
        seg: m.seg,
        seg_off: m.seg_off,
        mac: m.mac,
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 3 {
        return;
    }
    let mode = data[0];
    let rest = &data[1..];
    let json_len = u16::from_le_bytes([rest[0], rest[1]]) as usize;
    let body = &rest[2..];
    let split = json_len.min(body.len());
    let (json, delta_data) = body.split_at(split);
    let now_ms = 1_700_000_000_000u64 + u64::from(mode);

    // Raw JSON state (no zstd): deserialize + ensure_filter + rebuild_indexes.
    let mut st = match decode_state_json(json) {
        Ok(st) => st,
        Err(_) => return,
    };
    assert!(check_rebuild_consistency(&st));

    // Snapshot module's raw JSON WAL decoder must never panic.
    let _ = kvs3_kvcat::snapshot::fuzz_api::decode_wal_json(delta_data);

    // Structured incremental deltas replayed through apply_wal_to_ns.
    if let Ok(spec) = WalSpec::arbitrary_take_rest(Unstructured::new(delta_data)) {
        let base_seq = st.seq;
        let mut seq = base_seq;
        let mut deltas = Vec::new();
        for d in spec.deltas.into_iter().take(MAX_DELTAS) {
            let Some(next) = seq.checked_add(1) else {
                break;
            };
            seq = next;
            let adds = d
                .adds
                .into_iter()
                .take(MAX_ADDS)
                .map(to_meta)
                .collect::<Vec<_>>();
            let removes = d.removes.into_iter().take(MAX_REMOVES).collect::<Vec<_>>();
            deltas.push(Delta {
                seq,
                adds,
                removes,
                tentative: Vec::new(),
                timeline: 0,
            });
        }
        let wal = PersistedWal {
            base_seq,
            base_state_id: 0,
            deltas,
        };
        let got = apply_wal_to_ns(&mut st, &wal, now_ms).expect("structured WAL must apply");
        assert_eq!(got, seq);
        assert!(
            check_rebuild_consistency(&st),
            "incremental counters diverged from a full rescan after WAL replay"
        );
    }

    // Also fuzz raw JSON WAL parsing when requested by the mode byte.
    if mode & 2 != 0 {
        let _ = kvs3_kvcat::snapshot::fuzz_api::apply_wal_json(&mut st, delta_data, now_ms);
        assert!(check_rebuild_consistency(&st));
    }
});
