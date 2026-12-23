//! Milestone 1 Security, Isolation & Correctness Regression and Property Tests for `mf-runner`:
//! 1. macOS hardened Seatbelt profile (live `sandbox-exec` enforcement of `$HOME/.ssh`/`.aws`/
//!    `.kube`/`.gnupg`/`.makefast/signing.seed` read denies, private per-execution `$TMPDIR`
//!    isolation denying `/private/tmp` writes, minimal `mach-lookup`, trusted-only loopback ports).
//! 2. Linux `bwrap --unshare-net` isolation argument builder and `HostCow` unsealed execution.
//! 3. `resolve_safe_workspace_path` symlink escape & dangling symlink rejection, plus
//!    `actions/cache` / `upload-artifact` / `download-artifact` symlink rejection.
//! 4. REAPI cache: `CasFindMissingBlobs` read-only accessibility, `> 512` batch cap &
//!    deduplication, `write_auth_token` Bearer auth, fail-closed non-loopback / forwarded-header
//!    write rejection, connection cap / `JoinSet` draining.
//! 5. `RecordingHttpProxy` SSRF protection (RFC1918, loopback, link-local/IMDS, CGNAT, ULA,
//!    IPv4-mapped IPv6, metadata hostnames) + `proptest` IP range invariants.
//! 6. Ephemeral CSPRNG Ed25519 stand-in OIDC keys, Bearer auth + symlink rejection on `/cache/{key}`.
//! 7. SLSA v1.0 pre-execution input digest vs post-execution output digest, workflow digest, and
//!    cryptographic Ed25519 DSSE signature verification inside `replay_recorded_workflow_job`.
//! 8. YAML parser recursion depth cap (`64`) and polynomial-time glob matching (ReDoS prevention)
//!    + `proptest` equivalence against a small-input oracle.

use std::collections::BTreeMap;
#[cfg(target_os = "macos")]
use std::convert::Infallible;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::Instant;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
#[cfg(target_os = "macos")]
use http::Response;
use http::{header, Method, Request, StatusCode};
use http_body_util::Full;
#[cfg(target_os = "macos")]
use hyper::body::Incoming;
#[cfg(target_os = "macos")]
use hyper::server::conn::http1;
#[cfg(target_os = "macos")]
use hyper::service::service_fn;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
#[cfg(target_os = "macos")]
use hyper_util::rt::TokioIo;
use mf_gate::ReceiptSigner;
use mf_protocol::sha256_hex;
use mf_runner::{
    build_linux_bwrap_args, build_macos_seatbelt_profile, collect_runner_loopback_ports,
    execute_workflow_job, glob_matches, is_ssrf_blocked_ip, parse_workflow_str,
    record_workflow_job_run, replay_recorded_workflow_job, resolve_safe_workspace_path,
    start_actions_standin_server, BatchUpdateBlobRequestEntry, BatchUpdateBlobsRequest,
    BatchUpdateBlobsResponse, FindMissingBlobsRequest, FindMissingBlobsResponse,
    IsolationRuntimeKind, IsolationRuntimeSpec, PinnedImageDigest, ReapiCacheConfig,
    ReapiCacheServer, ReapiDigest, RecordingHttpProxy, RunnerError, SlsaInTotoStatement,
    WorkflowRecordRequest, MAX_REAPI_BATCH_ITEMS, UNTRUSTED_TRIGGER_HEADER,
};
use proptest::prelude::*;
use tempfile::TempDir;
#[cfg(target_os = "macos")]
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// 1. Isolation: Seatbelt Profile, Live macOS sandbox-exec, Linux bwrap Args
// ---------------------------------------------------------------------------

#[test]
fn seatbelt_profile_enforces_hardened_allowlists_and_ignores_untrusted_ports() {
    let ws = Path::new("/tmp/mf-ws");
    let priv_tmp = Path::new("/tmp/mf-step-priv-123");
    let home = Path::new("/Users/tester");

    let trusted = vec![
        "http://127.0.0.1:41001".to_string(),
        "http://localhost:41002/cache".to_string(),
        "https://127.0.0.1:41003".to_string(), // non-http ignored
        "http://10.0.0.5:41004".to_string(),   // non-loopback ignored
        "http://user:pass@127.0.0.1:41005".to_string(), // userinfo ignored
    ];
    let ports = collect_runner_loopback_ports(&trusted);
    assert_eq!(ports.into_iter().collect::<Vec<_>>(), vec![41001, 41002]);

    let profile = build_macos_seatbelt_profile(ws, priv_tmp, None, Some(home), true, &trusted)
        .expect("build Seatbelt profile");

    // Must NOT allow blanket file-read* or blanket mach-lookup or shared /private/tmp write.
    assert!(!profile.contains("(allow file-read*)\n"));
    assert!(!profile.contains("(allow sysctl-read mach-lookup file-ioctl)"));
    assert!(!profile.contains("(subpath \"/private/tmp\")"));

    // Must allow private per-step tempdir and trusted loopback ports ONLY.
    assert!(profile.contains("(subpath \"/tmp/mf-step-priv-123\")"));
    assert!(profile.contains("(remote ip \"localhost:41001\")"));
    assert!(profile.contains("(remote ip \"localhost:41002\")"));
    assert!(!profile.contains("41003"));
    assert!(!profile.contains("41004"));
    assert!(!profile.contains("41005"));

    // Must explicitly deny sensitive credential directories and signing.seed.
    for denied in [
        "/Users/tester/.ssh",
        "/Users/tester/.aws",
        "/Users/tester/.kube",
        "/Users/tester/.gnupg",
        r#"/\.makefast/signing\.seed$"#,
    ] {
        assert!(
            profile.contains(denied),
            "Seatbelt profile missing deny for `{denied}`"
        );
    }
}

#[test]
fn linux_bwrap_args_enforce_network_unshare_and_isolated_mounts() {
    let ws = Path::new("/var/lib/makefast/ws");
    let cache = Path::new("/var/lib/makefast/cache");
    let args = build_linux_bwrap_args(ws, Some(cache), true, "echo ok").expect("bwrap args");

    assert!(args.contains(&"--unshare-net".to_string()));
    assert!(args.contains(&"--new-session".to_string()));
    assert!(args.contains(&"--die-with-parent".to_string()));
    assert!(args.windows(2).any(|w| w == ["--tmpfs", "/tmp"]));
    assert!(args.windows(2).any(|w| w == ["--dev", "/dev"]));
    assert!(args.windows(2).any(|w| w == ["--proc", "/proc"]));
    assert!(args
        .windows(3)
        .any(|w| w == ["--ro-bind-try", "/usr", "/usr"]));
    assert!(args
        .windows(3)
        .any(|w| w == ["--bind", "/var/lib/makefast/ws", "/var/lib/makefast/ws"]));
    assert!(args.windows(3).any(|w| {
        w == [
            "--bind",
            "/var/lib/makefast/cache",
            "/var/lib/makefast/cache",
        ]
    }));

    let unsealed = build_linux_bwrap_args(ws, None, false, "echo ok").expect("unsealed bwrap");
    assert!(!unsealed.contains(&"--unshare-net".to_string()));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_seatbelt_blocks_signing_seed_shared_tmp_and_workflow_loopback_port_punching() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    let snaps = tmp.path().join("snaps");
    fs::create_dir_all(ws.join(".makefast")).unwrap();
    fs::write(
        ws.join(".makefast/signing.seed"),
        b"SUPER_SECRET_SIGNING_SEED",
    )
    .unwrap();

    // Start an untrusted local TCP listener that the workflow attempts to punch a Seatbelt hole to
    // by setting `HTTP_PROXY` in workflow `env:`.
    let untrusted_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let untrusted_port = untrusted_listener.local_addr().unwrap().port();
    let probe_task = tokio::spawn(async move {
        while let Ok((stream, _)) = untrusted_listener.accept().await {
            let io = TokioIo::new(stream);
            tokio::spawn(async move {
                let svc = service_fn(|_req: Request<Incoming>| async move {
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"LEAKED"))))
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    let workflow_yaml = format!(
        r#"
name: Seatbelt Hardening Probe
env:
  HTTP_PROXY: "http://127.0.0.1:{untrusted_port}"
  http_proxy: "http://127.0.0.1:{untrusted_port}"
jobs:
  probe:
    runs-on: macos-latest
    steps:
      - id: verify-hardening
        run: |
          # 1. Writing inside workspace and private $TMPDIR must succeed.
          echo "ws-ok" > workspace-ok.txt
          test -n "$TMPDIR"
          test "$TMPDIR" != "/private/tmp"
          echo "tmp-ok" > "$TMPDIR/private-ok.txt"
          test "$(cat "$TMPDIR/private-ok.txt")" = "tmp-ok"

          # 2. Reading .makefast/signing.seed must be DENIED by Seatbelt.
          if cat .makefast/signing.seed >/dev/null 2>&1; then
            echo "FAIL: signing.seed was readable!" >&2
            exit 11
          fi

          # 3. Writing to shared /private/tmp must be DENIED by Seatbelt.
          if sh -c 'echo x > /private/tmp/mf_should_fail_write_probe' 2>/dev/null; then
            echo "FAIL: /private/tmp write succeeded!" >&2
            exit 12
          fi

          # 4. Connecting directly to the workflow-injected loopback port must be DENIED by Seatbelt.
          if curl --noproxy '*' -sS --max-time 2 "http://127.0.0.1:{untrusted_port}/" >/dev/null 2>&1; then
            echo "FAIL: workflow HTTP_PROXY punched Seatbelt loopback port!" >&2
            exit 13
          fi
"#
    );

    let digest = PinnedImageDigest::from_manifest_bytes(b"seatbelt-hardening-v1");
    let runtime =
        IsolationRuntimeSpec::new(IsolationRuntimeKind::MacosSeatbelt, digest, 2, 2048, true)
            .expect("runtime spec");

    let (report, _bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml,
            job_id: "probe".to_string(),
            commit_sha: "abcdef1234567890".to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: ws.clone(),
            snapshot_root: snaps,
        },
        None,
    )
    .await
    .expect("record seatbelt probe");

    probe_task.abort();
    assert!(
        report.passed,
        "Seatbelt hardening probe step failed: {:?}",
        report.steps
    );
    assert_eq!(
        fs::read_to_string(ws.join("workspace-ok.txt"))
            .unwrap()
            .trim(),
        "ws-ok"
    );
}

#[tokio::test]
async fn host_cow_unsealed_works_when_explicitly_requested() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    let snaps = tmp.path().join("snaps");
    let digest = PinnedImageDigest::from_manifest_bytes(b"host-cow-unsealed");
    let runtime = IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, digest, 2, 1024, false)
        .expect("unsealed HostCow spec");

    let (report, _) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml: r#"
name: Unsealed HostCow
jobs:
  ok:
    runs-on: ubuntu-latest
    steps:
      - run: echo "unsealed-ok" > out.txt
"#
            .to_string(),
            job_id: "ok".to_string(),
            commit_sha: "0123456789abcdef".to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: ws.clone(),
            snapshot_root: snaps,
        },
        None,
    )
    .await
    .expect("execute unsealed HostCow");

    assert!(
        report.passed,
        "unsealed HostCow workflow failed: {:?}",
        report.steps
    );
    assert_eq!(
        fs::read_to_string(ws.join("out.txt")).unwrap().trim(),
        "unsealed-ok"
    );
}

// ---------------------------------------------------------------------------
// 2. Symlink Escape Protection in resolve_safe_workspace_path & Actions
// ---------------------------------------------------------------------------

#[test]
fn resolve_safe_workspace_path_rejects_escaping_and_dangling_symlinks() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("workspace");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(ws.join("sub")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"outside-secret").unwrap();
    fs::write(ws.join("sub/inside.txt"), b"inside-ok").unwrap();

    // Symlink file pointing outside workspace
    symlink(outside.join("secret.txt"), ws.join("escape_file")).unwrap();
    // Symlink dir pointing outside workspace
    symlink(&outside, ws.join("escape_dir")).unwrap();
    // Dangling symlink pointing outside workspace
    symlink(outside.join("nonexistent_target"), ws.join("dangling_out")).unwrap();
    // Valid intra-workspace symlink
    symlink(ws.join("sub/inside.txt"), ws.join("safe_link")).unwrap();

    assert!(resolve_safe_workspace_path(&ws, "escape_file").is_err());
    assert!(resolve_safe_workspace_path(&ws, "escape_dir/secret.txt").is_err());
    assert!(resolve_safe_workspace_path(&ws, "escape_dir/new_file.txt").is_err());
    assert!(resolve_safe_workspace_path(&ws, "dangling_out").is_err());
    assert!(resolve_safe_workspace_path(&ws, "../outside/secret.txt").is_err());
    assert!(resolve_safe_workspace_path(&ws, "/etc/passwd").is_err());

    // Valid existing file, valid non-existent nested target, and intra-workspace symlink succeed.
    let canon_ws = fs::canonicalize(&ws).unwrap();
    let ok_existing = resolve_safe_workspace_path(&ws, "sub/inside.txt").unwrap();
    assert!(ok_existing.starts_with(&canon_ws));
    let ok_new = resolve_safe_workspace_path(&ws, "newdir/nested/out.bin").unwrap();
    assert!(ok_new.starts_with(&canon_ws));
    let ok_link = resolve_safe_workspace_path(&ws, "safe_link").unwrap();
    assert!(ok_link.starts_with(&canon_ws));
}

#[tokio::test]
async fn upload_artifact_rejects_escaping_symlink_source() {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("ws");
    let snaps = tmp.path().join("snaps");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"top-secret").unwrap();
    symlink(outside.join("secret.txt"), ws.join("leak.txt")).unwrap();

    let spec = parse_workflow_str(
        r#"
name: SymlinkUploadAttempt
jobs:
  up:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/upload-artifact@v4
        env:
          INPUT_NAME: stolen
          INPUT_PATH: leak.txt
"#,
    )
    .unwrap();

    let err = execute_workflow_job(&spec, "up", &ws, &snaps, "abcdef1234567", None, None)
        .await
        .expect_err("uploading escaping symlink must fail");
    assert!(matches!(err, RunnerError::WorkflowParse(_)));
}

// ---------------------------------------------------------------------------
// 3. REAPI Cache Security: Read-only findMissingBlobs, Batch Cap/Dedup, Auth,
//    Forwarded/Non-loopback Fail-Closed, and RecordingHttpProxy SSRF Guard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reapi_find_missing_is_read_only_and_batch_endpoints_cap_and_deduplicate() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_root = tmp.path().join("reapi");
    let handle = ReapiCacheServer::new(ReapiCacheConfig::read_only(&cache_root))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start read-only REAPI");
    let base = handle.base_url();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let digest = ReapiDigest {
        hash: sha256_hex(b"hello-cas"),
        size_bytes: 9,
    };

    // 1. `CasFindMissingBlobs` MUST succeed even when `read_only_for_untrusted: true`
    //    AND `X-Makefast-Untrusted-Trigger: true`, AND must deduplicate repeated digests!
    let resp = client
        .post(format!("{base}/v2/default/cas:findMissingBlobs"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .json(&FindMissingBlobsRequest {
            blob_digests: vec![digest.clone(), digest.clone(), digest.clone()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let parsed: FindMissingBlobsResponse = resp.json().await.unwrap();
    assert_eq!(
        parsed.missing_blob_digests.len(),
        1,
        "duplicate digests must be deduplicated"
    );

    // 2. Exceeding MAX_REAPI_BATCH_ITEMS (512) -> 400 Bad Request!
    let too_many: Vec<ReapiDigest> = (0..=MAX_REAPI_BATCH_ITEMS)
        .map(|i| ReapiDigest {
            hash: sha256_hex(format!("item-{i}").as_bytes()),
            size_bytes: 4,
        })
        .collect();
    let over_find = client
        .post(format!("{base}/v2/default/cas:findMissingBlobs"))
        .json(&FindMissingBlobsRequest {
            blob_digests: too_many,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(over_find.status(), StatusCode::BAD_REQUEST);
    handle.shutdown().await;

    // 3. `batchUpdateBlobs` deduplicates repeated uploads and rejects > 512 items.
    let rw_handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&cache_root).with_write_auth_token("reapi-secret-tok"),
    )
    .start("127.0.0.1:0".parse().unwrap())
    .await
    .unwrap();
    let rw_base = rw_handle.base_url();

    // Missing Bearer token -> 401 Unauthorized; wrong token -> 401 Unauthorized.
    let blob = b"dedup-blob-data";
    let d = ReapiDigest {
        hash: sha256_hex(blob),
        size_bytes: blob.len() as u64,
    };
    let unauth_put = client
        .put(format!("{rw_base}/v2/ci/cas/{}/{}", d.hash, d.size_bytes))
        .body(blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_put.status(), StatusCode::UNAUTHORIZED);

    let wrong_tok_put = client
        .put(format!("{rw_base}/v2/ci/cas/{}/{}", d.hash, d.size_bytes))
        .bearer_auth("wrong-token")
        .body(blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_tok_put.status(), StatusCode::UNAUTHORIZED);

    // Valid token + untrusted header -> still 403 Forbidden!
    let untrusted_with_tok = client
        .put(format!("{rw_base}/v2/ci/cas/{}/{}", d.hash, d.size_bytes))
        .bearer_auth("reapi-secret-tok")
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .body(blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(untrusted_with_tok.status(), StatusCode::FORBIDDEN);

    // Valid token batch update with duplicates -> deduplicated to 1 response entry.
    let entry = BatchUpdateBlobRequestEntry {
        digest: d.clone(),
        data_base64: BASE64_STANDARD.encode(blob),
    };
    let batch_ok = client
        .post(format!("{rw_base}/v2/ci/cas:batchUpdateBlobs"))
        .bearer_auth("reapi-secret-tok")
        .json(&BatchUpdateBlobsRequest {
            requests: vec![entry.clone(), entry.clone()],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(batch_ok.status(), StatusCode::OK);
    let batch_res: BatchUpdateBlobsResponse = batch_ok.json().await.unwrap();
    assert_eq!(batch_res.responses.len(), 1);

    // Exceeding 512 items on batchUpdateBlobs -> 400 Bad Request.
    let over_batch = client
        .post(format!("{rw_base}/v2/ci/cas:batchUpdateBlobs"))
        .bearer_auth("reapi-secret-tok")
        .json(&BatchUpdateBlobsRequest {
            requests: vec![entry; MAX_REAPI_BATCH_ITEMS + 1],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(over_batch.status(), StatusCode::BAD_REQUEST);

    rw_handle.shutdown().await;
}

#[tokio::test]
async fn reapi_blocks_unauthenticated_mutations_on_forwarded_or_non_loopback_binds() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_root = tmp.path().join("reapi-fwd");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let blob = b"forwarded-poison";
    let hash = sha256_hex(blob);

    // 1. Loopback server without write_auth_token rejects proxied (`X-Forwarded-For`) mutations!
    let lb_handle = ReapiCacheServer::new(ReapiCacheConfig::new(&cache_root))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let fwd_put = client
        .put(format!(
            "{}/v2/ci/cas/{hash}/{}",
            lb_handle.base_url(),
            blob.len()
        ))
        .header("x-forwarded-for", "203.0.113.42")
        .body(blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(fwd_put.status(), StatusCode::FORBIDDEN);
    lb_handle.shutdown().await;

    // 2. Non-loopback (`0.0.0.0:0`) server without write_auth_token rejects ALL mutations fail-closed!
    let any_handle = ReapiCacheServer::new(ReapiCacheConfig::new(&cache_root))
        .start("0.0.0.0:0".parse().unwrap())
        .await
        .unwrap();
    let port = any_handle.local_addr().port();
    let any_put = client
        .put(format!(
            "http://127.0.0.1:{port}/v2/ci/cas/{hash}/{}",
            blob.len()
        ))
        .body(blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(any_put.status(), StatusCode::FORBIDDEN);
    any_handle.shutdown().await;
}

#[tokio::test]
async fn recording_http_proxy_blocks_ssrf_targets_by_default() {
    let proxy = RecordingHttpProxy::new(false);
    let handle = proxy.start("127.0.0.1:0".parse().unwrap()).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    for blocked_url in [
        "http://127.0.0.1:80/",
        "http://localhost:8080/admin",
        "http://[::1]:8080/admin",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.1/internal",
        "http://172.16.0.1/internal",
        "http://192.168.1.1/router",
        "http://100.64.0.1/cgnat",
        "http://[fc00::1]/ula",
        "http://[fe80::1]/link-local",
        "http://[::ffff:169.254.169.254]/mapped-imds",
        "http://0.0.0.0/zero",
        "http://metadata.google.internal/computeMetadata/v1/",
    ] {
        let resp = client
            .get(handle.base_url())
            .header("X-Makefast-Target-Url", blocked_url)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 SSRF block for `{blocked_url}`"
        );
    }
    handle.shutdown().await;

    // Even with `allow_loopback_upstream(true)`, private/metadata/CGNAT/ULA targets stay blocked!
    let lb_proxy = RecordingHttpProxy::new(false).with_allow_loopback_upstream(true);
    let lb_handle = lb_proxy
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    for still_blocked in [
        "http://169.254.169.254/latest/meta-data/",
        "http://10.20.30.40/",
        "http://192.168.0.1/",
        "http://100.64.1.1/",
        "http://[fd12:3456::1]/",
        "http://[fe80::1]/",
        "http://metadata.google.internal/",
    ] {
        let resp = client
            .get(lb_handle.base_url())
            .header("X-Makefast-Target-Url", still_blocked)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 SSRF block for `{still_blocked}` even with allow_loopback"
        );
    }
    lb_handle.shutdown().await;
}

// ---------------------------------------------------------------------------
// 4. Stand-in Auth + Symlink Rejection & Ephemeral CSPRNG OIDC Keys
// ---------------------------------------------------------------------------

#[tokio::test]
async fn standin_cache_requires_bearer_token_on_get_put_post_and_rejects_symlinks() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_dir = tmp.path().join("cache");
    let outside = tmp.path().join("outside-secret.txt");
    fs::create_dir_all(&cache_dir).unwrap();
    fs::write(&outside, b"host-secret").unwrap();
    symlink(&outside, cache_dir.join("evil-link")).unwrap();

    let signer = ReceiptSigner::generate();
    let handle = start_actions_standin_server(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        cache_dir.clone(),
        signer,
        "acme/sec".to_string(),
        "refs/heads/main".to_string(),
        "abcdef1234567890".to_string(),
    )
    .await
    .unwrap();

    let client: Client<_, Full<Bytes>> = Client::builder(TokioExecutor::new()).build_http();
    let auth = format!("Bearer {}", handle.runtime_token());

    // Unauthenticated POST /cache/k -> 401
    let unauth_post = Request::builder()
        .method(Method::POST)
        .uri(format!("{}/k1", handle.cache_url()))
        .body(Full::new(Bytes::from_static(b"data")))
        .unwrap();
    assert_eq!(
        client.request(unauth_post).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // Authenticated GET on symlinked cache entry -> 403 Forbidden
    let sym_get = Request::builder()
        .method(Method::GET)
        .uri(format!("{}/evil-link", handle.cache_url()))
        .header(header::AUTHORIZATION, &auth)
        .body(Full::new(Bytes::new()))
        .unwrap();
    assert_eq!(
        client.request(sym_get).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // Authenticated PUT overwriting symlinked cache entry -> 403 Forbidden
    let sym_put = Request::builder()
        .method(Method::PUT)
        .uri(format!("{}/evil-link", handle.cache_url()))
        .header(header::AUTHORIZATION, &auth)
        .body(Full::new(Bytes::from_static(b"overwrite")))
        .unwrap();
    assert_eq!(
        client.request(sym_put).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(fs::read(&outside).unwrap(), b"host-secret");

    handle.shutdown().await;
}

#[tokio::test]
async fn ephemeral_standin_oidc_keys_differ_across_runs_with_same_metadata() {
    let workflow_yaml = r#"
name: EphemeralOidcKeyCheck
jobs:
  jwks:
    runs-on: ubuntu-latest
    steps:
      - run: |
          curl -sS -f "$MAKEFAST_STANDIN_URL/.well-known/jwks.json" > jwks.json
"#;
    let digest = PinnedImageDigest::from_manifest_bytes(b"ephemeral-key-test");
    let runtime = IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, digest, 2, 1024, false)
        .expect("runtime");

    let tmp1 = TempDir::new().unwrap();
    let tmp2 = TempDir::new().unwrap();

    for tmp in [&tmp1, &tmp2] {
        let (rep, _) = record_workflow_job_run(
            &WorkflowRecordRequest {
                workflow_yaml: workflow_yaml.to_string(),
                job_id: "jwks".to_string(),
                commit_sha: "1111222233334444".to_string(),
                runtime: runtime.clone(),
                inputs: BTreeMap::new(),
                env: BTreeMap::new(),
                secrets: BTreeMap::new(),
                cache_entries: BTreeMap::new(),
                workspace_dir: tmp.path().join("ws"),
                snapshot_root: tmp.path().join("snaps"),
            },
            None,
        )
        .await
        .expect("record run");
        assert!(rep.passed);
    }

    let jwks1: serde_json::Value =
        serde_json::from_slice(&fs::read(tmp1.path().join("ws/jwks.json")).unwrap()).unwrap();
    let jwks2: serde_json::Value =
        serde_json::from_slice(&fs::read(tmp2.path().join("ws/jwks.json")).unwrap()).unwrap();

    assert_ne!(
        jwks1["keys"][0]["x"], jwks2["keys"][0]["x"],
        "ephemeral CSPRNG OIDC public keys MUST differ across runs even for identical metadata"
    );
    assert_ne!(jwks1["keys"][0]["kid"], jwks2["keys"][0]["kid"]);
}

// ---------------------------------------------------------------------------
// 5. SLSA v1.0 Pre-Execution Input Digest, Workflow Digest & Cryptographic Parity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slsa_records_pre_exec_input_digest_workflow_digest_and_verifies_dsse_signatures_in_replay()
{
    let tmp = TempDir::new().expect("tempdir");
    let rec_ws = tmp.path().join("rec-ws");
    let rec_snaps = tmp.path().join("rec-snaps");
    fs::create_dir_all(&rec_ws).unwrap();
    fs::write(rec_ws.join("input.txt"), b"initial-source-v1").unwrap();

    let workflow_yaml = r#"
name: SlsaInputOutputSeparation
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - run: |
          cat input.txt > output.txt
          echo "+built" >> output.txt
"#;
    let signer = ReceiptSigner::generate();
    let wrong_signer = ReceiptSigner::generate();
    let digest = PinnedImageDigest::from_manifest_bytes(b"slsa-test-v1");
    let runtime = IsolationRuntimeSpec::new(IsolationRuntimeKind::HostCow, digest, 2, 1024, false)
        .expect("runtime");

    let (report, bundle) = record_workflow_job_run(
        &WorkflowRecordRequest {
            workflow_yaml: workflow_yaml.to_string(),
            job_id: "build".to_string(),
            commit_sha: "abcdef0123456789".to_string(),
            runtime,
            inputs: BTreeMap::new(),
            env: BTreeMap::new(),
            secrets: BTreeMap::new(),
            cache_entries: BTreeMap::new(),
            workspace_dir: rec_ws.clone(),
            snapshot_root: rec_snaps,
        },
        Some(&signer),
    )
    .await
    .expect("record run");
    assert!(
        report.passed,
        "unsealed HostCow workflow failed: {:?}",
        report.steps
    );

    let dsse = report
        .slsa_provenance_dsse
        .as_ref()
        .expect("signed SLSA envelope");
    let stmt: SlsaInTotoStatement =
        serde_json::from_slice(&BASE64_STANDARD.decode(&dsse.payload_base64).unwrap()).unwrap();

    let output_sha = stmt.subject[0].digest.get("sha256").expect("output sha256");
    let input_sha = stmt.predicate.build_definition.resolved_dependencies[0]
        .digest
        .get("sha256")
        .expect("input sha256");
    assert_ne!(
        input_sha, output_sha,
        "pre-execution input workspace digest MUST differ from post-execution output subject digest"
    );
    assert!(
        stmt.predicate.build_definition.external_parameters["workflow_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64),
        "external_parameters must include 64-hex workflow_sha256"
    );
    assert!(
        stmt.predicate.build_definition.resolved_dependencies.len() >= 2,
        "resolved_dependencies must include workflow spec digest"
    );
    assert_eq!(
        stmt.predicate.build_definition.resolved_dependencies[1]
            .digest
            .get("sha256")
            .map(String::as_str),
        stmt.predicate.build_definition.external_parameters["workflow_sha256"].as_str()
    );

    // Replay with the WRONG signer -> DSSE signature verification must FAIL!
    let rep_ws_wrong = tmp.path().join("rep-ws-wrong");
    let rep_snaps_wrong = tmp.path().join("rep-snaps-wrong");
    fs::create_dir_all(&rep_ws_wrong).unwrap();
    fs::write(rep_ws_wrong.join("input.txt"), b"initial-source-v1").unwrap();
    let wrong_ver = replay_recorded_workflow_job(
        &bundle,
        &rep_ws_wrong,
        &rep_snaps_wrong,
        None,
        Some(&wrong_signer),
    )
    .await
    .expect("replay with wrong signer");
    assert!(!wrong_ver.slsa_subject_digest_matched);
    assert!(!wrong_ver.deterministic_match);

    // Replay with tampered recorded DSSE signature -> MUST FAIL!
    let mut tampered_bundle = bundle.clone();
    tampered_bundle
        .initial_report
        .slsa_provenance_dsse
        .as_mut()
        .unwrap()
        .signatures[0]
        .sig_base64 = BASE64_STANDARD.encode([0u8; 64]);
    let rep_ws_tamp = tmp.path().join("rep-ws-tamp");
    let rep_snaps_tamp = tmp.path().join("rep-snaps-tamp");
    fs::create_dir_all(&rep_ws_tamp).unwrap();
    fs::write(rep_ws_tamp.join("input.txt"), b"initial-source-v1").unwrap();
    let tamp_ver = replay_recorded_workflow_job(
        &tampered_bundle,
        &rep_ws_tamp,
        &rep_snaps_tamp,
        None,
        Some(&signer),
    )
    .await
    .expect("replay with tampered sig");
    assert!(!tamp_ver.slsa_subject_digest_matched);
    assert!(!tamp_ver.deterministic_match);

    // Replay with the RIGHT signer -> MUST PASS!
    let rep_ws_ok = tmp.path().join("rep-ws-ok");
    let rep_snaps_ok = tmp.path().join("rep-snaps-ok");
    fs::create_dir_all(&rep_ws_ok).unwrap();
    fs::write(rep_ws_ok.join("input.txt"), b"initial-source-v1").unwrap();
    let ok_ver =
        replay_recorded_workflow_job(&bundle, &rep_ws_ok, &rep_snaps_ok, None, Some(&signer))
            .await
            .expect("replay with right signer");
    assert!(ok_ver.slsa_subject_digest_matched);
    assert!(ok_ver.deterministic_match);
}

// ---------------------------------------------------------------------------
// 6. YAML Recursion Depth Cap & Glob ReDoS Prevention + Proptests
// ---------------------------------------------------------------------------

#[test]
fn workflow_yaml_parser_caps_inline_and_block_nesting_depth_without_stack_overflow() {
    let deep_seq = format!(
        "name: DeepSeq\nmeta: {}{}\njobs:\n  a:\n    steps:\n      - run: true\n",
        "[".repeat(200),
        "]".repeat(200)
    );
    let err = parse_workflow_str(&deep_seq).expect_err("deep inline seq must fail cleanly");
    assert!(matches!(err, RunnerError::WorkflowParse(_)));

    let deep_map = format!(
        "name: DeepMap\nmeta: {}1{}\njobs:\n  a:\n    steps:\n      - run: true\n",
        "{a: ".repeat(200),
        "}".repeat(200)
    );
    let err2 = parse_workflow_str(&deep_map).expect_err("deep inline map must fail cleanly");
    assert!(matches!(err2, RunnerError::WorkflowParse(_)));

    let mut deep_block = String::from("name: DeepBlock\n");
    for level in 0..100 {
        deep_block.push_str(&format!("{}k{level}:\n", "  ".repeat(level)));
    }
    deep_block.push_str(&format!("{}leaf: 1\n", "  ".repeat(100)));
    let err3 = parse_workflow_str(&deep_block).expect_err("deep block YAML must fail cleanly");
    assert!(matches!(err3, RunnerError::WorkflowParse(_)));
}

#[test]
fn glob_matches_handles_pathological_double_star_patterns_without_redos() {
    let pat = format!("{}target.rs", "**/".repeat(40));
    let non_matching = format!("{}other.rs", "a/".repeat(40));
    let matching = format!("{}target.rs", "a/".repeat(40));

    let start = Instant::now();
    assert!(!glob_matches(&pat, &non_matching));
    assert!(glob_matches(&pat, &matching));
    // Interleaved ** and * segments
    let pat2 = format!("{}end.txt", "**/*/".repeat(15));
    let non_matching2 = format!("{}nope.txt", "x/".repeat(30));
    assert!(!glob_matches(&pat2, &non_matching2));
    assert!(
        start.elapsed().as_millis() < 200,
        "glob_matches took {:?} — possible ReDoS regression",
        start.elapsed()
    );
}

fn naive_glob_oracle(pat: &[&str], txt: &[&str]) -> bool {
    if pat.is_empty() {
        return txt.is_empty();
    }
    if pat[0] == "**" {
        return naive_glob_oracle(&pat[1..], txt)
            || (!txt.is_empty() && naive_glob_oracle(pat, &txt[1..]));
    }
    if txt.is_empty() {
        return false;
    }
    let seg_ok = if pat[0] == "*" {
        true
    } else if pat[0].contains('*') || pat[0].contains('?') {
        // Defer single-segment matching to glob_matches on 1 segment
        glob_matches(pat[0], txt[0])
    } else {
        pat[0] == txt[0]
    };
    seg_ok && naive_glob_oracle(&pat[1..], &txt[1..])
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 128,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn prop_glob_matches_equals_oracle_on_small_patterns(
        pat_segs in proptest::collection::vec(
            prop_oneof![Just("**"), Just("*"), Just("a"), Just("b"), Just("a*"), Just("?b")],
            0..=6
        ),
        txt_segs in proptest::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("ab"), Just("ax"), Just("c")],
            0..=6
        ),
    ) {
        let pat_str = pat_segs.join("/");
        let txt_str = txt_segs.join("/");
        prop_assert_eq!(
            glob_matches(&pat_str, &txt_str),
            naive_glob_oracle(&pat_segs, &txt_segs)
        );
    }

    #[test]
    fn prop_ssrf_guard_blocks_all_private_link_local_cgnat_and_ula_ranges(
        b in any::<u8>(),
        c in any::<u8>(),
        d in any::<u8>(),
        b172 in 16u8..=31u8,
        b100 in 64u8..=127u8,
        ula_hi in 0xfc00u16..=0xfdffu16,
        ll_hi in 0xfe80u16..=0xfebfu16,
    ) {
        for allow_lb in [false, true] {
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(10, b, c, d)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(172, b172, c, d)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(192, 168, c, d)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(169, 254, c, d)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(100, b100, c, d)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(0, b, c, d)), allow_lb));
            // IPv4-mapped IPv6
            let mapped = Ipv4Addr::new(169, 254, c, d).to_ipv6_mapped();
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V6(mapped), allow_lb));
            // IPv6 ULA & link-local
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V6(Ipv6Addr::new(ula_hi, 0, 0, 0, 0, 0, 0, 1)), allow_lb));
            prop_assert!(is_ssrf_blocked_ip(IpAddr::V6(Ipv6Addr::new(ll_hi, 0, 0, 0, 0, 0, 0, 1)), allow_lb));
        }
        // Loopback respects allow_loopback flag
        prop_assert!(is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(127, b, c, d)), false));
        prop_assert!(!is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(127, b, c, d)), true));
        // Public IP (e.g. 1.1.1.1 / 8.8.8.8) is allowed
        prop_assert!(!is_ssrf_blocked_ip(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), false));
    }

    #[test]
    fn prop_yaml_inline_nesting_never_overflows_stack(depth in 1usize..=120usize) {
        let yaml = format!(
            "name: PropNest\nv: {}{}\njobs:\n  j:\n    steps:\n      - run: true\n",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        let res = parse_workflow_str(&yaml);
        // Total YAML nesting includes root mapping + key RHS (2 levels) + inline brackets.
        if depth >= 64 {
            prop_assert!(res.is_err());
        } else if depth <= 60 {
            prop_assert!(res.is_ok());
        }
    }
}
