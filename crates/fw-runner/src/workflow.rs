//! GitHub Actions YAML/JSON workflow parser and cycle-rejecting topological DAG scheduler.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::RunnerError;

/// Parsed GitHub Actions workflow specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowSpec {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub jobs: BTreeMap<String, JobSpec>,
}

/// Parsed GitHub Actions job specification within a [`WorkflowSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSpec {
    #[serde(default, alias = "runs-on")]
    pub runs_on: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default, alias = "if")]
    pub if_cond: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub steps: Vec<StepSpec>,
}

/// Parsed step specification within a [`JobSpec`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepSpec {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, alias = "if")]
    pub if_cond: Option<String>,
    #[serde(default)]
    pub run: Option<String>,
    #[serde(default)]
    pub uses: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, alias = "continue-on-error")]
    pub continue_on_error: bool,
}

/// Parses a GitHub Actions workflow from either a JSON document or an indent-aware
/// GitHub Actions `.yml` / `.yaml` string.
pub fn parse_workflow_str(raw: &str) -> Result<WorkflowSpec, RunnerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RunnerError::WorkflowParse(
            "workflow definition must not be empty".to_string(),
        ));
    }

    let root_val = if trimmed.starts_with('{') {
        serde_json::from_str::<Value>(trimmed)
            .map_err(|e| RunnerError::WorkflowParse(format!("invalid JSON workflow syntax: {e}")))?
    } else {
        parse_yaml_to_value(raw)?
    };

    workflow_from_value(&root_val)
}

/// Computes a deterministic topological execution order across `spec.jobs` using
/// Kahn's algorithm, rejecting unknown `needs` targets, self-dependencies, and cycles.
pub fn topological_job_order(spec: &WorkflowSpec) -> Result<Vec<String>, RunnerError> {
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for job_id in spec.jobs.keys() {
        in_degree.insert(job_id.clone(), 0);
        dependents.insert(job_id.clone(), Vec::new());
    }

    for (job_id, job) in &spec.jobs {
        let mut unique_deps = BTreeSet::new();
        for dep in &job.needs {
            if dep == job_id {
                return Err(RunnerError::WorkflowDag(format!(
                    "job `{job_id}` cannot depend on itself"
                )));
            }
            if !spec.jobs.contains_key(dep) {
                return Err(RunnerError::WorkflowDag(format!(
                    "job `{job_id}` depends on missing job `{dep}`"
                )));
            }
            unique_deps.insert(dep.clone());
        }

        for dep in unique_deps {
            if let Some(deg) = in_degree.get_mut(job_id) {
                *deg += 1;
            }
            if let Some(children) = dependents.get_mut(&dep) {
                children.push(job_id.clone());
            }
        }
    }

    let mut ready: BTreeSet<String> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(job_id, _)| job_id.clone())
        .collect();

    let mut ordered = Vec::with_capacity(spec.jobs.len());
    while let Some(next_job) = ready.pop_first() {
        ordered.push(next_job.clone());
        if let Some(children) = dependents.get(&next_job) {
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(child.clone());
                    }
                }
            }
        }
    }

    if ordered.len() != spec.jobs.len() {
        let cycle_nodes: Vec<String> = in_degree
            .into_iter()
            .filter(|&(_, deg)| deg > 0)
            .map(|(job_id, _)| job_id)
            .collect();
        return Err(RunnerError::WorkflowDag(format!(
            "dependency cycle detected among jobs: {}",
            cycle_nodes.join(", ")
        )));
    }

    Ok(ordered)
}

// ---------------------------------------------------------------------------
// Value -> WorkflowSpec Converter
// ---------------------------------------------------------------------------

fn workflow_from_value(root: &Value) -> Result<WorkflowSpec, RunnerError> {
    let root_obj = root.as_object().ok_or_else(|| {
        RunnerError::WorkflowParse("workflow root must be a YAML/JSON mapping".to_string())
    })?;

    let name = root_obj
        .get("name")
        .and_then(scalar_to_opt_string)
        .unwrap_or_else(|| "workflow".to_string());

    let env = match root_obj.get("env") {
        Some(v) if !v.is_null() => parse_env_map(v, "workflow.env")?,
        _ => BTreeMap::new(),
    };

    let jobs_val = root_obj.get("jobs").ok_or_else(|| {
        RunnerError::WorkflowParse("workflow is missing required `jobs` mapping".to_string())
    })?;
    let jobs_obj = jobs_val.as_object().ok_or_else(|| {
        RunnerError::WorkflowParse("`jobs` must be a mapping of job_id -> JobSpec".to_string())
    })?;
    if jobs_obj.is_empty() {
        return Err(RunnerError::WorkflowParse(
            "`jobs` must define at least one job".to_string(),
        ));
    }

    let mut jobs = BTreeMap::new();
    for (job_id, job_val) in jobs_obj {
        if job_id.trim().is_empty() {
            return Err(RunnerError::WorkflowParse(
                "job identifier must not be empty".to_string(),
            ));
        }
        jobs.insert(job_id.clone(), parse_job_spec(job_id, job_val)?);
    }

    Ok(WorkflowSpec { name, env, jobs })
}

fn parse_job_spec(job_id: &str, val: &Value) -> Result<JobSpec, RunnerError> {
    let obj = val.as_object().ok_or_else(|| {
        RunnerError::WorkflowParse(format!("job `{job_id}` definition must be a mapping"))
    })?;

    let runs_on = match obj.get("runs-on").or_else(|| obj.get("runs_on")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(scalar_to_opt_string)
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Null) | None => "ubuntu-latest".to_string(),
        Some(other) => {
            return Err(RunnerError::WorkflowParse(format!(
                "job `{job_id}` has invalid `runs-on`: {other}"
            )));
        }
    };

    let needs = match obj.get("needs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Vec::new()
            } else {
                vec![s.trim().to_string()]
            }
        }
        Some(Value::Array(arr)) => {
            let mut list = Vec::with_capacity(arr.len());
            for item in arr {
                let s = scalar_to_opt_string(item).ok_or_else(|| {
                    RunnerError::WorkflowParse(format!(
                        "job `{job_id}` has non-string entry in `needs`"
                    ))
                })?;
                if !s.trim().is_empty() {
                    list.push(s.trim().to_string());
                }
            }
            list
        }
        Some(other) => {
            return Err(RunnerError::WorkflowParse(format!(
                "job `{job_id}` has invalid `needs`: {other}"
            )));
        }
    };

    let if_cond = obj
        .get("if")
        .or_else(|| obj.get("if_cond"))
        .and_then(scalar_to_opt_string);

    let env = match obj.get("env") {
        Some(v) if !v.is_null() => parse_env_map(v, &format!("jobs.{job_id}.env"))?,
        _ => BTreeMap::new(),
    };

    let steps_val = obj.get("steps").ok_or_else(|| {
        RunnerError::WorkflowParse(format!("job `{job_id}` is missing `steps` list"))
    })?;
    let steps_arr = steps_val.as_array().ok_or_else(|| {
        RunnerError::WorkflowParse(format!("`jobs.{job_id}.steps` must be a sequence"))
    })?;

    let mut steps = Vec::with_capacity(steps_arr.len());
    for (idx, step_val) in steps_arr.iter().enumerate() {
        steps.push(parse_step_spec(job_id, idx, step_val)?);
    }

    Ok(JobSpec {
        runs_on,
        needs,
        if_cond,
        env,
        steps,
    })
}

fn parse_step_spec(job_id: &str, idx: usize, val: &Value) -> Result<StepSpec, RunnerError> {
    let obj = val.as_object().ok_or_else(|| {
        RunnerError::WorkflowParse(format!("step #{idx} in job `{job_id}` must be a mapping"))
    })?;

    let id = obj.get("id").and_then(scalar_to_opt_string);
    let name = obj.get("name").and_then(scalar_to_opt_string);
    let if_cond = obj
        .get("if")
        .or_else(|| obj.get("if_cond"))
        .and_then(scalar_to_opt_string);
    let run = match obj.get("run") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Null) | None => None,
        Some(other) => scalar_to_opt_string(other),
    };
    let uses = obj.get("uses").and_then(scalar_to_opt_string);

    if run.is_none() && uses.is_none() {
        return Err(RunnerError::WorkflowParse(format!(
            "step #{idx} in job `{job_id}` must specify `run` or `uses`"
        )));
    }

    let env = match obj.get("env") {
        Some(v) if !v.is_null() => parse_env_map(v, &format!("jobs.{job_id}.steps[{idx}].env"))?,
        _ => BTreeMap::new(),
    };

    let continue_on_error = match obj
        .get("continue-on-error")
        .or_else(|| obj.get("continue_on_error"))
    {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.trim().eq_ignore_ascii_case("true"),
        Some(other) => {
            return Err(RunnerError::WorkflowParse(format!(
                "invalid `continue-on-error` on step #{idx} in job `{job_id}`: {other}"
            )));
        }
    };

    Ok(StepSpec {
        id,
        name,
        if_cond,
        run,
        uses,
        env,
        continue_on_error,
    })
}

fn parse_env_map(val: &Value, ctx_path: &str) -> Result<BTreeMap<String, String>, RunnerError> {
    let obj = val.as_object().ok_or_else(|| {
        RunnerError::WorkflowParse(format!("`{ctx_path}` must be a key-value mapping"))
    })?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let rendered = match v {
            Value::Null => String::new(),
            Value::String(s) => s.clone(),
            Value::Bool(b) => b.to_string(),
            Value::Number(n) => n.to_string(),
            other => {
                return Err(RunnerError::WorkflowParse(format!(
                    "`{ctx_path}.{k}` must be a scalar env value, got {other}"
                )));
            }
        };
        out.insert(k.clone(), rendered);
    }
    Ok(out)
}

fn scalar_to_opt_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Indent-Aware GitHub Actions YAML Subset Parser
// ---------------------------------------------------------------------------

/// Maximum permitted nesting depth for YAML block structures and inline flow collections.
pub const MAX_YAML_NESTING_DEPTH: usize = 64;

#[derive(Debug, Clone)]
struct RawLine<'a> {
    line_no: usize,
    indent: usize,
    raw_after_indent: &'a str,
    is_blank_or_comment: bool,
}

fn parse_yaml_to_value(raw: &str) -> Result<Value, RunnerError> {
    let mut lines = Vec::new();
    for (idx, full_line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let line = full_line.strip_suffix('\r').unwrap_or(full_line);

        let mut indent = 0usize;
        for b in line.bytes() {
            match b {
                b' ' => indent += 1,
                b'\t' => {
                    return Err(RunnerError::WorkflowParse(format!(
                        "tab indentation is not permitted in YAML (line {line_no})"
                    )));
                }
                _ => break,
            }
        }

        let rest = &line[indent..];
        let trimmed = rest.trim();
        if indent == 0 && (trimmed == "---" || trimmed == "...") {
            lines.push(RawLine {
                line_no,
                indent,
                raw_after_indent: "",
                is_blank_or_comment: true,
            });
            continue;
        }

        let is_blank_or_comment = trimmed.is_empty() || trimmed.starts_with('#');
        lines.push(RawLine {
            line_no,
            indent,
            raw_after_indent: rest,
            is_blank_or_comment,
        });
    }

    let mut pos = 0usize;
    skip_ignorable(&lines, &mut pos);
    if pos >= lines.len() {
        return Err(RunnerError::WorkflowParse(
            "YAML document contains no content".to_string(),
        ));
    }

    let root_indent = lines[pos].indent;
    let val = parse_block_node(&lines, &mut pos, root_indent, 0)?;
    skip_ignorable(&lines, &mut pos);
    if pos < lines.len() {
        return Err(RunnerError::WorkflowParse(format!(
            "unexpected trailing YAML content on line {}",
            lines[pos].line_no
        )));
    }
    Ok(val)
}

fn skip_ignorable(lines: &[RawLine<'_>], pos: &mut usize) {
    while *pos < lines.len() && lines[*pos].is_blank_or_comment {
        *pos += 1;
    }
}

fn parse_block_node(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    expected_indent: usize,
    depth: usize,
) -> Result<Value, RunnerError> {
    skip_ignorable(lines, pos);
    if *pos >= lines.len() {
        return Ok(Value::Null);
    }
    if depth >= MAX_YAML_NESTING_DEPTH {
        return Err(RunnerError::WorkflowParse(format!(
            "YAML exceeded maximum nesting depth ({MAX_YAML_NESTING_DEPTH}) on line {}",
            lines[*pos].line_no
        )));
    }

    let cleaned = strip_inline_comment(lines[*pos].raw_after_indent).trim_end();
    if is_sequence_item_prefix(cleaned) {
        parse_sequence(lines, pos, expected_indent, depth + 1)
    } else {
        parse_mapping(lines, pos, expected_indent, depth + 1)
    }
}

fn is_sequence_item_prefix(s: &str) -> bool {
    s == "-" || s.starts_with("- ")
}

fn parse_sequence(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    seq_indent: usize,
    depth: usize,
) -> Result<Value, RunnerError> {
    let mut items = Vec::new();

    loop {
        skip_ignorable(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        let line = &lines[*pos];
        if line.indent < seq_indent {
            break;
        }
        if line.indent > seq_indent {
            return Err(RunnerError::WorkflowParse(format!(
                "unexpected sequence indentation on line {} (expected {seq_indent}, got {})",
                line.line_no, line.indent
            )));
        }

        let cleaned = strip_inline_comment(line.raw_after_indent).trim_end();
        if !is_sequence_item_prefix(cleaned) {
            break;
        }

        let after_dash_raw = if cleaned == "-" {
            ""
        } else {
            &line.raw_after_indent[2..]
        };
        let extra_spaces = after_dash_raw.bytes().take_while(|&b| b == b' ').count();
        let inline_content = strip_inline_comment(&after_dash_raw[extra_spaces..]).trim_end();
        let item_col = seq_indent + 2 + extra_spaces;
        let current_line_no = line.line_no;
        *pos += 1;

        if inline_content.is_empty() {
            skip_ignorable(lines, pos);
            if *pos >= lines.len() || lines[*pos].indent <= seq_indent {
                items.push(Value::Null);
            } else {
                let child_indent = lines[*pos].indent;
                items.push(parse_block_node(lines, pos, child_indent, depth + 1)?);
            }
            continue;
        }

        if let Some((key, rest)) = split_mapping_key_value(inline_content, current_line_no)? {
            let mut map = Map::new();
            let first_val = parse_key_rhs(lines, pos, item_col, rest, current_line_no, depth + 1)?;
            map.insert(key, first_val);

            skip_ignorable(lines, pos);
            if *pos < lines.len() && lines[*pos].indent > seq_indent {
                let map_indent = lines[*pos].indent;
                parse_mapping_entries_into(lines, pos, map_indent, &mut map, depth + 1)?;
            }
            items.push(Value::Object(map));
        } else {
            items.push(parse_inline_value(inline_content, current_line_no, depth)?);
        }
    }

    Ok(Value::Array(items))
}

fn parse_mapping(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    map_indent: usize,
    depth: usize,
) -> Result<Value, RunnerError> {
    let mut map = Map::new();
    parse_mapping_entries_into(lines, pos, map_indent, &mut map, depth)?;
    Ok(Value::Object(map))
}

fn parse_mapping_entries_into(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    map_indent: usize,
    map: &mut Map<String, Value>,
    depth: usize,
) -> Result<(), RunnerError> {
    if depth >= MAX_YAML_NESTING_DEPTH {
        let line_no = lines.get(*pos).map(|l| l.line_no).unwrap_or(0);
        return Err(RunnerError::WorkflowParse(format!(
            "YAML exceeded maximum nesting depth ({MAX_YAML_NESTING_DEPTH}) on line {line_no}"
        )));
    }
    loop {
        skip_ignorable(lines, pos);
        if *pos >= lines.len() {
            break;
        }
        let line = &lines[*pos];
        if line.indent < map_indent {
            break;
        }
        if line.indent > map_indent {
            return Err(RunnerError::WorkflowParse(format!(
                "unexpected mapping indentation on line {} (expected {map_indent}, got {})",
                line.line_no, line.indent
            )));
        }

        let cleaned = strip_inline_comment(line.raw_after_indent).trim_end();
        if is_sequence_item_prefix(cleaned) {
            break;
        }

        let Some((key, rest)) = split_mapping_key_value(cleaned, line.line_no)? else {
            return Err(RunnerError::WorkflowParse(format!(
                "expected `key: value` mapping entry on line {}",
                line.line_no
            )));
        };

        let line_no = line.line_no;
        *pos += 1;
        let val = parse_key_rhs(lines, pos, map_indent, rest, line_no, depth + 1)?;
        map.insert(key, val);
    }
    Ok(())
}

fn parse_key_rhs(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    parent_indent: usize,
    rest: &str,
    line_no: usize,
    depth: usize,
) -> Result<Value, RunnerError> {
    if depth >= MAX_YAML_NESTING_DEPTH {
        return Err(RunnerError::WorkflowParse(format!(
            "YAML exceeded maximum nesting depth ({MAX_YAML_NESTING_DEPTH}) on line {line_no}"
        )));
    }
    let trimmed = rest.trim();
    if let Some(block_style) = parse_block_scalar_header(trimmed) {
        return Ok(Value::String(collect_block_scalar(
            lines,
            pos,
            parent_indent,
            block_style,
        )));
    }

    if !trimmed.is_empty() {
        return parse_inline_value(trimmed, line_no, depth);
    }

    skip_ignorable(lines, pos);
    if *pos >= lines.len() {
        return Ok(Value::Null);
    }

    let next = &lines[*pos];
    let next_cleaned = strip_inline_comment(next.raw_after_indent).trim_end();
    if next.indent > parent_indent {
        return parse_block_node(lines, pos, next.indent, depth + 1);
    }
    if next.indent == parent_indent && is_sequence_item_prefix(next_cleaned) {
        return parse_sequence(lines, pos, next.indent, depth + 1);
    }

    Ok(Value::Null)
}

#[derive(Debug, Clone, Copy)]
enum BlockScalarStyle {
    LiteralClip,
    LiteralStrip,
    LiteralKeep,
    FoldedClip,
    FoldedStrip,
    FoldedKeep,
}

fn parse_block_scalar_header(s: &str) -> Option<BlockScalarStyle> {
    match s {
        "|" => Some(BlockScalarStyle::LiteralClip),
        "|-" => Some(BlockScalarStyle::LiteralStrip),
        "|+" => Some(BlockScalarStyle::LiteralKeep),
        ">" => Some(BlockScalarStyle::FoldedClip),
        ">-" => Some(BlockScalarStyle::FoldedStrip),
        ">+" => Some(BlockScalarStyle::FoldedKeep),
        _ => None,
    }
}

fn collect_block_scalar(
    lines: &[RawLine<'_>],
    pos: &mut usize,
    parent_indent: usize,
    style: BlockScalarStyle,
) -> String {
    let start = *pos;
    let mut end = start;
    let mut min_content_indent: Option<usize> = None;

    while end < lines.len() {
        let l = &lines[end];
        let is_empty_line = l.raw_after_indent.is_empty();
        if is_empty_line {
            end += 1;
            continue;
        }
        if l.indent <= parent_indent {
            break;
        }
        min_content_indent = Some(match min_content_indent {
            Some(cur) => cur.min(l.indent),
            None => l.indent,
        });
        end += 1;
    }

    *pos = end;
    let Some(block_indent) = min_content_indent else {
        return String::new();
    };

    let mut raw_block_lines: Vec<String> = Vec::with_capacity(end - start);
    for l in &lines[start..end] {
        if l.raw_after_indent.is_empty() {
            let extra = l.indent.saturating_sub(block_indent);
            raw_block_lines.push(" ".repeat(extra));
        } else {
            let extra = l.indent.saturating_sub(block_indent);
            let mut s = String::with_capacity(extra + l.raw_after_indent.len());
            for _ in 0..extra {
                s.push(' ');
            }
            s.push_str(l.raw_after_indent);
            raw_block_lines.push(s);
        }
    }

    let trailing_empty_count = raw_block_lines
        .iter()
        .rev()
        .take_while(|s| s.is_empty())
        .count();
    let content_end = raw_block_lines.len() - trailing_empty_count;
    let core = &raw_block_lines[..content_end];

    if core.is_empty() {
        return String::new();
    }

    let body = match style {
        BlockScalarStyle::LiteralClip
        | BlockScalarStyle::LiteralStrip
        | BlockScalarStyle::LiteralKeep => core.join("\n"),
        BlockScalarStyle::FoldedClip
        | BlockScalarStyle::FoldedStrip
        | BlockScalarStyle::FoldedKeep => fold_lines(core),
    };

    match style {
        BlockScalarStyle::LiteralStrip | BlockScalarStyle::FoldedStrip => body,
        BlockScalarStyle::LiteralClip | BlockScalarStyle::FoldedClip => format!("{body}\n"),
        BlockScalarStyle::LiteralKeep | BlockScalarStyle::FoldedKeep => {
            let mut out = body;
            for _ in 0..=trailing_empty_count {
                out.push('\n');
            }
            out
        }
    }
}

fn fold_lines(lines: &[String]) -> String {
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            if line.is_empty() || lines[idx - 1].is_empty() {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(line);
    }
    out
}

fn split_mapping_key_value(s: &str, line_no: usize) -> Result<Option<(String, &str)>, RunnerError> {
    let trimmed = s.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('[') || trimmed.starts_with('{') {
        return Ok(None);
    }

    if let Some(rest_after_open) = trimmed.strip_prefix('"') {
        let (key, consumed) = parse_double_quoted_prefix(rest_after_open, line_no)?;
        let after_quote = &rest_after_open[consumed..];
        let after_ws = after_quote.trim_start();
        if let Some(after_colon) = after_ws.strip_prefix(':') {
            if after_colon.is_empty() || after_colon.starts_with(' ') {
                return Ok(Some((key, after_colon)));
            }
        }
        return Ok(None);
    }

    if let Some(rest_after_open) = trimmed.strip_prefix('\'') {
        let (key, consumed) = parse_single_quoted_prefix(rest_after_open, line_no)?;
        let after_quote = &rest_after_open[consumed..];
        let after_ws = after_quote.trim_start();
        if let Some(after_colon) = after_ws.strip_prefix(':') {
            if after_colon.is_empty() || after_colon.starts_with(' ') {
                return Ok(Some((key, after_colon)));
            }
        }
        return Ok(None);
    }

    let bytes = trimmed.as_bytes();
    let mut depth = 0usize;
    for i in 0..bytes.len() {
        match bytes[i] {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && (i + 1 == bytes.len() || bytes[i + 1] == b' ') => {
                let raw_key = trimmed[..i].trim();
                if raw_key.is_empty() {
                    return Err(RunnerError::WorkflowParse(format!(
                        "empty mapping key on line {line_no}"
                    )));
                }
                return Ok(Some((raw_key.to_string(), &trimmed[i + 1..])));
            }
            _ => {}
        }
    }

    Ok(None)
}

fn parse_inline_value(s: &str, line_no: usize, depth: usize) -> Result<Value, RunnerError> {
    if depth >= MAX_YAML_NESTING_DEPTH {
        return Err(RunnerError::WorkflowParse(format!(
            "YAML inline value exceeded maximum nesting depth ({MAX_YAML_NESTING_DEPTH}) on line {line_no}"
        )));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed == "~" || trimmed == "null" {
        return Ok(Value::Null);
    }
    if trimmed == "true" {
        return Ok(Value::Bool(true));
    }
    if trimmed == "false" {
        return Ok(Value::Bool(false));
    }

    if let Some(inner) = trimmed.strip_prefix('"') {
        let (decoded, consumed) = parse_double_quoted_prefix(inner, line_no)?;
        if !inner[consumed..].trim().is_empty() {
            return Err(RunnerError::WorkflowParse(format!(
                "unexpected characters after double-quoted string on line {line_no}"
            )));
        }
        return Ok(Value::String(decoded));
    }

    if let Some(inner) = trimmed.strip_prefix('\'') {
        let (decoded, consumed) = parse_single_quoted_prefix(inner, line_no)?;
        if !inner[consumed..].trim().is_empty() {
            return Err(RunnerError::WorkflowParse(format!(
                "unexpected characters after single-quoted string on line {line_no}"
            )));
        }
        return Ok(Value::String(decoded));
    }

    if let Some(body) = trimmed.strip_prefix('[') {
        let inside = body.strip_suffix(']').ok_or_else(|| {
            RunnerError::WorkflowParse(format!("unclosed flow sequence `[` on line {line_no}"))
        })?;
        let parts = split_flow_items(inside, line_no)?;
        let mut arr = Vec::with_capacity(parts.len());
        for part in parts {
            arr.push(parse_inline_value(part, line_no, depth + 1)?);
        }
        return Ok(Value::Array(arr));
    }

    if let Some(body) = trimmed.strip_prefix('{') {
        if !trimmed.starts_with("${{") {
            let inside = body.strip_suffix('}').ok_or_else(|| {
                RunnerError::WorkflowParse(format!("unclosed flow mapping `{{` on line {line_no}"))
            })?;
            let parts = split_flow_items(inside, line_no)?;
            let mut map = Map::new();
            for part in parts {
                let Some((k, v_raw)) = split_mapping_key_value(part, line_no)? else {
                    return Err(RunnerError::WorkflowParse(format!(
                        "invalid flow mapping entry `{part}` on line {line_no}"
                    )));
                };
                map.insert(k, parse_inline_value(v_raw, line_no, depth + 1)?);
            }
            return Ok(Value::Object(map));
        }
    }

    if let Ok(n) = trimmed.parse::<i64>() {
        return Ok(Value::Number(Number::from(n)));
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        if let Some(num) = Number::from_f64(f) {
            return Ok(Value::Number(num));
        }
    }

    Ok(Value::String(trimmed.to_string()))
}

fn split_flow_items(inside: &str, line_no: usize) -> Result<Vec<&str>, RunnerError> {
    let trimmed = inside.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }

    let bytes = inside.as_bytes();
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }

        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'[' | b'{' => depth += 1,
            b']' | b'}' => {
                if depth == 0 {
                    return Err(RunnerError::WorkflowParse(format!(
                        "unmatched closing bracket in flow collection on line {line_no}"
                    )));
                }
                depth -= 1;
            }
            b',' if depth == 0 => {
                let piece = inside[start..i].trim();
                if !piece.is_empty() {
                    items.push(piece);
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }

    if in_single || in_double || depth != 0 {
        return Err(RunnerError::WorkflowParse(format!(
            "unclosed quote or bracket in flow collection on line {line_no}"
        )));
    }

    let tail = inside[start..].trim();
    if !tail.is_empty() {
        items.push(tail);
    }
    Ok(items)
}

fn parse_double_quoted_prefix(s: &str, line_no: usize) -> Result<(String, usize), RunnerError> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((idx, c)) = chars.next() {
        match c {
            '"' => return Ok((out, idx + 1)),
            '\\' => {
                let Some((_, esc)) = chars.next() else {
                    return Err(RunnerError::WorkflowParse(format!(
                        "unterminated escape sequence on line {line_no}"
                    )));
                };
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            other => out.push(other),
        }
    }
    Err(RunnerError::WorkflowParse(format!(
        "unterminated double-quoted string on line {line_no}"
    )))
}

fn parse_single_quoted_prefix(s: &str, line_no: usize) -> Result<(String, usize), RunnerError> {
    let bytes = s.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                out.push('\'');
                i += 2;
                continue;
            }
            return Ok((out, i + 1));
        }
        let ch = s[i..].chars().next().expect("i < bytes.len()");
        out.push(ch);
        i += ch.len_utf8();
    }
    Err(RunnerError::WorkflowParse(format!(
        "unterminated single-quoted string on line {line_no}"
    )))
}

fn strip_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
            i += 1;
            continue;
        }

        if b == b'\'' {
            in_single = true;
        } else if b == b'"' {
            in_double = true;
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return &s[..i];
        }
        i += 1;
    }

    s
}
