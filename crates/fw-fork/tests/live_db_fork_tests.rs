use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use fw_fork::{
    connect_with_fork_retry, connect_with_fork_retry_async, fork_object_storage_dir,
    mask_sqlite_file, ForkError, ForkManager, PostgresDaemonStatus, PostgresForkDaemon,
    ShadowMasker, FORGEWAY_PG_CONF_FILE,
};
use fw_protocol::{ForkSpec, StorageBackendPreference};
use rusqlite::Connection;
use tempfile::tempdir;

#[test]
fn fork_manager_masks_sqlite_pii_preserving_fk_joins_and_parent_immutability() {
    let ws = tempdir().expect("tempdir");
    let state_dir = ws.path().join("state");
    let golden_parent = ws.path().join("golden_parent");
    let target_root = ws.path().join("forks");

    fs::create_dir_all(golden_parent.join("db")).expect("mkdir db");
    fs::create_dir_all(golden_parent.join("s3/invoices-bucket")).expect("mkdir s3 bucket");

    let parent_db_path = golden_parent.join("db/production.db");
    {
        let conn = Connection::open(&parent_db_path).expect("open parent sqlite db");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE customers (
                 id INTEGER PRIMARY KEY,
                 email TEXT NOT NULL UNIQUE,
                 phone TEXT NOT NULL,
                 stripe_secret TEXT NOT NULL
             );
             CREATE TABLE orders (
                 order_id INTEGER PRIMARY KEY,
                 customer_email TEXT NOT NULL REFERENCES customers(email),
                 receipt_note TEXT NOT NULL,
                 amount_cents INTEGER NOT NULL
             );
             CREATE TABLE api_credentials (
                 provider TEXT PRIMARY KEY,
                 secret_value TEXT NOT NULL
             ) WITHOUT ROWID;

             INSERT INTO customers (id, email, phone, stripe_secret) VALUES
                 (1, 'alice@corp.com', '+1-415-555-0142', 'sk_live_AliceSecretKey123456'),
                 (2, 'bob@enterprise.io', '(212) 555-0188', 'sk_live_BobSecretKey987654');

             INSERT INTO orders (order_id, customer_email, receipt_note, amount_cents) VALUES
                 (101, 'alice@corp.com', 'Shipped to alice@corp.com', 4900),
                 (102, 'alice@corp.com', 'Renewal for alice@corp.com', 9900),
                 (103, 'bob@enterprise.io', 'Enterprise seat for bob@enterprise.io', 25000);

             INSERT INTO api_credentials (provider, secret_value) VALUES
                 ('stripe', 'sk_live_PlatformMasterKey999999');",
        )
        .expect("seed relational schema");
    }

    // Seed an S3-style object storage directory with a binary payload + metadata sidecar.
    let binary_pdf_payload = {
        let mut v = b"%PDF-1.7\0\x89\x90BINARY_INVOICE_STREAM\0".to_vec();
        v.extend_from_slice(&vec![0x42u8; 64 * 1024]);
        v
    };
    fs::write(
        golden_parent.join("s3/invoices-bucket/inv_101.pdf"),
        &binary_pdf_payload,
    )
    .expect("write binary s3 object");
    fs::write(
        golden_parent.join("s3/invoices-bucket/inv_101.pdf.meta"),
        "content-type: application/pdf\n\
         x-amz-meta-recipient: alice@corp.com\n\
         x-amz-server-side-encryption-customer-key: raw_sse_customer_key_secret_abc\n",
    )
    .expect("write s3 object metadata");

    let manager = ForkManager::new(&state_dir).expect("init ForkManager");
    let spec = ForkSpec {
        fork_id: "fork-sqlite-s3".to_string(),
        source_dir: golden_parent.to_string_lossy().into_owned(),
        target_root: target_root.to_string_lossy().into_owned(),
        backend: StorageBackendPreference::Auto,
        mask_pii: true,
        mask_salt: "s3-live-db-salt-2026".to_string(),
        virtual_time_offset_sec: 0,
        db_port: None,
        egress_stub_endpoint: None,
    };

    let handle = manager.create_fork(&spec).expect("create_fork succeeds");
    let masking = handle.masking.as_ref().expect("masking report populated");
    assert!(masking.files_scanned >= 2);
    assert!(masking.fields_masked >= 9);
    assert!(masking.secrets_scrubbed >= 4);

    let fork_dir = Path::new(&handle.fork_dir);
    let forked_db_path = fork_dir.join("db/production.db");

    // 1. Verify forked SQLite DB has PII & Stripe keys masked deterministically
    //    and FK JOIN across orders -> customers returns 100% of rows!
    {
        let fork_conn = Connection::open(&forked_db_path).expect("open forked sqlite db");
        let total_orders: i64 = fork_conn
            .query_row("SELECT COUNT(*) FROM orders", [], |r| r.get(0))
            .expect("count orders");
        assert_eq!(total_orders, 3);

        let joined_orders: i64 = fork_conn
            .query_row(
                "SELECT COUNT(*) FROM orders \
                 JOIN customers ON orders.customer_email = customers.email",
                [],
                |r| r.get(0),
            )
            .expect("count joined orders");
        assert_eq!(
            joined_orders, total_orders,
            "100% of orders must still join cleanly against customers after deterministic email masking"
        );

        let fk_violations: usize = fork_conn
            .prepare("PRAGMA foreign_key_check;")
            .unwrap()
            .query_map([], |_| Ok(()))
            .unwrap()
            .count();
        assert_eq!(fk_violations, 0, "PRAGMA foreign_key_check must pass");

        let alice_masked_customer: (String, String, String) = fork_conn
            .query_row(
                "SELECT email, phone, stripe_secret FROM customers WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("fetch masked customer 1");

        assert!(alice_masked_customer.0.ends_with("@masked.invalid"));
        assert_ne!(alice_masked_customer.0, "alice@corp.com");
        assert!(alice_masked_customer.1.starts_with("+1-555-"));
        assert!(alice_masked_customer.2.starts_with("SCRUBBED_"));
        assert!(!alice_masked_customer.2.contains("sk_live_"));

        let alice_order_emails: Vec<String> = fork_conn
            .prepare("SELECT customer_email FROM orders WHERE order_id IN (101, 102)")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(alice_order_emails.len(), 2);
        assert_eq!(alice_order_emails[0], alice_masked_customer.0);
        assert_eq!(alice_order_emails[1], alice_masked_customer.0);

        // WITHOUT ROWID table secret must also be scrubbed.
        let without_rowid_secret: String = fork_conn
            .query_row(
                "SELECT secret_value FROM api_credentials WHERE provider = 'stripe'",
                [],
                |r| r.get(0),
            )
            .expect("query WITHOUT ROWID table");
        assert!(without_rowid_secret.starts_with("SCRUBBED_"));
        assert!(!without_rowid_secret.contains("sk_live_"));

        // S3 metadata sidecar email matches the exact deterministic masked email in SQLite!
        let meta_text =
            fs::read_to_string(fork_dir.join("s3/invoices-bucket/inv_101.pdf.meta")).unwrap();
        assert!(meta_text.contains(&alice_masked_customer.0));
        assert!(!meta_text.contains("alice@corp.com"));
        assert!(!meta_text.contains("raw_sse_customer_key_secret_abc"));
        assert!(meta_text.contains("SCRUBBED_"));
    }

    // 2. Verify Golden Parent SQLite DB & S3 metadata remain 100% untouched!
    {
        let parent_conn = Connection::open(&parent_db_path).expect("open golden parent db");
        let (raw_email, raw_secret): (String, String) = parent_conn
            .query_row(
                "SELECT email, stripe_secret FROM customers WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("query golden parent customer 1");
        assert_eq!(raw_email, "alice@corp.com");
        assert_eq!(raw_secret, "sk_live_AliceSecretKey123456");

        let parent_meta =
            fs::read_to_string(golden_parent.join("s3/invoices-bucket/inv_101.pdf.meta")).unwrap();
        assert!(parent_meta.contains("alice@corp.com"));
        assert!(parent_meta.contains("raw_sse_customer_key_secret_abc"));
    }

    // 3. Verify idempotency when masking the forked SQLite DB a second time.
    let masker = ShadowMasker::new("s3-live-db-salt-2026");
    let second_pass = mask_sqlite_file(&forked_db_path, &masker).expect("idempotent second pass");
    assert_eq!(second_pass.files_scanned, 1);
    assert_eq!(second_pass.fields_masked, 0);
    assert_eq!(second_pass.secrets_scrubbed, 0);
}

#[test]
fn fork_object_storage_dir_shares_binary_blobs_and_scrubs_metadata_headers() {
    let ws = tempdir().expect("tempdir");
    let src_s3 = ws.path().join("s3_origin");
    let dst_s3 = ws.path().join("s3_fork");

    fs::create_dir_all(src_s3.join("assets-bucket")).expect("mkdir assets-bucket");
    fs::create_dir_all(src_s3.join("exports-bucket")).expect("mkdir exports-bucket");

    let mut large_blob = b"\x00\x01\x02PARQUET_BINARY_PAYLOAD\x00".to_vec();
    large_blob.extend_from_slice(&vec![0xEFu8; 128 * 1024]);
    fs::write(src_s3.join("assets-bucket/chunk_0001.parquet"), &large_blob).expect("write blob");
    fs::write(
        src_s3.join("exports-bucket/customer_export.meta.json"),
        r#"{
  "bucket": "exports-bucket",
  "owner_email": "alice@corp.com",
  "x-amz-server-side-encryption-customer-key": "sse_raw_secret_key_material",
  "x-amz-meta-webhook-token": "whsec_secret_12345"
}"#,
    )
    .expect("write meta.json");

    let masker = ShadowMasker::new("obj-salt");
    let report = fork_object_storage_dir(
        &src_s3,
        &dst_s3,
        StorageBackendPreference::Auto,
        Some(&masker),
    )
    .expect("fork_object_storage_dir");

    assert_eq!(report.buckets_cloned, 2);
    assert_eq!(report.objects_cloned, 1);
    assert_eq!(report.metadata_files_scrubbed, 1);
    assert_eq!(report.fields_masked, 1);
    assert_eq!(report.secrets_scrubbed, 2);
    assert!(
        report.physical_delta_bytes < 1024,
        "128 KiB binary Parquet object must remain CoW-shared (delta={})",
        report.physical_delta_bytes
    );

    let scrubbed_json =
        fs::read_to_string(dst_s3.join("exports-bucket/customer_export.meta.json")).unwrap();
    assert!(!scrubbed_json.contains("alice@corp.com"));
    assert!(!scrubbed_json.contains("sse_raw_secret_key_material"));
    assert!(!scrubbed_json.contains("whsec_secret_12345"));
}

#[cfg(unix)]
#[test]
fn mask_sqlite_file_rejects_symlinks_and_preserves_hardlinked_parent() {
    let ws = tempdir().expect("tempdir");
    let real_db = ws.path().join("real.db");
    let conn = Connection::open(&real_db).expect("create real.db");
    conn.execute_batch(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT);
         INSERT INTO users VALUES (1, 'alice@corp.com');",
    )
    .expect("seed real.db");
    drop(conn);

    // Symlink to real.db must be rejected immediately.
    let symlink_db = ws.path().join("evil_link.db");
    std::os::unix::fs::symlink(&real_db, &symlink_db).expect("create symlink");
    let masker = ShadowMasker::new("sym-salt");
    let err = mask_sqlite_file(&symlink_db, &masker).expect_err("symlink must be rejected");
    assert!(matches!(err, ForkError::SymlinkRejected { .. }));

    // Hardlinked fork copy (`nlink == 2`) must break its hardlink before writing so `real.db` stays pristine.
    let hardlinked_db = ws.path().join("hardlinked_fork.db");
    fs::hard_link(&real_db, &hardlinked_db).expect("create hardlink");
    let report = mask_sqlite_file(&hardlinked_db, &masker).expect("mask hardlinked db");
    assert_eq!(report.fields_masked, 1);

    let parent_conn = Connection::open(&real_db).unwrap();
    let parent_email: String = parent_conn
        .query_row("SELECT email FROM users WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        parent_email, "alice@corp.com",
        "hardlinked parent DB must remain untouched"
    );
}

#[test]
fn connect_with_fork_retry_recovers_on_first_retry_after_stale_reset() {
    let attempts = AtomicU32::new(0);
    let outcome = connect_with_fork_retry(|| {
        let current = attempts.fetch_add(1, Ordering::SeqCst) + 1;
        if current == 1 {
            Err("read tcp 127.0.0.1:5432: connection reset by peer (ECONNRESET)".to_string())
        } else {
            Ok("pg-conn-live")
        }
    })
    .expect("1 retry fixes stale post-fork connection reset");

    assert_eq!(outcome.connection, "pg-conn-live");
    assert_eq!(outcome.attempts, 2);
    assert_eq!(outcome.stale_resets_recovered, 1);

    // Non-transient authentication error must NOT retry.
    let auth_attempts = AtomicU32::new(0);
    let auth_err = connect_with_fork_retry(|| -> Result<&str, String> {
        auth_attempts.fetch_add(1, Ordering::SeqCst);
        Err("FATAL: password authentication failed for user \"app\"".to_string())
    })
    .expect_err("auth error must fail immediately");
    assert!(auth_err.contains("password authentication failed"));
    assert_eq!(auth_attempts.load(Ordering::SeqCst), 1);

    // Async variant also recovers cleanly on 1st retry.
    let async_attempts = AtomicU32::new(0);
    let fut = connect_with_fork_retry_async(|| {
        let n = async_attempts.fetch_add(1, Ordering::SeqCst) + 1;
        async move {
            if n == 1 {
                Err("server closed the connection unexpectedly".to_string())
            } else {
                Ok(42u32)
            }
        }
    });
    let async_outcome = block_on_ready_future(fut).expect("async retry succeeds");
    assert_eq!(async_outcome.connection, 42);
    assert_eq!(async_outcome.attempts, 2);
    assert_eq!(async_outcome.stale_resets_recovered, 1);
}

#[test]
fn postgres_fork_daemon_reports_unavailable_or_supervises_mock_pg_ctl() {
    let ws = tempdir().expect("tempdir");
    let pgdata = ws.path().join("pgdata");
    fs::create_dir_all(&pgdata).expect("mkdir pgdata");
    fs::write(pgdata.join("PG_VERSION"), "16\n").expect("write PG_VERSION");

    // 1. Cleanly reports Unavailable when pg_ctl is absent.
    let status = PostgresForkDaemon::start_with_pg_ctl(None, &pgdata, "pg-unavail", 25499)
        .expect("start_with_pg_ctl(None)");
    assert!(matches!(status, PostgresDaemonStatus::Unavailable { .. }));
    assert!(pgdata.join(FORGEWAY_PG_CONF_FILE).exists());

    // 2. On Unix, verify start + RAII Drop (`stop -m immediate`) against a mock pg_ctl script.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let log_file = ws.path().join("pg_ctl_invocations.log");
        let mock_pg_ctl = ws.path().join("mock_pg_ctl.sh");
        let script = format!(
            "#!/bin/sh\necho \"$@\" >> \"{}\"\nexit 0\n",
            log_file.display()
        );
        fs::write(&mock_pg_ctl, script).expect("write mock pg_ctl");
        let mut perms = fs::metadata(&mock_pg_ctl).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&mock_pg_ctl, perms).expect("chmod +x mock_pg_ctl");

        {
            let started = PostgresForkDaemon::start_with_pg_ctl(
                Some(mock_pg_ctl),
                &pgdata,
                "pg-live-42",
                35432,
            )
            .expect("start with mock pg_ctl");
            let PostgresDaemonStatus::Started(daemon) = started else {
                panic!("expected PostgresDaemonStatus::Started");
            };
            assert_eq!(daemon.port(), 35432);
            assert_eq!(daemon.host(), "127.0.0.1");
            assert_eq!(
                daemon.connection_uri("checkout"),
                "postgres://127.0.0.1:35432/checkout"
            );
        } // `daemon` drops here -> invokes `pg_ctl -D <pgdata> stop -m immediate`

        let invocations = fs::read_to_string(&log_file).expect("read mock pg_ctl log");
        let lines: Vec<&str> = invocations.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("start"));
        assert!(lines[0].contains("35432"));
        assert!(lines[1].contains("stop -m immediate"));
    }
}

fn block_on_ready_future<F: std::future::Future>(fut: F) -> F::Output {
    fn noop_raw_waker() -> RawWaker {
        fn no_op(_: *const ()) {}
        fn clone(_: *const ()) -> RawWaker {
            noop_raw_waker()
        }
        static VTABLE: RawWakerVTable = RawWakerVTable::new(clone, no_op, no_op, no_op);
        RawWaker::new(std::ptr::null(), &VTABLE)
    }

    let waker = unsafe { Waker::from_raw(noop_raw_waker()) };
    let mut cx = Context::from_waker(&waker);
    let mut pinned = std::pin::pin!(fut);
    match pinned.as_mut().poll(&mut cx) {
        Poll::Ready(val) => val,
        Poll::Pending => panic!("expected immediate ready future"),
    }
}
