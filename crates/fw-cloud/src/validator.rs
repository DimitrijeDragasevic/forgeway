//! Input sanitization and structural HCL / YAML verification for generated
//! OpenTofu (`MPL-2.0`) and Kubernetes / Flux GitOps artifacts.

use crate::CloudError;

/// Validates `project_name`: non-empty, `<= 48` bytes, lowercase ASCII `[a-z0-9-]`,
/// and neither starting nor ending with `'-'` so HCL identifiers, IAM resource
/// names, and cloud-init CLI arguments are 100% injection-safe.
pub fn validate_project_name(project_name: &str) -> Result<(), CloudError> {
    if project_name.is_empty() {
        return Err(CloudError::InvalidInput {
            field: "project_name",
            reason: "must not be empty".to_string(),
        });
    }
    if project_name.len() > 48 {
        return Err(CloudError::InvalidInput {
            field: "project_name",
            reason: format!(
                "length {} exceeds maximum of 48 characters",
                project_name.len()
            ),
        });
    }
    if project_name.starts_with('-') || project_name.ends_with('-') {
        return Err(CloudError::InvalidInput {
            field: "project_name",
            reason: "must not start or end with '-'".to_string(),
        });
    }
    if !project_name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(CloudError::InvalidInput {
            field: "project_name",
            reason: "must match [a-z0-9-] only".to_string(),
        });
    }
    Ok(())
}

/// Validates cloud `region`: non-empty, `<= 48` bytes, lowercase ASCII `[a-z0-9-]`,
/// and neither starting nor ending with `'-'`.
pub fn validate_region(region: &str) -> Result<(), CloudError> {
    if region.is_empty() {
        return Err(CloudError::InvalidInput {
            field: "region",
            reason: "must not be empty".to_string(),
        });
    }
    if region.len() > 48 {
        return Err(CloudError::InvalidInput {
            field: "region",
            reason: format!("length {} exceeds maximum of 48 characters", region.len()),
        });
    }
    if region.starts_with('-') || region.ends_with('-') {
        return Err(CloudError::InvalidInput {
            field: "region",
            reason: "must not start or end with '-'".to_string(),
        });
    }
    if !region
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(CloudError::InvalidInput {
            field: "region",
            reason: "must match [a-z0-9-] only".to_string(),
        });
    }
    Ok(())
}

/// Validates an AWS KMS key or alias ARN (`arn:aws(-cn|-us-gov)?:kms:<region>:<12-digit-account>:(key|alias)/<id>`)
/// strictly rejecting wildcards (`*`), HCL template interpolations (`${`, `%{`), quotes, backslashes, and whitespace.
pub fn validate_aws_kms_arn(arn: &str) -> Result<(), CloudError> {
    let trimmed = arn.trim();
    if trimmed.is_empty() || trimmed.len() > 256 {
        return Err(CloudError::InvalidInput {
            field: "kms_key_arn",
            reason: "invalid AWS KMS key ARN: must be between 1 and 256 characters".to_string(),
        });
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'/' | b'_' | b'-'))
    {
        return Err(CloudError::InvalidInput {
            field: "kms_key_arn",
            reason: format!(
                "invalid AWS KMS key ARN `{trimmed}`: contains disallowed characters (expected [A-Za-z0-9:/_-] only)"
            ),
        });
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() != 6 || parts[0] != "arn" || parts[2] != "kms" {
        return Err(CloudError::InvalidInput {
            field: "kms_key_arn",
            reason: format!(
                "invalid AWS KMS key ARN `{trimmed}`: expected arn:aws:kms:<region>:<account>:(key|alias)/<id>"
            ),
        });
    }
    let partition = parts[1];
    let region = parts[3];
    let account = parts[4];
    let resource = parts[5];
    let partition_ok = matches!(partition, "aws" | "aws-cn" | "aws-us-gov");
    let region_ok = !region.is_empty()
        && region.len() <= 48
        && !region.starts_with('-')
        && !region.ends_with('-')
        && region
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let account_ok = account.len() == 12 && account.bytes().all(|b| b.is_ascii_digit());
    let resource_ok = resource
        .strip_prefix("key/")
        .or_else(|| resource.strip_prefix("alias/"))
        .is_some_and(|suffix| !suffix.is_empty() && !suffix.starts_with('/'));
    if !partition_ok || !region_ok || !account_ok || !resource_ok {
        return Err(CloudError::InvalidInput {
            field: "kms_key_arn",
            reason: format!(
                "invalid AWS KMS key ARN `{trimmed}`: expected arn:aws:kms:<region>:<12-digit-account>:(key|alias)/<id>"
            ),
        });
    }
    Ok(())
}

/// Validates an optional machine/instance SKU (e.g. `i4i.xlarge`, `c3-standard-4-lssd`,
/// or `Standard_L8s_v3`).
pub fn validate_instance_type(instance_type: &str) -> Result<(), CloudError> {
    if instance_type.is_empty() || instance_type.len() > 64 {
        return Err(CloudError::InvalidInput {
            field: "fork_instance_type",
            reason: "must be between 1 and 64 characters".to_string(),
        });
    }
    let bytes = instance_type.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return Err(CloudError::InvalidInput {
            field: "fork_instance_type",
            reason: "must start and end with [A-Za-z0-9]".to_string(),
        });
    }
    if instance_type.contains("..")
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'.' || *b == b'_')
    {
        return Err(CloudError::InvalidInput {
            field: "fork_instance_type",
            reason: "must match [A-Za-z0-9._-] without consecutive dots".to_string(),
        });
    }
    Ok(())
}

/// Validates `control_plane_url` so outbound `forgeway worker --control-plane` arguments and HCL
/// strings cannot carry plaintext `http://`, userinfo (`@`), quotes, newlines, or shell/HCL
/// metacharacters.
pub fn validate_control_plane_url(url: &str) -> Result<(), CloudError> {
    validate_control_plane_url_with_options(url, false)
}

/// Validates `control_plane_url`, optionally permitting plaintext `http://` strictly for loopback
/// hosts (`localhost`, `127.0.0.1`, `[::1]`) when `allow_loopback_http` is `true`.
pub fn validate_control_plane_url_with_options(
    url: &str,
    allow_loopback_http: bool,
) -> Result<(), CloudError> {
    if url.is_empty() || url.len() > 256 {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason: "must be between 1 and 256 characters".to_string(),
        });
    }
    if url
        .bytes()
        .any(|b| matches!(b, b'\r' | b'\n' | b'"' | b'\'' | b'`' | b'@' | b' ' | b'\t'))
    {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason: "must not contain userinfo (`@`), quotes, whitespace, or newlines".to_string(),
        });
    }

    let (is_http, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (false, rest)
    } else if let Some(rest) = url.strip_prefix("wss://") {
        (false, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        if !allow_loopback_http {
            return Err(CloudError::InvalidInput {
                field: "control_plane_url",
                reason: "plaintext http:// is rejected; use https:// or wss://".to_string(),
            });
        }
        (true, rest)
    } else {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason: "must begin with https:// or wss://".to_string(),
        });
    };

    if rest.is_empty() || rest.starts_with('/') || rest.starts_with(':') {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason: "must include a non-empty host".to_string(),
        });
    }

    let authority = rest.split('/').next().unwrap_or("");
    if is_http && !is_loopback_authority(authority) {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason:
                "plaintext http:// is only allowed for loopback hosts (localhost, 127.0.0.1, [::1])"
                    .to_string(),
        });
    }

    let allowed_chars = if is_http && authority.starts_with("[::1]") {
        let after_v6 = rest.strip_prefix("[::1]").unwrap_or(rest);
        after_v6
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
    } else {
        rest.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
    };
    if !allowed_chars {
        return Err(CloudError::InvalidInput {
            field: "control_plane_url",
            reason: "contains disallowed or non-URL-safe characters".to_string(),
        });
    }
    Ok(())
}

fn is_loopback_authority(authority: &str) -> bool {
    if authority == "[::1]" || authority.starts_with("[::1]:") {
        let port = authority.strip_prefix("[::1]:");
        return port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if let Some(p) = port {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    matches!(host, "localhost" | "127.0.0.1")
}

/// Checks for leftover unrendered template markers such as `{{...}}`, `}}`,
/// `__PLACEHOLDER__`, or `<PLACEHOLDER_NAME>`.
fn check_no_unescaped_placeholders(source: &str) -> Result<(), String> {
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if line.contains("{{") || line.contains("}}") {
            return Err(format!(
                "line {line_no}: unescaped mustache placeholder `{{{{` or `}}}}` found"
            ));
        }
        if has_double_underscore_placeholder(line) {
            return Err(format!(
                "line {line_no}: unescaped `__PLACEHOLDER__` token found"
            ));
        }
        if has_angle_bracket_placeholder(line) {
            return Err(format!(
                "line {line_no}: unescaped `<PLACEHOLDER>` token found"
            ));
        }
    }
    Ok(())
}

fn has_double_underscore_placeholder(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 5 < bytes.len() {
        if bytes[i] == b'_' && bytes[i + 1] == b'_' && bytes[i + 2].is_ascii_uppercase() {
            let mut j = i + 3;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                if j + 1 < bytes.len() && bytes[j] == b'_' && bytes[j + 1] == b'_' {
                    if j >= i + 4 {
                        return true;
                    }
                    break;
                }
                j += 1;
            }
        }
        i += 1;
    }
    false
}

fn has_angle_bracket_placeholder(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1].is_ascii_uppercase() {
            let mut j = i + 2;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j >= i + 4 && j < bytes.len() && bytes[j] == b'>' {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenDelim {
    Brace,
    Bracket,
    Paren,
    StringInterpBrace,
}

impl OpenDelim {
    fn expected_close(self) -> char {
        match self {
            OpenDelim::Brace | OpenDelim::StringInterpBrace => '}',
            OpenDelim::Bracket => ']',
            OpenDelim::Paren => ')',
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HclToken {
    Ident(String, usize),
    StringLit(String, usize),
    OpenBrace(usize),
    CloseBrace(usize),
    Other(usize),
}

/// Lexes HCL strings (with escapes and `${...}` / `%{...}` interpolations),
/// `#` / `//` / `/* */` comments, and `<<EOF` / `<<-EOF` heredocs, verifying:
/// - balanced `{ }`, `[ ]`, `( )`,
/// - terminated strings, comments, and heredocs,
/// - non-empty `terraform` / `resource` / top-level blocks with valid label arity,
/// - absence of unescaped template placeholders.
pub fn validate_hcl_syntax_balance(source: &str) -> Result<(), CloudError> {
    validate_hcl_with_context(source, "")
}

pub fn validate_hcl_with_context(source: &str, file_ctx: &str) -> Result<(), CloudError> {
    let context = if file_ctx.is_empty() {
        String::new()
    } else {
        format!(" in `{file_ctx}`")
    };
    let err = |reason: String| CloudError::HclValidation {
        context: context.clone(),
        reason,
    };

    check_no_unescaped_placeholders(source).map_err(err)?;

    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut stack: Vec<(OpenDelim, usize)> = Vec::new();
    let mut in_string = false;
    let mut tokens: Vec<HclToken> = Vec::new();

    while i < len {
        if in_string {
            let b = bytes[i];
            if b == b'\\' {
                if i + 1 >= len {
                    return Err(err(format!(
                        "line {line}: unterminated escape in string literal"
                    )));
                }
                if bytes[i + 1] == b'\n' {
                    line += 1;
                }
                i += 2;
                continue;
            }
            if b == b'\n' {
                return Err(err(format!(
                    "line {line}: raw newline inside double-quoted string literal"
                )));
            }
            if (b == b'$' || b == b'%') && i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b'{'
            {
                // Escaped `$${` or `%%{` sequence in HCL string.
                i += 3;
                continue;
            }
            if (b == b'$' || b == b'%') && i + 1 < len && bytes[i + 1] == b'{' {
                stack.push((OpenDelim::StringInterpBrace, line));
                in_string = false;
                i += 2;
                continue;
            }
            if b == b'"' {
                in_string = false;
                i += 1;
                continue;
            }
            i += 1;
            continue;
        }

        let b = bytes[i];

        // Whitespace
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // `#` line comment
        if b == b'#' {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // `//` line comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        // `/* ... */` block comment
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start_line = line;
            i += 2;
            let mut closed = false;
            while i + 1 < len {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(err(format!(
                    "line {start_line}: unterminated `/* ... */` block comment"
                )));
            }
            continue;
        }

        // Heredoc `<<EOF` or `<<-EOF`
        if b == b'<' && i + 1 < len && bytes[i + 1] == b'<' {
            let start_line = line;
            i += 2;
            let indented = if i < len && bytes[i] == b'-' {
                i += 1;
                true
            } else {
                false
            };
            let marker_start = i;
            if i >= len || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                return Err(err(format!(
                    "line {start_line}: invalid or missing heredoc identifier after `<<`"
                )));
            }
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let marker = &source[marker_start..i];
            // Advance to end of opening heredoc line (allowing trailing whitespace before '\n').
            while i < len && bytes[i] != b'\n' {
                if !bytes[i].is_ascii_whitespace() {
                    return Err(err(format!(
                        "line {start_line}: unexpected trailing token after heredoc `{marker}` header"
                    )));
                }
                i += 1;
            }
            if i >= len {
                return Err(err(format!(
                    "line {start_line}: unterminated heredoc `{marker}`"
                )));
            }
            i += 1; // consume '\n'
            line += 1;

            let mut found_end = false;
            while i < len {
                let line_start = i;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                let raw_line = source[line_start..i].trim_end_matches('\r');
                let candidate = if indented {
                    raw_line.trim_start_matches([' ', '\t'])
                } else {
                    raw_line
                };
                if i < len && bytes[i] == b'\n' {
                    i += 1;
                    line += 1;
                }
                if candidate == marker {
                    found_end = true;
                    break;
                }
                validate_heredoc_line_interpolations(raw_line, line - 1).map_err(err)?;
            }
            if !found_end {
                return Err(err(format!(
                    "line {start_line}: unterminated heredoc `{marker}` (missing closing `{marker}`)"
                )));
            }
            tokens.push(HclToken::StringLit(format!("<<{marker}"), start_line));
            continue;
        }

        // String literal `"..."`
        if b == b'"' {
            let start_line = line;
            let lit_start = i + 1;
            i += 1;
            // Fast-capture simple string value when at brace depth 0 for block label validation;
            // delegate full interpolation-aware scanning through `in_string`.
            let mut probe = i;
            let mut simple = true;
            while probe < len {
                match bytes[probe] {
                    b'"' => break,
                    b'\\' => {
                        if probe + 1 >= len {
                            simple = false;
                            break;
                        }
                        probe += 2;
                    }
                    b'\n' => {
                        simple = false;
                        break;
                    }
                    b'$' | b'%' if probe + 1 < len && bytes[probe + 1] == b'{' => {
                        simple = false;
                        break;
                    }
                    _ => probe += 1,
                }
            }
            if simple && probe < len && bytes[probe] == b'"' {
                let val = source[lit_start..probe].to_string();
                tokens.push(HclToken::StringLit(val, start_line));
                i = probe + 1;
                continue;
            }
            tokens.push(HclToken::StringLit(
                "<interpolated>".to_string(),
                start_line,
            ));
            in_string = true;
            continue;
        }

        // Unmatched single quote or backtick outside strings/comments/heredocs
        if b == b'\'' || b == b'`' {
            return Err(err(format!(
                "line {line}: unexpected quote `{}` in HCL expression",
                b as char
            )));
        }

        // Opening delimiters
        if b == b'{' {
            tokens.push(HclToken::OpenBrace(line));
            stack.push((OpenDelim::Brace, line));
            i += 1;
            continue;
        }
        if b == b'[' {
            tokens.push(HclToken::Other(line));
            stack.push((OpenDelim::Bracket, line));
            i += 1;
            continue;
        }
        if b == b'(' {
            tokens.push(HclToken::Other(line));
            stack.push((OpenDelim::Paren, line));
            i += 1;
            continue;
        }

        // Closing delimiters
        if b == b'}' || b == b']' || b == b')' {
            let close_ch = b as char;
            let Some((open, open_line)) = stack.pop() else {
                return Err(err(format!(
                    "line {line}: unmatched closing delimiter `{close_ch}`"
                )));
            };
            let expected = open.expected_close();
            if expected != close_ch {
                return Err(err(format!(
                    "line {line}: mismatched delimiter `{close_ch}` (expected `{expected}` to close line {open_line})"
                )));
            }
            if open == OpenDelim::StringInterpBrace {
                in_string = true;
            } else if open == OpenDelim::Brace {
                tokens.push(HclToken::CloseBrace(line));
            } else {
                tokens.push(HclToken::Other(line));
            }
            i += 1;
            continue;
        }

        // Identifier
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < len
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            tokens.push(HclToken::Ident(source[start..i].to_string(), line));
            continue;
        }

        // Numbers & punctuation (`=`, `.`, `,`, `>=`, etc.)
        tokens.push(HclToken::Other(line));
        i += 1;
    }

    if in_string {
        return Err(err(format!(
            "line {line}: unterminated double-quoted string literal"
        )));
    }
    if let Some((open, open_line)) = stack.pop() {
        return Err(err(format!(
            "line {open_line}: unclosed delimiter expecting `{}` before EOF",
            open.expected_close()
        )));
    }

    verify_hcl_top_level_blocks(&tokens).map_err(err)?;
    Ok(())
}

fn validate_heredoc_line_interpolations(line: &str, line_no: usize) -> Result<(), String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if (bytes[i] == b'$' || bytes[i] == b'%')
            && i + 2 < bytes.len()
            && bytes[i + 1] == bytes[i]
            && bytes[i + 2] == b'{'
        {
            i += 3;
            continue;
        }
        if (bytes[i] == b'$' || bytes[i] == b'%') && bytes[i + 1] == b'{' {
            i += 2;
            let mut depth = 1usize;
            let mut in_quotes = false;
            while i < bytes.len() && depth > 0 {
                let c = bytes[i];
                if in_quotes {
                    if c == b'\\' {
                        i += 2;
                        continue;
                    }
                    if c == b'"' {
                        in_quotes = false;
                    }
                } else if c == b'"' {
                    in_quotes = true;
                } else if c == b'{' {
                    depth += 1;
                } else if c == b'}' {
                    depth -= 1;
                }
                i += 1;
            }
            if depth != 0 || in_quotes {
                return Err(format!(
                    "line {line_no}: unclosed `${{...}}` interpolation inside heredoc"
                ));
            }
            continue;
        }
        i += 1;
    }
    Ok(())
}

fn verify_hcl_top_level_blocks(tokens: &[HclToken]) -> Result<(), String> {
    if tokens.is_empty() {
        return Err("HCL document contains no blocks or statements".to_string());
    }

    let mut idx = 0usize;
    let mut block_count = 0usize;

    while idx < tokens.len() {
        let HclToken::Ident(block_kind, block_line) = &tokens[idx] else {
            return Err(format!(
                "unexpected top-level token instead of block identifier near token #{idx}"
            ));
        };
        idx += 1;

        let mut labels: Vec<&str> = Vec::new();
        while idx < tokens.len() {
            if let HclToken::StringLit(label, _) = &tokens[idx] {
                if label.trim().is_empty() {
                    return Err(format!(
                        "line {block_line}: `{block_kind}` block has an empty label"
                    ));
                }
                labels.push(label.as_str());
                idx += 1;
            } else {
                break;
            }
        }

        let Some(HclToken::OpenBrace(_)) = tokens.get(idx) else {
            return Err(format!(
                "line {block_line}: expected `{{` to open top-level `{block_kind}` block"
            ));
        };

        // Check expected label counts for standard OpenTofu block types.
        match block_kind.as_str() {
            "terraform" | "locals" if !labels.is_empty() => {
                return Err(format!(
                    "line {block_line}: `{block_kind}` block must not take labels"
                ));
            }
            "resource" | "data" if labels.len() != 2 => {
                return Err(format!(
                    "line {block_line}: `{block_kind}` block requires exactly 2 string labels, got {}",
                    labels.len()
                ));
            }
            "variable" | "output" | "provider" | "module" if labels.len() != 1 => {
                return Err(format!(
                    "line {block_line}: `{block_kind}` block requires exactly 1 string label, got {}",
                    labels.len()
                ));
            }
            _ => {}
        }

        idx += 1; // consume `{`
        let body_start = idx;
        let mut depth = 1usize;
        while idx < tokens.len() && depth > 0 {
            match tokens[idx] {
                HclToken::OpenBrace(_) => depth += 1,
                HclToken::CloseBrace(_) => depth -= 1,
                _ => {}
            }
            idx += 1;
        }
        let body_tokens = idx.saturating_sub(body_start + 1);
        if body_tokens == 0 && block_kind != "data" {
            return Err(format!(
                "line {block_line}: `{block_kind}` block body must not be empty"
            ));
        }
        block_count += 1;
    }

    if block_count == 0 {
        return Err("HCL document contains zero top-level blocks".to_string());
    }
    Ok(())
}

/// Performs structural checks on generated Kubernetes / Flux YAML manifests:
/// rejects empty files, tab indentation, unescaped placeholders, unbalanced single/double
/// quotes on scalar lines, and missing `apiVersion` / `kind` / `metadata` keys per document.
pub fn validate_yaml_manifest(source: &str) -> Result<(), CloudError> {
    validate_yaml_with_context(source, "")
}

pub(crate) fn validate_yaml_with_context(source: &str, file_ctx: &str) -> Result<(), CloudError> {
    let context = if file_ctx.is_empty() {
        String::new()
    } else {
        format!(" in `{file_ctx}`")
    };
    let err = |reason: String| CloudError::YamlValidation {
        context: context.clone(),
        reason,
    };

    if source.trim().is_empty() {
        return Err(err("YAML manifest is empty".to_string()));
    }
    check_no_unescaped_placeholders(source).map_err(err)?;

    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if line.starts_with('\t') || line.contains("\n\t") {
            return Err(err(format!(
                "line {line_no}: tab indentation is invalid in YAML"
            )));
        }
        let code_part = strip_yaml_comment_and_check_quotes(line, line_no).map_err(err)?;
        let _ = code_part;
    }

    let mut doc_count = 0usize;
    for raw_doc in source.split("\n---") {
        let meaningful_lines: Vec<&str> = raw_doc
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#') && *l != "---")
            .collect();
        if meaningful_lines.is_empty() {
            continue;
        }
        doc_count += 1;
        let has_api_version = meaningful_lines
            .iter()
            .any(|l| l.starts_with("apiVersion:"));
        let has_kind = meaningful_lines.iter().any(|l| l.starts_with("kind:"));
        let has_metadata = meaningful_lines.iter().any(|l| l.starts_with("metadata:"));
        if !has_api_version || !has_kind || !has_metadata {
            return Err(err(format!(
                "YAML document #{doc_count} is missing required Kubernetes fields (`apiVersion`, `kind`, `metadata`)"
            )));
        }
    }

    if doc_count == 0 {
        return Err(err(
            "YAML manifest contains zero Kubernetes documents".to_string()
        ));
    }
    Ok(())
}

/// Returns `true` when `source` declares an AWS CloudFormation template header.
pub(crate) fn is_cloudformation_template(source: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .any(|l| l.starts_with("AWSTemplateFormatVersion:"))
}

/// Validates a single-file AWS CloudFormation YAML template: rejects empty content,
/// tab indentation, unescaped template placeholders, unbalanced quotes, and missing
/// `AWSTemplateFormatVersion` / `Resources` root keys.
pub fn validate_cloudformation_yaml(source: &str) -> Result<(), CloudError> {
    validate_cloudformation_yaml_with_context(source, "")
}

pub(crate) fn validate_cloudformation_yaml_with_context(
    source: &str,
    file_ctx: &str,
) -> Result<(), CloudError> {
    let context = if file_ctx.is_empty() {
        String::new()
    } else {
        format!(" in `{file_ctx}`")
    };
    let err = |reason: String| CloudError::YamlValidation {
        context: context.clone(),
        reason,
    };

    if source.trim().is_empty() {
        return Err(err("CloudFormation YAML template is empty".to_string()));
    }
    check_no_unescaped_placeholders(source).map_err(err)?;

    let mut in_block_scalar = false;
    let mut block_indent = 0usize;
    for (idx, line) in source.lines().enumerate() {
        let line_no = idx + 1;
        if line.starts_with('\t') || line.contains("\n\t") {
            return Err(err(format!(
                "line {line_no}: tab indentation is invalid in YAML"
            )));
        }
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start_matches(' ').len();
        if in_block_scalar {
            if !trimmed.is_empty() && indent <= block_indent {
                in_block_scalar = false;
            } else {
                continue;
            }
        }
        let code_part = strip_yaml_comment_and_check_quotes(line, line_no).map_err(err)?;
        let code_trimmed = code_part.trim_end();
        if code_trimmed.ends_with(": |")
            || code_trimmed.ends_with(": |-")
            || code_trimmed.ends_with(": |+")
            || code_trimmed.ends_with(": >")
            || code_trimmed.ends_with(": >-")
        {
            in_block_scalar = true;
            block_indent = indent;
        }
    }

    let has_format_version = source
        .lines()
        .any(|l| l.starts_with("AWSTemplateFormatVersion:"));
    let has_resources = source.lines().any(|l| l.starts_with("Resources:"));
    if !has_format_version || !has_resources {
        return Err(err(
            "CloudFormation template is missing required `AWSTemplateFormatVersion` or `Resources` section"
                .to_string(),
        ));
    }

    Ok(())
}

fn strip_yaml_comment_and_check_quotes(line: &str, line_no: usize) -> Result<&str, String> {
    let bytes = line.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else if b == b'"' {
            in_double = true;
        } else if b == b'\'' {
            in_single = true;
        } else if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            return Ok(&line[..i]);
        }
        i += 1;
    }
    if in_single || in_double {
        return Err(format!("line {line_no}: unterminated quote in YAML line"));
    }
    Ok(line)
}
