//! Declarative CEL-subset policy engine and WebAssembly extension manifest / binary verifier.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::DriftError;
use mf_protocol::{sha256_hex, RiskLevel};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Strict allowlist of safe, read-only capabilities permitted in sandboxed
/// Makefast WebAssembly extensions (`product-plan.md §3.3, §3.7`).
/// Any capability outside this allowlist is rejected fail-closed.
pub const ALLOWED_WASM_CAPABILITIES: &[&str] = &[
    "read_proof_bundle",
    "proof_bundle_read",
    "emit_findings",
    "policy_eval",
    "cloud_read",
    "read_inventory",
    "read_iac_plan",
];

/// Retained list of ambient host/cloud capabilities explicitly prohibited in
/// sandboxed Makefast WebAssembly extensions. Enforcement now uses the strict
/// [`ALLOWED_WASM_CAPABILITIES`] allowlist.
pub const FORBIDDEN_WASM_CAPABILITIES: &[&str] = &[
    "host_network",
    "ambient_network",
    "raw_socket",
    "cloud_write",
    "cluster_write",
    "host_fs",
    "host_fs_write",
    "host_filesystem",
    "host_exec",
    "process_spawn",
    "host_env",
    "*",
    "all",
];

/// WebAssembly binary magic header (`\0asm`).
pub const WASM_MAGIC_BYTES: [u8; 4] = [0x00, 0x61, 0x73, 0x6d];

/// A single declarative CEL-subset policy rule evaluated against a JSON document
/// (such as a serialized [`mf_protocol::ProofBundleInput`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyRule {
    pub id: String,
    pub description: String,
    pub expression: String,
    pub severity: RiskLevel,
}

/// Recorded violation when a [`PolicyRule`] evaluates to `false`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyViolation {
    pub rule_id: String,
    pub severity: RiskLevel,
    pub description: String,
}

/// Aggregated policy evaluation report across a set of [`PolicyRule`] checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEvalReport {
    pub rules_checked: usize,
    pub passed: bool,
    pub max_severity: RiskLevel,
    pub violations: Vec<PolicyViolation>,
}

/// Manifest describing an OCI-distributed WebAssembly check/adapter extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmExtensionManifest {
    pub name: String,
    pub oci_ref: String,
    pub wasm_sha256: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Evaluates all [`PolicyRule`] invariants against `doc`.
///
/// Each rule's `expression` is a boolean invariant (`true` = compliant, `false` = violation).
pub fn evaluate_policies(
    rules: &[PolicyRule],
    doc: &Value,
) -> Result<PolicyEvalReport, DriftError> {
    let mut violations = Vec::new();
    for rule in rules {
        let ok = evaluate_cel_expression(&rule.expression, doc)?;
        if !ok {
            violations.push(PolicyViolation {
                rule_id: rule.id.clone(),
                severity: rule.severity,
                description: rule.description.clone(),
            });
        }
    }

    let max_severity = violations
        .iter()
        .map(|v| v.severity)
        .max()
        .unwrap_or(RiskLevel::Low);

    Ok(PolicyEvalReport {
        rules_checked: rules.len(),
        passed: violations.is_empty(),
        max_severity,
        violations,
    })
}

/// Evaluates a single CEL-subset boolean expression against `doc`.
///
/// Supported CEL subset:
/// - Dotted field paths (`iac.actions.delete`, `tri_fork.breaking_deltas`), `has(a.b)`,
/// - Array & map indexing (`items[0]`, `labels["env"]`),
/// - `.size()` (and `size(x)`), `.contains(...)`, `.startsWith(...)`, `.endsWith(...)`,
///   `.matches(...)`, `.all(x, pred)`, `.exists(x, pred)`,
/// - List/map membership `in` (`cloud in ["aws", "gcp"]`),
/// - Arithmetic (`+`, `-`, `*`, `/`, `%`) and comparisons (`==`, `!=`, `<`, `<=`, `>`, `>=`),
/// - Short-circuit boolean operators (`&&`, `||`, `!`) and ternary `cond ? a : b`.
pub fn evaluate_cel_expression(expr: &str, doc: &Value) -> Result<bool, DriftError> {
    let tokens = tokenize_cel(expr)?;
    if tokens.is_empty() {
        return Err(DriftError::PolicySyntax(
            "policy expression must not be empty".to_string(),
        ));
    }
    let mut parser = CelParser::new(&tokens);
    let ast = parser.parse_expr()?;
    if let Some(tok) = parser.peek() {
        return Err(DriftError::PolicySyntax(format!(
            "unexpected trailing token `{tok:?}` in CEL expression"
        )));
    }

    let root = CelValue::from_json(doc);
    let mut bindings: Vec<(String, CelValue)> = Vec::new();
    let mut budget = CelEvalBudget::new(MAX_CEL_EVAL_STEPS);
    match eval_ast(&ast, &root, &mut bindings, &mut budget)? {
        CelValue::Bool(b) => Ok(b),
        other => Err(DriftError::PolicyEval(format!(
            "CEL policy expression must evaluate to bool, got {}",
            other.type_name()
        ))),
    }
}

/// Verifies a WebAssembly extension binary against its [`WasmExtensionManifest`]:
/// 1. Non-empty extension `name` and `oci_ref`,
/// 2. Enforces the strict [`ALLOWED_WASM_CAPABILITIES`] allowlist (rejecting any unknown or ambient capability),
/// 3. Verifies the `\0asm` (`[0x00, 0x61, 0x73, 0x6d]`) WebAssembly binary magic header,
/// 4. Verifies exact SHA-256 digest match against `manifest.wasm_sha256`.
pub fn verify_wasm_extension_bytes(
    manifest: &WasmExtensionManifest,
    wasm_bytes: &[u8],
) -> Result<(), DriftError> {
    let ext_name = manifest.name.trim();
    if ext_name.is_empty() {
        return Err(DriftError::WasmVerificationFailed {
            extension: "<unnamed>".to_string(),
            reason: "manifest `name` must not be empty".to_string(),
        });
    }
    if manifest.oci_ref.trim().is_empty() {
        return Err(DriftError::WasmVerificationFailed {
            extension: ext_name.to_string(),
            reason: "manifest `oci_ref` must not be empty".to_string(),
        });
    }

    for raw_cap in &manifest.capabilities {
        let cap = raw_cap.trim();
        if cap.is_empty() {
            return Err(DriftError::WasmVerificationFailed {
                extension: ext_name.to_string(),
                reason: "manifest contains an empty capability entry".to_string(),
            });
        }
        if !ALLOWED_WASM_CAPABILITIES.contains(&cap) {
            return Err(DriftError::WasmVerificationFailed {
                extension: ext_name.to_string(),
                reason: format!(
                    "capability `{cap}` is not in the read-only Wasm extension allowlist"
                ),
            });
        }
    }

    if wasm_bytes.len() < 4 || wasm_bytes[..4] != WASM_MAGIC_BYTES {
        return Err(DriftError::WasmVerificationFailed {
            extension: ext_name.to_string(),
            reason: "invalid WebAssembly magic header (expected `\\0asm` [0x00, 0x61, 0x73, 0x6d])"
                .to_string(),
        });
    }

    let expected_hex = manifest
        .wasm_sha256
        .trim()
        .strip_prefix("sha256:")
        .unwrap_or_else(|| manifest.wasm_sha256.trim());

    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DriftError::WasmVerificationFailed {
            extension: ext_name.to_string(),
            reason: format!(
                "manifest `wasm_sha256` `{}` is not a valid 64-character hex SHA-256 digest",
                manifest.wasm_sha256
            ),
        });
    }

    let computed_hex = sha256_hex(wasm_bytes);
    let expected_lower = expected_hex.to_ascii_lowercase();
    let diff = computed_hex
        .bytes()
        .zip(expected_lower.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff != 0 {
        return Err(DriftError::WasmVerificationFailed {
            extension: ext_name.to_string(),
            reason: format!(
                "SHA-256 digest mismatch: expected `{expected_lower}`, computed `{computed_hex}`"
            ),
        });
    }

    Ok(())
}

// ===========================================================================
// CEL-Subset Lexer
// ===========================================================================

#[derive(Debug, Clone, PartialEq)]
enum CelToken {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Null,
    Dot,
    Comma,
    Colon,
    Question,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    EqEq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    In,
}

fn tokenize_cel(src: &str) -> Result<Vec<CelToken>, DriftError> {
    let chars: Vec<char> = src.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // `//` line comments in multi-line CEL policies
        if ch == '/' && chars.get(i + 1) == Some(&'/') {
            i += 2;
            while i < len && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        // String literal `"..."` or `'...'`
        if ch == '"' || ch == '\'' {
            let quote = ch;
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < len {
                let c = chars[i];
                if c == '\\' {
                    i += 1;
                    if i >= len {
                        return Err(DriftError::PolicySyntax(
                            "unterminated escape sequence in string literal".to_string(),
                        ));
                    }
                    match chars[i] {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        '\'' => s.push('\''),
                        other => {
                            s.push('\\');
                            s.push(other);
                        }
                    }
                    i += 1;
                    continue;
                }
                if c == quote {
                    closed = true;
                    i += 1;
                    break;
                }
                s.push(c);
                i += 1;
            }
            if !closed {
                return Err(DriftError::PolicySyntax(
                    "unterminated string literal in CEL expression".to_string(),
                ));
            }
            tokens.push(CelToken::Str(s));
            continue;
        }

        // Numbers (`i64` or `f64`)
        if ch.is_ascii_digit() {
            let start = i;
            let mut is_float = false;
            while i < len && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < len && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                is_float = true;
                i += 1;
                while i < len && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let raw_num: String = chars[start..i].iter().collect();
            if is_float {
                let f: f64 = raw_num.parse().map_err(|e| {
                    DriftError::PolicySyntax(format!("invalid float literal `{raw_num}`: {e}"))
                })?;
                tokens.push(CelToken::Float(f));
            } else {
                let n: i64 = raw_num.parse().map_err(|e| {
                    DriftError::PolicySyntax(format!("invalid integer literal `{raw_num}`: {e}"))
                })?;
                tokens.push(CelToken::Int(n));
            }
            continue;
        }

        // Identifiers and keywords
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let ident: String = chars[start..i].iter().collect();
            let tok = match ident.as_str() {
                "true" => CelToken::Bool(true),
                "false" => CelToken::Bool(false),
                "null" => CelToken::Null,
                "in" => CelToken::In,
                _ => CelToken::Ident(ident),
            };
            tokens.push(tok);
            continue;
        }

        // Two-character operators
        if i + 1 < len {
            let pair = (ch, chars[i + 1]);
            let two_tok = match pair {
                ('=', '=') => Some(CelToken::EqEq),
                ('!', '=') => Some(CelToken::NotEq),
                ('<', '=') => Some(CelToken::LtEq),
                ('>', '=') => Some(CelToken::GtEq),
                ('&', '&') => Some(CelToken::AndAnd),
                ('|', '|') => Some(CelToken::OrOr),
                _ => None,
            };
            if let Some(t) = two_tok {
                tokens.push(t);
                i += 2;
                continue;
            }
        }

        // Single-character operators and delimiters
        let single_tok = match ch {
            '.' => CelToken::Dot,
            ',' => CelToken::Comma,
            ':' => CelToken::Colon,
            '?' => CelToken::Question,
            '(' => CelToken::LParen,
            ')' => CelToken::RParen,
            '[' => CelToken::LBracket,
            ']' => CelToken::RBracket,
            '{' => CelToken::LBrace,
            '}' => CelToken::RBrace,
            '+' => CelToken::Plus,
            '-' => CelToken::Minus,
            '*' => CelToken::Star,
            '/' => CelToken::Slash,
            '%' => CelToken::Percent,
            '!' => CelToken::Bang,
            '<' => CelToken::Lt,
            '>' => CelToken::Gt,
            other => {
                return Err(DriftError::PolicySyntax(format!(
                    "unexpected character `{other}` at offset {i}"
                )));
            }
        };
        tokens.push(single_tok);
        i += 1;
    }

    Ok(tokens)
}

// ===========================================================================
// CEL-Subset AST & Recursive-Descent Parser
// ===========================================================================

#[derive(Debug, Clone)]
enum CelExpr {
    Literal(CelValue),
    Ident(String),
    List(Vec<CelExpr>),
    Map(Vec<(CelExpr, CelExpr)>),
    Field {
        target: Box<CelExpr>,
        field: String,
    },
    Index {
        target: Box<CelExpr>,
        index: Box<CelExpr>,
    },
    Has(Box<CelExpr>),
    Size(Box<CelExpr>),
    MethodCall {
        target: Box<CelExpr>,
        method: String,
        args: Vec<CelExpr>,
    },
    Comprehension {
        target: Box<CelExpr>,
        var_name: String,
        predicate: Box<CelExpr>,
        all: bool,
    },
    UnaryNot(Box<CelExpr>),
    UnaryNeg(Box<CelExpr>),
    Binary {
        op: BinOp,
        lhs: Box<CelExpr>,
        rhs: Box<CelExpr>,
    },
    Ternary {
        cond: Box<CelExpr>,
        then_branch: Box<CelExpr>,
        else_branch: Box<CelExpr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    In,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

const MAX_CEL_NESTING_DEPTH: usize = 64;

struct CelParser<'a> {
    tokens: &'a [CelToken],
    pos: usize,
    depth: usize,
}

impl<'a> CelParser<'a> {
    fn new(tokens: &'a [CelToken]) -> Self {
        Self {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<&'a CelToken> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<&'a CelToken> {
        let tok = self.tokens.get(self.pos)?;
        self.pos += 1;
        Some(tok)
    }

    fn expect(&mut self, expected: &CelToken) -> Result<(), DriftError> {
        match self.next() {
            Some(tok) if tok == expected => Ok(()),
            Some(other) => Err(DriftError::PolicySyntax(format!(
                "expected `{expected:?}`, found `{other:?}`"
            ))),
            None => Err(DriftError::PolicySyntax(format!(
                "unexpected end of expression (expected `{expected:?}`)"
            ))),
        }
    }

    fn parse_expr(&mut self) -> Result<CelExpr, DriftError> {
        if self.depth >= MAX_CEL_NESTING_DEPTH {
            return Err(DriftError::PolicySyntax(
                "CEL expression exceeded maximum nesting depth".to_string(),
            ));
        }
        self.depth += 1;
        let res = self.parse_ternary();
        self.depth -= 1;
        res
    }

    fn parse_ternary(&mut self) -> Result<CelExpr, DriftError> {
        let cond = self.parse_or()?;
        if self.peek() == Some(&CelToken::Question) {
            self.next();
            let then_branch = self.parse_expr()?;
            self.expect(&CelToken::Colon)?;
            // Recurse through `parse_expr` so right-nested ternaries enforce `MAX_CEL_NESTING_DEPTH`.
            let else_branch = self.parse_expr()?;
            return Ok(CelExpr::Ternary {
                cond: Box::new(cond),
                then_branch: Box::new(then_branch),
                else_branch: Box::new(else_branch),
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<CelExpr, DriftError> {
        let mut lhs = self.parse_and()?;
        while self.peek() == Some(&CelToken::OrOr) {
            self.next();
            let rhs = self.parse_and()?;
            lhs = CelExpr::Binary {
                op: BinOp::Or,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<CelExpr, DriftError> {
        let mut lhs = self.parse_relation()?;
        while self.peek() == Some(&CelToken::AndAnd) {
            self.next();
            let rhs = self.parse_relation()?;
            lhs = CelExpr::Binary {
                op: BinOp::And,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_relation(&mut self) -> Result<CelExpr, DriftError> {
        let lhs = self.parse_additive()?;
        let op = match self.peek() {
            Some(CelToken::EqEq) => Some(BinOp::Eq),
            Some(CelToken::NotEq) => Some(BinOp::NotEq),
            Some(CelToken::Lt) => Some(BinOp::Lt),
            Some(CelToken::LtEq) => Some(BinOp::LtEq),
            Some(CelToken::Gt) => Some(BinOp::Gt),
            Some(CelToken::GtEq) => Some(BinOp::GtEq),
            Some(CelToken::In) => Some(BinOp::In),
            _ => None,
        };
        if let Some(bin_op) = op {
            self.next();
            let rhs = self.parse_additive()?;
            return Ok(CelExpr::Binary {
                op: bin_op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            });
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<CelExpr, DriftError> {
        let mut lhs = self.parse_multiplicative()?;
        loop {
            let op = match self.peek() {
                Some(CelToken::Plus) => Some(BinOp::Add),
                Some(CelToken::Minus) => Some(BinOp::Sub),
                _ => None,
            };
            let Some(bin_op) = op else { break };
            self.next();
            let rhs = self.parse_multiplicative()?;
            lhs = CelExpr::Binary {
                op: bin_op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_multiplicative(&mut self) -> Result<CelExpr, DriftError> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(CelToken::Star) => Some(BinOp::Mul),
                Some(CelToken::Slash) => Some(BinOp::Div),
                Some(CelToken::Percent) => Some(BinOp::Rem),
                _ => None,
            };
            let Some(bin_op) = op else { break };
            self.next();
            let rhs = self.parse_unary()?;
            lhs = CelExpr::Binary {
                op: bin_op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<CelExpr, DriftError> {
        match self.peek() {
            Some(CelToken::Bang) => {
                if self.depth >= MAX_CEL_NESTING_DEPTH {
                    return Err(DriftError::PolicySyntax(
                        "CEL expression exceeded maximum nesting depth".to_string(),
                    ));
                }
                self.next();
                self.depth += 1;
                let res = self.parse_unary();
                self.depth -= 1;
                Ok(CelExpr::UnaryNot(Box::new(res?)))
            }
            Some(CelToken::Minus) => {
                if self.depth >= MAX_CEL_NESTING_DEPTH {
                    return Err(DriftError::PolicySyntax(
                        "CEL expression exceeded maximum nesting depth".to_string(),
                    ));
                }
                self.next();
                self.depth += 1;
                let res = self.parse_unary();
                self.depth -= 1;
                Ok(CelExpr::UnaryNeg(Box::new(res?)))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<CelExpr, DriftError> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(CelToken::Dot) => {
                    self.next();
                    let Some(CelToken::Ident(name)) = self.next().cloned() else {
                        return Err(DriftError::PolicySyntax(
                            "expected identifier after `.`".to_string(),
                        ));
                    };
                    if self.peek() == Some(&CelToken::LParen) {
                        self.next(); // consume `(`
                        if name == "all" || name == "exists" {
                            let Some(CelToken::Ident(var_name)) = self.next().cloned() else {
                                return Err(DriftError::PolicySyntax(format!(
                                    "`{name}(...)` requires loop variable identifier as first argument"
                                )));
                            };
                            self.expect(&CelToken::Comma)?;
                            let predicate = self.parse_expr()?;
                            self.expect(&CelToken::RParen)?;
                            expr = CelExpr::Comprehension {
                                target: Box::new(expr),
                                var_name,
                                predicate: Box::new(predicate),
                                all: name == "all",
                            };
                        } else {
                            let args = self.parse_arg_list()?;
                            expr = CelExpr::MethodCall {
                                target: Box::new(expr),
                                method: name,
                                args,
                            };
                        }
                    } else {
                        expr = CelExpr::Field {
                            target: Box::new(expr),
                            field: name,
                        };
                    }
                }
                Some(CelToken::LBracket) => {
                    self.next();
                    let index = self.parse_expr()?;
                    self.expect(&CelToken::RBracket)?;
                    expr = CelExpr::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    };
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_arg_list(&mut self) -> Result<Vec<CelExpr>, DriftError> {
        let mut args = Vec::new();
        if self.peek() == Some(&CelToken::RParen) {
            self.next();
            return Ok(args);
        }
        loop {
            args.push(self.parse_expr()?);
            match self.peek() {
                Some(CelToken::Comma) => {
                    self.next();
                    if self.peek() == Some(&CelToken::RParen) {
                        self.next();
                        break;
                    }
                }
                Some(CelToken::RParen) => {
                    self.next();
                    break;
                }
                other => {
                    return Err(DriftError::PolicySyntax(format!(
                        "expected `,` or `)` in argument list, found `{other:?}`"
                    )));
                }
            }
        }
        Ok(args)
    }

    fn parse_primary(&mut self) -> Result<CelExpr, DriftError> {
        match self.next().cloned() {
            Some(CelToken::Bool(b)) => Ok(CelExpr::Literal(CelValue::Bool(b))),
            Some(CelToken::Int(n)) => Ok(CelExpr::Literal(CelValue::Int(n))),
            Some(CelToken::Float(f)) => Ok(CelExpr::Literal(CelValue::Float(f))),
            Some(CelToken::Str(s)) => Ok(CelExpr::Literal(CelValue::Str(s))),
            Some(CelToken::Null) => Ok(CelExpr::Literal(CelValue::Null)),
            Some(CelToken::Ident(name)) => {
                if self.peek() == Some(&CelToken::LParen) {
                    self.next(); // consume `(`
                    match name.as_str() {
                        "has" => {
                            let inner = self.parse_expr()?;
                            self.expect(&CelToken::RParen)?;
                            Ok(CelExpr::Has(Box::new(inner)))
                        }
                        "size" => {
                            let inner = self.parse_expr()?;
                            self.expect(&CelToken::RParen)?;
                            Ok(CelExpr::Size(Box::new(inner)))
                        }
                        other => Err(DriftError::PolicySyntax(format!(
                            "unsupported top-level function `{other}()`"
                        ))),
                    }
                } else {
                    Ok(CelExpr::Ident(name))
                }
            }
            Some(CelToken::LParen) => {
                let inner = self.parse_expr()?;
                self.expect(&CelToken::RParen)?;
                Ok(inner)
            }
            Some(CelToken::LBracket) => {
                let mut items = Vec::new();
                if self.peek() == Some(&CelToken::RBracket) {
                    self.next();
                    return Ok(CelExpr::List(items));
                }
                loop {
                    items.push(self.parse_expr()?);
                    match self.peek() {
                        Some(CelToken::Comma) => {
                            self.next();
                            if self.peek() == Some(&CelToken::RBracket) {
                                self.next();
                                break;
                            }
                        }
                        Some(CelToken::RBracket) => {
                            self.next();
                            break;
                        }
                        other => {
                            return Err(DriftError::PolicySyntax(format!(
                                "expected `,` or `]` in list literal, found `{other:?}`"
                            )));
                        }
                    }
                }
                Ok(CelExpr::List(items))
            }
            Some(CelToken::LBrace) => {
                let mut entries = Vec::new();
                if self.peek() == Some(&CelToken::RBrace) {
                    self.next();
                    return Ok(CelExpr::Map(entries));
                }
                loop {
                    let k = self.parse_expr()?;
                    self.expect(&CelToken::Colon)?;
                    let v = self.parse_expr()?;
                    entries.push((k, v));
                    match self.peek() {
                        Some(CelToken::Comma) => {
                            self.next();
                            if self.peek() == Some(&CelToken::RBrace) {
                                self.next();
                                break;
                            }
                        }
                        Some(CelToken::RBrace) => {
                            self.next();
                            break;
                        }
                        other => {
                            return Err(DriftError::PolicySyntax(format!(
                                "expected `,` or `}}` in map literal, found `{other:?}`"
                            )));
                        }
                    }
                }
                Ok(CelExpr::Map(entries))
            }
            Some(other) => Err(DriftError::PolicySyntax(format!(
                "unexpected token `{other:?}` in primary expression"
            ))),
            None => Err(DriftError::PolicySyntax(
                "unexpected end of CEL expression".to_string(),
            )),
        }
    }
}

// ===========================================================================
// CEL-Subset Runtime Values & Evaluator
// ===========================================================================

#[derive(Debug, Clone)]
enum CelValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<CelValue>),
    Map(Map<String, Value>),
}

impl CelValue {
    fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => CelValue::Null,
            Value::Bool(b) => CelValue::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    CelValue::Int(i)
                } else if let Some(u) = n.as_u64() {
                    if let Ok(i) = i64::try_from(u) {
                        CelValue::Int(i)
                    } else {
                        CelValue::Float(u as f64)
                    }
                } else {
                    CelValue::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            Value::String(s) => CelValue::Str(s.clone()),
            Value::Array(arr) => CelValue::List(arr.iter().map(CelValue::from_json).collect()),
            Value::Object(map) => CelValue::Map(map.clone()),
        }
    }

    fn to_json(&self) -> Value {
        match self {
            CelValue::Null => Value::Null,
            CelValue::Bool(b) => Value::Bool(*b),
            CelValue::Int(i) => Value::Number((*i).into()),
            CelValue::Float(f) => serde_json::Number::from_f64(*f)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            CelValue::Str(s) => Value::String(s.clone()),
            CelValue::List(items) => Value::Array(items.iter().map(CelValue::to_json).collect()),
            CelValue::Map(m) => Value::Object(m.clone()),
        }
    }

    fn type_name(&self) -> &'static str {
        match self {
            CelValue::Null => "null",
            CelValue::Bool(_) => "bool",
            CelValue::Int(_) => "int",
            CelValue::Float(_) => "double",
            CelValue::Str(_) => "string",
            CelValue::List(_) => "list",
            CelValue::Map(_) => "map",
        }
    }
}

/// Maximum AST evaluation steps permitted per CEL expression evaluation.
const MAX_CEL_EVAL_STEPS: usize = 10_000;

/// Maximum byte length produced by string concatenation (`+`) in CEL.
const MAX_CEL_STRING_BYTES: usize = 65_536;

/// Maximum element count produced by list concatenation (`+`) in CEL.
const MAX_CEL_LIST_LEN: usize = 4_096;

/// Maximum number of compiled regexes retained in the bounded CEL regex cache.
const MAX_CEL_REGEX_CACHE_ENTRIES: usize = 256;

/// Maximum length of a regex pattern accepted by `.matches(...)`.
const MAX_CEL_REGEX_PATTERN_BYTES: usize = 4_096;

static CEL_REGEX_CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();

fn compile_cached_regex(pattern: &str) -> Result<Regex, DriftError> {
    if pattern.len() > MAX_CEL_REGEX_PATTERN_BYTES {
        return Err(DriftError::PolicyEval(format!(
            "regex pattern length {} exceeds maximum {MAX_CEL_REGEX_PATTERN_BYTES} bytes",
            pattern.len()
        )));
    }
    let cache = CEL_REGEX_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(re) = guard.get(pattern) {
            return Ok(re.clone());
        }
    }
    let compiled = RegexBuilder::new(pattern)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()
        .map_err(|e| DriftError::PolicyEval(format!("invalid regex in `.matches(...)`: {e}")))?;
    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= MAX_CEL_REGEX_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(pattern.to_string(), compiled.clone());
    }
    Ok(compiled)
}

struct CelEvalBudget {
    remaining: usize,
}

impl CelEvalBudget {
    fn new(limit: usize) -> Self {
        Self { remaining: limit }
    }

    fn tick(&mut self) -> Result<(), DriftError> {
        if self.remaining == 0 {
            return Err(DriftError::PolicyEval(format!(
                "CEL expression exceeded evaluation step budget ({MAX_CEL_EVAL_STEPS})"
            )));
        }
        self.remaining -= 1;
        Ok(())
    }
}

fn eval_ast(
    expr: &CelExpr,
    root: &CelValue,
    bindings: &mut Vec<(String, CelValue)>,
    budget: &mut CelEvalBudget,
) -> Result<CelValue, DriftError> {
    budget.tick()?;
    match expr {
        CelExpr::Literal(v) => Ok(v.clone()),
        CelExpr::Ident(name) => {
            for (bound_name, bound_val) in bindings.iter().rev() {
                if bound_name == name {
                    return Ok(bound_val.clone());
                }
            }
            match root {
                CelValue::Map(map) => match map.get(name) {
                    Some(v) => Ok(CelValue::from_json(v)),
                    None => Err(DriftError::PolicyEval(format!(
                        "unknown root field `{name}`"
                    ))),
                },
                other => Err(DriftError::PolicyEval(format!(
                    "cannot resolve identifier `{name}` against root of type {}",
                    other.type_name()
                ))),
            }
        }
        CelExpr::List(items) => {
            if items.len() > MAX_CEL_LIST_LEN {
                return Err(DriftError::PolicyEval(format!(
                    "list literal length {} exceeds maximum {MAX_CEL_LIST_LEN}",
                    items.len()
                )));
            }
            let mut vals = Vec::with_capacity(items.len());
            for item in items {
                vals.push(eval_ast(item, root, bindings, budget)?);
            }
            Ok(CelValue::List(vals))
        }
        CelExpr::Map(entries) => {
            let mut map = Map::new();
            for (k_expr, v_expr) in entries {
                let k_val = eval_ast(k_expr, root, bindings, budget)?;
                let CelValue::Str(k_str) = k_val else {
                    return Err(DriftError::PolicyEval(format!(
                        "map literal keys must be strings, got {}",
                        k_val.type_name()
                    )));
                };
                let v_val = eval_ast(v_expr, root, bindings, budget)?;
                map.insert(k_str, v_val.to_json());
            }
            Ok(CelValue::Map(map))
        }
        CelExpr::Field { target, field } => {
            let parent = eval_ast(target, root, bindings, budget)?;
            match parent {
                CelValue::Map(map) => match map.get(field) {
                    Some(v) => Ok(CelValue::from_json(v)),
                    None => Err(DriftError::PolicyEval(format!(
                        "missing field `{field}` on map"
                    ))),
                },
                other => Err(DriftError::PolicyEval(format!(
                    "cannot access field `{field}` on value of type {}",
                    other.type_name()
                ))),
            }
        }
        CelExpr::Index { target, index } => {
            let container = eval_ast(target, root, bindings, budget)?;
            let idx_val = eval_ast(index, root, bindings, budget)?;
            match (container, idx_val) {
                (CelValue::List(items), CelValue::Int(idx)) => {
                    if idx < 0 || (idx as usize) >= items.len() {
                        return Err(DriftError::PolicyEval(format!(
                            "list index {idx} out of bounds (len {})",
                            items.len()
                        )));
                    }
                    Ok(items[idx as usize].clone())
                }
                (CelValue::Map(map), CelValue::Str(key)) => match map.get(&key) {
                    Some(v) => Ok(CelValue::from_json(v)),
                    None => Err(DriftError::PolicyEval(format!(
                        "missing key `{key}` in map index"
                    ))),
                },
                (c, i) => Err(DriftError::PolicyEval(format!(
                    "invalid index operation: {}[{}]",
                    c.type_name(),
                    i.type_name()
                ))),
            }
        }
        CelExpr::Has(inner) => eval_has(inner, root, bindings, budget).map(CelValue::Bool),
        CelExpr::Size(inner) => {
            let val = eval_ast(inner, root, bindings, budget)?;
            eval_size(&val).map(CelValue::Int)
        }
        CelExpr::MethodCall {
            target,
            method,
            args,
        } => {
            let recv = eval_ast(target, root, bindings, budget)?;
            let mut eval_args = Vec::with_capacity(args.len());
            for a in args {
                eval_args.push(eval_ast(a, root, bindings, budget)?);
            }
            eval_method(&recv, method, &eval_args, budget)
        }
        CelExpr::Comprehension {
            target,
            var_name,
            predicate,
            all,
        } => {
            let recv = eval_ast(target, root, bindings, budget)?;
            let CelValue::List(items) = recv else {
                return Err(DriftError::PolicyEval(format!(
                    "comprehension requires list receiver, got {}",
                    recv.type_name()
                )));
            };
            for item in items {
                budget.tick()?;
                bindings.push((var_name.clone(), item));
                let step = eval_ast(predicate, root, bindings, budget);
                bindings.pop();
                let CelValue::Bool(b) = step? else {
                    return Err(DriftError::PolicyEval(
                        "comprehension predicate must evaluate to bool".to_string(),
                    ));
                };
                if *all && !b {
                    return Ok(CelValue::Bool(false));
                }
                if !*all && b {
                    return Ok(CelValue::Bool(true));
                }
            }
            Ok(CelValue::Bool(*all))
        }
        CelExpr::UnaryNot(inner) => match eval_ast(inner, root, bindings, budget)? {
            CelValue::Bool(b) => Ok(CelValue::Bool(!b)),
            other => Err(DriftError::PolicyEval(format!(
                "logical `!` requires bool operand, got {}",
                other.type_name()
            ))),
        },
        CelExpr::UnaryNeg(inner) => match eval_ast(inner, root, bindings, budget)? {
            CelValue::Int(n) => n
                .checked_neg()
                .map(CelValue::Int)
                .ok_or_else(|| DriftError::PolicyEval("integer negation overflow".to_string())),
            CelValue::Float(f) => Ok(CelValue::Float(-f)),
            other => Err(DriftError::PolicyEval(format!(
                "unary `-` requires numeric operand, got {}",
                other.type_name()
            ))),
        },
        CelExpr::Ternary {
            cond,
            then_branch,
            else_branch,
        } => match eval_ast(cond, root, bindings, budget)? {
            CelValue::Bool(true) => eval_ast(then_branch, root, bindings, budget),
            CelValue::Bool(false) => eval_ast(else_branch, root, bindings, budget),
            other => Err(DriftError::PolicyEval(format!(
                "ternary condition must be bool, got {}",
                other.type_name()
            ))),
        },
        CelExpr::Binary { op, lhs, rhs } => match op {
            BinOp::Or => {
                let l = eval_ast(lhs, root, bindings, budget)?;
                let CelValue::Bool(lb) = l else {
                    return Err(DriftError::PolicyEval(format!(
                        "`||` requires bool left operand, got {}",
                        l.type_name()
                    )));
                };
                if lb {
                    return Ok(CelValue::Bool(true));
                }
                let r = eval_ast(rhs, root, bindings, budget)?;
                let CelValue::Bool(rb) = r else {
                    return Err(DriftError::PolicyEval(format!(
                        "`||` requires bool right operand, got {}",
                        r.type_name()
                    )));
                };
                Ok(CelValue::Bool(rb))
            }
            BinOp::And => {
                let l = eval_ast(lhs, root, bindings, budget)?;
                let CelValue::Bool(lb) = l else {
                    return Err(DriftError::PolicyEval(format!(
                        "`&&` requires bool left operand, got {}",
                        l.type_name()
                    )));
                };
                if !lb {
                    return Ok(CelValue::Bool(false));
                }
                let r = eval_ast(rhs, root, bindings, budget)?;
                let CelValue::Bool(rb) = r else {
                    return Err(DriftError::PolicyEval(format!(
                        "`&&` requires bool right operand, got {}",
                        r.type_name()
                    )));
                };
                Ok(CelValue::Bool(rb))
            }
            other_op => {
                let l = eval_ast(lhs, root, bindings, budget)?;
                let r = eval_ast(rhs, root, bindings, budget)?;
                eval_binary_eager(*other_op, l, r, budget)
            }
        },
    }
}

fn eval_has(
    expr: &CelExpr,
    root: &CelValue,
    bindings: &mut Vec<(String, CelValue)>,
    budget: &mut CelEvalBudget,
) -> Result<bool, DriftError> {
    budget.tick()?;
    match expr {
        CelExpr::Ident(name) => {
            if bindings.iter().any(|(b, _)| b == name) {
                return Ok(true);
            }
            match root {
                CelValue::Map(m) => Ok(m.get(name).is_some_and(|v| !v.is_null())),
                _ => Ok(false),
            }
        }
        CelExpr::Field { target, field } => {
            if !eval_has(target, root, bindings, budget)? {
                return Ok(false);
            }
            let parent = eval_ast(target, root, bindings, budget)?;
            match parent {
                CelValue::Map(m) => Ok(m.get(field).is_some_and(|v| !v.is_null())),
                _ => Ok(false),
            }
        }
        _ => Err(DriftError::PolicySyntax(
            "`has(...)` argument must be a field selection".to_string(),
        )),
    }
}

fn eval_size(val: &CelValue) -> Result<i64, DriftError> {
    match val {
        CelValue::Str(s) => Ok(s.chars().count() as i64),
        CelValue::List(items) => Ok(items.len() as i64),
        CelValue::Map(map) => Ok(map.len() as i64),
        other => Err(DriftError::PolicyEval(format!(
            "`size()` unsupported on type {}",
            other.type_name()
        ))),
    }
}

fn eval_method(
    recv: &CelValue,
    method: &str,
    args: &[CelValue],
    budget: &mut CelEvalBudget,
) -> Result<CelValue, DriftError> {
    match method {
        "size" => {
            if !args.is_empty() {
                return Err(DriftError::PolicyEval(
                    "`.size()` takes 0 arguments".to_string(),
                ));
            }
            eval_size(recv).map(CelValue::Int)
        }
        "contains" => {
            if args.len() != 1 {
                return Err(DriftError::PolicyEval(
                    "`.contains(...)` requires exactly 1 argument".to_string(),
                ));
            }
            match (recv, &args[0]) {
                (CelValue::Str(haystack), CelValue::Str(needle)) => {
                    Ok(CelValue::Bool(haystack.contains(needle.as_str())))
                }
                (CelValue::List(items), needle) => {
                    for it in items {
                        budget.tick()?;
                        if values_equal(it, needle) {
                            return Ok(CelValue::Bool(true));
                        }
                    }
                    Ok(CelValue::Bool(false))
                }
                (r, a) => Err(DriftError::PolicyEval(format!(
                    "`.contains(...)` unsupported for receiver {} and argument {}",
                    r.type_name(),
                    a.type_name()
                ))),
            }
        }
        "startsWith" => {
            if args.len() != 1 {
                return Err(DriftError::PolicyEval(
                    "`.startsWith(...)` requires exactly 1 argument".to_string(),
                ));
            }
            match (recv, &args[0]) {
                (CelValue::Str(s), CelValue::Str(prefix)) => {
                    Ok(CelValue::Bool(s.starts_with(prefix.as_str())))
                }
                (r, a) => Err(DriftError::PolicyEval(format!(
                    "`.startsWith(...)` requires (string, string), got ({}, {})",
                    r.type_name(),
                    a.type_name()
                ))),
            }
        }
        "endsWith" => {
            if args.len() != 1 {
                return Err(DriftError::PolicyEval(
                    "`.endsWith(...)` requires exactly 1 argument".to_string(),
                ));
            }
            match (recv, &args[0]) {
                (CelValue::Str(s), CelValue::Str(suffix)) => {
                    Ok(CelValue::Bool(s.ends_with(suffix.as_str())))
                }
                (r, a) => Err(DriftError::PolicyEval(format!(
                    "`.endsWith(...)` requires (string, string), got ({}, {})",
                    r.type_name(),
                    a.type_name()
                ))),
            }
        }
        "matches" => {
            if args.len() != 1 {
                return Err(DriftError::PolicyEval(
                    "`.matches(...)` requires exactly 1 argument".to_string(),
                ));
            }
            match (recv, &args[0]) {
                (CelValue::Str(s), CelValue::Str(pattern)) => {
                    let re = compile_cached_regex(pattern)?;
                    Ok(CelValue::Bool(re.is_match(s)))
                }
                (r, a) => Err(DriftError::PolicyEval(format!(
                    "`.matches(...)` requires (string, string), got ({}, {})",
                    r.type_name(),
                    a.type_name()
                ))),
            }
        }
        other => Err(DriftError::PolicyEval(format!(
            "unsupported CEL method `.{other}(...)`"
        ))),
    }
}

fn eval_binary_eager(
    op: BinOp,
    l: CelValue,
    r: CelValue,
    budget: &mut CelEvalBudget,
) -> Result<CelValue, DriftError> {
    match op {
        BinOp::Eq => Ok(CelValue::Bool(values_equal(&l, &r))),
        BinOp::NotEq => Ok(CelValue::Bool(!values_equal(&l, &r))),
        BinOp::In => match r {
            CelValue::List(items) => {
                for it in &items {
                    budget.tick()?;
                    if values_equal(&l, it) {
                        return Ok(CelValue::Bool(true));
                    }
                }
                Ok(CelValue::Bool(false))
            }
            CelValue::Map(map) => match l {
                CelValue::Str(k) => Ok(CelValue::Bool(map.contains_key(&k))),
                other => Err(DriftError::PolicyEval(format!(
                    "map membership `in` requires string key, got {}",
                    other.type_name()
                ))),
            },
            other => Err(DriftError::PolicyEval(format!(
                "right-hand side of `in` must be list or map, got {}",
                other.type_name()
            ))),
        },
        BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => {
            let ord = compare_values(&l, &r)?;
            let res = match op {
                BinOp::Lt => ord == std::cmp::Ordering::Less,
                BinOp::LtEq => ord != std::cmp::Ordering::Greater,
                BinOp::Gt => ord == std::cmp::Ordering::Greater,
                BinOp::GtEq => ord != std::cmp::Ordering::Less,
                _ => unreachable!(),
            };
            Ok(CelValue::Bool(res))
        }
        BinOp::Add => match (l, r) {
            (CelValue::Int(a), CelValue::Int(b)) => a
                .checked_add(b)
                .map(CelValue::Int)
                .ok_or_else(|| DriftError::PolicyEval("integer addition overflow".to_string())),
            (CelValue::Float(a), CelValue::Float(b)) => Ok(CelValue::Float(a + b)),
            (CelValue::Int(a), CelValue::Float(b)) => Ok(CelValue::Float((a as f64) + b)),
            (CelValue::Float(a), CelValue::Int(b)) => Ok(CelValue::Float(a + (b as f64))),
            (CelValue::Str(mut a), CelValue::Str(b)) => {
                let total_len = a.len().saturating_add(b.len());
                if total_len > MAX_CEL_STRING_BYTES {
                    return Err(DriftError::PolicyEval(format!(
                        "string concatenation length {total_len} exceeds maximum {MAX_CEL_STRING_BYTES} bytes"
                    )));
                }
                a.push_str(&b);
                Ok(CelValue::Str(a))
            }
            (CelValue::List(mut a), CelValue::List(b)) => {
                let total_len = a.len().saturating_add(b.len());
                if total_len > MAX_CEL_LIST_LEN {
                    return Err(DriftError::PolicyEval(format!(
                        "list concatenation length {total_len} exceeds maximum {MAX_CEL_LIST_LEN} elements"
                    )));
                }
                a.extend(b);
                Ok(CelValue::List(a))
            }
            (a, b) => Err(DriftError::PolicyEval(format!(
                "invalid `+` operands: {} and {}",
                a.type_name(),
                b.type_name()
            ))),
        },
        BinOp::Sub => match (l, r) {
            (CelValue::Int(a), CelValue::Int(b)) => a
                .checked_sub(b)
                .map(CelValue::Int)
                .ok_or_else(|| DriftError::PolicyEval("integer subtraction overflow".to_string())),
            (CelValue::Float(a), CelValue::Float(b)) => Ok(CelValue::Float(a - b)),
            (CelValue::Int(a), CelValue::Float(b)) => Ok(CelValue::Float((a as f64) - b)),
            (CelValue::Float(a), CelValue::Int(b)) => Ok(CelValue::Float(a - (b as f64))),
            (a, b) => Err(DriftError::PolicyEval(format!(
                "invalid `-` operands: {} and {}",
                a.type_name(),
                b.type_name()
            ))),
        },
        BinOp::Mul => match (l, r) {
            (CelValue::Int(a), CelValue::Int(b)) => {
                a.checked_mul(b).map(CelValue::Int).ok_or_else(|| {
                    DriftError::PolicyEval("integer multiplication overflow".to_string())
                })
            }
            (CelValue::Float(a), CelValue::Float(b)) => Ok(CelValue::Float(a * b)),
            (CelValue::Int(a), CelValue::Float(b)) => Ok(CelValue::Float((a as f64) * b)),
            (CelValue::Float(a), CelValue::Int(b)) => Ok(CelValue::Float(a * (b as f64))),
            (a, b) => Err(DriftError::PolicyEval(format!(
                "invalid `*` operands: {} and {}",
                a.type_name(),
                b.type_name()
            ))),
        },
        BinOp::Div => match (l, r) {
            (CelValue::Int(_), CelValue::Int(0)) => {
                Err(DriftError::PolicyEval("division by zero".to_string()))
            }
            (CelValue::Int(a), CelValue::Int(b)) => a
                .checked_div(b)
                .map(CelValue::Int)
                .ok_or_else(|| DriftError::PolicyEval("integer division overflow".to_string())),
            (CelValue::Float(a), CelValue::Float(b)) => {
                if b == 0.0 {
                    Err(DriftError::PolicyEval("division by zero".to_string()))
                } else {
                    Ok(CelValue::Float(a / b))
                }
            }
            (CelValue::Int(a), CelValue::Float(b)) => {
                if b == 0.0 {
                    Err(DriftError::PolicyEval("division by zero".to_string()))
                } else {
                    Ok(CelValue::Float((a as f64) / b))
                }
            }
            (CelValue::Float(a), CelValue::Int(b)) => {
                if b == 0 {
                    Err(DriftError::PolicyEval("division by zero".to_string()))
                } else {
                    Ok(CelValue::Float(a / (b as f64)))
                }
            }
            (a, b) => Err(DriftError::PolicyEval(format!(
                "invalid `/` operands: {} and {}",
                a.type_name(),
                b.type_name()
            ))),
        },
        BinOp::Rem => match (l, r) {
            (CelValue::Int(_), CelValue::Int(0)) => {
                Err(DriftError::PolicyEval("modulo by zero".to_string()))
            }
            (CelValue::Int(a), CelValue::Int(b)) => a
                .checked_rem(b)
                .map(CelValue::Int)
                .ok_or_else(|| DriftError::PolicyEval("integer modulo overflow".to_string())),
            (a, b) => Err(DriftError::PolicyEval(format!(
                "invalid `%` operands: {} and {}",
                a.type_name(),
                b.type_name()
            ))),
        },
        BinOp::Or | BinOp::And => unreachable!("short-circuit ops handled in eval_ast"),
    }
}

fn values_equal(a: &CelValue, b: &CelValue) -> bool {
    match (a, b) {
        (CelValue::Null, CelValue::Null) => true,
        (CelValue::Bool(x), CelValue::Bool(y)) => x == y,
        (CelValue::Int(x), CelValue::Int(y)) => x == y,
        (CelValue::Float(x), CelValue::Float(y)) => x == y,
        (CelValue::Int(x), CelValue::Float(y)) => (*x as f64) == *y,
        (CelValue::Float(x), CelValue::Int(y)) => *x == (*y as f64),
        (CelValue::Str(x), CelValue::Str(y)) => x == y,
        (CelValue::List(xs), CelValue::List(ys)) => {
            xs.len() == ys.len() && xs.iter().zip(ys.iter()).all(|(x, y)| values_equal(x, y))
        }
        (CelValue::Map(mx), CelValue::Map(my)) => mx == my,
        _ => false,
    }
}

fn compare_values(a: &CelValue, b: &CelValue) -> Result<std::cmp::Ordering, DriftError> {
    match (a, b) {
        (CelValue::Int(x), CelValue::Int(y)) => Ok(x.cmp(y)),
        (CelValue::Float(x), CelValue::Float(y)) => x
            .partial_cmp(y)
            .ok_or_else(|| DriftError::PolicyEval("NaN comparison in CEL expression".to_string())),
        (CelValue::Int(x), CelValue::Float(y)) => (*x as f64)
            .partial_cmp(y)
            .ok_or_else(|| DriftError::PolicyEval("NaN comparison in CEL expression".to_string())),
        (CelValue::Float(x), CelValue::Int(y)) => x
            .partial_cmp(&(*y as f64))
            .ok_or_else(|| DriftError::PolicyEval("NaN comparison in CEL expression".to_string())),
        (CelValue::Str(x), CelValue::Str(y)) => Ok(x.cmp(y)),
        (x, y) => Err(DriftError::PolicyEval(format!(
            "cannot order-compare {} and {}",
            x.type_name(),
            y.type_name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cel_operator_precedence_unary_and_comprehensions() {
        let doc = json!({
            "a": 2,
            "b": 3,
            "c": 4,
            "name": "prod-cluster.internal",
            "scores": [10, 20, 35],
            "labels": { "tier": "critical" }
        });
        assert!(
            evaluate_cel_expression("a + b * c == 14 && -a == -2 && 17 % 5 == 2", &doc).unwrap()
        );
        assert!(evaluate_cel_expression(
            "name.endsWith('.internal') && 'tier' in labels && scores.exists(x, x > 30)",
            &doc
        )
        .unwrap());
        assert!(evaluate_cel_expression("size(scores) == 3 && size(name) == 21", &doc).unwrap());
    }

    #[test]
    fn wasm_component_model_header_passes_verification() {
        // Wasm Component Model uses `\0asm` + `[0x0d, 0x00, 0x01, 0x00]`
        let component_bytes = [0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00];
        let manifest = WasmExtensionManifest {
            name: "cloud-inventory-adapter".to_string(),
            oci_ref: "ghcr.io/makefast/extensions/inventory:1.0.0".to_string(),
            wasm_sha256: sha256_hex(&component_bytes),
            capabilities: vec!["cloud_read".to_string()],
        };
        verify_wasm_extension_bytes(&manifest, &component_bytes).expect("valid Wasm component");
    }
}
