//! Phase 2 Subsystem 3 & Production P6: Embedded air-gapped React + Vite Web Console + PWA (`makefast ui`),
//! RFC 8291 (`aes128gcm`) + RFC 8292 (`VAPID` `ES256`) Web Push engine,
//! and `ratatui` Terminal UI (`makefast tui`).

pub mod error;
pub mod test_runner;
pub mod tui;
pub mod web;
pub mod web_push;

pub use error::UiError;
pub use test_runner::{execute_workspace_test_replay, inspect_workspace_test_source};
pub use tui::{
    draw_dashboard, draw_dashboard_with_alarms, draw_dashboard_with_alarms_and_status,
    render_snapshot_headless, render_snapshot_with_alarms_headless, run_tui_interactive,
    run_tui_interactive_with_alarms, AlarmProvider, TuiApp, TuiTab,
};
pub use web::{
    start_interactive_ui_server, start_interactive_ui_server_with_options,
    start_interactive_ui_server_with_vapid, start_ui_server,
    AckAlarmRequest, ApprovePrRequest, ConsoleDistAssets, ConsoleExtendedSnapshot,
    DestroyForkRequest, ExtendedConsoleSnapshot, InteractiveConsoleHandler,
    PushSubscriptionRegistry, PushSubscriptionRequest, SnapshotProvider, UiServerHandle,
    CONTENT_SECURITY_POLICY, ICON_SVG, INDEX_HTML, MANIFEST_JSON, MAX_UI_CONCURRENT_CONNECTIONS,
    MAX_UI_POST_BODY_BYTES, SERVICE_WORKER_JS, UI_HEADER_READ_TIMEOUT,
};
pub use web_push::{
    decrypt_web_push_rfc8291, encrypt_web_push_rfc8291, extract_push_origin, is_forbidden_push_ip,
    validate_push_subscription_request, validate_subscriber_keys,
    verify_vapid_authorization_header, PushBroadcastReport, PushDeliveryStatus,
    PushSubscriptionStore, SubscriberPushKeys, VapidClaims, VapidKeyPair, WebPushClient,
    AES128GCM_HEADER_LEN, DEFAULT_PUSH_TTL_SECS, MAX_PUSH_ENDPOINT_BYTES,
    MAX_PUSH_ERROR_BODY_BYTES, MAX_PUSH_STORE_ROWS, MAX_WEB_PUSH_PLAINTEXT_BYTES,
    WEB_PUSH_RECORD_SIZE,
};
