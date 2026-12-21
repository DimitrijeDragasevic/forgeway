use std::fs;
use std::net::SocketAddr;
use std::time::Duration;

use mf_fork::{
    clone_directory_cow, is_stale_post_fork_connection_error, start_standin_server, ForkError,
    ShadowMasker, StandinCallLogEntry, StandinServerConfig,
};
use mf_protocol::{ForkStandinRule, StorageBackendKind, StorageBackendPreference};
use proptest::prelude::*;

fn arb_salt() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_:-]{4,24}"
}

fn arb_email() -> impl Strategy<Value = String> {
    (
        "[a-z][a-z0-9._-]{1,10}",
        "[a-z]{3,10}",
        prop_oneof![Just("io"), Just("dev"), Just("org"), Just("net")],
    )
        .prop_map(|(local, domain, tld)| format!("{local}@{domain}.{tld}"))
}

fn arb_us_phone() -> impl Strategy<Value = String> {
    (200u16..=999u16, 200u16..=999u16, 0u16..=9999u16)
        .prop_filter("avoid already-masked 555 exchange", |&(area, _, _)| {
            area != 555
        })
        .prop_map(|(area, exch, line)| format!("{area:03}-{exch:03}-{line:04}"))
}

fn arb_secret_token() -> impl Strategy<Value = String> {
    prop_oneof![
        "[0-9A-Z]{16}".prop_map(|s| format!("AKIA{s}")),
        "[A-Za-z0-9]{24}".prop_map(|s| format!("ghp_{s}")),
        "[A-Za-z0-9]{20}".prop_map(|s| format!("sk_live_{s}")),
    ]
}

fn arb_stale_signature() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("connection reset"),
        Just("ECONNRESET"),
        Just("broken pipe"),
        Just("EPIPE"),
        Just("connection aborted"),
        Just("ECONNABORTED"),
        Just("unexpected EOF"),
        Just("early eof"),
        Just("server closed the connection"),
        Just("connection closed"),
        Just("terminating connection"),
        Just("admin shutdown"),
        Just("socket closed"),
        Just("stale connection"),
    ]
}

fn arb_non_stale_app_error() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("ERROR: duplicate key value violates unique constraint \"users_pkey\"".to_string()),
        Just("ERROR: syntax error at or near \"SELCT\"".to_string()),
        Just("ERROR: permission denied for table billing_invoices".to_string()),
        Just("ERROR: relation \"orders\" does not exist".to_string()),
        Just("ERROR: division by zero".to_string()),
        Just("ERROR: invalid input syntax for type uuid".to_string()),
        Just("validation failed: missing required field email".to_string()),
        Just("HTTP 404 Not Found: resource does not exist".to_string()),
        Just("HTTP 422 Unprocessable Entity: negative amount".to_string()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn shadow_masker_is_deterministic_salt_sensitive_idempotent_and_never_leaks_pii(
        salt_a in arb_salt(),
        salt_b in arb_salt(),
        email in arb_email(),
        phone in arb_us_phone(),
        token in arb_secret_token(),
    ) {
        prop_assume!(salt_a != salt_b);

        let payload = format!("user={email} phone={phone} token={token}");
        let masker_a1 = ShadowMasker::new(&salt_a);
        let masker_a2 = ShadowMasker::new(&salt_a);
        let masker_b = ShadowMasker::new(&salt_b);

        // Determinism: same (salt, input) always yields identical output and counts.
        let (out_a1, fields_a1, secrets_a1) = masker_a1.mask_str(&payload);
        let (out_a2, fields_a2, secrets_a2) = masker_a2.mask_str(&payload);
        prop_assert_eq!(&out_a1, &out_a2);
        prop_assert_eq!(fields_a1, fields_a2);
        prop_assert_eq!(secrets_a1, secrets_a2);
        prop_assert!(fields_a1 >= 2, "expected email + phone masked, got {fields_a1}");
        prop_assert!(secrets_a1 >= 1, "expected token scrubbed, got {secrets_a1}");

        // Confidentiality: original email, phone, and token never appear in masked output.
        prop_assert!(!out_a1.contains(&email), "email `{email}` leaked into `{out_a1}`");
        prop_assert!(!out_a1.contains(&phone), "phone `{phone}` leaked into `{out_a1}`");
        prop_assert!(!out_a1.contains(&token), "token `{token}` leaked into `{out_a1}`");

        // Salt sensitivity: distinct salts yield distinct masked outputs.
        let (out_b, _, _) = masker_b.mask_str(&payload);
        prop_assert_ne!(&out_a1, &out_b, "different salts must produce different pseudonymized outputs");

        // Idempotency: re-masking already masked output makes zero changes.
        let (out_again, fields_again, secrets_again) = masker_a1.mask_str(&out_a1);
        prop_assert_eq!(&out_again, &out_a1);
        prop_assert_eq!(fields_again, 0);
        prop_assert_eq!(secrets_again, 0);
    }

    #[test]
    fn stale_post_fork_connection_error_classification_invariants(
        prefix in "[a-zA-Z0-9 _:()/-]{0,24}",
        stale_sig in arb_stale_signature(),
        suffix in "[a-zA-Z0-9 _:()/-]{0,24}",
        app_err in arb_non_stale_app_error(),
        noise_num in 0u32..100_000u32,
    ) {
        let stale_msg = format!("{prefix} {stale_sig} {suffix}");
        prop_assert!(
            is_stale_post_fork_connection_error(&stale_msg),
            "expected stale error classification for `{stale_msg}`"
        );
        prop_assert!(
            is_stale_post_fork_connection_error(&stale_msg.to_ascii_uppercase()),
            "stale classification must be case-insensitive"
        );

        let non_stale_msg = format!("{app_err} (code={noise_num})");
        prop_assert!(
            !is_stale_post_fork_connection_error(&non_stale_msg),
            "application error `{non_stale_msg}` must NOT be classified as stale connection reset"
        );
    }

    #[test]
    fn storage_backend_auto_never_silently_selects_hardlink_copy(
        file_contents in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..=64), 1..=4),
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let src = temp.path().join("src");
        fs::create_dir_all(&src).expect("create src");

        let mut expected_logical = 0u64;
        for (idx, bytes) in file_contents.iter().enumerate() {
            fs::write(src.join(format!("file_{idx}.bin")), bytes).expect("write fixture");
            expected_logical += bytes.len() as u64;
        }

        // Invariant 1: `Auto` must either succeed with a genuine CoW backend OR return
        // `ForkError::BackendFailed` — it must NEVER silently select `HardlinkCopy`.
        let auto_dst = temp.path().join("auto-dst");
        match clone_directory_cow(&src, &auto_dst, StorageBackendPreference::Auto) {
            Ok((kind, logical, _delta)) => {
                prop_assert_ne!(
                    kind,
                    StorageBackendKind::HardlinkCopy,
                    "StorageBackendPreference::Auto must never silently fall back to HardlinkCopy"
                );
                prop_assert_eq!(logical, expected_logical);
            }
            Err(ForkError::BackendFailed { backend, reason }) => {
                prop_assert_eq!(backend, "auto");
                prop_assert!(
                    reason.contains("Silent full copy/hardlink fallback is disabled"),
                    "unexpected auto failure reason: {reason}"
                );
            }
            Err(other) => {
                prop_assert!(false, "unexpected error from Auto clone: {other}");
            }
        }

        // Invariant 2: Requesting a filesystem backend unsupported by this host must fail
        // with `BackendFailed` rather than silently falling back to `HardlinkCopy`.
        let unsupported_pref = if cfg!(target_os = "macos") {
            StorageBackendPreference::Btrfs
        } else {
            StorageBackendPreference::Apfs
        };
        let unsupported_dst = temp.path().join("unsupported-dst");
        let unsupported_res = clone_directory_cow(&src, &unsupported_dst, unsupported_pref);
        prop_assert!(
            matches!(unsupported_res, Err(ForkError::BackendFailed { .. })),
            "unsupported CoW backend must return BackendFailed, got {unsupported_res:?}"
        );

        // Invariant 3: Explicit `Copy` selects `HardlinkCopy` and preserves exact bytes.
        let copy_dst = temp.path().join("copy-dst");
        let (copy_kind, copy_logical, _) =
            clone_directory_cow(&src, &copy_dst, StorageBackendPreference::Copy)
                .expect("explicit Copy backend succeeds");
        prop_assert_eq!(copy_kind, StorageBackendKind::HardlinkCopy);
        prop_assert_eq!(copy_logical, expected_logical);
        for (idx, bytes) in file_contents.iter().enumerate() {
            let copied = fs::read(copy_dst.join(format!("file_{idx}.bin"))).expect("read copied");
            prop_assert_eq!(&copied, bytes);
        }
    }
}

// ---------------------------------------------------------------------------
// Differential Test: Direct HTTP stand-in vs. HTTPS CONNECT MITM via Fork CA
// ---------------------------------------------------------------------------

#[tokio::test]
async fn differential_direct_http_vs_https_connect_mitm_standin_parity() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let dir = tempfile::tempdir().expect("tempdir");
    let log_path = dir.path().join("egress.jsonl");
    let ca_path = dir.path().join("fork-ca.pem");

    let rules = vec![
        ForkStandinRule {
            host_pattern: "payments.example.test".to_string(),
            path_prefix: "/v1/charges".to_string(),
            status: 201,
            content_type: "application/json".to_string(),
            body: r#"{"id":"ch_diff_001","status":"captured","amount":4200}"#.to_string(),
        },
        ForkStandinRule {
            host_pattern: "notify.example.test".to_string(),
            path_prefix: "/hooks/send".to_string(),
            status: 202,
            content_type: "text/plain".to_string(),
            body: "accepted-by-standin".to_string(),
        },
    ];

    let handle = start_standin_server(StandinServerConfig {
        bind_addr: "127.0.0.1:0".parse::<SocketAddr>().expect("bind addr"),
        log_path: Some(log_path.clone()),
        ca_cert_out: Some(ca_path.clone()),
        rules,
        strict_599: false,
    })
    .await
    .expect("start standin server");

    assert!(ca_path.exists(), "fork CA PEM must be written to disk");
    let ca_cert = reqwest::Certificate::from_pem(handle.ca_cert_pem().as_bytes())
        .expect("parse ephemeral fork CA PEM");

    let direct_http_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build direct HTTP client");

    let https_mitm_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(handle.base_url()).expect("configure HTTPS proxy"))
        .add_root_certificate(ca_cert)
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build HTTPS CONNECT MITM client");

    let test_cases = [
        ("POST", "payments.example.test", "/v1/charges?currency=usd"),
        ("GET", "notify.example.test", "/hooks/send/email"),
        ("GET", "unmatched.example.test", "/v1/status"),
    ];

    for (method, host, path) in test_cases {
        // 1. Direct HTTP request to stand-in server with explicit Host header.
        let direct_url = format!("{}{}", handle.base_url(), path);
        let direct_req = match method {
            "POST" => direct_http_client
                .post(&direct_url)
                .header(reqwest::header::HOST, host)
                .body(r#"{"amount":4200}"#),
            _ => direct_http_client
                .get(&direct_url)
                .header(reqwest::header::HOST, host),
        };
        let direct_resp = direct_req.send().await.expect("direct HTTP stand-in call");
        let direct_status = direct_resp.status().as_u16();
        let direct_ct = direct_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let direct_standin_hdr = direct_resp
            .headers()
            .get("x-makefast-standin")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let direct_body = direct_resp.text().await.expect("direct HTTP body");

        // 2. HTTPS CONNECT MITM request through the exact same stand-in server + ephemeral fork CA.
        let https_url = format!("https://{host}{path}");
        let mitm_req = match method {
            "POST" => https_mitm_client
                .post(&https_url)
                .body(r#"{"amount":4200}"#),
            _ => https_mitm_client.get(&https_url),
        };
        let mitm_resp = mitm_req
            .send()
            .await
            .expect("HTTPS CONNECT MITM stand-in call");
        let mitm_status = mitm_resp.status().as_u16();
        let mitm_ct = mitm_resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mitm_standin_hdr = mitm_resp
            .headers()
            .get("x-makefast-standin")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let mitm_body = mitm_resp.text().await.expect("HTTPS MITM body");

        assert_eq!(
            direct_status, mitm_status,
            "status mismatch for {method} {host}{path}"
        );
        assert_eq!(
            direct_ct, mitm_ct,
            "content-type header mismatch for {method} {host}{path}"
        );
        assert_eq!(
            direct_standin_hdr.as_deref(),
            Some("true"),
            "direct response must carry x-makefast-standin: true"
        );
        assert_eq!(
            direct_standin_hdr, mitm_standin_hdr,
            "x-makefast-standin header mismatch for {method} {host}{path}"
        );
        assert_eq!(
            direct_body, mitm_body,
            "body mismatch for {method} {host}{path}"
        );
    }

    handle.shutdown().await;

    // 3. Verify JSONL egress log captured identical pairs of entries for every (direct, MITM) request.
    let raw_log = fs::read_to_string(&log_path).expect("read egress JSONL log");
    let entries: Vec<StandinCallLogEntry> = raw_log
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid StandinCallLogEntry JSON"))
        .collect();
    assert_eq!(
        entries.len(),
        test_cases.len() * 2,
        "expected 2 JSONL log entries per test case (direct HTTP + HTTPS CONNECT MITM)"
    );

    for pair in entries.as_chunks::<2>().0 {
        let direct_entry = &pair[0];
        let mitm_entry = &pair[1];
        assert_eq!(direct_entry.method, mitm_entry.method);
        assert_eq!(direct_entry.host, mitm_entry.host);
        assert_eq!(direct_entry.path, mitm_entry.path);
        assert_eq!(direct_entry.status, mitm_entry.status);
        assert_eq!(direct_entry.standin, mitm_entry.standin);
        assert_eq!(direct_entry.matched_rule, mitm_entry.matched_rule);
        assert!(direct_entry.standin);
    }

    // 4. Also verify strict_599 mode produces identical 599 status, body, headers, and JSONL logs
    // for direct HTTP vs. HTTPS CONNECT MITM on unmatched egress.
    let strict_log_path = dir.path().join("strict-egress.jsonl");
    let strict_handle = start_standin_server(StandinServerConfig {
        bind_addr: "127.0.0.1:0".parse::<SocketAddr>().expect("bind addr"),
        log_path: Some(strict_log_path.clone()),
        ca_cert_out: None,
        rules: vec![],
        strict_599: true,
    })
    .await
    .expect("start strict standin");

    let strict_ca = reqwest::Certificate::from_pem(strict_handle.ca_cert_pem().as_bytes())
        .expect("parse strict CA");
    let strict_mitm_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::https(strict_handle.base_url()).expect("strict proxy"))
        .add_root_certificate(strict_ca)
        .timeout(Duration::from_secs(5))
        .build()
        .expect("strict MITM client");

    let d_resp = direct_http_client
        .get(format!("{}/unrecorded/path", strict_handle.base_url()))
        .header(reqwest::header::HOST, "blocked.example.test")
        .send()
        .await
        .expect("direct strict 599");
    let m_resp = strict_mitm_client
        .get("https://blocked.example.test/unrecorded/path")
        .send()
        .await
        .expect("MITM strict 599");

    assert_eq!(d_resp.status().as_u16(), 599);
    assert_eq!(m_resp.status().as_u16(), 599);
    assert_eq!(
        d_resp.headers().get("x-makefast-standin"),
        m_resp.headers().get("x-makefast-standin")
    );
    assert_eq!(
        d_resp.text().await.expect("direct 599 body"),
        m_resp.text().await.expect("mitm 599 body")
    );

    strict_handle.shutdown().await;

    let strict_entries: Vec<StandinCallLogEntry> = fs::read_to_string(&strict_log_path)
        .expect("read strict egress log")
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("valid strict log entry"))
        .collect();
    assert_eq!(strict_entries.len(), 2);
    assert_eq!(strict_entries[0].method, strict_entries[1].method);
    assert_eq!(strict_entries[0].host, strict_entries[1].host);
    assert_eq!(strict_entries[0].path, strict_entries[1].path);
    assert_eq!(strict_entries[0].status, 599);
    assert_eq!(strict_entries[0].status, strict_entries[1].status);
    assert_eq!(strict_entries[0].matched_rule, None);
    assert_eq!(strict_entries[1].matched_rule, None);
}
