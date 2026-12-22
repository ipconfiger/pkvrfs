// P3 gated RDMA GET support. The HTTP path never produces release tokens.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RdmaState {
    pub enabled: bool,
}

impl RdmaState {
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    pub fn release_token_for(&self, failed: bool) -> u64 {
        if self.enabled && failed {
            1
        } else {
            0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_path_has_no_release_tokens() {
        let s = RdmaState::default();
        assert_eq!(s.release_token_for(false), 0);
        assert_eq!(s.release_token_for(true), 0);
        let r = RdmaState::new(true);
        assert_eq!(r.release_token_for(false), 0);
        assert_eq!(r.release_token_for(true), 1);
    }
}
