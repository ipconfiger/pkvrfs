use super::*;

#[test]
fn switch_content_rules() {
    assert_eq!(evaluate_switch_contents(None), (true, true));
    assert_eq!(evaluate_switch_contents(Some("read")), (false, true));
    assert_eq!(evaluate_switch_contents(Some("write")), (true, false));
    assert_eq!(evaluate_switch_contents(Some("all\n")), (false, false));
    assert_eq!(evaluate_switch_contents(Some("")), (false, false));
}

#[test]
fn switch_file_rules() {
    let dir = std::env::temp_dir().join(format!("kvs3-flags-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("disable");
    assert_eq!(read_switch_file(&f), (true, true));
    std::fs::write(&f, "read").unwrap();
    assert_eq!(read_switch_file(&f), (false, true));
    std::fs::write(&f, "write").unwrap();
    assert_eq!(read_switch_file(&f), (true, false));
    std::fs::write(&f, "stop").unwrap();
    assert_eq!(read_switch_file(&f), (false, false));
    let _ = std::fs::remove_dir_all(&dir);
}
