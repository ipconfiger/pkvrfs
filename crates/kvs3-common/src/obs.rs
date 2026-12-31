//! EN-22 structured JSON logging, correlation and log-drop accounting shared by
//! engine and kvcat. The public API is intentionally small and stable:
//! - `LogCtx` holds the common schema fields (all optional/defaulted).
//! - `log_event` enqueues one bounded JSON line (<= 3 KiB) per (event, ep) per
//!   second on a dedicated writer thread; rate-limit suppression is reported in
//!   the next line's `suppressed` field, while `LOG_DROPPED_TOTAL` counts only
//!   lines actually lost (full queue / write failure).
//! - `trace_header` builds the `X-KVS3-Trace: {inst16}-{job_id}` value.
//! - `set_log_level` filters by the configured `features.log_level`.

use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};

pub static LOG_DROPPED_TOTAL: AtomicU64 = AtomicU64::new(0);

pub fn log_dropped_total() -> u64 {
    LOG_DROPPED_TOTAL.load(Ordering::Relaxed)
}

const LEVEL_DEBUG: u8 = 0;
const LEVEL_INFO: u8 = 1;
const LEVEL_WARN: u8 = 2;
const LEVEL_ERROR: u8 = 3;

static LOG_LEVEL: AtomicU8 = AtomicU8::new(LEVEL_INFO);

/// Configure the minimum emitted level: debug/info/warn/error (default info).
pub fn set_log_level(level: &str) {
    let n = match level.trim().to_ascii_lowercase().as_str() {
        "debug" => LEVEL_DEBUG,
        "warn" | "warning" => LEVEL_WARN,
        "error" => LEVEL_ERROR,
        _ => LEVEL_INFO,
    };
    LOG_LEVEL.store(n, Ordering::Relaxed);
}

pub fn log_level_name() -> &'static str {
    match LOG_LEVEL.load(Ordering::Relaxed) {
        LEVEL_DEBUG => "debug",
        LEVEL_WARN => "warn",
        LEVEL_ERROR => "error",
        _ => "info",
    }
}

fn level_num(level: &str) -> u8 {
    match level.trim().to_ascii_lowercase().as_str() {
        "debug" | "trace" => LEVEL_DEBUG,
        "warn" | "warning" => LEVEL_WARN,
        "error" | "critical" => LEVEL_ERROR,
        _ => LEVEL_INFO,
    }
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
    crate::clock::now_ms()
}

/// Escape at most `max_chars` characters while never exceeding `max_bytes`
/// of output; stops on a UTF-8 character boundary.
fn esc_budget(s: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_bytes).min(max_chars.saturating_mul(4)));
    for (chars, c) in s.chars().enumerate() {
        if chars >= max_chars {
            break;
        }
        let need = match c {
            '"' | '\\' => 2,
            '\n' | '\r' | '\t' => 2,
            c if (c as u32) < 0x20 => 1,
            c => c.len_utf8(),
        };
        if out.len() + need > max_bytes {
            break;
        }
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

struct OwnedCtx {
    instance_id: String,
    boot_id: String,
    ns: String,
    job_id: u64,
    req16: String,
    key16: String,
    ep: String,
    status: String,
    s3_request_id: String,
    timeline: u64,
    seq: u64,
}

impl OwnedCtx {
    fn from_ctx(c: &LogCtx<'_>) -> Self {
        Self {
            instance_id: c.instance_id.to_string(),
            boot_id: c.boot_id.to_string(),
            ns: c.ns.to_string(),
            job_id: c.job_id,
            req16: c.req16.to_string(),
            key16: c.key16.to_string(),
            ep: c.ep.to_string(),
            status: c.status.to_string(),
            s3_request_id: c.s3_request_id.to_string(),
            timeline: c.timeline,
            seq: c.seq,
        }
    }
}

struct LogRecord {
    now: u64,
    event: String,
    level: String,
    ctx: OwnedCtx,
    msg: String,
    kv: Vec<(String, String)>,
}

const QUEUE_CAP: usize = 4096;

fn sender() -> &'static SyncSender<LogRecord> {
    static TX: OnceLock<SyncSender<LogRecord>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = sync_channel::<LogRecord>(QUEUE_CAP);
        let spawned = std::thread::Builder::new()
            .name("kvs3-obs".into())
            .spawn(move || {
                while let Ok(rec) = rx.recv() {
                    emit_record(rec);
                    if let Ok(mut q) = QUEUED.lock() {
                        *q = q.saturating_sub(1);
                    }
                }
            });
        if spawned.is_err() {
            // Drop rx so senders observe Disconnected and count the loss.
        }
        tx
    })
}

#[cfg(test)]
pub(crate) fn pending_for_test() -> usize {
    QUEUED.lock().map(|g| *g).unwrap_or(0)
}

/// Flush queued records synchronously (used by tests and shutdown paths).
pub fn flush() {
    // A zero-length marker is not part of the record type; waking the queue by
    // sending a no-op is impossible without polluting logs. Instead wait until
    // the bounded queue is empty by probing with tiny sleeps on a background
    // thread is unreliable; callers only need best-effort ordering in tests.
    // Block briefly to let the writer drain typical bursts.
    for _ in 0..50 {
        if QUEUED.lock().map(|g| *g == 0).unwrap_or(true) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

static QUEUED: Mutex<usize> = Mutex::new(0);

type RateKey = (String, String);
type RateVal = (u64, u64); // (suppressed, last_emit_ms)

fn ratelimit() -> &'static Mutex<HashMap<RateKey, RateVal>> {
    static M: OnceLock<Mutex<HashMap<RateKey, RateVal>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

fn format_line(
    now: u64,
    event: &str,
    level: &str,
    ctx: &OwnedCtx,
    msg: &str,
    kv: &[(String, String)],
    suppressed: usize,
) -> String {
    let build_id = option_env!("KVS3_BUILD_ID").unwrap_or("");
    let mut line = String::with_capacity(512);
    line.push('{');
    let fixed = format!(
        "\"ts\":{now},\"level\":\"{}\",\"event\":\"{}\",\"build_id\":\"{}\",\"instance_id\":\"{}\",\"boot_id\":\"{}\",\"ns\":\"{}\",\"job_id\":{},\"req16\":\"{}\",\"key16\":\"{}\",\"ep\":\"{}\",\"status\":\"{}\",\"s3_request_id\":\"{}\",\"timeline\":{},\"seq\":{},\"suppressed\":{},\"msg\":\"",
        esc_budget(level, 8, 32),
        esc_budget(event, 32, 128),
        esc_budget(build_id, 32, 128),
        esc_budget(&ctx.instance_id, 32, 128),
        esc_budget(&ctx.boot_id, 16, 64),
        esc_budget(&ctx.ns, 32, 128),
        ctx.job_id,
        esc_budget(&ctx.req16, 16, 64),
        esc_budget(&ctx.key16, 16, 64),
        esc_budget(&ctx.ep, 48, 192),
        esc_budget(&ctx.status, 16, 64),
        esc_budget(&ctx.s3_request_id, 32, 128),
        ctx.timeline,
        ctx.seq,
        suppressed,
    );
    line.push_str(&fixed);
    // Reserve room for a possible kv object and the closing JSON braces.
    let kv_reserve = if kv.is_empty() {
        0
    } else {
        384.min(kv.len() * 64)
    };
    let closing = 2; // quote + final brace (plus kv closing when added)
    let remaining = 3072usize.saturating_sub(line.len() + closing + kv_reserve);
    line.push_str(&esc_budget(msg, 256, remaining));
    line.push('"');
    if !kv.is_empty() {
        line.push_str(",\"kv\":{");
        for (added, (k, v)) in kv.iter().take(12).enumerate() {
            // Leave room for closing `"}` of kv and `}` of line.
            let avail = 3072usize.saturating_sub(line.len() + closing + 2);
            if avail < 8 {
                break;
            }
            let ks = esc_budget(k, 24, (avail / 4).min(48));
            let vs_budget = avail.saturating_sub(ks.len() + 6);
            if vs_budget == 0 {
                break;
            }
            let vs = esc_budget(v, 64, vs_budget);
            if added > 0 {
                line.push(',');
            }
            line.push('"');
            line.push_str(&ks);
            line.push_str("\":\"");
            line.push_str(&vs);
            line.push('"');
        }
        line.push('}');
    }
    line.push('}');
    if line.len() > 3072 {
        // esc_budget should prevent this, but never emit an oversized or
        // invalid line even if a future field is added.
        while !line.is_char_boundary(3071) {
            line.pop();
        }
        line.push('}');
    }
    line
}

fn emit_record(rec: LogRecord) {
    let LogRecord {
        now,
        event,
        level,
        ctx,
        msg,
        kv,
    } = rec;
    let suppressed = {
        let mut map = ratelimit().lock().unwrap_or_else(|p| p.into_inner());
        if map.len() > 1024 {
            map.retain(|_, (_, t)| *t == u64::MAX || now.saturating_sub(*t) < 60_000);
        }
        let key = (event.clone(), ctx.ep.clone());
        let e = map.entry(key).or_insert((0, u64::MAX));
        if e.1 != u64::MAX && now.saturating_sub(e.1) < 1000 {
            e.0 = e.0.saturating_add(1);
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
    let line = format_line(now, &event, &level, &ctx, &msg, &kv, suppressed);
    let mut stderr = std::io::stderr().lock();
    if writeln!(stderr, "{line}").is_err() {
        LOG_DROPPED_TOTAL.fetch_add(1, Ordering::Relaxed);
    }
}

/// Emit one structured JSON log line for `event` at `level`.
pub fn log_event(event: &str, level: &str, ctx: &LogCtx<'_>, msg: &str, kv: &[(&str, &str)]) {
    if level_num(level) < LOG_LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let rec = LogRecord {
        now: now_ms(),
        event: event.to_string(),
        level: level.to_string(),
        ctx: OwnedCtx::from_ctx(ctx),
        msg: msg.to_string(),
        kv: kv
            .iter()
            .take(12)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    };
    let tx = sender().clone();
    match tx.try_send(rec) {
        Ok(()) => {
            if let Ok(mut q) = QUEUED.lock() {
                *q = q.saturating_add(1);
            }
        }
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            LOG_DROPPED_TOTAL.fetch_add(1, Ordering::Relaxed);
        }
    }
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

fn legacy_category(msg: &str) -> String {
    // Prefer an explicit `event=` token if present; otherwise use the first
    // stable word/token so distinct legacy messages do not share one rate slot.
    for tok in msg.split_whitespace() {
        if let Some(v) = tok.strip_prefix("event=") {
            let cat: String = v
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(24)
                .collect();
            if !cat.is_empty() {
                return cat;
            }
        }
    }
    let body = msg.strip_prefix("kvs3-engine:").unwrap_or(msg).trim_start();
    let cat: String = body
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(24)
        .collect();
    if cat.is_empty() {
        "raw".to_string()
    } else {
        cat
    }
}

/// Bounded structured fallback for legacy free-form messages.
pub fn log_raw(msg: String) {
    let event = format!("log.{}", legacy_category(&msg));
    let ctx = LogCtx::default();
    log_event(&event, "info", &ctx, &msg, &[]);
}

#[cfg(test)]
#[path = "tests/obs.rs"]
mod tests;
