//! What `makefast init` records, decided from the repository scan, the command-line flags
//! and the user's answers.
//!
//! [`decide`] holds every rule; the questions go through the [`Prompter`] trait, so the rules
//! run the same with a terminal ([`InquirePrompter`]), without one (`None`), and in tests
//! (a scripted prompter). The rules, from `docs/plans/slice-1.md` Decisions 1–3:
//!
//! - The cloud is recorded only when given with `--cloud` or chosen at the prompt. What the
//!   configuration names may preselect the prompt; it is never written on its own.
//! - Engine evidence that disagrees is asked about in a terminal and refused otherwise.
//! - Examples, test fixtures, `modules/` directories and modules another module calls are
//!   not root modules. Several root modules are asked about, or refused without `--iac-dir`.
//! - Services and databases are recorded only when the user points to their Dockerfiles and
//!   compose files, or confirms what a search found. Without a terminal only the files given
//!   with `--dockerfile` and `--compose-file` count.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use mf_protocol::{AppConfig, AppDatabase, AppService, ApprovalMode, CloudProvider, IacEngineKind};
use serde::Serialize;

use crate::detect::{
    default_branch, join_relative, read_compose_file, scan_repository, ComposeFile, EngineEvidence,
    RepoScan,
};
use crate::iac_setup::{
    mode_description, mode_name, render_makefast_toml, IacChoice, InitChoices, INIT_MODES,
};

/// What was passed on the command line.
#[derive(Debug, Clone, Default)]
pub struct InitFlags {
    pub name: Option<String>,
    pub default_branch: Option<String>,
    pub cloud: Option<CloudProvider>,
    pub engine: Option<IacEngineKind>,
    pub iac_dir: Option<String>,
    pub mode: Option<ApprovalMode>,
    pub dockerfiles: Vec<String>,
    pub compose_files: Vec<String>,
}

/// The answer to "where are your Dockerfiles and compose files?".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerAnswer {
    /// Paths relative to the repository root.
    Paths(Vec<String>),
    /// "I don't know": search the repository and confirm what it finds.
    Search,
    /// The project has none.
    None,
}

/// A service or database `init` can record once the user confirms it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Candidate {
    Service(AppService),
    Database(AppDatabase),
}

impl Candidate {
    /// One line naming the entry and where it comes from.
    pub fn label(&self) -> String {
        match self {
            Self::Service(s) => {
                let from: Vec<&str> = [&s.dockerfile, &s.compose_file, &s.image]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect();
                format!("service {} ({})", s.name, from.join(", "))
            }
            Self::Database(d) => {
                let from: Vec<&str> = [&d.image, &d.compose_file]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect();
                format!("database {}: {} ({})", d.name, d.engine, from.join(", "))
            }
        }
    }
}

/// The questions `init` asks in a terminal.
pub trait Prompter {
    fn name(&mut self, default: &str) -> anyhow::Result<String>;
    fn default_branch(&mut self, default: &str) -> anyhow::Result<String>;
    /// `None`: another cloud, or none; the cloud is left unset.
    fn cloud(&mut self, suggested: Option<CloudProvider>) -> anyhow::Result<Option<CloudProvider>>;
    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<String>;
    /// `suggested` is what all the evidence agrees on; `None` when it disagrees or is absent.
    fn engine(
        &mut self,
        suggested: Option<IacEngineKind>,
        evidence: &[EngineEvidence],
    ) -> anyhow::Result<IacEngineKind>;
    fn container_files(&mut self) -> anyhow::Result<ContainerAnswer>;
    /// The indices of the candidates the user confirms.
    fn confirm(&mut self, candidates: &[Candidate]) -> anyhow::Result<Vec<usize>>;
    fn database_engine(&mut self, database: &str, image: Option<&str>) -> anyhow::Result<String>;
    fn mode(&mut self) -> anyhow::Result<ApprovalMode>;
}

/// What `init` decided, and why, for the summary it prints.
#[derive(Debug, Clone, Serialize)]
pub struct InitOutcome {
    #[serde(skip)]
    pub choices: InitChoices,
    pub branch_reason: String,
    pub cloud_reason: String,
    /// Why this engine; `None` when no `[iac]` is written.
    pub engine_reason: Option<String>,
    /// Why this root module, or why no `[iac]` is written.
    pub iac_reason: String,
    pub mode_reason: String,
    /// Services and databases found but not recorded, because nobody confirmed them.
    pub not_recorded: Vec<String>,
    pub notes: Vec<String>,
}

/// Decides what `init` records. `prompter` is `None` without a terminal.
pub fn decide(
    root: &Path,
    dir_name: &str,
    scan: &RepoScan,
    detected_branch: Option<String>,
    flags: InitFlags,
    mut prompter: Option<&mut dyn Prompter>,
) -> anyhow::Result<InitOutcome> {
    let mut notes = Vec::new();

    let name = match (flags.name, prompter.as_deref_mut()) {
        (Some(n), _) => n,
        (None, Some(p)) => p.name(dir_name)?,
        (None, None) => dir_name.to_string(),
    };
    anyhow::ensure!(
        !name.trim().is_empty(),
        "the project name must not be empty"
    );

    let (default_branch, branch_reason) = match (flags.default_branch, prompter.as_deref_mut()) {
        (Some(b), _) => (b, "given with --default-branch".to_string()),
        (None, Some(p)) => (
            p.default_branch(detected_branch.as_deref().unwrap_or("main"))?,
            "confirmed at the prompt".to_string(),
        ),
        (None, None) => match detected_branch {
            Some(b) => (b, "read from the git repository".to_string()),
            None => (
                "main".to_string(),
                "no git branch was found, so `main` is used; pass --default-branch to change it"
                    .to_string(),
            ),
        },
    };

    let (cloud, cloud_reason) = match (flags.cloud, prompter.as_deref_mut()) {
        (Some(c), _) => (Some(c), "given with --cloud".to_string()),
        (None, Some(p)) => match p.cloud(scan.suggested_cloud())? {
            Some(c) => (Some(c), "chosen at the prompt".to_string()),
            None => (None, "not set: no listed cloud was chosen".to_string()),
        },
        (None, None) => {
            let mut why = "not set: pass --cloud aws, gcp or azure to record it".to_string();
            if let Some(first) = scan.cloud_evidence.first() {
                why.push_str(&format!(
                    " (the configuration names {}: {})",
                    cloud_label(first.cloud),
                    first.reason
                ));
            }
            (None, why)
        }
    };

    let (iac_dir, iac_reason) = choose_root(root, scan, flags.iac_dir, prompter.as_deref_mut())?;
    let (iac, engine_reason) = match iac_dir {
        None => {
            anyhow::ensure!(
                flags.engine.is_none(),
                "--engine was given, but there is no root module to plan; pass --iac-dir too"
            );
            (None, None)
        }
        Some(dir) => {
            let (engine, reason) = choose_engine(scan, flags.engine, prompter.as_deref_mut())?;
            (Some(IacChoice { engine, dir }), Some(reason))
        }
    };

    let (app, not_recorded) = choose_app(
        root,
        &name,
        scan,
        &flags.dockerfiles,
        &flags.compose_files,
        prompter.as_deref_mut(),
        &mut notes,
    )?;

    let (mode, mode_reason) = match (flags.mode, prompter) {
        (Some(m), _) => (m, "given with --mode".to_string()),
        (None, Some(p)) => (p.mode()?, "chosen at the prompt".to_string()),
        (None, None) => (ApprovalMode::Ask, "the default".to_string()),
    };

    Ok(InitOutcome {
        choices: InitChoices {
            name,
            default_branch,
            cloud,
            iac,
            mode,
            app,
        },
        branch_reason,
        cloud_reason,
        engine_reason,
        iac_reason,
        mode_reason,
        not_recorded,
        notes,
    })
}

/// Runs `makefast init` in `root`: scans, prints what it found, decides (asking through
/// `prompter` when there is one), writes `makefast.toml` and prints what it recorded and why.
/// Creates nothing besides `makefast.toml`.
pub fn run(
    root: &Path,
    flags: InitFlags,
    force: bool,
    prompter: Option<&mut dyn Prompter>,
    json: bool,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let cfg_path = root.join("makefast.toml");
    anyhow::ensure!(
        force || !cfg_path.exists(),
        "{} already exists (pass --force to overwrite)",
        cfg_path.display()
    );
    let scan = scan_repository(root);
    if !json {
        if scan.is_empty() {
            writeln!(out, "Found nothing to report in {}.", root.display())?;
        } else {
            writeln!(out, "Found in {}:", root.display())?;
            write!(out, "{}", scan.render_report())?;
        }
        writeln!(out)?;
        out.flush()?;
    }
    let dir_name = root
        .canonicalize()
        .ok()
        .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "service".to_string());
    let outcome = decide(
        root,
        &dir_name,
        &scan,
        default_branch(root),
        flags,
        prompter,
    )?;
    let text = render_makefast_toml(&outcome.choices)?;
    std::fs::write(&cfg_path, &text)?;
    if json {
        let c = &outcome.choices;
        let value = serde_json::json!({
            "config_path": cfg_path,
            "detected": scan,
            "project": c.name,
            "default_branch": c.default_branch,
            "cloud": c.cloud.map(cloud_label),
            "iac": c.iac.as_ref().map(|i| serde_json::json!({
                "engine": i.engine.config_name(),
                "dir": i.dir,
            })),
            "mode": mode_name(c.mode),
            "app": c.app,
            "why": outcome,
        });
        writeln!(out, "{}", serde_json::to_string_pretty(&value)?)?;
    } else {
        write!(out, "{}", render_summary(&cfg_path, &outcome))?;
    }
    Ok(cfg_path)
}

/// What `init` recorded and why, for a person.
pub fn render_summary(cfg_path: &Path, outcome: &InitOutcome) -> String {
    let c = &outcome.choices;
    let mut s = format!("Wrote {}\n", cfg_path.display());
    s.push_str(&format!("  Project:         {}\n", c.name));
    s.push_str(&format!(
        "  Default branch:  {} ({})\n",
        c.default_branch, outcome.branch_reason
    ));
    match c.cloud {
        Some(cloud) => s.push_str(&format!(
            "  Cloud:           {} ({})\n",
            cloud_label(cloud),
            outcome.cloud_reason
        )),
        None => s.push_str(&format!("  Cloud:           {}\n", outcome.cloud_reason)),
    }
    match (&c.iac, &outcome.engine_reason) {
        (Some(iac), Some(engine_reason)) => {
            s.push_str(&format!(
                "  Plans:           {} ({})\n",
                iac.dir, outcome.iac_reason
            ));
            s.push_str(&format!(
                "  Engine:          {} ({engine_reason})\n",
                iac.engine
            ));
        }
        _ => s.push_str(&format!("  Plans:           {}\n", outcome.iac_reason)),
    }
    s.push_str(&format!(
        "  Approval mode:   {} ({}; {})\n",
        mode_name(c.mode),
        mode_description(c.mode),
        outcome.mode_reason
    ));
    if c.app.is_empty() {
        s.push_str("  Services:        none recorded\n");
    }
    for svc in &c.app.services {
        s.push_str(&format!(
            "  Service:         {}\n",
            Candidate::Service(svc.clone())
                .label()
                .trim_start_matches("service ")
        ));
    }
    for db in &c.app.databases {
        s.push_str(&format!(
            "  Database:        {}\n",
            Candidate::Database(db.clone())
                .label()
                .trim_start_matches("database ")
        ));
    }
    for item in &outcome.not_recorded {
        s.push_str(&format!("  Found, not recorded: {item}\n"));
    }
    for note in &outcome.notes {
        s.push_str(&format!("  Note: {note}\n"));
    }
    s
}

pub fn cloud_label(cloud: CloudProvider) -> &'static str {
    match cloud {
        CloudProvider::Aws => "aws",
        CloudProvider::Gcp => "gcp",
        CloudProvider::Azure => "azure",
    }
}

/// The root module to plan, or `None` when there is none (no `[iac]` is written).
fn choose_root(
    root: &Path,
    scan: &RepoScan,
    flag: Option<String>,
    prompter: Option<&mut (dyn Prompter + '_)>,
) -> anyhow::Result<(Option<String>, String)> {
    if let Some(dir) = flag {
        let normalized = join_relative(".", &dir)
            .filter(|_| !dir.contains('\\'))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--iac-dir `{dir}` must be a relative path inside {}",
                    root.display()
                )
            })?;
        anyhow::ensure!(
            root.join(&normalized).is_dir(),
            "--iac-dir `{dir}` is not a directory under {}",
            root.display()
        );
        let reason = if scan.iac_dirs.iter().any(|d| d.dir == normalized) {
            "given with --iac-dir".to_string()
        } else {
            "given with --iac-dir; it holds no OpenTofu/Terraform files yet".to_string()
        };
        return Ok((Some(normalized), reason));
    }
    let roots: Vec<String> = scan.root_modules().iter().map(|d| d.dir.clone()).collect();
    match (roots.as_slice(), prompter) {
        ([], _) => {
            let others: Vec<String> = scan
                .iac_dirs
                .iter()
                .map(|d| {
                    format!(
                        "{} ({})",
                        d.dir,
                        d.not_root_because.as_deref().unwrap_or("module")
                    )
                })
                .collect();
            let mut why = "no root module was found, so no [iac] section is written".to_string();
            if !others.is_empty() {
                why.push_str(&format!("; not root modules: {}", others.join(", ")));
            }
            Ok((None, why))
        }
        ([only], _) => Ok((Some(only.clone()), "the only root module".to_string())),
        (several, Some(p)) => {
            let picked = p.root_module(several)?;
            anyhow::ensure!(
                several.contains(&picked),
                "`{picked}` is not one of the root modules found"
            );
            Ok((Some(picked), "chosen at the prompt".to_string()))
        }
        (several, None) => anyhow::bail!(
            "{} root modules were found: {}. Pass --iac-dir to choose the one `makefast plan` plans, or run `makefast init` in a terminal.",
            several.len(),
            several.join(", ")
        ),
    }
}

fn choose_engine(
    scan: &RepoScan,
    flag: Option<IacEngineKind>,
    prompter: Option<&mut (dyn Prompter + '_)>,
) -> anyhow::Result<(IacEngineKind, String)> {
    if let Some(engine) = flag {
        return Ok((engine, "chosen with --engine".to_string()));
    }
    let hint = scan.engine_hint();
    if let Some(p) = prompter {
        let engine = p.engine(hint.map(|h| h.engine), &scan.engine_evidence)?;
        return Ok((engine, "chosen at the prompt".to_string()));
    }
    if scan.engine_conflict() {
        let evidence: Vec<String> = scan
            .engine_evidence
            .iter()
            .map(|e| format!("  {}", e.reason))
            .collect();
        anyhow::bail!(
            "the repository points to both OpenTofu and Terraform:\n{}\nPass --engine opentofu or --engine terraform, or run `makefast init` in a terminal to choose.",
            evidence.join("\n")
        );
    }
    Ok(match hint {
        Some(h) => (h.engine, h.reason.clone()),
        None => (
            IacEngineKind::OpenTofu,
            "nothing in the repository points to an engine, so the default is used".to_string(),
        ),
    })
}

/// The `[app]` entries to record, and what was found but not recorded.
fn choose_app(
    root: &Path,
    project: &str,
    scan: &RepoScan,
    dockerfile_flags: &[String],
    compose_flags: &[String],
    prompter: Option<&mut (dyn Prompter + '_)>,
    notes: &mut Vec<String>,
) -> anyhow::Result<(AppConfig, Vec<String>)> {
    let found = candidates(root, project, &scan.dockerfiles, &scan.compose_files);
    let found_labels = || found.iter().map(Candidate::label).collect::<Vec<_>>();

    if !dockerfile_flags.is_empty() || !compose_flags.is_empty() {
        let pointed = candidates_from_paths(root, project, dockerfile_flags, compose_flags)?;
        let mut app = to_app(pointed);
        if let Some(p) = prompter {
            ask_unknown_engines(&mut app, p)?;
        }
        return Ok((app, Vec::new()));
    }
    let Some(p) = prompter else {
        if !found.is_empty() {
            notes.push(
                "services and databases are recorded only when confirmed: run `makefast init` in a terminal, or pass --dockerfile and --compose-file".to_string(),
            );
        }
        return Ok((AppConfig::default(), found_labels()));
    };
    let offered = match p.container_files()? {
        ContainerAnswer::None => return Ok((AppConfig::default(), found_labels())),
        ContainerAnswer::Search => {
            if found.is_empty() {
                notes.push("the search found no Dockerfiles or compose files".to_string());
            }
            found.clone()
        }
        ContainerAnswer::Paths(paths) => {
            let (composes, dockerfiles): (Vec<String>, Vec<String>) =
                paths.into_iter().partition(|path| is_yaml_path(path));
            candidates_from_paths(root, project, &dockerfiles, &composes)?
        }
    };
    if offered.is_empty() {
        return Ok((AppConfig::default(), Vec::new()));
    }
    let kept: BTreeSet<usize> = p.confirm(&offered)?.into_iter().collect();
    let mut confirmed = Vec::new();
    let mut not_recorded = Vec::new();
    for (i, c) in offered.into_iter().enumerate() {
        if kept.contains(&i) {
            confirmed.push(c);
        } else {
            not_recorded.push(c.label());
        }
    }
    let mut app = to_app(confirmed);
    ask_unknown_engines(&mut app, p)?;
    Ok((app, not_recorded))
}

fn ask_unknown_engines(app: &mut AppConfig, p: &mut dyn Prompter) -> anyhow::Result<()> {
    for db in app
        .databases
        .iter_mut()
        .filter(|d| d.engine == UNKNOWN_ENGINE)
    {
        db.engine = p.database_engine(&db.name, db.image.as_deref())?;
    }
    Ok(())
}

fn to_app(candidates: Vec<Candidate>) -> AppConfig {
    let mut app = AppConfig::default();
    for c in candidates {
        match c {
            Candidate::Service(s) => app.services.push(s),
            Candidate::Database(d) => app.databases.push(d),
        }
    }
    app
}

fn is_yaml_path(path: &str) -> bool {
    path.ends_with(".yml") || path.ends_with(".yaml")
}

/// Candidates from files the user named. Each must exist inside the root, and each compose
/// file must read as one.
fn candidates_from_paths(
    root: &Path,
    project: &str,
    dockerfiles: &[String],
    compose_files: &[String],
) -> anyhow::Result<Vec<Candidate>> {
    let inside = |path: &String, what: &str| -> anyhow::Result<String> {
        let normalized = join_relative(".", path.trim()).ok_or_else(|| {
            anyhow::anyhow!(
                "{what} `{path}` must be a relative path inside {}",
                root.display()
            )
        })?;
        anyhow::ensure!(
            root.join(&normalized).is_file(),
            "{what} `{path}` is not a file under {}",
            root.display()
        );
        Ok(normalized)
    };
    let dockerfiles = dockerfiles
        .iter()
        .map(|d| inside(d, "Dockerfile"))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut composes = Vec::new();
    for c in compose_files {
        let path = inside(c, "compose file")?;
        let file = read_compose_file(root, &path);
        if let Some(err) = &file.error {
            anyhow::bail!("compose file `{path}` {err}");
        }
        composes.push(file);
    }
    Ok(candidates(root, project, &dockerfiles, &composes))
}

/// Recorded when an entry looks like a database but its image names no known engine and
/// nobody was asked.
pub const UNKNOWN_ENGINE: &str = "unknown";

/// Image names (the last path segment, without tag) and the engine each runs.
const DATABASE_IMAGES: &[(&str, &str)] = &[
    ("postgres", "postgres"),
    ("postgresql", "postgres"),
    ("postgis", "postgres"),
    ("timescaledb", "postgres"),
    ("mysql", "mysql"),
    ("mariadb", "mariadb"),
    ("mongo", "mongodb"),
    ("mongodb", "mongodb"),
    ("redis", "redis"),
    ("redis-stack", "redis"),
    ("valkey", "valkey"),
    ("cockroach", "cockroachdb"),
    ("clickhouse", "clickhouse"),
    ("clickhouse-server", "clickhouse"),
    ("cassandra", "cassandra"),
    ("couchdb", "couchdb"),
    ("neo4j", "neo4j"),
];

/// The engine an image runs, from its name: `postgres:16`, `bitnami/postgresql`,
/// `registry:5000/library/redis:7@sha256:...`.
pub fn database_engine_of_image(image: &str) -> Option<&'static str> {
    let without_digest = image.split('@').next()?;
    let last = without_digest.rsplit('/').next()?;
    let repo = last.split(':').next()?.to_ascii_lowercase();
    DATABASE_IMAGES
        .iter()
        .find(|(name, _)| *name == repo)
        .map(|(_, engine)| *engine)
}

/// Turns Dockerfiles and compose services into candidates. A compose service that builds
/// a listed Dockerfile becomes one entry with both. A compose service is a database when its
/// image (or, without one, its name) names a known engine, or when it is called `db` or
/// `database`.
fn candidates(
    root: &Path,
    project: &str,
    dockerfiles: &[String],
    compose_files: &[ComposeFile],
) -> Vec<Candidate> {
    let mut out = Vec::new();
    let mut names = BTreeSet::new();
    let mut unique = |base: &str| -> String {
        let mut name = base.to_string();
        let mut n = 2;
        while !names.insert(name.clone()) {
            name = format!("{base}-{n}");
            n += 1;
        }
        name
    };
    let mut built: BTreeSet<String> = BTreeSet::new();
    for file in compose_files.iter().filter(|f| f.error.is_none()) {
        for svc in &file.services {
            let engine = match &svc.image {
                Some(image) => database_engine_of_image(image),
                None => database_engine_of_image(&svc.name),
            };
            let is_database = svc.dockerfile.is_none()
                && (engine.is_some() || matches!(svc.name.as_str(), "db" | "database"));
            if is_database {
                out.push(Candidate::Database(AppDatabase {
                    name: unique(&svc.name),
                    engine: engine.unwrap_or(UNKNOWN_ENGINE).to_string(),
                    image: svc.image.clone(),
                    compose_file: Some(file.path.clone()),
                    compose_service: Some(svc.name.clone()),
                }));
                continue;
            }
            let dockerfile = svc.dockerfile.clone().filter(|d| root.join(d).is_file());
            if let Some(d) = &dockerfile {
                built.insert(d.clone());
            }
            out.push(Candidate::Service(AppService {
                name: unique(&svc.name),
                dockerfile,
                compose_file: Some(file.path.clone()),
                compose_service: Some(svc.name.clone()),
                image: svc.image.clone(),
            }));
        }
    }
    for d in dockerfiles.iter().filter(|d| !built.contains(*d)) {
        out.push(Candidate::Service(AppService {
            name: unique(&service_name_for_dockerfile(d, project)),
            dockerfile: Some(d.clone()),
            compose_file: None,
            compose_service: None,
            image: None,
        }));
    }
    out
}

/// `api/Dockerfile` -> `api`, `Dockerfile.worker` -> `worker`, `web.Dockerfile` -> `web`, and a
/// plain `Dockerfile` at the root -> the project name.
fn service_name_for_dockerfile(path: &str, project: &str) -> String {
    let (dir, file) = path.rsplit_once('/').unwrap_or(("", path));
    let suffix = ["Dockerfile.", "Containerfile."]
        .iter()
        .find_map(|p| file.strip_prefix(p));
    let prefix = [".Dockerfile", ".dockerfile"]
        .iter()
        .find_map(|s| file.strip_suffix(s));
    if let Some(n) = suffix.or(prefix).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    match dir.rsplit('/').next() {
        Some(d) if !d.is_empty() => d.to_string(),
        _ => project.to_string(),
    }
}

/// Asks with `inquire` in a terminal.
pub struct InquirePrompter {
    pub root: PathBuf,
}

const OTHER_CLOUD: &str = "Another cloud, or none (leave it unset)";

impl Prompter for InquirePrompter {
    fn name(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(inquire::Text::new("Project name:")
            .with_default(default)
            .prompt()?)
    }

    fn default_branch(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(inquire::Text::new("Default branch:")
            .with_default(default)
            .prompt()?)
    }

    fn cloud(&mut self, suggested: Option<CloudProvider>) -> anyhow::Result<Option<CloudProvider>> {
        let options = vec!["AWS", "Google Cloud", "Azure", OTHER_CLOUD];
        let start = match suggested {
            Some(CloudProvider::Aws) => 0,
            Some(CloudProvider::Gcp) => 1,
            Some(CloudProvider::Azure) => 2,
            None => 3,
        };
        let mut select = inquire::Select::new("Which cloud does this project run in?", options)
            .with_starting_cursor(start);
        if suggested.is_some() {
            select = select.with_help_message(
                "preselected from the OpenTofu/Terraform configuration; nothing is recorded until you confirm",
            );
        }
        Ok(match select.prompt()? {
            "AWS" => Some(CloudProvider::Aws),
            "Google Cloud" => Some(CloudProvider::Gcp),
            "Azure" => Some(CloudProvider::Azure),
            _ => None,
        })
    }

    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<String> {
        Ok(inquire::Select::new(
            "Several root modules were found. Which one should `makefast plan` plan?",
            roots.to_vec(),
        )
        .prompt()?)
    }

    fn engine(
        &mut self,
        suggested: Option<IacEngineKind>,
        evidence: &[EngineEvidence],
    ) -> anyhow::Result<IacEngineKind> {
        let help = if evidence.is_empty() {
            "nothing in the repository points to an engine; OpenTofu is the default".to_string()
        } else if suggested.is_none() {
            "the repository points to both engines; see the evidence above".to_string()
        } else {
            format!("preselected because {}", evidence[0].reason)
        };
        let start = usize::from(suggested == Some(IacEngineKind::Terraform));
        let picked = inquire::Select::new(
            "Which engine runs your plans?",
            vec!["OpenTofu", "Terraform"],
        )
        .with_starting_cursor(start)
        .with_help_message(&help)
        .prompt()?;
        Ok(if picked == "Terraform" {
            IacEngineKind::Terraform
        } else {
            IacEngineKind::OpenTofu
        })
    }

    fn container_files(&mut self) -> anyhow::Result<ContainerAnswer> {
        const PATHS: &str = "I'll give the paths";
        const SEARCH: &str = "I don't know: search the repository";
        const NONE: &str = "There are none";
        let picked = inquire::Select::new(
            "Where are your Dockerfiles and compose files?",
            vec![PATHS, SEARCH, NONE],
        )
        .prompt()?;
        if picked == NONE {
            return Ok(ContainerAnswer::None);
        }
        if picked == SEARCH {
            return Ok(ContainerAnswer::Search);
        }
        let root = self.root.clone();
        let raw =
            inquire::Text::new("Paths, relative to the repository root, separated by commas:")
                .with_validator(move |input: &str| {
                    for path in split_paths(input) {
                        let ok = join_relative(".", &path).is_some_and(|p| root.join(p).is_file());
                        if !ok {
                            return Ok(inquire::validator::Validation::Invalid(
                                format!("`{path}` is not a file inside the repository").into(),
                            ));
                        }
                    }
                    Ok(inquire::validator::Validation::Valid)
                })
                .prompt()?;
        Ok(ContainerAnswer::Paths(split_paths(&raw)))
    }

    fn confirm(&mut self, candidates: &[Candidate]) -> anyhow::Result<Vec<usize>> {
        let labels: Vec<String> = candidates.iter().map(Candidate::label).collect();
        let all: Vec<usize> = (0..labels.len()).collect();
        let picked = inquire::MultiSelect::new(
            "Record these in makefast.toml? (space toggles, enter confirms)",
            labels.clone(),
        )
        .with_default(&all)
        .prompt()?;
        Ok(labels
            .iter()
            .enumerate()
            .filter(|(_, l)| picked.contains(l))
            .map(|(i, _)| i)
            .collect())
    }

    fn database_engine(&mut self, database: &str, image: Option<&str>) -> anyhow::Result<String> {
        let mut options: Vec<&str> = DATABASE_IMAGES.iter().map(|(_, e)| *e).collect();
        options.dedup();
        options.push(UNKNOWN_ENGINE);
        let question = match image {
            Some(i) => format!("Which database engine does `{database}` ({i}) run?"),
            None => format!("Which database engine does `{database}` run?"),
        };
        Ok(inquire::Select::new(&question, options)
            .prompt()?
            .to_string())
    }

    fn mode(&mut self) -> anyhow::Result<ApprovalMode> {
        let labels: Vec<String> = INIT_MODES
            .iter()
            .map(|m| format!("{}: {}", mode_name(*m), mode_description(*m)))
            .collect();
        let picked =
            inquire::Select::new("Approval mode for changes Makefast makes:", labels.clone())
                .with_help_message("checks run in every mode; a failing check stops a change")
                .prompt()?;
        let index = labels.iter().position(|l| *l == picked).unwrap_or(0);
        Ok(INIT_MODES[index])
    }
}

fn split_paths(input: &str) -> Vec<String> {
    input
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn database_engines_come_from_the_image_name_only() {
        assert_eq!(
            database_engine_of_image("postgres:16-alpine"),
            Some("postgres")
        );
        assert_eq!(
            database_engine_of_image("bitnami/postgresql"),
            Some("postgres")
        );
        assert_eq!(
            database_engine_of_image("registry:5000/library/redis:7@sha256:abc"),
            Some("redis")
        );
        assert_eq!(database_engine_of_image("mongo-express"), None);
        assert_eq!(
            database_engine_of_image("prometheuscommunity/postgres-exporter"),
            None
        );
    }

    #[test]
    fn dockerfile_service_names() {
        assert_eq!(service_name_for_dockerfile("api/Dockerfile", "shop"), "api");
        assert_eq!(
            service_name_for_dockerfile("Dockerfile.worker", "shop"),
            "worker"
        );
        assert_eq!(
            service_name_for_dockerfile("docker/web.Dockerfile", "shop"),
            "web"
        );
        assert_eq!(service_name_for_dockerfile("Dockerfile", "shop"), "shop");
    }
}
