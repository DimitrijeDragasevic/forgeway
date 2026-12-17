//! End-to-end CLI binary tests proving:
//! 1. `makefast up --cloud aws --aurora-only --aurora-cluster <id>` writes validated
//!    least-privilege GitHub OIDC + Aurora fast-clone IAM OpenTofu files.
//! 2. `makefast fork subset --source-url <pg> --target-dir <dir> --percent 1.0 --json`
//!    extracts a real FK-preserving, PII-scrubbed 1% local PGDATA golden directory
//!    from a live local PostgreSQL instance.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use mf_fork::{allocate_free_loopback_port, start_detached_postgres, stop_detached_postgres};
use tokio_postgres::NoTls;

fn makefast_bin() -> &'static str {
    env!("CARGO_BIN_EXE_makefast")
}

fn find_pg_bin(name: &str) -> Option<PathBuf> {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/lib/postgresql/18/bin",
        "/usr/lib/postgresql/17/bin",
        "/usr/lib/postgresql/16/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[test]
fn cli_up_aurora_only_writes_least_privilege_iam_module() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = Command::new(makefast_bin())
        .args([
            "--root",
            tmp.path().to_str().unwrap(),
            "--no-prompt",
            "up",
            "--cloud",
            "aws",
            "--project",
            "shop",
            "--region",
            "us-east-1",
            "--aurora-only",
            "--aurora-cluster",
            "shop-prod-aurora",
            "--out",
            tmp.path().to_str().unwrap(),
        ])
        .output()
        .expect("run makefast up --aurora-only");

    assert!(
        out.status.success(),
        "makefast up failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let iam_path = tmp.path().join("infra/aws/aurora_iam.tf");
    assert!(iam_path.is_file(), "aurora_iam.tf must be created");
    let iam_hcl = std::fs::read_to_string(&iam_path).unwrap();
    assert!(iam_hcl.contains("makefast_aurora_cloner"));
    assert!(iam_hcl.contains("cluster:makefast-fork-*"));
    assert!(iam_hcl.contains("rds:RestoreDBClusterToPointInTime"));
    assert!(
        !tmp.path().join("infra/aws/fork_pool.tf").exists(),
        "--aurora-only must not create EC2 fork pool files"
    );
}

#[tokio::test]
async fn cli_fork_subset_one_percent_creates_scrubbed_local_golden_dir() {
    let Some(initdb) = find_pg_bin("initdb") else {
        panic!("initdb must be installed for CLI subset E2E test");
    };
    let pg_ctl = find_pg_bin("pg_ctl").expect("pg_ctl");
    let tmp = tempfile::tempdir().expect("tempdir");
    let src_data = tmp.path().join("src-pgdata");

    let init = Command::new(&initdb)
        .args([
            "-D",
            src_data.to_str().unwrap(),
            "-U",
            "postgres",
            "-A",
            "trust",
            "--encoding=UTF8",
            "--no-locale",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("initdb");
    assert!(init.status.success());

    let port = allocate_free_loopback_port().unwrap();
    let pg = start_detached_postgres(&src_data, "cli-src", port, Some(pg_ctl.clone()), None)
        .expect("start source pg");

    let src_url = format!("postgresql://postgres@127.0.0.1:{port}/postgres");
    let (client, conn) = tokio_postgres::connect(&src_url, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute(
            "
            CREATE TABLE accounts (id SERIAL PRIMARY KEY, email TEXT NOT NULL UNIQUE);
            CREATE TABLE events (id SERIAL PRIMARY KEY, account_id INT NOT NULL REFERENCES accounts(id), body TEXT NOT NULL);
            INSERT INTO accounts (email) SELECT 'user-' || g || '@prod.example' FROM generate_series(1, 500) g;
            INSERT INTO events (account_id, body) SELECT ((g - 1) % 500) + 1, 'evt-' || g FROM generate_series(1, 1000) g;
            ",
        )
        .await
        .unwrap();

    let golden_dir = tmp.path().join("golden-1pct");
    let out = Command::new(makefast_bin())
        .args([
            "--root",
            tmp.path().to_str().unwrap(),
            "--no-prompt",
            "--json",
            "fork",
            "subset",
            "--source-url",
            &src_url,
            "--target-dir",
            golden_dir.to_str().unwrap(),
            "--percent",
            "1.0",
        ])
        .output()
        .expect("run makefast fork subset");

    stop_detached_postgres(&src_data, Some(pg_ctl.as_path()), Some(pg.pid), None);

    assert!(
        out.status.success(),
        "makefast fork subset failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid JSON output");
    assert_eq!(parsed["subset"]["fk_violations"].as_u64(), Some(0));
    assert_eq!(parsed["subset"]["masked"].as_bool(), Some(true));
    assert_eq!(parsed["subset"]["total_source_rows"].as_u64(), Some(1500));
    assert!(
        parsed["subset"]["total_subset_rows"].as_u64().unwrap() < 100,
        "1% subset should shrink 1500 rows sharply, got {}",
        parsed["subset"]["total_subset_rows"]
    );
    assert!(golden_dir.join("PG_VERSION").is_file());
}
