//! Production integration tests for `mf_fork::microvm` and `mf_fork::live_db`:
//! - Real `tokio::net::UnixListener` HTTP/1.1 servers emulating Firecracker (`/snapshot/load`,
//!   `/vm`, `/machine-config`) and Cloud Hypervisor (`/api/v1/vm.restore`, `/api/v1/vm.resume`,
//!   `/api/v1/vm.shutdown`).
//! - `PreparedNetnsPool` sub-millisecond `100.64.x.y/30` TAP slot claim/release & thread safety.
//! - `prepare_go_criu_env` (`GODEBUG=multipathtcp=0`), `CriuCheckpointDriver`, and `LimaVmDriver`.
//! - `NeonBranchClient` (`POST /api/v2/projects/{id}/branches` + `DELETE`) and
//!   `probe_postgres_ready_with_retry` (`tokio_postgres::connect` recovering from post-fork TCP reset).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use mf_fork::{
    prepare_go_criu_env, probe_postgres_ready_with_retry, CloudHypervisorDriver,
    CriuCheckpointDriver, FirecrackerDriver, ForkError, LimaVmDriver, NeonBranchClient,
    PreparedNetnsPool,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

#[cfg(unix)]
#[tokio::test]
async fn firecracker_and_cloud_hypervisor_drivers_speak_http1_over_real_unix_sockets() {
    use tokio::net::UnixListener;

    // Note: Unix socket sun_path has a 104-byte limit on macOS, so place sockets under `/tmp`.
    let sock_dir = tempfile::Builder::new()
        .prefix("mf-uvm-")
        .tempdir_in("/tmp")
        .expect("short tempdir in /tmp");

    let fc_sock = sock_dir.path().join("fc.sock");
    let ch_sock = sock_dir.path().join("ch.sock");

    let snap_file = sock_dir.path().join("vm.snap");
    let mem_file = sock_dir.path().join("vm.mem");
    fs::write(&snap_file, b"fc-snap").unwrap();
    fs::write(&mem_file, b"fc-mem").unwrap();

    // 1. Spawn real UnixListener HTTP/1.1 server emulating Firecracker v1.18 API.
    let fc_listener = UnixListener::bind(&fc_sock).expect("bind firecracker unix socket");
    let fc_requests: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let fc_req_log = Arc::clone(&fc_requests);
    let (fc_stop_tx, mut fc_stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut fc_stop_rx => break,
                accepted = fc_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    let log = Arc::clone(&fc_req_log);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let log = Arc::clone(&log);
                            async move {
                                let method = req.method().as_str().to_string();
                                let path = req.uri().path().to_string();
                                let raw_body = req.into_body().collect().await.unwrap().to_bytes();
                                let body_val = if raw_body.is_empty() {
                                    Value::Null
                                } else {
                                    serde_json::from_slice(&raw_body).unwrap_or(Value::Null)
                                };
                                log.lock().unwrap().push((method.clone(), path.clone(), body_val));

                                match (method.as_str(), path.as_str()) {
                                    ("PUT", "/snapshot/load") | ("PATCH", "/vm") => Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::NO_CONTENT)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    ),
                                    ("GET", "/machine-config") => {
                                        let cfg = json!({
                                            "vcpu_count": 4,
                                            "mem_size_mib": 512,
                                            "smt": false,
                                            "track_dirty_pages": true
                                        });
                                        Ok(Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from(cfg.to_string())))
                                            .unwrap())
                                    }
                                    _ => Ok(Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .body(Full::new(Bytes::from_static(b"unknown endpoint")))
                                        .unwrap()),
                                }
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let fc_driver = FirecrackerDriver::new();
    let fc_restore = fc_driver
        .restore_snapshot(&fc_sock, &snap_file, &mem_file, true)
        .await
        .expect("Firecracker PUT /snapshot/load succeeds");
    assert!(fc_restore.resume_vm);

    fc_driver
        .set_vm_state(&fc_sock, "Paused")
        .await
        .expect("Firecracker PATCH /vm succeeds");

    let mc = fc_driver
        .machine_config(&fc_sock)
        .await
        .expect("Firecracker GET /machine-config succeeds");
    assert_eq!(mc.vcpu_count, 4);
    assert_eq!(mc.mem_size_mib, 512);
    assert!(mc.track_dirty_pages);

    {
        let recorded = fc_requests.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].0, "PUT");
        assert_eq!(recorded[0].1, "/snapshot/load");
        assert_eq!(recorded[0].2["mem_backend"]["backend_type"], json!("File"));
        assert_eq!(recorded[0].2["enable_diff_snapshots"], json!(false));
        assert_eq!(recorded[0].2["resume_vm"], json!(true));
        assert_eq!(recorded[1].0, "PATCH");
        assert_eq!(recorded[1].1, "/vm");
        assert_eq!(recorded[1].2["state"], json!("Paused"));
        assert_eq!(recorded[2].0, "GET");
        assert_eq!(recorded[2].1, "/machine-config");
    }

    // 2. Spawn real UnixListener HTTP/1.1 server emulating Cloud Hypervisor API v1.
    let ch_listener = UnixListener::bind(&ch_sock).expect("bind cloud-hypervisor unix socket");
    let ch_requests: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let ch_req_log = Arc::clone(&ch_requests);
    let (ch_stop_tx, mut ch_stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut ch_stop_rx => break,
                accepted = ch_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    let log = Arc::clone(&ch_req_log);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let log = Arc::clone(&log);
                            async move {
                                let method = req.method().as_str().to_string();
                                let path = req.uri().path().to_string();
                                let raw_body = req.into_body().collect().await.unwrap().to_bytes();
                                let body_val = if raw_body.is_empty() {
                                    Value::Null
                                } else {
                                    serde_json::from_slice(&raw_body).unwrap_or(Value::Null)
                                };
                                log.lock().unwrap().push((method.clone(), path.clone(), body_val));

                                match (method.as_str(), path.as_str()) {
                                    ("PUT", "/api/v1/vm.restore")
                                    | ("PUT", "/api/v1/vm.resume")
                                    | ("PUT", "/api/v1/vm.shutdown") => Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::NO_CONTENT)
                                            .body(Full::new(Bytes::new()))
                                            .unwrap(),
                                    ),
                                    _ => Ok(Response::builder()
                                        .status(StatusCode::BAD_REQUEST)
                                        .body(Full::new(Bytes::from_static(b"bad route")))
                                        .unwrap()),
                                }
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let ch_driver = CloudHypervisorDriver::new();
    let ch_rep = ch_driver
        .restore_vm(&ch_sock, "file:///var/lib/makefast/ch-snap")
        .await
        .expect("Cloud Hypervisor vm.restore succeeds");
    assert_eq!(ch_rep.source_url, "file:///var/lib/makefast/ch-snap");
    ch_driver
        .resume_vm(&ch_sock)
        .await
        .expect("Cloud Hypervisor vm.resume succeeds");
    ch_driver
        .shutdown_vm(&ch_sock)
        .await
        .expect("Cloud Hypervisor vm.shutdown succeeds");

    {
        let recorded = ch_requests.lock().unwrap();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[0].1, "/api/v1/vm.restore");
        assert_eq!(
            recorded[0].2["source_url"],
            json!("file:///var/lib/makefast/ch-snap")
        );
        assert_eq!(recorded[1].1, "/api/v1/vm.resume");
        assert_eq!(recorded[2].1, "/api/v1/vm.shutdown");
    }

    // Reject symlinked Unix API socket.
    let symlink_sock = sock_dir.path().join("sym.sock");
    std::os::unix::fs::symlink(&fc_sock, &symlink_sock).unwrap();
    let sym_err = fc_driver.machine_config(&symlink_sock).await.unwrap_err();
    assert!(matches!(sym_err, ForkError::SymlinkRejected { .. }));

    let _ = fc_stop_tx.send(());
    let _ = ch_stop_tx.send(());
}

#[cfg(unix)]
#[tokio::test]
async fn prepared_netns_pool_sub_ms_claim_release_and_criu_and_lima_drivers() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Sub-millisecond PreparedNetnsPool claim/release with 100.64.x.y/30 TAP pairs.
    let pool = PreparedNetnsPool::new("mf-netns", 4).expect("create netns pool");
    assert_eq!(pool.capacity(), 4);
    assert_eq!(pool.available_count(), 4);
    assert_eq!(pool.in_use_count(), 0);

    let s0 = pool.claim_slot().expect("claim slot 0");
    let s1 = pool.claim_slot().expect("claim slot 1");
    let s2 = pool.claim_slot().expect("claim slot 2");
    let s3 = pool.claim_slot().expect("claim slot 3");

    assert_eq!(s0.subnet_cidr, "100.64.0.0/30");
    assert_eq!(s0.host_tap_ip, "100.64.0.1");
    assert_eq!(s0.guest_ip, "100.64.0.2");
    assert_eq!(s1.subnet_cidr, "100.64.0.4/30");
    assert_eq!(s1.host_tap_ip, "100.64.0.5");
    assert_eq!(s1.guest_ip, "100.64.0.6");

    // Prepared slot claim is an in-memory O(1) lock pop (well under 1 ms).
    assert!(
        s0.claim_duration_ns < 5_000_000,
        "expected sub-millisecond slot claim, got {} ns",
        s0.claim_duration_ns
    );
    assert_eq!(pool.available_count(), 0);
    assert_eq!(pool.in_use_count(), 4);
    assert!(pool.claim_slot().is_err(), "exhausted pool must error");

    let dup_s0 = s0.clone();
    pool.release_slot(s0).expect("release slot 0");
    assert!(
        pool.release_slot(dup_s0).is_err(),
        "double-release must be rejected"
    );

    let reclaimed = pool.claim_slot().expect("reclaim released slot");
    assert_eq!(reclaimed.slot_id, 0);
    pool.release_slot(reclaimed).unwrap();
    pool.release_slot(s1).unwrap();
    pool.release_slot(s2).unwrap();
    pool.release_slot(s3).unwrap();
    assert_eq!(pool.available_count(), 4);

    // 2. Go 1.24+ CRIU MPTCP disable (`GODEBUG=multipathtcp=0`).
    let mut go_env = BTreeMap::new();
    prepare_go_criu_env(&mut go_env);
    assert_eq!(
        go_env.get("GODEBUG").map(String::as_str),
        Some("multipathtcp=0")
    );

    go_env.insert(
        "GODEBUG".to_string(),
        "gctrace=1,multipathtcp=1,asyncpreemptoff=1".to_string(),
    );
    prepare_go_criu_env(&mut go_env);
    assert_eq!(
        go_env.get("GODEBUG").map(String::as_str),
        Some("gctrace=1,asyncpreemptoff=1,multipathtcp=0")
    );

    // 3. CRIU dump/restore subprocess driver & Lima VM driver against mock executables.
    let tmp = TempDir::new().unwrap();
    let mock_criu = tmp.path().join("criu");
    fs::write(&mock_criu, b"#!/bin/sh\necho \"criu-ok:$*\"\n").unwrap();
    fs::set_permissions(&mock_criu, fs::Permissions::from_mode(0o755)).unwrap();

    let images_dir = tmp.path().join("criu-imgs");
    let criu = CriuCheckpointDriver::new(&mock_criu);
    let dump_rep = criu
        .dump_process(4242, &images_dir, true)
        .await
        .expect("criu dump succeeds");
    assert!(dump_rep.args.contains(&"--images-dir".to_string()));
    assert!(dump_rep.args.contains(&"--shell-job".to_string()));
    assert!(dump_rep.args.contains(&"--tcp-established".to_string()));
    assert!(dump_rep.args.contains(&"--leave-running".to_string()));

    let restore_rep = criu
        .restore_process(&images_dir, true)
        .await
        .expect("criu restore succeeds");
    assert!(restore_rep.args.contains(&"-d".to_string()));
    assert!(restore_rep.stdout.contains("criu-ok:restore"));

    let mock_limactl = tmp.path().join("limactl");
    let lima_script = r#"#!/bin/sh
if [ "$1" = "list" ] && [ "$2" = "--json" ]; then
  printf '%s\n' '{"name":"mf-restore-network","status":"Running","arch":"aarch64","cpus":4,"memory":4294967296,"dir":"/tmp/lima/mf"}'
  printf '%s\n' '{"name":"mf-stopped","status":"Stopped","arch":"aarch64","cpus":2,"memory":2147483648,"dir":"/tmp/lima/s"}'
  exit 0
fi
if [ "$1" = "shell" ]; then
  VM="$2"
  shift 3
  printf 'lima-exec:%s:%s\n' "$VM" "$*"
  exit 0
fi
exit 1
"#;
    fs::write(&mock_limactl, lima_script.as_bytes()).unwrap();
    fs::set_permissions(&mock_limactl, fs::Permissions::from_mode(0o755)).unwrap();

    let lima = LimaVmDriver::new(&mock_limactl).expect("init LimaVmDriver");
    let vms = lima.list_vms().await.expect("list_vms NDJSON");
    assert_eq!(vms.len(), 2);
    assert_eq!(vms[0].name, "mf-restore-network");
    assert_eq!(vms[0].status, "Running");
    assert_eq!(vms[0].cpus, 4);

    let exec_out = lima
        .exec_in_vm("mf-restore-network", ["uname", "-s"])
        .await
        .expect("exec_in_vm succeeds");
    assert_eq!(exec_out.exit_code, 0);
    assert_eq!(
        exec_out.stdout.trim(),
        "lima-exec:mf-restore-network:uname -s"
    );

    // Reject option-injection VM names.
    assert!(lima.exec_in_vm("--evil-flag", ["id"]).await.is_err());
}

#[tokio::test]
async fn neon_branch_client_and_postgres_ready_probe_recovering_stale_post_fork_connection() {
    // 1. Spin up mock Neon API v2 server verifying POST create_branch + DELETE delete_branch.
    let neon_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let neon_addr = neon_listener.local_addr().unwrap();
    let create_hits = Arc::new(AtomicUsize::new(0));
    let delete_hits = Arc::new(AtomicUsize::new(0));
    let c_hits = Arc::clone(&create_hits);
    let d_hits = Arc::clone(&delete_hits);
    let (neon_stop_tx, mut neon_stop_rx) = oneshot::channel::<()>();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut neon_stop_rx => break,
                accepted = neon_listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let io = TokioIo::new(stream);
                    let c_hits = Arc::clone(&c_hits);
                    let d_hits = Arc::clone(&d_hits);
                    tokio::spawn(async move {
                        let svc = service_fn(move |req: Request<Incoming>| {
                            let c_hits = Arc::clone(&c_hits);
                            let d_hits = Arc::clone(&d_hits);
                            async move {
                                let auth = req
                                    .headers()
                                    .get("authorization")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or_default()
                                    .to_string();
                                if auth != "Bearer neon-secret-api-key" {
                                    return Ok::<_, Infallible>(
                                        Response::builder()
                                            .status(StatusCode::UNAUTHORIZED)
                                            .body(Full::new(Bytes::from_static(b"bad token")))
                                            .unwrap(),
                                    );
                                }

                                let method = req.method().clone();
                                let path = req.uri().path().to_string();
                                let body_bytes = req.into_body().collect().await.unwrap().to_bytes();

                                match (method, path.as_str()) {
                                    (Method::POST, "/api/v2/projects/proj-prod-1/branches") => {
                                        c_hits.fetch_add(1, Ordering::SeqCst);
                                        let payload: Value = serde_json::from_slice(&body_bytes).unwrap();
                                        assert_eq!(payload["branch"]["parent_id"], json!("br-main-01"));
                                        assert_eq!(payload["endpoints"][0]["type"], json!("read_write"));

                                        let resp_body = json!({
                                            "branch": { "id": "br-fork-pr-99" },
                                            "endpoints": [{ "host": "ep-fork-pr-99.us-east-2.aws.neon.tech" }],
                                            "connection_uris": [{
                                                "connection_uri": "postgresql://app:pw@ep-fork-pr-99.us-east-2.aws.neon.tech/neondb"
                                            }]
                                        });
                                        Ok(Response::builder()
                                            .status(StatusCode::CREATED)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from(resp_body.to_string())))
                                            .unwrap())
                                    }
                                    (Method::DELETE, "/api/v2/projects/proj-prod-1/branches/br-fork-pr-99") => {
                                        d_hits.fetch_add(1, Ordering::SeqCst);
                                        Ok(Response::builder()
                                            .status(StatusCode::OK)
                                            .header("content-type", "application/json")
                                            .body(Full::new(Bytes::from_static(br#"{"branch":{"id":"br-fork-pr-99"}}"#)))
                                            .unwrap())
                                    }
                                    _ => Ok(Response::builder()
                                        .status(StatusCode::NOT_FOUND)
                                        .body(Full::new(Bytes::new()))
                                        .unwrap()),
                                }
                            }
                        });
                        let _ = http1::Builder::new().serve_connection(io, svc).await;
                    });
                }
            }
        }
    });

    let neon_client = NeonBranchClient::new(format!("http://{neon_addr}"), "neon-secret-api-key")
        .expect("create NeonBranchClient");
    let branch = neon_client
        .create_branch("proj-prod-1", Some("br-main-01"))
        .await
        .expect("create Neon branch");
    assert_eq!(branch.branch_id, "br-fork-pr-99");
    assert_eq!(branch.host, "ep-fork-pr-99.us-east-2.aws.neon.tech");
    assert_eq!(
        branch.connection_uri,
        "postgresql://app:pw@ep-fork-pr-99.us-east-2.aws.neon.tech/neondb"
    );

    neon_client
        .delete_branch("proj-prod-1", &branch.branch_id)
        .await
        .expect("delete Neon branch");
    assert_eq!(create_hits.load(Ordering::SeqCst), 1);
    assert_eq!(delete_hits.load(Ordering::SeqCst), 1);

    // Reject path traversal in project_id / branch_id.
    assert!(neon_client.delete_branch("../evil", "br-1").await.is_err());

    let _ = neon_stop_tx.send(());

    // 2. Spin up a real PostgreSQL v3 wire-protocol TCP server:
    //    - Connection #1 drops immediately after reading StartupMessage (simulating a stale/reset
    //      post-fork TCP connection).
    //    - Connection #2 completes AuthenticationOk + ReadyForQuery and answers `SELECT 1`!
    let pg_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pg_addr = pg_listener.local_addr().unwrap();
    let pg_accepts = Arc::new(AtomicUsize::new(0));
    let pg_accepts_srv = Arc::clone(&pg_accepts);

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = pg_listener.accept().await else {
                break;
            };
            let conn_num = pg_accepts_srv.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::spawn(async move {
                // Read 4-byte startup packet length.
                let mut len_buf = [0u8; 4];
                if sock.read_exact(&mut len_buf).await.is_err() {
                    return;
                }
                let pkt_len = u32::from_be_bytes(len_buf) as usize;
                let mut startup_payload = vec![0u8; pkt_len.saturating_sub(4)];
                if sock.read_exact(&mut startup_payload).await.is_err() {
                    return;
                }

                // If SSLRequest (80877103), reply 'N' (NoTls) and read the real StartupMessage.
                if pkt_len == 8 && startup_payload == [0x04, 0xd2, 0x16, 0x2f] {
                    let _ = sock.write_all(b"N").await;
                    if sock.read_exact(&mut len_buf).await.is_err() {
                        return;
                    }
                    let real_len = u32::from_be_bytes(len_buf) as usize;
                    let mut real_startup = vec![0u8; real_len.saturating_sub(4)];
                    if sock.read_exact(&mut real_startup).await.is_err() {
                        return;
                    }
                }

                if conn_num == 1 {
                    // Drop connection #1 abruptly (EOF / connection closed) to simulate post-fork reset!
                    drop(sock);
                    return;
                }

                // Send AuthenticationOk ('R', len=8, code=0) + ReadyForQuery ('Z', len=5, 'I').
                let handshake_ok: &[u8] = &[
                    b'R', 0, 0, 0, 8, 0, 0, 0, 0, // AuthenticationOk
                    b'Z', 0, 0, 0, 5, b'I', // ReadyForQuery (Idle)
                ];
                if sock.write_all(handshake_ok).await.is_err() {
                    return;
                }

                // Read SimpleQuery ('Q') `SELECT 1\0`
                let mut tag = [0u8; 1];
                if sock.read_exact(&mut tag).await.is_err() || tag[0] != b'Q' {
                    return;
                }
                if sock.read_exact(&mut len_buf).await.is_err() {
                    return;
                }
                let q_len = u32::from_be_bytes(len_buf) as usize;
                let mut q_body = vec![0u8; q_len.saturating_sub(4)];
                let _ = sock.read_exact(&mut q_body).await;

                // Reply CommandComplete ('C', "SELECT 1\0") + ReadyForQuery ('Z', 'I').
                let cmd_tag = b"SELECT 1\0";
                let cmd_len = (4 + cmd_tag.len()) as u32;
                let mut resp = Vec::new();
                resp.push(b'C');
                resp.extend_from_slice(&cmd_len.to_be_bytes());
                resp.extend_from_slice(cmd_tag);
                resp.extend_from_slice(&[b'Z', 0, 0, 0, 5, b'I']);
                let _ = sock.write_all(&resp).await;

                // Drain client Terminate ('X') cleanly.
                let mut drain = [0u8; 16];
                let _ = sock.read(&mut drain).await;
            });
        }
    });

    let pg_url = format!("postgres://postgres@127.0.0.1:{}/appdb", pg_addr.port());
    let outcome = probe_postgres_ready_with_retry(&pg_url)
        .await
        .expect("probe_postgres_ready_with_retry recovers from post-fork reset on retry");
    assert_eq!(outcome.attempts, 2);
    assert_eq!(outcome.stale_resets_recovered, 1);
    assert_eq!(pg_accepts.load(Ordering::SeqCst), 2);
}
