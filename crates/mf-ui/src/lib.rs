//! Phase 2 Subsystem 3: Embedded air-gapped Web Console + PWA (`makefast ui`)
//! and `ratatui` Terminal UI (`makefast tui`).

pub mod error;
pub mod tui;
pub mod web;

pub use error::UiError;
pub use tui::{
    draw_dashboard, draw_dashboard_with_alarms, render_snapshot_headless,
    render_snapshot_with_alarms_headless, run_tui_interactive, TuiApp, TuiTab,
};
pub use web::{
    start_interactive_ui_server, start_ui_server, AckAlarmRequest, ApprovePrRequest,
    ConsoleExtendedSnapshot, DestroyForkRequest, InteractiveConsoleHandler,
    PushSubscriptionRegistry, PushSubscriptionRequest, SnapshotProvider, UiServerHandle,
    CONTENT_SECURITY_POLICY, ICON_SVG, INDEX_HTML, MANIFEST_JSON, MAX_UI_POST_BODY_BYTES,
    SERVICE_WORKER_JS,
};
