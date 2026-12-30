use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn secret_file_parse_and_reload() {
    let tok = "current-token-0123456789";
    let prev = "previous-token-9876543210";
    assert_eq!(
        SecretFile::parse_contents(&format!("{tok}\n{prev}\n")).unwrap(),
        (tok.into(), Some(prev.into()))
    );
    assert!(SecretFile::parse_contents("\n \n").is_err());
    assert!(SecretFile::parse_contents("a\nb\nc").is_err());
    assert!(SecretFile::parse_contents("short").is_err());
    let dir = std::env::temp_dir().join(format!("kvs3-secret-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tok");
    std::fs::write(&path, format!("{tok}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut sf = SecretFile::new(path.to_str().unwrap());
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts(tok));
    assert!(!sf.reload_if_changed().unwrap());
    // Invalid update keeps old value.
    std::fs::write(&path, "a\nb\nc").unwrap();
    assert!(sf.reload_if_changed().is_err());
    assert!(sf.accepts(tok));
    // Wrong permissions keep old value.
    std::fs::write(&path, format!("{prev}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(sf.reload_if_changed().is_err());
    assert!(sf.accepts(tok));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Valid two-line update accepts both.
    std::fs::write(&path, format!("{prev}\n{tok}\n")).unwrap();
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts(prev) && sf.accepts(tok));
    // Atomic rotation preserves 0600, is idempotent, and finish collapses.
    std::fs::write(&path, format!("{prev}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (new_tok, old) = rotate_begin(path.to_str().unwrap(), false).unwrap();
    assert_eq!(old.as_deref(), Some(prev));
    assert_ne!(new_tok, prev);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let (again, _) = rotate_begin(path.to_str().unwrap(), false).unwrap();
    assert_eq!(again, new_tok);
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts(&new_tok) && sf.accepts(prev));
    let fin = rotate_finish(path.to_str().unwrap(), false).unwrap();
    assert_eq!(fin, new_tok);
    assert!(sf.reload_if_changed().unwrap());
    assert!(sf.accepts(&new_tok) && !sf.accepts(prev));
    // issue-token deterministic HMAC output.
    let t = instance_token(
        b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "instA",
    );
    assert!(!t.is_empty());
    assert_eq!(
        t,
        instance_token(
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "instA"
        )
    );
    assert_ne!(
        t,
        instance_token(
            b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "instB"
        )
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn state_hot_reloads_secret_files_and_keeps_last_good() {
    let dir = std::env::temp_dir().join(format!("kvs3-secret-state-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("auth.token");
    let tok1 = "tok1-0123456789abcdef";
    let tok2 = "tok2-0123456789abcdef";
    std::fs::write(&path, format!("{tok1}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let cfg = crate::config::Config {
        s3_endpoint: "http://127.0.0.1:9100".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        auth_token_file: Some(path.to_str().unwrap().to_string()),
        ..Default::default()
    };
    let st = crate::state::KvcatState::new(cfg, None);
    assert!(st.auth_tokens().iter().any(|t| t == tok1));
    // Rotate to a two-line file; hot reload accepts both without restart.
    std::fs::write(&path, format!("{tok2}\n{tok1}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(st.reload_secrets().unwrap());
    let toks = st.auth_tokens();
    assert!(toks.iter().any(|t| t == tok2));
    assert!(toks.iter().any(|t| t == tok1));
    assert!(st
        .metrics
        .secret_generation
        .lock()
        .unwrap()
        .contains_key(path.to_str().unwrap()));
    // Invalid content retains the last good tokens.
    std::fs::write(&path, "bad\n\n\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(st.reload_secrets().is_err());
    let toks2 = st.auth_tokens();
    assert!(toks2.iter().any(|t| t == tok2));
    assert!(toks2.iter().any(|t| t == tok1));
    let _ = std::fs::remove_dir_all(&dir);
}
