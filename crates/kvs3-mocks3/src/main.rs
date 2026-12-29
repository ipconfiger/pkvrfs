#![allow(dead_code)]

mod api;
mod faults;
mod persist;
mod rustfs_rules;
mod store;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use kvs3_common::s3::sigv4::Credentials;

use crate::api::{router, AppState};
use crate::faults::FaultEngine;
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
    let mut access_key = TEST_ACCESS_KEY.to_string();
    let mut secret_key = TEST_SECRET_KEY.to_string();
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
                    access_key = v.clone();
                }
            }
            "--secret-key" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    secret_key = v.clone();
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
                println!("mocks3 [--listen 127.0.0.1:9100] [--data-dir DIR] [--no-sigv4] [--access-key K] [--secret-key S] [--region R] [--version] [--build-id]");
                return;
            }
            other => {
                eprintln!("unknown argument: {other}");
                std::process::exit(2);
            }
        }
        i += 1;
    }
    let faults = Arc::new(FaultEngine::new());
    let store = Arc::new(MockStore::new(data_dir, faults));
    let creds = Credentials {
        access_key_id: access_key,
        secret_access_key: secret_key,
        session_token: None,
    };
    let state = Arc::new(AppState::new(store, no_sigv4, creds, region));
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
