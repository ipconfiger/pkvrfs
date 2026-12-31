#![allow(dead_code)]

mod api;
mod faults;
mod iam;
mod persist;
mod rdma_sim;
mod rustfs_rules;
mod store;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use crate::api::{router, AppState};
use crate::faults::FaultEngine;
use crate::iam::Auth;
use crate::store::MockStore;

pub const TEST_ACCESS_KEY: &str = "kvs3tier1";
pub const TEST_SECRET_KEY: &str = "kvs3tier1secret";

fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async_main());
}

async fn async_main() {
    let mut listen = "127.0.0.1:9100".to_string();
    let mut data_dir: Option<PathBuf> = None;
    let mut no_sigv4 = false;
    let mut access_key: Option<String> = None;
    let mut secret_key: Option<String> = None;
    let mut accounts_path: Option<PathBuf> = None;
    let mut strict_buckets = false;
    let mut read_permits: usize = 0;
    let mut region = "us-east-1".to_string();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    listen = v.clone();
                }
            }
            "--data-dir" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    data_dir = Some(PathBuf::from(v));
                }
            }
            "--no-sigv4" => {
                no_sigv4 = true;
            }
            "--access-key" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    access_key = Some(v.clone());
                }
            }
            "--secret-key" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    secret_key = Some(v.clone());
                }
            }
            "--accounts" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    accounts_path = Some(PathBuf::from(v));
                }
            }
            "--strict-buckets" => {
                strict_buckets = true;
            }
            "--read-permits" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    match v.parse::<usize>() {
                        Ok(n) => read_permits = n,
                        Err(_) => {
                            eprintln!("invalid --read-permits: {v}");
                            std::process::exit(78);
                        }
                    }
                }
            }
            "--region" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    region = v.clone();
                }
            }
            "--version" => {
                println!(
                    "mocks3 {} {}",
                    env!("CARGO_PKG_VERSION"),
                    env!("KVS3_BUILD_ID")
                );
                return;
            }
            "--build-id" => {
                println!("{}", env!("KVS3_BUILD_ID"));
                return;
            }
            "--help" | "-h" => {
                println!("mocks3 [--listen 127.0.0.1:9100] [--data-dir DIR] [--no-sigv4] [--access-key K] [--secret-key S] [--accounts FILE] [--strict-buckets] [--read-permits N] [--region R] [--version] [--build-id]");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let auth = match accounts_path {
        Some(path) => match Auth::load(&path) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("mocks3 accounts: {e}");
                std::process::exit(78);
            }
        },
        None => Auth::legacy(
            &access_key.unwrap_or_else(|| TEST_ACCESS_KEY.to_string()),
            &secret_key.unwrap_or_else(|| TEST_SECRET_KEY.to_string()),
        ),
    };
    let faults = Arc::new(FaultEngine::new());
    let store = Arc::new(MockStore::with_strict(data_dir, faults, strict_buckets));
    let state =
        Arc::new(AppState::with_auth(store, no_sigv4, auth, region).with_permits(read_permits));
    let app = router(state);
    let addr: SocketAddr = listen.parse().unwrap_or_else(|_| {
        eprintln!("invalid listen address: {listen}");
        std::process::exit(2);
    });
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bind mocks3");
    println!("mocks3 listening on {addr}");
    axum::serve(listener, app).await.expect("serve mocks3");
}
