//! Phase 2 Subsystem 3: Embedded air-gapped Web Console + PWA (`makefast ui`)
//! and `ratatui` Terminal UI (`makefast tui`).

pub mod error;
pub mod tui;
pub mod web;

pub use error::UiError;
pub use tui::{draw_dashboard, render_snapshot_headless, run_tui_interactive, TuiApp, TuiTab};
pub use web::{
    start_ui_server, SnapshotProvider, UiServerHandle, CONTENT_SECURITY_POLICY, ICON_SVG,
    INDEX_HTML, MANIFEST_JSON, SERVICE_WORKER_JS,
};
