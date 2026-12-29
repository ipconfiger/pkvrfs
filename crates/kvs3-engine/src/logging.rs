//! Bounded structured JSON logging (EN-22). Each line carries the common
//! schema fields; per-(event, ep) rate limit suppresses repeats and reports
//! the suppressed count on the next line.

use std::collections::HashMap;
use std::sync::Mutex;

type RateMap = HashMap<(String, String), (u64, u64)>;

fn ratelimit() -> &'static Mutex<RateMap> {
    static M: std::sync::OnceLock<Mutex<RateMap>> = std::sync::OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars().take(512) {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Emit one JSON log line. `event` and `level` are low-cardinality strings.
pub fn log_event(
    event: &str,
    level: &str,
    msg: &str,
    req16: &str,
    key16: &str,
    ep: &str,
    status: &str,
) {
    let now_ms = {
        use std::time::Instant;
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    };
    let suppressed = {
        let mut map = ratelimit().lock().unwrap_or_else(|p| p.into_inner());
        let key = (event.to_string(), ep.to_string());
        let e = map.entry(key).or_insert((0, 0));
        if now_ms.saturating_sub(e.1) < 1000 {
            e.0 = e.0.saturating_add(1);
            0
        } else {
            let s = e.0;
            e.0 = 0;
            e.1 = now_ms;
            s
        }
    };
    let msg: String = msg.chars().take(256).collect();
    let line = format!(
        "{{\"ts\":{now_ms},\"level\":\"{}\",\"event\":\"{}\",\"req16\":\"{}\",\"key16\":\"{}\",\"ep\":\"{}\",\"status\":\"{}\",\"suppressed\":{},\"msg\":\"{}\"}}",
        esc(level),
        esc(event),
        esc(req16),
        esc(key16),
        esc(ep),
        esc(status),
        suppressed,
        esc(&msg)
    );
    eprintln!("{line}");
}

/// Structured fallback for legacy free-form messages: emit one bounded JSON
/// line with event="log" instead of raw text.
pub fn log_raw(msg: String) {
    let now_ms = {
        use std::time::Instant;
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_millis() as u64
    };
    let msg: String = msg.chars().take(256).collect();
    eprintln!(
        "{{\"ts\":{now_ms},\"level\":\"info\",\"event\":\"log\",\"msg\":\"{}\"}}",
        esc(&msg)
    );
}

/// Return the suppressed count accumulated since the last emission.
pub fn take_suppressed(event: &str, ep: &str) -> u64 {
    let mut map = ratelimit().lock().unwrap_or_else(|p| p.into_inner());
    map.remove(&(event.to_string(), ep.to_string()))
        .map(|(s, _)| s)
        .unwrap_or(0)
}
