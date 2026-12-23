use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

#[cfg(target_os = "macos")]
use mf_fork::{allocate_free_loopback_port, teardown_sealed_network};
use mf_fork::{
    build_fork_namespace_manifest, build_fork_network_policy_manifest, extract_authority_host,
    host_matches_pattern, is_pid_alive, launch_fork_service, mask_pg_dump_sql,
    mask_secret_manifest, mask_sqlite_file, parse_criu_restored_pid, prepare_postgres_fork,
    remove_fork_storage_with_zfs_meta, render_macos_seatbelt_profile, resolve_non_root_uid_gid,
    sanitize_deployment_for_fork, start_standin_server, validate_pg_socket_dir,
    validate_zfs_clone_dataset, validate_zfs_snapshot_name, ComputeLaunchSpec, FirecrackerDriver,
    ForkCreateOptions, ForkError, ForkManager, ShadowMasker, StandinServerConfig,
};
use mf_protocol::{
    ForkComputeMode, ForkSpec, ForkStandinRule, StorageBackendKind, StorageBackendPreference,
};
use proptest::prelude::*;
use regex::Regex;
use rusqlite::Connection;
use serde_json::json;
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// 1. ZFS Metadata Validation & Host-Owned Storage
// ---------------------------------------------------------------------------

#[test]
fn zfs_identifier_validation_blocks_option_and_traversal_injection() {
    assert!(validate_zfs_clone_dataset("tank/mf_123_fork-a.1").is_ok());
    assert!(validate_zfs_snapshot_name("tank/data@mf_123_snap-1").is_ok());

    for bad_ds in [
        "",
        "-rf",
        "-pool/ds",
        "tank/../other",
        "tank/ds@snap",
        "/tank/ds",
        "tank/ds/",
        "tank/ds;rm -rf /",
        "tank/ds with space",
        "tank/ds\nline2",
    ] {
        assert!(
            validate_zfs_clone_dataset(bad_ds).is_err(),
            "clone_dataset `{bad_ds}` must be rejected"
        );
    }

    for bad_snap in [
        "",
        "tank/ds",
        "-tank/ds@snap",
        "tank/../ds@snap",
        "tank/ds@",
        "@snap",
        "tank/ds@a@b",
        "tank/ds@a/b",
        "tank/ds@snap;id",
    ] {
        assert!(
            validate_zfs_snapshot_name(bad_snap).is_err(),
            "snapshot_name `{bad_snap}` must be rejected"
        );
    }
}

#[test]
fn remove_fork_storage_rejects_malicious_host_zfs_metadata_and_manager_ignores_zfs_json() {
    let ws = tempdir().expect("tempdir");
    let state_dir = ws.path().join("state");
    let mgr = ForkManager::new(&state_dir).expect("init ForkManager");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(state_dir.join("forks"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "state_dir/forks must be 0o700");
    }

    let zfs_meta_path = mgr.fork_zfs_meta_path("bad-zfs-fork");
    assert!(zfs_meta_path.starts_with(state_dir.join("forks")));
    assert!(zfs_meta_path.to_string_lossy().ends_with(".zfs.json"));

    // Write a tampered ZFS metadata file with option injection; remove must fail closed.
    fs::write(
        &zfs_meta_path,
        r#"{"clone_dataset":"-f","snapshot_name":"tank/ds@snap"}"#,
    )
    .expect("write bad zfs meta");

    // `list_forks` must ignore `.zfs.json` files cleanly.
    assert!(mgr.list_forks().expect("list_forks").is_empty());

    let fake_fork_dir = ws.path().join("fork_dir");
    fs::create_dir_all(&fake_fork_dir).expect("mkdir fake_fork_dir");
    let err = remove_fork_storage_with_zfs_meta(
        &fake_fork_dir,
        StorageBackendKind::Zfs,
        Some(&zfs_meta_path),
    )
    .expect_err("malicious ZFS metadata must fail closed");
    assert!(matches!(err, ForkError::BackendFailed { .. }));
}

// ---------------------------------------------------------------------------
// 2. Fail-Closed Network Sealing, Options Default, & Seatbelt Hardening
// ---------------------------------------------------------------------------

#[test]
fn fork_create_options_default_fail_closed() {
    assert!(!ForkCreateOptions::default().allow_unsealed);
    assert!(!ForkCreateOptions::default().allow_copy_fallback);
    let parsed: ForkCreateOptions = serde_json::from_str("{}").expect("deserialize default");
    assert!(!parsed.allow_unsealed);
    assert!(!parsed.allow_copy_fallback);
}

#[test]
fn seatbelt_profile_is_deny_default_and_never_uses_wildcards() {
    let profile = render_macos_seatbelt_profile(
        Path::new("/private/tmp/mf-fork-a"),
        Path::new("/private/tmp/mf-priv-tmp"),
        &[15432, 18080],
    )
    .expect("render seatbelt profile");

    assert!(profile.contains("(deny default)"));
    assert!(!profile.contains("(allow default)"));
    assert!(!profile.contains("localhost:*"));
    assert!(!profile.contains("unix-socket"));
    assert!(
        profile.contains("(allow process-exec process-fork signal sysctl-read file-read-metadata")
    );
    assert!(profile.contains("(subpath \"/private/tmp/mf-fork-a\")"));
    assert!(profile.contains("(subpath \"/private/tmp/mf-priv-tmp\")"));
    assert!(profile.contains("(deny file-read* (regex #\"/\\.makefast/signing\\.seed$\"))"));
    assert!(profile.contains("(deny file-read* (regex #\"/\\.ssh(/|$)\"))"));
    assert!(profile.contains("(deny file-read* (regex #\"/\\.aws(/|$)\"))"));
    assert!(profile.contains("(allow network-outbound (remote ip \"localhost:15432\"))"));
    assert!(profile.contains("(allow network-outbound (remote ip \"localhost:18080\"))"));

    // Reject path injection into SBPL literals.
    assert!(
        render_macos_seatbelt_profile(Path::new("/tmp/bad\"quote"), Path::new("/tmp/ok"), &[],)
            .is_err()
    );
    assert!(
        render_macos_seatbelt_profile(Path::new("relative/path"), Path::new("/tmp/ok"), &[],)
            .is_err()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_seatbelt_live_blocks_reads_writes_signing_seed_and_unallowed_loopback_ports() {
    use mf_fork::{create_and_verify_sealed_network_with_options, SealedNetworkOptions};
    use std::process::Command;

    let ws = tempdir().expect("tempdir");
    let state_dir = ws.path().join("state");
    let fork_dir = ws.path().join("fork");
    fs::create_dir_all(fork_dir.join(".makefast")).expect("mkdir .makefast");
    fs::write(fork_dir.join(".makefast/signing.seed"), b"top-secret-seed").expect("write seed");
    fs::write(fork_dir.join("app.txt"), b"allowed-content").expect("write app.txt");

    let outside_secret = ws.path().join("outside_secret.txt");
    fs::write(&outside_secret, b"do-not-read").expect("write outside_secret");
    let outside_write = ws.path().join("outside_write.txt");

    let allowed_port = allocate_free_loopback_port().expect("allowed port");
    let denied_port = allocate_free_loopback_port().expect("denied port");

    let sealed = create_and_verify_sealed_network_with_options(
        "sb-live-hardening",
        &fork_dir,
        &SealedNetworkOptions {
            state_dir: Some(state_dir.clone()),
            allowed_loopback_ports: vec![allowed_port],
            ..Default::default()
        },
    )
    .expect("seal macos seatbelt");

    let sb_path = sealed
        .seatbelt_profile
        .as_ref()
        .expect("seatbelt profile path");
    assert!(
        sb_path.starts_with(state_dir.join("seatbelt")),
        "seatbelt.sb must reside inside host state_dir, got {}",
        sb_path.display()
    );
    assert!(
        !sb_path.starts_with(&fork_dir),
        "seatbelt.sb must NEVER reside inside writable fork_dir"
    );

    let run_py = |code: &str| -> bool {
        Command::new("/usr/bin/sandbox-exec")
            .arg("-f")
            .arg(sb_path)
            .args(["python3", "-c", code])
            .status()
            .is_ok_and(|s| s.success())
    };

    let canon_fork = fs::canonicalize(&fork_dir).unwrap();
    // Allowed: reading and writing inside fork_dir.
    assert!(run_py(&format!(
        "assert open({:?}).read() == 'allowed-content'",
        canon_fork.join("app.txt")
    )));
    assert!(run_py(&format!(
        "open({:?}, 'w').write('ok')",
        canon_fork.join("written.txt")
    )));

    // Denied: reading `.makefast/signing.seed` even inside fork_dir.
    assert!(!run_py(&format!(
        "open({:?}).read()",
        canon_fork.join(".makefast/signing.seed")
    )));

    // Denied: reading or writing outside fork_dir.
    assert!(!run_py(&format!("open({:?}).read()", outside_secret)));
    assert!(!run_py(&format!(
        "open({:?}, 'w').write('escaped')",
        outside_write
    )));
    assert!(!outside_write.exists());

    // Allowed: binding explicitly permitted loopback port.
    assert!(run_py(&format!(
        "import socket; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(('127.0.0.1', {allowed_port})); s.listen(1); s.close()"
    )));

    // Denied: binding an unallowed loopback port.
    assert!(!run_py(&format!(
        "import socket; s=socket.socket(); s.bind(('127.0.0.1', {denied_port})); s.listen(1); s.close()"
    )));

    // Denied: external network egress.
    assert!(!run_py(
        "import socket; socket.create_connection(('1.1.1.1', 443), timeout=1.0)"
    ));

    let priv_tmp = sealed.private_tmp_dir.clone().expect("private_tmp_dir");
    assert!(priv_tmp.is_dir());
    teardown_sealed_network(None, Some(sb_path));
    assert!(!sb_path.exists());
    assert!(!priv_tmp.exists());
}

// ---------------------------------------------------------------------------
// 3. Compute Process Env Clearing, Reaping, UID Check, & CRIU Teardown Safety
// ---------------------------------------------------------------------------

#[tokio::test]
async fn compute_process_clears_parent_secrets_rejects_bad_env_keys_and_reaps_children() {
    let (uid, gid) = resolve_non_root_uid_gid().expect("test runner is non-root");
    assert_ne!(uid, 0);
    assert_ne!(gid, 0);

    let ws = tempdir().expect("tempdir");
    let log_path = ws.path().join("env_dump.log");

    // Set a parent env secret that MUST NOT leak into the spawned fork process.
    std::env::set_var("MF_HARDENING_PARENT_SECRET", "do-not-inherit-me");

    // Unsealed launch without explicit opt-in must fail closed.
    let unsealed_refused = launch_fork_service(&ComputeLaunchSpec {
        fork_id: "env-test".to_string(),
        service_name: "unsealed-refused".to_string(),
        compute_mode: ForkComputeMode::Process,
        command: "env".to_string(),
        working_dir: ws.path().to_path_buf(),
        port: 18099,
        health_path: "/".to_string(),
        env: BTreeMap::new(),
        netns_name: None,
        seatbelt_profile: None,
        allow_unsealed: false,
        source_pid: None,
        criu_images_dir: None,
        log_path: log_path.clone(),
    })
    .await;
    assert!(
        unsealed_refused.is_err(),
        "launching without netns/seatbelt and allow_unsealed=false must fail closed"
    );

    // Invalid env var name must be rejected.
    let bad_env_res = launch_fork_service(&ComputeLaunchSpec {
        fork_id: "env-test".to_string(),
        service_name: "bad-env".to_string(),
        compute_mode: ForkComputeMode::Process,
        command: "env".to_string(),
        working_dir: ws.path().to_path_buf(),
        port: 18100,
        health_path: "/".to_string(),
        env: BTreeMap::from([("-INJECT".to_string(), "1".to_string())]),
        netns_name: None,
        seatbelt_profile: None,
        allow_unsealed: true,
        source_pid: None,
        criu_images_dir: None,
        log_path: log_path.clone(),
    })
    .await;
    assert!(bad_env_res.is_err());

    let launched = launch_fork_service(&ComputeLaunchSpec {
        fork_id: "env-test".to_string(),
        service_name: "env-dump".to_string(),
        compute_mode: ForkComputeMode::Process,
        command: "env".to_string(),
        working_dir: ws.path().to_path_buf(),
        port: 18101,
        health_path: "/".to_string(),
        env: BTreeMap::from([("EXPLICIT_ALLOWED_VAR".to_string(), "present_ok".to_string())]),
        netns_name: None,
        seatbelt_profile: None,
        allow_unsealed: true,
        source_pid: None,
        criu_images_dir: None,
        log_path: log_path.clone(),
    })
    .await
    .expect("launch env dump process");

    // Wait briefly for the short-lived process to exit and be reaped by the reaper thread.
    let mut reaped = false;
    for _ in 0..40 {
        if !is_pid_alive(launched.pid) {
            reaped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reaped, "short-lived child process must be reaped cleanly");

    let dumped = fs::read_to_string(&log_path).expect("read env dump log");
    assert!(
        !dumped.contains("MF_HARDENING_PARENT_SECRET"),
        "parent host secret leaked into isolated child env:\n{dumped}"
    );
    assert!(dumped.contains("EXPLICIT_ALLOWED_VAR=present_ok"));
    assert!(dumped.contains("GODEBUG=multipathtcp=0"));

    std::env::remove_var("MF_HARDENING_PARENT_SECRET");
}

#[test]
fn criu_restored_pid_never_tracks_live_source_pid() {
    let ws = tempdir().expect("tempdir");
    let pidfile = ws.path().join("restored.pid");

    // Missing pidfile -> rejected.
    assert!(parse_criu_restored_pid(&pidfile, 4242).is_err());

    // Same PID as live source_pid -> rejected (would kill live production process on teardown!).
    fs::write(&pidfile, "4242\n").unwrap();
    assert!(parse_criu_restored_pid(&pidfile, 4242).is_err());

    // Zero PID -> rejected.
    fs::write(&pidfile, "0\n").unwrap();
    assert!(parse_criu_restored_pid(&pidfile, 4242).is_err());

    // Distinct non-zero restored PID -> accepted.
    fs::write(&pidfile, "99123\n").unwrap();
    assert_eq!(parse_criu_restored_pid(&pidfile, 4242).unwrap(), 99123);
}

// ---------------------------------------------------------------------------
// 4. PostgreSQL Socket Directory Injection Rejection
// ---------------------------------------------------------------------------

#[test]
fn postgres_rejects_injection_characters_in_socket_dir() {
    assert!(validate_pg_socket_dir("/tmp/mf-pgsock").is_ok());

    for bad in [
        "",
        "/tmp/pg'sock",
        "/tmp/pg\"sock",
        "/tmp/pg\nsock",
        "/tmp/pg\rsock",
        "/tmp/pg\0sock",
        "/tmp/pg;sock",
        "/tmp/pg\\sock",
    ] {
        assert!(
            validate_pg_socket_dir(bad).is_err(),
            "socket dir `{bad:?}` must be rejected"
        );
    }

    let ws = tempdir().expect("tempdir");
    let evil_pgdata = ws.path().join("pg'inject;evil");
    fs::create_dir_all(&evil_pgdata).unwrap();
    fs::write(evil_pgdata.join("PG_VERSION"), "16\n").unwrap();
    let err = prepare_postgres_fork(&evil_pgdata, "pg-inj", 25433)
        .expect_err("quote/semicolon in PGDATA path must fail");
    assert!(matches!(err, ForkError::PostgresConfig { .. }));
}

// ---------------------------------------------------------------------------
// 5. Standin Hardening: IPv6 Authority, Exact/Suffix Host Match, 16MiB Cap,
//    0o600 Bridge Socket, & Leaf TLS Cert Caching
// ---------------------------------------------------------------------------

#[test]
fn standin_ipv6_authority_parsing_and_strict_host_rule_matching() {
    assert_eq!(extract_authority_host("[::1]:443"), "::1");
    assert_eq!(extract_authority_host("[2001:db8::1]:8443"), "2001:db8::1");
    assert_eq!(extract_authority_host("[::1]"), "::1");
    assert_eq!(
        extract_authority_host("api.stripe.com:443"),
        "api.stripe.com"
    );
    assert_eq!(extract_authority_host("example.com"), "example.com");

    assert!(host_matches_pattern("stripe.com", "stripe.com"));
    assert!(host_matches_pattern("api.stripe.com", "stripe.com"));
    assert!(host_matches_pattern("api.stripe.com:443", "stripe.com"));
    assert!(host_matches_pattern("api.stripe.com", "*.stripe.com"));
    assert!(host_matches_pattern("anything.example", "*"));

    // Must NOT match substring bypasses!
    assert!(!host_matches_pattern("evil-stripe.com", "stripe.com"));
    assert!(!host_matches_pattern(
        "stripe.com.attacker.net",
        "stripe.com"
    ));
    assert!(!host_matches_pattern("stripe.com", "*.stripe.com"));
}

#[tokio::test]
async fn standin_enforces_host_boundaries_16mib_body_cap_and_0600_unix_socket() {
    let handle = start_standin_server(StandinServerConfig {
        bind_addr: "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        log_path: None,
        ca_cert_out: None,
        rules: vec![ForkStandinRule {
            host_pattern: "stripe.com".to_string(),
            path_prefix: "/v1/charges".to_string(),
            status: 201,
            content_type: "application/json".to_string(),
            body: r#"{"ok":true}"#.to_string(),
        }],
        strict_599: true,
    })
    .await
    .expect("start standin");

    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    // Subdomain suffix matches rule -> 201.
    let ok_resp = client
        .get(format!("{}/v1/charges", handle.base_url()))
        .header(reqwest::header::HOST, "api.stripe.com")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status().as_u16(), 201);

    // Substring spoof (`evil-stripe.com` and `stripe.com.attacker.net`) MUST NOT match -> 599.
    for spoof in ["evil-stripe.com", "stripe.com.attacker.net"] {
        let spoof_resp = client
            .get(format!("{}/v1/charges", handle.base_url()))
            .header(reqwest::header::HOST, spoof)
            .send()
            .await
            .unwrap();
        assert_eq!(
            spoof_resp.status().as_u16(),
            599,
            "spoofed host `{spoof}` must not match `stripe.com` rule"
        );
    }

    // Body > 16 MiB must return 413 Payload Too Large.
    let huge = vec![b'a'; 16 * 1024 * 1024 + 64];
    let big_resp = client
        .post(format!("{}/v1/charges", handle.base_url()))
        .header(reqwest::header::HOST, "api.stripe.com")
        .body(huge)
        .send()
        .await
        .unwrap();
    assert_eq!(big_resp.status().as_u16(), 413);

    handle.shutdown().await;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let sock_dir = tempfile::Builder::new()
            .prefix("mf-br-")
            .tempdir_in("/tmp")
            .unwrap();
        let sock_path = sock_dir.path().join("bridge.sock");
        let target_addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let sock_clone = sock_path.clone();
        let task = tokio::spawn(async move {
            let _ = mf_fork::run_unix_to_tcp_bridge(&sock_clone, target_addr).await;
        });

        for _ in 0..40 {
            if sock_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let mode = fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        task.abort();
        assert_eq!(mode, 0o600, "AF_UNIX bridge socket must have 0o600 mode");
    }
}

// ---------------------------------------------------------------------------
// 6. Cluster Manifest Hardening: PSA Restricted, Ingress+Egress NetPol,
//    Privilege Stripping, Secret & pg_dump Masking
// ---------------------------------------------------------------------------

#[test]
fn cluster_manifests_enforce_psa_restricted_default_deny_and_mask_secrets_and_pgdump() {
    let ns = build_fork_namespace_manifest("mf-fork-pr1", "pr1", "prod");
    assert_eq!(
        ns["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
        json!("restricted")
    );
    assert_eq!(
        ns["metadata"]["labels"]["pod-security.kubernetes.io/audit"],
        json!("restricted")
    );
    assert_eq!(
        ns["metadata"]["labels"]["pod-security.kubernetes.io/warn"],
        json!("restricted")
    );

    let netpol = build_fork_network_policy_manifest("mf-fork-pr1", "pr1");
    assert_eq!(netpol["spec"]["policyTypes"], json!(["Ingress", "Egress"]));
    assert!(netpol["spec"]["ingress"].is_array());
    assert!(netpol["spec"]["egress"].is_array());

    let mut dep = json!({
        "apiVersion": "apps/v1",
        "kind": "Deployment",
        "metadata": { "name": "api" },
        "spec": {
            "template": {
                "spec": {
                    "hostNetwork": true,
                    "hostPID": true,
                    "hostIPC": true,
                    "volumes": [
                        { "name": "host-root", "hostPath": { "path": "/" } },
                        { "name": "scratch", "emptyDir": {} }
                    ],
                    "containers": [{
                        "name": "app",
                        "image": "acme/api:latest",
                        "securityContext": { "privileged": true },
                        "volumeMounts": [
                            { "name": "host-root", "mountPath": "/host" },
                            { "name": "scratch", "mountPath": "/tmp" }
                        ]
                    }]
                }
            }
        }
    });
    sanitize_deployment_for_fork(&mut dep);

    let pod_spec = &dep["spec"]["template"]["spec"];
    assert!(pod_spec.get("hostNetwork").is_none());
    assert!(pod_spec.get("hostPID").is_none());
    assert!(pod_spec.get("hostIPC").is_none());
    assert_eq!(pod_spec["volumes"].as_array().unwrap().len(), 1);
    assert_eq!(pod_spec["volumes"][0]["name"], json!("scratch"));

    let container = &pod_spec["containers"][0];
    assert!(container["securityContext"].get("privileged").is_none());
    assert_eq!(
        container["securityContext"]["allowPrivilegeEscalation"],
        json!(false)
    );
    assert_eq!(container["securityContext"]["runAsNonRoot"], json!(true));
    assert_eq!(
        container["securityContext"]["capabilities"]["drop"],
        json!(["ALL"])
    );
    assert_eq!(container["volumeMounts"].as_array().unwrap().len(), 1);
    assert_eq!(container["volumeMounts"][0]["name"], json!("scratch"));

    // Mask Kubernetes Secret (`data` base64 + `stringData`).
    use base64::Engine as _;
    let masker = ShadowMasker::new("cluster-test-salt");
    let mut secret = json!({
        "apiVersion": "v1",
        "kind": "Secret",
        "metadata": { "name": "app-creds" },
        "data": {
            "db_pass": base64::engine::general_purpose::STANDARD.encode("super_prod_password_99"),
            "openai": base64::engine::general_purpose::STANDARD.encode("sk-proj-secretOpenAIKey1234567890")
        },
        "stringData": {
            "admin_email": "ceo@realcorp.com",
            "opaque_key": "raw_hmac_secret_value"
        }
    });
    mask_secret_manifest(&mut secret, &masker);

    let decoded_pass = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(secret["data"]["db_pass"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(!decoded_pass.contains("super_prod_password_99"));
    assert!(decoded_pass.starts_with("SCRUBBED_"));

    let decoded_openai = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(secret["data"]["openai"].as_str().unwrap())
            .unwrap(),
    )
    .unwrap();
    assert!(!decoded_openai.contains("sk-proj-"));
    assert!(decoded_openai.starts_with("SCRUBBED_"));

    assert!(!secret["stringData"]["admin_email"]
        .as_str()
        .unwrap()
        .contains("ceo@realcorp.com"));
    assert!(!secret["stringData"]["opaque_key"]
        .as_str()
        .unwrap()
        .contains("raw_hmac_secret_value"));

    // Mask `pg_dump` SQL payload.
    let dump = b"INSERT INTO users VALUES (1, 'alice@realcorp.com', 'sk-ant-api03-secretAnthropicKey123456');\n";
    let masked_dump = String::from_utf8(mask_pg_dump_sql(dump, &masker)).unwrap();
    assert!(!masked_dump.contains("alice@realcorp.com"));
    assert!(!masked_dump.contains("sk-ant-api03-"));
}

// ---------------------------------------------------------------------------
// 7. MicroVM Ancestor Symlink Rejection
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn microvm_rejects_symlinked_ancestor_directory_in_unix_socket_path() {
    let dir = tempfile::Builder::new()
        .prefix("mf-anc-")
        .tempdir_in("/tmp")
        .unwrap();
    let real_dir = dir.path().join("real");
    fs::create_dir_all(&real_dir).unwrap();
    let real_sock = real_dir.join("fc.sock");
    let _listener = tokio::net::UnixListener::bind(&real_sock).unwrap();

    let symlink_dir = dir.path().join("linked");
    std::os::unix::fs::symlink(&real_dir, &symlink_dir).unwrap();
    let via_symlink_ancestor = symlink_dir.join("fc.sock");

    let driver = FirecrackerDriver::new();
    let err = driver
        .machine_config(&via_symlink_ancestor)
        .await
        .expect_err("symlinked ancestor directory must be rejected");
    assert!(matches!(err, ForkError::SymlinkRejected { .. }));
}

// ---------------------------------------------------------------------------
// 8. Masker 96-bit HMAC, New Secret Providers, & SQLite Dynamic Typing + VACUUM
// ---------------------------------------------------------------------------

#[test]
fn masker_uses_96bit_tokens_and_scrubs_openai_anthropic_google_slack_keys() {
    let masker = ShadowMasker::new("provider-salt-2026");
    let raw = "\
OPENAI=sk-proj-abcDEF0123456789xyzXYZ987654\n\
OPENAI_LEGACY=sk-1234567890abcdef1234567890abcdef\n\
ANTHROPIC=sk-ant-api03-0123456789abcdefghijKLMNOP\n\
GOOGLE=AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGewQe\n\
SLACK_BOT=xoxb-123456789012-1234567890123-AbCdEfGhIjKlMnOpQrStUvWx\n\
SLACK_USER=xoxp-999999999999-888888888888-777777777777-abcdef123456\n";

    let (masked, fields, secrets) = masker.mask_str(raw);
    assert_eq!(fields, 0);
    assert_eq!(secrets, 6);

    for leaked in [
        "sk-proj-abcDEF",
        "sk-1234567890",
        "sk-ant-api03-",
        "AIzaSyDaGmWKa4",
        "xoxb-123456789012",
        "xoxp-999999999999",
    ] {
        assert!(!masked.contains(leaked), "leaked `{leaked}` in:\n{masked}");
    }

    let token_re = Regex::new(r"SCRUBBED_[0-9a-f]{24}\b").unwrap();
    assert_eq!(token_re.find_iter(&masked).count(), 6);

    // Idempotent second pass.
    let (again, f2, s2) = masker.mask_str(&masked);
    assert_eq!(again, masked);
    assert_eq!(f2, 0);
    assert_eq!(s2, 0);
}

#[test]
fn mask_sqlite_file_masks_non_text_declared_columns_and_vacuums_freelist_pii() {
    let ws = tempdir().expect("tempdir");
    let db_path = ws.path().join("dynamic_types.db");

    {
        let conn = Connection::open(&db_path).expect("open sqlite db");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE accounts (
                 id INTEGER PRIMARY KEY,
                 email INTEGER NOT NULL UNIQUE,
                 extra_blob BLOB,
                 secret_num NUMERIC
             );
             CREATE TABLE events (
                 id INTEGER PRIMARY KEY,
                 actor_email INTEGER NOT NULL REFERENCES accounts(email)
             );
             INSERT INTO accounts (id, email, extra_blob, secret_num) VALUES
                 (1, 'hidden.in.int@corp.io', 'blob.pii@corp.io', 'sk-ant-api03-hiddenInNumericCol12345');
             INSERT INTO events (id, actor_email) VALUES
                 (10, 'hidden.in.int@corp.io');
             -- Create deleted rows whose raw bytes linger in the SQLite freelist until VACUUM
             CREATE TABLE scratch (id INTEGER PRIMARY KEY, body TEXT);
             INSERT INTO scratch (id, body) VALUES
                 (1, 'freelist.ghost@corp.io sk-proj-freelistGhostSecretKey1234567890');
             DELETE FROM scratch WHERE id = 1;",
        )
        .expect("seed db");
    }

    let masker = ShadowMasker::new("sqlite-hardening-salt");
    let report = mask_sqlite_file(&db_path, &masker).expect("mask_sqlite_file");
    assert!(report.fields_masked >= 3);
    assert!(report.secrets_scrubbed >= 1);

    // Inspect database values & FK join.
    {
        let conn = Connection::open(&db_path).unwrap();
        let (email, blob_text, secret_text): (String, String, String) = conn
            .query_row(
                "SELECT email, extra_blob, secret_num FROM accounts WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(email.ends_with("@masked.invalid"));
        assert!(blob_text.ends_with("@masked.invalid"));
        assert!(secret_text.starts_with("SCRUBBED_"));

        let joined: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events JOIN accounts ON events.actor_email = accounts.email",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(joined, 1);
    }

    // Verify raw file bytes on disk contain ZERO unmasked PII or freelist ghost bytes after VACUUM!
    let raw_db_bytes = fs::read(&db_path).expect("read raw db bytes");
    for needle in [
        b"hidden.in.int@corp.io".as_slice(),
        b"blob.pii@corp.io".as_slice(),
        b"sk-ant-api03-hiddenInNumericCol12345".as_slice(),
        b"freelist.ghost@corp.io".as_slice(),
        b"sk-proj-freelistGhostSecretKey1234567890".as_slice(),
    ] {
        assert!(
            !raw_db_bytes.windows(needle.len()).any(|w| w == needle),
            "raw SQLite file bytes still contain unmasked PII/freelist data: {}",
            String::from_utf8_lossy(needle)
        );
    }
}

// ---------------------------------------------------------------------------
// 9. Property Tests for Security Validators
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_host_pattern_never_matches_prefix_or_suffix_spoofs(
        label in "[a-z]{3,10}",
        tld in prop_oneof![Just("com"), Just("io"), Just("org"), Just("net")],
        attacker in "[a-z]{3,8}",
    ) {
        let domain = format!("{label}.{tld}");
        let sub = format!("api.{domain}");
        let prefix_spoof = format!("{attacker}-{domain}");
        let suffix_spoof = format!("{domain}.{attacker}.net");

        prop_assert!(host_matches_pattern(&domain, &domain));
        prop_assert!(host_matches_pattern(&sub, &domain));
        prop_assert!(!host_matches_pattern(&prefix_spoof, &domain));
        prop_assert!(!host_matches_pattern(&suffix_spoof, &domain));
    }

    #[test]
    fn prop_zfs_and_pg_validators_reject_control_and_injection_chars(
        prefix in "[a-zA-Z0-9_/]{1,12}",
        bad_pg in prop_oneof![Just('\''), Just('"'), Just('\n'), Just('\r'), Just('\0'), Just(';'), Just('\\')],
        suffix in "[a-zA-Z0-9_]{1,12}",
    ) {
        let evil_sock = format!("/{prefix}{bad_pg}{suffix}");
        prop_assert!(validate_pg_socket_dir(&evil_sock).is_err());

        let leading_dash_zfs = format!("-{prefix}/{suffix}");
        prop_assert!(validate_zfs_clone_dataset(&leading_dash_zfs).is_err());

        let traversal_zfs = format!("{prefix}/../{suffix}@snap");
        prop_assert!(validate_zfs_snapshot_name(&traversal_zfs).is_err());
    }

    #[test]
    fn prop_fork_manager_never_creates_unsealed_fork_when_id_invalid(
        bad_prefix in prop_oneof![Just(".."), Just("."), Just("/"), Just("a/../")],
        rest in "[a-z0-9]{1,8}",
    ) {
        let ws = tempdir().unwrap();
        let src = ws.path().join("src");
        fs::create_dir_all(&src).unwrap();
        let mgr = ForkManager::new(ws.path().join("state")).unwrap();
        let spec = ForkSpec {
            fork_id: format!("{bad_prefix}{rest}"),
            source_dir: src.to_string_lossy().into_owned(),
            target_root: ws.path().join("out").to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Copy,
            mask_pii: false,
            mask_salt: "s".to_string(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        };
        prop_assert!(mgr.create_fork(&spec).is_err());
    }
}

#[test]
fn pid_identity_mismatch_refuses_to_kill_live_process_and_corrupt_runtime_fails_closed() {
    use mf_fork::{
        capture_pid_identity, is_pid_alive, stop_pid_gracefully_checked, ForkCreateOptions,
        ForkManager,
    };
    use mf_protocol::{ForkSpec, StorageBackendPreference};

    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn sleep");
    let pid = child.id();
    let real_id = capture_pid_identity(pid).expect("capture pid identity");

    stop_pid_gracefully_checked(pid, Some("fake-recycled-start-time"));
    assert!(
        is_pid_alive(pid),
        "mismatched PID identity must not kill a live process"
    );

    stop_pid_gracefully_checked(pid, Some(&real_id));
    let _ = child.wait();
    assert!(
        !is_pid_alive(pid),
        "matching PID identity must stop process"
    );

    let tmp = tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("app.txt"), b"ok").unwrap();

    let mgr = ForkManager::new(tmp.path().join("state")).expect("fork manager");
    mgr.create_fork_with_options(
        &ForkSpec {
            fork_id: "corrupt-rt-test".to_string(),
            source_dir: src.to_string_lossy().into_owned(),
            target_root: tmp.path().join("out").to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Copy,
            db_port: None,
            virtual_time_offset_sec: 0,
            egress_stub_endpoint: None,
            mask_pii: false,
            mask_salt: "s".to_string(),
        },
        ForkCreateOptions {
            allow_unsealed: true,
            allow_copy_fallback: true,
        },
    )
    .expect("create fork");

    let rt_path = tmp.path().join("state/forks/corrupt-rt-test.runtime.json");
    fs::write(&rt_path, b"{ not valid json !!!").unwrap();
    assert!(
        mgr.destroy_fork("corrupt-rt-test").is_err(),
        "destroy_fork must fail closed when runtime metadata JSON is corrupt"
    );
}
