//! Engine logging facade: forwards to the shared EN-22 structured logger
//! (`kvs3_common::obs`) so engine and kvcat emit the same JSON schema.

pub use kvs3_common::obs::{log_dropped_total, log_event_flat, log_raw};

pub fn log_event(
    event: &str,
    level: &str,
    msg: &str,
    req16: &str,
    key16: &str,
    ep: &str,
    status: &str,
) {
    log_event_flat(event, level, msg, req16, key16, ep, status);
}
