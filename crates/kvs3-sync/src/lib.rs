//! Concurrency primitives shared by the engine and kvcat.
//!
//! Every module here goes through `shim` so the same state machine can run on
//! `std` in production and under `loom` for model checking. This crate has no
//! tokio dependency on purpose: under `--cfg loom` tokio drops its net/signal
//! modules, so model-checked state machines live here instead of in the
//! engine crate.

pub mod shim;
pub mod slot_lease;

pub use slot_lease::SlotLease;

#[cfg(test)]
#[path = "tests/slot_lease.rs"]
mod tests;
