mod audit;
mod compare;
mod drive;
mod gen_state;
mod keys;
mod record;
mod vs3;

fn usage() {
    println!(
        "kvs3-loadgen <command> [args]\n\
         commands:\n\
         \x20 gen-state --format v1 --objects N [--out FILE] [--seed S]\n\
         \x20 vs3 [--listen HOST:PORT] [--data-dir DIR] [--capacity N] [--present 0..N]\n\
         \x20 drive [--kvcat URL] [--s3 URL] [--instances N] [--duration-s S] [--scale K]\n\
         \x20 record [--upstream URL] [--listen HOST:PORT] [--out FILE] [--duration-s S]\n\
         \x20 compare --baseline A.json --candidate B.json [--out FILE]\n\
         \x20 audit [--s3 URL] [--meta-bucket B] [--bucket B] [--ns NS] [--window-s S]\n\
         \x20       [--access-key K] [--secret-key S] [--session-token T]  (or AWS_ACCESS_KEY_ID/AWS_SECRET_ACCESS_KEY)"
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        None | Some("--help") | Some("-h") => {
            usage();
            0
        }
        Some("gen-state") => gen_state::run_cli(&args[1..]),
        Some("vs3") => {
            let opts = match vs3::parse_cli(&args[1..]) {
                Ok(o) => o,
                Err(e) => {
                    eprintln!("vs3: {e}");
                    std::process::exit(2);
                }
            };
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("vs3: runtime: {e}");
                    std::process::exit(2);
                }
            };
            match rt.block_on(vs3::run(opts)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("vs3: {e}");
                    2
                }
            }
        }
        Some("drive") => drive::run_cli(&args[1..]),
        Some("record") => {
            let (upstream, listen, out, duration) = match record::parse_cli(&args[1..]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("record: {e}");
                    std::process::exit(2);
                }
            };
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("record: runtime: {e}");
                    std::process::exit(2);
                }
            };
            match rt.block_on(record::run(upstream, listen, out, duration)) {
                Ok(()) => 0,
                Err(e) => {
                    eprintln!("record: {e}");
                    2
                }
            }
        }
        Some("compare") => compare::run_cli(&args[1..]),
        Some("audit") => audit::run_cli(&args[1..]),
        Some(other) => {
            eprintln!("kvs3-loadgen: unknown command {other}");
            usage();
            2
        }
    };
    std::process::exit(code);
}
