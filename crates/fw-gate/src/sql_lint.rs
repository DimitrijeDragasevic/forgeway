//! PostgreSQL zero-downtime migration safety analyzer (`FW-SQL-001` .. `FW-SQL-005`).
//!
//! Lexes SQL statements while safely ignoring `--` line comments, nested `/* ... */`
//! block comments, `'...'` string literals, `"..."` quoted identifiers, and `$tag$...$tag$`
//! dollar-quoted blocks so embedded semicolons or keywords never cause false positives.

use std::path::{Path, PathBuf};

use fw_protocol::{RiskLevel, SqlLintFinding, SqlMigrationLintReport};

use crate::GateError;

#[derive(Debug, Clone, PartialEq, Eq)]
enum SqlToken {
    /// Unquoted SQL keyword or identifier, normalized to ASCII uppercase.
    Word(String),
    /// Double-quoted SQL identifier (`"..."`), never treated as a SQL keyword.
    QuotedIdent(String),
    /// Single-quoted (`'...'`) or dollar-quoted (`$$...$$`) string literal.
    StringLiteral(String),
    /// Numeric literal (`0`, `42`, `3.14`).
    NumberLiteral(String),
    /// Single punctuation character (`(`, `)`, `,`, `=`, `:`, `-`, etc.).
    Punct(char),
}

impl SqlToken {
    fn is_kw(&self, expected_upper: &str) -> bool {
        matches!(self, Self::Word(w) if w == expected_upper)
    }

    fn is_any_kw(&self, options: &[&str]) -> bool {
        matches!(self, Self::Word(w) if options.contains(&w.as_str()))
    }
}

const MAX_SAFE_LOCK_TIMEOUT_MS: u64 = 5_000;

/// Lints an ordered list of `(file_name, sql_source)` migration files.
pub fn lint_sql_migrations(files: &[(String, String)]) -> SqlMigrationLintReport {
    let mut findings = Vec::new();
    let mut total_statements = 0usize;

    for (file_name, content) in files {
        let statements = lex_statements(content);
        total_statements += statements.len();

        let mut session_lock_timeout = false;
        let mut local_lock_timeout = false;
        let mut first_unguarded_ddl_stmt: Option<usize> = None;

        for (stmt_idx, tokens) in statements.iter().enumerate() {
            if let Some(is_local) = sets_bounded_lock_timeout_scope(tokens) {
                if is_local {
                    local_lock_timeout = true;
                } else {
                    session_lock_timeout = true;
                }
            } else if resets_or_invalidates_lock_timeout(tokens) {
                session_lock_timeout = false;
                local_lock_timeout = false;
            } else if ends_transaction_scope(tokens) {
                local_lock_timeout = false;
            }

            if is_ddl_requiring_lock_timeout(tokens)
                && !(session_lock_timeout || local_lock_timeout)
                && first_unguarded_ddl_stmt.is_none()
            {
                first_unguarded_ddl_stmt = Some(stmt_idx);
            }

            lint_single_statement(file_name, stmt_idx, tokens, &mut findings);
        }

        if let Some(stmt_idx) = first_unguarded_ddl_stmt {
            findings.push(SqlLintFinding {
                file: file_name.clone(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-005".to_string(),
                severity: RiskLevel::Medium,
                message:
                    "DDL executed without a prior bounded SET [LOCAL] lock_timeout (1ms..=5000ms)"
                        .to_string(),
            });
        }
    }

    let risk_floor = findings
        .iter()
        .map(|f| f.severity)
        .max()
        .unwrap_or(RiskLevel::Low);

    let passed = !findings
        .iter()
        .any(|f| matches!(f.severity, RiskLevel::High | RiskLevel::Critical));

    SqlMigrationLintReport {
        files_checked: files.len(),
        statements_checked: total_statements,
        findings,
        risk_floor,
        passed,
    }
}

/// Reads all `.sql` files inside `dir` (recursively, sorted lexicographically
/// by relative path) and runs [`lint_sql_migrations`].
pub fn lint_migrations_dir(dir: &Path) -> Result<SqlMigrationLintReport, GateError> {
    let meta = std::fs::metadata(dir)?;
    if !meta.is_dir() {
        return Err(GateError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("migration path is not a directory: {}", dir.display()),
        )));
    }

    let mut sql_paths = Vec::new();
    collect_sql_files(dir, &mut sql_paths)?;
    sql_paths.sort();

    let mut files = Vec::with_capacity(sql_paths.len());
    for path in sql_paths {
        let rel_name = path
            .strip_prefix(dir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let content = std::fs::read_to_string(&path)?;
        files.push((rel_name, content));
    }

    Ok(lint_sql_migrations(&files))
}

fn collect_sql_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), std::io::Error> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_sql_files(&path, out)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
        {
            out.push(path);
        }
    }
    Ok(())
}

fn lint_single_statement(
    file_name: &str,
    stmt_idx: usize,
    tokens: &[SqlToken],
    findings: &mut Vec<SqlLintFinding>,
) {
    if tokens.is_empty() {
        return;
    }

    // FW-SQL-006: Anonymous PL/pgSQL DO blocks and dynamic EXECUTE bypass static DDL inspection.
    if tokens[0].is_kw("DO") {
        let has_dynamic_execute = tokens.iter().any(|tok| match tok {
            SqlToken::StringLiteral(body) => lex_statements(body)
                .iter()
                .any(|inner| inner.iter().any(|t| t.is_kw("EXECUTE"))),
            SqlToken::Word(w) => w == "EXECUTE",
            _ => false,
        });
        let msg = if has_dynamic_execute {
            "DO block with dynamic EXECUTE bypasses static zero-downtime DDL verification"
        } else {
            "Anonymous DO $$ ... $$ block executes arbitrary procedural SQL that can acquire blocking locks"
        };
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-006".to_string(),
            severity: RiskLevel::High,
            message: msg.to_string(),
        });
        return;
    }

    if tokens[0].is_kw("EXECUTE") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-006".to_string(),
            severity: RiskLevel::High,
            message: "Dynamic EXECUTE statement bypasses static zero-downtime DDL verification"
                .to_string(),
        });
        return;
    }

    // FW-SQL-001: CREATE [UNIQUE] INDEX, DROP INDEX, or REINDEX without CONCURRENTLY.
    if let Some(after_index_idx) = match_create_or_drop_index(tokens) {
        let has_concurrently = tokens
            .get(after_index_idx)
            .is_some_and(|t| t.is_kw("CONCURRENTLY"));
        if !has_concurrently {
            let verb = if tokens[0].is_kw("DROP") {
                "DROP INDEX"
            } else {
                "CREATE INDEX"
            };
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-001".to_string(),
                severity: RiskLevel::High,
                message: format!(
                    "{verb} without CONCURRENTLY acquires blocking table locks; use {verb} CONCURRENTLY"
                ),
            });
        }
    }

    if tokens[0].is_kw("REINDEX") && !tokens.iter().any(|t| t.is_kw("CONCURRENTLY")) {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-001".to_string(),
            severity: RiskLevel::High,
            message: "REINDEX without CONCURRENTLY acquires blocking table locks; use REINDEX ... CONCURRENTLY".to_string(),
        });
        return;
    }

    // FW-SQL-006: Blocking table rewrite / explicit lock statements (`VACUUM FULL`, `CLUSTER`, `LOCK TABLE`).
    if tokens[0].is_kw("VACUUM") && tokens.iter().any(|t| t.is_kw("FULL")) {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-006".to_string(),
            severity: RiskLevel::High,
            message: "VACUUM FULL rewrites the entire table under ACCESS EXCLUSIVE lock"
                .to_string(),
        });
        return;
    }

    if tokens[0].is_kw("CLUSTER") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-006".to_string(),
            severity: RiskLevel::High,
            message: "CLUSTER rewrites table storage under ACCESS EXCLUSIVE lock".to_string(),
        });
        return;
    }

    if tokens[0].is_kw("LOCK") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-006".to_string(),
            severity: RiskLevel::High,
            message: "Explicit LOCK TABLE blocks concurrent production traffic".to_string(),
        });
        return;
    }

    // FW-SQL-002: DROP TABLE / DROP SCHEMA / DROP DATABASE / TRUNCATE / MySQL RENAME TABLE.
    if tokens.len() >= 2 && tokens[0].is_kw("DROP") {
        if tokens[1].is_kw("TABLE") {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-002".to_string(),
                severity: RiskLevel::Critical,
                message: "DROP TABLE causes irreversible data loss and breaks running base code"
                    .to_string(),
            });
            return;
        }
        if tokens[1].is_kw("SCHEMA") {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-002".to_string(),
                severity: RiskLevel::Critical,
                message: "DROP SCHEMA causes irreversible data loss across all contained objects"
                    .to_string(),
            });
            return;
        }
        if tokens[1].is_kw("DATABASE") {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-002".to_string(),
                severity: RiskLevel::Critical,
                message: "DROP DATABASE destroys the entire database".to_string(),
            });
            return;
        }
    }

    if tokens.len() >= 2 && tokens[0].is_kw("RENAME") && tokens[1].is_kw("TABLE") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-002".to_string(),
            severity: RiskLevel::Critical,
            message: "RENAME TABLE immediately breaks running N-1 deployment readers".to_string(),
        });
        return;
    }

    if tokens[0].is_kw("TRUNCATE") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-002".to_string(),
            severity: RiskLevel::Critical,
            message: "TRUNCATE acquires ACCESS EXCLUSIVE lock and wipes table data".to_string(),
        });
        return;
    }

    // ALTER TABLE sub-actions (FW-SQL-002, FW-SQL-003, FW-SQL-004).
    if tokens.len() >= 3 && tokens[0].is_kw("ALTER") && tokens[1].is_kw("TABLE") {
        if let Some(actions_start) = find_alter_table_actions_start(tokens) {
            for action in split_top_level_commas(&tokens[actions_start..]) {
                lint_alter_table_action(file_name, stmt_idx, action, findings);
            }
        }
    }
}

fn match_create_or_drop_index(tokens: &[SqlToken]) -> Option<usize> {
    if tokens.len() >= 2 && tokens[0].is_kw("CREATE") {
        if tokens[1].is_kw("INDEX") {
            return Some(2);
        }
        if tokens.len() >= 3 && tokens[1].is_kw("UNIQUE") && tokens[2].is_kw("INDEX") {
            return Some(3);
        }
    }
    if tokens.len() >= 2 && tokens[0].is_kw("DROP") && tokens[1].is_kw("INDEX") {
        return Some(2);
    }
    None
}

fn is_ddl_requiring_lock_timeout(tokens: &[SqlToken]) -> bool {
    if tokens.len() >= 2 && tokens[0].is_kw("ALTER") && tokens[1].is_kw("TABLE") {
        return true;
    }
    if tokens.len() >= 2
        && tokens[0].is_kw("CREATE")
        && (tokens[1].is_kw("INDEX")
            || (tokens.len() >= 3 && tokens[1].is_kw("UNIQUE") && tokens[2].is_kw("INDEX")))
    {
        return true;
    }
    if tokens.len() >= 2 && tokens[0].is_kw("DROP") && tokens[1].is_kw("INDEX") {
        return true;
    }
    if tokens.len() >= 2 && tokens[0].is_kw("RENAME") && tokens[1].is_kw("TABLE") {
        return true;
    }
    false
}

fn sets_bounded_lock_timeout_scope(tokens: &[SqlToken]) -> Option<bool> {
    // Returns Some(true) for SET LOCAL lock_timeout, Some(false) for session SET lock_timeout,
    // strictly requiring a finite bounded duration within 1..=5000ms.
    if tokens.first().is_some_and(|t| t.is_kw("SET")) {
        let mut idx = 1;
        let mut is_local = false;
        if let Some(scope_tok) = tokens.get(idx) {
            if scope_tok.is_kw("LOCAL") {
                is_local = true;
                idx += 1;
            } else if scope_tok.is_kw("SESSION") {
                idx += 1;
            }
        }
        if tokens.get(idx).is_some_and(|t| t.is_kw("LOCK_TIMEOUT")) {
            idx += 1;
            if tokens
                .get(idx)
                .is_some_and(|t| matches!(t, SqlToken::Punct('=')) || t.is_kw("TO"))
            {
                idx += 1;
                if let Some(val_tok) = tokens.get(idx) {
                    if let Some(ms) = parse_bounded_lock_timeout_ms(val_tok) {
                        if (1..=MAX_SAFE_LOCK_TIMEOUT_MS).contains(&ms) {
                            return Some(is_local);
                        }
                    }
                }
            }
        }
    }
    None
}

fn resets_or_invalidates_lock_timeout(tokens: &[SqlToken]) -> bool {
    if tokens.first().is_some_and(|t| t.is_kw("RESET"))
        && tokens
            .get(1)
            .is_some_and(|t| t.is_any_kw(&["LOCK_TIMEOUT", "ALL"]))
    {
        return true;
    }
    if tokens.first().is_some_and(|t| t.is_kw("SET")) {
        let mut idx = 1;
        if tokens
            .get(idx)
            .is_some_and(|t| t.is_any_kw(&["LOCAL", "SESSION"]))
        {
            idx += 1;
        }
        if tokens.get(idx).is_some_and(|t| t.is_kw("LOCK_TIMEOUT")) {
            // Any SET lock_timeout that did NOT qualify as bounded 1..=5000ms invalidates the guard.
            return true;
        }
    }
    false
}

fn ends_transaction_scope(tokens: &[SqlToken]) -> bool {
    tokens
        .first()
        .is_some_and(|t| t.is_any_kw(&["COMMIT", "ROLLBACK", "END"]))
}

/// Parses a PostgreSQL `lock_timeout` literal into milliseconds, returning `Some(ms)` only when
/// the value is finite and strictly within `1..=5000` ms. Rejects `'0 ms'`, `'0min'`, `'999999s'`,
/// negative durations, `DEFAULT`, and unknown units.
fn parse_bounded_lock_timeout_ms(tok: &SqlToken) -> Option<u64> {
    match tok {
        SqlToken::NumberLiteral(n) => {
            let v = n.parse::<f64>().ok()?;
            if !v.is_finite() || v < 1.0 || v > MAX_SAFE_LOCK_TIMEOUT_MS as f64 {
                return None;
            }
            Some(v.round() as u64)
        }
        SqlToken::StringLiteral(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('+') {
                return None;
            }
            let num_end = trimmed
                .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                .unwrap_or(trimmed.len());
            if num_end == 0 {
                return None;
            }
            let num_str = &trimmed[..num_end];
            let unit_str = trimmed[num_end..].trim().to_ascii_lowercase();
            let val = num_str.parse::<f64>().ok()?;
            if !val.is_finite() || val <= 0.0 {
                return None;
            }
            let ms = match unit_str.as_str() {
                "" | "ms" => val,
                "us" => val / 1_000.0,
                "s" => val * 1_000.0,
                "min" => val * 60_000.0,
                "h" => val * 3_600_000.0,
                "d" => val * 86_400_000.0,
                _ => return None,
            };
            if !ms.is_finite() || ms < 1.0 || ms > MAX_SAFE_LOCK_TIMEOUT_MS as f64 {
                return None;
            }
            Some(ms.round() as u64)
        }
        _ => None,
    }
}

fn find_alter_table_actions_start(tokens: &[SqlToken]) -> Option<usize> {
    // ALTER TABLE [IF EXISTS] [ONLY] [schema.]table [*] <action...>
    let mut i = 2;
    if i + 1 < tokens.len() && tokens[i].is_kw("IF") && tokens[i + 1].is_kw("EXISTS") {
        i += 2;
    }
    if i < tokens.len() && tokens[i].is_kw("ONLY") {
        i += 1;
    }
    // Consume table name (possibly `schema . table`)
    if i >= tokens.len() {
        return None;
    }
    i += 1;
    while i + 1 < tokens.len() && matches!(tokens[i], SqlToken::Punct('.')) {
        i += 2;
    }
    if i < tokens.len() && matches!(tokens[i], SqlToken::Punct('*')) {
        i += 1;
    }
    if i < tokens.len() {
        Some(i)
    } else {
        None
    }
}

fn split_top_level_commas(tokens: &[SqlToken]) -> Vec<&[SqlToken]> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;

    for (idx, tok) in tokens.iter().enumerate() {
        match tok {
            SqlToken::Punct('(') => depth += 1,
            SqlToken::Punct(')') => depth = depth.saturating_sub(1),
            SqlToken::Punct(',') if depth == 0 => {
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

fn lint_alter_table_action(
    file_name: &str,
    stmt_idx: usize,
    action: &[SqlToken],
    findings: &mut Vec<SqlLintFinding>,
) {
    if action.is_empty() {
        return;
    }

    // 1. FW-SQL-002: DROP [COLUMN] [IF EXISTS] <col>
    if action[0].is_kw("DROP") {
        let is_constraint_drop = action.get(1).is_some_and(|t| {
            t.is_any_kw(&[
                "CONSTRAINT",
                "PRIMARY",
                "FOREIGN",
                "UNIQUE",
                "CHECK",
                "EXCLUDE",
            ])
        });
        if !is_constraint_drop {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-002".to_string(),
                severity: RiskLevel::Critical,
                message: "ALTER TABLE ... DROP COLUMN breaks base deployment queries during rolling deploys".to_string(),
            });
            return;
        }
    }

    // 1b. FW-SQL-002: RENAME [COLUMN] ... TO ... or RENAME TO ...
    if action[0].is_kw("RENAME") {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-002".to_string(),
            severity: RiskLevel::Critical,
            message: "ALTER TABLE ... RENAME immediately breaks running N-1 deployment queries"
                .to_string(),
        });
        return;
    }

    // 1c. MySQL MODIFY [COLUMN] / CHANGE [COLUMN]
    if action[0].is_any_kw(&["MODIFY", "CHANGE"]) {
        findings.push(SqlLintFinding {
            file: file_name.to_string(),
            statement_index: stmt_idx,
            rule_id: "FW-SQL-003".to_string(),
            severity: RiskLevel::High,
            message: "MySQL ALTER TABLE ... MODIFY/CHANGE COLUMN can lock and rebuild the table; use gh-ost online DDL".to_string(),
        });
        return;
    }

    // 2. FW-SQL-003 (Part A): ALTER [COLUMN] <col> [SET DATA] TYPE <new_type> OR SET NOT NULL
    if action[0].is_kw("ALTER") {
        let mut idx = 1;
        if action.get(idx).is_some_and(|t| t.is_kw("COLUMN")) {
            idx += 1;
        }
        // Skip column identifier
        idx += 1;
        if idx + 2 < action.len()
            && action[idx].is_kw("SET")
            && action[idx + 1].is_kw("NOT")
            && action[idx + 2].is_kw("NULL")
        {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-003".to_string(),
                severity: RiskLevel::High,
                message: "ALTER COLUMN ... SET NOT NULL acquires ACCESS EXCLUSIVE lock to scan all rows unless backed by a pre-validated CHECK constraint".to_string(),
            });
            return;
        }
        if idx + 1 < action.len() && action[idx].is_kw("SET") && action[idx + 1].is_kw("DATA") {
            idx += 2;
        }
        if action.get(idx).is_some_and(|t| t.is_kw("TYPE")) {
            findings.push(SqlLintFinding {
                file: file_name.to_string(),
                statement_index: stmt_idx,
                rule_id: "FW-SQL-003".to_string(),
                severity: RiskLevel::High,
                message: "ALTER COLUMN ... TYPE triggers a full table rewrite under ACCESS EXCLUSIVE lock".to_string(),
            });
            return;
        }
    }

    // 3. ADD actions: either table constraint (FW-SQL-004) or column addition (FW-SQL-003 Part B).
    if action[0].is_kw("ADD") {
        let is_table_constraint = action.get(1).is_some_and(|t| {
            t.is_any_kw(&[
                "CONSTRAINT",
                "PRIMARY",
                "FOREIGN",
                "UNIQUE",
                "CHECK",
                "EXCLUDE",
            ])
        });

        if is_table_constraint {
            // FW-SQL-004: ADD [CONSTRAINT <name>] FOREIGN KEY ... without NOT VALID
            if contains_kw_pair(action, "FOREIGN", "KEY")
                && !contains_kw_pair(action, "NOT", "VALID")
            {
                findings.push(SqlLintFinding {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "FW-SQL-004".to_string(),
                    severity: RiskLevel::Medium,
                    message: "ADD CONSTRAINT ... FOREIGN KEY without NOT VALID blocks writes during full table validation scan".to_string(),
                });
            } else if action.iter().any(|t| t.is_kw("CHECK"))
                && !contains_kw_pair(action, "NOT", "VALID")
            {
                findings.push(SqlLintFinding {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "FW-SQL-004".to_string(),
                    severity: RiskLevel::High,
                    message: "ADD CONSTRAINT ... CHECK without NOT VALID scans the entire table under ACCESS EXCLUSIVE lock".to_string(),
                });
            } else if (action.iter().any(|t| t.is_kw("UNIQUE"))
                || contains_kw_pair(action, "PRIMARY", "KEY"))
                && !contains_kw_pair(action, "USING", "INDEX")
            {
                findings.push(SqlLintFinding {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "FW-SQL-004".to_string(),
                    severity: RiskLevel::High,
                    message: "ADD CONSTRAINT ... UNIQUE/PRIMARY KEY without USING INDEX builds an index under ACCESS EXCLUSIVE lock".to_string(),
                });
            }
        } else {
            // FW-SQL-003 (Part B): ADD [COLUMN] ... NOT NULL without a constant DEFAULT
            if contains_kw_pair(action, "NOT", "NULL") && !has_constant_default(action) {
                findings.push(SqlLintFinding {
                    file: file_name.to_string(),
                    statement_index: stmt_idx,
                    rule_id: "FW-SQL-003".to_string(),
                    severity: RiskLevel::High,
                    message: "ADD COLUMN ... NOT NULL without a constant DEFAULT fails on existing rows or forces a table rewrite".to_string(),
                });
            }
        }
    }
}

fn contains_kw_pair(tokens: &[SqlToken], first: &str, second: &str) -> bool {
    tokens
        .windows(2)
        .any(|w| w[0].is_kw(first) && w[1].is_kw(second))
}

fn has_constant_default(action: &[SqlToken]) -> bool {
    let Some(default_pos) = action.iter().position(|t| t.is_kw("DEFAULT")) else {
        return false;
    };
    let rest = &action[default_pos + 1..];
    if rest.is_empty() {
        return false;
    }

    // Collect the DEFAULT expression tokens up to the next column-level constraint keyword at depth 0.
    let mut expr = Vec::new();
    let mut depth = 0usize;
    for tok in rest {
        match tok {
            SqlToken::Punct('(') => {
                depth += 1;
                expr.push(tok);
            }
            SqlToken::Punct(')') => {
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
                // Special case: `DEFAULT NULL` starts directly with `NULL`, meaning expr is empty -> false.
                break;
            }
            _ => expr.push(tok),
        }
    }

    is_constant_default_expr(&expr)
}

fn is_constant_default_expr(expr: &[&SqlToken]) -> bool {
    if expr.is_empty() {
        return false;
    }

    // Strip optional outer parentheses, e.g. `DEFAULT ('active')` or `DEFAULT (0)`.
    let mut slice = expr;
    while slice.len() >= 2
        && matches!(slice.first(), Some(SqlToken::Punct('(')))
        && matches!(slice.last(), Some(SqlToken::Punct(')')))
        && outer_parens_wrap_entire_slice(slice)
    {
        slice = &slice[1..slice.len() - 1];
    }

    if slice.is_empty() {
        return false;
    }

    let mut idx = 0;
    // Optional unary sign `+` / `-` before a numeric literal.
    if matches!(slice[idx], SqlToken::Punct('-' | '+')) {
        idx += 1;
        if !matches!(slice.get(idx), Some(SqlToken::NumberLiteral(_))) {
            return false;
        }
        idx += 1;
    } else {
        match slice[idx] {
            SqlToken::StringLiteral(_) | SqlToken::NumberLiteral(_) => {
                idx += 1;
            }
            SqlToken::Word(w) if w == "TRUE" || w == "FALSE" => {
                idx += 1;
            }
            _ => return false,
        }
    }

    // Allow optional PostgreSQL `::type_name[(n)]` cast suffix on constant literals.
    if idx < slice.len() {
        if idx + 2 <= slice.len()
            && matches!(slice[idx], SqlToken::Punct(':'))
            && matches!(slice[idx + 1], SqlToken::Punct(':'))
        {
            // Ensure no function call exists inside the cast target; only type words, dots, brackets, or numeric type modifiers.
            let cast_tokens = &slice[idx + 2..];
            if cast_tokens.is_empty() {
                return false;
            }
            return cast_tokens.iter().all(|t| {
                matches!(
                    t,
                    SqlToken::Word(_)
                        | SqlToken::NumberLiteral(_)
                        | SqlToken::Punct('.' | '(' | ')' | ',' | '[' | ']')
                )
            });
        }
        return false;
    }

    true
}

fn outer_parens_wrap_entire_slice(slice: &[&SqlToken]) -> bool {
    let mut depth = 0usize;
    for (i, tok) in slice.iter().enumerate() {
        match tok {
            SqlToken::Punct('(') => depth += 1,
            SqlToken::Punct(')') => {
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

/// Lexes a complete SQL file into semicolon-delimited statements, ignoring
/// comments and preserving string/identifier boundaries.
fn lex_statements(sql: &str) -> Vec<Vec<SqlToken>> {
    let bytes = sql.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut statements = Vec::new();
    let mut current = Vec::new();

    while i < len {
        let b = bytes[i];

        // 1. Whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // 2. Single-line comment `-- ... \n`
        if b == b'-' && i + 1 < len && bytes[i + 1] == b'-' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // 3. Nested block comment `/* ... */`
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

        // 4. Statement terminator `;`
        if b == b';' {
            if !current.is_empty() {
                statements.push(std::mem::take(&mut current));
            }
            i += 1;
            continue;
        }

        // 5. Escape string `E'...'` / `e'...'` or standard single-quoted string `'...'`
        if (b == b'E' || b == b'e') && i + 1 < len && bytes[i + 1] == b'\'' {
            let (lit, next_i) = consume_single_quoted(&sql[i + 1..], true);
            current.push(SqlToken::StringLiteral(lit));
            i = i + 1 + next_i;
            continue;
        }
        if b == b'\'' {
            let (lit, next_i) = consume_single_quoted(&sql[i..], false);
            current.push(SqlToken::StringLiteral(lit));
            i += next_i;
            continue;
        }

        // 6. Double-quoted identifier `"..."`
        if b == b'"' {
            let (ident, next_i) = consume_double_quoted(&sql[i..]);
            current.push(SqlToken::QuotedIdent(ident));
            i += next_i;
            continue;
        }

        // 7. Dollar-quoted string `$$...$$` or `$tag$...$tag$`
        if b == b'$' {
            if let Some((lit, consumed)) = try_consume_dollar_quoted(&sql[i..]) {
                current.push(SqlToken::StringLiteral(lit));
                i += consumed;
                continue;
            }
        }

        // 8. Numeric literal
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                i += 1;
            }
            current.push(SqlToken::NumberLiteral(sql[start..i].to_string()));
            continue;
        }

        // 9. Unquoted keyword / identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            current.push(SqlToken::Word(sql[start..i].to_ascii_uppercase()));
            continue;
        }

        // 10. Punctuation (advance by full UTF-8 char to remain char-boundary safe)
        let ch = sql[i..].chars().next().unwrap_or(' ');
        current.push(SqlToken::Punct(ch));
        i += ch.len_utf8();
    }

    if !current.is_empty() {
        statements.push(current);
    }

    statements
}

fn consume_single_quoted(slice: &str, allow_backslash_escape: bool) -> (String, usize) {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 1usize; // skip opening `'`
    let mut out = String::new();

    while i < len {
        if allow_backslash_escape && bytes[i] == b'\\' && i + 1 < len {
            let next_ch = slice[i + 1..].chars().next().unwrap_or(' ');
            out.push(next_ch);
            i += 1 + next_ch.len_utf8();
            continue;
        }
        if bytes[i] == b'\'' {
            if i + 1 < len && bytes[i + 1] == b'\'' {
                out.push('\'');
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

fn consume_double_quoted(slice: &str) -> (String, usize) {
    let bytes = slice.as_bytes();
    let len = bytes.len();
    let mut i = 1usize; // skip opening `"`
    let mut out = String::new();

    while i < len {
        if bytes[i] == b'"' {
            if i + 1 < len && bytes[i + 1] == b'"' {
                out.push('"');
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

fn try_consume_dollar_quoted(slice: &str) -> Option<(String, usize)> {
    let bytes = slice.as_bytes();
    if bytes.first().copied() != Some(b'$') {
        return None;
    }

    let mut tag_end = 1usize;
    if tag_end < bytes.len() && bytes[tag_end] == b'$' {
        // `$$` empty tag
        tag_end += 1;
    } else if tag_end < bytes.len()
        && (bytes[tag_end].is_ascii_alphabetic() || bytes[tag_end] == b'_')
    {
        tag_end += 1;
        while tag_end < bytes.len()
            && (bytes[tag_end].is_ascii_alphanumeric() || bytes[tag_end] == b'_')
        {
            tag_end += 1;
        }
        if tag_end >= bytes.len() || bytes[tag_end] != b'$' {
            return None;
        }
        tag_end += 1;
    } else {
        return None;
    }

    let tag = &slice[..tag_end];
    let body_slice = &slice[tag_end..];
    if let Some(rel_close) = body_slice.find(tag) {
        let content = body_slice[..rel_close].to_string();
        let consumed = tag_end + rel_close + tag.len();
        Some((content, consumed))
    } else {
        Some((body_slice.to_string(), slice.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;
    use rand::RngCore;

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new() -> Self {
            let mut rnd = [0u8; 8];
            OsRng.fill_bytes(&mut rnd);
            let dir = std::env::temp_dir().join(format!("fw-gate-sql-test-{}", hex::encode(rnd)));
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn clean_zero_downtime_migration_passes_with_low_risk() {
        let sql = r#"
            -- Acquire fast lock; never stall active checkout queries;
            SET LOCAL lock_timeout = '2s';
            /* Multi-statement comment; DROP TABLE fake_table; */
            CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_orders_customer_id ON orders (customer_id);
            ALTER TABLE orders ADD COLUMN IF NOT EXISTS currency TEXT NOT NULL DEFAULT 'USD';
            ALTER TABLE orders ADD CONSTRAINT fk_orders_customer FOREIGN KEY (customer_id) REFERENCES customers (id) NOT VALID;
            ALTER TABLE orders ALTER COLUMN legacy_note DROP NOT NULL;
            INSERT INTO migration_notes (note) VALUES ('DROP TABLE orders; CREATE INDEX bad ON orders(id);');
        "#;

        let report = lint_sql_migrations(&[("001_safe.sql".to_string(), sql.to_string())]);
        assert_eq!(report.files_checked, 1);
        assert_eq!(report.statements_checked, 6);
        assert!(
            report.findings.is_empty(),
            "unexpected findings: {:?}",
            report.findings
        );
        assert_eq!(report.risk_floor, RiskLevel::Low);
        assert!(report.passed);
    }

    #[test]
    fn detects_all_five_zero_downtime_rules() {
        let sql = r#"
            CREATE UNIQUE INDEX idx_users_email ON users (email);
            ALTER TABLE users DROP COLUMN old_phone;
            ALTER TABLE users ALTER COLUMN age TYPE BIGINT;
            ALTER TABLE users ADD COLUMN tenant_id BIGINT NOT NULL;
            ALTER TABLE users ADD CONSTRAINT fk_tenant FOREIGN KEY (tenant_id) REFERENCES tenants (id);
        "#;

        let report = lint_sql_migrations(&[("002_unsafe.sql".to_string(), sql.to_string())]);
        assert_eq!(report.statements_checked, 5);
        assert!(!report.passed);
        assert_eq!(report.risk_floor, RiskLevel::Critical);

        let rules: Vec<&str> = report.findings.iter().map(|f| f.rule_id.as_str()).collect();
        assert!(rules.contains(&"FW-SQL-001"));
        assert!(rules.contains(&"FW-SQL-002"));
        assert_eq!(
            report
                .findings
                .iter()
                .filter(|f| f.rule_id == "FW-SQL-003")
                .count(),
            2
        );
        assert!(rules.contains(&"FW-SQL-004"));
        assert!(rules.contains(&"FW-SQL-005"));
    }

    #[test]
    fn flags_volatile_default_and_missing_lock_timeout_medium_passes() {
        let medium_only = r#"
            CREATE INDEX CONCURRENTLY idx_events_ts ON events (created_at);
        "#;
        let report =
            lint_sql_migrations(&[("003_no_timeout.sql".to_string(), medium_only.to_string())]);
        assert!(report.passed, "Medium-only findings should still pass");
        assert_eq!(report.risk_floor, RiskLevel::Medium);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].rule_id, "FW-SQL-005");

        let volatile_default = r#"
            SET lock_timeout = '1500ms';
            ALTER TABLE api_keys ADD COLUMN secret_id UUID NOT NULL DEFAULT gen_random_uuid();
        "#;
        let report2 =
            lint_sql_migrations(&[("004_volatile.sql".to_string(), volatile_default.to_string())]);
        assert!(!report2.passed);
        assert_eq!(report2.risk_floor, RiskLevel::High);
        assert_eq!(report2.findings[0].rule_id, "FW-SQL-003");
    }

    #[test]
    fn lints_directory_in_sorted_order() {
        let guard = TempDirGuard::new();
        std::fs::write(
            guard.0.join("002_drop.sql"),
            "SET lock_timeout = '2s'; DROP INDEX idx_old;",
        )
        .unwrap();
        std::fs::write(
            guard.0.join("001_init.sql"),
            "SET lock_timeout = '2s'; CREATE INDEX CONCURRENTLY idx_ok ON t (a);",
        )
        .unwrap();
        std::fs::write(guard.0.join("README.md"), "DROP TABLE ignored;").unwrap();

        let report = lint_migrations_dir(&guard.0).expect("lint dir");
        assert_eq!(report.files_checked, 2);
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].file, "002_drop.sql");
        assert_eq!(report.findings[0].rule_id, "FW-SQL-001");
        assert!(!report.passed);
    }
}
