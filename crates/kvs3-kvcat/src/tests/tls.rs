use super::*;

#[test]
fn tls_pair_validation_and_reload() {
    let dir = std::env::temp_dir().join(format!("kvs3-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cert = dir.join("cert.pem");
    let key = dir.join("key.pem");
    std::fs::write(&cert, "-----BEGIN CERTIFICATE-----\nabc\n").unwrap();
    std::fs::write(&key, "-----BEGIN PRIVATE KEY-----\nabc\n").unwrap();
    let cp = cert.to_str().unwrap();
    let kp = key.to_str().unwrap();
    TlsFiles::validate_pair(cp, kp).unwrap();
    let mut t = TlsFiles::new(cp, kp);
    assert!(t.reload_if_changed().unwrap());
    let g = t.generation;
    assert!(!t.reload_if_changed().unwrap());
    std::fs::write(&cert, "not pem").unwrap();
    assert!(t.reload_if_changed().is_err());
    assert_eq!(t.generation, g);
    std::fs::write(&cert, "-----BEGIN CERTIFICATE-----\nxyz\n").unwrap();
    assert!(t.reload_if_changed().unwrap());
    assert_ne!(t.generation, g);
    let _ = std::fs::remove_dir_all(&dir);
}
