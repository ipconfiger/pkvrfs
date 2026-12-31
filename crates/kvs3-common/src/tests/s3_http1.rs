use super::*;
use crate::s3::UploadPartRdmaResult;
use std::sync::atomic::AtomicUsize;
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[test]
fn url_parsing() {
    assert_eq!(
        parse_url("http://127.0.0.1:9100/b/k?x=1").unwrap(),
        ("127.0.0.1:9100".into(), "/b/k".into(), "x=1".into())
    );
    assert_eq!(
        parse_url("http://host").unwrap(),
        ("host".into(), "/".into(), "".into())
    );
    assert!(matches!(
        parse_url("https://h/"),
        Err(HttpError::HttpsUnsupported)
    ));
    assert!(matches!(
        parse_url("ftp://h/"),
        Err(HttpError::InvalidUrl(_))
    ));
    assert!(matches!(
        parse_url("http:///x"),
        Err(HttpError::InvalidUrl(_))
    ));
}

#[test]
fn error_conversion() {
    assert_eq!(http_err_to_store(HttpError::Chunked), StoreError::Chunked);
    assert_eq!(
        http_err_to_store(HttpError::MissingContentLength),
        StoreError::MissingContentLength
    );
    assert_eq!(
        http_err_to_store(HttpError::ShortBody {
            expected: 2,
            got: 1
        }),
        StoreError::ShortBody {
            expected: 2,
            got: 1
        }
    );
    assert!(matches!(
        http_err_to_store(HttpError::Parse("x".into())),
        StoreError::Parse(_)
    ));
    assert!(matches!(
        http_err_to_store(HttpError::InvalidUrl("x".into())),
        StoreError::Http(_)
    ));
    assert_eq!(xml_escape("a<b>&c"), "a&lt;b&gt;&amp;c");
}

async fn spawn_server(responses: Vec<Vec<u8>>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = count.clone();
    tokio::spawn(async move {
        // One connection, serve all responses sequentially until exhausted.
        if let Ok((mut stream, _)) = listener.accept().await {
            for resp in responses {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                c2.fetch_add(1, Ordering::SeqCst);
                stream.write_all(&resp).await.unwrap();
            }
        }
    });
    (format!("http://{addr}"), count)
}

#[tokio::test]
async fn get_keepalive_and_head() {
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nX-Test: Ab\r\n\r\nhello".to_vec();
    let resp_head = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n".to_vec();
    let (url, count) = spawn_server(vec![resp, resp_head]).await;
    let client = HttpClient::default();
    let mut headers = BTreeMap::new();
    headers.insert("x-a".into(), "b".into());
    let r = client
        .request("GET", &format!("{url}/x?q=1"), &headers, None)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"hello");
    assert_eq!(r.headers.get("x-test").unwrap(), "Ab");
    let r2 = client
        .request("HEAD", &format!("{url}/x"), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(r2.status, 200);
    assert!(r2.body.is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn stale_pooled_connection_retries_fresh() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = count.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let n = c2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
                let _ = stream.write_all(resp).await;
                if n == 0 {
                    // Close right after the response without a Connection header.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            });
        }
    });
    let client = HttpClient::default();
    let r1 = client
        .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(r1.body, b"hello");
    // Wait for the server side of the pooled connection to close it.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let r2 = client
        .request("GET", &format!("http://{addr}/y"), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(r2.body, b"hello");
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn chunked_and_missing_length_errors() {
    let chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n".to_vec();
    let (url, _) = spawn_server(vec![chunked]).await;
    let client = HttpClient::default();
    assert_eq!(
        client
            .request("GET", &format!("{url}/x"), &BTreeMap::new(), None)
            .await
            .unwrap_err(),
        HttpError::Chunked
    );

    let no_len = b"HTTP/1.1 200 OK\r\n\r\nhello".to_vec();
    let (url, _) = spawn_server(vec![no_len]).await;
    let client = HttpClient::default();
    assert_eq!(
        client
            .request("GET", &format!("{url}/x"), &BTreeMap::new(), None)
            .await
            .unwrap_err(),
        HttpError::MissingContentLength
    );
}

#[tokio::test]
async fn short_body_and_dead_server() {
    let short = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhell".to_vec();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(&short).await;
        }
    });
    let client = HttpClient::default();
    let err = client
        .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        HttpError::ShortBody {
            expected: 10,
            got: 4
        }
    );
    // Connection refused on unused port.
    let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = l2.local_addr().unwrap();
    drop(l2);
    let err = client
        .request("GET", &format!("http://{addr2}/x"), &BTreeMap::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Connect(_)));
}

#[tokio::test]
async fn post_with_body_and_no_content_length_response() {
    let resp = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::<u8>::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            seen2.lock().await.extend_from_slice(&buf[..n]);
            // read remaining body based on content-length
            let text = String::from_utf8_lossy(&buf[..n]).to_string();
            if let Some(cl) = text
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: "))
            {
                let cl: usize = cl.trim().parse().unwrap_or(0);
                let body_start = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(n);
                let have = n - body_start;
                if have < cl {
                    let mut rest = vec![0u8; cl - have];
                    let _ = stream.read_exact(&mut rest).await;
                    seen2.lock().await.extend_from_slice(&rest);
                }
            }
            stream.write_all(&resp).await.unwrap();
        }
    });
    let client = HttpClient::default();
    let r = client
        .request(
            "POST",
            &format!("http://{addr}/x"),
            &BTreeMap::new(),
            Some(b"abc"),
        )
        .await
        .unwrap();
    assert_eq!(r.status, 204);
    let seen_text = String::from_utf8_lossy(&seen.lock().await).to_string();
    assert!(seen_text.contains("Content-Length: 3"));
    assert!(seen_text.ends_with("abc"));
}

#[tokio::test]
async fn s3_store_error_paths_and_xml_parse() {
    // Response list + 404 + delete XML in sequence on one server connection; use separate clients/servers.
    let list_body = b"<ListBucketResult><Contents><Key>kv/a</Key><Size>3</Size><ETag>\"e\"</ETag></Contents><NextContinuationToken>t</NextContinuationToken></ListBucketResult>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
        list_body.len(),
        String::from_utf8_lossy(list_body)
    )
    .into_bytes();
    let (url, _) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url.trim_end_matches('/').to_string(), url.clone()],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    let r = store
        .list("b", Some("kv/"), Some(10), Some("tok"))
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.keys[0].key, "kv/a");
    assert_eq!(r.keys[0].size, 3);
    assert_eq!(r.keys[0].etag, "e");
    assert_eq!(r.next_token.as_deref(), Some("t"));

    // Non-200 list returns status only.
    let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
    let (url, _) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    let r = store.list("b", None, None, None).await.unwrap();
    assert_eq!(r.status, 404);

    // Bad XML gives parse error.
    let body = b"<not-xml";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        String::from_utf8_lossy(body)
    )
    .into_bytes();
    let (url, _) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    assert!(matches!(
        store.list("b", None, None, None).await,
        Err(StoreError::Parse(_))
    ));

    // DeleteObjects 200 with deleted key.
    let body = b"<DeleteResult><Deleted><Key>kv/a</Key></Deleted></DeleteResult>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        String::from_utf8_lossy(body)
    )
    .into_bytes();
    let (url, _) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    let d = store.delete_objects("b", &["kv/a".into()]).await.unwrap();
    assert_eq!(d.deleted, vec!["kv/a".to_string()]);

    // Put returns etag.
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: \"abc\"\r\n\r\n".to_vec();
    let (url, _) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    let mut meta = BTreeMap::new();
    meta.insert("kv-ns".into(), "n".into());
    meta.insert("x-amz-meta-other".into(), "o".into());
    let p = store.put("b", "kv/a", b"data", &meta).await.unwrap();
    assert_eq!(p.status, 200);
    assert_eq!(p.etag.as_deref(), Some("\"abc\""));

    // Get + head.
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd".to_vec();
    let (url, count) = spawn_server(vec![resp]).await;
    let store = S3Store::new(
        vec![url],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    let g = store.get("b", "kv/a").await.unwrap();
    assert_eq!(g.body, b"abcd");
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let store = S3Store::new(
        vec!["http://127.0.0.1:1".into()],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
    );
    assert!(matches!(
        store.get("b", "kv/a").await,
        Err(StoreError::Http(_))
    ));
}
#[test]
fn delete_result_element_order_parsing() {
    // RustFS legacy order: Error has Code before Key; Deleted has
    // DeleteMarker/DeleteMarkerVersionId before Key.
    let rustfs = br#"<DeleteResult><Error><Code>AccessDenied</Code><Key>kv/b</Key></Error><Deleted><DeleteMarker>true</DeleteMarker><DeleteMarkerVersionId>1</DeleteMarkerVersionId><Key>kv/a</Key></Deleted></DeleteResult>"#;
    let mut deleted = Vec::new();
    let mut errors = Vec::new();
    parse_delete_result(rustfs, &mut deleted, &mut errors);
    assert_eq!(deleted, vec!["kv/a".to_string()]);
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].key, "kv/b");
    assert_eq!(errors[0].code, "AccessDenied");
    // AWS order: Key before Code.
    let aws = br#"<DeleteResult><Deleted><Key>k1</Key></Deleted><Error><Key>k2</Key><Code>NoSuchKey</Code></Error></DeleteResult>"#;
    deleted.clear();
    errors.clear();
    parse_delete_result(aws, &mut deleted, &mut errors);
    assert_eq!(deleted, vec!["k1".to_string()]);
    assert_eq!(errors[0].key, "k2");
    assert_eq!(errors[0].code, "NoSuchKey");
    // Namespaced XML tags.
    let ns_xml = br#"<s3:DeleteResult xmlns:s3="http://s3.amazonaws.com/doc/2006-03-01/"><s3:Deleted><s3:Key>a&lt;b</s3:Key></s3:Deleted></s3:DeleteResult>"#;
    deleted.clear();
    errors.clear();
    parse_delete_result(ns_xml, &mut deleted, &mut errors);
    assert_eq!(deleted, vec!["a<b".to_string()]);
    assert!(errors.is_empty());
}

#[test]
fn retry_conditions_and_config() {
    assert!(retryable_stale_error(&HttpError::Io("reset".into())));
    assert!(retryable_stale_error(&HttpError::ShortBody {
        expected: 0,
        got: 0
    }));
    assert!(!retryable_stale_error(&HttpError::LengthMismatch {
        expected: 4,
        got: 5
    }));
    assert!(!retryable_stale_error(&HttpError::VerifyHeader(
        "xxh3".into()
    )));
    assert!(!retryable_stale_error(&HttpError::Chunked));
    assert!(!retryable_stale_error(&HttpError::Timeout("x".into())));
    let cfg = HttpConfig::default();
    assert_eq!(cfg.max_idle_per_host, 8);
    assert!(cfg.keepalive);
    assert!(cfg.read_timeout > Duration::from_secs(0));
    let client = HttpClient::new(3);
    assert_eq!(client.config().max_idle_per_host, 3);
}

#[tokio::test]
async fn read_timeout_returns_timeout_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            // Hold the connection open without sending a response.
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(stream);
        }
    });
    let cfg = HttpConfig {
        read_timeout: Duration::from_millis(50),
        ..HttpConfig::default()
    };
    let client = HttpClient::with_config(cfg);
    let err = client
        .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Timeout(_)), "{err:?}");
    // S3Store also maps the read timeout into StoreError::Timeout.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            tokio::time::sleep(Duration::from_secs(2)).await;
            drop(stream);
        }
    });
    let cfg = HttpConfig {
        read_timeout: Duration::from_millis(50),
        total_timeout: Some(Duration::from_millis(80)),
        ..HttpConfig::default()
    };
    let store = S3Store::with_http_config(
        vec![format!("http://{addr}")],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "AK".into(),
            secret_access_key: "SK".into(),
            session_token: None,
        },
        cfg,
    );
    let err = store.list("b", None, None, None).await.unwrap_err();
    assert!(matches!(err, StoreError::Timeout(_)), "{err:?}");
    assert_eq!(store.http_config().max_idle_per_host, 8);
}

#[cfg(unix)]
#[tokio::test]
async fn tcp_keepalive_socket_options() {
    use std::os::unix::io::AsRawFd;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = listener.accept().await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    });
    let stream = TcpStream::connect(addr).await.unwrap();
    let mut cfg = HttpConfig {
        keepalive_idle: Duration::from_secs(42),
        keepalive_interval: Duration::from_secs(7),
        keepalive_count: 5,
        ..HttpConfig::default()
    };
    apply_tcp_keepalive(&stream, &cfg);
    let fd = stream.as_raw_fd();
    let get = |level: libc::c_int, opt: libc::c_int| -> libc::c_int {
        let mut v: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        unsafe {
            libc::getsockopt(
                fd,
                level,
                opt,
                &mut v as *mut _ as *mut libc::c_void,
                &mut len,
            );
        }
        v
    };
    assert_eq!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 1);
    assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE), 42);
    assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL), 7);
    assert_eq!(get(libc::IPPROTO_TCP, libc::TCP_KEEPCNT), 5);
    cfg.keepalive = false;
    apply_tcp_keepalive(&stream, &cfg);
    assert_eq!(get(libc::SOL_SOCKET, libc::SO_KEEPALIVE), 0);
}

#[tokio::test]
async fn request_into_stale_pool_retries_fresh_and_headers_verified() {
    let h = b"abc".to_vec();
    let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&h));
    let xxh_for_resp = xxh.clone();
    let make_resp = move || {
        format!(
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh_for_resp}\r\n\r\nabc"
            )
            .into_bytes()
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = count.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let n = c2.fetch_add(1, Ordering::SeqCst);
            let resp = make_resp();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let _ = stream.write_all(&resp).await;
                if n == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            });
        }
    });
    let client = HttpClient::default();
    let spec = GetSpec {
        expected_len: 3,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst = [0u8; 3];
    let r = client
        .request_into(
            "GET",
            &format!("http://{addr}/a"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst,
        )
        .await
        .unwrap();
    assert_eq!(r.xxh3, xxh);
    assert_eq!(&dst, b"abc");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut dst2 = [0u8; 3];
    let r2 = client
        .request_into(
            "GET",
            &format!("http://{addr}/b"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst2,
        )
        .await
        .unwrap();
    assert_eq!(r2.status, 200);
    assert_eq!(count.load(Ordering::SeqCst), 2);
    // A real length mismatch must not be retried on a fresh connection.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mismatches = Arc::new(AtomicUsize::new(0));
    let m2 = mismatches.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            m2.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
                .await;
        }
    });
    let mut dst3 = [0u8; 3];
    let err = client
        .request_into(
            "GET",
            &format!("http://{addr}/c"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst3,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::LengthMismatch { .. }));
    assert_eq!(mismatches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn response_body_limit_chunked_read_and_parts_request() {
    // Oversized Content-Length is rejected before allocation.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let too_big = MAX_RESPONSE_BODY + 1;
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {too_big}\r\n\r\n");
            let _ = stream.write_all(resp.as_bytes()).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let client = HttpClient::default();
    let err = client
        .request("GET", &format!("http://{addr}/big"), &BTreeMap::new(), None)
        .await
        .unwrap_err();
    assert_eq!(err, HttpError::TooLarge(too_big));
    assert!(matches!(http_err_to_store(err), StoreError::TooLarge(_)));

    // Large body read directly into the final Vec slice (no 64 KiB temp).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body_len = 200 * 1024;
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {body_len}\r\n\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            // Write in several chunks to force multiple reads.
            for chunk in 0..4 {
                let data = vec![chunk as u8; body_len / 4];
                let _ = stream.write_all(&data).await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    let resp = client
        .request(
            "GET",
            &format!("http://{addr}/large"),
            &BTreeMap::new(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body.len(), body_len);
    assert_eq!(resp.body[0], 0);
    assert_eq!(resp.body[body_len - 1], 3);

    // Zero-parse request_into_parts with lowercase headers.
    let h = b"xyz".to_vec();
    let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&h));
    let xxh_srv = xxh.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let authority = format!("{addr}");
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            assert!(req.starts_with("GET /bucket/key?x=1 HTTP/1.1\r\n"), "{req}");
            assert!(req.contains("Host: 127.0.0.1:"), "{req}");
            let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh_srv}\r\n\r\nxyz"
                );
            let _ = stream.write_all(resp.as_bytes()).await;
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    });
    let spec = GetSpec {
        expected_len: 3,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst = [0u8; 3];
    let r = client
        .request_into_parts(
            "GET",
            &authority,
            "/bucket/key",
            "x=1",
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst,
        )
        .await
        .unwrap();
    assert_eq!(&dst, b"xyz");
    assert_eq!(r.xxh3, xxh);
}

#[tokio::test]
async fn response_header_view_mac_positive_negative_and_trim() {
    use crate::xxh3::{kv_mac_hex_with_key, kv_mac_key_from_secret};
    let body = b"abc".to_vec();
    let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&body));
    let derived = kv_mac_key_from_secret(b"secret");
    let mac = kv_mac_hex_with_key(&derived, "ns", "k", &xxh);
    let spec = GetSpec {
        expected_len: 3,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: Some(derived),
    };
    let mut resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nX-Amz-Meta-Kv-Ns: wrong\r\nx-amz-meta-kv-ns:   ns  \r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac: {mac}\r\nConnection: keep-alive\r\n\r\nabc"
        );
    let (url, _) = spawn_server(vec![resp.clone().into_bytes()]).await;
    let client = HttpClient::default();
    let mut dst = [0u8; 3];
    let r = client
        .request_into(
            "GET",
            &format!("{url}/x"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst,
        )
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.bytes_read, 3);
    assert_eq!(r.xxh3, xxh);
    assert_eq!(&dst, b"abc");
    // Fast 200 path does not build a response header map.
    assert!(r.headers.is_empty());

    // Wrong MAC is rejected even when the xxh3 header is valid.
    resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac: {}\r\n\r\nabc",
            "0".repeat(64)
        );
    let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
    let mut dst2 = [0u8; 3];
    let err = client
        .request_into(
            "GET",
            &format!("{url}/x"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut dst2,
        )
        .await
        .unwrap_err();
    assert_eq!(err, HttpError::VerifyHeader("mac".into()));

    // Missing MAC with a configured key is rejected.
    let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n\r\nabc"
        );
    let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
    let err = client
        .request_into(
            "GET",
            &format!("{url}/x"),
            &BTreeMap::new(),
            None,
            &spec,
            &mut [0u8; 3],
        )
        .await
        .unwrap_err();
    assert_eq!(err, HttpError::VerifyHeader("mac".into()));

    // Empty provided MAC is rejected when MAC checking is disabled.
    let no_mac_spec = GetSpec {
        expected_len: 3,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nx-amz-meta-kv-mac:   \r\n\r\nabc"
        );
    let (url, _) = spawn_server(vec![resp.into_bytes()]).await;
    let err = client
        .request_into(
            "GET",
            &format!("{url}/x"),
            &BTreeMap::new(),
            None,
            &no_mac_spec,
            &mut [0u8; 3],
        )
        .await
        .unwrap_err();
    assert_eq!(err, HttpError::VerifyHeader("mac".into()));

    // Non-200 keeps the bounded error body and header map behavior.
    let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 5\r\nX-Err: y\r\n\r\nnope!".to_vec();
    let (url, _) = spawn_server(vec![resp]).await;
    let r = client
        .request_into(
            "GET",
            &format!("{url}/x"),
            &BTreeMap::new(),
            None,
            &no_mac_spec,
            &mut [0u8; 3],
        )
        .await
        .unwrap();
    assert_eq!(r.status, 404);
    assert_eq!(r.error_body, b"nope!");
    assert_eq!(r.headers.get("x-err").map(|s| s.as_str()), Some("y"));
}

#[tokio::test]
async fn request_into_connection_close_is_not_pooled() {
    let body = b"abc".to_vec();
    let xxh = format!("{:016x}", xxhash_rust::xxh3::xxh3_64(&body));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            c2.fetch_add(1, Ordering::SeqCst);
            let xxh = xxh.clone();
            tokio::spawn(async move {
                loop {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n\r\nabc"
                        );
                    if stream.write_all(resp.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    let client = HttpClient::default();
    let spec = GetSpec {
        expected_len: 3,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst = [0u8; 3];
    for _ in 0..2 {
        let r = client
            .request_into(
                "GET",
                &format!("http://{addr}/x"),
                &BTreeMap::new(),
                None,
                &spec,
                &mut dst,
            )
            .await
            .unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(&dst, b"abc");
    }
    assert_eq!(conns.load(Ordering::SeqCst), 2);
}
#[test]
fn signing_key_cache_reuses_current_date_and_rebuilds_on_rollover() {
    let store = S3Store::new(
        vec!["http://127.0.0.1:1".into()],
        "b",
        "us-east-1",
        Credentials {
            access_key_id: "ak".into(),
            secret_access_key: "sk".into(),
            session_token: None,
        },
    );
    let k1 = store.cached_sign_key("20261223", "s3", "sk");
    let expected = sigv4::signing_key_array("sk", "20261223", "us-east-1", "s3");
    assert_eq!(k1, expected);
    // Same date returns the cached key; a different date derives a new one.
    let k2 = store.cached_sign_key("20261223", "s3", "sk");
    assert_eq!(k1, k2);
    let k3 = store.cached_sign_key("20261224", "s3", "sk");
    assert_ne!(k1, k3);
    assert_eq!(
        k3,
        sigv4::signing_key_array("sk", "20261224", "us-east-1", "s3")
    );
    let guard = store.sign_key_cache.lock().unwrap();
    assert_eq!(guard.as_ref().map(|(d, _)| d.as_str()), Some("20261224"));
}

async fn spawn_capture_server(responses: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<Vec<u8>>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    tokio::spawn(async move {
        let mut idx = 0usize;
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            loop {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut need: Option<usize> = None;
                loop {
                    let n = match stream.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&tmp[..n]);
                    if need.is_none() {
                        if let Some(pos) = find_header_end(&buf) {
                            let head = String::from_utf8_lossy(&buf[..pos]);
                            let cl = head
                                .lines()
                                .find_map(|l| {
                                    let lower = l.to_ascii_lowercase();
                                    lower
                                        .split_once(':')
                                        .filter(|(k, _)| k.trim() == "content-length")
                                        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            need = Some(pos + 4 + cl);
                        }
                    }
                    if let Some(total) = need {
                        if buf.len() >= total {
                            break;
                        }
                    }
                }
                if buf.is_empty() || need.is_none() {
                    break;
                }
                seen2.lock().await.push(buf);
                if idx >= responses.len() {
                    break;
                }
                let resp = responses[idx].clone();
                idx += 1;
                if stream.write_all(&resp).await.is_err() {
                    break;
                }
                let text = String::from_utf8_lossy(&resp).to_ascii_lowercase();
                if text.contains("connection: close") {
                    break;
                }
            }
        }
    });
    (format!("http://{addr}"), seen)
}

fn split_request(raw: &[u8]) -> (String, String, String, BTreeMap<String, String>, Vec<u8>) {
    let head_end = find_header_end(raw).map(|p| p + 4).unwrap_or(raw.len());
    let text = String::from_utf8_lossy(&raw[..head_end]);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("");
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target.to_string(), String::new()),
    };
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let body = raw[head_end.min(raw.len())..].to_vec();
    (method, path, query, headers, body)
}

fn creds() -> Credentials {
    Credentials {
        access_key_id: "AK".into(),
        secret_access_key: "SK".into(),
        session_token: None,
    }
}

fn multipart_store(url: String) -> S3Store {
    S3Store::new(vec![url], "b", "us-east-1", creds())
}

#[tokio::test]
async fn multipart_create_signs_query_meta_and_parses_upload_id() {
    let xml = b"<InitiateMultipartUploadResult><UploadId> up-1 </UploadId></InitiateMultipartUploadResult>";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
        xml.len(),
        String::from_utf8_lossy(xml)
    )
    .into_bytes();
    let (url, seen) = spawn_capture_server(vec![resp]).await;
    let store = multipart_store(url);
    let mut meta = BTreeMap::new();
    meta.insert("kv-ns".to_string(), "ns".to_string());
    meta.insert("x-amz-meta-kv-key".to_string(), "k".to_string());
    let r = store.create_multipart("b", "kv/a", &meta).await.unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.upload_id.as_deref(), Some("up-1"));
    let raw = seen.lock().await[0].clone();
    let (method, path, query, headers, body) = split_request(&raw);
    assert_eq!(method, "POST");
    assert_eq!(path, "/b/kv/a");
    assert_eq!(query, "uploads=");
    assert!(body.is_empty());
    assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
    assert_eq!(
        headers.get("x-amz-meta-kv-ns").map(String::as_str),
        Some("ns")
    );
    assert_eq!(
        headers.get("x-amz-meta-kv-key").map(String::as_str),
        Some("k")
    );
    let parsed = sigv4::verify_request(
        &method,
        &path,
        &query,
        &headers,
        &body,
        &creds(),
        "us-east-1",
        sigv4::epoch_now(),
        300,
    )
    .expect("create signature");
    assert!(parsed
        .signed_headers
        .iter()
        .any(|h| h == "x-amz-meta-kv-ns"));

    // Non-200 -> status preserved, no upload id; malformed XML -> None.
    let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    let r = multipart_store(url)
        .create_multipart("b", "kv/a", &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(r.status, 404);
    assert!(r.upload_id.is_none());
    let body = b"<not-xml";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        String::from_utf8_lossy(body)
    )
    .into_bytes();
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    let r = multipart_store(url)
        .create_multipart("b", "kv/a", &BTreeMap::new())
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(r.upload_id.is_none());
    assert_eq!(parse_upload_id(b"<a><UploadId></UploadId></a>"), None);
    assert_eq!(
        parse_upload_id(b"<a><UploadId>u&amp;1</UploadId></a>").as_deref(),
        Some("u&1")
    );
}

fn rdma_part_resp(extra: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{extra}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

#[tokio::test]
async fn upload_part_rdma_success_signs_query_and_rdma_headers() {
    let resp = rdma_part_resp(
        "ETag: \"etag-1\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
        "",
    );
    let (url, seen) = spawn_capture_server(vec![resp]).await;
    let store = multipart_store(url);
    let rdma = RdmaHeaders {
        agent: "sim".into(),
        metadata: "bWQ=".into(),
        buffer: "dram:0:0x1000:64".into(),
    };
    let r = store
        .upload_part_rdma("b", "kv/a", "up/1", 1, &rdma, 64)
        .await
        .unwrap();
    assert_eq!(
        r,
        UploadPartRdmaResult::RdmaPartOk {
            etag: "\"etag-1\"".into()
        }
    );
    let raw = seen.lock().await[0].clone();
    let (method, path, query, headers, body) = split_request(&raw);
    assert_eq!(method, "PUT");
    assert_eq!(path, "/b/kv/a");
    // Canonical query order and URI encoding of uploadId.
    assert_eq!(query, "partNumber=1&uploadId=up%2F1");
    assert!(body.is_empty());
    assert_eq!(headers.get("content-length").map(String::as_str), Some("0"));
    assert_eq!(
        headers.get("x-rustfs-nixl-agent").map(String::as_str),
        Some("sim")
    );
    assert_eq!(
        headers.get("x-rustfs-nixl-metadata").map(String::as_str),
        Some("bWQ=")
    );
    assert_eq!(
        headers.get("x-rustfs-nixl-buffer").map(String::as_str),
        Some("dram:0:0x1000:64")
    );
    let parsed = sigv4::verify_request(
        &method,
        &path,
        &query,
        &headers,
        &body,
        &creds(),
        "us-east-1",
        sigv4::epoch_now(),
        300,
    )
    .expect("upload part signature");
    for h in [
        "x-rustfs-nixl-agent",
        "x-rustfs-nixl-metadata",
        "x-rustfs-nixl-buffer",
    ] {
        assert!(parsed.signed_headers.iter().any(|s| s == h), "{h}");
    }
}

#[tokio::test]
async fn upload_part_rdma_declines_and_uncertain_classification() {
    let rdma = RdmaHeaders {
        agent: "sim".into(),
        metadata: "bWQ=".into(),
        buffer: "dram:0:0x1000:64".into(),
    };
    // Declined: missing reply header, reply 501, bytes mismatch, missing
    // ETag, non-empty body, HTTP 4xx.
    let declined: Vec<(Vec<u8>, u16)> = vec![
        (
            rdma_part_resp("ETag: \"e\"\r\nx-amz-rdma-bytes-transferred: 64", ""),
            200,
        ),
        (
            rdma_part_resp(
                "ETag: \"e\"\r\nx-amz-rdma-reply: 501\r\nx-amz-rdma-bytes-transferred: 64",
                "",
            ),
            200,
        ),
        (
            rdma_part_resp(
                "ETag: \"e\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 63",
                "",
            ),
            200,
        ),
        (
            rdma_part_resp(
                "x-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
                "",
            ),
            200,
        ),
        (
            rdma_part_resp(
                "ETag: \"e\"\r\nx-amz-rdma-reply: 200\r\nx-amz-rdma-bytes-transferred: 64",
                "x",
            ),
            200,
        ),
        (
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n".to_vec(),
            400,
        ),
    ];
    for (resp, status) in declined {
        let (url, _seen) = spawn_capture_server(vec![resp]).await;
        let r = multipart_store(url)
            .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
            .await
            .unwrap();
        assert_eq!(r, UploadPartRdmaResult::Declined { status });
    }
    // Zero expected length accepts an omitted or zero bytes header.
    let resp = rdma_part_resp("ETag: \"e\"\r\nx-amz-rdma-reply: 200", "");
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    let r = multipart_store(url)
        .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 0)
        .await
        .unwrap();
    assert_eq!(
        r,
        UploadPartRdmaResult::RdmaPartOk {
            etag: "\"e\"".into()
        }
    );
    // Uncertain: HTTP 5xx.
    let resp = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec();
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    let r = multipart_store(url)
        .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
        .await
        .unwrap();
    assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
    // Uncertain: missing Content-Length / incomplete response.
    let resp = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    let r = multipart_store(url)
        .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
        .await
        .unwrap();
    assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
    // Uncertain: connection refused.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let r = multipart_store(format!("http://{addr}"))
        .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
        .await
        .unwrap();
    assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
    // Uncertain: total request timeout.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
    let store = S3Store::with_http_config(
        vec![format!("http://{addr}")],
        "b",
        "us-east-1",
        creds(),
        HttpConfig {
            total_timeout: Some(Duration::from_millis(40)),
            ..HttpConfig::default()
        },
    );
    let r = store
        .upload_part_rdma("b", "kv/a", "u", 1, &rdma, 64)
        .await
        .unwrap();
    assert!(matches!(r, UploadPartRdmaResult::Uncertain { .. }));
    // No endpoint is a hard error.
    let empty = S3Store::new(Vec::<String>::new(), "b", "us-east-1", creds());
    assert!(matches!(
        empty.upload_part_rdma("b", "k", "u", 1, &rdma, 1).await,
        Err(StoreError::Http(_))
    ));
}

#[tokio::test]
async fn multipart_complete_and_abort_preserve_xml_and_query() {
    let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok".to_vec();
    let (url, seen) = spawn_capture_server(vec![resp]).await;
    let store = multipart_store(url);
    let parts = vec![(1u32, "\"e&<1>\"".to_string())];
    let status = store
        .complete_multipart("b", "kv/a", "up/1", &parts)
        .await
        .unwrap();
    assert_eq!(status, 200);
    let raw = seen.lock().await[0].clone();
    let (method, path, query, headers, body) = split_request(&raw);
    assert_eq!(method, "POST");
    assert_eq!(path, "/b/kv/a");
    assert_eq!(query, "uploadId=up%2F1");
    assert_eq!(
        headers.get("content-type").map(String::as_str),
        Some("application/xml")
    );
    let xml = String::from_utf8(body).unwrap();
    assert_eq!(
            xml,
            "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber><ETag>\"e&amp;&lt;1&gt;\"</ETag></Part></CompleteMultipartUpload>"
        );
    let parsed = sigv4::verify_request(
        "POST",
        &path,
        &query,
        &headers,
        xml.as_bytes(),
        &creds(),
        "us-east-1",
        sigv4::epoch_now(),
        300,
    )
    .expect("complete signature");
    assert!(parsed.signed_headers.iter().any(|h| h == "content-type"));

    // Non-200 complete status is returned to the caller.
    let resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec();
    let (url, _seen) = spawn_capture_server(vec![resp]).await;
    assert_eq!(
        multipart_store(url)
            .complete_multipart("b", "k", "u", &parts)
            .await
            .unwrap(),
        404
    );

    // Abort sends DELETE with uploadId and returns the status.
    let resp = b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n".to_vec();
    let (url, seen) = spawn_capture_server(vec![resp]).await;
    let status = multipart_store(url)
        .abort_multipart("b", "kv/a", "up/1")
        .await
        .unwrap();
    assert_eq!(status, 204);
    let raw = seen.lock().await[0].clone();
    let (method, path, query, _headers, _body) = split_request(&raw);
    assert_eq!(method, "DELETE");
    assert_eq!(path, "/b/kv/a");
    assert_eq!(query, "uploadId=up%2F1");
    // Abort errors propagate for best-effort callers to ignore.
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    assert!(multipart_store(format!("http://{addr}"))
        .abort_multipart("b", "k", "u")
        .await
        .is_err());
}

fn range_store(url: String) -> S3Store {
    S3Store::with_http_config(
        vec![url],
        "b",
        "us-east-1",
        creds(),
        HttpConfig {
            read_timeout: Duration::from_secs(2),
            ..HttpConfig::default()
        },
    )
}

fn resp_206(start: u64, end: u64, total: u64, body: &[u8]) -> Vec<u8> {
    let mut v = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\n\r\n",
            body.len()
        )
        .into_bytes();
    v.extend_from_slice(body);
    v
}

fn resp_200(body: &[u8]) -> Vec<u8> {
    let mut v = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
    v.extend_from_slice(body);
    v
}

async fn one_shot_server(resp: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(&resp).await;
            drop(stream);
        }
    });
    format!("http://{addr}")
}

fn hex_xxh3(data: &[u8]) -> String {
    format!("{:016x}", xxhash_rust::xxh3::xxh3_64(data))
}

#[tokio::test]
async fn range_206_streams_rows_gaps_signs_range_and_reuses_connection() {
    let body = b"23456789ABCD";
    let (url, seen) =
        spawn_capture_server(vec![resp_206(2, 13, 16, body), resp_206(2, 13, 16, body)]).await;
    let store = range_store(url);
    for _ in 0..2 {
        let mut b0 = [0u8; 4];
        let mut b1 = [0u8; 4];
        let rows = vec![
            RangeRowTarget {
                abs_off: 2,
                dst: &mut b0,
            },
            RangeRowTarget {
                abs_off: 8,
                dst: &mut b1,
            },
        ];
        let r = store
            .get_range_into(
                "b",
                "seg/n/aa/bb/100-inst-job-0.seg",
                2,
                13,
                rows,
                Duration::from_secs(2),
            )
            .await
            .unwrap();
        assert_eq!(r.status, 206);
        assert_eq!(r.bytes_read, 12);
        assert!(!r.range_ignored);
        assert_eq!(r.row_bytes, vec![4, 4]);
        assert_eq!(r.row_xxh3, vec![hex_xxh3(b"2345"), hex_xxh3(b"89AB")]);
    }
    // Both requests reused the single kept-alive connection and signed Range.
    let captured = seen.lock().await.clone();
    assert_eq!(captured.len(), 2);
    let (method, path, query, headers, _body) = split_request(&captured[0]);
    assert_eq!(method, "GET");
    assert_eq!(path, "/b/seg/n/aa/bb/100-inst-job-0.seg");
    assert!(query.is_empty());
    assert_eq!(headers.get("range").map(String::as_str), Some("bytes=2-13"));
    let parsed = sigv4::verify_request(
        &method,
        &path,
        &query,
        &headers,
        &[],
        &creds(),
        "us-east-1",
        sigv4::epoch_now(),
        300,
    )
    .expect("range request signature");
    assert!(parsed.signed_headers.iter().any(|h| h == "range"));
}

#[tokio::test]
async fn range_200_ignored_skips_from_zero_and_large_gap() {
    let full = b"0123456789";
    let (url, _seen) = spawn_capture_server(vec![resp_200(full)]).await;
    let store = range_store(url);
    let mut a = [0u8; 2];
    let mut b = [0u8; 1];
    let rows = vec![
        RangeRowTarget {
            abs_off: 4,
            dst: &mut a,
        },
        RangeRowTarget {
            abs_off: 7,
            dst: &mut b,
        },
    ];
    let r = store
        .get_range_into("b", "seg/k", 4, 7, rows, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert!(r.range_ignored);
    assert_eq!(r.bytes_read, 10);
    assert_eq!(r.row_bytes, vec![2, 1]);
    assert_eq!(r.row_xxh3, vec![hex_xxh3(b"45"), hex_xxh3(b"7")]);
    // Large object/gap: discard uses a fixed buffer, row near the end is
    // still written and hashed correctly.
    let big: Vec<u8> = (0..200_000usize).map(|i| (i % 251) as u8).collect();
    let (url2, _seen2) = spawn_capture_server(vec![resp_200(&big)]).await;
    let store2 = range_store(url2);
    let mut dst = [0u8; 100];
    let rows = vec![RangeRowTarget {
        abs_off: 199_900,
        dst: &mut dst,
    }];
    let r2 = store2
        .get_range_into("b", "seg/big", 0, 199_999, rows, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(r2.range_ignored);
    assert_eq!(r2.bytes_read, 200_000);
    assert_eq!(&dst[..], &big[199_900..200_000]);
    assert_eq!(r2.row_xxh3, vec![hex_xxh3(&big[199_900..200_000])]);
}

#[tokio::test]
async fn range_errors_416_mismatch_short_timeout_and_input_validation() {
    async fn run(
        resp: Vec<u8>,
        start: u64,
        end: u64,
        row_off: u64,
        row_len: usize,
        timeout: Duration,
    ) -> Result<RangeIntoResult, StoreError> {
        let url = one_shot_server(resp).await;
        let store = range_store(url);
        let mut buf = vec![0u8; row_len];
        let rows = vec![RangeRowTarget {
            abs_off: row_off,
            dst: &mut buf,
        }];
        store
            .get_range_into("b", "k", start, end, rows, timeout)
            .await
    }
    // Content-Range start/length mismatch.
    let body = b"23456789ABCD";
    let err = run(
        resp_206(0, 11, 16, body),
        2,
        13,
        2,
        4,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
    // Content-Range total too small.
    let err = run(
        resp_206(2, 13, 10, body),
        2,
        13,
        2,
        4,
        Duration::from_secs(2),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
    // Content-Length does not match the requested range length.
    let bad_len =
            b"HTTP/1.1 206 Partial Content\r\nContent-Length: 11\r\nContent-Range: bytes 2-13/16\r\n\r\n23456789ABC"
                .to_vec();
    let err = run(bad_len, 2, 13, 2, 4, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::LengthMismatch {
                expected: 12,
                got: 11
            }
        ),
        "{err:?}"
    );
    // Missing Content-Range on 206.
    let mut no_cr = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 12\r\n\r\n".to_vec();
    no_cr.extend_from_slice(body);
    let err = run(no_cr, 2, 13, 2, 4, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::VerifyHeader(_)), "{err:?}");
    // 416 -> StoreError::Status.
    let resp = b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n".to_vec();
    let err = run(resp, 2, 13, 2, 4, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::Status { status: 416, .. }),
        "{err:?}"
    );
    // Short body: declared 12 bytes, only 5 delivered before close.
    let mut short = b"HTTP/1.1 206 Partial Content\r\nContent-Length: 12\r\nContent-Range: bytes 2-13/16\r\n\r\n".to_vec();
    short.extend_from_slice(b"23456");
    let err = run(short, 2, 13, 2, 4, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(
        matches!(err, StoreError::ShortBody { expected: 12, .. }),
        "{err:?}"
    );
    // 200 ignored but row extends past the returned body.
    let err = run(resp_200(b"0123"), 0, 9, 2, 4, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::LengthMismatch { .. }), "{err:?}");
    // Timeout: server accepts and never replies.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    let store = range_store(format!("http://{addr}"));
    let mut b = [0u8; 4];
    let rows = vec![RangeRowTarget {
        abs_off: 2,
        dst: &mut b,
    }];
    let err = store
        .get_range_into("b", "k", 2, 13, rows, Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Timeout(_)), "{err:?}");
    // Input validation errors happen before any network I/O.
    let store = range_store("http://127.0.0.1:1".into());
    let err = store
        .get_range_into("b", "k", 0, 3, Vec::new(), Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Http(_)), "{err:?}");
    let mut b0 = [0u8; 4];
    let rows = vec![RangeRowTarget {
        abs_off: 0,
        dst: &mut b0,
    }];
    let err = store
        .get_range_into("b", "k", 5, 3, rows, Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Http(_)), "{err:?}");
    let mut b0 = [0u8; 4];
    let rows = vec![RangeRowTarget {
        abs_off: 2,
        dst: &mut b0,
    }];
    let err = store
        .get_range_into("b", "k", 0, 3, rows, Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Http(_)), "{err:?}");
    let mut b0 = [0u8; 4];
    let mut b1 = [0u8; 4];
    let rows = vec![
        RangeRowTarget {
            abs_off: 3,
            dst: &mut b0,
        },
        RangeRowTarget {
            abs_off: 4,
            dst: &mut b1,
        },
    ];
    let err = store
        .get_range_into("b", "k", 0, 9, rows, Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Http(_)), "{err:?}");
}

#[tokio::test]
async fn range_stale_pooled_connection_retries_fresh() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = count.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let n = c2.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = resp_206(2, 9, 16, b"23456789");
                let _ = stream.write_all(&resp).await;
                if n == 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                } else {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            });
        }
    });
    let store = range_store(format!("http://{addr}"));
    async fn call(store: &S3Store) {
        let mut b = [0u8; 4];
        let rows = vec![RangeRowTarget {
            abs_off: 2,
            dst: &mut b,
        }];
        let r = store
            .get_range_into("b", "k", 2, 9, rows, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(r.row_bytes, vec![4]);
        assert_eq!(r.row_xxh3, vec![hex_xxh3(b"2345")]);
    }
    call(&store).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    call(&store).await;
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

async fn read_full_http_request(stream: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            return String::from_utf8_lossy(&buf).to_string();
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let text = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut cl = 0usize;
    for l in text.split("\r\n").skip(1) {
        if let Some((k, v)) = l.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                cl = v.trim().parse().unwrap_or(0);
            }
        }
    }
    while buf.len() < head_end + cl {
        let n = stream.read(&mut tmp).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).to_string()
}

#[tokio::test]
async fn c018_post_write_put_close_is_uncertain_and_not_retried() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            c2.fetch_add(1, Ordering::SeqCst);
            let _ = read_full_http_request(&mut stream).await;
            // Close without a response after the PUT bytes were written.
            drop(stream);
        }
    });
    let client = HttpClient::default();
    let err = client
        .request(
            "PUT",
            &format!("http://{addr}/b/k"),
            &BTreeMap::new(),
            Some(b"payload"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Uncertain(_)), "err={err:?}");
    assert_eq!(conns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn c018_cond_put_surfaces_uncertain_after_write() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            c2.fetch_add(1, Ordering::SeqCst);
            let req = read_full_http_request(&mut stream).await;
            assert!(req.contains("if-none-match: *"), "req={req}");
            drop(stream);
        }
    });
    let store = S3Store::new(vec![format!("http://{addr}")], "b", "us-east-1", creds());
    let err = store
        .put_if_absent("b", "k", b"v", &BTreeMap::new(), &Default::default())
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Uncertain(_)), "err={err:?}");
    assert_eq!(conns.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn c018_stale_pooled_idle_put_reconnects_without_uncertainty() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let conns = Arc::new(AtomicUsize::new(0));
    let c2 = conns.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let n = c2.fetch_add(1, Ordering::SeqCst);
            let _ = read_full_http_request(&mut stream).await;
            if n == 0 {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                    .await;
                tokio::time::sleep(Duration::from_millis(20)).await;
                // Pooled idle close.
                drop(stream);
            } else {
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nETag: \"e\"\r\n\r\n")
                    .await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    });
    let client = HttpClient::default();
    let r = client
        .request("GET", &format!("http://{addr}/x"), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(r.body, b"hi");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let r2 = client
        .request(
            "PUT",
            &format!("http://{addr}/y"),
            &BTreeMap::new(),
            Some(b"data"),
        )
        .await
        .unwrap();
    assert_eq!(r2.status, 200);
    assert_eq!(conns.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn c018_rdma_pooled_eof_not_transparently_retried() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let r2 = requests.clone();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            // First request: normal GET response (keeps connection pooled).
            let _ = read_full_http_request(&mut stream).await;
            r2.fetch_add(1, Ordering::SeqCst);
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi")
                .await;
            // Second request on the same pooled connection: read the RDMA
            // GET head, then close without any reply.
            let _ = read_full_http_request(&mut stream).await;
            r2.fetch_add(1, Ordering::SeqCst);
        }
    });
    let client = HttpClient::default();
    let r = client
        .request("GET", &format!("http://{addr}/a"), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    let spec = GetSpec {
        expected_len: 0,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst = [0u8; 0];
    let headers = BTreeMap::new();
    let err = client
        .request_into_parts_rdma(
            "GET",
            &format!("{addr}"),
            "/b/k",
            "",
            &headers,
            None,
            &spec,
            &mut dst,
            true,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, HttpError::Uncertain(_)), "err={err:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
}

// EN08-3-like unit check: percent-encoded paths containing non-ASCII / illegal
// escapes decode without panicking, and the six read functions are generic over
// AsyncRead (fed here from an in-memory reader, no socket involved).
struct BytesReader {
    data: Vec<u8>,
    pos: usize,
    max_step: usize,
}

impl tokio::io::AsyncRead for BytesReader {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let n = (self.data.len() - self.pos)
            .min(buf.remaining())
            .min(self.max_step.max(1));
        let start = self.pos;
        self.pos += n;
        buf.put_slice(&self.data[start..self.pos]);
        std::task::Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn en08_3_percent_path_and_generic_reader() {
    assert_eq!(sigv4::percent_decode("/b/%aé"), "/b/%aé");
    assert_eq!(sigv4::percent_decode("/b/%+f"), "/b/%+f");
    assert_eq!(
        sigv4::percent_decode_bytes(b"/b/%a\xC3\xA9"),
        b"/b/%a\xC3\xA9"
    );

    let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
    let mut reader = BytesReader {
        data: raw.to_vec(),
        pos: 0,
        max_step: 2,
    };
    let resp = read_response(&mut reader, false, Duration::from_secs(1), true, 1024)
        .await
        .unwrap();
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"hello");
}

#[tokio::test]
async fn c068_presigned_delete_expiry_and_signature() {
    use crate::s3::{CallOpts, ObjectStore};
    let body = b"<DeleteResult><Deleted><Key>k</Key></Deleted></DeleteResult>".to_vec();
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        String::from_utf8_lossy(&body)
    )
    .into_bytes();
    let (url, seen) = spawn_capture_server(vec![resp]).await;
    let store = S3Store::new(vec![url], "b", "us-east-1", creds());
    let now = sigv4::epoch_now();
    let expired = CallOpts {
        sign_window: Some((now.saturating_sub(100), 10)),
        ..Default::default()
    };
    let r = store
        .delete_objects_opts("b", &["k".into()], &expired)
        .await
        .unwrap();
    assert_eq!(r.status, 403);
    assert!(seen.lock().await.is_empty());
    let valid = CallOpts {
        sign_window: Some((now, 10)),
        ..Default::default()
    };
    let r = store
        .delete_objects_opts("b", &["k".into()], &valid)
        .await
        .unwrap();
    assert_eq!(r.status, 200);
    assert_eq!(r.deleted, vec!["k".to_string()]);
    let raw = seen.lock().await[0].clone();
    let (method, path, query, headers, _body) = split_request(&raw);
    assert_eq!(method, "POST");
    assert_eq!(path, "/b");
    assert!(query.contains("delete="), "{query}");
    assert!(query.contains("X-Amz-Expires=10"), "{query}");
    assert!(query.contains("X-Amz-Signature="), "{query}");
    assert!(!headers.contains_key("authorization"));
    let host = headers.get("host").unwrap().clone();
    sigv4::verify_presigned_query(&method, &path, &query, &host, &creds(), "us-east-1", now)
        .unwrap();
    assert!(sigv4::verify_presigned_query(
        &method,
        &path,
        &query,
        &host,
        &creds(),
        "us-east-1",
        now + 11
    )
    .is_err());
}

#[tokio::test]
async fn c021_probe_endpoint_404_xml_body_does_put_then_get() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let methods = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let stored = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let m2 = methods.clone();
    let s2 = stored.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let m = m2.clone();
            let st = s2.clone();
            tokio::spawn(async move {
                let req = read_full_http_request(&mut stream).await;
                let first = req.lines().next().unwrap_or("");
                let method = first.split(' ').next().unwrap_or("").to_string();
                m.lock().unwrap().push(method.clone());
                let (status, body) = if method == "GET" {
                    let have = st.lock().unwrap().clone();
                    if have.is_empty() {
                        (
                            404,
                            b"<Error><Code>NoSuchKey</Code><Message>The specified key does not exist for probe</Message><RequestId>abc123</RequestId></Error>".to_vec(),
                        )
                    } else {
                        (200, have)
                    }
                } else if method == "PUT" {
                    let pos = req.find("\r\n\r\n").map(|p| p + 4).unwrap_or(req.len());
                    *st.lock().unwrap() = req.as_bytes()[pos..].to_vec();
                    (200, Vec::new())
                } else {
                    (405, Vec::new())
                };
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.read(&mut [0u8; 1]).await;
            });
        }
    });
    let store = Arc::new(S3Store::new(
        vec![format!("http://{addr}")],
        "b",
        "us-east-1",
        creds(),
    ));
    store.set_probe_target("b", "kv/_kvs3_probe/inst");
    let code = store.probe_endpoint(&addr.to_string(), true).await.unwrap();
    assert_eq!(code, 200);
    assert_eq!(
        methods.lock().unwrap().clone(),
        vec!["GET".to_string(), "PUT".to_string(), "GET".to_string()]
    );
    assert_eq!(stored.lock().unwrap().len(), 16);
}

#[tokio::test]
async fn c022_probe_endpoint_rejects_200_with_wrong_body_length() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn scenario(
        first_get: (u16, Vec<u8>),
        put_status: u16,
        second_get: (u16, Vec<u8>),
    ) -> Result<u16, ProbeErr> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let c2 = calls.clone();
        let first_get = first_get.clone();
        let second_get = second_get.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let calls = c2.clone();
                let first_get = first_get.clone();
                let second_get = second_get.clone();
                tokio::spawn(async move {
                    let req = read_full_http_request(&mut stream).await;
                    let method = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split(' ')
                        .next()
                        .unwrap_or("");
                    let n = calls.fetch_add(1, Ordering::SeqCst);
                    let (status, body) = if method == "PUT" {
                        (put_status, Vec::new())
                    } else if n == 0 {
                        first_get.clone()
                    } else {
                        second_get.clone()
                    };
                    let head = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                    let _ = stream.read(&mut [0u8; 1]).await;
                });
            }
        });
        let store = Arc::new(S3Store::new(
            vec![format!("http://{addr}")],
            "b",
            "us-east-1",
            creds(),
        ));
        store.set_probe_target("b", "kv/_kvs3_probe/inst");
        store.probe_endpoint(&addr.to_string(), true).await
    }
    let ok_body = b"kvs3-probe-00001".to_vec();
    assert_eq!(ok_body.len(), 16);
    // HTTP 200 with a short/empty body is not a healthy recovery probe.
    for bad in [Vec::new(), b"short".to_vec(), vec![0u8; 17]] {
        let r = scenario((200, bad.clone()), 200, (200, ok_body.clone())).await;
        assert_eq!(r, Err(ProbeErr::NoReply), "len {}", bad.len());
    }
    // 404 -> PUT 200 -> GET 200 with wrong length is also rejected.
    assert_eq!(
        scenario(
            (404, b"<Error><Code>NoSuchKey</Code></Error>".to_vec()),
            200,
            (200, Vec::new())
        )
        .await,
        Err(ProbeErr::NoReply)
    );
    // Correct 16-byte body still recovers (GET and PUT-then-GET paths).
    assert_eq!(
        scenario((200, ok_body.clone()), 200, (200, ok_body.clone())).await,
        Ok(200)
    );
    assert_eq!(
        scenario(
            (404, b"<Error><Code>NoSuchKey</Code></Error>".to_vec()),
            200,
            (200, ok_body)
        )
        .await,
        Ok(200)
    );
}

#[tokio::test]
async fn c008_row_get_on_issue_fires_only_after_socket_write() {
    use crate::s3::endpoints::Mode;
    use crate::s3::row_get::{GetRowRequest, RowGetOpts, RowSink};
    use crate::s3::GetSpec;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // Refused port: no socket write happens, so on_issue must not fire.
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed.local_addr().unwrap();
    drop(closed);
    let bad = Arc::new(S3Store::new(
        vec![format!("http://{closed_addr}")],
        "b",
        "us-east-1",
        creds(),
    ));
    bad.install_endpoint_health(Mode::Off, true);
    let bad_set = bad.endpoint_set().unwrap();
    let spec = GetSpec {
        expected_len: 8,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let req = GetRowRequest {
        bucket: "b",
        object_key: "obj",
        spec: &spec,
    };
    let opts = RowGetOpts::default();
    let fired = Arc::new(AtomicUsize::new(0));
    let mut dst = [0u8; 8];
    let mut sink = RowSink::new(&mut dst, 8);
    let f2 = fired.clone();
    sink.set_on_issue(Box::new(move || {
        f2.fetch_add(1, Ordering::SeqCst);
    }));
    let lease = bad_set.pick(None).unwrap();
    let err = bad.get_row(&req, &mut sink, &lease, &opts).await;
    assert!(err.is_err());
    assert_eq!(fired.load(Ordering::SeqCst), 0);

    // Successful write fires once.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let full: Vec<u8> = (0..8u8).map(|i| 0x30 + i).collect();
    let xxh = hex_xxh3(&full);
    let body_srv = full.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let body = body_srv.clone();
            let xxh = xxh.clone();
            tokio::spawn(async move {
                let _ = read_full_http_request(&mut stream).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: 8\r\netag: \"e1\"\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&body).await;
                let _ = stream.read(&mut [0u8; 1]).await;
            });
        }
    });
    let good = Arc::new(S3Store::new(
        vec![format!("http://{addr}")],
        "b",
        "us-east-1",
        creds(),
    ));
    good.install_endpoint_health(Mode::Off, true);
    let good_set = good.endpoint_set().unwrap();
    let mut dst2 = [0u8; 8];
    let mut sink2 = RowSink::new(&mut dst2, 8);
    let f3 = fired.clone();
    sink2.set_on_issue(Box::new(move || {
        f3.fetch_add(1, Ordering::SeqCst);
    }));
    let lease2 = good_set.pick(None).unwrap();
    good.get_row(&req, &mut sink2, &lease2, &opts)
        .await
        .unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
    assert_eq!(&dst2, full.as_slice());
}

#[tokio::test]
async fn c013_row_get_resume_on_stale_pool_and_changed_etag() {
    use crate::s3::endpoints::Mode;
    use crate::s3::row_get::{GetFail, GetRowRequest, RowGetOpts, RowSink};
    use crate::s3::GetSpec;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let full: Vec<u8> = (0..8u8).map(|i| 0x40 + i).collect();
    let xxh = hex_xxh3(&full);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reqs = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let r2 = reqs.clone();
    let full_srv = full.clone();
    let xxh_srv = xxh.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let reqs = r2.clone();
            let full = full_srv.clone();
            let xxh = xxh_srv.clone();
            tokio::spawn(async move {
                loop {
                    let req = read_full_http_request(&mut stream).await;
                    if req.is_empty() {
                        break;
                    }
                    reqs.lock().unwrap().push(req.clone());
                    let n = reqs.lock().unwrap().len();
                    let meta = format!(
                        "etag: \"e1\"\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\n"
                    );
                    if n == 1 {
                        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: 8\r\n{meta}\r\n");
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&full).await;
                        continue;
                    } else if n == 2 {
                        drop(stream);
                        break;
                    } else {
                        let head = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: 4\r\nContent-Range: bytes 4-7/8\r\n{meta}Connection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&full[4..]).await;
                        break;
                    }
                }
            });
        }
    });
    let store = Arc::new(S3Store::new(
        vec![format!("http://{addr}")],
        "b",
        "us-east-1",
        creds(),
    ));
    store.install_endpoint_health(Mode::Off, true);
    let set = store.endpoint_set().unwrap();
    let spec = GetSpec {
        expected_len: 8,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let req = GetRowRequest {
        bucket: "b",
        object_key: "obj",
        spec: &spec,
    };
    let opts = RowGetOpts::default();
    let mut dst1 = [0u8; 8];
    let first_ident = {
        let mut sink = RowSink::new(&mut dst1, 8);
        let lease = set.pick(None).unwrap();
        store.get_row(&req, &mut sink, &lease, &opts).await.unwrap();
        let ident = sink.ident().cloned().unwrap();
        ident
    };
    assert_eq!(&dst1, full.as_slice());
    let mut dst2 = [0u8; 8];
    dst2[..4].copy_from_slice(&full[..4]);
    {
        let mut sink = RowSink::new(&mut dst2, 8);
        sink.dst[..4].copy_from_slice(&full[..4]);
        sink.advance(4).unwrap();
        sink.ident = Some(first_ident.clone());
        let lease = set.pick(None).unwrap();
        store.get_row(&req, &mut sink, &lease, &opts).await.unwrap();
    }
    assert_eq!(&dst2, full.as_slice());
    let reqs_now = reqs.lock().unwrap().clone();
    assert!(reqs_now.len() >= 3);
    let resumed = &reqs_now[1];
    assert!(resumed.to_ascii_lowercase().contains("range: bytes=4-7"));
    assert!(resumed.to_ascii_lowercase().contains("if-match: \"e1\""));

    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let full2 = full.clone();
    let xxh2 = xxh.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener2.accept().await {
            let _req = read_full_http_request(&mut stream).await;
            let meta = format!(
                "etag: \"e2\"\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh2}\r\n"
            );
            let head =
                format!("HTTP/1.1 200 OK\r\nContent-Length: 8\r\n{meta}Connection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&full2).await;
            let _ = stream.read(&mut [0u8; 1]).await;
        }
    });
    let store2 = Arc::new(S3Store::new(
        vec![format!("http://{addr2}")],
        "b",
        "us-east-1",
        creds(),
    ));
    store2.install_endpoint_health(Mode::Off, true);
    let set2 = store2.endpoint_set().unwrap();
    let mut dst3 = [0u8; 8];
    dst3[..4].copy_from_slice(&full[..4]);
    let mut sink = RowSink::new(&mut dst3, 8);
    sink.dst[..4].copy_from_slice(&full[..4]);
    sink.advance(4).unwrap();
    sink.ident = Some(first_ident);
    let lease = set2.pick(None).unwrap();
    let err = store2
        .get_row(&req, &mut sink, &lease, &opts)
        .await
        .unwrap_err();
    assert_eq!(err.kind, GetFail::Changed);
}

async fn c019_spawn_fixed_server(resp: Vec<u8>) -> (String, Arc<AtomicUsize>) {
    use tokio::io::AsyncWriteExt;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let h2 = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let resp = resp.clone();
            let h = h2.clone();
            tokio::spawn(async move {
                h.fetch_add(1, Ordering::SeqCst);
                let _ = read_full_http_request(&mut stream).await;
                let _ = stream.write_all(&resp).await;
            });
        }
    });
    (format!("http://{addr}"), hits)
}

fn c019_row_resp(body: &[u8], status: u16) -> Vec<u8> {
    let xxh = hex_xxh3(body);
    let reason = if status == 200 { "OK" } else { "Server Error" };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\netag: \"e1\"\r\nx-amz-meta-kv-ns: ns\r\nx-amz-meta-kv-key: k\r\nx-amz-meta-kv-parent: -\r\nx-amz-meta-kv-xxh3: {xxh}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}

#[tokio::test]
async fn c019_rdma_presend_connect_fails_over_without_uncertainty() {
    use crate::s3::http1::HttpConfig;
    use crate::s3::RdmaHeaders;
    let body = b"abcdefgh".to_vec();
    let (good, good_hits) = c019_spawn_fixed_server(c019_row_resp(&body, 200)).await;
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let bad = format!("http://{dead_addr}");
    let hc = HttpConfig {
        connect_timeout: Duration::from_millis(150),
        read_timeout: Duration::from_millis(400),
        total_timeout: Some(Duration::from_millis(500)),
        ..Default::default()
    };
    let store = S3Store::with_http_config(
        vec![bad.clone(), good.clone()],
        "b",
        "us-east-1",
        creds(),
        hc.clone(),
    );
    let spec = GetSpec {
        expected_len: 8,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let rdma = RdmaHeaders {
        agent: "agent".into(),
        metadata: "meta".into(),
        buffer: "dram:0:0x0:8".into(),
    };
    let mut dst = [0u8; 8];
    let out = store
        .get_into_rdma("b", "obj", &spec, &mut dst, Some(&rdma))
        .await;
    assert!(!out.uncertain, "pre-send connect must be certain");
    assert!(out.result.is_ok(), "outcome {:?}", out.result);
    assert_eq!(out.result.unwrap().status, 200);
    assert_eq!(&dst, body.as_slice());
    assert_eq!(good_hits.load(Ordering::SeqCst), 1);

    // Single unreachable endpoint: certain failure, no uncertain quarantine.
    let store_one = S3Store::with_http_config(vec![bad], "b", "us-east-1", creds(), hc);
    let mut dst2 = [0u8; 8];
    let out2 = store_one
        .get_into_rdma("b", "obj", &spec, &mut dst2, Some(&rdma))
        .await;
    assert!(!out2.uncertain);
    assert!(out2.result.is_err());
    assert!(out2.rdma_attempted);
}

#[tokio::test]
async fn c069_get_into_fails_over_on_500_and_blackhole_deadline() {
    use crate::s3::endpoints::Mode;
    use crate::s3::http1::HttpConfig;
    let body = b"abcdefgh".to_vec();
    let (s500, h500) = c019_spawn_fixed_server(c019_row_resp(b"err", 500)).await;
    let (good, hgood) = c019_spawn_fixed_server(c019_row_resp(&body, 200)).await;
    let hc = HttpConfig {
        connect_timeout: Duration::from_millis(150),
        read_timeout: Duration::from_millis(500),
        total_timeout: Some(Duration::from_millis(400)),
        ..Default::default()
    };
    let store = S3Store::with_http_config(
        vec![s500, good.clone()],
        "b",
        "us-east-1",
        creds(),
        hc.clone(),
    );
    let spec = GetSpec {
        expected_len: 8,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst = [0u8; 8];
    let r = store.get_into("b", "obj", &spec, &mut dst).await;
    assert!(r.is_ok(), "500 should fail over: {:?}", r);
    assert_eq!(r.unwrap().status, 200);
    assert_eq!(&dst, body.as_slice());
    assert_eq!(h500.load(Ordering::SeqCst), 1);
    assert_eq!(hgood.load(Ordering::SeqCst), 1);

    // Blackhole first endpoint: per-attempt timeout leaves budget for the
    // healthy second endpoint before the object deadline.
    use tokio::io::AsyncReadExt;
    let hole = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hole_addr = hole.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = hole.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                tokio::time::sleep(Duration::from_millis(2000)).await;
            });
        }
    });
    let (good2, hgood2) = c019_spawn_fixed_server(c019_row_resp(&body, 200)).await;
    let store2 = Arc::new(S3Store::with_http_config(
        vec![format!("http://{hole_addr}"), good2],
        "b",
        "us-east-1",
        creds(),
        hc,
    ));
    store2.install_endpoint_health(Mode::Off, false);
    let spec2 = GetSpec {
        expected_len: 8,
        ns_id: "ns",
        key_id: "k",
        parent: "-",
        mac_key: None,
    };
    let mut dst2 = [0u8; 8];
    let t0 = std::time::Instant::now();
    let out = store2
        .get_into_rdma_deadline(
            "b",
            "obj",
            &spec2,
            &mut dst2,
            None,
            Some(std::time::Instant::now() + Duration::from_millis(300)),
        )
        .await;
    assert!(
        t0.elapsed() < Duration::from_millis(400),
        "took {:?}",
        t0.elapsed()
    );
    assert!(out.result.is_ok(), "outcome {:?}", out.result);
    assert_eq!(&dst2, body.as_slice());
    assert_eq!(hgood2.load(Ordering::SeqCst), 1);
}
