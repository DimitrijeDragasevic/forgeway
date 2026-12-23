use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use mf_fork::{
    allocate_free_loopback_port, classify_sensitive_pg_column, clone_directory_cow,
    discover_pg_ctl, mask_postgres_instance_in_fork, plan_fk_constraints_for_masked_columns,
    probe_postgres_ready_with_retry, propagate_sensitive_kinds_across_fks, quote_pg_ident,
    quote_pg_qualified_table, remove_fork_storage, start_detached_postgres, stop_detached_postgres,
    ForkError, PgForeignKeyConstraint, SensitiveColumnKind, ShadowMasker, SEEDED_ADMIN_EMAIL,
};
use mf_protocol::StorageBackendPreference;
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// Pure Unit Tests (always execute, independent of local PostgreSQL binaries)
// ---------------------------------------------------------------------------

#[test]
fn pg_identifier_quoting_escapes_double_quotes_and_injection_payloads() {
    assert_eq!(quote_pg_ident("users"), "\"users\"");
    assert_eq!(quote_pg_ident("user\"email"), "\"user\"\"email\"");
    assert_eq!(
        quote_pg_ident("evil\"; DROP TABLE users; --"),
        "\"evil\"\"; DROP TABLE users; --\""
    );
    assert_eq!(
        quote_pg_qualified_table("billing\"v2", "user\"orders"),
        "\"billing\"\"v2\".\"user\"\"orders\""
    );
}

#[test]
fn sensitive_pg_column_classification_matches_pii_and_secrets_without_false_positives() {
    assert_eq!(
        classify_sensitive_pg_column("email"),
        SensitiveColumnKind::Email
    );
    assert_eq!(
        classify_sensitive_pg_column("user_email"),
        SensitiveColumnKind::Email
    );
    assert_eq!(
        classify_sensitive_pg_column("email_address"),
        SensitiveColumnKind::Email
    );
    assert_eq!(
        classify_sensitive_pg_column("phone"),
        SensitiveColumnKind::Phone
    );
    assert_eq!(
        classify_sensitive_pg_column("mobile_number"),
        SensitiveColumnKind::Phone
    );
    assert_eq!(
        classify_sensitive_pg_column("ssn"),
        SensitiveColumnKind::Ssn
    );
    assert_eq!(
        classify_sensitive_pg_column("social_security_number"),
        SensitiveColumnKind::Ssn
    );
    assert_eq!(
        classify_sensitive_pg_column("full_name"),
        SensitiveColumnKind::PersonName
    );
    assert_eq!(
        classify_sensitive_pg_column("name"),
        SensitiveColumnKind::PersonName
    );
    assert_eq!(
        classify_sensitive_pg_column("home_address"),
        SensitiveColumnKind::Address
    );
    assert_eq!(
        classify_sensitive_pg_column("street_address"),
        SensitiveColumnKind::Address
    );
    assert_eq!(
        classify_sensitive_pg_column("api_token"),
        SensitiveColumnKind::Secret
    );
    assert_eq!(
        classify_sensitive_pg_column("email_token"),
        SensitiveColumnKind::Secret
    );
    assert_eq!(
        classify_sensitive_pg_column("api_key"),
        SensitiveColumnKind::Secret
    );
    assert_eq!(
        classify_sensitive_pg_column("password"),
        SensitiveColumnKind::Secret
    );
    assert_eq!(
        classify_sensitive_pg_column("webhook_secret"),
        SensitiveColumnKind::Secret
    );

    // Non-PII technical columns must NOT be misclassified.
    for clean_col in [
        "id",
        "title",
        "product_name",
        "table_name",
        "service_name",
        "file_name",
        "bind_address",
        "listen_address",
        "host_address",
        "status",
        "notes_json",
        "created_at",
    ] {
        assert_eq!(
            classify_sensitive_pg_column(clean_col),
            SensitiveColumnKind::None,
            "column `{clean_col}` should not be classified as sensitive"
        );
    }
}

#[test]
fn ssn_masking_is_deterministic_idempotent_and_preserves_uuids_and_dates() {
    let m1 = ShadowMasker::new("salt-alpha");
    let m2 = ShadowMasker::new("salt-alpha");
    let m_diff = ShadowMasker::new("salt-beta");

    let input = "ssn=123-45-6789 date=2026-12-08 uuid=550e8400-e29b-41d4-a716-446655440000";
    let (masked1, fields1, secrets1) = m1.mask_str(input);
    let (masked2, _, _) = m2.mask_str(input);
    let (masked_diff, _, _) = m_diff.mask_str(input);

    assert_eq!(fields1, 1);
    assert_eq!(secrets1, 0);
    assert!(!masked1.contains("123-45-6789"));
    assert!(masked1.contains("date=2026-12-08"));
    assert!(masked1.contains("uuid=550e8400-e29b-41d4-a716-446655440000"));
    assert_eq!(masked1, masked2, "same salt must produce identical SSN");
    assert_ne!(
        masked1, masked_diff,
        "different salt must produce different SSN"
    );

    // Second pass must be strictly idempotent.
    let (re_masked, fields2, secrets2) = m1.mask_str(&masked1);
    assert_eq!(re_masked, masked1);
    assert_eq!(fields2, 0);
    assert_eq!(secrets2, 0);
}

#[test]
fn fk_plan_partitions_deferrable_and_non_deferrable_affected_constraints() {
    let fk_non_def = PgForeignKeyConstraint {
        constraint_name: "orders_user_email_fkey".to_string(),
        child_schema: "public".to_string(),
        child_table: "orders".to_string(),
        child_columns: vec!["user_email".to_string()],
        parent_schema: "public".to_string(),
        parent_table: "users".to_string(),
        parent_columns: vec!["email".to_string()],
        deferrable: false,
        initially_deferred: false,
        constraint_def: "FOREIGN KEY (user_email) REFERENCES users(email)".to_string(),
    };
    let fk_def = PgForeignKeyConstraint {
        constraint_name: "audit_owner_fkey".to_string(),
        child_schema: "public".to_string(),
        child_table: "audit_links".to_string(),
        child_columns: vec!["owner_ref".to_string()],
        parent_schema: "public".to_string(),
        parent_table: "users".to_string(),
        parent_columns: vec!["email".to_string()],
        deferrable: true,
        initially_deferred: true,
        constraint_def:
            "FOREIGN KEY (owner_ref) REFERENCES users(email) DEFERRABLE INITIALLY DEFERRED"
                .to_string(),
    };
    let fk_untouched = PgForeignKeyConstraint {
        constraint_name: "items_cat_fkey".to_string(),
        child_schema: "public".to_string(),
        child_table: "items".to_string(),
        child_columns: vec!["category_id".to_string()],
        parent_schema: "public".to_string(),
        parent_table: "categories".to_string(),
        parent_columns: vec!["id".to_string()],
        deferrable: false,
        initially_deferred: false,
        constraint_def: "FOREIGN KEY (category_id) REFERENCES categories(id)".to_string(),
    };

    let mut masked_cols = HashSet::new();
    masked_cols.insert((
        "public".to_string(),
        "users".to_string(),
        "email".to_string(),
    ));

    let plan = plan_fk_constraints_for_masked_columns(
        &[fk_non_def.clone(), fk_def.clone(), fk_untouched],
        &masked_cols,
    );
    assert_eq!(plan.drop_and_recreate_fks, vec![fk_non_def]);
    assert_eq!(plan.deferrable_fks, vec![fk_def]);
}

#[test]
fn fk_sensitivity_and_max_len_propagate_across_parent_child_chains() {
    let fks = vec![
        PgForeignKeyConstraint {
            constraint_name: "fk_orders_users".to_string(),
            child_schema: "public".to_string(),
            child_table: "orders".to_string(),
            child_columns: vec!["buyer_ref".to_string()],
            parent_schema: "public".to_string(),
            parent_table: "users".to_string(),
            parent_columns: vec!["full_name".to_string()],
            deferrable: false,
            initially_deferred: false,
            constraint_def: "FOREIGN KEY (buyer_ref) REFERENCES users(full_name)".to_string(),
        },
        PgForeignKeyConstraint {
            constraint_name: "fk_shipments_orders".to_string(),
            child_schema: "public".to_string(),
            child_table: "shipments".to_string(),
            child_columns: vec!["dest_tag".to_string()],
            parent_schema: "public".to_string(),
            parent_table: "orders".to_string(),
            parent_columns: vec!["buyer_ref".to_string()],
            deferrable: false,
            initially_deferred: false,
            constraint_def: "FOREIGN KEY (dest_tag) REFERENCES orders(buyer_ref)".to_string(),
        },
    ];

    let k_user = (
        "public".to_string(),
        "users".to_string(),
        "full_name".to_string(),
    );
    let k_order = (
        "public".to_string(),
        "orders".to_string(),
        "buyer_ref".to_string(),
    );
    let k_ship = (
        "public".to_string(),
        "shipments".to_string(),
        "dest_tag".to_string(),
    );

    let mut kinds = HashMap::from([
        (k_user.clone(), SensitiveColumnKind::PersonName),
        (k_order.clone(), SensitiveColumnKind::None),
        (k_ship.clone(), SensitiveColumnKind::None),
    ]);
    let mut max_lens = HashMap::from([
        (k_user.clone(), Some(64)),
        (k_order.clone(), Some(32)),
        (k_ship.clone(), None),
    ]);

    propagate_sensitive_kinds_across_fks(&mut kinds, &mut max_lens, &fks);

    assert_eq!(kinds[&k_user], SensitiveColumnKind::PersonName);
    assert_eq!(kinds[&k_order], SensitiveColumnKind::PersonName);
    assert_eq!(kinds[&k_ship], SensitiveColumnKind::PersonName);
    assert_eq!(max_lens[&k_user], Some(32));
    assert_eq!(max_lens[&k_order], Some(32));
    assert_eq!(max_lens[&k_ship], Some(32));
}

#[tokio::test]
async fn mask_postgres_instance_rejects_non_local_hosts() {
    let masker = ShadowMasker::new("salt");
    let err =
        mask_postgres_instance_in_fork("prod-db.internal.example.com", 5432, "postgres", &masker)
            .await
            .expect_err("non-local host must be rejected");
    assert!(
        matches!(err, ForkError::PostgresMasking { ref reason } if reason.contains("non-local host")),
        "expected PostgresMasking non-local host error, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// Real PostgreSQL End-to-End Integration Tests
// ---------------------------------------------------------------------------

struct PgTools {
    pg_ctl: PathBuf,
    initdb: PathBuf,
    psql: PathBuf,
}

fn discover_pg_tools() -> Option<PgTools> {
    let pg_ctl = discover_pg_ctl()?;
    let bin_dir = pg_ctl.parent()?;
    let initdb = bin_dir.join("initdb");
    let psql = bin_dir.join("psql");
    if initdb.exists() && psql.exists() {
        Some(PgTools {
            pg_ctl,
            initdb,
            psql,
        })
    } else {
        None
    }
}

struct PgCleanupGuard {
    pg_ctl: PathBuf,
    dirs: Vec<(PathBuf, Option<u32>)>,
}

impl Drop for PgCleanupGuard {
    fn drop(&mut self) {
        for (dir, pid) in &self.dirs {
            if dir.exists() {
                stop_detached_postgres(dir, Some(&self.pg_ctl), *pid, None);
            }
        }
    }
}

fn run_psql_query(psql: &Path, port: u16, db: &str, sql: &str) -> String {
    let out = Command::new(psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &port.to_string(),
            "-U",
            "postgres",
            "-d",
            db,
            "-v",
            "ON_ERROR_STOP=1",
            "-tAc",
            sql,
        ])
        .output()
        .expect("run psql");
    assert!(
        out.status.success(),
        "psql failed on db `{db}` port {port}: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_and_start_temp_postgres(
    tools: &PgTools,
    pgdata: &Path,
    sock_dir: &Path,
    log_path: &Path,
    port: u16,
) {
    let init_out = Command::new(&tools.initdb)
        .args(["-D"])
        .arg(pgdata)
        .args([
            "-A",
            "trust",
            "--no-locale",
            "--encoding=UTF8",
            "-U",
            "postgres",
        ])
        .output()
        .expect("run initdb");
    assert!(
        init_out.status.success(),
        "initdb failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    fs::create_dir_all(sock_dir).expect("mkdir sock_dir");
    let mut conf =
        fs::read_to_string(pgdata.join("postgresql.conf")).expect("read postgresql.conf");
    conf.push_str(&format!(
        "\nlisten_addresses = '127.0.0.1'\nport = {port}\nunix_socket_directories = '{}'\n",
        sock_dir.display()
    ));
    fs::write(pgdata.join("postgresql.conf"), conf).expect("write postgresql.conf");

    let start_out = Command::new(&tools.pg_ctl)
        .arg("-D")
        .arg(pgdata)
        .arg("-l")
        .arg(log_path)
        .arg("-w")
        .arg("start")
        .output()
        .expect("start temp postgres");
    assert!(
        start_out.status.success(),
        "pg_ctl start failed: {}",
        String::from_utf8_lossy(&start_out.stderr)
    );
}

#[tokio::test]
async fn real_postgres_cow_fork_pii_masking_preserves_pk_fk_joins_determinism_and_source_immutability(
) {
    let Some(tools) = discover_pg_tools() else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but initdb/pg_ctl/psql are not installed"
        );
        eprintln!("skipping real PostgreSQL PII masking test: initdb/pg_ctl/psql not installed");
        return;
    };

    let ws = tempdir().expect("tempdir");
    let src_pgdata = ws.path().join("src-pgdata");
    let src_port = allocate_free_loopback_port().expect("src port");
    let mut pg_guard = PgCleanupGuard {
        pg_ctl: tools.pg_ctl.clone(),
        dirs: Vec::new(),
    };
    init_and_start_temp_postgres(
        &tools,
        &src_pgdata,
        &ws.path().join("src-sock"),
        &ws.path().join("src-pg.log"),
        src_port,
    );
    pg_guard.dirs.push((src_pgdata.clone(), None));

    // Seed parent/child PK/FK schema, generated column, JSONB, deferrable FK,
    // non-sensitive child column inheriting sensitivity via FK, non-PII catalog,
    // and a second user database (`billing_db`).
    run_psql_query(
        &tools.psql,
        src_port,
        "postgres",
        &format!(
            "CREATE TABLE users ( \
                 email TEXT PRIMARY KEY, \
                 full_name TEXT NOT NULL, \
                 api_token TEXT NOT NULL, \
                 ssn TEXT, \
                 phone TEXT, \
                 home_address TEXT, \
                 email_lower TEXT GENERATED ALWAYS AS (lower(email)) STORED \
             ); \
             CREATE TABLE orders ( \
                 id SERIAL PRIMARY KEY, \
                 user_email TEXT NOT NULL REFERENCES users(email), \
                 notes_json JSONB NOT NULL, \
                 raw_payload JSON, \
                 short_secret VARCHAR(20) \
             ); \
             CREATE TABLE audit_links ( \
                 id SERIAL PRIMARY KEY, \
                 owner_ref TEXT NOT NULL REFERENCES users(email) DEFERRABLE INITIALLY DEFERRED, \
                 summary TEXT NOT NULL \
             ); \
             CREATE TABLE profiles ( \
                 full_name TEXT PRIMARY KEY, \
                 bio TEXT NOT NULL \
             ); \
             CREATE TABLE profile_refs ( \
                 id SERIAL PRIMARY KEY, \
                 owner_tag TEXT NOT NULL REFERENCES profiles(full_name) \
             ); \
             CREATE TABLE non_pii_catalog ( \
                 id SERIAL PRIMARY KEY, \
                 product_name TEXT NOT NULL, \
                 sku TEXT NOT NULL \
             ); \
             INSERT INTO users (email, full_name, api_token, ssn, phone, home_address) VALUES \
                 ('alice@corp.com', 'Alice Johnson', 'sk_live_AliceSecretKey123456', '123-45-6789', '+1-415-555-0199', '742 Evergreen Terrace'), \
                 ('bob@enterprise.io', 'Bob Martinez', 'ghp_1234567890abcdefghij1234567890', '987-65-4321', '(212) 555-0144', '1600 Amphitheatre Pkwy'), \
                 ('{SEEDED_ADMIN_EMAIL}', 'MASKED_NAME_0123456789ab', 'SCRUBBED_0123456789abcdef01234567', NULL, NULL, NULL); \
             INSERT INTO orders (user_email, notes_json, raw_payload, short_secret) VALUES \
                 ('alice@corp.com', '{{\"contact\":\"alice@corp.com\",\"token\":\"AKIAIOSFODNN7EXAMPLE\",\"ssn\":\"123-45-6789\",\"status\":\"paid\"}}'::jsonb, '{{\"email\":\"alice@corp.com\"}}'::json, 'my_short_secret_1'), \
                 ('alice@corp.com', '{{\"auth\":\"Bearer raw_bearer_secret_token_999\",\"phone\":\"415-555-0199\",\"status\":\"shipped\"}}'::jsonb, NULL, 'my_short_secret_2'), \
                 ('bob@enterprise.io', '{{\"contact\":\"bob@enterprise.io\",\"api_token\":\"opaque_bob_token_777\",\"status\":\"pending\"}}'::jsonb, NULL, NULL); \
             INSERT INTO audit_links (owner_ref, summary) VALUES \
                 ('alice@corp.com', 'Created by alice@corp.com'), \
                 ('bob@enterprise.io', 'Approved by bob@enterprise.io'); \
             INSERT INTO profiles (full_name, bio) VALUES \
                 ('Alice Johnson', 'Engineering lead'), \
                 ('Bob Martinez', 'Staff SRE'); \
             INSERT INTO profile_refs (owner_tag) VALUES \
                 ('Alice Johnson'), \
                 ('Bob Martinez'); \
             INSERT INTO non_pii_catalog (product_name, sku) VALUES \
                 ('Widget Pro', 'SKU-1001');"
        ),
    );
    run_psql_query(
        &tools.psql,
        src_port,
        "postgres",
        "CREATE DATABASE billing_db;",
    );
    run_psql_query(
        &tools.psql,
        src_port,
        "billing_db",
        "CREATE TABLE invoices ( \
             id SERIAL PRIMARY KEY, \
             customer_email TEXT NOT NULL, \
             webhook_secret TEXT NOT NULL \
         ); \
         INSERT INTO invoices (customer_email, webhook_secret) VALUES \
             ('alice@corp.com', 'whsec_raw_billing_secret_abc123'); \
         CHECKPOINT;",
    );
    run_psql_query(&tools.psql, src_port, "postgres", "CHECKPOINT;");

    // Helper closure to CoW-fork the live source PGDATA, boot it, and return (port, pgdata, pid, backend).
    let spawn_fork = |name: &str| {
        let fork_pgdata = ws.path().join(name);
        let clone_res =
            clone_directory_cow(&src_pgdata, &fork_pgdata, StorageBackendPreference::Auto);
        let (backend, _, _) = match clone_res {
            Ok(v) => v,
            Err(err) => {
                // Fall back to explicit Copy only on non-CoW Linux tempdirs in unit tests;
                // APFS on macOS must always succeed with CoW.
                #[cfg(target_os = "macos")]
                panic!("APFS CoW clone of PostgreSQL must succeed on macOS: {err}");
                #[cfg(not(target_os = "macos"))]
                {
                    eprintln!("non-CoW tempdir ({err}); falling back to Copy for PG masking test");
                    clone_directory_cow(&src_pgdata, &fork_pgdata, StorageBackendPreference::Copy)
                        .expect("copy clone")
                }
            }
        };
        let port = allocate_free_loopback_port().expect("fork port");
        let info =
            start_detached_postgres(&fork_pgdata, name, port, Some(tools.pg_ctl.clone()), None)
                .expect("start forked postgres");
        (port, fork_pgdata, info.pid, backend)
    };

    let (fork_a_port, fork_a_dir, fork_a_pid, fork_a_backend) = spawn_fork("fork-pii-a");
    pg_guard.dirs.push((fork_a_dir.clone(), Some(fork_a_pid)));
    let (fork_b_port, fork_b_dir, fork_b_pid, fork_b_backend) = spawn_fork("fork-pii-b");
    pg_guard.dirs.push((fork_b_dir.clone(), Some(fork_b_pid)));
    let (fork_c_port, fork_c_dir, fork_c_pid, fork_c_backend) = spawn_fork("fork-pii-c");
    pg_guard.dirs.push((fork_c_dir.clone(), Some(fork_c_pid)));

    for p in [fork_a_port, fork_b_port, fork_c_port] {
        probe_postgres_ready_with_retry(&format!("postgres://postgres@127.0.0.1:{p}/postgres"))
            .await
            .expect("forked postgres ready");
    }

    let masker_same = ShadowMasker::new("makefast-pg-mask-salt-alpha");
    let masker_diff = ShadowMasker::new("makefast-pg-mask-salt-beta");

    let report_a =
        mask_postgres_instance_in_fork("127.0.0.1", fork_a_port, "postgres", &masker_same)
            .await
            .expect("mask fork A");
    let report_b =
        mask_postgres_instance_in_fork("127.0.0.1", fork_b_port, "postgres", &masker_same)
            .await
            .expect("mask fork B");
    let report_c =
        mask_postgres_instance_in_fork("127.0.0.1", fork_c_port, "postgres", &masker_diff)
            .await
            .expect("mask fork C");

    // 7 user tables total: 6 in `postgres` + 1 in `billing_db`.
    assert_eq!(report_a.files_scanned, 7, "report_a: {report_a:?}");
    assert!(report_a.fields_masked >= 15, "report_a: {report_a:?}");
    assert!(report_a.secrets_scrubbed >= 6, "report_a: {report_a:?}");
    assert_eq!(report_a.fields_masked, report_b.fields_masked);
    assert_eq!(report_a.secrets_scrubbed, report_b.secrets_scrubbed);
    assert!(report_c.fields_masked >= 15);

    // 1. Assert ZERO raw PII or secrets remain in fork A (both `postgres` and `billing_db`).
    let dump_pg_a = run_psql_query(
        &tools.psql,
        fork_a_port,
        "postgres",
        "SELECT string_agg(val, ' | ') FROM ( \
             SELECT email || ' ' || full_name || ' ' || api_token || ' ' || COALESCE(ssn,'') || ' ' || COALESCE(phone,'') || ' ' || COALESCE(home_address,'') || ' ' || email_lower AS val FROM users \
             UNION ALL \
             SELECT user_email || ' ' || notes_json::text || ' ' || COALESCE(raw_payload::text,'') || ' ' || COALESCE(short_secret,'') FROM orders \
             UNION ALL \
             SELECT owner_ref || ' ' || summary FROM audit_links \
             UNION ALL \
             SELECT full_name || ' ' || bio FROM profiles \
             UNION ALL \
             SELECT owner_tag FROM profile_refs \
         ) s;",
    );
    let dump_billing_a = run_psql_query(
        &tools.psql,
        fork_a_port,
        "billing_db",
        "SELECT customer_email || ' ' || webhook_secret FROM invoices;",
    );

    for raw_sensitive in [
        "alice@corp.com",
        "bob@enterprise.io",
        "Alice Johnson",
        "Bob Martinez",
        "sk_live_AliceSecretKey123456",
        "ghp_1234567890abcdefghij1234567890",
        "123-45-6789",
        "987-65-4321",
        "415-555-0199",
        "212) 555-0144",
        "742 Evergreen Terrace",
        "1600 Amphitheatre Pkwy",
        "AKIAIOSFODNN7EXAMPLE",
        "raw_bearer_secret_token_999",
        "opaque_bob_token_777",
        "my_short_secret_1",
        "my_short_secret_2",
        "whsec_raw_billing_secret_abc123",
    ] {
        assert!(
            !dump_pg_a.contains(raw_sensitive),
            "fork A `postgres` leaked raw sensitive value `{raw_sensitive}`: {dump_pg_a}"
        );
        assert!(
            !dump_billing_a.contains(raw_sensitive),
            "fork A `billing_db` leaked raw sensitive value `{raw_sensitive}`: {dump_billing_a}"
        );
    }

    // Non-PII catalog and seeded test account must stay intact.
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            "SELECT product_name FROM non_pii_catalog WHERE sku = 'SKU-1001';"
        ),
        "Widget Pro"
    );
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            &format!("SELECT count(*) FROM users WHERE email = '{SEEDED_ADMIN_EMAIL}';")
        ),
        "1"
    );

    // 2. Assert 100% PK/FK join consistency across parent & child tables AND live FK enforcement.
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            "SELECT count(*) FROM orders o JOIN users u ON o.user_email = u.email;"
        ),
        "3",
        "all 3 orders must join cleanly against masked users.email"
    );
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            "SELECT count(*) FROM audit_links a JOIN users u ON a.owner_ref = u.email;"
        ),
        "2",
        "deferrable FK audit_links must join cleanly against masked users.email"
    );
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            "SELECT count(*) FROM profile_refs r JOIN profiles p ON r.owner_tag = p.full_name;"
        ),
        "2",
        "FK-propagated PersonName join must match 100%"
    );
    assert_eq!(
        run_psql_query(
            &tools.psql,
            fork_a_port,
            "postgres",
            "SELECT count(*) FROM pg_constraint WHERE contype = 'f' AND conrelid = 'orders'::regclass;"
        ),
        "1",
        "FK constraint on orders must remain recreated and active"
    );

    // Actively prove FK enforcement rejects invalid child inserts on the masked fork.
    let fk_violation_out = Command::new(&tools.psql)
        .args([
            "-h",
            "127.0.0.1",
            "-p",
            &fork_a_port.to_string(),
            "-U",
            "postgres",
            "-d",
            "postgres",
            "-v",
            "ON_ERROR_STOP=1",
            "-c",
            "INSERT INTO orders (user_email, notes_json) VALUES ('orphan@masked.invalid', '{}'::jsonb);",
        ])
        .output()
        .expect("run fk violation probe");
    assert!(
        !fk_violation_out.status.success(),
        "recreated FK constraint must reject orphan child rows"
    );
    let fk_stderr = String::from_utf8_lossy(&fk_violation_out.stderr);
    assert!(
        fk_stderr.contains("violates foreign key constraint"),
        "expected foreign key violation error, got: {fk_stderr}"
    );

    // 3. Determinism: same salt produces identical masked values across independent forks;
    //    different salt produces different masked values.
    let expected_alice_email = masker_same.mask_email_value("alice@corp.com");
    let fork_a_emails = run_psql_query(
        &tools.psql,
        fork_a_port,
        "postgres",
        "SELECT email FROM users ORDER BY email;",
    );
    let fork_b_emails = run_psql_query(
        &tools.psql,
        fork_b_port,
        "postgres",
        "SELECT email FROM users ORDER BY email;",
    );
    let fork_c_emails = run_psql_query(
        &tools.psql,
        fork_c_port,
        "postgres",
        "SELECT email FROM users ORDER BY email;",
    );
    assert!(fork_a_emails.contains(&expected_alice_email));
    assert_eq!(
        fork_a_emails, fork_b_emails,
        "same salt across two independent forks must produce identical masked values"
    );
    assert_ne!(
        fork_a_emails, fork_c_emails,
        "different salt must produce distinct masked values"
    );

    // Cross-DB deterministic consistency: Alice's masked email in billing_db matches `postgres`.
    let billing_email_a = run_psql_query(
        &tools.psql,
        fork_a_port,
        "billing_db",
        "SELECT customer_email FROM invoices LIMIT 1;",
    );
    assert_eq!(billing_email_a, expected_alice_email);

    // 4. Idempotency: masking fork A a second time makes zero changes.
    let second_pass =
        mask_postgres_instance_in_fork("127.0.0.1", fork_a_port, "postgres", &masker_same)
            .await
            .expect("idempotent second pass");
    assert_eq!(second_pass.files_scanned, 7);
    assert_eq!(second_pass.fields_masked, 0);
    assert_eq!(second_pass.secrets_scrubbed, 0);

    // 5. Original source PostgreSQL still has 100% of its untouched original data.
    assert_eq!(
        run_psql_query(
            &tools.psql,
            src_port,
            "postgres",
            "SELECT full_name || '|' || api_token FROM users WHERE email = 'alice@corp.com';"
        ),
        "Alice Johnson|sk_live_AliceSecretKey123456"
    );
    assert_eq!(
        run_psql_query(
            &tools.psql,
            src_port,
            "billing_db",
            "SELECT customer_email || '|' || webhook_secret FROM invoices LIMIT 1;"
        ),
        "alice@corp.com|whsec_raw_billing_secret_abc123"
    );

    // Cleanup all PostgreSQL instances and fork directories.
    pg_guard.dirs.clear();
    for (dir, pid, backend) in [
        (fork_a_dir, fork_a_pid, fork_a_backend),
        (fork_b_dir, fork_b_pid, fork_b_backend),
        (fork_c_dir, fork_c_pid, fork_c_backend),
    ] {
        stop_detached_postgres(&dir, Some(&tools.pg_ctl), Some(pid), None);
        remove_fork_storage(&dir, backend).expect("remove fork storage");
    }
    stop_detached_postgres(&src_pgdata, Some(&tools.pg_ctl), None, None);
}

#[tokio::test]
async fn real_postgres_post_mask_verification_fails_closed_when_pii_persists() {
    let Some(tools) = discover_pg_tools() else {
        assert!(
            std::env::var("MAKEFAST_REQUIRE_POSTGRES").as_deref() != Ok("1"),
            "MAKEFAST_REQUIRE_POSTGRES=1 is set, but initdb/pg_ctl/psql are not installed"
        );
        eprintln!("skipping real PostgreSQL fail-closed test: initdb/pg_ctl/psql not installed");
        return;
    };

    let ws = tempdir().expect("tempdir");
    let pgdata = ws.path().join("pgdata");
    let port = allocate_free_loopback_port().expect("port");
    let mut pg_guard = PgCleanupGuard {
        pg_ctl: tools.pg_ctl.clone(),
        dirs: Vec::new(),
    };
    init_and_start_temp_postgres(
        &tools,
        &pgdata,
        &ws.path().join("sock"),
        &ws.path().join("pg.log"),
        port,
    );
    pg_guard.dirs.push((pgdata.clone(), None));

    // Install a BEFORE UPDATE trigger that silently prevents `email` from being masked,
    // proving the post-mask verification scan catches lingering raw PII and fails closed.
    run_psql_query(
        &tools.psql,
        port,
        "postgres",
        "CREATE TABLE users (id SERIAL PRIMARY KEY, email TEXT NOT NULL); \
         INSERT INTO users (email) VALUES ('sticky-pii@corp.com'); \
         CREATE OR REPLACE FUNCTION revert_email() RETURNS trigger AS $$ \
         BEGIN \
             NEW.email := OLD.email; \
             RETURN NEW; \
         END; \
         $$ LANGUAGE plpgsql; \
         CREATE TRIGGER lock_email BEFORE UPDATE ON users \
         FOR EACH ROW EXECUTE FUNCTION revert_email();",
    );

    let masker = ShadowMasker::new("fail-closed-salt");
    let err = mask_postgres_instance_in_fork("127.0.0.1", port, "postgres", &masker)
        .await
        .expect_err("post-mask verification must fail closed when raw PII persists");

    assert!(
        matches!(err, ForkError::PostgresMasking { ref reason } if reason.contains("post-mask verification failed")),
        "expected fail-closed post-mask verification error, got: {err}"
    );

    stop_detached_postgres(&pgdata, Some(&tools.pg_ctl), None, None);
}
