//! Complete GitHub Actions `${{ ... }}` expression lexer, recursive-descent parser,
//! and evaluator (`product-plan.md §5`).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use mf_protocol::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};

use crate::RunnerError;

/// Evaluation context for GitHub Actions `${{ ... }}` expressions and `if:` conditions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalContext {
    pub github: Value,
    pub env: BTreeMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub matrix: Value,
    pub needs: BTreeMap<String, String>,
    pub steps: BTreeMap<String, String>,
    pub job_status: String,
    pub workspace_root: Option<PathBuf>,
}

impl Default for EvalContext {
    fn default() -> Self {
        Self {
            github: Value::Object(Map::new()),
            env: BTreeMap::new(),
            inputs: BTreeMap::new(),
            matrix: Value::Object(Map::new()),
            needs: BTreeMap::new(),
            steps: BTreeMap::new(),
            job_status: "success".to_string(),
            workspace_root: None,
        }
    }
}

/// Evaluates a GitHub Actions expression (either bare or wrapped in a single `${{ ... }}`)
/// against `ctx`, returning the resulting [`serde_json::Value`].
pub fn evaluate_expression(expr: &str, ctx: &EvalContext) -> Result<Value, RunnerError> {
    let unwrapped = unwrap_single_expression_delimiters(expr)?;
    let ast = parse_expression_ast(unwrapped)?;
    eval_ast(&ast, ctx)
}

/// Evaluates a GitHub Actions `if:` condition expression against `ctx` using GitHub Actions
/// boolean truthiness coercion rules.
pub fn evaluate_if_condition(cond: &str, ctx: &EvalContext) -> Result<bool, RunnerError> {
    let val = evaluate_expression(cond, ctx)?;
    Ok(is_truthy(&val))
}

/// Interpolates all `${{ ... }}` blocks inside `template` against `ctx`.
pub fn interpolate_string(template: &str, ctx: &EvalContext) -> Result<String, RunnerError> {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut cursor = 0usize;

    while let Some(rel_start) = template[cursor..].find("${{") {
        let start = cursor + rel_start;
        out.push_str(&template[cursor..start]);

        let expr_start = start + 3;
        let expr_end =
            find_closing_expression_delimiters(template, expr_start).ok_or_else(|| {
                RunnerError::ExpressionSyntax(format!(
                    "unclosed `${{{{` in template starting at byte {start}"
                ))
            })?;

        let raw_inner = &template[expr_start..expr_end];
        let evaluated = evaluate_expression(raw_inner, ctx)?;
        out.push_str(&value_to_gha_string(&evaluated));

        cursor = expr_end + 2;
        if cursor >= bytes.len() {
            break;
        }
    }

    if cursor < template.len() {
        out.push_str(&template[cursor..]);
    }

    Ok(out)
}

/// Returns `true` when `cond` parses cleanly and contains an explicit status check function
/// (`success()`, `failure()`, `always()`, or `cancelled()`).
pub(crate) fn expression_mentions_status_fn(cond: &str) -> bool {
    let Ok(unwrapped) = unwrap_single_expression_delimiters(cond) else {
        return false;
    };
    let Ok(ast) = parse_expression_ast(unwrapped) else {
        return false;
    };
    ast_has_status_fn(&ast)
}

fn unwrap_single_expression_delimiters(raw: &str) -> Result<&str, RunnerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::ExpressionSyntax(
            "expression must not be empty".to_string(),
        ));
    }
    if trimmed.starts_with("${{") {
        let close = find_closing_expression_delimiters(trimmed, 3).ok_or_else(|| {
            RunnerError::ExpressionSyntax("unclosed `${{` expression".to_string())
        })?;
        if close + 2 == trimmed.len() {
            let inner = trimmed[3..close].trim();
            if inner.is_empty() {
                return Err(RunnerError::ExpressionSyntax(
                    "empty `${{ }}` expression".to_string(),
                ));
            }
            return Ok(inner);
        }
    }
    Ok(trimmed)
}

fn find_closing_expression_delimiters(s: &str, from: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = from;
    let mut in_single_quote = false;

    while i < bytes.len() {
        if in_single_quote {
            if bytes[i] == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single_quote = false;
            }
            i += 1;
        } else {
            if bytes[i] == b'\'' {
                in_single_quote = true;
                i += 1;
                continue;
            }
            if bytes[i] == b'}' && i + 1 < bytes.len() && bytes[i + 1] == b'}' {
                return Some(i);
            }
            i += 1;
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Ident(String),
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    Star,
    Comma,
    Bang,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
}

fn tokenize(input: &str) -> Result<Vec<Token>, RunnerError> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }

        match c {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '[' => {
                tokens.push(Token::LBracket);
                i += 1;
            }
            ']' => {
                tokens.push(Token::RBracket);
                i += 1;
            }
            '.' => {
                tokens.push(Token::Dot);
                i += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                i += 1;
            }
            ',' => {
                tokens.push(Token::Comma);
                i += 1;
            }
            '!' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::NotEq);
                    i += 2;
                } else {
                    tokens.push(Token::Bang);
                    i += 1;
                }
            }
            '=' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::EqEq);
                    i += 2;
                } else {
                    return Err(RunnerError::ExpressionSyntax(
                        "unexpected `=`; use `==` for equality".to_string(),
                    ));
                }
            }
            '<' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Le);
                    i += 2;
                } else {
                    tokens.push(Token::Lt);
                    i += 1;
                }
            }
            '>' => {
                if i + 1 < chars.len() && chars[i + 1] == '=' {
                    tokens.push(Token::Ge);
                    i += 2;
                } else {
                    tokens.push(Token::Gt);
                    i += 1;
                }
            }
            '&' => {
                if i + 1 < chars.len() && chars[i + 1] == '&' {
                    tokens.push(Token::AndAnd);
                    i += 2;
                } else {
                    return Err(RunnerError::ExpressionSyntax(
                        "unexpected `&`; use `&&` for logical AND".to_string(),
                    ));
                }
            }
            '|' => {
                if i + 1 < chars.len() && chars[i + 1] == '|' {
                    tokens.push(Token::OrOr);
                    i += 2;
                } else {
                    return Err(RunnerError::ExpressionSyntax(
                        "unexpected `|`; use `||` for logical OR".to_string(),
                    ));
                }
            }
            '\'' => {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '\'' {
                        if i + 1 < chars.len() && chars[i + 1] == '\'' {
                            s.push('\'');
                            i += 2;
                            continue;
                        }
                        i += 1;
                        closed = true;
                        break;
                    }
                    s.push(chars[i]);
                    i += 1;
                }
                if !closed {
                    return Err(RunnerError::ExpressionSyntax(
                        "unterminated single-quoted string literal".to_string(),
                    ));
                }
                tokens.push(Token::Str(s));
            }
            '-' | '0'..='9'
                if c.is_ascii_digit()
                    || (c == '-'
                        && i + 1 < chars.len()
                        && chars[i + 1].is_ascii_digit()
                        && can_start_signed_number(tokens.last())) =>
            {
                let start = i;
                if chars[i] == '-' {
                    i += 1;
                }
                if i + 1 < chars.len()
                    && chars[i] == '0'
                    && (chars[i + 1] == 'x' || chars[i + 1] == 'X')
                {
                    let neg = chars[start] == '-';
                    i += 2;
                    let hex_start = i;
                    while i < chars.len() && chars[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                    if hex_start == i {
                        return Err(RunnerError::ExpressionSyntax(
                            "expected hex digits after `0x`".to_string(),
                        ));
                    }
                    let hex_str: String = chars[hex_start..i].iter().collect();
                    let val = i64::from_str_radix(&hex_str, 16).map_err(|e| {
                        RunnerError::ExpressionSyntax(format!("invalid hex literal: {e}"))
                    })?;
                    tokens.push(Token::Int(if neg { -val } else { val }));
                } else {
                    let mut is_float = false;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i < chars.len()
                        && chars[i] == '.'
                        && i + 1 < chars.len()
                        && chars[i + 1].is_ascii_digit()
                    {
                        is_float = true;
                        i += 1;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
                        is_float = true;
                        i += 1;
                        if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
                            i += 1;
                        }
                        let exp_start = i;
                        while i < chars.len() && chars[i].is_ascii_digit() {
                            i += 1;
                        }
                        if exp_start == i {
                            return Err(RunnerError::ExpressionSyntax(
                                "expected exponent digits in float literal".to_string(),
                            ));
                        }
                    }
                    let num_str: String = chars[start..i].iter().collect();
                    if is_float {
                        let f = num_str.parse::<f64>().map_err(|e| {
                            RunnerError::ExpressionSyntax(format!("invalid float `{num_str}`: {e}"))
                        })?;
                        tokens.push(Token::Float(f));
                    } else if let Ok(n) = num_str.parse::<i64>() {
                        tokens.push(Token::Int(n));
                    } else {
                        let f = num_str.parse::<f64>().map_err(|e| {
                            RunnerError::ExpressionSyntax(format!(
                                "invalid number `{num_str}`: {e}"
                            ))
                        })?;
                        tokens.push(Token::Float(f));
                    }
                }
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                i += 1;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == '-')
                {
                    i += 1;
                }
                let ident: String = chars[start..i].iter().collect();
                // Keywords in GitHub Actions expressions are only keywords at standalone positions
                // (not immediately after `.`, where e.g. `matrix.true` or `steps.null` is a property).
                let after_dot = matches!(tokens.last(), Some(Token::Dot));
                if !after_dot {
                    match ident.as_str() {
                        "null" => tokens.push(Token::Null),
                        "true" => tokens.push(Token::Bool(true)),
                        "false" => tokens.push(Token::Bool(false)),
                        _ => tokens.push(Token::Ident(ident)),
                    }
                } else {
                    tokens.push(Token::Ident(ident));
                }
            }
            other => {
                return Err(RunnerError::ExpressionSyntax(format!(
                    "unexpected character `{other}` in expression"
                )));
            }
        }
    }

    Ok(tokens)
}

fn can_start_signed_number(prev: Option<&Token>) -> bool {
    matches!(
        prev,
        None | Some(
            Token::LParen
                | Token::LBracket
                | Token::Comma
                | Token::Bang
                | Token::EqEq
                | Token::NotEq
                | Token::Lt
                | Token::Le
                | Token::Gt
                | Token::Ge
                | Token::AndAnd
                | Token::OrOr
        )
    )
}

// ---------------------------------------------------------------------------
// AST & Recursive-Descent Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Expr {
    Literal(Value),
    ContextVar(String),
    Call {
        name: String,
        args: Vec<Expr>,
    },
    Property {
        target: Box<Expr>,
        field: String,
    },
    Wildcard {
        target: Box<Expr>,
    },
    Index {
        target: Box<Expr>,
        index: Box<Expr>,
    },
    Not(Box<Expr>),
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn parse_expression_ast(input: &str) -> Result<Expr, RunnerError> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(RunnerError::ExpressionSyntax(
            "expression must not be empty".to_string(),
        ));
    }
    let mut parser = Parser {
        tokens,
        pos: 0,
        depth: 0,
    };
    let expr = parser.parse_or()?;
    if let Some(extra) = parser.peek() {
        return Err(RunnerError::ExpressionSyntax(format!(
            "unexpected trailing token `{extra:?}`"
        )));
    }
    Ok(expr)
}

const MAX_EXPR_NESTING_DEPTH: usize = 64;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let tok = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(tok)
        } else {
            None
        }
    }

    fn parse_or(&mut self) -> Result<Expr, RunnerError> {
        if self.depth >= MAX_EXPR_NESTING_DEPTH {
            return Err(RunnerError::ExpressionSyntax(
                "expression exceeded maximum nesting depth".to_string(),
            ));
        }
        self.depth += 1;
        let res = (|| -> Result<Expr, RunnerError> {
            let mut node = self.parse_and()?;
            while matches!(self.peek(), Some(Token::OrOr)) {
                self.next();
                let rhs = self.parse_and()?;
                node = Expr::Binary {
                    op: BinOp::Or,
                    lhs: Box::new(node),
                    rhs: Box::new(rhs),
                };
            }
            Ok(node)
        })();
        self.depth -= 1;
        res
    }

    fn parse_and(&mut self) -> Result<Expr, RunnerError> {
        let mut node = self.parse_equality()?;
        while matches!(self.peek(), Some(Token::AndAnd)) {
            self.next();
            let rhs = self.parse_equality()?;
            node = Expr::Binary {
                op: BinOp::And,
                lhs: Box::new(node),
                rhs: Box::new(rhs),
            };
        }
        Ok(node)
    }

    fn parse_equality(&mut self) -> Result<Expr, RunnerError> {
        let mut node = self.parse_comparison()?;
        loop {
            let op = match self.peek() {
                Some(Token::EqEq) => BinOp::Eq,
                Some(Token::NotEq) => BinOp::Ne,
                _ => break,
            };
            self.next();
            let rhs = self.parse_comparison()?;
            node = Expr::Binary {
                op,
                lhs: Box::new(node),
                rhs: Box::new(rhs),
            };
        }
        Ok(node)
    }

    fn parse_comparison(&mut self) -> Result<Expr, RunnerError> {
        let mut node = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(Token::Lt) => BinOp::Lt,
                Some(Token::Le) => BinOp::Le,
                Some(Token::Gt) => BinOp::Gt,
                Some(Token::Ge) => BinOp::Ge,
                _ => break,
            };
            self.next();
            let rhs = self.parse_unary()?;
            node = Expr::Binary {
                op,
                lhs: Box::new(node),
                rhs: Box::new(rhs),
            };
        }
        Ok(node)
    }

    fn parse_unary(&mut self) -> Result<Expr, RunnerError> {
        if matches!(self.peek(), Some(Token::Bang)) {
            if self.depth >= MAX_EXPR_NESTING_DEPTH {
                return Err(RunnerError::ExpressionSyntax(
                    "expression exceeded maximum nesting depth".to_string(),
                ));
            }
            self.next();
            self.depth += 1;
            let inner = self.parse_unary();
            self.depth -= 1;
            return Ok(Expr::Not(Box::new(inner?)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<Expr, RunnerError> {
        let mut node = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Token::Dot) => {
                    self.next();
                    match self.next() {
                        Some(Token::Ident(field)) => {
                            node = Expr::Property {
                                target: Box::new(node),
                                field,
                            };
                        }
                        Some(Token::Star) => {
                            node = Expr::Wildcard {
                                target: Box::new(node),
                            };
                        }
                        other => {
                            return Err(RunnerError::ExpressionSyntax(format!(
                                "expected property name or `*` after `.`, got `{other:?}`"
                            )));
                        }
                    }
                }
                Some(Token::LBracket) => {
                    self.next();
                    let index = self.parse_or()?;
                    if !matches!(self.next(), Some(Token::RBracket)) {
                        return Err(RunnerError::ExpressionSyntax(
                            "expected closing `]` in index expression".to_string(),
                        ));
                    }
                    node = Expr::Index {
                        target: Box::new(node),
                        index: Box::new(index),
                    };
                }
                _ => break,
            }
        }
        Ok(node)
    }

    fn parse_primary(&mut self) -> Result<Expr, RunnerError> {
        match self.next() {
            Some(Token::Null) => Ok(Expr::Literal(Value::Null)),
            Some(Token::Bool(b)) => Ok(Expr::Literal(Value::Bool(b))),
            Some(Token::Int(n)) => Ok(Expr::Literal(Value::Number(Number::from(n)))),
            Some(Token::Float(f)) => {
                let num = Number::from_f64(f).ok_or_else(|| {
                    RunnerError::ExpressionSyntax(format!("non-finite float literal `{f}`"))
                })?;
                Ok(Expr::Literal(Value::Number(num)))
            }
            Some(Token::Str(s)) => Ok(Expr::Literal(Value::String(s))),
            Some(Token::LParen) => {
                let inner = self.parse_or()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return Err(RunnerError::ExpressionSyntax(
                        "expected closing `)`".to_string(),
                    ));
                }
                Ok(inner)
            }
            Some(Token::Ident(name)) => {
                if matches!(self.peek(), Some(Token::LParen)) {
                    self.next();
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(Token::RParen)) {
                        loop {
                            args.push(self.parse_or()?);
                            match self.peek() {
                                Some(Token::Comma) => {
                                    self.next();
                                }
                                Some(Token::RParen) => break,
                                other => {
                                    return Err(RunnerError::ExpressionSyntax(format!(
                                        "expected `,` or `)` in call to `{name}`, got `{other:?}`"
                                    )));
                                }
                            }
                        }
                    }
                    self.next(); // consume RParen
                    Ok(Expr::Call { name, args })
                } else {
                    Ok(Expr::ContextVar(name))
                }
            }
            other => Err(RunnerError::ExpressionSyntax(format!(
                "expected primary expression, got `{other:?}`"
            ))),
        }
    }
}

fn ast_has_status_fn(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(_) | Expr::ContextVar(_) => false,
        Expr::Call { name, args } => {
            matches!(
                name.to_ascii_lowercase().as_str(),
                "success" | "failure" | "always" | "cancelled"
            ) || args.iter().any(ast_has_status_fn)
        }
        Expr::Property { target, .. } | Expr::Wildcard { target } | Expr::Not(target) => {
            ast_has_status_fn(target)
        }
        Expr::Index { target, index } => ast_has_status_fn(target) || ast_has_status_fn(index),
        Expr::Binary { lhs, rhs, .. } => ast_has_status_fn(lhs) || ast_has_status_fn(rhs),
    }
}

// ---------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------

fn eval_ast(expr: &Expr, ctx: &EvalContext) -> Result<Value, RunnerError> {
    match expr {
        Expr::Literal(v) => Ok(v.clone()),
        Expr::ContextVar(name) => resolve_context_root(name, ctx),
        Expr::Property { target, field } => {
            // Support GHA `steps.<id>.outcome`, `steps.<id>.conclusion`, and `needs.<id>.result`
            // seamlessly alongside direct `steps.<id>` / `needs.<id>` string maps.
            if let Expr::Property {
                target: root_box,
                field: entry_id,
            } = target.as_ref()
            {
                if let Expr::ContextVar(root_name) = root_box.as_ref() {
                    if let Some(val) =
                        resolve_nested_status_shorthand(root_name, entry_id, field, ctx)
                    {
                        return Ok(val);
                    }
                }
            }
            let base = eval_ast(target, ctx)?;
            Ok(deref_property(&base, field))
        }
        Expr::Wildcard { target } => {
            let base = eval_ast(target, ctx)?;
            Ok(match base {
                Value::Array(arr) => Value::Array(arr),
                Value::Object(map) => Value::Array(map.into_values().collect()),
                _ => Value::Array(Vec::new()),
            })
        }
        Expr::Index { target, index } => {
            let base = eval_ast(target, ctx)?;
            let idx = eval_ast(index, ctx)?;
            Ok(deref_index(&base, &idx))
        }
        Expr::Not(inner) => {
            let val = eval_ast(inner, ctx)?;
            Ok(Value::Bool(!is_truthy(&val)))
        }
        Expr::Binary { op, lhs, rhs } => match op {
            BinOp::Or => {
                let left = eval_ast(lhs, ctx)?;
                if is_truthy(&left) {
                    Ok(left)
                } else {
                    eval_ast(rhs, ctx)
                }
            }
            BinOp::And => {
                let left = eval_ast(lhs, ctx)?;
                if !is_truthy(&left) {
                    Ok(left)
                } else {
                    eval_ast(rhs, ctx)
                }
            }
            BinOp::Eq => {
                let left = eval_ast(lhs, ctx)?;
                let right = eval_ast(rhs, ctx)?;
                Ok(Value::Bool(gha_equals(&left, &right)))
            }
            BinOp::Ne => {
                let left = eval_ast(lhs, ctx)?;
                let right = eval_ast(rhs, ctx)?;
                Ok(Value::Bool(!gha_equals(&left, &right)))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let left = eval_ast(lhs, ctx)?;
                let right = eval_ast(rhs, ctx)?;
                Ok(Value::Bool(gha_compare(*op, &left, &right)))
            }
        },
        Expr::Call { name, args } => eval_builtin_call(name, args, ctx),
    }
}

fn resolve_context_root(name: &str, ctx: &EvalContext) -> Result<Value, RunnerError> {
    match name.to_ascii_lowercase().as_str() {
        "github" => Ok(ctx.github.clone()),
        "matrix" => Ok(ctx.matrix.clone()),
        "env" => Ok(string_map_to_value(&ctx.env)),
        "inputs" => Ok(string_map_to_value(&ctx.inputs)),
        "needs" => Ok(string_map_to_value(&ctx.needs)),
        "steps" => Ok(string_map_to_value(&ctx.steps)),
        "job" => {
            let mut m = Map::new();
            m.insert("status".to_string(), Value::String(ctx.job_status.clone()));
            Ok(Value::Object(m))
        }
        _ => Err(RunnerError::ExpressionEval(format!(
            "unknown expression context `{name}`"
        ))),
    }
}

fn resolve_nested_status_shorthand(
    root_name: &str,
    entry_id: &str,
    field: &str,
    ctx: &EvalContext,
) -> Option<Value> {
    let root_lower = root_name.to_ascii_lowercase();
    let map = match root_lower.as_str() {
        "steps" => &ctx.steps,
        "needs" => &ctx.needs,
        _ => return None,
    };

    let composite_key = format!("{entry_id}.{field}");
    if let Some(v) = lookup_btree_ci(map, &composite_key) {
        return Some(Value::String(v.clone()));
    }

    let raw = lookup_btree_ci(map, entry_id)?;
    if let Ok(parsed_obj @ Value::Object(_)) = serde_json::from_str::<Value>(raw) {
        return Some(deref_property(&parsed_obj, field));
    }

    let field_lower = field.to_ascii_lowercase();
    if (root_lower == "steps" && (field_lower == "outcome" || field_lower == "conclusion"))
        || (root_lower == "needs" && field_lower == "result")
    {
        return Some(Value::String(raw.clone()));
    }

    None
}

fn lookup_btree_ci<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a String> {
    if let Some(v) = map.get(key) {
        return Some(v);
    }
    map.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

fn string_map_to_value(map: &BTreeMap<String, String>) -> Value {
    let mut out = Map::new();
    for (k, v) in map {
        out.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(out)
}

fn deref_property(base: &Value, field: &str) -> Value {
    match base {
        Value::Object(map) => {
            if let Some(v) = map.get(field) {
                return v.clone();
            }
            map.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(field))
                .map(|(_, v)| v.clone())
                .unwrap_or(Value::Null)
        }
        Value::Array(arr) => {
            // Support GHA array filter projection (`arr.*.field` produces an Array, then `.field` projects each item).
            let projected: Vec<Value> = arr
                .iter()
                .filter_map(|item| match deref_property(item, field) {
                    Value::Null => None,
                    other => Some(other),
                })
                .collect();
            Value::Array(projected)
        }
        _ => Value::Null,
    }
}

fn deref_index(base: &Value, idx: &Value) -> Value {
    match base {
        Value::Object(_) => {
            let key = value_to_gha_string(idx);
            deref_property(base, &key)
        }
        Value::Array(arr) => {
            let Some(i) = value_to_array_index(idx) else {
                return Value::Null;
            };
            arr.get(i).cloned().unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

fn value_to_array_index(idx: &Value) -> Option<usize> {
    match idx {
        Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                usize::try_from(u).ok()
            } else if let Some(f) = n.as_f64() {
                if f >= 0.0 && f.fract() == 0.0 {
                    Some(f as usize)
                } else {
                    None
                }
            } else {
                None
            }
        }
        Value::String(s) => s.trim().parse::<usize>().ok(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// GitHub Actions Coercion & Comparison Rules
// ---------------------------------------------------------------------------

pub(crate) fn is_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub(crate) fn value_to_gha_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).unwrap_or_default(),
    }
}

fn coerce_number(val: &Value) -> f64 {
    match val {
        Value::Null => 0.0,
        Value::Bool(false) => 0.0,
        Value::Bool(true) => 1.0,
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0.0
            } else if let Some(hex_part) = trimmed
                .strip_prefix("0x")
                .or_else(|| trimmed.strip_prefix("0X"))
            {
                u64::from_str_radix(hex_part, 16)
                    .map(|v| v as f64)
                    .unwrap_or(f64::NAN)
            } else {
                trimmed.parse::<f64>().unwrap_or(f64::NAN)
            }
        }
        Value::Array(_) | Value::Object(_) => f64::NAN,
    }
}

fn gha_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Null, _) | (_, Value::Null) => false,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        (Value::String(x), Value::String(y)) => x.to_lowercase() == y.to_lowercase(),
        (Value::Array(_), Value::Array(_)) | (Value::Object(_), Value::Object(_)) => a == b,
        (Value::Array(_) | Value::Object(_), _) | (_, Value::Array(_) | Value::Object(_)) => false,
        _ => {
            let na = coerce_number(a);
            let nb = coerce_number(b);
            !na.is_nan() && !nb.is_nan() && na == nb
        }
    }
}

fn gha_compare(op: BinOp, a: &Value, b: &Value) -> bool {
    if let (Value::String(sa), Value::String(sb)) = (a, b) {
        let la = sa.to_lowercase();
        let lb = sb.to_lowercase();
        return match op {
            BinOp::Lt => la < lb,
            BinOp::Le => la <= lb,
            BinOp::Gt => la > lb,
            BinOp::Ge => la >= lb,
            _ => false,
        };
    }

    if matches!(a, Value::Array(_) | Value::Object(_))
        || matches!(b, Value::Array(_) | Value::Object(_))
    {
        return false;
    }

    let na = coerce_number(a);
    let nb = coerce_number(b);
    if na.is_nan() || nb.is_nan() {
        return false;
    }
    match op {
        BinOp::Lt => na < nb,
        BinOp::Le => na <= nb,
        BinOp::Gt => na > nb,
        BinOp::Ge => na >= nb,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Built-in Functions
// ---------------------------------------------------------------------------

fn eval_builtin_call(
    name: &str,
    arg_exprs: &[Expr],
    ctx: &EvalContext,
) -> Result<Value, RunnerError> {
    let mut args = Vec::with_capacity(arg_exprs.len());
    for expr in arg_exprs {
        args.push(eval_ast(expr, ctx)?);
    }

    match name.to_ascii_lowercase().as_str() {
        "success" => {
            expect_arity(name, &args, 0)?;
            Ok(Value::Bool(ctx.job_status.eq_ignore_ascii_case("success")))
        }
        "failure" => {
            expect_arity(name, &args, 0)?;
            Ok(Value::Bool(ctx.job_status.eq_ignore_ascii_case("failure")))
        }
        "always" => {
            expect_arity(name, &args, 0)?;
            Ok(Value::Bool(true))
        }
        "cancelled" => {
            expect_arity(name, &args, 0)?;
            Ok(Value::Bool(
                ctx.job_status.eq_ignore_ascii_case("cancelled"),
            ))
        }
        "contains" => {
            expect_arity(name, &args, 2)?;
            let search = &args[0];
            let item = &args[1];
            let found = match search {
                Value::Array(arr) => arr.iter().any(|elem| gha_equals(elem, item)),
                _ => {
                    let haystack = value_to_gha_string(search).to_lowercase();
                    let needle = value_to_gha_string(item).to_lowercase();
                    haystack.contains(&needle)
                }
            };
            Ok(Value::Bool(found))
        }
        "startswith" => {
            expect_arity(name, &args, 2)?;
            let s = value_to_gha_string(&args[0]).to_lowercase();
            let prefix = value_to_gha_string(&args[1]).to_lowercase();
            Ok(Value::Bool(s.starts_with(&prefix)))
        }
        "endswith" => {
            expect_arity(name, &args, 2)?;
            let s = value_to_gha_string(&args[0]).to_lowercase();
            let suffix = value_to_gha_string(&args[1]).to_lowercase();
            Ok(Value::Bool(s.ends_with(&suffix)))
        }
        "format" => {
            if args.is_empty() {
                return Err(RunnerError::ExpressionEval(
                    "`format` requires at least 1 argument".to_string(),
                ));
            }
            let template = value_to_gha_string(&args[0]);
            let formatted = eval_format_string(&template, &args[1..])?;
            Ok(Value::String(formatted))
        }
        "join" => {
            if args.is_empty() || args.len() > 2 {
                return Err(RunnerError::ExpressionEval(format!(
                    "`join` expects 1 or 2 arguments, got {}",
                    args.len()
                )));
            }
            let sep = if args.len() == 2 {
                value_to_gha_string(&args[1])
            } else {
                ",".to_string()
            };
            let joined = match &args[0] {
                Value::Array(arr) => arr
                    .iter()
                    .map(value_to_gha_string)
                    .collect::<Vec<_>>()
                    .join(&sep),
                other => value_to_gha_string(other),
            };
            Ok(Value::String(joined))
        }
        "tojson" => {
            expect_arity(name, &args, 1)?;
            let pretty = serde_json::to_string_pretty(&args[0])?;
            Ok(Value::String(pretty))
        }
        "fromjson" => {
            expect_arity(name, &args, 1)?;
            let raw = value_to_gha_string(&args[0]);
            let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
                RunnerError::ExpressionEval(format!("`fromJSON` failed to parse JSON: {e}"))
            })?;
            Ok(parsed)
        }
        "hashfiles" => {
            if args.is_empty() {
                return Err(RunnerError::ExpressionEval(
                    "`hashFiles` requires at least 1 path pattern".to_string(),
                ));
            }
            let root = ctx.workspace_root.as_deref().ok_or_else(|| {
                RunnerError::ExpressionEval(
                    "`hashFiles` requires `workspace_root` to be set on `EvalContext`".to_string(),
                )
            })?;
            let patterns: Vec<String> = args.iter().map(value_to_gha_string).collect();
            let digest = eval_hash_files(root, &patterns)?;
            Ok(Value::String(digest))
        }
        _ => Err(RunnerError::ExpressionEval(format!(
            "unknown built-in function `{name}`"
        ))),
    }
}

fn expect_arity(name: &str, args: &[Value], expected: usize) -> Result<(), RunnerError> {
    if args.len() != expected {
        return Err(RunnerError::ExpressionEval(format!(
            "function `{name}` expects {expected} arguments, got {}",
            args.len()
        )));
    }
    Ok(())
}

fn eval_format_string(template: &str, args: &[Value]) -> Result<String, RunnerError> {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len());
    let mut i = 0usize;

    while i < chars.len() {
        match chars[i] {
            '{' => {
                if i + 1 < chars.len() && chars[i + 1] == '{' {
                    out.push('{');
                    i += 2;
                    continue;
                }
                i += 1;
                let idx_start = i;
                while i < chars.len() && chars[i] != '}' {
                    i += 1;
                }
                if i >= chars.len() {
                    return Err(RunnerError::ExpressionEval(
                        "unclosed `{` in `format` string".to_string(),
                    ));
                }
                let idx_str: String = chars[idx_start..i].iter().collect();
                let idx = idx_str.parse::<usize>().map_err(|_| {
                    RunnerError::ExpressionEval(format!(
                        "invalid placeholder `{{{idx_str}}}` in `format` string"
                    ))
                })?;
                let val = args.get(idx).ok_or_else(|| {
                    RunnerError::ExpressionEval(format!(
                        "`format` placeholder `{{{idx}}}` out of bounds for {} arguments",
                        args.len()
                    ))
                })?;
                out.push_str(&value_to_gha_string(val));
                i += 1; // consume '}'
            }
            '}' => {
                if i + 1 < chars.len() && chars[i + 1] == '}' {
                    out.push('}');
                    i += 2;
                } else {
                    return Err(RunnerError::ExpressionEval(
                        "unescaped `}` in `format` string".to_string(),
                    ));
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }

    Ok(out)
}

fn eval_hash_files(workspace_root: &Path, patterns: &[String]) -> Result<String, RunnerError> {
    if !workspace_root.exists() || !workspace_root.is_dir() {
        return Err(RunnerError::ExpressionEval(format!(
            "workspace_root `{}` does not exist or is not a directory",
            workspace_root.display()
        )));
    }
    let canon_root = fs::canonicalize(workspace_root)?;

    let mut parsed_patterns = Vec::with_capacity(patterns.len());
    for raw_pat in patterns {
        let trimmed = raw_pat.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (negated, pat_body) = if let Some(rest) = trimmed.strip_prefix('!') {
            (true, rest.trim())
        } else {
            (false, trimmed)
        };
        let normalized = normalize_rel_pattern(pat_body)?;
        parsed_patterns.push((negated, normalized));
    }

    if parsed_patterns.is_empty() {
        return Ok(String::new());
    }

    let mut all_files = BTreeMap::new();
    collect_workspace_files(&canon_root, &canon_root, &mut all_files)?;

    let mut selected = BTreeMap::new();
    for (rel_path, abs_path) in &all_files {
        let mut matched = false;
        for (negated, pat) in &parsed_patterns {
            if glob_matches(pat, rel_path) {
                matched = !*negated;
            }
        }
        if matched {
            selected.insert(rel_path.clone(), abs_path.clone());
        }
    }

    if selected.is_empty() {
        return Ok(String::new());
    }

    if selected.len() == 1 {
        let (_, path) = selected.iter().next().expect("checked len == 1");
        let bytes = fs::read(path)?;
        return Ok(sha256_hex(&bytes));
    }

    let mut outer = Sha256::new();
    for path in selected.values() {
        let bytes = fs::read(path)?;
        let inner = Sha256::digest(&bytes);
        outer.update(inner);
    }
    Ok(hex::encode(outer.finalize()))
}

fn normalize_rel_pattern(raw: &str) -> Result<String, RunnerError> {
    let unified = raw.replace('\\', "/");
    let stripped = unified.strip_prefix("./").unwrap_or(&unified);
    if stripped.starts_with('/') {
        return Err(RunnerError::ExpressionEval(format!(
            "`hashFiles` pattern `{raw}` must be relative to workspace_root"
        )));
    }
    let path = Path::new(stripped);
    for comp in path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(RunnerError::ExpressionEval(format!(
                "`hashFiles` pattern `{raw}` must not traverse outside workspace_root"
            )));
        }
    }
    Ok(stripped.to_string())
}

fn collect_workspace_files(
    canon_root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), RunnerError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.file_type().is_dir() {
            collect_workspace_files(canon_root, &path, out)?;
        } else if meta.file_type().is_file() {
            let canon = fs::canonicalize(&path)?;
            if !canon.starts_with(canon_root) {
                continue;
            }
            if let Ok(rel) = canon.strip_prefix(canon_root) {
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.insert(rel_str, canon);
            }
        }
    }
    Ok(())
}

/// Maximum number of DP cells evaluated by [`glob_segments_match`] to prevent ReDoS.
const MAX_GLOB_DP_CELLS: usize = 65_536;

/// Matches a normalized relative glob `pattern` against a slash-separated path `text`
/// in bounded polynomial time (collapsing consecutive `**` segments and using iterative DP).
pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let txt_segs: Vec<&str> = text.split('/').filter(|s| !s.is_empty()).collect();
    glob_segments_match(&pat_segs, &txt_segs)
}

fn glob_segments_match(pat: &[&str], txt: &[&str]) -> bool {
    let mut collapsed: Vec<&str> = Vec::with_capacity(pat.len());
    for &seg in pat {
        if seg == "**" && collapsed.last() == Some(&"**") {
            continue;
        }
        collapsed.push(seg);
    }

    let m = collapsed.len();
    let n = txt.len();
    if (m + 1).saturating_mul(n + 1) > MAX_GLOB_DP_CELLS {
        return false;
    }

    // Iterative dynamic programming: `dp[j]` indicates whether `collapsed[..i]` matches `txt[..j]`.
    let mut dp = vec![false; n + 1];
    dp[0] = true;

    for &p_seg in &collapsed {
        let mut next = vec![false; n + 1];
        if p_seg == "**" {
            let mut seen_true = false;
            for j in 0..=n {
                if dp[j] {
                    seen_true = true;
                }
                next[j] = seen_true;
            }
        } else {
            for j in 0..n {
                if dp[j] && segment_wildcard_match(p_seg, txt[j]) {
                    next[j + 1] = true;
                }
            }
        }
        dp = next;
    }

    dp[n]
}

fn segment_wildcard_match(pat: &str, txt: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = txt.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}
