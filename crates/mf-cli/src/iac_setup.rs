//! What `makefast init` writes and how `makefast plan` chooses its engine and renders its
//! pull request comment.

use std::path::Path;

use mf_cloud::PlanSummary;
use mf_protocol::{ApprovalMode, CloudProvider, IacEngineKind, MakefastConfig};

use crate::detect::scan_repository;

/// The answers `init` records in `makefast.toml`.
#[derive(Debug, Clone)]
pub struct InitChoices {
    pub name: String,
    pub default_branch: String,
    pub cloud: Option<CloudProvider>,
    pub engine: IacEngineKind,
    pub iac_dir: String,
    pub mode: ApprovalMode,
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

fn mode_name(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Shadow => "shadow",
        ApprovalMode::Ask => "ask",
        ApprovalMode::Auto => "auto",
        ApprovalMode::Propose => "propose",
    }
}

/// Renders a commented `makefast.toml` and checks it parses back to the same choices.
pub fn render_makefast_toml(choices: &InitChoices) -> anyhow::Result<String> {
    let mut out = String::from(
        "# Written by `makefast init`. Edit freely; `makefast init --force` rewrites it.\n\n",
    );
    out.push_str("[project]\n");
    out.push_str(&format!("name = {}\n", toml_string(&choices.name)));
    out.push_str(&format!(
        "default_branch = {}\n",
        toml_string(&choices.default_branch)
    ));
    if let Some(cloud) = choices.cloud {
        let cloud = match cloud {
            CloudProvider::Aws => "aws",
            CloudProvider::Gcp => "gcp",
            CloudProvider::Azure => "azure",
        };
        out.push_str(&format!("cloud = \"{cloud}\"\n"));
    }
    out.push_str("\n[iac]\n");
    out.push_str("# \"opentofu\" or \"terraform\". Makefast runs your own binary for it.\n");
    out.push_str(&format!("engine = \"{}\"\n", choices.engine.config_name()));
    out.push_str("# The root module `makefast plan` plans, relative to this file.\n");
    out.push_str(&format!("dir = {}\n", toml_string(&choices.iac_dir)));
    out.push_str(&format!(
        "# binary = \"/path/to/{}\"  # default: found on PATH\n",
        choices.engine.binary_name()
    ));
    out.push_str("\n[approval]\n");
    out.push_str("# auto: apply without asking. ask: wait for a person to approve.\n");
    out.push_str("# propose: open a pull request and apply nothing.\n");
    out.push_str(&format!("mode = \"{}\"\n", mode_name(choices.mode)));
    out.push_str("\n# Override the mode per kind of change or per environment, for example:\n");
    out.push_str("# [approval.overrides]\n# production = \"ask\"\n# dependencies = \"auto\"\n");

    let parsed = MakefastConfig::from_toml_str(&out)?;
    anyhow::ensure!(
        parsed.project.name == choices.name
            && parsed.iac.engine == Some(choices.engine)
            && parsed.iac.dir == choices.iac_dir
            && parsed.approval.mode == choices.mode
            && parsed.project.cloud == choices.cloud,
        "internal error: the written makefast.toml does not read back as the chosen settings"
    );
    Ok(out)
}

/// The engine `plan` runs and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineChoice {
    pub engine: IacEngineKind,
    pub reason: String,
}

/// Chooses the engine: the command-line flag, then `[iac].engine`, then what the planned
/// directory points to, then OpenTofu.
pub fn resolve_plan_engine(
    flag: Option<IacEngineKind>,
    config: Option<&MakefastConfig>,
    plan_dir: &Path,
) -> EngineChoice {
    if let Some(engine) = flag {
        return EngineChoice {
            engine,
            reason: "chosen with --engine".to_string(),
        };
    }
    if let Some(engine) = config.and_then(|c| c.iac.engine) {
        return EngineChoice {
            engine,
            reason: "set in makefast.toml".to_string(),
        };
    }
    let scan = scan_repository(plan_dir);
    if let Some(hint) = scan.engine_hint() {
        return EngineChoice {
            engine: hint.engine,
            reason: hint.reason.clone(),
        };
    }
    EngineChoice {
        engine: IacEngineKind::OpenTofu,
        reason: "nothing chose an engine, so the default is used".to_string(),
    }
}

/// The hidden first line that identifies the plan comment for one directory, so a re-run
/// updates it and plans of other directories keep their own comments.
pub fn plan_comment_marker(dir: &str) -> String {
    let safe: String = dir
        .chars()
        .map(|c| {
            if c.is_whitespace() || c.is_control() || c == '>' {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut safe = safe;
    while safe.contains("--") {
        safe = safe.replace("--", "-");
    }
    format!("<!-- makefast-plan:v1 dir={safe} -->")
}

/// The pull request comment body (without the marker, which the adapter adds).
pub fn render_plan_comment(
    summary: &PlanSummary,
    dir: &str,
    engine_label: &str,
    head_sha: &str,
) -> String {
    let short: String = head_sha.chars().take(12).collect();
    let mut out = format!("### Makefast plan for `{dir}`\n\n");
    if short.is_empty() {
        out.push_str(&format!("{engine_label}\n\n"));
    } else {
        out.push_str(&format!("{engine_label}, pull request head `{short}`\n\n"));
    }
    out.push_str(&summary.render_markdown());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn written_config_reads_back_with_awkward_names() {
        let choices = InitChoices {
            name: "svc \"quoted\" \\ name".to_string(),
            default_branch: "trunk".to_string(),
            cloud: Some(CloudProvider::Azure),
            engine: IacEngineKind::Terraform,
            iac_dir: "infra/live prod".to_string(),
            mode: ApprovalMode::Propose,
        };
        let text = render_makefast_toml(&choices).unwrap();
        let cfg = MakefastConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.project.default_branch, "trunk");
        assert!(cfg.approval.overrides.is_empty());
    }

    #[test]
    fn marker_cannot_close_the_html_comment_early() {
        assert_eq!(
            plan_comment_marker("infra"),
            "<!-- makefast-plan:v1 dir=infra -->"
        );
        let odd = plan_comment_marker("a --> b\nc");
        assert!(odd.starts_with("<!-- ") && odd.ends_with(" -->"));
        assert_eq!(odd.matches("-->").count(), 1, "{odd}");
        assert!(!odd.contains('\n'));
    }
}
