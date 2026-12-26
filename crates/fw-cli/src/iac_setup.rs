//! What `forgeway init` writes and how `forgeway plan` chooses its engine, stops on a
//! signal and renders its pull request comment.

use std::fs;
use std::future::Future;
use std::io::Read as _;
use std::path::Path;

use fw_cloud::PlanSummary;
use fw_protocol::{AppConfig, ApprovalMode, CloudProvider, ForgewayConfig, IacEngineKind};

/// The answers `init` records in `forgeway.toml`. Each was given as a flag, confirmed at a
/// prompt, or is unambiguous evidence or a default that `init` reports as such.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitChoices {
    pub name: String,
    /// `None` leaves it unset; Forgeway then reads it as `main`.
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
    /// Root module, relative to `forgeway.toml`.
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

/// What a mode does (documented in `docs/init.md`). Used by the prompt and the written file.
pub fn mode_description(mode: ApprovalMode) -> &'static str {
    match mode {
        ApprovalMode::Auto => "opens the pull request and merges it itself once the checks pass",
        ApprovalMode::Ask => "opens the pull request and waits for a person to approve",
        ApprovalMode::Propose => "reports what it would change and opens nothing until told to",
        ApprovalMode::Shadow => "runs the checks and posts evidence without gating the merge",
    }
}

/// Renders a commented `forgeway.toml` holding `[project]`, `[iac]` (when a root module was
/// chosen), `[approval]` and `[app]` (when anything was confirmed), and checks it parses back
/// to the same choices.
pub fn render_forgeway_toml(choices: &InitChoices) -> anyhow::Result<String> {
    let mut out = String::from(
        "# Written by `forgeway init`. Edit freely; `forgeway init --force` rewrites it.\n\n",
    );
    out.push_str("[project]\n");
    out.push_str(&format!("name = {}\n", toml_string(&choices.name)));
    match &choices.default_branch {
        Some(branch) => out.push_str(&format!("default_branch = {}\n", toml_string(branch))),
        None => out.push_str(
            "# default_branch = \"main\"  # not set; Forgeway assumes main until it is set\n",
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
        out.push_str("# \"opentofu\" or \"terraform\". Forgeway runs your own binary for it.\n");
        out.push_str(&format!("engine = \"{}\"\n", iac.engine.config_name()));
        out.push_str("# The root module `forgeway plan` plans, relative to this file.\n");
        out.push_str(&format!("dir = {}\n", toml_string(&iac.dir)));
        out.push_str(&format!(
            "# binary = \"{}\"  # bare engine name on PATH; pass --iac-binary for custom paths\n",
            iac.engine.binary_name()
        ));
    }
    out.push_str("\n[approval]\n");
    out.push_str("# How Forgeway handles a change it makes. Checks run in every mode.\n");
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
        out.push_str("\n# Services and databases confirmed during `forgeway init`.\n");
        out.push_str(&toml::to_string(&AppOnly { app: &choices.app })?);
    }

    let parsed = ForgewayConfig::from_toml_str(&out)?;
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
        "internal error: the written forgeway.toml does not read back as the chosen settings"
    );
    Ok(out)
}

const MAX_EVIDENCE_READ_BYTES: u64 = 1024 * 1024;

fn read_module_file_prefix(path: &Path) -> anyhow::Result<String> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?
        .take(MAX_EVIDENCE_READ_BYTES)
        .read_to_end(&mut buf)
        .map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn has_non_comment_content(body: &str) -> bool {
    body.lines()
        .any(|line| !line.split('#').next().unwrap_or("").trim().is_empty())
}

/// Removes `#`, `//` and `/* */` comments from HCL text, preserving quoted string contents.
fn strip_hcl_comments(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' || c == '\n' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '#' => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                    }
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Inspects ONLY entries directly inside `plan_dir` (never recursing into subdirectories) for
/// OpenTofu or Terraform evidence.
fn inspect_module_dir_evidence(plan_dir: &Path) -> anyhow::Result<Vec<(IacEngineKind, String)>> {
    let read_dir = fs::read_dir(plan_dir)
        .map_err(|e| anyhow::anyhow!("cannot read module directory {}: {e}", plan_dir.display()))?;
    let mut entries = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|e| {
            anyhow::anyhow!("cannot read module directory {}: {e}", plan_dir.display())
        })?;
        entries.push(entry);
    }
    entries.sort_by_key(|e| e.file_name());

    let mut evidence = Vec::new();
    for entry in entries {
        let ft = entry
            .file_type()
            .map_err(|e| anyhow::anyhow!("cannot inspect {}: {e}", entry.path().display()))?;
        if !ft.is_file() {
            continue;
        }
        let raw_name = entry.file_name();
        let Some(name) = raw_name.to_str() else {
            continue;
        };
        let path = entry.path();

        if name.ends_with(".tofu") || name.ends_with(".tofu.json") {
            evidence.push((
                IacEngineKind::OpenTofu,
                format!("{name} uses the OpenTofu-only .tofu extension"),
            ));
            continue;
        }

        match name {
            ".opentofu-version" => {
                let body = read_module_file_prefix(&path)?;
                if has_non_comment_content(&body) {
                    evidence.push((
                        IacEngineKind::OpenTofu,
                        ".opentofu-version pins an OpenTofu version".to_string(),
                    ));
                }
            }
            ".terraform-version" => {
                let body = read_module_file_prefix(&path)?;
                if has_non_comment_content(&body) {
                    evidence.push((
                        IacEngineKind::Terraform,
                        ".terraform-version pins a Terraform version".to_string(),
                    ));
                }
            }
            ".tool-versions" => {
                let body = read_module_file_prefix(&path)?;
                for line in body.lines() {
                    let uncommented = line.split('#').next().unwrap_or("").trim();
                    if let Some(rest) = uncommented.strip_prefix("opentofu") {
                        if rest.starts_with(char::is_whitespace) && !rest.trim().is_empty() {
                            evidence.push((
                                IacEngineKind::OpenTofu,
                                ".tool-versions pins an OpenTofu version".to_string(),
                            ));
                        }
                    } else if let Some(rest) = uncommented.strip_prefix("terraform") {
                        if rest.starts_with(char::is_whitespace) && !rest.trim().is_empty() {
                            evidence.push((
                                IacEngineKind::Terraform,
                                ".tool-versions pins a Terraform version".to_string(),
                            ));
                        }
                    }
                }
            }
            ".terraform.lock.hcl" => {
                let body = read_module_file_prefix(&path)?;
                let uncommented = strip_hcl_comments(&body);
                if uncommented.contains("registry.opentofu.org/") {
                    evidence.push((
                        IacEngineKind::OpenTofu,
                        ".terraform.lock.hcl locks providers from registry.opentofu.org"
                            .to_string(),
                    ));
                }
                if uncommented.contains("registry.terraform.io/") {
                    evidence.push((
                        IacEngineKind::Terraform,
                        ".terraform.lock.hcl locks providers from registry.terraform.io"
                            .to_string(),
                    ));
                }
            }
            _ => {}
        }
    }

    Ok(evidence)
}

/// Chooses the engine and returns `(engine, reason)`: the command-line flag, then
/// `[iac].engine`, then what the planned module directory itself points to, then OpenTofu.
/// Conflicting evidence in `plan_dir` returns an error unless `--engine` or `[iac].engine`
/// settled it.
pub fn resolve_plan_engine(
    flag: Option<IacEngineKind>,
    config: Option<&ForgewayConfig>,
    plan_dir: &Path,
) -> anyhow::Result<(IacEngineKind, String)> {
    if let Some(engine) = flag {
        return Ok((engine, "chosen with --engine".to_string()));
    }
    if let Some(engine) = config.and_then(|c| c.iac.engine) {
        return Ok((engine, "set in forgeway.toml".to_string()));
    }
    let evidence = inspect_module_dir_evidence(plan_dir)?;
    let Some((first_engine, first_reason)) = evidence.first() else {
        return Ok((
            IacEngineKind::OpenTofu,
            "nothing chose an engine, so the default is used".to_string(),
        ));
    };
    if evidence.iter().all(|(e, _)| e == first_engine) {
        return Ok((*first_engine, first_reason.clone()));
    }
    let lines: Vec<String> = evidence.iter().map(|(_, why)| format!("  {why}")).collect();
    anyhow::bail!(
        "the module directory points to both OpenTofu and Terraform:\n{}\nPass --engine opentofu or --engine terraform, or set `engine` under [iac] in forgeway.toml.",
        lines.join("\n")
    );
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
    format!("<!-- forgeway-plan:v1 dir={encoded} -->")
}

/// The signals that stop a run, read as the terminal and process managers send them:
/// SIGHUP (terminal closed), SIGINT (Ctrl-C), SIGQUIT (Ctrl-\\) and SIGTERM. SIGKILL cannot
/// be caught. Each maps to its conventional exit code, 128 plus its number, which POSIX
/// fixes for these four.
#[cfg(unix)]
struct StopSignals {
    hangup: tokio::signal::unix::Signal,
    interrupt: tokio::signal::unix::Signal,
    quit: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl StopSignals {
    fn install() -> Option<Self> {
        use tokio::signal::unix::{signal, SignalKind};
        Some(Self {
            hangup: signal(SignalKind::hangup()).ok()?,
            interrupt: signal(SignalKind::interrupt()).ok()?,
            quit: signal(SignalKind::quit()).ok()?,
            terminate: signal(SignalKind::terminate()).ok()?,
        })
    }

    /// The exit code of the next signal.
    async fn recv(&mut self) -> i32 {
        tokio::select! {
            _ = self.hangup.recv() => 128 + 1,
            _ = self.interrupt.recv() => 128 + 2,
            _ = self.quit.recv() => 128 + 3,
            _ = self.terminate.recv() => 128 + 15,
        }
    }
}

/// Runs `work`, which watches `stop`, to its end. On SIGHUP, SIGINT, SIGQUIT or SIGTERM,
/// sets `stop` and still waits for `work`, so the engine is stopped and reaped and the plan
/// file deleted before the process exits; the signal's exit code (129, 130, 131 or 143)
/// comes back with the output. Once a handler is installed the signal's default action is
/// gone, so after `work` finishes a later signal still ends the process with its code.
pub async fn run_until_stop_signal<F: Future>(
    work: F,
    stop: tokio::sync::watch::Sender<bool>,
) -> (F::Output, Option<i32>) {
    #[cfg(unix)]
    if let Some(mut signals) = StopSignals::install() {
        let mut work = std::pin::pin!(work);
        let code = tokio::select! {
            biased;
            output = &mut work => {
                tokio::spawn(async move { std::process::exit(signals.recv().await) });
                return (output, None);
            }
            code = signals.recv() => code,
        };
        let _ = stop.send(true);
        return (work.await, Some(code));
    }
    let _ = stop;
    (work.await, None)
}

/// The pull request comment body (without the marker, which the adapter adds).
pub fn render_plan_comment(
    summary: &PlanSummary,
    dir: &str,
    engine_label: &str,
    head_sha: &str,
) -> String {
    let short: String = head_sha.chars().take(12).collect();
    let mut out = format!("### Forgeway plan for `{dir}`\n\n");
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
    use fw_protocol::{AppDatabase, AppService};

    /// `render_forgeway_toml` checks the read-back itself; this proves it holds for values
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
        let text = render_forgeway_toml(&full).unwrap();
        let cfg = ForgewayConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.app, full.app);
        assert_eq!(cfg.iac.dir, "infra/live prod");

        let bare = InitChoices {
            default_branch: None,
            cloud: None,
            iac: None,
            app: AppConfig::default(),
            ..full
        };
        let text = render_forgeway_toml(&bare).unwrap();
        let cfg = ForgewayConfig::from_toml_str(&text).unwrap();
        assert_eq!(cfg.project.cloud, None);
        assert_eq!(cfg.project.default_branch, "main", "unset reads as main");
        assert_eq!(cfg.iac.engine, None);
        assert!(
            !text.contains("[iac]") && !text.contains("[[app."),
            "{text}"
        );
    }

    #[test]
    fn marker_keeps_plain_names_and_cannot_close_the_html_comment_early() {
        for plain in [".", "infra", "infra/prod-eu.1", "infra_a", "~x"] {
            assert_eq!(
                plan_comment_marker(plain),
                format!("<!-- forgeway-plan:v1 dir={plain} -->")
            );
        }
        let odd = plan_comment_marker("a --> b\nc");
        assert_eq!(odd, "<!-- forgeway-plan:v1 dir=a%20-%2D%3E%20b%0Ac -->");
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

    #[test]
    fn resolve_plan_engine_reads_only_module_dir_and_errors_on_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("examples")).unwrap();
        fs::write(root.join("examples/.terraform-version"), "1.9.0\n").unwrap();

        // Subdirectories are ignored.
        let (engine, reason) = resolve_plan_engine(None, None, root).unwrap();
        assert_eq!(engine, IacEngineKind::OpenTofu);
        assert!(reason.contains("nothing chose an engine"), "{reason}");

        // `.opentofu-version` with only `#` comments is ignored; real version chooses OpenTofu.
        fs::write(root.join(".opentofu-version"), "# comment\n").unwrap();
        let (_, reason) = resolve_plan_engine(None, None, root).unwrap();
        assert!(reason.contains("nothing chose an engine"), "{reason}");
        fs::write(root.join(".opentofu-version"), "# header\n1.13.11\n").unwrap();
        let (engine, reason) = resolve_plan_engine(None, None, root).unwrap();
        assert_eq!(engine, IacEngineKind::OpenTofu);
        assert!(reason.contains(".opentofu-version"), "{reason}");

        // Adding `.terraform-version` creates a conflict unless `--engine` or `[iac].engine` settles it.
        fs::write(root.join(".terraform-version"), "1.17.2\n").unwrap();
        let err = resolve_plan_engine(None, None, root).unwrap_err();
        assert!(
            err.to_string().contains(".opentofu-version")
                && err.to_string().contains(".terraform-version"),
            "{err:#}"
        );
        let (settled, _) = resolve_plan_engine(Some(IacEngineKind::Terraform), None, root).unwrap();
        assert_eq!(settled, IacEngineKind::Terraform);
    }
}
