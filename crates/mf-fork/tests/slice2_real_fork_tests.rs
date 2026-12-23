#[cfg(target_os = "macos")]
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use mf_fork::{
    allocate_free_loopback_port, clone_directory_cow,
    create_and_verify_sealed_network_with_options, discover_pg_ctl, http_get_with_fork_retry,
    probe_fork_isolation, probe_postgres_ready_with_retry, remove_fork_storage,
    resolve_app_runtime, start_detached_postgres, start_standin_server, stop_detached_postgres,
    teardown_sealed_network, PostgresBackupBarrier, SealedNetworkOptions, StandinServerConfig,
};
#[cfg(target_os = "macos")]
use mf_fork::{launch_fork_service, stop_pid_gracefully, wait_for_http_health, ComputeLaunchSpec};
#[cfg(target_os = "macos")]
use mf_protocol::ForkComputeMode;
use mf_protocol::{
    ForkRuntimeState, ForkRuntimeStatus, ForkStandinRule, MakefastConfig, StorageBackendPreference,
};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn standin_server_handles_http_proxy_rules_strict_599_and_logs_calls() {
    let dir = tempdir().expect("tempdir");
    let log_path = dir.path().join("egress.jsonl");
    let ca_path = dir.path().join("ca.pem");

    let handle = start_standin_server(StandinServerConfig {
        bind_addr: "127.0.0.1:0".parse::<SocketAddr>().expect("addr"),
        log_path: Some(log_path.clone()),
        ca_cert_out: Some(ca_path.clone()),
        rules: vec![ForkStandinRule {
            host_pattern: "payments.example.com".to_string(),
            path_prefix: "/v1/charge".to_string(),
            status: 201,
            content_type: "application/json".to_string(),
            body: r#"{"charge_id":"ch_standin_1"}"#.to_string(),
        }],
        strict_599: false,
    })
    .await
    .expect("start standin");

    assert!(ca_path.exists(), "standin CA cert must be written");

    let proxy = reqwest::Proxy::all(handle.base_url()).expect("proxy");
    let client = reqwest::Client::builder()
        .proxy(proxy)
        .timeout(Duration::from_secs(5))
        .build()
        .expect("client");

    // 1. Matched custom rule over HTTP forward proxy
    let resp1 = client
        .get("http://payments.example.com/v1/charge")
        .send()
        .await
        .expect("matched proxy call");
    assert_eq!(resp1.status().as_u16(), 201);
    assert_eq!(
        resp1
            .headers()
            .get("x-makefast-standin")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let body1 = resp1.text().await.expect("body1");
    assert!(body1.contains("ch_standin_1"));

    // 2. Unmatched call receives default Slice 2 stand-in JSON
    let resp2 = client
        .get("http://example.com/probe-default")
        .send()
        .await
        .expect("default proxy call");
    assert_eq!(resp2.status().as_u16(), 200);
    let body2 = resp2.text().await.expect("body2");
    assert!(body2.contains("\"standin\":true"));
    assert!(body2.contains("/probe-default"));

    // 3. Log file captured both intercepted calls
    let log_raw = fs::read_to_string(&log_path).expect("read egress log");
    let lines: Vec<&str> = log_raw.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "expected 2 logged outbound calls: {log_raw}"
    );
    assert!(log_raw.contains("payments.example.com"));
    assert!(log_raw.contains("/probe-default"));

    handle.shutdown().await;

    // 4. Strict mode returns HTTP 599 for unmatched calls
    let strict_handle = start_standin_server(StandinServerConfig {
        bind_addr: "127.0.0.1:0".parse::<SocketAddr>().expect("addr"),
        log_path: None,
        ca_cert_out: None,
        rules: vec![],
        strict_599: true,
    })
    .await
    .expect("start strict standin");

    let strict_client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(strict_handle.base_url()).expect("proxy"))
        .build()
        .expect("client");
    let resp3 = strict_client
        .get("http://unrecorded.example.com/leak")
        .send()
        .await
        .expect("strict 599 response");
    assert_eq!(resp3.status().as_u16(), 599);
    let body3 = resp3.text().await.expect("body3");
    assert!(body3.contains("makefast_network_sealed_unrecorded_egress"));
    strict_handle.shutdown().await;
}

#[tokio::test]
async fn http_get_with_fork_retry_recovers_transparently_from_first_attempt_reset() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);

    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let attempt = hits_srv.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf).await;
            if attempt == 0 {
                // Simulate a stale post-fork DB connection reset causing 500 on first hit
                let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 31\r\nConnection: close\r\n\r\nstale database connection reset";
                let _ = sock.write_all(resp.as_bytes()).await;
            } else {
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}";
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        }
    });

    let (status, body) = http_get_with_fork_retry(&format!("http://{addr}/healthz"))
        .await
        .expect("retry recovers cleanly");
    assert_eq!(status, 200);
    assert_eq!(body, r#"{"ok":true}"#);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    let _ = srv.await;
}

#[test]
fn resolve_app_runtime_reads_makefast_toml_and_compose_file() {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("compose.yaml"),
        r#"services:
  app:
    build:
      context: .
      dockerfile: Dockerfile
    ports:
      - "3000:3000"
    environment:
      DATABASE_URL: postgres://postgres:secret@postgres:5432/appdb
      HOST: 0.0.0.0
  postgres:
    image: postgres:16-alpine
    environment:
      POSTGRES_USER: appuser
      POSTGRES_PASSWORD: secret
      POSTGRES_DB: appdb
"#,
    )
    .expect("write compose");

    let cfg = MakefastConfig::from_toml_str(
        r#"[project]
name = "demo"

[[app.services]]
name = "app"
dockerfile = "Dockerfile"
compose_file = "compose.yaml"
compose_service = "app"

[[app.databases]]
name = "postgres"
engine = "postgres"
image = "postgres:16-alpine"
compose_file = "compose.yaml"
compose_service = "postgres"
"#,
    )
    .expect("parse config");

    let resolved = resolve_app_runtime(dir.path(), &cfg);
    assert_eq!(resolved.service_name, "app");
    assert_eq!(resolved.service_port, Some(3000));
    assert_eq!(resolved.postgres_user, "appuser");
    assert_eq!(resolved.postgres_password.as_deref(), Some("secret"));
    assert_eq!(resolved.postgres_db, "appdb");
    assert_eq!(
        resolved.service_env.get("HOST").map(String::as_str),
        Some("0.0.0.0")
    );
}

#[tokio::test]
async fn real_macos_or_linux_sealed_service_blocks_egress_and_answers_loopback() {
    let dir = tempdir().expect("tempdir");
    let state_dir = tempdir().expect("state tempdir");
    let port = allocate_free_loopback_port().expect("port");
    let sealed = match create_and_verify_sealed_network_with_options(
        "seal-test-1",
        dir.path(),
        &SealedNetworkOptions {
            state_dir: Some(state_dir.path().to_path_buf()),
            allowed_loopback_ports: vec![port],
            ..Default::default()
        },
    ) {
        Ok(h) => h,
        Err(err) => {
            #[cfg(target_os = "linux")]
            {
                // Unprivileged Linux CI without sudo cannot create ip netns.
                eprintln!("skipping privileged netns test: {err}");
                return;
            }
            #[cfg(target_os = "macos")]
            panic!("macOS Seatbelt sealing must work on macOS: {err}");
        }
    };
    assert!(sealed.verified);
    #[cfg(target_os = "macos")]
    {
        let sb_path = sealed
            .seatbelt_profile
            .as_ref()
            .expect("seatbelt profile path");
        assert!(
            !sb_path.starts_with(dir.path()),
            "seatbelt.sb must live outside writable fork_dir: {}",
            sb_path.display()
        );
    }

    let rt = ForkRuntimeStatus {
        state: ForkRuntimeState::Running,
        network_sealed: sealed.verified,
        isolation_kind: sealed.isolation_kind.clone(),
        netns_name: sealed.netns_name.clone(),
        nft_table: sealed.nft_table.clone(),
        seatbelt_profile: sealed
            .seatbelt_profile
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        ..Default::default()
    };

    let probe = probe_fork_isolation("seal-test-1", &rt).expect("probe isolation");
    assert!(probe.tcp_blocked, "raw TCP must be blocked: {probe:?}");
    assert!(probe.udp_blocked, "raw UDP must be blocked: {probe:?}");
    assert!(probe.dns_blocked, "raw DNS must be blocked: {probe:?}");

    #[cfg(target_os = "macos")]
    {
        let launched = launch_fork_service(&ComputeLaunchSpec {
            fork_id: "seal-test-1".to_string(),
            service_name: "py-echo".to_string(),
            compute_mode: ForkComputeMode::Process,
            command: format!("python3 -m http.server {port} --bind 127.0.0.1"),
            working_dir: dir.path().to_path_buf(),
            port,
            health_path: "/".to_string(),
            env: BTreeMap::new(),
            netns_name: None,
            seatbelt_profile: sealed.seatbelt_profile.clone(),
            allow_unsealed: false,
            source_pid: None,
            criu_images_dir: None,
            log_path: dir.path().join("svc.log"),
        })
        .await
        .expect("launch sealed python server");

        wait_for_http_health(&launched.url, "/", Duration::from_secs(6))
            .await
            .expect("sealed service answers on loopback");
        stop_pid_gracefully(launched.pid);
    }

    teardown_sealed_network(
        sealed.netns_name.as_deref(),
        sealed.seatbelt_profile.as_deref(),
    );
}

#[tokio::test]
async fn real_postgres_cow_fork_under_write_load_proves_isolation_and_cleanup() {
    let Some(pg_ctl) = discover_pg_ctl() else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but pg_ctl is not installed"
        );
        eprintln!("skipping real PostgreSQL test: pg_ctl not installed");
        return;
    };
    let pg_bin_dir = pg_ctl.parent().expect("pg bin dir");
    let initdb = pg_bin_dir.join("initdb");
    let psql = pg_bin_dir.join("psql");
    if !initdb.exists() || !psql.exists() {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but initdb or psql is missing"
        );
        eprintln!("skipping real PostgreSQL test: initdb or psql missing");
        return;
    }

    let ws = tempdir().expect("tempdir");
    let src_pgdata = ws.path().join("src-pgdata");
    let fork_pgdata = ws.path().join("fork-pgdata");
    let src_port = allocate_free_loopback_port().expect("src port");
    let fork_port = allocate_free_loopback_port().expect("fork port");

    // 1. Initialize and start real source PostgreSQL
    let init_status = Command::new(&initdb)
        .args(["-D"])
        .arg(&src_pgdata)
        .args([
            "-A",
            "trust",
            "--no-locale",
            "--encoding=UTF8",
            "-U",
            "postgres",
        ])
        .status()
        .expect("run initdb");
    assert!(init_status.success(), "initdb must succeed");

    let src_sock_dir = ws.path().join("src-sock");
    fs::create_dir_all(&src_sock_dir).expect("sock dir");
    let mut conf = fs::read_to_string(src_pgdata.join("postgresql.conf")).expect("pg conf");
    conf.push_str(&format!(
        "\nlisten_addresses = '127.0.0.1'\nport = {src_port}\nunix_socket_directories = '{}'\n",
        src_sock_dir.display()
    ));
    fs::write(src_pgdata.join("postgresql.conf"), conf).expect("write pg conf");

    let src_start = Command::new(&pg_ctl)
        .arg("-D")
        .arg(&src_pgdata)
        .arg("-l")
        .arg(ws.path().join("src-pg.log"))
        .arg("-w")
        .arg("start")
        .status()
        .expect("start src pg");
    assert!(src_start.success(), "source PostgreSQL must start");

    let src_uri = format!("postgres://postgres@127.0.0.1:{src_port}/postgres");
    let run_sql = |port: u16, sql: &str| -> String {
        let out = Command::new(&psql)
            .args([
                "-h",
                "127.0.0.1",
                "-p",
                &port.to_string(),
                "-U",
                "postgres",
                "-tAc",
                sql,
            ])
            .output()
            .expect("run psql");
        assert!(
            out.status.success(),
            "psql failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };

    run_sql(
        src_port,
        "CREATE TABLE accounts (id SERIAL PRIMARY KEY, name TEXT, bal INT); \
         INSERT INTO accounts (name, bal) SELECT 'acct_' || g, g * 10 FROM generate_series(1, 2000) g;",
    );

    // 2. Clone live PostgreSQL with non-exclusive backup barrier while concurrent writes execute
    let barrier = PostgresBackupBarrier::start(&src_uri)
        .await
        .expect("start pg backup barrier");
    run_sql(
        src_port,
        "UPDATE accounts SET bal = bal + 1 WHERE id <= 50;",
    );

    let clone_res = clone_directory_cow(&src_pgdata, &fork_pgdata, StorageBackendPreference::Auto);
    let (backend, _logical, _delta) = match clone_res {
        Ok(v) => v,
        Err(err) => {
            drop(barrier);
            stop_detached_postgres(&src_pgdata, Some(&pg_ctl), None, None);
            #[cfg(not(target_os = "macos"))]
            {
                eprintln!("skipping real PostgreSQL CoW clone on non-CoW tempdir: {err}");
                return;
            }
            #[cfg(target_os = "macos")]
            panic!("APFS CoW clone of PostgreSQL must succeed on macOS: {err}");
        }
    };

    barrier
        .stop_and_write_labels(&src_pgdata, &fork_pgdata)
        .await
        .expect("stop backup barrier and write backup_label");

    // 3. Boot forked PostgreSQL and verify data + bidirectional write isolation
    let fork_pg = start_detached_postgres(
        &fork_pgdata,
        "pg-real-test",
        fork_port,
        Some(pg_ctl.clone()),
        None,
    )
    .expect("start forked postgres");

    let fork_uri = format!("postgres://postgres@127.0.0.1:{fork_port}/postgres");
    probe_postgres_ready_with_retry(&fork_uri)
        .await
        .expect("forked postgres ready");

    assert_eq!(run_sql(fork_port, "SELECT count(*) FROM accounts;"), "2000");

    // Write in fork -> absent in source; write in source -> absent in fork
    run_sql(
        fork_port,
        "INSERT INTO accounts (name, bal) VALUES ('fork_only', 9999);",
    );
    run_sql(
        src_port,
        "INSERT INTO accounts (name, bal) VALUES ('src_only', 8888);",
    );

    assert_eq!(
        run_sql(
            fork_port,
            "SELECT count(*) FROM accounts WHERE name = 'fork_only';"
        ),
        "1"
    );
    assert_eq!(
        run_sql(
            src_port,
            "SELECT count(*) FROM accounts WHERE name = 'fork_only';"
        ),
        "0"
    );
    assert_eq!(
        run_sql(
            src_port,
            "SELECT count(*) FROM accounts WHERE name = 'src_only';"
        ),
        "1"
    );
    assert_eq!(
        run_sql(
            fork_port,
            "SELECT count(*) FROM accounts WHERE name = 'src_only';"
        ),
        "0"
    );

    // 4. Clean teardown leaves original PostgreSQL untouched
    stop_detached_postgres(&fork_pgdata, Some(&pg_ctl), Some(fork_pg.pid), None);
    remove_fork_storage(&fork_pgdata, backend).expect("remove fork storage");
    assert!(!Path::new(&fork_pgdata).exists());
    assert_eq!(
        run_sql(src_port, "SELECT count(*) FROM accounts;"),
        "2001",
        "source PostgreSQL must remain intact after fork destroy"
    );

    stop_detached_postgres(&src_pgdata, Some(&pg_ctl), None, None);
}
