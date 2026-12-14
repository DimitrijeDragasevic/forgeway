//! Expand-Contract migration governance analyzer and zero-downtime migration
//! plan synthesizers for PostgreSQL (`pgroll`) and MySQL (`gh-ost`).

use mf_protocol::RiskLevel;
use serde::{Deserialize, Serialize};

use crate::GateError;

/// Category of non-expand-contract SQL schema mutation detected during
/// progressive deployment governance checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceViolationKind {
    AddColumnNotNullWithoutDefault,
    DropColumnRequiresContractWindow,
    RenameColumnBreaksLiveReaders,
    AlterColumnTypeBreaksLiveReaders,
    SetNotNullWithoutExpandBackfill,
    DropOrRenameTableBreaksLiveReaders,
}

/// Single expand-contract governance violation detected in a SQL migration file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationGovernanceViolation {
    pub file: String,
    pub statement_index: usize,
    pub rule_id: String,
    pub kind: GovernanceViolationKind,
    pub severity: RiskLevel,
    pub table: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    pub message: String,
    pub remediation: String,
}

/// Column definition inside a `pgroll` `add_column` operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollColumnDef {
    pub name: String,
    #[serde(rename = "type")]
    pub col_type: String,
    pub nullable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

/// `pgroll` `add_column` operation with optional `up` backfill expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollAddColumnOp {
    pub table: String,
    pub column: PgrollColumnDef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub up: Option<String>,
}

/// Dual-write trigger specification emitted for `pgroll` `alter_column`
/// expand/backfill/contract migrations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DualWriteTriggerSpec {
    pub trigger_name: String,
    pub source_column: String,
    pub shadow_column: String,
    pub up_expression: String,
    pub down_expression: String,
}

/// `pgroll` `alter_column` operation (rename, type change, or nullability
/// transition) backed by shadow column backfill and dual-write triggers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollAlterColumnOp {
    pub table: String,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub col_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    pub up: String,
    pub down: String,
    pub dual_write_trigger: DualWriteTriggerSpec,
}

/// `pgroll` `drop_column` contract-phase operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollDropColumnOp {
    pub table: String,
    pub column: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down: Option<String>,
}

/// `pgroll` `raw_sql` operation for index/DDL statements outside column rewrites.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollRawSqlOp {
    pub up: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down: Option<String>,
    pub on_complete: bool,
}

/// Structured `pgroll` operation union.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PgrollOperation {
    AddColumn(PgrollAddColumnOp),
    AlterColumn(PgrollAlterColumnOp),
    DropColumn(PgrollDropColumnOp),
    RawSql(PgrollRawSqlOp),
}

/// Structured `pgroll` JSON migration specification produced from raw SQL DDL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PgrollMigrationSpec {
    pub name: String,
    pub operations: Vec<PgrollOperation>,
    pub requires_two_phase_rollout: bool,
}

impl PgrollMigrationSpec {
    /// Serializes this `pgroll` migration specification to formatted JSON.
    pub fn to_json_pretty(&self) -> Result<String, GateError> {
        serde_json::to_string_pretty(self).map_err(|e| GateError::Json(e.to_string()))
    }
}

/// Safe online DDL execution plan for GitHub's `gh-ost` schema migration engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GhostExecutionPlan {
    pub binary: String,
    pub host: String,
    pub database: String,
    pub table: String,
    pub alter_clause: String,
    pub max_load_threads_running: u32,
    pub critical_load_threads_running: u32,
    pub chunk_size: u32,
    pub cut_over: String,
    pub initially_drop_old_table: bool,
    pub args: Vec<String>,
}

impl GhostExecutionPlan {
    /// Renders a strictly POSIX-shell-quoted preview string of the `gh-ost` invocation.
    pub fn command_line(&self) -> String {
        let mut parts = Vec::with_capacity(1 + self.args.len());
        parts.push(posix_shell_quote(&self.binary));
        for arg in &self.args {
            parts.push(posix_shell_quote(arg));
        }
        parts.join(" ")
    }
}

fn posix_shell_quote(arg: &str) -> String {
    let is_unquoted_safe = !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'=' | b'.' | b'/' | b':' | b',')
        });
    if is_unquoted_safe {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

/// Aggregate expand-contract governance report across one or more migration files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationGovernanceReport {
    pub files_checked: usize,
    pub statements_checked: usize,
    pub violations: Vec<MigrationGovernanceViolation>,
    pub pgroll_plans: Vec<PgrollMigrationSpec>,
    pub risk_floor: RiskLevel,
    pub requires_expand_contract: bool,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum GovToken {
    Word { raw: String, upper: String },
    Ident(String),
    StringLit(String),
    NumberLit(String),
    Punct(char),
}

impl GovToken {
    fn is_kw(&self, kw_upper: &str) -> bool {
        matches!(self, Self::Word { upper, .. } if upper == kw_upper)
    }

    fn is_any_kw(&self, options: &[&str]) -> bool {
        matches!(self, Self::Word { upper, .. } if options.contains(&upper.as_str()))
    }

    fn ident_or_word_raw(&self) -> Option<String> {
        match self {
            Self::Word { raw, .. } => Some(raw.clone()),
            Self::Ident(s) => Some(s.clone()),
            _ => None,
        }
    }

    fn render_sql(&self) -> String {
        match self {
            Self::Word { raw, .. } => raw.clone(),
            Self::Ident(s) => format!("\"{}\"", s.replace('"', "\"\"")),
            Self::StringLit(s) => format!("'{}'", s.replace('\'', "''")),
            Self::NumberLit(n) => n.clone(),
            Self::Punct(c) => c.to_string(),
        }
    }
}

#[derive(Debug)]
struct LexedStatement {
    raw: String,
    tokens: Vec<GovToken>,
}

/// Evaluates SQL migration files for expand-contract governance compliance and
/// synthesizes zero-downtime `pgroll` plans for every non-empty file.
pub fn evaluate_migration_governance(files: &[(String, String)]) -> MigrationGovernanceReport {
    let mut violations = Vec::new();
    let mut pgroll_plans = Vec::new();
    let mut statements_checked = 0usize;

    for (file_name, sql) in files {
        let stmts = lex_sql_statements(sql);
        statements_checked += stmts.len();

        for (stmt_idx, stmt) in stmts.iter().enumerate() {
            analyze_statement_governance(file_name, stmt_idx, &stmt.tokens, &mut violations);
        }

        if !stmts.is_empty() {
            let plan_name = sanitize_migration_name(file_name);
            if let Ok(plan) = generate_pgroll_migration_plan(&plan_name, sql) {
                pgroll_plans.push(plan);
            }
        }
    }

    let risk_floor = violations
        .iter()
        .map(|v| v.severity)
        .max()
        .unwrap_or(RiskLevel::Low);
    let requires_expand_contract = !violations.is_empty();
    let passed = violations.is_empty();

    MigrationGovernanceReport {
        files_checked: files.len(),
        statements_checked,
        violations,
        pgroll_plans,
        risk_floor,
        requires_expand_contract,
        passed,
    }
}

/// Synthesizes a structured, valid `pgroll` JSON migration specification from
/// raw SQL statements, automatically rewriting unsafe in-place `ADD COLUMN ... NOT NULL`,
/// `RENAME COLUMN`, `ALTER COLUMN ... TYPE`, and `DROP COLUMN` operations into
/// zero-downtime expand/backfill/dual-write steps.
pub fn generate_pgroll_migration_plan(
    migration_name: &str,
    sql: &str,
) -> Result<PgrollMigrationSpec, GateError> {
    let clean_name = migration_name.trim();
    if clean_name.is_empty() {
        return Err(GateError::InvalidMigration(
            "migration_name must not be empty".to_string(),
        ));
    }

    let stmts = lex_sql_statements(sql);
    if stmts.is_empty() {
        return Err(GateError::InvalidMigration(
            "SQL migration contains no executable statements".to_string(),
        ));
    }

    let mut operations = Vec::new();
    let mut requires_two_phase_rollout = false;

    for stmt in &stmts {
        let tokens = &stmt.tokens;
        if tokens.is_empty() || is_session_set_or_tx_control(tokens) {
            continue;
        }

        if tokens.len() >= 3 && tokens[0].is_kw("ALTER") && tokens[1].is_kw("TABLE") {
            if let Some((table_name, actions_start)) = parse_alter_table_header(tokens) {
                let actions = split_top_level_commas(&tokens[actions_start..]);
                let mut handled_all = !actions.is_empty();
                let mut staged_ops = Vec::new();

                for action in actions {
                    if let Some((op, two_phase)) =
                        convert_alter_action_to_pgroll(&table_name, action)
                    {
                        if two_phase {
                            requires_two_phase_rollout = true;
                        }
                        staged_ops.push(op);
                    } else {
                        handled_all = false;
                        break;
                    }
                }

                if handled_all {
                    operations.extend(staged_ops);
                    continue;
                }
            }
        }

        let is_concurrent_idx = is_concurrent_index_ddl(tokens);
        if is_destructive_table_ddl(tokens) {
            requires_two_phase_rollout = true;
        }
        operations.push(PgrollOperation::RawSql(PgrollRawSqlOp {
            up: stmt.raw.clone(),
            down: None,
            on_complete: is_concurrent_idx,
        }));
    }

    if operations.is_empty() {
        return Err(GateError::InvalidMigration(
            "SQL migration contained only session/transaction control statements".to_string(),
        ));
    }

    Ok(PgrollMigrationSpec {
        name: clean_name.to_string(),
        operations,
        requires_two_phase_rollout,
    })
}

/// Builds a safe online schema change execution plan for `gh-ost` with load
/// shedding (`--max-load`, `--critical-load`), bounded `--chunk-size`,
/// `--cut-over=atomic`, `--initially-drop-old-table=false` (preserving rollback
/// table), and `--execute`.
pub fn generate_ghost_command_plan(
    host: &str,
    database: &str,
    table: &str,
    alter_clause: &str,
    max_load_threads_running: u32,
) -> GhostExecutionPlan {
    let effective_max_load = max_load_threads_running.max(1);
    let critical_load = effective_max_load
        .saturating_mul(2)
        .max(effective_max_load.saturating_add(10));
    let chunk_size = 1000u32;
    let normalized_table = table.trim().trim_matches('`').trim_matches('"').to_string();
    let normalized_alter = normalize_ghost_alter_clause(alter_clause, &normalized_table);

    let args = vec![
        format!("--host={}", host.trim()),
        format!("--database={}", database.trim()),
        format!("--table={normalized_table}"),
        format!("--alter={normalized_alter}"),
        format!("--max-load=Threads_running={effective_max_load}"),
        format!("--critical-load=Threads_running={critical_load}"),
        format!("--chunk-size={chunk_size}"),
        "--cut-over=atomic".to_string(),
        "--initially-drop-old-table=false".to_string(),
        "--exact-rowcount".to_string(),
        "--concurrent-rowcount".to_string(),
        "--default-retries=120".to_string(),
        "--execute".to_string(),
    ];

    GhostExecutionPlan {
        binary: "gh-ost".to_string(),
        host: host.trim().to_string(),
        database: database.trim().to_string(),
        table: normalized_table,
        alter_clause: normalized_alter,
        max_load_threads_running: effective_max_load,
        critical_load_threads_running: critical_load,
        chunk_size,
        cut_over: "atomic".to_string(),
        initially_drop_old_table: false,
        args,
    }
}

fn analyze_statement_governance(
    file_name: &str,
    stmt_idx: usize,
    tokens: &[GovToken],
    violations: &mut Vec<MigrationGovernanceViolation>,
) {
    if tokens.is_empty() {
        return;
    }

    if tokens.len() >= 2
        && tokens[0].is_kw("DROP")
        && tokens[1].is_any_kw(&["TABLE", "SCHEMA", "DATABASE"])
    {
        let obj_kind = tokens[1].render_sql().to_ascii_uppercase();
        let tbl = extract_drop_table_name(tokens).unwrap_or_else(|| "<unknown>".to_string());
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-005".to_string(),
            kind: GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
            severity: RiskLevel::Critical,
            table: tbl.clone(),
            column: None,
            message: format!(
                "DROP {obj_kind} `{tbl}` breaks live N-1 deployment readers and causes irreversible data loss"
            ),
            remediation: "Retire reads/writes in application code first, wait out the canary deprecation window, then archive/drop in a separate contract release.".to_string(),
        });
        return;
    }

    if tokens.len() >= 2 && tokens[0].is_kw("RENAME") && tokens[1].is_kw("TABLE") {
        let tbl = tokens
            .get(2)
            .and_then(GovToken::ident_or_word_raw)
            .unwrap_or_else(|| "<unknown>".to_string());
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-005".to_string(),
            kind: GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
            severity: RiskLevel::Critical,
            table: tbl.clone(),
            column: None,
            message: format!("RENAME TABLE `{tbl}` immediately breaks running N-1 readers"),
            remediation:
                "Expose a compatibility view or dual-write before retiring the old table name."
                    .to_string(),
        });
        return;
    }

    if tokens[0].is_kw("TRUNCATE") {
        let tbl = tokens
            .get(1)
            .and_then(|t| {
                if t.is_kw("TABLE") {
                    tokens.get(2).and_then(GovToken::ident_or_word_raw)
                } else {
                    t.ident_or_word_raw()
                }
            })
            .unwrap_or_else(|| "<unknown>".to_string());
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-005".to_string(),
            kind: GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
            severity: RiskLevel::Critical,
            table: tbl.clone(),
            column: None,
            message: format!("TRUNCATE `{tbl}` wipes live data under ACCESS EXCLUSIVE lock"),
            remediation: "Use controlled batched deletion after retiring live readers.".to_string(),
        });
        return;
    }

    if tokens.len() >= 3 && tokens[0].is_kw("ALTER") && tokens[1].is_kw("TABLE") {
        let Some((table_name, actions_start)) = parse_alter_table_header(tokens) else {
            return;
        };

        let tail = &tokens[actions_start..];
        if tail.len() >= 3 && tail[0].is_kw("RENAME") && tail[1].is_kw("TO") {
            violations.push(MigrationGovernanceViolation {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "MF-GOV-005".to_string(),
                kind: GovernanceViolationKind::DropOrRenameTableBreaksLiveReaders,
                severity: RiskLevel::Critical,
                table: table_name.clone(),
                column: None,
                message: format!(
                    "ALTER TABLE `{table_name}` RENAME TO ... immediately breaks running N-1 readers"
                ),
                remediation: "Expose a compatibility view or dual-write via pgroll versioned schemas before retiring the old table name.".to_string(),
            });
            return;
        }

        for action in split_top_level_commas(tail) {
            analyze_alter_action_governance(file_name, stmt_idx, &table_name, action, violations);
        }
    }
}

fn analyze_alter_action_governance(
    file_name: &str,
    stmt_idx: usize,
    table_name: &str,
    action: &[GovToken],
    violations: &mut Vec<MigrationGovernanceViolation>,
) {
    if action.is_empty() {
        return;
    }

    // 1. RENAME [COLUMN] <old> TO <new>
    if let Some((old_col, new_col)) = parse_rename_column_action(action) {
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-003".to_string(),
            kind: GovernanceViolationKind::RenameColumnBreaksLiveReaders,
            severity: RiskLevel::Critical,
            table: table_name.to_string(),
            column: Some(old_col.clone()),
            message: format!(
                "ALTER TABLE `{table_name}` RENAME COLUMN `{old_col}` TO `{new_col}` breaks live N-1 readers during progressive rollout"
            ),
            remediation: format!(
                "Use `pgroll` `alter_column` on `{table_name}.{old_col}` -> `{new_col}` (expand shadow column + dual-write trigger + versioned view) before contracting."
            ),
        });
        return;
    }

    // 2. DROP [COLUMN] [IF EXISTS] <col>
    if let Some(dropped_col) = parse_drop_column_action(action) {
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-002".to_string(),
            kind: GovernanceViolationKind::DropColumnRequiresContractWindow,
            severity: RiskLevel::High,
            table: table_name.to_string(),
            column: Some(dropped_col.clone()),
            message: format!(
                "ALTER TABLE `{table_name}` DROP COLUMN `{dropped_col}` requires a contract-phase deprecation window so live old-version readers do not fail"
            ),
            remediation: format!(
                "Run `pgroll` two-phase versioned view rollout or `gh-ost --initially-drop-old-table=false` after removing `{dropped_col}` from all SELECT/INSERT projections."
            ),
        });
        return;
    }

    // 2b. MySQL MODIFY [COLUMN] / CHANGE [COLUMN]
    if action[0].is_any_kw(&["MODIFY", "CHANGE"]) {
        let col_idx = if action.get(1).is_some_and(|t| t.is_kw("COLUMN")) {
            2
        } else {
            1
        };
        let col_name = action
            .get(col_idx)
            .and_then(GovToken::ident_or_word_raw)
            .unwrap_or_else(|| "<unknown>".to_string());
        violations.push(MigrationGovernanceViolation {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "MF-GOV-004".to_string(),
            kind: GovernanceViolationKind::AlterColumnTypeBreaksLiveReaders,
            severity: RiskLevel::High,
            table: table_name.to_string(),
            column: Some(col_name.clone()),
            message: format!(
                "MySQL ALTER TABLE `{table_name}` {} `{col_name}` rewrites or renames column in-place",
                action[0].render_sql().to_ascii_uppercase()
            ),
            remediation: "Run via `gh-ost` online shadow-table migration or expand-contract column rollout.".to_string(),
        });
        return;
    }

    // 3. ALTER [COLUMN] <col> [SET DATA] TYPE <new_type> or SET NOT NULL
    if let Some(alter_col) = parse_alter_column_action(action) {
        match alter_col {
            ParsedAlterColumn::ChangeType {
                column, new_type, ..
            } => {
                violations.push(MigrationGovernanceViolation {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "MF-GOV-004".to_string(),
                    kind: GovernanceViolationKind::AlterColumnTypeBreaksLiveReaders,
                    severity: RiskLevel::High,
                    table: table_name.to_string(),
                    column: Some(column.clone()),
                    message: format!(
                        "ALTER TABLE `{table_name}` ALTER COLUMN `{column}` TYPE `{new_type}` rewrites the table under ACCESS EXCLUSIVE lock and breaks typed N-1 readers"
                    ),
                    remediation: "Use `pgroll` `alter_column` with shadow column + `up`/`down` cast triggers or `gh-ost` atomic shadow-table cutover.".to_string(),
                });
            }
            ParsedAlterColumn::SetNotNull { column } => {
                violations.push(MigrationGovernanceViolation {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "MF-GOV-001".to_string(),
                    kind: GovernanceViolationKind::SetNotNullWithoutExpandBackfill,
                    severity: RiskLevel::High,
                    table: table_name.to_string(),
                    column: Some(column.clone()),
                    message: format!(
                        "ALTER TABLE `{table_name}` ALTER COLUMN `{column}` SET NOT NULL scans the table under lock unless backed by a pre-validated CHECK constraint or pgroll expand/backfill"
                    ),
                    remediation: format!(
                        "Backfill `{column}` via `pgroll` `alter_column` (`nullable: false`) or validate a `NOT VALID` CHECK constraint before contracting."
                    ),
                });
            }
        }
        return;
    }

    // 4. ADD [COLUMN] [IF NOT EXISTS] <col> <type> ... NOT NULL without constant DEFAULT
    if let Some(parsed_add) = parse_add_column_action(action) {
        if parsed_add.not_null && !parsed_add.has_constant_default {
            violations.push(MigrationGovernanceViolation {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "MF-GOV-001".to_string(),
                kind: GovernanceViolationKind::AddColumnNotNullWithoutDefault,
                severity: RiskLevel::High,
                table: table_name.to_string(),
                column: Some(parsed_add.column.clone()),
                message: format!(
                    "ALTER TABLE `{table_name}` ADD COLUMN `{}` `{}` NOT NULL without a safe constant DEFAULT fails on existing rows or blocks old-version writers",
                    parsed_add.column, parsed_add.col_type
                ),
                remediation: format!(
                    "Split into expand/backfill/contract via `pgroll` `add_column` with an `up` backfill expression so N-1 writers without `{}` succeed during rollout.",
                    parsed_add.column
                ),
            });
        }
    }
}

fn convert_alter_action_to_pgroll(
    table_name: &str,
    action: &[GovToken],
) -> Option<(PgrollOperation, bool)> {
    if let Some((old_col, new_col)) = parse_rename_column_action(action) {
        let trigger = DualWriteTriggerSpec {
            trigger_name: format!("_pgroll_dup_{table_name}_{old_col}_to_{new_col}"),
            source_column: old_col.clone(),
            shadow_column: new_col.clone(),
            up_expression: old_col.clone(),
            down_expression: new_col.clone(),
        };
        return Some((
            PgrollOperation::AlterColumn(PgrollAlterColumnOp {
                table: table_name.to_string(),
                column: old_col.clone(),
                name: Some(new_col.clone()),
                col_type: None,
                nullable: None,
                up: old_col,
                down: new_col,
                dual_write_trigger: trigger,
            }),
            true,
        ));
    }

    if let Some(dropped_col) = parse_drop_column_action(action) {
        return Some((
            PgrollOperation::DropColumn(PgrollDropColumnOp {
                table: table_name.to_string(),
                column: dropped_col,
                down: Some("NULL".to_string()),
            }),
            true,
        ));
    }

    if let Some(alter_col) = parse_alter_column_action(action) {
        return match alter_col {
            ParsedAlterColumn::ChangeType {
                column,
                new_type,
                using_expr,
            } => {
                let up_expr = using_expr.unwrap_or_else(|| format!("CAST({column} AS {new_type})"));
                let down_expr = format!("{column}::text");
                let shadow = format!("_pgroll_new_{column}");
                let trigger = DualWriteTriggerSpec {
                    trigger_name: format!("_pgroll_dup_{table_name}_{column}"),
                    source_column: column.clone(),
                    shadow_column: shadow,
                    up_expression: up_expr.clone(),
                    down_expression: down_expr.clone(),
                };
                Some((
                    PgrollOperation::AlterColumn(PgrollAlterColumnOp {
                        table: table_name.to_string(),
                        column,
                        name: None,
                        col_type: Some(new_type),
                        nullable: None,
                        up: up_expr,
                        down: down_expr,
                        dual_write_trigger: trigger,
                    }),
                    true,
                ))
            }
            ParsedAlterColumn::SetNotNull { column } => {
                let shadow = format!("_pgroll_new_{column}");
                let trigger = DualWriteTriggerSpec {
                    trigger_name: format!("_pgroll_dup_{table_name}_{column}_nn"),
                    source_column: column.clone(),
                    shadow_column: shadow,
                    up_expression: column.clone(),
                    down_expression: column.clone(),
                };
                Some((
                    PgrollOperation::AlterColumn(PgrollAlterColumnOp {
                        table: table_name.to_string(),
                        column: column.clone(),
                        name: None,
                        col_type: None,
                        nullable: Some(false),
                        up: column.clone(),
                        down: column,
                        dual_write_trigger: trigger,
                    }),
                    true,
                ))
            }
        };
    }

    if let Some(parsed_add) = parse_add_column_action(action) {
        let two_phase = parsed_add.not_null && !parsed_add.has_constant_default;
        let up_expr = if parsed_add.not_null {
            Some(
                parsed_add
                    .default_expr
                    .clone()
                    .unwrap_or_else(|| synthesize_backfill_expr(&parsed_add.col_type)),
            )
        } else {
            parsed_add.default_expr.clone()
        };

        return Some((
            PgrollOperation::AddColumn(PgrollAddColumnOp {
                table: table_name.to_string(),
                column: PgrollColumnDef {
                    name: parsed_add.column,
                    col_type: parsed_add.col_type,
                    nullable: !parsed_add.not_null,
                    default: parsed_add.default_expr,
                },
                up: up_expr,
            }),
            two_phase,
        ));
    }

    None
}

#[derive(Debug)]
struct ParsedAddColumn {
    column: String,
    col_type: String,
    not_null: bool,
    default_expr: Option<String>,
    has_constant_default: bool,
}

#[derive(Debug)]
enum ParsedAlterColumn {
    ChangeType {
        column: String,
        new_type: String,
        using_expr: Option<String>,
    },
    SetNotNull {
        column: String,
    },
}

fn parse_alter_table_header(tokens: &[GovToken]) -> Option<(String, usize)> {
    // ALTER TABLE [IF EXISTS] [ONLY] [schema.]table [*] <actions...>
    let mut i = 2;
    if i + 1 < tokens.len() && tokens[i].is_kw("IF") && tokens[i + 1].is_kw("EXISTS") {
        i += 2;
    }
    if i < tokens.len() && tokens[i].is_kw("ONLY") {
        i += 1;
    }
    let mut table_name = tokens.get(i)?.ident_or_word_raw()?;
    i += 1;
    while i + 1 < tokens.len() && matches!(tokens[i], GovToken::Punct('.')) {
        if let Some(part) = tokens.get(i + 1).and_then(GovToken::ident_or_word_raw) {
            table_name = part;
            i += 2;
        } else {
            break;
        }
    }
    if i < tokens.len() && matches!(tokens[i], GovToken::Punct('*')) {
        i += 1;
    }
    (i < tokens.len()).then_some((table_name, i))
}

fn extract_drop_table_name(tokens: &[GovToken]) -> Option<String> {
    let mut i = 2;
    if i + 1 < tokens.len() && tokens[i].is_kw("IF") && tokens[i + 1].is_kw("EXISTS") {
        i += 2;
    }
    let mut name = tokens.get(i)?.ident_or_word_raw()?;
    i += 1;
    while i + 1 < tokens.len() && matches!(tokens[i], GovToken::Punct('.')) {
        if let Some(part) = tokens.get(i + 1).and_then(GovToken::ident_or_word_raw) {
            name = part;
            i += 2;
        } else {
            break;
        }
    }
    Some(name)
}

fn parse_rename_column_action(action: &[GovToken]) -> Option<(String, String)> {
    if !action.first()?.is_kw("RENAME") {
        return None;
    }
    let mut i = 1;
    if action.get(i).is_some_and(|t| t.is_kw("COLUMN")) {
        i += 1;
    }
    if action.get(i).is_some_and(|t| t.is_kw("TO")) {
        return None;
    }
    let old_col = action.get(i)?.ident_or_word_raw()?;
    i += 1;
    if !action.get(i).is_some_and(|t| t.is_kw("TO")) {
        return None;
    }
    let new_col = action.get(i + 1)?.ident_or_word_raw()?;
    Some((old_col, new_col))
}

fn parse_drop_column_action(action: &[GovToken]) -> Option<String> {
    if !action.first()?.is_kw("DROP") {
        return None;
    }
    let second = action.get(1)?;
    if second.is_any_kw(&[
        "CONSTRAINT",
        "PRIMARY",
        "FOREIGN",
        "UNIQUE",
        "CHECK",
        "EXCLUDE",
        "INDEX",
    ]) {
        return None;
    }
    let mut i = 1;
    if action.get(i).is_some_and(|t| t.is_kw("COLUMN")) {
        i += 1;
    }
    if i + 1 < action.len() && action[i].is_kw("IF") && action[i + 1].is_kw("EXISTS") {
        i += 2;
    }
    action.get(i)?.ident_or_word_raw()
}

fn parse_alter_column_action(action: &[GovToken]) -> Option<ParsedAlterColumn> {
    // Supports PostgreSQL `ALTER [COLUMN] <col> [SET DATA] TYPE <type> [USING <expr>]`
    // and `ALTER [COLUMN] <col> SET NOT NULL`.
    if !action.first()?.is_kw("ALTER") {
        return None;
    }
    let mut i = 1;
    if action.get(i).is_some_and(|t| t.is_kw("COLUMN")) {
        i += 1;
    }
    let column = action.get(i)?.ident_or_word_raw()?;
    i += 1;

    if i + 2 < action.len()
        && action[i].is_kw("SET")
        && action[i + 1].is_kw("NOT")
        && action[i + 2].is_kw("NULL")
    {
        return Some(ParsedAlterColumn::SetNotNull { column });
    }

    if i + 1 < action.len() && action[i].is_kw("SET") && action[i + 1].is_kw("DATA") {
        i += 2;
    }
    if !action.get(i).is_some_and(|t| t.is_kw("TYPE")) {
        return None;
    }
    i += 1;

    let mut type_tokens = Vec::new();
    let mut using_tokens = Vec::new();
    let mut in_using = false;
    let mut depth = 0usize;

    for tok in &action[i..] {
        if !in_using && depth == 0 && tok.is_kw("USING") {
            in_using = true;
            continue;
        }
        match tok {
            GovToken::Punct('(') => depth += 1,
            GovToken::Punct(')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if in_using {
            using_tokens.push(tok);
        } else {
            type_tokens.push(tok);
        }
    }

    if type_tokens.is_empty() {
        return None;
    }

    let new_type = join_tokens_compact(&type_tokens);
    let using_expr = (!using_tokens.is_empty()).then(|| join_tokens_compact(&using_tokens));
    Some(ParsedAlterColumn::ChangeType {
        column,
        new_type,
        using_expr,
    })
}

fn parse_add_column_action(action: &[GovToken]) -> Option<ParsedAddColumn> {
    if !action.first()?.is_kw("ADD") {
        return None;
    }
    let second = action.get(1)?;
    if second.is_any_kw(&[
        "CONSTRAINT",
        "PRIMARY",
        "FOREIGN",
        "UNIQUE",
        "CHECK",
        "EXCLUDE",
    ]) {
        return None;
    }

    let mut i = 1;
    if action.get(i).is_some_and(|t| t.is_kw("COLUMN")) {
        i += 1;
    }
    if i + 2 < action.len()
        && action[i].is_kw("IF")
        && action[i + 1].is_kw("NOT")
        && action[i + 2].is_kw("EXISTS")
    {
        i += 3;
    }

    let column = action.get(i)?.ident_or_word_raw()?;
    i += 1;

    // Collect column data type tokens until a top-level column constraint keyword.
    let mut type_tokens = Vec::new();
    let mut depth = 0usize;
    while i < action.len() {
        let tok = &action[i];
        if depth == 0
            && tok.is_any_kw(&[
                "NOT",
                "NULL",
                "DEFAULT",
                "CONSTRAINT",
                "PRIMARY",
                "UNIQUE",
                "REFERENCES",
                "CHECK",
                "GENERATED",
                "COLLATE",
            ])
        {
            break;
        }
        match tok {
            GovToken::Punct('(') => depth += 1,
            GovToken::Punct(')') => depth = depth.saturating_sub(1),
            _ => {}
        }
        type_tokens.push(tok);
        i += 1;
    }

    if type_tokens.is_empty() {
        return None;
    }

    let constraints = &action[i..];
    let not_null = constraints
        .windows(2)
        .any(|w| w[0].is_kw("NOT") && w[1].is_kw("NULL"));

    let (default_expr, has_constant_default) = extract_default_clause(constraints);

    Some(ParsedAddColumn {
        column,
        col_type: join_tokens_compact(&type_tokens),
        not_null,
        default_expr,
        has_constant_default,
    })
}

fn extract_default_clause(constraints: &[GovToken]) -> (Option<String>, bool) {
    let Some(pos) = constraints.iter().position(|t| t.is_kw("DEFAULT")) else {
        return (None, false);
    };
    let rest = &constraints[pos + 1..];
    if rest.is_empty() {
        return (None, false);
    }

    let mut expr = Vec::new();
    let mut depth = 0usize;
    for tok in rest {
        match tok {
            GovToken::Punct('(') => {
                depth += 1;
                expr.push(tok);
            }
            GovToken::Punct(')') => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
                expr.push(tok);
            }
            _ if depth == 0
                && tok.is_any_kw(&[
                    "NOT",
                    "NULL",
                    "CONSTRAINT",
                    "CHECK",
                    "UNIQUE",
                    "PRIMARY",
                    "REFERENCES",
                    "GENERATED",
                    "COLLATE",
                ]) =>
            {
                if expr.is_empty() && tok.is_kw("NULL") {
                    return (Some("NULL".to_string()), false);
                }
                break;
            }
            _ => expr.push(tok),
        }
    }

    if expr.is_empty() {
        return (None, false);
    }

    let rendered = join_tokens_compact(&expr);
    let constant = is_constant_default(&expr);
    (Some(rendered), constant)
}

fn is_constant_default(expr: &[&GovToken]) -> bool {
    let mut slice = expr;
    while slice.len() >= 2
        && matches!(slice.first(), Some(GovToken::Punct('(')))
        && matches!(slice.last(), Some(GovToken::Punct(')')))
        && outer_parens_wrap_all(slice)
    {
        slice = &slice[1..slice.len() - 1];
    }
    if slice.is_empty() {
        return false;
    }

    let mut idx = 0usize;
    if matches!(slice[idx], GovToken::Punct('+' | '-')) {
        idx += 1;
        if !matches!(slice.get(idx), Some(GovToken::NumberLit(_))) {
            return false;
        }
        idx += 1;
    } else {
        match slice[idx] {
            GovToken::StringLit(_) | GovToken::NumberLit(_) => idx += 1,
            GovToken::Word { upper, .. } if upper == "TRUE" || upper == "FALSE" => idx += 1,
            _ => return false,
        }
    }

    if idx < slice.len() {
        if idx + 2 <= slice.len()
            && matches!(slice[idx], GovToken::Punct(':'))
            && matches!(slice[idx + 1], GovToken::Punct(':'))
        {
            let cast_tail = &slice[idx + 2..];
            return !cast_tail.is_empty()
                && cast_tail.iter().all(|t| {
                    matches!(
                        t,
                        GovToken::Word { .. }
                            | GovToken::NumberLit(_)
                            | GovToken::Punct('.' | '(' | ')' | ',' | '[' | ']')
                    )
                });
        }
        return false;
    }

    true
}

fn outer_parens_wrap_all(slice: &[&GovToken]) -> bool {
    let mut depth = 0usize;
    for (i, tok) in slice.iter().enumerate() {
        match tok {
            GovToken::Punct('(') => depth += 1,
            GovToken::Punct(')') => {
                depth = depth.saturating_sub(1);
                if depth == 0 && i + 1 < slice.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn synthesize_backfill_expr(col_type: &str) -> String {
    let upper = col_type.to_ascii_uppercase();
    if upper.contains("BOOL") {
        "FALSE".to_string()
    } else if upper.contains("INT")
        || upper.contains("NUMERIC")
        || upper.contains("DECIMAL")
        || upper.contains("REAL")
        || upper.contains("DOUBLE")
        || upper.contains("FLOAT")
    {
        "0".to_string()
    } else if upper.contains("JSONB") {
        "'{}'::jsonb".to_string()
    } else if upper.contains("JSON") {
        "'{}'".to_string()
    } else if upper.contains("TIMESTAMP") || upper.contains("DATE") {
        "CURRENT_TIMESTAMP".to_string()
    } else if upper.contains("UUID") {
        "gen_random_uuid()".to_string()
    } else {
        "''".to_string()
    }
}

fn normalize_ghost_alter_clause(alter_clause: &str, table: &str) -> String {
    let trimmed = alter_clause.trim().trim_end_matches(';').trim();
    let tokens = lex_sql_statements(trimmed);
    if let Some(first_stmt) = tokens.first() {
        let t = &first_stmt.tokens;
        if t.len() >= 3 && t[0].is_kw("ALTER") && t[1].is_kw("TABLE") {
            if let Some((parsed_tbl, actions_start)) = parse_alter_table_header(t) {
                if parsed_tbl.eq_ignore_ascii_case(table) || table.is_empty() {
                    let refs: Vec<&GovToken> = t[actions_start..].iter().collect();
                    return join_tokens_compact(&refs);
                }
            }
        }
    }
    trimmed.to_string()
}

fn sanitize_migration_name(file_name: &str) -> String {
    let base = file_name
        .rsplit('/')
        .next()
        .unwrap_or(file_name)
        .trim_end_matches(".sql")
        .trim();
    if base.is_empty() {
        "migration".to_string()
    } else {
        base.to_string()
    }
}

fn is_session_set_or_tx_control(tokens: &[GovToken]) -> bool {
    tokens.first().is_some_and(|t| {
        t.is_any_kw(&[
            "SET", "RESET", "BEGIN", "START", "COMMIT", "END", "ROLLBACK",
        ])
    })
}

fn is_concurrent_index_ddl(tokens: &[GovToken]) -> bool {
    tokens.iter().any(|t| t.is_kw("CONCURRENTLY"))
}

fn is_destructive_table_ddl(tokens: &[GovToken]) -> bool {
    if tokens.len() >= 2
        && tokens[0].is_kw("DROP")
        && tokens[1].is_any_kw(&["TABLE", "SCHEMA", "DATABASE"])
    {
        return true;
    }
    if tokens.len() >= 2 && tokens[0].is_kw("RENAME") && tokens[1].is_kw("TABLE") {
        return true;
    }
    if tokens.first().is_some_and(|t| t.is_kw("TRUNCATE")) {
        return true;
    }
    if tokens.len() >= 3 && tokens[0].is_kw("ALTER") && tokens[1].is_kw("TABLE") {
        if let Some((_, actions_start)) = parse_alter_table_header(tokens) {
            let tail = &tokens[actions_start..];
            if tail.len() >= 3 && tail[0].is_kw("RENAME") && tail[1].is_kw("TO") {
                return true;
            }
        }
    }
    false
}

fn split_top_level_commas(tokens: &[GovToken]) -> Vec<&[GovToken]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            GovToken::Punct('(') => depth += 1,
            GovToken::Punct(')') => depth = depth.saturating_sub(1),
            GovToken::Punct(',') if depth == 0 => {
                if start < idx {
                    parts.push(&tokens[start..idx]);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    parts
}

fn join_tokens_compact(tokens: &[&GovToken]) -> String {
    let mut out = String::new();
    for (idx, tok) in tokens.iter().enumerate() {
        let rendered = tok.render_sql();
        if idx > 0 {
            let prev = tokens[idx - 1];
            let attach_open_paren = matches!(tok, GovToken::Punct('('))
                && matches!(prev, GovToken::Word { .. } | GovToken::Ident(_))
                && !prev.is_any_kw(&[
                    "IN",
                    "VALUES",
                    "CHECK",
                    "REFERENCES",
                    "USING",
                    "ON",
                    "WHERE",
                    "AND",
                    "OR",
                    "NOT",
                ]);
            let no_space = attach_open_paren
                || matches!(prev, GovToken::Punct('(' | '.' | ':' | '['))
                || matches!(tok, GovToken::Punct(')' | ',' | '.' | ':' | '[' | ']'));
            if !no_space {
                out.push(' ');
            }
        }
        out.push_str(&rendered);
    }
    out
}

fn lex_sql_statements(sql: &str) -> Vec<LexedStatement> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut stmt_start = 0usize;
    let mut out = Vec::new();
    let mut current = Vec::new();

    while i < len {
        let b = bytes[i];

        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }

        if b == b';' {
            if !current.is_empty() {
                out.push(LexedStatement {
                    raw: sql[stmt_start..i].trim().to_string(),
                    tokens: std::mem::take(&mut current),
                });
            }
            i += 1;
            stmt_start = i;
            continue;
        }

        if current.is_empty() {
            stmt_start = i;
        }

        if (b == b'E' || b == b'e') && i + 1 < len && bytes[i + 1] == b'\'' {
            let (lit, next_i) = consume_quoted(&sql[i + 1..], b'\'', true);
            current.push(GovToken::StringLit(lit));
            i = i + 1 + next_i;
            continue;
        }

        if b == b'\'' {
            let (lit, next_i) = consume_quoted(&sql[i..], b'\'', false);
            current.push(GovToken::StringLit(lit));
            i += next_i;
            continue;
        }

        if b == b'"' || b == b'`' {
            let (ident, next_i) = consume_quoted(&sql[i..], b, false);
            current.push(GovToken::Ident(ident));
            i += next_i;
            continue;
        }

        if b == b'$' {
            if let Some((lit, consumed)) = consume_dollar_quoted(&sql[i..]) {
                current.push(GovToken::StringLit(lit));
                i += consumed;
                continue;
            }
        }

        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            current.push(GovToken::NumberLit(sql[start..i].to_string()));
            continue;
        }

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            let raw_word = sql[start..i].to_string();
            let upper = raw_word.to_ascii_uppercase();
            current.push(GovToken::Word {
                raw: raw_word,
                upper,
            });
            continue;
        }

        let ch = sql[i..].chars().next().unwrap_or(' ');
        current.push(GovToken::Punct(ch));
        i += ch.len_utf8();
    }

    if !current.is_empty() {
        out.push(LexedStatement {
            raw: sql[stmt_start..].trim().to_string(),
            tokens: current,
        });
    }

    out
}

fn consume_quoted(slice: &str, quote_byte: u8, allow_backslash: bool) -> (String, usize) {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 1usize;
    let mut out = String::new();
    let quote_char = quote_byte as char;

    while i < len {
        if allow_backslash && bytes[i] == b'\\' && i + 1 < len {
            let next_ch = slice[i + 1..].chars().next().unwrap_or(' ');
            out.push(next_ch);
            i += 1 + next_ch.len_utf8();
            continue;
        }
        if bytes[i] == quote_byte {
            if i + 1 < len && bytes[i + 1] == quote_byte {
                out.push(quote_char);
                i += 2;
                continue;
            }
            return (out, i + 1);
        }
        let ch = slice[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, len)
}

fn consume_dollar_quoted(slice: &str) -> Option<(String, usize)> {
    let bytes = slice.as_bytes();
    if bytes.first().copied() != Some(b'$') {
        return None;
    }

    let mut tag_end = 1usize;
    if tag_end < bytes.len() && bytes[tag_end] == b'$' {
        let delimiter = "$$";
        let body_start = 2usize;
        return match slice[body_start..].find(delimiter) {
            Some(rel_end) => {
                let content = slice[body_start..body_start + rel_end].to_string();
                Some((content, body_start + rel_end + delimiter.len()))
            }
            None => Some((slice[body_start..].to_string(), slice.len())),
        };
    }

    if tag_end < bytes.len() && (bytes[tag_end].is_ascii_alphabetic() || bytes[tag_end] == b'_') {
        tag_end += 1;
        while tag_end < bytes.len()
            && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
        {
            tag_end += 1;
        }
        if tag_end < bytes.len() && bytes[tag_end] == b'$' {
            let delimiter = &slice[..=tag_end];
            let body_start = tag_end + 1;
            return match slice[body_start..].find(delimiter) {
                Some(rel_end) => {
                    let content = slice[body_start..body_start + rel_end].to_string();
                    Some((content, body_start + rel_end + delimiter.len()))
                }
                None => Some((slice[body_start..].to_string(), slice.len())),
            };
        }
    }

    None
}
