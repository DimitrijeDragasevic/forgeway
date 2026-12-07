use std::fs;
use std::path::Path;

use mf_fork::{
    clone_directory_cow, compute_delta_bytes_against_parent, is_pgdata_dir, prepare_postgres_fork,
    validate_fork_id, ForkError, ForkManager, IsolationManifest, SeededAccountsManifest,
    ShadowMasker, MAKEFAST_PG_CONF_FILE, MAKEFAST_PG_INCLUDE_DIRECTIVE, SEEDED_ADMIN_EMAIL,
    SEEDED_MEMBER_EMAIL,
};
use mf_protocol::{ForkSpec, StorageBackendKind, StorageBackendPreference};
use regex::Regex;
use tempfile::tempdir;

#[test]
fn cow_clone_on_macos_and_parent_immutability_with_delta_tracking() {
    let ws = tempdir().expect("tempdir");
    let parent = ws.path().join("golden_parent");
    fs::create_dir_all(parent.join("base")).expect("mkdir base");

    let large_clean_payload = vec![0xABu8; 128 * 1024];
    fs::write(parent.join("base/16384_heap"), &large_clean_payload).expect("write heap");
    fs::write(parent.join("config.txt"), "mode = production\n").expect("write config");

    let fork = ws.path().join("fork_one");
    let clone_res = clone_directory_cow(&parent, &fork, StorageBackendPreference::Auto);
    #[cfg(not(target_os = "macos"))]
    let (_backend, logical, initial_delta) = match clone_res {
        Ok(v) => v,
        Err(ForkError::BackendFailed { reason, .. }) => {
            assert!(
                reason.contains("Copy-on-Write") || reason.contains("ext4"),
                "expected clear CoW refusal on non-CoW filesystem, got: {reason}"
            );
            return;
        }
        Err(other) => panic!("unexpected error on non-macOS Auto clone: {other}"),
    };
    #[cfg(target_os = "macos")]
    let (_backend, logical, initial_delta) = clone_res.expect("APFS cow clone succeeds");

    #[cfg(target_os = "macos")]
    assert_eq!(_backend, StorageBackendKind::ApfsClone);

    let expected_logical = (large_clean_payload.len() + "mode = production\n".len()) as u64;
    assert_eq!(logical, expected_logical);
    assert_eq!(initial_delta, 0);

    let (check_logical, check_delta) =
        compute_delta_bytes_against_parent(&parent, &fork).expect("delta before mutation");
    assert_eq!(check_logical, expected_logical);
    assert_eq!(check_delta, 0);

    // Mutate fork and add a new file; verify golden parent stays 100% immutable.
    let mutated = "mode = isolated_fork_override\n";
    fs::write(fork.join("config.txt"), mutated).expect("mutate fork file");
    let added = "extra_ephemeral = true\n";
    fs::write(fork.join("ephemeral.txt"), added).expect("add fork file");

    assert_eq!(
        fs::read_to_string(parent.join("config.txt")).expect("read parent config"),
        "mode = production\n"
    );
    assert!(!parent.join("ephemeral.txt").exists());
    assert_eq!(
        fs::read(parent.join("base/16384_heap")).expect("read parent heap"),
        large_clean_payload
    );

    let (post_logical, post_delta) =
        compute_delta_bytes_against_parent(&parent, &fork).expect("delta after mutation");
    assert_eq!(
        post_logical,
        (large_clean_payload.len() + mutated.len() + added.len()) as u64
    );
    // Untouched 128 KiB binary heap contributes 0 to delta; only mutated + added files count.
    assert_eq!(post_delta, (mutated.len() + added.len()) as u64);

    // Explicit Copy preference reports full physical bytes.
    let copy_fork = ws.path().join("fork_copy");
    let (copy_backend, copy_logical, copy_delta) =
        clone_directory_cow(&parent, &copy_fork, StorageBackendPreference::Copy)
            .expect("explicit copy succeeds");
    assert_eq!(copy_backend, StorageBackendKind::HardlinkCopy);
    assert_eq!(copy_logical, expected_logical);
    assert_eq!(copy_delta, expected_logical);

    // Cloning into a subdirectory of source is rejected.
    let inside_err = clone_directory_cow(
        &parent,
        &parent.join("nested_bad_target"),
        StorageBackendPreference::Auto,
    )
    .expect_err("target inside source must fail");
    assert!(matches!(inside_err, ForkError::InvalidTargetDir(_, _)));
}

#[test]
fn deterministic_and_idempotent_pii_masking_preserves_fk_joins_across_sql_and_json() {
    let ws = tempdir().expect("tempdir");
    let parent = ws.path().join("parent");
    let fork = ws.path().join("fork");
    fs::create_dir_all(parent.join("fixtures")).expect("mkdir fixtures");
    fs::create_dir_all(parent.join("base")).expect("mkdir base");

    let users_sql = "\
INSERT INTO users (id, email, phone, support_email) VALUES
  (1, 'alice.smith@company.com', '+1-415-555-0199', 'help@example.com'),
  (2, 'bob.jones@enterprise.org', '(212) 555-0144', 'u_abcdef012345@masked.invalid');
";
    let orders_sql = "\
INSERT INTO orders (order_id, buyer_email, contact_phone, total_cents) VALUES
  (501, 'alice.smith@company.com', '415-555-0199', 1700000000);
";
    let webhook_json = r#"{
  "event_id": "550e8400-e29b-41d4-a716-446655440000",
  "recorded_at": "2026-11-27T14:07:57Z",
  "customer": {
    "email": "Alice.Smith@company.com",
    "phone": "+14155550199"
  },
  "amount_cents": 1700000000
}
"#;
    let clean_ddl_sql = "CREATE TABLE healthcheck (id SERIAL PRIMARY KEY, ok BOOLEAN NOT NULL);\n";
    let mut binary_with_nul = b"PGDMP\0\x01\x02alice.smith@company.com\0+1-415-555-0199".to_vec();
    binary_with_nul.extend_from_slice(&[0u8; 32]);

    fs::write(parent.join("01_users.sql"), users_sql).expect("write users.sql");
    fs::write(parent.join("02_orders.sql"), orders_sql).expect("write orders.sql");
    fs::write(parent.join("fixtures/webhook.json"), webhook_json).expect("write webhook.json");
    fs::write(parent.join("00_schema.sql"), clean_ddl_sql).expect("write schema.sql");
    // Give binary file a `.sql` extension to prove NUL-byte detection skips it safely.
    fs::write(parent.join("base/binary_dump.sql"), &binary_with_nul).expect("write binary dump");

    // Create fork via hardlinks directly to prove dirty-file masking breaks hardlinks without touching parent,
    // while clean files keep exact inode sharing!
    fs::create_dir_all(fork.join("fixtures")).expect("mkdir fork fixtures");
    fs::create_dir_all(fork.join("base")).expect("mkdir fork base");
    for rel in [
        "01_users.sql",
        "02_orders.sql",
        "fixtures/webhook.json",
        "00_schema.sql",
        "base/binary_dump.sql",
    ] {
        fs::hard_link(parent.join(rel), fork.join(rel)).expect("hardlink fixture");
    }

    let masker = ShadowMasker::new("makefast-golden-salt-2026");
    let report = masker
        .mask_directory_in_place(&fork)
        .expect("mask directory");

    assert_eq!(report.files_scanned, 4); // 4 valid UTF-8 text files; NUL-containing file skipped
    assert_eq!(report.fields_masked, 8); // 4 in users.sql + 2 in orders.sql + 2 in webhook.json
    assert_eq!(report.secrets_scrubbed, 0);
    assert_eq!(
        report.seeded_accounts,
        vec![
            SEEDED_ADMIN_EMAIL.to_string(),
            SEEDED_MEMBER_EMAIL.to_string()
        ]
    );

    // Parent must remain completely untouched despite initial hardlinks!
    assert_eq!(
        fs::read_to_string(parent.join("01_users.sql")).unwrap(),
        users_sql
    );
    assert_eq!(
        fs::read_to_string(parent.join("02_orders.sql")).unwrap(),
        orders_sql
    );
    assert_eq!(
        fs::read_to_string(parent.join("fixtures/webhook.json")).unwrap(),
        webhook_json
    );

    // Clean schema file was NOT rewritten, so on Unix it still shares the exact inode with parent!
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let p_ino = fs::metadata(parent.join("00_schema.sql")).unwrap().ino();
        let f_ino = fs::metadata(fork.join("00_schema.sql")).unwrap().ino();
        assert_eq!(
            p_ino, f_ino,
            "clean file must preserve CoW/hardlink sharing"
        );
    }

    // Binary file containing NUL bytes was skipped untouched.
    assert_eq!(
        fs::read(fork.join("base/binary_dump.sql")).unwrap(),
        binary_with_nul
    );

    let masked_users = fs::read_to_string(fork.join("01_users.sql")).unwrap();
    let masked_orders = fs::read_to_string(fork.join("02_orders.sql")).unwrap();
    let masked_json = fs::read_to_string(fork.join("fixtures/webhook.json")).unwrap();

    for raw_pii in [
        "alice.smith@company.com",
        "Alice.Smith@company.com",
        "bob.jones@enterprise.org",
        "415-555-0199",
        "4155550199",
        "212) 555-0144",
    ] {
        assert!(!masked_users.contains(raw_pii));
        assert!(!masked_orders.contains(raw_pii));
        assert!(!masked_json.contains(raw_pii));
    }

    // Exempt domains and non-PII fields remain intact.
    assert!(masked_users.contains("help@example.com"));
    assert!(masked_users.contains("u_abcdef012345@masked.invalid"));
    assert!(masked_json.contains("550e8400-e29b-41d4-a716-446655440000"));
    assert!(masked_json.contains("2026-11-27T14:07:57Z"));
    assert!(masked_json.contains("1700000000"));

    // Verify FK join equality: Alice's masked email and masked phone in orders.sql and webhook.json
    // match users.sql identically!
    let email_re = Regex::new(r"u_[0-9a-f]{12}@masked\.invalid").unwrap();
    let phone_re = Regex::new(r"\+1-555-\d{3}-\d{4}").unwrap();

    let order_email = email_re
        .find(&masked_orders)
        .expect("masked buyer_email")
        .as_str();
    let order_phone = phone_re
        .find(&masked_orders)
        .expect("masked contact_phone")
        .as_str();

    let parsed_webhook: serde_json::Value =
        serde_json::from_str(&masked_json).expect("valid masked JSON");
    let json_email = parsed_webhook["customer"]["email"].as_str().unwrap();
    let json_phone = parsed_webhook["customer"]["phone"].as_str().unwrap();

    assert_eq!(
        order_email, json_email,
        "FK email join must match across SQL and JSON"
    );
    assert_eq!(
        order_phone, json_phone,
        "FK phone join must match across SQL and JSON"
    );
    assert!(
        masked_users.contains(order_email),
        "users.sql must contain identical masked FK email"
    );
    assert!(
        masked_users.contains(order_phone),
        "users.sql must contain identical masked FK phone"
    );

    // Verify seeded accounts manifest.
    let seeded_raw = fs::read_to_string(fork.join(".makefast/seeded_accounts.json"))
        .expect("seeded_accounts.json");
    let seeded_manifest: SeededAccountsManifest =
        serde_json::from_str(&seeded_raw).expect("valid seeded_accounts.json");
    assert_eq!(seeded_manifest.accounts.len(), 2);
    assert_eq!(seeded_manifest.accounts[0].email, SEEDED_ADMIN_EMAIL);
    assert_eq!(seeded_manifest.accounts[1].email, SEEDED_MEMBER_EMAIL);

    // Verify full idempotency on second run: zero fields re-masked and identical contents!
    let report_second = masker
        .mask_directory_in_place(&fork)
        .expect("idempotent second pass");
    assert_eq!(report_second.files_scanned, 4);
    assert_eq!(report_second.fields_masked, 0);
    assert_eq!(report_second.secrets_scrubbed, 0);
    assert_eq!(
        fs::read_to_string(fork.join("01_users.sql")).unwrap(),
        masked_users
    );
    assert_eq!(
        fs::read_to_string(fork.join("02_orders.sql")).unwrap(),
        masked_orders
    );
    assert_eq!(
        fs::read_to_string(fork.join("fixtures/webhook.json")).unwrap(),
        masked_json
    );
}

#[test]
fn scrubs_jwt_aws_stripe_github_bearer_and_key_value_secrets() {
    let raw = r#"
JWT_SAMPLE=eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkFsaWNlIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c
AWS_ACCESS_KEY_ID=AKIAIOSFODNN7EXAMPLE
STRIPE_KEY=sk_live_51NabcXYZ9876543210secret
STRIPE_RESTRICTED=rk_live_998877665544332211aabb
GH_TOKEN=ghp_abcdefghijklmnopqrstuvwxyz0123456789
AUTH_HEADER="Authorization: Bearer opaque-prod-session-token-9999"
json_snippet={"password": "s3cr3t!value", "api_key": "raw_api_secret_val", "client_secret": " top_secret_client ", "oauth_token": "tok_live_oauth_xyz"}
sql_snippet="UPDATE credentials SET password = 'db_raw_password';"
"#;

    let masker = ShadowMasker::new("secret-salt");
    let (masked, fields_masked, secrets_scrubbed) = masker.mask_str(raw);

    assert_eq!(fields_masked, 0);
    assert_eq!(secrets_scrubbed, 11);

    for leaked in [
        "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9",
        "AKIAIOSFODNN7EXAMPLE",
        "sk_live_51NabcXYZ9876543210secret",
        "rk_live_998877665544332211aabb",
        "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
        "opaque-prod-session-token-9999",
        "s3cr3t!value",
        "raw_api_secret_val",
        "top_secret_client",
        "tok_live_oauth_xyz",
        "db_raw_password",
    ] {
        assert!(
            !masked.contains(leaked),
            "secret `{leaked}` should have been scrubbed in:\n{masked}"
        );
    }

    let scrubbed_re = Regex::new(r"SCRUBBED_[0-9a-f]{24}").unwrap();
    assert_eq!(scrubbed_re.find_iter(&masked).count(), 11);

    // Second pass is strictly idempotent.
    let (masked_again, fields_again, secrets_again) = masker.mask_str(&masked);
    assert_eq!(masked_again, masked);
    assert_eq!(fields_again, 0);
    assert_eq!(secrets_again, 0);
}

#[test]
fn postgres_fork_preparation_cleans_locks_and_injects_isolated_config() {
    let ws = tempdir().expect("tempdir");
    assert!(!is_pgdata_dir(ws.path()));

    let pgdata = ws.path().join("pgdata");
    fs::create_dir_all(&pgdata).expect("mkdir pgdata");
    fs::write(pgdata.join("PG_VERSION"), "16\n").expect("write PG_VERSION");
    fs::write(
        pgdata.join("postgresql.conf"),
        "max_connections = 100\nshared_buffers = 128MB",
    )
    .expect("write postgresql.conf");
    fs::write(
        pgdata.join("postmaster.pid"),
        "99999\n/var/lib/postgresql/data\n",
    )
    .expect("write postmaster.pid");
    fs::write(pgdata.join(".s.PGSQL.5432"), "").expect("write socket stub");
    fs::write(pgdata.join(".s.PGSQL.5432.lock"), "99999\n").expect("write socket lock");

    assert!(is_pgdata_dir(&pgdata));

    prepare_postgres_fork(&pgdata, "pr_42-cand", 25432).expect("prepare_postgres_fork");

    assert!(!pgdata.join("postmaster.pid").exists());
    assert!(!pgdata.join(".s.PGSQL.5432").exists());
    assert!(!pgdata.join(".s.PGSQL.5432.lock").exists());

    let mf_conf =
        fs::read_to_string(pgdata.join(MAKEFAST_PG_CONF_FILE)).expect("read makefast pg conf");
    assert!(mf_conf.contains("port = 25432"));
    assert!(mf_conf.contains("listen_addresses = '127.0.0.1'"));
    assert!(mf_conf.contains("fsync = off"));
    assert!(mf_conf.contains("full_page_writes = off"));
    assert!(mf_conf.contains("archive_mode = off"));
    assert!(mf_conf.contains("wal_level = replica"));
    assert!(mf_conf.contains("application_name = 'mf_pr_42-cand'"));

    let main_conf =
        fs::read_to_string(pgdata.join("postgresql.conf")).expect("read updated postgresql.conf");
    assert!(main_conf.contains("max_connections = 100"));
    assert_eq!(main_conf.matches(MAKEFAST_PG_INCLUDE_DIRECTIVE).count(), 1);

    // Idempotent when called a second time.
    prepare_postgres_fork(&pgdata, "pr_42-cand", 25432).expect("second prepare_postgres_fork");
    let main_conf_second = fs::read_to_string(pgdata.join("postgresql.conf")).unwrap();
    assert_eq!(
        main_conf_second
            .matches(MAKEFAST_PG_INCLUDE_DIRECTIVE)
            .count(),
        1
    );
}

#[test]
fn rejects_path_traversal_and_unsafe_fork_identifiers() {
    let ws = tempdir().expect("tempdir");
    let state_dir = ws.path().join("state");
    let source_dir = ws.path().join("source");
    let target_root = ws.path().join("targets");
    fs::create_dir_all(&source_dir).expect("mkdir source");

    let manager = ForkManager::new(&state_dir).expect("init manager");

    for bad_id in [
        "",
        ".",
        "..",
        "../escape",
        "foo/../bar",
        "foo/bar",
        "foo\\bar",
        ".makefast",
        "a..b",
        "fork with spaces",
        "fork;rm",
    ] {
        assert!(
            matches!(validate_fork_id(bad_id), Err(ForkError::InvalidForkId(_))),
            "expected `{bad_id}` to be rejected"
        );

        let spec = ForkSpec {
            fork_id: bad_id.to_string(),
            source_dir: source_dir.to_string_lossy().into_owned(),
            target_root: target_root.to_string_lossy().into_owned(),
            backend: StorageBackendPreference::Auto,
            mask_pii: false,
            mask_salt: "salt".to_string(),
            virtual_time_offset_sec: 0,
            db_port: None,
            egress_stub_endpoint: None,
        };
        assert!(matches!(
            manager.create_fork(&spec),
            Err(ForkError::InvalidForkId(_))
        ));
        assert!(matches!(
            manager.get_fork(bad_id),
            Err(ForkError::InvalidForkId(_))
        ));
        assert!(matches!(
            manager.destroy_fork(bad_id),
            Err(ForkError::InvalidForkId(_))
        ));
    }
}

#[test]
fn fork_manager_create_list_get_and_destroy_lifecycle() {
    let ws = tempdir().expect("tempdir");
    let state_dir = ws.path().join("state");
    let golden_parent = ws.path().join("golden");
    let target_root = ws.path().join("forks_out");

    fs::create_dir_all(golden_parent.join("pgdata/base")).expect("mkdir pgdata/base");
    fs::write(golden_parent.join("pgdata/PG_VERSION"), "16\n").expect("PG_VERSION");
    fs::write(
        golden_parent.join("pgdata/postgresql.conf"),
        "shared_buffers = 64MB\n",
    )
    .expect("postgresql.conf");
    fs::write(golden_parent.join("pgdata/postmaster.pid"), "12345\n").expect("postmaster.pid");
    fs::write(
        golden_parent.join("pgdata/base/16384"),
        vec![0u8; 64 * 1024],
    )
    .expect("64KiB heap");
    fs::write(
        golden_parent.join("seed.sql"),
        "INSERT INTO customers VALUES ('jane.doe@acme.io', '+1-415-555-0199');\n",
    )
    .expect("seed.sql");
    fs::write(
        golden_parent.join(".env"),
        "STRIPE_SECRET=sk_live_ABCDEF1234567890\n",
    )
    .expect(".env");

    let manager = ForkManager::new(&state_dir).expect("manager");

    let make_spec = |fork_id: &str, port: u16| ForkSpec {
        fork_id: fork_id.to_string(),
        source_dir: golden_parent.to_string_lossy().into_owned(),
        target_root: target_root.to_string_lossy().into_owned(),
        backend: StorageBackendPreference::Auto,
        mask_pii: true,
        mask_salt: "lifecycle-salt".to_string(),
        virtual_time_offset_sec: -7200,
        db_port: Some(port),
        egress_stub_endpoint: Some("http://127.0.0.1:19999".to_string()),
    };

    let handle_b = manager
        .create_fork(&make_spec("fork-beta", 35433))
        .expect("create fork-beta");
    let handle_a = manager
        .create_fork(&make_spec("fork-alpha", 35432))
        .expect("create fork-alpha");

    // Duplicate fork creation must fail cleanly without clobbering existing fork.
    assert!(matches!(
        manager.create_fork(&make_spec("fork-alpha", 35432)),
        Err(ForkError::ForkAlreadyExists(_))
    ));

    assert!(handle_a.network_sealed);
    assert_eq!(handle_a.db_port, Some(35432));
    assert_eq!(handle_a.virtual_time_offset_sec, -7200);
    assert!(
        handle_a.physical_delta_bytes < handle_a.logical_bytes,
        "64 KiB binary heap must stay CoW-shared (delta={}, logical={})",
        handle_a.physical_delta_bytes,
        handle_a.logical_bytes
    );

    let masking = handle_a.masking.as_ref().expect("masking report present");
    assert_eq!(masking.fields_masked, 2);
    assert_eq!(masking.secrets_scrubbed, 1);

    let fork_a_dir = Path::new(&handle_a.fork_dir);
    assert!(!fork_a_dir.join("pgdata/postmaster.pid").exists());
    assert!(fork_a_dir
        .join("pgdata")
        .join(MAKEFAST_PG_CONF_FILE)
        .exists());

    // Golden parent must still have its live postmaster.pid and raw PII untouched!
    assert!(golden_parent.join("pgdata/postmaster.pid").exists());
    assert!(fs::read_to_string(golden_parent.join("seed.sql"))
        .unwrap()
        .contains("jane.doe@acme.io"));
    assert!(fs::read_to_string(golden_parent.join(".env"))
        .unwrap()
        .contains("sk_live_ABCDEF1234567890"));

    // Check `.makefast/isolation.json`.
    let iso_raw = fs::read_to_string(fork_a_dir.join(".makefast/isolation.json"))
        .expect("read isolation.json");
    let iso: IsolationManifest = serde_json::from_str(&iso_raw).expect("parse isolation.json");
    assert!(iso.network_sealed);
    assert_eq!(iso.virtual_time_offset_sec, -7200);
    #[cfg(target_os = "linux")]
    assert!(iso.linux_namespaces.contains(&"CLONE_NEWTIME".to_string()));
    #[cfg(not(target_os = "linux"))]
    assert!(iso.linux_namespaces.is_empty());
    assert_eq!(
        iso.egress_stub_endpoint.as_deref(),
        Some("http://127.0.0.1:19999")
    );

    // Deterministic sorted listing: fork-alpha before fork-beta.
    let listed = manager.list_forks().expect("list_forks");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].fork_id, "fork-alpha");
    assert_eq!(listed[1].fork_id, "fork-beta");

    assert_eq!(
        manager
            .get_fork("fork-beta")
            .expect("get fork-beta")
            .unwrap()
            .fork_dir,
        handle_b.fork_dir
    );
    assert!(manager
        .get_fork("nonexistent")
        .expect("get missing")
        .is_none());

    // Destroy lifecycle.
    assert!(manager
        .destroy_fork("fork-alpha")
        .expect("destroy fork-alpha"));
    assert!(!fork_a_dir.exists());
    assert!(!state_dir.join("forks/fork-alpha.json").exists());
    assert!(!manager
        .destroy_fork("fork-alpha")
        .expect("destroy already removed returns false"));

    let remaining = manager.list_forks().expect("list remaining");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].fork_id, "fork-beta");
}
