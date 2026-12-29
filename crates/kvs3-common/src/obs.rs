//! EN-22 structured JSON logging, correlation and log-drop accounting shared by
//! engine and kvcat. The API is intentionally small and stable:
//! - `LogCtx` holds the common schema fields (all optional/defaulted).
//! - `log_event` emits one bounded JSON line (<= 3 KiB) per (event, ep) per
//!   second; suppressed repeats are counted in `LOG_DROPPED_TOTAL` and
//!   reported in the next line's `suppressed` field.
//! - `trace_header` builds the `X-KVS3-Trace: {inst16}-{job_id}` value.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

pub static LOG_DROPPED_TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn log_dropped_total() -> u64 {
    LOG_DROPPED_TOTAL.load(Ordering::Relaxed)
}

/// Correlation / common schema fields for one log line.
#[derive(Clone, Debug, Default)]
pub struct LogCtx<'a> {
    pub instance_id: &'a str,
    pub boot_id: &'a str,
    pub ns: &'a str,
    pub job_id: u64,
    pub req16: &'a str,
    pub key16: &'a str,
    pub ep: &'a str,
    pub status: &'a str,
    pub s3_request_id: &'a str,
    pub timeline: u64,
    pub seq: u64,
}

/// `X-KVS3-Trace` header value (§3.4).
pub fn trace_header(inst16: &str, job_id: u64) -> String {
    format!("{inst16}-{job_id}")
}

/// Credential-generation retry rule (DP-06 §7): retry a 401/403 once when the
/// request used the current credential generation and at least 5 s has passed
/// since the previous refresh (single-flight/rate limit).
pub fn should_retry_credentials(
    status: u16,
    gen_used: u64,
    gen_now: u64,
    since_last_refresh_ms: u64,
) -> bool {
    matches!(status, 401 | 403) && gen_used == gen_now && since_last_refresh_ms >= 5_000
}

fn now_ms() -> u64 {
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn esc(s: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_chars) + 8);
    for c in s.chars().take(max_chars) {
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

type RateKey = (String, String);
type RateVal = (u64, u64); // (suppressed, last_emit_ms)

fn ratelimit() -> &'static Mutex<HashMap<RateKey, RateVal>> {
    static M: OnceLock<Mutex<HashMap<RateKey, RateVal>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Emit one structured JSON log line for `event` at `level`.
pub fn log_event(event: &str, level: &str, ctx: &LogCtx<'_>, msg: &str, kv: &[(&str, &str)]) {
    let now = now_ms();
    let suppressed = {
        let mut map = ratelimit().lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 1024 {
            map.retain(|_, (_, t)| *t == u64::MAX || now.saturating_sub(*t) < 60_000);
        }
        let key = (event.to_string(), ctx.ep.to_string());
        let e = map.entry(key).or_insert((0, u64::MAX));
        if e.1 != u64::MAX && now.saturating_sub(e.1) < 1000 {
            e.0 = e.0.saturating_add(1);
            LOG_DROPPED_TOTAL.fetch_add(1, Ordering::Relaxed);
            None
        } else {
            let s = e.0;
            e.0 = 0;
            e.1 = now;
            Some(s as usize)
        }
    };
    let Some(suppressed) = suppressed else {
        return;
    };
    let build_id = option_env!("KVS3_BUILD_ID").unwrap_or("");
    let mut line = String::with_capacity(512);
    line.push_str(&format!(
        "{{\"ts\":{now},\"level\":\"{}\",\"event\":\"{}\",\"build_id\":\"{}\",\"instance_id\":\"{}\",\"boot_id\":\"{}\",\"ns\":\"{}\",\"job_id\":{},\"req16\":\"{}\",\"key16\":\"{}\",\"ep\":\"{}\",\"status\":\"{}\",\"s3_request_id\":\"{}\",\"timeline\":{},\"seq\":{},\"suppressed\":{},\"msg\":\"{}\"",
        esc(level, 16),
        esc(event, 64),
        esc(build_id, 64),
        esc(ctx.instance_id, 64),
        esc(ctx.boot_id, 32),
        esc(ctx.ns, 64),
        ctx.job_id,
        esc(ctx.req16, 16),
        esc(ctx.key16, 16),
        esc(ctx.ep, 64),
        esc(ctx.status, 32),
        esc(ctx.s3_request_id, 64),
        ctx.timeline,
        ctx.seq,
        suppressed,
        esc(msg, 256)
    ));
    if !kv.is_empty() {
        line.push_str(",\"kv\":{");
        for (i, (k, v)) in kv.iter().take(12).enumerate() {
            if i > 0 {
                line.push(',');
            }
            line.push_str(&format!("\"{}\":\"{}\"", esc(k, 32), esc(v, 64)));
        }
        line.push('}');
    }
    line.push('}');
    if line.len() > 3072 {
        line.truncate(3072);
        if !line.ends_with('}') {
            line.push('}');
        }
    }
    eprintln!("{line}");
}

/// Compatibility flat helper (engine logging wrapper).
pub fn log_event_flat(
    event: &str,
    level: &str,
    msg: &str,
    req16: &str,
    key16: &str,
    ep: &str,
    status: &str,
) {
    let ctx = LogCtx {
        req16,
        key16,
        ep,
        status,
        ..Default::default()
    };
    log_event(event, level, &ctx, msg, &[]);
}

/// Bounded structured fallback for legacy free-form messages.
pub fn log_raw(msg: String) {
    let ctx = LogCtx::default();
    log_event("log", "info", &ctx, &msg, &[]);
}

#[cfg(test)]
#[path = "tests/obs.rs"]
mod tests;
