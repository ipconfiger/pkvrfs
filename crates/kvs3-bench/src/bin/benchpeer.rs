#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("benchpeer requires Linux (memfd/sendfile/MSG_TRUNC)");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    use kvs3_bench::bodies::BodyStore;
    use kvs3_bench::server::{run_accept, Shared};
    use std::io::Write;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use tokio::net::TcpListener;

    let mut listen = "127.0.0.1:0".to_string();
    let mut row_bytes: usize = 20 * 1024 * 1024;
    let mut workers: usize = 4;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                i += 1;
                if i < args.len() {
                    listen = args[i].clone();
                }
            }
            "--row-bytes" => {
                i += 1;
                if i < args.len() {
                    row_bytes = args[i].parse().unwrap_or(row_bytes);
                }
            }
            "--workers" => {
                i += 1;
                if i < args.len() {
                    workers = args[i].parse().unwrap_or(workers);
                }
            }
            "--help" | "-h" => {
                println!("usage: benchpeer [--listen ADDR] [--row-bytes N] [--workers N]");
                return;
            }
            other => {
                eprintln!("benchpeer: unknown argument {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    workers = workers.max(1);
    if row_bytes == 0 {
        eprintln!("benchpeer: --row-bytes must be > 0");
        std::process::exit(2);
    }
    let parsed: SocketAddr = match listen.parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("benchpeer: invalid --listen {listen}: {e}");
            std::process::exit(2);
        }
    };
    if !parsed.ip().is_loopback() {
        eprintln!("WARNING: 无鉴权，仅限测试网 / no auth, test network only ({listen})");
    }
    let bodies = match BodyStore::new(row_bytes, 16) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("benchpeer: failed to create memfd bodies: {e}");
            std::process::exit(1);
        }
    };
    let shared = Arc::new(Shared::new(bodies, workers));
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("benchpeer: runtime build failed: {e}");
            std::process::exit(1);
        }
    };
    rt.block_on(async move {
        let listener = match TcpListener::bind(parsed).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("benchpeer: bind {listen} failed: {e}");
                std::process::exit(1);
            }
        };
        let local = listener.local_addr().unwrap_or(parsed);
        println!("benchpeer listening on {local}");
        let _ = std::io::stdout().flush();
        if let Err(e) = run_accept(listener, shared).await {
            eprintln!("benchpeer: accept loop failed: {e}");
        }
    });
}
