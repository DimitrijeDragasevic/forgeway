//! What `makefast init` writes and how `makefast plan` chooses its engine, stops on a
//! signal and renders its pull request comment.

use std::future::Future;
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
/// updates it and plans of other directories keep their own comments. The directory is
/// percent-encoded, so two directories never share a marker: letters, digits and `._/~-`
/// stay as they are (plain names read as written), every other byte becomes `%XX`, and so
/// does a `-` after a `-`, so the marker cannot close the HTML comment early.
pub fn plan_comment_marker(dir: &str) -> String {
    let mut encoded = String::with_capacity(dir.len());
    let mut after_dash = false;
    for byte in dir.bytes() {
        let plain = byte.is_ascii_alphanumeric()
            || matches!(byte, b'.' | b'_' | b'/' | b'~')
            || (byte == b'-' && !after_dash);
        if plain {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
        after_dash = byte == b'-';
    }
    format!("<!-- makefast-plan:v1 dir={encoded} -->")
}

/// Runs `work` until it finishes or the process gets SIGINT or SIGTERM. On a signal `work`
/// is dropped, which stops the engine's process group and deletes the plan file, and the
/// signal's conventional exit code (130 or 143) is returned. Once a signal handler is
/// installed the default action is gone, so after `work` finishes a later signal still
/// ends the process with that code.
pub async fn until_interrupted<F: Future>(work: F) -> Result<F::Output, i32> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut interrupt), Ok(mut terminate)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) {
            let outcome = tokio::select! {
                output = work => Ok(output),
                _ = interrupt.recv() => Err(130),
                _ = terminate.recv() => Err(143),
            };
            if outcome.is_ok() {
                tokio::spawn(async move {
                    let code = tokio::select! {
                        _ = interrupt.recv() => 130,
                        _ = terminate.recv() => 143,
                    };
                    std::process::exit(code);
                });
            }
            return outcome;
        }
    }
    Ok(work.await)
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
    fn marker_keeps_plain_names_and_cannot_close_the_html_comment_early() {
        for plain in [".", "infra", "infra/prod-eu.1", "infra_a", "~x"] {
            assert_eq!(
                plan_comment_marker(plain),
                format!("<!-- makefast-plan:v1 dir={plain} -->")
            );
        }
        let odd = plan_comment_marker("a --> b\nc");
        assert_eq!(odd, "<!-- makefast-plan:v1 dir=a%20-%2D%3E%20b%0Ac -->");
        assert_eq!(odd.matches("-->").count(), 1, "{odd}");
    }

    #[test]
    fn different_directories_never_share_a_marker() {
        let dirs = [
            "infra a",
            "infra_a",
            "infra%20a",
            "a--b",
            "a-%2Db",
            "a-b",
            "é",
            "%C3%A9",
        ];
        let markers: std::collections::BTreeSet<String> =
            dirs.iter().map(|d| plan_comment_marker(d)).collect();
        assert_eq!(markers.len(), dirs.len(), "{markers:?}");
    }
}
