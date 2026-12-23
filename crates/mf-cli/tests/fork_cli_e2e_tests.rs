use std::fs;
use std::process::Command;

use mf_fork::{allocate_free_loopback_port, discover_pg_ctl, stop_detached_postgres};
use tempfile::tempdir;

#[test]
fn makefast_fork_cli_create_list_probe_and_destroy_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_makefast");
    let Some(pg_ctl) = discover_pg_ctl() else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but pg_ctl is not installed"
        );
        eprintln!("skipping CLI fork E2E test: pg_ctl not installed");
        return;
    };
    let pg_bin_dir = pg_ctl.parent().expect("pg bin dir");
    let initdb = pg_bin_dir.join("initdb");
    let psql = pg_bin_dir.join("psql");
    if !initdb.exists() || !psql.exists() {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but initdb or psql is missing next to pg_ctl"
        );
        return;
    }

    let ws = tempdir().expect("tempdir");
    let repo = ws.path().join("repo");
    fs::create_dir_all(&repo).expect("mkdir repo");

    // Write makefast.toml + tiny HTTP service that checks health and calls an outbound URL via HTTP_PROXY.
    fs::write(
        repo.join("makefast.toml"),
        "[project]\nname = \"cli-fork-e2e\"\n\n[approval]\nmode = \"ask\"\n",
    )
    .expect("write makefast.toml");

    fs::write(
        repo.join("svc.py"),
        r#"
import http.server, json, os, urllib.request
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/healthz':
            self.send_response(200); self.end_headers(); self.wfile.write(b'{"ok":true}')
        elif self.path == '/outbound':
            proxy = os.environ.get('HTTP_PROXY', '')
            opener = urllib.request.build_opener(urllib.request.ProxyHandler({'http': proxy}))
            with opener.open('http://example.com/cli-e2e-probe', timeout=4) as r:
                body = r.read().decode()
                self.send_response(200); self.end_headers()
                self.wfile.write(json.dumps({
                    'status': r.status,
                    'standin': r.headers.get('x-makefast-standin') == 'true',
                    'body': body,
                }).encode())
        else:
            self.send_response(404); self.end_headers()
    def log_message(self, *args): pass
http.server.HTTPServer((os.environ.get('HOST', '127.0.0.1'), int(os.environ['PORT'])), H).serve_forever()
"#,
    )
    .expect("write svc.py");

    let src_pgdata = ws.path().join("src-pgdata");
    let fork_root = ws.path().join("forks");
    fs::create_dir_all(&fork_root).expect("mkdir forks");
    let src_port = allocate_free_loopback_port().expect("src port");

    assert!(Command::new(&initdb)
        .args(["-D"])
        .arg(&src_pgdata)
        .args([
            "-A",
            "trust",
            "--no-locale",
            "--encoding=UTF8",
            "-U",
            "postgres"
        ])
        .status()
        .expect("initdb")
        .success());

    let sock_dir = ws.path().join("sock");
    fs::create_dir_all(&sock_dir).expect("mkdir sock");
    let mut conf = fs::read_to_string(src_pgdata.join("postgresql.conf")).expect("pg conf");
    conf.push_str(&format!(
        "\nlisten_addresses = '127.0.0.1'\nport = {src_port}\nunix_socket_directories = '{}'\n",
        sock_dir.display()
    ));
    fs::write(src_pgdata.join("postgresql.conf"), conf).expect("write pg conf");

    assert!(Command::new(&pg_ctl)
        .arg("-D")
        .arg(&src_pgdata)
        .arg("-l")
        .arg(ws.path().join("src-pg.log"))
        .arg("-w")
        .arg("start")
        .status()
        .expect("start src pg")
        .success());

    assert!(Command::new(&psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &src_port.to_string(),
            "-U",
            "postgres",
            "-c",
            "CREATE TABLE t(v TEXT); INSERT INTO t VALUES ('hello-fork'); CHECKPOINT;",
        ])
        .status()
        .expect("seed pg")
        .success());

    let create_out = Command::new(bin)
        .arg("--root")
        .arg(&repo)
        .arg("--json")
        .args(["fork", "create", "cli-f1", "--source"])
        .arg(&src_pgdata)
        .arg("--target-root")
        .arg(&fork_root)
        .args([
            "--source-db-url",
            &format!("postgres://postgres@127.0.0.1:{src_port}/postgres"),
            "--service-cmd",
            "python3 svc.py",
            "--health-path",
            "/healthz",
            "--no-mask",
        ])
        .output()
        .expect("run makefast fork create");

    if !create_out.status.success() {
        stop_detached_postgres(&src_pgdata, Some(&pg_ctl), None, None);
        let stderr = String::from_utf8_lossy(&create_out.stderr);
        #[cfg(not(target_os = "macos"))]
        {
            if stderr.contains("Copy-on-Write") || stderr.contains("network namespace") {
                eprintln!("skipping CLI E2E on non-CoW/unprivileged Linux tempdir: {stderr}");
                return;
            }
        }
        panic!(
            "makefast fork create failed: stdout={} stderr={}",
            String::from_utf8_lossy(&create_out.stdout),
            stderr
        );
    }

    let created: serde_json::Value =
        serde_json::from_slice(&create_out.stdout).expect("parse create json");
    assert_eq!(created["fork_id"], "cli-f1");
    assert_eq!(created["network_sealed"], true);
    let fork_db_port = created["db_port"].as_u64().expect("db_port") as u16;
    let svc_url = created["runtime"]["services"][0]["url"]
        .as_str()
        .expect("service url");
    let standin_log = created["runtime"]["standin_log_path"]
        .as_str()
        .expect("standin log path");

    // Verify forked DB holds seeded data
    let query_out = Command::new(&psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &fork_db_port.to_string(),
            "-U",
            "postgres",
            "-tAc",
            "SELECT v FROM t;",
        ])
        .output()
        .expect("query fork db");
    assert_eq!(
        String::from_utf8_lossy(&query_out.stdout).trim(),
        "hello-fork"
    );

    // Verify outbound HTTP call from forked service reaches Makefast stand-in and is logged
    let out_resp = Command::new("curl")
        .args(["-fsS", &format!("{svc_url}/outbound")])
        .output()
        .expect("curl /outbound");
    assert!(out_resp.status.success(), "curl /outbound must succeed");
    let out_json: serde_json::Value =
        serde_json::from_slice(&out_resp.stdout).expect("outbound json");
    assert_eq!(out_json["standin"], true);
    let log_raw = fs::read_to_string(standin_log).expect("read standin log");
    assert!(log_raw.contains("cli-e2e-probe"));

    // Verify `fork list` reports running state
    let list_out = Command::new(bin)
        .arg("--root")
        .arg(&repo)
        .arg("--json")
        .args(["fork", "list"])
        .output()
        .expect("fork list");
    assert!(list_out.status.success());
    let listed: serde_json::Value = serde_json::from_slice(&list_out.stdout).expect("list json");
    assert_eq!(listed[0]["fork_id"], "cli-f1");
    assert_eq!(listed[0]["runtime"]["state"], "running");

    // Verify `fork probe-isolation` confirms TCP/UDP/DNS are blocked
    let probe_out = Command::new(bin)
        .arg("--root")
        .arg(&repo)
        .arg("--json")
        .args(["fork", "probe-isolation", "cli-f1"])
        .output()
        .expect("fork probe-isolation");
    assert!(probe_out.status.success());
    let probe_json: serde_json::Value =
        serde_json::from_slice(&probe_out.stdout).expect("probe json");
    assert_eq!(probe_json["tcp_blocked"], true);
    assert_eq!(probe_json["udp_blocked"], true);
    assert_eq!(probe_json["dns_blocked"], true);

    // Verify `fork destroy` stops all processes and removes fork directory
    let destroy_out = Command::new(bin)
        .arg("--root")
        .arg(&repo)
        .args(["fork", "destroy", "cli-f1"])
        .output()
        .expect("fork destroy");
    assert!(destroy_out.status.success());
    assert!(!fork_root.join("cli-f1").exists());

    stop_detached_postgres(&src_pgdata, Some(&pg_ctl), None, None);
}
