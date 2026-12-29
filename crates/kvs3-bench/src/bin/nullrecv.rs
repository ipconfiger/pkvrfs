#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("nullrecv requires Linux (MSG_TRUNC)");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let mut target = String::new();
    let mut connections: usize = 64;
    let mut seconds: f64 = 5.0;
    let mut bucket = "kvs3-bench".to_string();
    let mut ns = "0000000000000000".to_string();
    let mut json = false;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--target" => {
                i += 1;
                if i < args.len() {
                    target = args[i].clone();
                }
            }
            "--connections" => {
                i += 1;
                if i < args.len() {
                    connections = args[i].parse().unwrap_or(connections);
                }
            }
            "--seconds" => {
                i += 1;
                if i < args.len() {
                    seconds = args[i].parse().unwrap_or(seconds);
                }
            }
            "--bucket" => {
                i += 1;
                if i < args.len() {
                    bucket = args[i].clone();
                }
            }
            "--ns" => {
                i += 1;
                if i < args.len() {
                    ns = args[i].clone();
                }
            }
            "--json" => json = true,
            "--help" | "-h" => {
                println!("usage: nullrecv --target HOST:PORT [--connections N] [--seconds S] [--bucket B] [--ns HEX16] [--json]");
                return;
            }
            other => {
                eprintln!("nullrecv: unknown argument {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if target.is_empty() {
        eprintln!("nullrecv: --target is required");
        std::process::exit(2);
    }
    connections = connections.max(1);
    let start = Instant::now();
    let deadline = start + Duration::from_secs_f64(seconds.max(0.05));
    let total = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::with_capacity(connections);
    for t in 0..connections {
        let target = target.clone();
        let bucket = bucket.clone();
        let ns = ns.clone();
        let total = total.clone();
        handles.push(std::thread::spawn(move || {
            let mut seq: u64 = 0;
            let mut stream: Option<TcpStream> = None;
            let mut dummy = vec![0u8; 64 * 1024];
            while Instant::now() < deadline {
                if stream.is_none() {
                    match TcpStream::connect(&target) {
                        Ok(s) => {
                            let _ = s.set_nodelay(true);
                            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                            let _ = s.set_write_timeout(Some(Duration::from_millis(2000)));
                            stream = Some(s);
                        }
                        Err(_) => break,
                    }
                }
                let s = stream.as_mut().unwrap();
                let mut digest_input = [0u8; 16];
                digest_input[..8].copy_from_slice(&(t as u64).to_be_bytes());
                digest_input[8..].copy_from_slice(&seq.to_be_bytes());
                seq = seq.wrapping_add(1);
                let digest = blake3::hash(&digest_input);
                let hex = digest.to_hex();
                let h = hex.as_str();
                let path = format!("/{bucket}/kv/{ns}/{}/{}/{}-g0.kv", &h[0..2], &h[2..4], h);
                let req = format!(
                    "GET {path} HTTP/1.1\r\nHost: {target}\r\nConnection: keep-alive\r\n\r\n"
                );
                if s.write_all(req.as_bytes()).is_err() {
                    stream = None;
                    continue;
                }
                // Read response headers.
                let mut buf: Vec<u8> = Vec::with_capacity(1024);
                let mut header_end = None;
                let mut tmp = [0u8; 1024];
                while header_end.is_none() {
                    match s.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos);
                            }
                            if buf.len() > 64 * 1024 {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let Some(pos) = header_end else {
                    stream = None;
                    continue;
                };
                let head = String::from_utf8_lossy(&buf[..pos]);
                let mut cl: u64 = 0;
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            cl = v.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let pre = buf.len() - (pos + 4);
                let pre_body = (pre as u64).min(cl);
                let mut remaining = cl - pre_body;
                if pre_body > 0 {
                    total.fetch_add(pre_body, Ordering::Relaxed);
                }
                let fd = std::os::fd::AsRawFd::as_raw_fd(s);
                while remaining > 0 {
                    let want = (remaining.min(dummy.len() as u64)).max(1) as usize;
                    // SAFETY: dummy is valid for want bytes; MSG_TRUNC discards data.
                    let n = unsafe {
                        libc::recv(
                            fd,
                            dummy.as_mut_ptr() as *mut libc::c_void,
                            want,
                            libc::MSG_TRUNC,
                        )
                    };
                    if n <= 0 {
                        break;
                    }
                    let k = (n as u64).min(remaining);
                    remaining -= k;
                    total.fetch_add(k, Ordering::Relaxed);
                }
                if remaining > 0 {
                    stream = None;
                }
            }
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let elapsed = start.elapsed().as_secs_f64();
    let bytes = total.load(Ordering::Relaxed);
    let thr = if elapsed > 0.0 {
        bytes as f64 / elapsed
    } else {
        0.0
    };
    let gb_s = thr / 1e9;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "target": target,
                "connections": connections,
                "seconds": elapsed,
                "bytes": bytes,
                "throughput_bytes_per_s": thr,
                "gb_s": gb_s,
            })
        );
    } else {
        println!(
            "nullrecv: {} conns, {:.2} s, {:.2} GB/s ({} bytes)",
            connections, elapsed, gb_s, bytes
        );
    }
}
