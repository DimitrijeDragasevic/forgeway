//! Production integration & security tests for `fw_runner::reapi_cache`:
//! - `POST /v2/{instance}/cas:findMissingBlobs`, `PUT`/`HEAD`/`GET /v2/{instance}/cas/{hash}/{size}`,
//!   `POST /v2/{instance}/cas:batchUpdateBlobs`, and `GET`/`PUT /v2/{instance}/ac/{hash}/{size}`.
//! - SQLite WAL persistence of `reapi_action_cache` and CAS output-digest referential integrity.
//! - SHA-256 & byte-length tamper rejection on upload (`400`) and on-disk corruption detection (`500`).
//! - Cacheract PR cache-poisoning defense (`403 Forbidden` on `X-Forgeway-Untrusted-Trigger: true`
//!   and `read_only_for_untrusted: true`).
//! - `RecordingHttpProxy` live capture and deterministic offline replay.

use std::convert::Infallible;
use std::fs;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use fw_protocol::sha256_hex;
use fw_runner::{
    BatchUpdateBlobRequestEntry, BatchUpdateBlobsRequest, FindMissingBlobsRequest,
    FindMissingBlobsResponse, ReapiActionResult, ReapiCacheConfig, ReapiCacheServer, ReapiDigest,
    ReapiOutputFile, RecordingHttpProxy, UNTRUSTED_TRIGGER_HEADER,
};
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[tokio::test]
async fn reapi_cas_find_missing_upload_download_and_sqlite_wal_action_cache_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_root = tmp.path().join("reapi-store");

    let handle = ReapiCacheServer::new(ReapiCacheConfig::new(&cache_root))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start ReapiCacheServer");
    let base = handle.base_url();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let blob_bin = b"ELF-compiled-artifact-bytes-v1";
    let blob_stdout = b"Compiling app v1.0.0\nFinished release\n";
    let digest_bin = ReapiDigest {
        hash: sha256_hex(blob_bin),
        size_bytes: blob_bin.len() as u64,
    };
    let digest_stdout = ReapiDigest {
        hash: sha256_hex(blob_stdout),
        size_bytes: blob_stdout.len() as u64,
    };

    // 1. Both blobs are initially reported missing by `cas:findMissingBlobs`.
    let missing_resp: FindMissingBlobsResponse = client
        .post(format!("{base}/v2/forgeway-ci/cas:findMissingBlobs"))
        .json(&FindMissingBlobsRequest {
            blob_digests: vec![digest_bin.clone(), digest_stdout.clone()],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(missing_resp.missing_blob_digests.len(), 2);

    // 2. ActionResult referencing missing CAS blobs must be rejected (`400 Bad Request`).
    let action_bytes = b"bazel-action-proto-v1";
    let action_hash = sha256_hex(action_bytes);
    let action_size = action_bytes.len();
    let action_result = ReapiActionResult {
        output_files: vec![ReapiOutputFile {
            path: "bazel-out/bin/app".to_string(),
            digest: digest_bin.clone(),
            is_executable: true,
        }],
        exit_code: 0,
        stdout_digest: Some(digest_stdout.clone()),
        stderr_digest: None,
        stdout_raw_base64: None,
        stderr_raw_base64: None,
    };

    let premature_ac = client
        .put(format!(
            "{base}/v2/forgeway-ci/ac/{action_hash}/{action_size}"
        ))
        .json(&action_result)
        .send()
        .await
        .unwrap();
    assert_eq!(premature_ac.status(), StatusCode::BAD_REQUEST);

    // 3. Upload `blob_bin` via `PUT /cas/{hash}/{size}` and `blob_stdout` via `cas:batchUpdateBlobs`.
    let put_cas = client
        .put(format!(
            "{base}/v2/forgeway-ci/cas/{}/{}",
            digest_bin.hash, digest_bin.size_bytes
        ))
        .body(blob_bin.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put_cas.status(), StatusCode::OK);

    let batch_cas = client
        .post(format!("{base}/v2/forgeway-ci/cas:batchUpdateBlobs"))
        .json(&BatchUpdateBlobsRequest {
            requests: vec![BatchUpdateBlobRequestEntry {
                digest: digest_stdout.clone(),
                data_base64: BASE64_STANDARD.encode(blob_stdout),
            }],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(batch_cas.status(), StatusCode::OK);

    // 4. `findMissingBlobs` now reports 0 missing blobs; HEAD and GET verify exact bytes.
    let missing_after: FindMissingBlobsResponse = client
        .post(format!("{base}/v2/forgeway-ci/cas:findMissingBlobs"))
        .json(&FindMissingBlobsRequest {
            blob_digests: vec![digest_bin.clone(), digest_stdout.clone()],
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(missing_after.missing_blob_digests.is_empty());

    let head_resp = client
        .head(format!(
            "{base}/v2/forgeway-ci/cas/{}/{}",
            digest_bin.hash, digest_bin.size_bytes
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp
            .headers()
            .get("content-length")
            .unwrap()
            .to_str()
            .unwrap(),
        blob_bin.len().to_string()
    );

    let downloaded = client
        .get(format!(
            "{base}/v2/forgeway-ci/cas/{}/{}",
            digest_bin.hash, digest_bin.size_bytes
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), blob_bin);

    // 5. ActionCache miss (`404`), then PUT (`200`), then hit (`200`), plus SQLite WAL check.
    let ac_miss = client
        .get(format!(
            "{base}/v2/forgeway-ci/ac/{action_hash}/{action_size}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ac_miss.status(), StatusCode::NOT_FOUND);

    let ac_put = client
        .put(format!(
            "{base}/v2/forgeway-ci/ac/{action_hash}/{action_size}"
        ))
        .json(&action_result)
        .send()
        .await
        .unwrap();
    assert_eq!(ac_put.status(), StatusCode::OK);

    let ac_hit: ReapiActionResult = client
        .get(format!(
            "{base}/v2/forgeway-ci/ac/{action_hash}/{action_size}"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ac_hit, action_result);

    let sqlite_conn = Connection::open(cache_root.join("reapi_action_cache.sqlite3")).unwrap();
    let journal_mode: String = sqlite_conn
        .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
    let row_count: i64 = sqlite_conn
        .query_row("SELECT COUNT(*) FROM reapi_action_cache", [], |r| r.get(0))
        .unwrap();
    assert_eq!(row_count, 1);

    handle.shutdown().await;
}

#[tokio::test]
async fn reapi_enforces_sha256_tamper_rejection_and_untrusted_pr_read_only_403() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_root = tmp.path().join("sec-reapi");

    let handle = ReapiCacheServer::new(ReapiCacheConfig::new(&cache_root))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let base = handle.base_url();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let legit_bytes = b"clean-trusted-main-branch-object";
    let legit_hash = sha256_hex(legit_bytes);
    let legit_size = legit_bytes.len();

    // 1. Upload with tampered bytes (same length, wrong SHA-256) -> 400 Bad Request!
    let tampered_bytes = b"EVIL!-trusted-main-branch-object";
    assert_eq!(tampered_bytes.len(), legit_size);
    let bad_hash_resp = client
        .put(format!("{base}/v2/default/cas/{legit_hash}/{legit_size}"))
        .body(tampered_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_hash_resp.status(), StatusCode::BAD_REQUEST);
    assert!(!handle.cas_blob_path(&legit_hash).exists());

    // 2. Upload with wrong declared size -> 400 Bad Request!
    let bad_size_resp = client
        .put(format!(
            "{base}/v2/default/cas/{legit_hash}/{}",
            legit_size + 1
        ))
        .body(legit_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_size_resp.status(), StatusCode::BAD_REQUEST);

    // 3. Trusted upload succeeds (`200 OK`).
    let ok_put = client
        .put(format!("{base}/v2/default/cas/{legit_hash}/{legit_size}"))
        .body(legit_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_put.status(), StatusCode::OK);

    // 4. Untrusted PR request (`X-Forgeway-Untrusted-Trigger: true`) can READ (`200 OK`),
    //    but ALL `PUT` / `POST` writes (`cas`, `ac`, `cas:batchUpdateBlobs`) fail with `403 Forbidden`!
    let untrusted_get = client
        .get(format!("{base}/v2/default/cas/{legit_hash}/{legit_size}"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .send()
        .await
        .unwrap();
    assert_eq!(untrusted_get.status(), StatusCode::OK);
    assert_eq!(untrusted_get.bytes().await.unwrap().as_ref(), legit_bytes);

    let poison_blob = b"poisoned-pr-artifact";
    let poison_hash = sha256_hex(poison_blob);
    let poison_cas = client
        .put(format!(
            "{base}/v2/default/cas/{poison_hash}/{}",
            poison_blob.len()
        ))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .body(poison_blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(poison_cas.status(), StatusCode::FORBIDDEN);
    assert!(!handle.cas_blob_path(&poison_hash).exists());

    let poison_ac = client
        .put(format!("{base}/v2/default/ac/{poison_hash}/12"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .json(&ReapiActionResult::default())
        .send()
        .await
        .unwrap();
    assert_eq!(poison_ac.status(), StatusCode::FORBIDDEN);

    let poison_batch = client
        .post(format!("{base}/v2/default/cas:batchUpdateBlobs"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .json(&BatchUpdateBlobsRequest {
            requests: vec![BatchUpdateBlobRequestEntry {
                digest: ReapiDigest {
                    hash: poison_hash.clone(),
                    size_bytes: poison_blob.len() as u64,
                },
                data_base64: BASE64_STANDARD.encode(poison_blob),
            }],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(poison_batch.status(), StatusCode::FORBIDDEN);

    // 5. Server configured with `read_only_for_untrusted: true` blocks `PUT` even WITHOUT headers!
    let ro_handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&cache_root).with_read_only_for_untrusted(true),
    )
    .start("127.0.0.1:0".parse().unwrap())
    .await
    .unwrap();
    let ro_base = ro_handle.base_url();

    let ro_get = client
        .get(format!(
            "{ro_base}/v2/default/cas/{legit_hash}/{legit_size}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_get.status(), StatusCode::OK);

    let ro_put = client
        .put(format!(
            "{ro_base}/v2/default/cas/{poison_hash}/{}",
            poison_blob.len()
        ))
        .body(poison_blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ro_put.status(), StatusCode::FORBIDDEN);

    // 6. On-disk corruption detection: mutate stored CAS file on disk -> GET refuses (`500`).
    fs::write(handle.cas_blob_path(&legit_hash), tampered_bytes).unwrap();
    let corrupted_get = client
        .get(format!("{base}/v2/default/cas/{legit_hash}/{legit_size}"))
        .send()
        .await
        .unwrap();
    assert_eq!(corrupted_get.status(), StatusCode::INTERNAL_SERVER_ERROR);

    ro_handle.shutdown().await;
    handle.shutdown().await;
}

#[tokio::test]
async fn recording_http_proxy_captures_live_upstream_and_replays_offline() {
    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let (up_stop_tx, mut up_stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut up_stop_rx => break,
                accepted = upstream_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    tokio::spawn(async move {
                        let svc = service_fn(|_req: Request<Incoming>| async move {
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from_static(br#"{"crate":"serde","v":"1.0.215"}"#)))
                                    .unwrap(),
                            )
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let target_url = format!("http://{upstream_addr}/api/v1/crates/serde");
    let recorder = RecordingHttpProxy::new(false).with_allow_loopback_upstream(true);
    let rec_handle = recorder
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let live_resp = client
        .get(rec_handle.base_url())
        .header("X-Forgeway-Target-Url", &target_url)
        .send()
        .await
        .unwrap();
    assert_eq!(live_resp.status(), StatusCode::OK);
    let live_body = live_resp.bytes().await.unwrap();
    assert_eq!(live_body.as_ref(), br#"{"crate":"serde","v":"1.0.215"}"#);

    let captured = recorder.export_recordings();
    assert_eq!(captured.len(), 1);

    // Shut down upstream completely and replay offline!
    let _ = up_stop_tx.send(());
    rec_handle.shutdown().await;

    let offline_proxy = RecordingHttpProxy::from_recordings(captured);
    let replay_handle = offline_proxy
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();

    let replay_resp = client
        .get(replay_handle.base_url())
        .header("X-Forgeway-Target-Url", &target_url)
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    assert_eq!(
        replay_resp
            .headers()
            .get("x-forgeway-proxy-replay")
            .unwrap(),
        "hit"
    );
    assert_eq!(
        replay_resp.bytes().await.unwrap().as_ref(),
        br#"{"crate":"serde","v":"1.0.215"}"#
    );

    // Unrecorded URL fails closed with 502 Bad Gateway in offline replay mode.
    let miss_resp = client
        .get(replay_handle.base_url())
        .header(
            "X-Forgeway-Target-Url",
            format!("http://{upstream_addr}/unrecorded"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(miss_resp.status(), StatusCode::BAD_GATEWAY);

    replay_handle.shutdown().await;
}

#[tokio::test]
async fn reapi_redacts_write_token_in_debug_and_blocks_header_spoofing_poisoning() {
    let tmp = tempfile::tempdir().unwrap();
    let secret_tok = "reapi-super-secret-write-token-777";
    let cfg = ReapiCacheConfig::new(tmp.path()).with_write_auth_token(format!("  {secret_tok}  "));
    let dbg = format!("{cfg:?}");
    assert!(
        !dbg.contains(secret_tok),
        "Debug output leaked token: {dbg}"
    );
    assert!(dbg.contains("[REDACTED]"));

    let handle = ReapiCacheServer::new(cfg)
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start authenticated reapi server");
    let base = handle.base_url();
    let client = reqwest::Client::new();

    let legit = b"trusted-artifact-v1";
    let legit_hash = sha256_hex(legit);
    let put_ok = client
        .put(format!(
            "{base}/v2/default/cas/{legit_hash}/{}",
            legit.len()
        ))
        .header("Authorization", format!("Bearer {secret_tok}"))
        .body(legit.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put_ok.status(), StatusCode::OK);

    // Spoofing `X-Forgeway-Untrusted-Trigger: false` without a valid Bearer token MUST still fail with 401!
    let poison = b"spoofed-header-poison";
    let poison_hash = sha256_hex(poison);
    let spoofed_cas = client
        .put(format!(
            "{base}/v2/default/cas/{poison_hash}/{}",
            poison.len()
        ))
        .header(UNTRUSTED_TRIGGER_HEADER, "false")
        .body(poison.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(spoofed_cas.status(), StatusCode::UNAUTHORIZED);

    let spoofed_batch = client
        .post(format!("{base}/v2/default/cas:batchUpdateBlobs"))
        .header(UNTRUSTED_TRIGGER_HEADER, "false")
        .json(&BatchUpdateBlobsRequest {
            requests: vec![BatchUpdateBlobRequestEntry {
                digest: ReapiDigest {
                    hash: poison_hash.clone(),
                    size_bytes: poison.len() as u64,
                },
                data_base64: BASE64_STANDARD.encode(poison),
            }],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(spoofed_batch.status(), StatusCode::UNAUTHORIZED);

    let spoofed_ac = client
        .put(format!("{base}/v2/default/ac/{legit_hash}/12"))
        .header(UNTRUSTED_TRIGGER_HEADER, "false")
        .json(&ReapiActionResult::default())
        .send()
        .await
        .unwrap();
    assert_eq!(spoofed_ac.status(), StatusCode::UNAUTHORIZED);

    // Unauthenticated reads of the trusted artifact remain intact.
    let read_ok = client
        .get(format!(
            "{base}/v2/default/cas/{legit_hash}/{}",
            legit.len()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(read_ok.status(), StatusCode::OK);
    assert_eq!(read_ok.bytes().await.unwrap().as_ref(), legit);

    handle.shutdown().await;
}
