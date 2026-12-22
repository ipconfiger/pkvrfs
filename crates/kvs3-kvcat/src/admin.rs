use kvs3_common::proto::{FlagsRequest, RetireResponse};

use crate::state::KvcatState;

pub fn set_instance_flags(
    state: &KvcatState,
    id: &str,
    flags: &FlagsRequest,
) -> Result<(bool, bool), String> {
    state
        .set_flags(id, flags)
        .ok_or_else(|| format!("unknown instance {id}"))
}

pub async fn bump_epoch(state: &KvcatState) -> Result<u64, String> {
    state.bump_epoch_persisted().await
}

pub fn retire_ns(state: &KvcatState, ns: &str, now_ms: u64) -> RetireResponse {
    RetireResponse {
        tombstoned: state.retire(ns, now_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kvs3_common::proto::HeartbeatRequest;

    use crate::config::Config;

    fn state() -> KvcatState {
        KvcatState::new(
            Config {
                s3_endpoint: "http://127.0.0.1:9100".into(),
                s3_bucket: "kv".into(),
                kvcat_meta_bucket: "meta".into(),
                ..Default::default()
            },
            None,
        )
    }

    #[tokio::test]
    async fn admin_wrappers() {
        let s = state();
        let hb = HeartbeatRequest {
            ns: "n".into(),
            ..Default::default()
        };
        s.heartbeat("i1", &hb, 100);
        let r = set_instance_flags(
            &s,
            "i1",
            &FlagsRequest {
                read_enabled: Some(false),
                write_enabled: Some(false),
            },
        );
        assert_eq!(r, Ok((false, false)));
        assert!(set_instance_flags(&s, "missing", &FlagsRequest::default()).is_err());
        assert_eq!(bump_epoch(&s).await.unwrap(), 1);
        let ret = retire_ns(&s, "n", 1000);
        assert_eq!(ret.tombstoned, 0);
    }
}
