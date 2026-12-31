//! Engine logging facade: forwards to the shared EN-22 structured logger
//! (`kvs3_common::obs`) so engine and kvcat emit the same JSON schema.

pub use kvs3_common::obs::{log_dropped_total, log_event_flat, log_raw};

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct CapturedLog {
    pub event: String,
    pub level: String,
    pub msg: String,
    pub req16: String,
    pub key16: String,
    pub ep: String,
    pub status: String,
}

#[cfg(test)]
static TEST_CAPTURE: std::sync::Mutex<Vec<CapturedLog>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn test_captured() -> Vec<CapturedLog> {
    TEST_CAPTURE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

pub fn log_event(
    event: &str,
    level: &str,
    msg: &str,
    req16: &str,
    key16: &str,
    ep: &str,
    status: &str,
) {
    #[cfg(test)]
    TEST_CAPTURE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(CapturedLog {
            event: event.to_string(),
            level: level.to_string(),
            msg: msg.to_string(),
            req16: req16.to_string(),
            key16: key16.to_string(),
            ep: ep.to_string(),
            status: status.to_string(),
        });
    log_event_flat(event, level, msg, req16, key16, ep, status);
}
