use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use base64::Engine as _;
use kvs3_common::s3::memory::{md5_hex, MemorySnapshot, StoredObject};
use serde::{Deserialize, Serialize};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize, Deserialize)]
struct ObjectRecord {
    bucket: String,
    key: String,
    body_b64: String,
    #[serde(default)]
    meta: BTreeMap<String, String>,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    seq: u64,
}

pub fn objects_dir(dir: &Path) -> PathBuf {
    dir.join("objects")
}

fn object_file(dir: &Path, bucket: &str, key: &str) -> PathBuf {
    let hash = md5_hex(format!("{bucket}\0{key}").as_bytes());
    objects_dir(dir).join(format!("{hash}.json"))
}

/// Persist each object to its own file under <dir>/objects/, writing a temp
/// file then atomically renaming it.  Files no longer in the snapshot are
/// removed so the directory mirrors the current store.
pub fn save_snapshot(dir: &Path, snap: &MemorySnapshot) -> Result<(), String> {
    let odir = objects_dir(dir);
    fs::create_dir_all(&odir).map_err(|e| e.to_string())?;
    let mut keep: BTreeSet<PathBuf> = BTreeSet::new();
    let meta_path = odir.join(".meta.json");
    let meta_seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let meta_tmp = odir.join(format!(".meta.tmp-{}-{meta_seq}", std::process::id()));
    {
        let mut f = fs::File::create(&meta_tmp).map_err(|e| e.to_string())?;
        f.write_all(format!("{{\"seq\":{}}}", snap.seq).as_bytes())
            .map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&meta_tmp, &meta_path).map_err(|e| e.to_string())?;
    keep.insert(meta_path);
    for (bucket, key, obj) in &snap.objects {
        let path = object_file(dir, bucket, key);
        let rec = ObjectRecord {
            bucket: bucket.clone(),
            key: key.clone(),
            body_b64: base64::engine::general_purpose::STANDARD.encode(&obj.body),
            meta: obj.meta.clone(),
            etag: obj.etag.clone(),
            seq: obj.seq,
        };
        let data = serde_json::to_vec(&rec).map_err(|e| e.to_string())?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = odir.join(format!(".tmp-{}-{seq}", std::process::id()));
        {
            let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
            f.write_all(&data).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
        }
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        keep.insert(path);
    }
    if let Ok(entries) = fs::read_dir(&odir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if !keep.contains(&p) {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(())
}

/// Load all per-object files.  Any unreadable/invalid file fails closed (None)
/// because a partial state would be worse than refusing to start.
pub fn load_snapshot(dir: &Path) -> Option<MemorySnapshot> {
    let odir = objects_dir(dir);
    if !odir.is_dir() {
        return None;
    }
    let meta_path = odir.join(".meta.json");
    let meta_seq: Option<u64> = fs::read(&meta_path)
        .ok()
        .and_then(|d| serde_json::from_slice::<serde_json::Value>(&d).ok())
        .and_then(|v| v.get("seq").and_then(|x| x.as_u64()));
    let entries = fs::read_dir(&odir).ok()?;
    let mut objects = Vec::new();
    let mut max_seq = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json")
            || path.file_name().and_then(|n| n.to_str()) == Some(".meta.json")
        {
            continue;
        }
        let data = fs::read(&path).ok()?;
        let rec: ObjectRecord = serde_json::from_slice(&data).ok()?;
        let body = base64::engine::general_purpose::STANDARD
            .decode(rec.body_b64.as_bytes())
            .ok()?;
        max_seq = max_seq.max(rec.seq);
        objects.push((
            rec.bucket,
            rec.key,
            StoredObject {
                body,
                meta: rec.meta,
                etag: rec.etag,
                seq: rec.seq,
            },
        ));
    }
    objects.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    Some(MemorySnapshot {
        objects,
        seq: meta_seq.unwrap_or(max_seq),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> MemorySnapshot {
        let mut meta = BTreeMap::new();
        meta.insert("kv-ns".into(), "aa".into());
        MemorySnapshot {
            seq: 2,
            objects: vec![
                (
                    "b".into(),
                    "k".into(),
                    StoredObject {
                        body: b"hi".to_vec(),
                        meta,
                        etag: "e".into(),
                        seq: 2,
                    },
                ),
                (
                    "b".into(),
                    "k2".into(),
                    StoredObject {
                        body: vec![0, 1, 2, 255],
                        meta: BTreeMap::new(),
                        etag: "e2".into(),
                        seq: 3,
                    },
                ),
            ],
        }
    }

    #[test]
    fn save_and_load_roundtrip_per_object_files() {
        let dir = std::env::temp_dir().join(format!("mocks3-persist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(load_snapshot(&dir), None);
        let snap = sample_snapshot();
        save_snapshot(&dir, &snap).unwrap();
        let files: Vec<_> = fs::read_dir(objects_dir(&dir))
            .unwrap()
            .flatten()
            .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
            .filter(|e| e.file_name() != ".meta.json")
            .collect();
        assert_eq!(files.len(), 2, "one file per object");
        let loaded = load_snapshot(&dir).unwrap();
        assert_eq!(loaded, snap);
        // Saving a smaller snapshot removes stale object files.
        let smaller = MemorySnapshot {
            seq: 2,
            objects: vec![snap.objects[0].clone()],
        };
        save_snapshot(&dir, &smaller).unwrap();
        assert_eq!(load_snapshot(&dir).unwrap(), smaller);
        // Corrupt one object file fails closed -> None.
        let file = object_file(&dir, "b", "k");
        fs::write(&file, b"not-json").unwrap();
        assert_eq!(load_snapshot(&dir), None);
        let _ = fs::remove_dir_all(&dir);
        // Saving inside a regular file path fails.
        let file = std::env::temp_dir().join(format!("mocks3-file-{}", std::process::id()));
        fs::write(&file, b"x").unwrap();
        assert!(save_snapshot(&file, &snap).is_err());
        let _ = fs::remove_file(&file);
    }

    #[test]
    fn concurrent_saves_never_share_meta_temp_and_leave_valid_state() {
        let dir = std::env::temp_dir().join(format!("mocks3-persist-race-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let snap = sample_snapshot();
        let mut handles = Vec::new();
        for _ in 0..8 {
            let dir = dir.clone();
            let snap = snap.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..40 {
                    save_snapshot(&dir, &snap).unwrap();
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let loaded = load_snapshot(&dir).expect("meta and objects remain readable");
        assert_eq!(loaded, snap);
        let _ = fs::remove_dir_all(&dir);
    }
}
