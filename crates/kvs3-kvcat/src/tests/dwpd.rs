use super::*;
use std::sync::atomic::Ordering;

#[test]
fn major_minor_device_and_sysfs_path() {
    // Mount-derived meter devices are "major:minor" strings; block_stat_path
    // must parse them without /dev nodes (works with PrivateDevices=yes).
    assert_eq!(block_stat_path("253:0"), Some((253, 0)));
    assert_eq!(block_stat_path("8:17"), Some((8, 17)));
    assert_eq!(block_stat_path("bad:dev"), None);
    // No more "no block device for M:m": errors reference the sysfs stat path.
    match read_sysfs_write_bytes("253:0") {
        Ok(_) => {}
        Err(e) => assert!(
            e.contains("/sys/dev/block/253:0/stat") || !e.contains("no block device"),
            "unexpected error: {e}"
        ),
    }
}

#[test]
fn write_meter_failure_is_visible_not_silent() {
    let cfg = crate::config::Config {
        s3_endpoint: "http://127.0.0.1:1".into(),
        s3_bucket: "kv".into(),
        kvcat_meta_bucket: "meta".into(),
        write_meter_source: "smart_log".into(),
        ..Default::default()
    };
    let mut c = cfg;
    c.parsed_features.smart_devices = vec!["9999:9999".into()];
    let state = crate::state::KvcatState::new(c, None);
    // Failure increments metric and logs; gate only closes after judge Failed.
    let res = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(state.meter_tick(1000));
    let _ = res;
    assert!(state.metrics.meter_failures_total.load(Ordering::Relaxed) >= 1);
}

#[test]
fn w_avg_formula() {
    let w = compute_w_avg(20.0, 7.68e12, 1.0, 0.7, 1.25);
    assert!((w - 995_500_000.0).abs() < 1_000_000.0);
    assert_eq!(compute_w_avg(0.0, 1.0, 1.0, 1.0, 1.0), 0.0);
    assert_eq!(compute_w_avg(1.0, 1.0, 1.0, 1.0, 0.0), 0.0);
}

#[test]
fn token_bucket_basics() {
    let mut b = TokenBucket::new(1000.0, 2000.0, 0);
    assert_eq!(b.available(0), 2000.0);
    assert!(b.try_take(1500, 0));
    assert!(!b.try_take(600, 0));
    assert!(b.try_take(500, 0));
    // refill 1s -> +1000 clamped at capacity
    assert_eq!(b.available(1000), 1000.0);
    assert!(b.try_take(1000, 1000));
    assert_eq!(b.available(10000), 2000.0);
    b.set_rate(500.0, 10000);
    assert_eq!(b.rate, 500.0);
    b.set_rate(-1.0, 10000);
    assert_eq!(b.rate, 0.0);
    // going backwards in time does not refill
    assert_eq!(b.available(9000), 2000.0);
}

#[test]
fn smart_log_parsing() {
    let text = "SMART/Health Information (NVMe Log 0x02)\nData Units Written: 1,234,567 [631 GB]\ndata_units_written : 42\nTemperature: 30 C\n";
    let vals = parse_smart_log(text);
    assert_eq!(vals, vec![1_234_567, 42]);
    assert_eq!(smart_log_bytes(&vals), (1_234_567 + 42) * NVME_UNIT_BYTES);
    assert!(parse_smart_log("nothing here").is_empty());
    assert!(parse_smart_log("Data Units Written: n/a").is_empty());
    assert_eq!(
        parse_smart_log("Data Units Written: 12\nData Units Written: 34"),
        vec![12, 34]
    );
}

#[test]
fn tracker_windows_and_calibration() {
    let mut tr = DwpdTracker::new();
    assert_eq!(tr.bytes_in_window(1000, 1000), 0);
    let day = 24 * 3600 * 1000u64;
    tr.record(0, 1000);
    tr.record(day / 2, 1000 + 500);
    tr.record(day, 1000 + 1000);
    assert_eq!(tr.bytes_24h(day), 1000);
    assert_eq!(tr.bytes_7d(day), 1000);
    // Short history scales linearly.
    let mut tr2 = DwpdTracker::new();
    tr2.record(0, 0);
    tr2.record(3600 * 1000, 100);
    assert_eq!(tr2.bytes_in_window(3600 * 1000, 24 * 3600 * 1000), 100);
    assert_eq!(tr2.bytes_24h(3600 * 1000), 100);
    // Window fully covered by a sample older than start.
    tr2.record(day + 3600 * 1000, 200);
    let got = tr2.bytes_in_window(day + 3600 * 1000, day);
    assert_eq!(got, 100);
    // Out-of-order timestamp ignored.
    tr2.record(0, 999);
    // zero total and budget alert.
    assert_eq!(tr2.dwpd_24h(day + 3600 * 1000, 0), 0.0);
    let mut tr3 = DwpdTracker::new();
    tr3.record(0, 0);
    tr3.record(day, 2000);
    assert!(!tr3.seven_day_alert(day, 1000, 1.0));
    assert!(tr3.seven_day_alert(day, 100, 1.0));
    let mut tr4 = DwpdTracker::new();
    tr4.record(0, 0);
    tr4.record(7 * day, 7 * 1200);
    assert!(!tr4.seven_day_alert(7 * day, 1000, 1.0));
    tr4.record(7 * day + 1, 7 * 1200 + 1);
    assert!(tr4.seven_day_alert(7 * day + 2, 1000, 1.0));

    let mut bucket = TokenBucket::new(1000.0, 100_000.0, 0);
    let mut tr5 = DwpdTracker::new();
    tr5.record(0, 0);
    // 2 DWPD over one day with total_bytes = 1000 -> 2000 bytes/24h
    let actual = tr5.calibrate(day, 2000, 1000, 1000.0, 1.0, &mut bucket);
    assert!((actual - 2.0).abs() < 0.001);
    assert!((bucket.rate - 500.0).abs() < 1e-6);
    // Under budget restores base rate.
    let mut bucket2 = TokenBucket::new(100.0, 1000.0, 0);
    let mut tr6 = DwpdTracker::new();
    tr6.record(0, 0);
    let actual = tr6.calibrate(day, 500, 1000, 1000.0, 1.0, &mut bucket2);
    assert!((actual - 0.5).abs() < 0.001);
    assert_eq!(bucket2.rate, 1000.0);
    assert_eq!(tr6.last_dwpd, actual);
}

#[tokio::test]
async fn ms07_mock_readout_interfaces() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let (path, body) = if req.contains("/_mock/usage") {
                ("usage", r#"{"ratio":0.91}"#.to_string())
            } else if req.contains("/_mock/write_bytes") {
                ("wb", r#"{"data_units_written":[10,20,30]}"#.to_string())
            } else {
                ("other", "{}".to_string())
            };
            let _ = path;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    let url = format!("http://{addr}");
    assert_eq!(read_mock_usage(&url).await.unwrap(), 0.91);
    assert_eq!(read_mock_write_bytes(&url).await.unwrap(), vec![10, 20, 30]);
    let cfg = crate::config::Config {
        s3_endpoint: url.clone(),
        usage_source: "mock".into(),
        write_meter_source: "mock".into(),
        volumes: vec![],
        ..Default::default()
    };
    assert_eq!(read_usage(&cfg).await.unwrap(), 0.91);
    assert_eq!(read_write_meter(&cfg).await.unwrap(), 60 * NVME_UNIT_BYTES);
    // Error paths for non-200 / malformed JSON.
    let bad = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bad_addr = bad.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = bad.accept().await else {
                break;
            };
            let mut buf = [0u8; 1024];
            let _ = s.read(&mut buf).await;
            let body = "{}";
            let resp = format!(
                "HTTP/1.1 500 Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });
    let bad_url = format!("http://{bad_addr}");
    assert!(read_mock_usage(&bad_url).await.is_err());
    assert!(read_mock_write_bytes(&bad_url).await.is_err());
    // statvfs source with empty volumes returns 0.
    let stat_cfg = crate::config::Config {
        usage_source: "statvfs".into(),
        volumes: vec![],
        ..Default::default()
    };
    assert_eq!(read_usage(&stat_cfg).await.unwrap(), 0.0);
    let stat_cfg2 = crate::config::Config {
        usage_source: "statvfs".into(),
        volumes: vec!["/".into()],
        ..Default::default()
    };
    assert!(read_usage(&stat_cfg2).await.unwrap() >= 0.0);
    sleep_secs(0).await;
}

#[test]
fn statvfs_on_root() {
    let (used, total) = statvfs_ratio("/").unwrap();
    assert!(total > 0.0 && used <= total);
    assert!(statvfs_ratio("/definitely/not/here").is_none());
    assert!(statvfs_ratio("bad\0path").is_none());
}

#[test]
fn meter_judge_and_sysfs_parse() {
    use crate::dwpd::{judge, parse_sysfs_write_sectors, MeterState};
    assert_eq!(judge(20, 0, 0), MeterState::Ok);
    assert_eq!(judge(20, 1, 0), MeterState::Degraded);
    assert_eq!(judge(20, 2, 0), MeterState::Degraded);
    assert_eq!(judge(20, 3, 29_999), MeterState::Degraded);
    assert_eq!(judge(20, 3, 30_000), MeterState::Failed);
    assert_eq!(judge(20, 20, 0), MeterState::Degraded);
    assert_eq!(judge(20, 20, 30_000), MeterState::Failed);
    assert_eq!(judge(0, 0, 0), MeterState::Failed);
    // block/stat field 7 (1-based) = write sectors (index 6).
    let sample = "10 20 30 40 50 60 12345 70 80 90 100";
    assert_eq!(parse_sysfs_write_sectors(sample), Some(12345));
    assert_eq!(parse_sysfs_write_sectors("1 2 3"), None);
}

#[test]
fn accounted_usage_and_volume_tracker() {
    let r = crate::dwpd::accounted_ratio(0.5, 1000, 2000, 1.25, 10_000.0);
    let expect = (0.5 + 1000.0 * 1.25) / 10_000.0;
    assert!((r - expect).abs() < 1e-9);
    let t = crate::dwpd::UsageTracker::new(&["/".to_string()]);
    assert!(t.check("/"));
    assert!(!t.check("/definitely/missing/path"));
}
