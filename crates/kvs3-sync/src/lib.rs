//! Concurrency primitives shared by the engine and kvcat.
//!
//! Every module here goes through `shim` so the same state machine can run on
//! `std` in production and under `loom` for model checking. This crate has no
//! tokio dependency on purpose: under `--cfg loom` tokio drops its net/signal
//! modules, so model-checked state machines live here instead of in the
//! engine crate.

pub mod gate;
pub mod job_state;
pub mod lock;
pub mod publish;
pub mod shim;
pub mod slot_lease;

pub use gate::{GateGuard, PermitGate};
pub use job_state::{Edge, JobState, Word};
pub use lock::{lock_or_recover, Lock, RwLk};
pub use publish::PublishQueue;
pub use slot_lease::{FinishedLease, RowSlot, SlotLease};

#[cfg(test)]
#[path = "tests/slot_lease.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/job_state.rs"]
mod job_state_tests;

#[cfg(test)]
#[path = "tests/gate.rs"]
mod gate_tests;

#[cfg(test)]
#[path = "tests/publish.rs"]
mod publish_tests;
