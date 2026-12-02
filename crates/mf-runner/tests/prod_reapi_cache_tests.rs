//! Production integration & security tests for `mf_runner::reapi_cache`:
//! - `POST /v2/{instance}/cas:findMissingBlobs`, `PUT`/`HEAD`/`GET /v2/{instance}/cas/{hash}/{size}`,
//!   `POST /v2/{instance}/cas:batchUpdateBlobs`, and `GET`/`PUT /v2/{instance}/ac/{hash}/{size}`.
//! - SQLite WAL persistence of `reapi_action_cache` and CAS output-digest referential integrity.
//! - SHA-256 & byte-length tamper rejection on upload (`400`) and on-disk corruption detection (`500`).
//! - Cacheract PR cache-poisoning defense (`403 Forbidden` on `X-Makefast-Untrusted-Trigger: true`
//!   and `read_only_for_untrusted: true`).
//! - `RecordingHttpProxy` live capture and deterministic offline replay.

use std::convert::Infallible;
use std::fs;

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_protocol::sha256_hex;
use mf_runner::{
    BatchUpdateBlobRequestEntry, BatchUpdateBlobsRequest, FindMissingBlobsRequest,
    FindMissingBlobsResponse, ReapiActionResult, ReapiCacheConfig, ReapiCacheServer, ReapiDigest,
    ReapiOutputFile, RecordingHttpProxy, UNTRUSTED_TRIGGER_HEADER,
};
use rusqlite::Connection;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[tokio::test]
async fn reapi_cas_find_missing_upload_download_and_sqlite_wal_action_cache_roundtrip() {
    let tmp = TempDir::new().expect("tempdir");
    let cache_root = tmp.path().join("reapi-store");
    let write_token = "reapi-trusted-ci-writer-token-1";

    let handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&cache_root).with_write_token(write_token),
    )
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

    // 1. Both blobs are initially reported missing by `cas:findMissingBlobs` (unauthenticated read).
    let missing_resp: FindMissingBlobsResponse = client
        .post(format!("{base}/v2/makefast-ci/cas:findMissingBlobs"))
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
            "{base}/v2/makefast-ci/ac/{action_hash}/{action_size}"
        ))
        .bearer_auth(write_token)
        .json(&action_result)
        .send()
        .await
        .unwrap();
    assert_eq!(premature_ac.status(), StatusCode::BAD_REQUEST);

    // 3. Upload `blob_bin` via `PUT /cas/{hash}/{size}` and `blob_stdout` via `cas:batchUpdateBlobs`.
    let put_cas = client
        .put(format!(
            "{base}/v2/makefast-ci/cas/{}/{}",
            digest_bin.hash, digest_bin.size_bytes
        ))
        .bearer_auth(write_token)
        .body(blob_bin.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put_cas.status(), StatusCode::OK);

    let batch_cas = client
        .post(format!("{base}/v2/makefast-ci/cas:batchUpdateBlobs"))
        .bearer_auth(write_token)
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

    // 4. `findMissingBlobs` now reports 0 missing blobs; HEAD and GET verify exact bytes without auth.
    let missing_after: FindMissingBlobsResponse = client
        .post(format!("{base}/v2/makefast-ci/cas:findMissingBlobs"))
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
            "{base}/v2/makefast-ci/cas/{}/{}",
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
            "{base}/v2/makefast-ci/cas/{}/{}",
            digest_bin.hash, digest_bin.size_bytes
        ))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), blob_bin);

    // 5. ActionCache miss (`404`), then authenticated PUT (`200`), then unauthenticated hit (`200`), plus SQLite WAL check.
    let ac_miss = client
        .get(format!(
            "{base}/v2/makefast-ci/ac/{action_hash}/{action_size}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(ac_miss.status(), StatusCode::NOT_FOUND);

    let ac_put = client
        .put(format!(
            "{base}/v2/makefast-ci/ac/{action_hash}/{action_size}"
        ))
        .bearer_auth(write_token)
        .json(&action_result)
        .send()
        .await
        .unwrap();
    assert_eq!(ac_put.status(), StatusCode::OK);

    let ac_hit: ReapiActionResult = client
        .get(format!(
            "{base}/v2/makefast-ci/ac/{action_hash}/{action_size}"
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
    let write_token = "reapi-sec-test-writer-token";

    let handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&cache_root).with_write_token(write_token),
    )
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
        .bearer_auth(write_token)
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
        .bearer_auth(write_token)
        .body(legit_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(bad_size_resp.status(), StatusCode::BAD_REQUEST);

    // 3. Trusted authenticated upload succeeds (`200 OK`).
    let ok_put = client
        .put(format!("{base}/v2/default/cas/{legit_hash}/{legit_size}"))
        .bearer_auth(write_token)
        .body(legit_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_put.status(), StatusCode::OK);

    // 4. Untrusted PR request (`X-Makefast-Untrusted-Trigger: true`) can READ (`200 OK`),
    //    but ALL `PUT` / `POST` writes (`cas`, `ac`, `cas:batchUpdateBlobs`) fail with `403 Forbidden`
    //    (even if a token were accidentally included)!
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
        .bearer_auth(write_token)
        .body(poison_blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(poison_cas.status(), StatusCode::FORBIDDEN);
    assert!(!handle.cas_blob_path(&poison_hash).exists());

    let poison_ac = client
        .put(format!("{base}/v2/default/ac/{poison_hash}/12"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .bearer_auth(write_token)
        .json(&ReapiActionResult::default())
        .send()
        .await
        .unwrap();
    assert_eq!(poison_ac.status(), StatusCode::FORBIDDEN);

    let poison_batch = client
        .post(format!("{base}/v2/default/cas:batchUpdateBlobs"))
        .header(UNTRUSTED_TRIGGER_HEADER, "true")
        .bearer_auth(write_token)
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

    // 5. Server configured with `read_only_for_untrusted: true` blocks `PUT` even WITH a write token!
    let ro_handle = ReapiCacheServer::new(
        ReapiCacheConfig::new(&cache_root)
            .with_read_only_for_untrusted(true)
            .with_write_token(write_token),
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
        .bearer_auth(write_token)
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
    let recorder = RecordingHttpProxy::new(false);
    let rec_handle = recorder
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let live_resp = client
        .get(rec_handle.base_url())
        .header("X-Makefast-Target-Url", &target_url)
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
        .header("X-Makefast-Target-Url", &target_url)
        .send()
        .await
        .unwrap();
    assert_eq!(replay_resp.status(), StatusCode::OK);
    assert_eq!(
        replay_resp
            .headers()
            .get("x-makefast-proxy-replay")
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
            "X-Makefast-Target-Url",
            format!("http://{upstream_addr}/unrecorded"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(miss_resp.status(), StatusCode::BAD_GATEWAY);

    replay_handle.shutdown().await;
}

#[tokio::test]
async fn reapi_requires_bearer_write_token_and_blocks_header_omission_or_spoofing_poisoning() {
    let tmp = TempDir::new().expect("tempdir");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Server started WITHOUT `write_token` operates strictly read-only: even when omitting
    //    `X-Makefast-Untrusted-Trigger` completely (or sending `false`), CAS & AC writes fail (`403`).
    let no_tok_root = tmp.path().join("reapi-no-write-token");
    let no_tok_srv = ReapiCacheServer::new(ReapiCacheConfig::new(&no_tok_root))
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start read-only-by-default ReapiCacheServer");
    let no_tok_base = no_tok_srv.base_url();

    let sample_blob = b"unauthenticated-write-attempt";
    let sample_hash = sha256_hex(sample_blob);
    let no_tok_cas = client
        .put(format!(
            "{no_tok_base}/v2/ci/cas/{sample_hash}/{}",
            sample_blob.len()
        ))
        .body(sample_blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok_cas.status(), StatusCode::FORBIDDEN);
    assert!(!no_tok_srv.cas_blob_path(&sample_hash).exists());

    let no_tok_ac = client
        .put(format!("{no_tok_base}/v2/ci/ac/{sample_hash}/16"))
        .json(&ReapiActionResult::default())
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok_ac.status(), StatusCode::FORBIDDEN);

    let no_tok_batch = client
        .post(format!("{no_tok_base}/v2/ci/cas:batchUpdateBlobs"))
        .json(&BatchUpdateBlobsRequest {
            requests: vec![BatchUpdateBlobRequestEntry {
                digest: ReapiDigest {
                    hash: sample_hash.clone(),
                    size_bytes: sample_blob.len() as u64,
                },
                data_base64: BASE64_STANDARD.encode(sample_blob),
            }],
        })
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok_batch.status(), StatusCode::FORBIDDEN);
    no_tok_srv.shutdown().await;

    // 2. Server started WITH `write_token`: upload trusted CAS blob + ActionCache entry, then
    //    verify an untrusted client omitting `X-Makefast-Untrusted-Trigger`, sending
    //    `X-Makefast-Untrusted-Trigger: false`, or presenting a wrong Bearer token cannot mutate
    //    CAS (`PUT`, `cas:batchUpdateBlobs`) or overwrite the trusted `ActionCache` entry!
    let auth_root = tmp.path().join("reapi-bearer-write-auth");
    let write_token = "reapi-main-branch-ci-secret-2026";
    let srv = ReapiCacheServer::new(ReapiCacheConfig::new(&auth_root))
        .with_write_token(write_token)
        .start("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start authenticated ReapiCacheServer");
    let base = srv.base_url();

    let trusted_blob = b"trusted-compiled-release-binary-v1";
    let trusted_digest = ReapiDigest {
        hash: sha256_hex(trusted_blob),
        size_bytes: trusted_blob.len() as u64,
    };
    let action_key_bytes = b"bazel-release-build-action-key";
    let action_hash = sha256_hex(action_key_bytes);
    let action_size = action_key_bytes.len();
    let trusted_ac = ReapiActionResult {
        output_files: vec![ReapiOutputFile {
            path: "bazel-out/bin/release_server".to_string(),
            digest: trusted_digest.clone(),
            is_executable: true,
        }],
        exit_code: 0,
        stdout_digest: None,
        stderr_digest: None,
        stdout_raw_base64: None,
        stderr_raw_base64: None,
    };

    let put_trusted_blob = client
        .put(format!(
            "{base}/v2/prod-ci/cas/{}/{}",
            trusted_digest.hash, trusted_digest.size_bytes
        ))
        .bearer_auth(write_token)
        .body(trusted_blob.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put_trusted_blob.status(), StatusCode::OK);

    let put_trusted_ac = client
        .put(format!(
            "{base}/v2/prod-ci/ac/{action_hash}/{action_size}"
        ))
        .bearer_auth(write_token)
        .json(&trusted_ac)
        .send()
        .await
        .unwrap();
    assert_eq!(put_trusted_ac.status(), StatusCode::OK);

    // Attacker crafts a malicious blob and tries to poison CAS and overwrite the trusted ActionCache key.
    let evil_blob = b"trojaned-release-binary-backdoor!!";
    let evil_digest = ReapiDigest {
        hash: sha256_hex(evil_blob),
        size_bytes: evil_blob.len() as u64,
    };
    let evil_ac = ReapiActionResult {
        output_files: vec![ReapiOutputFile {
            path: "bazel-out/bin/release_server".to_string(),
            digest: evil_digest.clone(),
            is_executable: true,
        }],
        exit_code: 0,
        ..Default::default()
    };

    for (attempt_label, untrusted_hdr, bearer_opt) in [
        ("omitted_header_no_token", None, None),
        ("spoofed_false_header_no_token", Some("false"), None),
        (
            "spoofed_false_header_wrong_token",
            Some("false"),
            Some("wrong-reapi-bearer-token"),
        ),
    ] {
        // Attempt 1: PUT /cas/...
        let mut cas_req = client
            .put(format!(
                "{base}/v2/prod-ci/cas/{}/{}",
                evil_digest.hash, evil_digest.size_bytes
            ))
            .body(evil_blob.to_vec());
        if let Some(h) = untrusted_hdr {
            cas_req = cas_req.header(UNTRUSTED_TRIGGER_HEADER, h);
        }
        if let Some(tok) = bearer_opt {
            cas_req = cas_req.bearer_auth(tok);
        }
        let cas_resp = cas_req.send().await.unwrap();
        assert_eq!(
            cas_resp.status(),
            StatusCode::UNAUTHORIZED,
            "{attempt_label}: PUT /cas must fail with 401 Unauthorized"
        );

        // Attempt 2: POST /cas:batchUpdateBlobs
        let mut batch_req = client
            .post(format!("{base}/v2/prod-ci/cas:batchUpdateBlobs"))
            .json(&BatchUpdateBlobsRequest {
                requests: vec![BatchUpdateBlobRequestEntry {
                    digest: evil_digest.clone(),
                    data_base64: BASE64_STANDARD.encode(evil_blob),
                }],
            });
        if let Some(h) = untrusted_hdr {
            batch_req = batch_req.header(UNTRUSTED_TRIGGER_HEADER, h);
        }
        if let Some(tok) = bearer_opt {
            batch_req = batch_req.bearer_auth(tok);
        }
        let batch_resp = batch_req.send().await.unwrap();
        assert_eq!(
            batch_resp.status(),
            StatusCode::UNAUTHORIZED,
            "{attempt_label}: POST /cas:batchUpdateBlobs must fail with 401 Unauthorized"
        );

        // Attempt 3: PUT /ac/... overwriting trusted action_hash
        let mut ac_req = client
            .put(format!(
                "{base}/v2/prod-ci/ac/{action_hash}/{action_size}"
            ))
            .json(&evil_ac);
        if let Some(h) = untrusted_hdr {
            ac_req = ac_req.header(UNTRUSTED_TRIGGER_HEADER, h);
        }
        if let Some(tok) = bearer_opt {
            ac_req = ac_req.bearer_auth(tok);
        }
        let ac_resp = ac_req.send().await.unwrap();
        assert_eq!(
            ac_resp.status(),
            StatusCode::UNAUTHORIZED,
            "{attempt_label}: PUT /ac must fail with 401 Unauthorized"
        );
    }

    assert!(
        !srv.cas_blob_path(&evil_digest.hash).exists(),
        "evil blob must never be written to CAS disk"
    );

    // Unauthenticated CI reader fetches ActionCache and CAS -> original trusted digest & bytes intact!
    let reader_ac_resp = client
        .get(format!(
            "{base}/v2/prod-ci/ac/{action_hash}/{action_size}"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reader_ac_resp.status(), StatusCode::OK);
    let fetched_ac: ReapiActionResult = reader_ac_resp.json().await.unwrap();
    assert_eq!(fetched_ac, trusted_ac);
    assert_eq!(fetched_ac.output_files[0].digest, trusted_digest);

    let reader_cas_resp = client
        .get(format!(
            "{base}/v2/prod-ci/cas/{}/{}",
            trusted_digest.hash, trusted_digest.size_bytes
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reader_cas_resp.status(), StatusCode::OK);
    assert_eq!(reader_cas_resp.bytes().await.unwrap().as_ref(), trusted_blob);

    srv.shutdown().await;
}
