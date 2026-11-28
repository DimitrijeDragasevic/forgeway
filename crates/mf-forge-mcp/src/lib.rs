//! Subsystem 2 & 5: Local SQLite state & signed change log store, live GitHub &
//! GitLab REST PR/MR proof adapters, Slack ChatOps interactive approvals, and
//! stateless `2026-07-28` MCP JSON-RPC server.

pub mod error;
pub mod forge_client;
pub mod github;
pub mod mcp;
pub mod slack;
pub mod store;

pub use error::ForgeMcpError;
pub use forge_client::*;
pub use github::*;
pub use mcp::*;
pub use slack::*;
pub use store::*;
