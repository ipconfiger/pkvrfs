// SigV4 verification helpers live in sigv4.rs so signer and verifier share the
// canonical request constructor. This module re-exports them for mocks3.
pub use super::sigv4::{verify_request, ParsedAuth, SigError};
