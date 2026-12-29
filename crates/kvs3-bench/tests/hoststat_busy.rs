#[cfg(target_os = "linux")]
#[test]
fn hoststat_busy_loop_cpu_error_within_2_percent() {
    let bin = env!("CARGO_BIN_EXE_hoststat");
    let out = std::process::Command::new(bin)
        .args(["selftest", "--seconds", "1.0"])
        .output()
        .expect("run hoststat selftest");
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(text.trim()).expect("json output");
    let err = v["metrics"]["cpu_error"]["value"]
        .as_f64()
        .expect("cpu_error");
    assert!(err <= 0.02, "busy loop CPU error too high: {err} ({text})");
    assert_eq!(v["asserts"][0]["pass"], serde_json::json!(true));
    assert!(
        out.status.success(),
        "selftest exit status: {:?}",
        out.status
    );
}
