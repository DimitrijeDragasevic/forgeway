use mf_gate::{
    evaluate_migration_governance, generate_ghost_command_plan, generate_pgroll_migration_plan,
    GovernanceViolationKind, PgrollOperation,
};
use mf_protocol::RiskLevel;

#[test]
fn evaluate_migration_governance_detects_non_expand_contract_ddl_and_passes_additive_expand() {
    let unsafe_files = vec![
        (
            "001_unsafe_add_not_null.sql".to_string(),
            "ALTER TABLE customers ADD COLUMN tier VARCHAR(32) NOT NULL;".to_string(),
        ),
        (
            "002_unsafe_drop_and_rename.sql".to_string(),
            "ALTER TABLE orders DROP COLUMN legacy_coupon;\n\
             ALTER TABLE customers RENAME COLUMN email TO primary_email;\n\
             ALTER TABLE orders ALTER COLUMN total_cents TYPE BIGINT;"
                .to_string(),
        ),
    ];

    let report = evaluate_migration_governance(&unsafe_files);
    assert!(!report.passed);
    assert!(report.requires_expand_contract);
    assert_eq!(report.files_checked, 2);
    assert_eq!(report.statements_checked, 4);
    assert_eq!(report.risk_floor, RiskLevel::Critical);
    assert_eq!(report.violations.len(), 4);
    assert_eq!(report.pgroll_plans.len(), 2);

    assert!(report.violations.iter().any(|v| {
        v.kind == GovernanceViolationKind::AddColumnNotNullWithoutDefault
            && v.table == "customers"
            && v.column.as_deref() == Some("tier")
    }));
    assert!(report.violations.iter().any(|v| {
        v.kind == GovernanceViolationKind::DropColumnRequiresContractWindow
            && v.table == "orders"
            && v.column.as_deref() == Some("legacy_coupon")
    }));
    assert!(report.violations.iter().any(|v| {
        v.kind == GovernanceViolationKind::RenameColumnBreaksLiveReaders
            && v.table == "customers"
            && v.column.as_deref() == Some("email")
    }));
    assert!(report.violations.iter().any(|v| {
        v.kind == GovernanceViolationKind::AlterColumnTypeBreaksLiveReaders
            && v.table == "orders"
            && v.column.as_deref() == Some("total_cents")
    }));

    // Safe expand-phase migrations pass cleanly with Low risk.
    let safe_expand = vec![(
        "003_safe_expand.sql".to_string(),
        "SET LOCAL lock_timeout = '2s';\n\
         ALTER TABLE customers ADD COLUMN nickname TEXT;\n\
         ALTER TABLE customers ADD COLUMN country_code VARCHAR(2) NOT NULL DEFAULT 'US';\n\
         CREATE INDEX CONCURRENTLY idx_customers_country ON customers (country_code);"
            .to_string(),
    )];
    let safe_report = evaluate_migration_governance(&safe_expand);
    assert!(safe_report.passed);
    assert!(!safe_report.requires_expand_contract);
    assert_eq!(safe_report.risk_floor, RiskLevel::Low);
    assert!(safe_report.violations.is_empty());
}

#[test]
fn generate_pgroll_migration_plan_converts_rename_alter_type_add_and_drop_into_valid_json() {
    let sql = "\
        SET LOCAL lock_timeout = '2s';
        ALTER TABLE users ADD COLUMN loyalty_points INTEGER NOT NULL;
        ALTER TABLE users RENAME COLUMN email TO primary_email;
        ALTER TABLE orders ALTER COLUMN amount SET DATA TYPE BIGINT USING amount::bigint;
        ALTER TABLE users DROP COLUMN legacy_token;
        CREATE INDEX CONCURRENTLY idx_orders_user_id ON orders (user_id);
    ";

    let spec = generate_pgroll_migration_plan("20261128_expand_contract_users", sql)
        .expect("generate pgroll migration spec");

    assert_eq!(spec.name, "20261128_expand_contract_users");
    assert!(spec.requires_two_phase_rollout);
    assert_eq!(spec.operations.len(), 5);

    // 1. ADD COLUMN ... NOT NULL -> add_column with synthesized `up` backfill `"0"`
    match &spec.operations[0] {
        PgrollOperation::AddColumn(op) => {
            assert_eq!(op.table, "users");
            assert_eq!(op.column.name, "loyalty_points");
            assert_eq!(op.column.col_type, "INTEGER");
            assert!(!op.column.nullable);
            assert_eq!(op.up.as_deref(), Some("0"));
        }
        other => panic!("expected AddColumn, got {other:?}"),
    }

    // 2. RENAME COLUMN -> alter_column with dual-write trigger spec
    match &spec.operations[1] {
        PgrollOperation::AlterColumn(op) => {
            assert_eq!(op.table, "users");
            assert_eq!(op.column, "email");
            assert_eq!(op.name.as_deref(), Some("primary_email"));
            assert_eq!(op.up, "email");
            assert_eq!(op.down, "primary_email");
            assert_eq!(op.dual_write_trigger.source_column, "email");
            assert_eq!(op.dual_write_trigger.shadow_column, "primary_email");
        }
        other => panic!("expected AlterColumn rename, got {other:?}"),
    }

    // 3. ALTER COLUMN ... TYPE -> alter_column with `up` cast & dual-write trigger
    match &spec.operations[2] {
        PgrollOperation::AlterColumn(op) => {
            assert_eq!(op.table, "orders");
            assert_eq!(op.column, "amount");
            assert_eq!(op.col_type.as_deref(), Some("BIGINT"));
            assert_eq!(op.up, "amount::bigint");
            assert_eq!(op.dual_write_trigger.source_column, "amount");
            assert_eq!(op.dual_write_trigger.shadow_column, "_pgroll_new_amount");
        }
        other => panic!("expected AlterColumn type change, got {other:?}"),
    }

    // 4. DROP COLUMN -> drop_column
    match &spec.operations[3] {
        PgrollOperation::DropColumn(op) => {
            assert_eq!(op.table, "users");
            assert_eq!(op.column, "legacy_token");
        }
        other => panic!("expected DropColumn, got {other:?}"),
    }

    // 5. CREATE INDEX CONCURRENTLY -> raw_sql with `on_complete: true`
    match &spec.operations[4] {
        PgrollOperation::RawSql(op) => {
            assert!(op.up.contains("CREATE INDEX CONCURRENTLY"));
            assert!(op.on_complete);
        }
        other => panic!("expected RawSql, got {other:?}"),
    }

    // Verify valid round-trip JSON structure matching pgroll schema keys.
    let json_raw = spec.to_json_pretty().expect("serialize pgroll JSON");
    let parsed: serde_json::Value = serde_json::from_str(&json_raw).expect("valid JSON");
    assert_eq!(parsed["name"], "20261128_expand_contract_users");
    assert_eq!(parsed["requires_two_phase_rollout"], true);
    assert!(parsed["operations"][0]["add_column"].is_object());
    assert!(parsed["operations"][1]["alter_column"]["dual_write_trigger"].is_object());
    assert!(parsed["operations"][3]["drop_column"].is_object());
    assert!(parsed["operations"][4]["raw_sql"].is_object());
}

#[test]
fn generate_ghost_command_plan_builds_safe_online_ddl_flags() {
    let plan = generate_ghost_command_plan(
        "mysql-primary.internal",
        "payments_prod",
        "ledger_entries",
        "ALTER TABLE ledger_entries ADD COLUMN settlement_ref VARCHAR(64) NULL;",
        30,
    );

    assert_eq!(plan.binary, "gh-ost");
    assert_eq!(plan.host, "mysql-primary.internal");
    assert_eq!(plan.database, "payments_prod");
    assert_eq!(plan.table, "ledger_entries");
    assert_eq!(
        plan.alter_clause,
        "ADD COLUMN settlement_ref VARCHAR(64) NULL"
    );
    assert_eq!(plan.max_load_threads_running, 30);
    assert_eq!(plan.critical_load_threads_running, 60);
    assert_eq!(plan.cut_over, "atomic");
    assert!(!plan.initially_drop_old_table);

    for required_flag in [
        "--host=mysql-primary.internal",
        "--database=payments_prod",
        "--table=ledger_entries",
        "--alter=ADD COLUMN settlement_ref VARCHAR(64) NULL",
        "--max-load=Threads_running=30",
        "--critical-load=Threads_running=60",
        "--chunk-size=1000",
        "--cut-over=atomic",
        "--initially-drop-old-table=false",
        "--execute",
    ] {
        assert!(
            plan.args.iter().any(|a| a == required_flag),
            "missing expected gh-ost flag `{required_flag}` in {:?}",
            plan.args
        );
    }

    let cmd = plan.command_line();
    assert!(cmd.starts_with("gh-ost "));
    assert!(cmd.contains("--cut-over=atomic"));
    assert!(cmd.contains("--initially-drop-old-table=false"));
}
