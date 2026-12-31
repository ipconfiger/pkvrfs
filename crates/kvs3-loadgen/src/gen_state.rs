//! Streaming v1 state generation: constant-memory zstd(JSON) over the
//! deterministic key stream, reusing kvcat's PersistedNsState field names.

use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::time::Instant;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};

use kvs3_kvcat::snapshot::PersistedNsState;
use kvs3_kvcat::state::{Class, Durability, Obj, ObjState};

use crate::keys::{children, KeyStream, GROUP_SIZE};

pub struct StreamObjs<'a> {
    pub keys: &'a KeyStream,
    pub n: u64,
}

impl Serialize for StreamObjs<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.n as usize))?;
        for i in 0..self.n {
            let key = self.keys.key_id(i);
            let parent = self
                .keys
                .parent_key_id(i)
                .unwrap_or_else(|| "-".to_string());
            let obj = Obj {
                len: self.keys.object_len(i),
                pos: self.keys.pos(i),
                parent,
                class: Class::Auto,
                xxh3: self.keys.xxh3_hex(i),
                t_store: self.keys.t_store(i),
                t_access: self.keys.t_access(i),
                hits: 0,
                state: ObjState::Present,
                durability: Durability::Durable,
                seg: String::new(),
                seg_off: 0,
                mac: String::new(),
                gen: 0,
                deleting: false,
                tomb_reason: String::new(),
            };
            map.serialize_entry(&key, &obj)?;
        }
        map.end()
    }
}

pub struct StreamChildCounts<'a> {
    pub keys: &'a KeyStream,
    pub n: u64,
}

impl Serialize for StreamChildCounts<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let full_end = (self.n / GROUP_SIZE) * GROUP_SIZE;
        let partial = KeyStream::partial_group_counts(self.n);
        let mut map = serializer.serialize_map(None)?;
        for i in 0..self.n {
            let c = if i >= full_end {
                partial.get(&i).copied().unwrap_or(0)
            } else {
                children(i)
            };
            if c > 0 {
                let key = self.keys.key_id(i);
                map.serialize_entry(&key, &c)?;
            }
        }
        map.end()
    }
}

pub fn build_view<'a>(
    keys: &'a KeyStream,
    n: u64,
) -> PersistedNsState<StreamObjs<'a>, StreamChildCounts<'a>> {
    PersistedNsState {
        objs: StreamObjs { keys, n },
        child_count: StreamChildCounts { keys, n },
        claims: HashMap::new(),
        frontier: HashMap::new(),
        log: VecDeque::new(),
        descriptor: None,
        snapshot: None,
        state_id: 1,
        seq: 1,
        last_snapshot_adds: 0,
        read_enabled: true,
        write_enabled: true,
        last_active_ms: 0,
        truncated: None,
    }
}

pub fn generate_to_writer<W: Write>(w: W, keys: &KeyStream, n: u64) -> Result<(), String> {
    let mut enc = zstd::stream::Encoder::new(w, 3).map_err(|e| e.to_string())?;
    let view = build_view(keys, n);
    serde_json::to_writer(&mut enc, &view).map_err(|e| e.to_string())?;
    enc.finish().map_err(|e| e.to_string())?;
    Ok(())
}

pub fn generate_to_path(path: &Path, keys: &KeyStream, n: u64) -> Result<u64, String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
    }
    let file = File::create(path).map_err(|e| e.to_string())?;
    let bw = BufWriter::with_capacity(1024 * 1024, file);
    generate_to_writer(bw, keys, n)?;
    Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
}

#[cfg(test)]
pub fn generate_bytes(keys: &KeyStream, n: u64) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    generate_to_writer(&mut out, keys, n)?;
    Ok(out)
}

pub fn run_cli(args: &[String]) -> i32 {
    let mut format = "v1".to_string();
    let mut objects: Option<u64> = None;
    let mut out = "state-latest.zst".to_string();
    let mut seed = "0".to_string();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--format" => {
                i += 1;
                format = args.get(i).cloned().unwrap_or_default();
            }
            "--objects" => {
                i += 1;
                objects = args.get(i).and_then(|s| s.parse().ok());
            }
            "--out" => {
                i += 1;
                out = args.get(i).cloned().unwrap_or_default();
            }
            "--seed" => {
                i += 1;
                seed = args.get(i).cloned().unwrap_or_default();
            }
            other => {
                eprintln!("gen-state: unknown argument {other}");
                return 2;
            }
        }
        i += 1;
    }
    if format != "v1" {
        eprintln!("gen-state: only --format v1 is supported (got {format})");
        return 2;
    }
    let Some(n) = objects else {
        eprintln!("gen-state: --objects N is required");
        return 2;
    };
    let keys = KeyStream::new(&seed);
    let t0 = Instant::now();
    let size = if out == "-" {
        let stdout = std::io::stdout();
        let lock = stdout.lock();
        let bw = BufWriter::with_capacity(1024 * 1024, lock);
        match generate_to_writer(bw, &keys, n) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("gen-state: {e}");
                return 2;
            }
        }
    } else {
        match generate_to_path(Path::new(&out), &keys, n) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("gen-state: {e}");
                return 2;
            }
        }
    };
    let secs = t0.elapsed().as_secs_f64();
    eprintln!(
        "gen-state: objects={n} bytes={size} seconds={secs:.3} bytes_per_object={:.1}",
        if n > 0 { size as f64 / n as f64 } else { 0.0 }
    );
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_kvcat::snapshot::{decode_state_body, encode_zstd_json};

    #[test]
    fn en07_2_gen_state_100k_matches_kvcat_encoding() {
        const N: u64 = 100_000;
        let keys = KeyStream::new("0");
        let compressed = generate_bytes(&keys, N).unwrap();
        let mut ns = decode_state_body(&compressed).unwrap();
        assert_eq!(ns.objs.len(), N as usize);
        assert_eq!(ns.present_count, N);
        ns.rebuild_indexes();
        assert_eq!(ns.present_count, N);
        assert_eq!(
            ns.child_count.len(),
            (N / GROUP_SIZE * (GROUP_SIZE - 8)) as usize
        );

        let mut leaves = 0u64;
        for i in 0..N {
            let kid = keys.key_id(i);
            let obj = ns.objs.get(&kid).expect("object present");
            assert_eq!(obj.len, keys.object_len(i));
            assert_eq!(
                obj.parent,
                keys.parent_key_id(i).unwrap_or_else(|| "-".into())
            );
            assert_eq!(obj.xxh3, keys.xxh3_hex(i));
            let expected_children = keys.children_in(i, N);
            assert_eq!(
                ns.child_count.get(&kid).copied().unwrap_or(0),
                expected_children,
                "i={i}"
            );
            if expected_children == 0 {
                leaves += 1;
            }
        }
        assert_eq!(leaves * 100, N * 2);

        // Encode the same decoded NsState using kvcat's own writer and compare
        // the parsed JSON documents.
        let own = PersistedNsState::<HashMap<String, Obj>, HashMap<String, u32>> {
            objs: ns.objs.clone(),
            child_count: ns.child_count.clone(),
            claims: HashMap::new(),
            frontier: HashMap::new(),
            log: VecDeque::new(),
            descriptor: ns.descriptor.clone(),
            snapshot: None,
            state_id: ns.state_id,
            seq: ns.seq,
            last_snapshot_adds: 0,
            read_enabled: ns.read_enabled,
            write_enabled: ns.write_enabled,
            last_active_ms: ns.last_active_ms,
            truncated: ns.truncated.clone(),
        };
        let own_compressed = encode_zstd_json(&own).unwrap();
        let own_raw = zstd::stream::decode_all(std::io::Cursor::new(&own_compressed)).unwrap();
        let gen_raw = zstd::stream::decode_all(std::io::Cursor::new(&compressed)).unwrap();
        let own_json: serde_json::Value = serde_json::from_slice(&own_raw).unwrap();
        let gen_json: serde_json::Value = serde_json::from_slice(&gen_raw).unwrap();
        assert_eq!(own_json, gen_json);
    }
}
