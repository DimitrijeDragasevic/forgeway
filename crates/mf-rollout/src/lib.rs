//! Progressive canary SLO rollout analyzer (`Argo Rollouts` `provider.web` + KEDA
//! endpoint), bisecting speculative Merge Queue, cross-language Test-Impact Selection (TIA),
//! Flaky-Test Quarantine Store, incident-to-PR release feedback, and FinOps FOCUS 1.2
//! cross-cloud (AWS / GCP / Azure) cost reconciler.

pub mod canary;
pub mod error;
pub mod finops_feedback;
pub mod flagd;
pub mod flaky_store;
pub mod merge_queue;
pub mod tia;

pub use canary::*;
pub use error::RolloutError;
pub use finops_feedback::*;
pub use flagd::*;
pub use flaky_store::*;
pub use merge_queue::*;
pub use tia::*;
