use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use kvs3_common::s3::memory::MemorySnapshot;

pub fn snapshot_path(dir: &Path) -> PathBuf {
    dir.join("mocks3-store.json")
}

pub fn save_snapshot(dir: &Path, snap: &MemorySnapshot) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let data = serde_json::to_vec(snap).map_err(|e| e.to_string())?;
    let path = snapshot_path(dir);
    let tmp = dir.join("mocks3-store.json.tmp");
    let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
    f.write_all(&data).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn load_snapshot(dir: &Path) -> Option<MemorySnapshot> {
    let path = snapshot_path(dir);
    let data = fs::read(path).ok()?;
    serde_json::from_slice(&data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::s3::memory::StoredObject;
    use std::collections::BTreeMap;

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("mocks3-persist-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(load_snapshot(&dir), None);
        let snap = MemorySnapshot {
            seq: 2,
            objects: vec![(
                "b".into(),
                "k".into(),
                StoredObject {
                    body: b"hi".to_vec(),
                    meta: BTreeMap::new(),
                    etag: "e".into(),
                    seq: 2,
                },
            )],
        };
        save_snapshot(&dir, &snap).unwrap();
        let loaded = load_snapshot(&dir).unwrap();
        assert_eq!(loaded, snap);
        // Corrupt file yields None.
        fs::write(snapshot_path(&dir), b"not-json").unwrap();
        assert_eq!(load_snapshot(&dir), None);
        let _ = fs::remove_dir_all(&dir);
        // Missing/unwritable parent name collision path: saving inside a file fails.
        let file = std::env::temp_dir().join(format!("mocks3-file-{}", std::process::id()));
        fs::write(&file, b"x").unwrap();
        assert!(save_snapshot(&file, &snap).is_err());
        let _ = fs::remove_file(&file);
    }
}
