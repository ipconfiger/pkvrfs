//! kvs3-bench: zero-copy S3 peer, null receiver, host sampler and rules.
//!
//! Linux-only implementations live in the modules below; other platforms get
//! stub binaries that print a message and exit non-zero so workspace checks
//! still succeed on developer machines.

#[cfg(target_os = "linux")]
pub mod bodies;
#[cfg(target_os = "linux")]
pub mod hostcpu;
#[cfg(target_os = "linux")]
pub mod rules;
#[cfg(target_os = "linux")]
pub mod server;
