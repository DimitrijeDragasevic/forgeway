//! What `makefast init` writes and how `makefast plan` chooses its engine and renders its
//! pull request comment.

use std::path::Path;

use mf_cloud::PlanSummary;
use mf_protocol::{AppConfig, ApprovalMode, CloudProvider, IacEngineKind, MakefastConfig};

use crate::detect::scan_repository;

/// The answers `init` records in `makefast.toml`. Each was given as a flag, confirmed at a
/// prompt, or is unambiguous evidence or a default that `init` reports as such.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitChoices {
    pub name: String,
    /// `None` leaves it unset; Makefast then reads it as `main`.
    pub default_branch: Option<String>,
    /// Only a cloud the user named; `None` leaves it unset.
    pub cloud: Option<CloudProvider>,
    /// `None` when there is no root module to plan, so no `[iac]` section is written.
    pub iac: Option<IacChoice>,
    pub mode: ApprovalMode,
    /// The services and databases the user confirmed.
    pub app: AppConfig,
}

/// The `[iac]` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IacChoice {
    pub engine: IacEngineKind,
    /// Root module, relative to `makefast.toml`.
    pub dir: String,
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_string()).to_string()
}

/// The approval modes `init` offers, in prompt order (the default first).
pub const INIT_MODES: [ApprovalMode; 3] =
    [ApprovalMode::Ask, ApprovalMode::Auto, ApprovalMode::Propose];

pub fn mode_name(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Shadow => "shadow",
        ApprovalMode::Ask => "ask",
        ApprovalMode::Auto => "auto",
        ApprovalMode::Propose => "propose",
    }
}

/// What a mode does, as product-plan §3.4 defines it. Used by the prompt and the written file.
pub fn mode_description(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Auto => "opens the pull request and merges it itself once the checks pass",
        ApprovalMode::Ask => "opens the pull request and waits for a person to approve",
        ApprovalMode::Propose => "reports what it would change and opens nothing until told to",
        ApprovalMode::Shadow => "runs the checks and posts evidence without gating the merge",
    }
}

/// Renders a commented `makefast.toml` holding `[project]`, `[iac]` (when a root module was
/// chosen), `[approval]` and `[app]` (when anything was confirmed), and checks it parses back
/// to the same choices.
pub fn render_makefast_toml(choices: &InitChoices) -> anyhow::Result<String> {
    let mut out = String::from(
        "# Written by `makefast init`. Edit freely; `makefast init --force` rewrites it.\n\n",
    );
    out.push_str("[project]\n");
    out.push_str(&format!("name = {}\n", toml_string(&choices.name)));
    match &choices.default_branch {
        Some(branch) => out.push_str(&format!("default_branch = {}\n", toml_string(branch))),
        None => out.push_str(
            "# default_branch = \"main\"  # not set; Makefast assumes main until it is set\n",
        ),
    }
    match choices.cloud {
        Some(cloud) => {
            let cloud = match cloud {
                CloudProvider::Aws => "aws",
                CloudProvider::Gcp => "gcp",
                CloudProvider::Azure => "azure",
            };
            out.push_str(&format!("cloud = \"{cloud}\"\n"));
        }
        None => out.push_str("# cloud = \"aws\"  # or \"gcp\" or \"azure\"; not set\n"),
    }
    if let Some(iac) = &choices.iac {
        out.push_str("\n[iac]\n");
        out.push_str("# \"opentofu\" or \"terraform\". Makefast runs your own binary for it.\n");
        out.push_str(&format!("engine = \"{}\"\n", iac.engine.config_name()));
        out.push_str("# The root module `makefast plan` plans, relative to this file.\n");
        out.push_str(&format!("dir = {}\n", toml_string(&iac.dir)));
        out.push_str(&format!(
            "# binary = \"/path/to/{}\"  # default: found on PATH\n",
            iac.engine.binary_name()
        ));
    }
    out.push_str("\n[approval]\n");
    out.push_str("# How Makefast handles a change it makes. Checks run in every mode.\n");
    for mode in INIT_MODES {
        out.push_str(&format!(
            "#   {:<8} {}\n",
            format!("{}:", mode_name(mode)),
            mode_description(mode)
        ));
    }
    out.push_str(&format!("mode = \"{}\"\n", mode_name(choices.mode)));
    if !choices.app.is_empty() {
        #[derive(serde::Serialize)]
        struct AppOnly<'a> {
            app: &'a AppConfig,
        }
        out.push_str("\n# Services and databases confirmed during `makefast init`.\n");
        out.push_str(&toml::to_string(&AppOnly { app: &choices.app })?);
    }

    let parsed = MakefastConfig::from_toml_str(&out)?;
    let table: toml::Table = out.parse()?;
    let branch_written = table
        .get("project")
        .and_then(|p| p.get("default_branch"))
        .is_some();
    let read_back = InitChoices {
        name: parsed.project.name,
        default_branch: branch_written.then_some(parsed.project.default_branch),
        cloud: parsed.project.cloud,
        iac: choices
            .iac
            .as_ref()
            .and(parsed.iac.engine)
            .map(|engine| IacChoice {
                engine,
                dir: parsed.iac.dir,
            }),
        mode: parsed.approval.mode,
        app: parsed.app,
    };
    anyhow::ensure!(
        &read_back == choices,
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
    use mf_protocol::{AppDatabase, AppService};

    /// `render_makefast_toml` checks the read-back itself; this proves it holds for values
    /// that need escaping, with and without the optional sections.
    #[test]
    fn written_file_reads_back_as_the_choices_with_awkward_values() {
        let full = InitChoices {
            name: "svc \"quoted\" \\ name ü".to_string(),
            default_branch: Some("release/2026".to_string()),
            cloud: Some(CloudProvider::Azure),
            iac: Some(IacChoice {
                engine: IacEngineKind::Terraform,
                dir: "infra/live prod".to_string(),
            }),
            mode: ApprovalMode::Propose,
            app: AppConfig {
                services: vec![AppService {
                    name: "web \"x\"".to_string(),
                    dockerfile: Some("app dir/Dockerfile".to_string()),
                    compose_file: Some("compose.yaml".to_string()),
                    compose_service: Some("web".to_string()),
                    image: None,
                }],
                databases: vec![AppDatabase {
                    name: "db".to_string(),
                    engine: "postgres".to_string(),
                    image: Some("postgres:16".to_string()),
                    compose_file: Some("compose.yaml".to_string()),
                    compose_service: Some("db".to_string()),
                }],
            },
        };
        let text = render_makefast_toml(&full).unwrap();
        let cfg = MakefastConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.app, full.app);
        assert_eq!(cfg.iac.dir, "infra/live prod");

        let bare = InitChoices {
            default_branch: None,
            cloud: None,
            iac: None,
            app: AppConfig::default(),
            ..full
        };
        let text = render_makefast_toml(&bare).unwrap();
        let cfg = MakefastConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.project.cloud, None);
        assert_eq!(cfg.project.default_branch, "main", "unset reads as main");
        assert_eq!(cfg.iac.engine, None);
        assert!(
            !text.contains("[iac]") && !text.contains("[[app."),
            "{text}"
        );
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
