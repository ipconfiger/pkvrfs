#[cfg(target_os = "linux")]
#[test]
fn nullrecv_selfcheck_against_benchpeer() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let benchpeer = env!("CARGO_BIN_EXE_benchpeer");
    let nullrecv = env!("CARGO_BIN_EXE_nullrecv");
    let mut peer = Command::new(benchpeer)
        .args([
            "--listen",
            "127.0.0.1:0",
            "--row-bytes",
            "65536",
            "--workers",
            "2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn benchpeer");
    let stdout = peer.stdout.take().expect("peer stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut addr = None;
    while Instant::now() < deadline {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(pos) = line.find("listening on ") {
            let tok = line[pos + "listening on ".len()..]
                .split_whitespace()
                .next()
                .unwrap_or("");
            if tok.contains(':') {
                addr = Some(tok.to_string());
                break;
            }
        }
    }
    let addr = match addr {
        Some(a) => a,
        None => {
            let _ = peer.kill();
            panic!("benchpeer did not print listening address: {line}");
        }
    };
    let out = Command::new(nullrecv)
        .args([
            "--target",
            &addr,
            "--connections",
            "2",
            "--seconds",
            "0.3",
            "--json",
        ])
        .output()
        .expect("run nullrecv");
    let _ = peer.kill();
    let _ = peer.wait();
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(text.trim()).expect("nullrecv json");
    assert!(v["bytes"].as_u64().unwrap_or(0) > 0, "no bytes: {text}");
    assert!(
        v["throughput_bytes_per_s"].as_f64().unwrap_or(0.0) > 0.0,
        "zero throughput: {text}"
    );
}
