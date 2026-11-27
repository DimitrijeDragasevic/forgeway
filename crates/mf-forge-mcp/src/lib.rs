//! Subsystem 5: Local SQLite state & audit log, GitHub single-comment PR
//! proof adapter, and stateless `2026-07-28` MCP JSON-RPC server.

pub mod error;
pub mod github;
pub mod mcp;
pub mod store;

pub use error::ForgeMcpError;
pub use github::*;
pub use mcp::*;
pub use store::*;
