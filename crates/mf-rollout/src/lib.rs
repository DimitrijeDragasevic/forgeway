//! Phase 3 Subsystem 5: Progressive canary SLO rollout analyzer (`Argo Rollouts`
//! `provider.web` + KEDA endpoint), bisecting speculative Merge Queue,
//! cross-language Test-Impact Selection (TIA), incident-to-PR release feedback,
//! and FinOps FOCUS 1.2 cost reconciler.

pub mod canary;
pub mod error;
pub mod finops_feedback;
pub mod merge_queue;
pub mod tia;

pub use canary::*;
pub use error::RolloutError;
pub use finops_feedback::*;
pub use merge_queue::*;
pub use tia::*;
