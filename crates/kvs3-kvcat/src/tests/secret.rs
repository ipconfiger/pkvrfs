use super::*;

#[test]
fn secret_file_parse_and_reload() {
    assert_eq!(
        SecretFile::parse_contents("cur\nprev\n").unwrap(),
        ("cur".into(), Some("prev".into()))
    );
    assert!(SecretFile::parse_contents("\n \n").is_err());
    assert!(SecretFile::parse_contents("a\nb\nc").is_err());
    let dir = std::env::temp_dir().join(format!("kvs3-secret-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tok");
    std::fs::write(&path, "one\n").unwrap();
    let mut sf = SecretFile::new(path.to_str().unwrap());
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts("one"));
    assert!(!sf.reload_if_changed().unwrap());
    // Invalid update keeps old value.
    std::fs::write(&path, "a\nb\nc").unwrap();
    assert!(sf.reload_if_changed().is_err());
    assert!(sf.accepts("one"));
    // Valid two-line update accepts both.
    std::fs::write(&path, "two\none\n").unwrap();
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts("two") && sf.accepts("one"));
    let _ = std::fs::remove_dir_all(&dir);
}
