//! What `makefast init` records, decided from the repository scan, the command-line flags
//! and the user's answers.
//!
//! [`decide`] holds every rule; the questions go through the [`Prompter`] trait, so the rules
//! run the same with a terminal ([`InquirePrompter`]), without one (`None`), and in tests
//! (a scripted prompter). The rules, from `docs/plans/slice-1.md` Decisions 1–3:
//!
//! - The cloud is recorded only when given with `--cloud` or chosen at the prompt. What the
//!   configuration names may preselect the prompt; it is never written on its own.
//! - In a terminal the default branch, the root module and the engine are asked, with the
//!   evidence preselected. Without one, unambiguous evidence is recorded and the summary
//!   says where it came from: `origin`'s HEAD for the branch, a lone root module, engine
//!   evidence that agrees. Evidence that disagrees, and several root modules, are refused.
//! - Examples, test fixtures, `modules/` directories and modules a real module calls are
//!   not root modules.
//! - Services and databases are recorded only when the user points to their Dockerfiles and
//!   compose files, or confirms what a search found. Without a terminal only the files given
//!   with `--dockerfile` and `--compose-file` count.
//! - Every path the user gives must stay inside the root once symlinks are resolved, and
//!   `makefast.toml` is never written through a symlink.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use mf_protocol::{AppConfig, AppDatabase, AppService, ApprovalMode, CloudProvider, IacEngineKind};
use serde::Serialize;

use crate::detect::{
    default_branch, group_compose_overrides, is_dockerfile, join_relative, read_compose_file,
    read_compose_overlay, scan_repository, ComposeFile, EngineEvidence, RepoScan,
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
    /// Paths relative to the repository root, as typed.
    Paths(Vec<String>),
    /// "I don't know": search the repository and confirm what it finds.
    Search,
    /// The project has none.
    None,
}

/// A service or database `init` can record once the user confirms it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Candidate {
    #[serde(flatten)]
    pub entry: Entry,
    /// What the compose reader could not follow for this entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    Service(AppService),
    Database(AppDatabase),
}

impl Candidate {
    /// The entry's name.
    pub fn name(&self) -> &str {
        match &self.entry {
            Entry::Service(s) => &s.name,
            Entry::Database(d) => &d.name,
        }
    }

    /// One line naming the entry and where it comes from.
    pub fn label(&self) -> String {
        let (head, mut from): (String, Vec<&str>) = match &self.entry {
            Entry::Service(s) => (
                format!("service {}", s.name),
                [&s.dockerfile, &s.compose_file, &s.image]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect(),
            ),
            Entry::Database(d) => (
                format!("database {}: {}", d.name, d.engine),
                [&d.image, &d.compose_file]
                    .into_iter()
                    .flatten()
                    .map(String::as_str)
                    .collect(),
            ),
        };
        if let Some(note) = &self.note {
            from.push(note);
        }
        format!("{head} ({})", from.join(", "))
    }
}

/// The questions `init` asks in a terminal.
pub trait Prompter {
    fn name(&mut self, default: &str) -> anyhow::Result<String>;
    /// `suggested` is `origin`'s default branch, when the clone records it.
    fn default_branch(&mut self, suggested: Option<&str>) -> anyhow::Result<String>;
    /// `None`: another cloud, or none; the cloud is left unset.
    fn cloud(&mut self, suggested: Option<CloudProvider>) -> anyhow::Result<Option<CloudProvider>>;
    /// Asked whenever at least one root module was found; a lone one is preselected.
    /// `None`: none of them, so no `[iac]` is written.
    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<Option<String>>;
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

/// Text that must not be empty once trimmed: a name or a branch.
fn non_empty(value: &str, what: &str) -> anyhow::Result<String> {
    let trimmed = value.trim();
    anyhow::ensure!(!trimmed.is_empty(), "{what} must not be empty");
    Ok(trimmed.to_string())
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
        (Some(n), _) => non_empty(&n, "--name")?,
        (None, Some(p)) => non_empty(&p.name(dir_name)?, "the project name")?,
        (None, None) => non_empty(dir_name, "the project name")?,
    };

    let (default_branch, branch_reason) = match (flags.default_branch, prompter.as_deref_mut()) {
        (Some(b), _) => (
            Some(non_empty(&b, "--default-branch")?),
            "given with --default-branch".to_string(),
        ),
        (None, Some(p)) => (
            Some(non_empty(
                &p.default_branch(detected_branch.as_deref())?,
                "the default branch",
            )?),
            "chosen at the prompt".to_string(),
        ),
        (None, None) => match detected_branch {
            Some(b) => (
                Some(b),
                "origin's default branch, from refs/remotes/origin/HEAD".to_string(),
            ),
            None => (
                None,
                "not set; Makefast assumes main until it is set. This clone records no default branch for origin; pass --default-branch".to_string(),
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
/// `root` must already be a directory, and `makefast.toml` is never written through a
/// symlink; nothing besides `makefast.toml` is created.
pub fn run(
    root: &Path,
    flags: InitFlags,
    force: bool,
    prompter: Option<&mut dyn Prompter>,
    json: bool,
    out: &mut dyn std::io::Write,
) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        root.is_dir(),
        "{} is not a directory; run init in an existing repository",
        root.display()
    );
    let cfg_path = root.join("makefast.toml");
    check_target(&cfg_path, force)?;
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
    write_config(root, &cfg_path, &text, force)?;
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

/// Refuses a `makefast.toml` that is a symlink (live or dangling, even with `--force`, since
/// writing would change a file elsewhere), that is not a regular file, or that exists
/// without `--force`.
fn check_target(cfg_path: &Path, force: bool) -> anyhow::Result<()> {
    let Ok(meta) = fs::symlink_metadata(cfg_path) else {
        return Ok(());
    };
    anyhow::ensure!(
        !meta.file_type().is_symlink(),
        "{} is a symlink; init does not write through it, even with --force. Remove the link and run init again.",
        cfg_path.display()
    );
    anyhow::ensure!(
        meta.is_file(),
        "{} exists and is not a file",
        cfg_path.display()
    );
    anyhow::ensure!(
        force,
        "{} already exists (pass --force to overwrite)",
        cfg_path.display()
    );
    Ok(())
}

/// Writes `makefast.toml` whole or not at all, and never through a symlink that appeared
/// since [`check_target`]. The text goes to a temporary file first. Without `--force` it is
/// hard-linked into place, which fails if anything (even a dangling symlink) took the name;
/// on a filesystem that refuses hard links it is created with `create_new` instead, and
/// removed if writing fails. With `--force` the temporary file takes the old file's
/// permissions and is renamed over the directory entry.
fn write_config(root: &Path, cfg_path: &Path, text: &str, force: bool) -> anyhow::Result<()> {
    let fail = |e: std::io::Error| anyhow::anyhow!("cannot write {}: {e}", cfg_path.display());
    let tmp = TempFile::create(root, text).map_err(fail)?;
    if force {
        check_target(cfg_path, true)?;
        if let Ok(meta) = fs::metadata(cfg_path) {
            fs::set_permissions(&tmp.path, meta.permissions()).map_err(fail)?;
        }
        return tmp.rename_to(cfg_path).map_err(fail);
    }
    match fs::hard_link(&tmp.path, cfg_path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => anyhow::bail!(
            "{} already exists (pass --force to overwrite)",
            cfg_path.display()
        ),
        Err(_) => {
            drop(tmp);
            write_new(cfg_path, text).map_err(fail)
        }
    }
}

/// Creates `path` exclusively and writes `text`, removing the file it created if the write
/// fails.
fn write_new(path: &Path, text: &str) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(text.as_bytes()).inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

/// Numbers the temporary files this process creates.
static NEXT_TEMP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn temp_name(n: u32) -> String {
    format!(".makefast.toml.{}.{n}.tmp", std::process::id())
}

/// A temporary file next to `makefast.toml` that this process created, removed on drop
/// unless renamed into place.
struct TempFile {
    path: PathBuf,
    keep: bool,
}

impl TempFile {
    /// Tries fresh names (`.makefast.toml.<pid>.<n>.tmp`) until one can be created
    /// exclusively, so a file that already has the name is never written or removed.
    fn create(dir: &Path, text: &str) -> std::io::Result<Self> {
        for _ in 0..100 {
            let n = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = dir.join(temp_name(n));
            match write_new(&path, text) {
                Ok(()) => return Ok(TempFile { path, keep: false }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "no free temporary file name",
        ))
    }

    fn rename_to(mut self, target: &Path) -> std::io::Result<()> {
        fs::rename(&self.path, target)?;
        self.keep = true;
        Ok(())
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// What `init` recorded and why, for a person.
pub fn render_summary(cfg_path: &Path, outcome: &InitOutcome) -> String {
    let c = &outcome.choices;
    let mut s = format!("Wrote {}\n", cfg_path.display());
    s.push_str(&format!("  Project:         {}\n", c.name));
    match &c.default_branch {
        Some(branch) => s.push_str(&format!(
            "  Default branch:  {branch} ({})\n",
            outcome.branch_reason
        )),
        None => s.push_str(&format!("  Default branch:  {}\n", outcome.branch_reason)),
    }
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
        let label = Candidate {
            entry: Entry::Service(svc.clone()),
            note: None,
        }
        .label();
        s.push_str(&format!(
            "  Service:         {}\n",
            label.trim_start_matches("service ")
        ));
    }
    for db in &c.app.databases {
        let label = Candidate {
            entry: Entry::Database(db.clone()),
            note: None,
        }
        .label();
        s.push_str(&format!(
            "  Database:        {}\n",
            label.trim_start_matches("database ")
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

/// What a path given by the user must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    File,
    Dir,
}

/// Resolves `path`, relative to `root`, to the root-relative path of what it names once
/// symlinks are resolved (`.` for the root itself). Refuses an empty path, an absolute one,
/// one that leaves the root lexically or through a symlink, and one that does not exist or
/// is not of `kind`. Two spellings of one file resolve to the same string.
pub fn resolve_inside(root: &Path, path: &str, kind: PathKind) -> Result<String, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("is empty".to_string());
    }
    if trimmed.contains('\0') {
        return Err("contains a NUL byte".to_string());
    }
    if trimmed.contains('\\') {
        return Err("must use `/` between directories".to_string());
    }
    if Path::new(trimmed).is_absolute()
        || Path::new(trimmed)
            .components()
            .find(|c| !matches!(c, Component::CurDir))
            .is_some_and(|c| matches!(c, Component::ParentDir))
    {
        return Err("must be a relative path inside the repository".to_string());
    }
    let canonical_root = fs::canonicalize(root)
        .map_err(|e| format!("cannot be checked: the root cannot be read ({e})"))?;
    let candidate = root.join(trimmed);
    let io_why = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => "does not exist".to_string(),
        std::io::ErrorKind::PermissionDenied => "cannot be read: permission denied".to_string(),
        _ => format!("cannot be resolved: {e}"),
    };
    // `stat` via the kernel rejects `regular_file/../x` with ENOTDIR on macOS, where libc
    // `realpath(3)` collapses `regular_file/..` in userspace without checking S_ISDIR.
    fs::metadata(&candidate).map_err(io_why)?;
    let canon = fs::canonicalize(&candidate).map_err(io_why)?;
    if !canon.starts_with(&canonical_root) {
        return Err(if join_relative(".", trimmed).is_none() {
            "must be a relative path inside the repository".to_string()
        } else {
            "leads outside the repository through a symlink".to_string()
        });
    }
    let inside = canon
        .strip_prefix(&canonical_root)
        .map_err(|_| "leads outside the repository through a symlink".to_string())?;
    match kind {
        PathKind::File if !canon.is_file() => return Err("is not a file".to_string()),
        PathKind::Dir if !canon.is_dir() => return Err("is not a directory".to_string()),
        _ => {}
    }
    let parts: Vec<String> = inside
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Ok(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

/// The root module to plan, or `None` when there is none (no `[iac]` is written).
fn choose_root(
    root: &Path,
    scan: &RepoScan,
    flag: Option<String>,
    prompter: Option<&mut (dyn Prompter + '_)>,
) -> anyhow::Result<(Option<String>, String)> {
    if let Some(dir) = flag {
        let resolved = resolve_inside(root, &dir, PathKind::Dir)
            .map_err(|why| anyhow::anyhow!("--iac-dir `{dir}` {why} ({})", root.display()))?;
        let reason = if scan.iac_dirs.iter().any(|d| d.dir == resolved) {
            "given with --iac-dir".to_string()
        } else {
            "given with --iac-dir; it holds no OpenTofu/Terraform files yet".to_string()
        };
        return Ok((Some(resolved), reason));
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
                why.push_str(&format!(
                    "; not root modules: {}. Pass --iac-dir to plan one of them",
                    others.join(", ")
                ));
            }
            Ok((None, why))
        }
        (offered, Some(p)) => match p.root_module(offered)? {
            Some(picked) => {
                anyhow::ensure!(
                    offered.contains(&picked),
                    "`{picked}` is not one of the root modules found"
                );
                Ok((Some(picked), "chosen at the prompt".to_string()))
            }
            None => Ok((
                None,
                "no root module was chosen at the prompt, so no [iac] section is written"
                    .to_string(),
            )),
        },
        ([only], None) => Ok((
            Some(only.clone()),
            "the only root module found; nothing else here is planned on its own".to_string(),
        )),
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
    let mut scan_notes = Vec::new();
    let scanned_composes: Vec<String> = scan.compose_files.iter().map(|c| c.path.clone()).collect();
    let found = candidates(
        root,
        project,
        &scan.dockerfiles,
        &read_overlays(root, &scanned_composes),
        &mut scan_notes,
    );
    let found_labels = || found.iter().map(Candidate::label).collect::<Vec<_>>();

    if !dockerfile_flags.is_empty() || !compose_flags.is_empty() {
        let pointed = read_pointed(root, dockerfile_flags, compose_flags, "--dockerfile")
            .map_err(anyhow::Error::msg)?;
        let recorded = candidates(root, project, &pointed.0, &pointed.1, notes);
        let not_recorded = found
            .iter()
            .filter(|f| !recorded.iter().any(|r| same_source(f, r)))
            .map(Candidate::label)
            .collect();
        note_candidates(&recorded, notes);
        let mut app = to_app(recorded);
        if let Some(p) = prompter {
            ask_unknown_engines(&mut app, p)?;
        }
        return Ok((app, not_recorded));
    }

    let Some(p) = prompter else {
        notes.append(&mut scan_notes);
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
            if found.is_empty() && scan_notes.is_empty() {
                notes.push("the search found no Dockerfiles or compose files".to_string());
            }
            notes.append(&mut scan_notes);
            found.clone()
        }
        ContainerAnswer::Paths(paths) => {
            if paths.iter().all(|p| p.trim().is_empty()) {
                notes.push(
                    "no paths were given, so no services or databases are recorded".to_string(),
                );
                return Ok((AppConfig::default(), Vec::new()));
            }
            let (dockerfiles, composes) =
                read_typed_paths(root, &paths).map_err(anyhow::Error::msg)?;
            candidates(root, project, &dockerfiles, &composes, notes)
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
    note_candidates(&confirmed, notes);
    let mut app = to_app(confirmed);
    ask_unknown_engines(&mut app, p)?;
    Ok((app, not_recorded))
}

/// Whether two entries come from the same compose service or, without one, the same
/// Dockerfile.
fn same_source(a: &Candidate, b: &Candidate) -> bool {
    let key = |c: &Candidate| match &c.entry {
        Entry::Service(s) => (
            s.compose_file.clone(),
            s.compose_service.clone(),
            s.dockerfile.clone(),
        ),
        Entry::Database(d) => (d.compose_file.clone(), d.compose_service.clone(), None),
    };
    let (a_file, a_svc, a_docker) = key(a);
    let (b_file, b_svc, b_docker) = key(b);
    match (a_svc, b_svc) {
        (Some(x), Some(y)) => a_file == b_file && x == y,
        _ => a_docker.is_some() && a_docker == b_docker,
    }
}

/// A note for each recorded entry whose source the reader could not follow.
fn note_candidates(recorded: &[Candidate], notes: &mut Vec<String>) {
    for c in recorded {
        if let Some(note) = &c.note {
            notes.push(format!("`{}` {note}", c.name()));
        }
    }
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
        match c.entry {
            Entry::Service(s) => app.services.push(s),
            Entry::Database(d) => app.databases.push(d),
        }
    }
    app
}

fn is_yaml_path(path: &str) -> bool {
    path.ends_with(".yml") || path.ends_with(".yaml")
}

/// The Dockerfiles and compose files named in a typed answer. Each path must resolve inside
/// the root; its kind comes from its name: a Dockerfile name (`Dockerfile`, `Dockerfile.*`,
/// `*.Dockerfile`, `*.dockerfile`, `Containerfile`, `Containerfile.*`) or a `.yml`/`.yaml`
/// file that reads as a compose file. The terminal prompt validates with this same function,
/// so an answer it accepts cannot fail later.
pub fn read_typed_paths(
    root: &Path,
    paths: &[String],
) -> Result<(Vec<String>, Vec<ComposeFile>), String> {
    let mut dockerfiles = Vec::new();
    let mut composes = Vec::new();
    for path in paths.iter().filter(|p| !p.trim().is_empty()) {
        let resolved = resolve_inside(root, path, PathKind::File)
            .map_err(|why| format!("`{}` {why}", path.trim()))?;
        let name = resolved.rsplit('/').next().unwrap_or(&resolved);
        if is_dockerfile(name) {
            dockerfiles.push(path.clone());
        } else if is_yaml_path(name) {
            composes.push(path.clone());
        } else {
            return Err(format!(
                "`{}` is neither a Dockerfile (named Dockerfile, Dockerfile.*, *.Dockerfile or Containerfile) nor a compose file (.yml or .yaml)",
                path.trim()
            ));
        }
    }
    read_pointed(root, &dockerfiles, &composes, "Dockerfile")
}

/// Resolves the Dockerfiles and compose files the user pointed to, drops a second spelling
/// of the same file, applies each compose override file to its base, and refuses a compose
/// file that cannot be read.
fn read_pointed(
    root: &Path,
    dockerfiles: &[String],
    compose_files: &[String],
    dockerfile_what: &str,
) -> Result<(Vec<String>, Vec<ComposeFile>), String> {
    let resolve_all = |paths: &[String], what: &str| -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        for path in paths {
            let resolved = resolve_inside(root, path, PathKind::File)
                .map_err(|why| format!("{what} `{path}` {why} ({})", root.display()))?;
            if !out.contains(&resolved) {
                out.push(resolved);
            }
        }
        Ok(out)
    };
    let dockerfiles = resolve_all(dockerfiles, dockerfile_what)?;
    let composes = resolve_all(compose_files, "compose file")?;
    for path in &composes {
        if let Some(err) = read_compose_file(root, path).error {
            return Err(format!("compose file `{path}` {err}"));
        }
    }
    let overlaid = read_overlays(root, &composes);
    for file in &overlaid {
        if let Some(err) = &file.error {
            return Err(format!("compose file `{}` {err}", file.path));
        }
    }
    Ok((dockerfiles, overlaid))
}

/// Each compose file with its override files applied.
fn read_overlays(root: &Path, composes: &[String]) -> Vec<ComposeFile> {
    group_compose_overrides(composes)
        .into_iter()
        .map(|(base, overrides)| read_compose_overlay(root, &base, &overrides))
        .collect()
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
    ("mysql-server", "mysql"),
    ("percona-server", "mysql"),
    ("mariadb", "mariadb"),
    ("mongo", "mongodb"),
    ("mongodb", "mongodb"),
    ("mongodb-community-server", "mongodb"),
    ("mongodb-enterprise-server", "mongodb"),
    ("percona-server-mongodb", "mongodb"),
    ("redis", "redis"),
    ("redis-stack", "redis"),
    ("redis-stack-server", "redis"),
    ("valkey", "valkey"),
    ("cockroach", "cockroachdb"),
    ("cockroachdb", "cockroachdb"),
    ("clickhouse", "clickhouse"),
    ("clickhouse-server", "clickhouse"),
    ("cassandra", "cassandra"),
    ("couchdb", "couchdb"),
    ("neo4j", "neo4j"),
];

/// The engine an image runs, from its name: `postgres:16`, `bitnami/postgresql`,
/// `mysql/mysql-server:8`, `registry:5000/library/redis:7@sha256:...`. Compose
/// interpolation is read as far as the file says: `${VAR:-postgres:16}` by its default,
/// `${REGISTRY:?set it}/postgres:16` by the part that is written out. When the image's name
/// depends on a value the file does not hold, it names no engine.
pub fn database_engine_of_image(image: &str) -> Option<&'static str> {
    let image = interpolate(image)?;
    let without_digest = image.split('@').next()?;
    let last = without_digest.rsplit('/').next()?;
    let repo = last.split(':').next()?.to_ascii_lowercase();
    if repo.contains(UNKNOWN_VALUE) {
        return None;
    }
    DATABASE_IMAGES
        .iter()
        .find(|(name, _)| *name == repo)
        .map(|(_, engine)| *engine)
}

/// Stands in for a variable whose value the compose file does not hold.
const UNKNOWN_VALUE: char = '\u{0}';

/// `value` with each compose interpolation replaced: `${VAR:-x}` and `${VAR-x}` by their
/// default `x` (recursively expanded), `$$` by `$`, and `$VAR`, `${VAR}`, `${VAR:?msg}`,
/// `${VAR?msg}`, `${VAR:+x}` and `${VAR+x}` by [`UNKNOWN_VALUE`], since their value is not in
/// the file. `None` when the interpolation is malformed.
fn interpolate(value: &str) -> Option<String> {
    interpolate_depth(value, 0)
}

const MAX_INTERPOLATION_DEPTH: usize = 32;

fn interpolate_depth(value: &str, depth: usize) -> Option<String> {
    if depth > MAX_INTERPOLATION_DEPTH {
        return None;
    }
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = value;
    while let Some(pos) = rest.find('$') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(inner) = after.strip_prefix('{') {
            let end = find_matching_brace(inner)?;
            let expr = &inner[..end];
            let name_len = expr.len() - expr.trim_start_matches(is_name).len();
            if name_len == 0 {
                return None;
            }
            let op = &expr[name_len..];
            if op.is_empty() {
                out.push(UNKNOWN_VALUE);
            } else if let Some(default) = op.strip_prefix(":-").or_else(|| op.strip_prefix('-')) {
                out.push_str(&interpolate_depth(default, depth + 1)?);
            } else if let Some(other) = op
                .strip_prefix(":?")
                .or_else(|| op.strip_prefix('?'))
                .or_else(|| op.strip_prefix(":+"))
                .or_else(|| op.strip_prefix('+'))
            {
                interpolate_depth(other, depth + 1)?;
                out.push(UNKNOWN_VALUE);
            } else {
                return None;
            }
            rest = &inner[end + 1..];
        } else {
            let name_len = after.len() - after.trim_start_matches(is_name).len();
            if name_len == 0 {
                return None;
            }
            out.push(UNKNOWN_VALUE);
            rest = &after[name_len..];
        }
    }
    out.push_str(rest);
    Some(out)
}

/// Byte index of the `}` closing an opening `{` over `inner`, balancing nested `{` and `}`.
fn find_matching_brace(inner: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, ch) in inner.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// Turns Dockerfiles and compose services into candidates. A compose service that builds
/// a listed Dockerfile becomes one entry with both. A compose service that does not build is
/// a database when its image names a known engine, or when it has an image and is called
/// `db` or `database`. Services a compose file could not express are added to `notes`.
fn candidates(
    root: &Path,
    project: &str,
    dockerfiles: &[String],
    compose_files: &[ComposeFile],
    notes: &mut Vec<String>,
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
    for file in compose_files {
        if let Some(err) = &file.error {
            notes.push(format!("{}: {err}, so it is not recorded", file.path));
            continue;
        }
        for why in &file.unreadable {
            notes.push(format!("{}: {why}, so it is not recorded", file.path));
        }
        for svc in &file.services {
            let compose_file = svc.defined_in.clone().unwrap_or_else(|| file.path.clone());
            // Only an image says what a service runs; a name alone never makes a database.
            let engine = svc.image.as_deref().and_then(database_engine_of_image);
            let is_database = !svc.builds
                && svc.image.is_some()
                && (engine.is_some() || matches!(svc.name.as_str(), "db" | "database"));
            if is_database {
                out.push(Candidate {
                    entry: Entry::Database(AppDatabase {
                        name: unique(&svc.name),
                        engine: engine.unwrap_or(UNKNOWN_ENGINE).to_string(),
                        image: svc.image.clone(),
                        compose_file: Some(compose_file),
                        compose_service: Some(svc.name.clone()),
                    }),
                    note: svc.note.clone(),
                });
                continue;
            }
            let mut note = svc.note.clone();
            let dockerfile = svc.dockerfile.as_deref().and_then(|d| {
                resolve_inside(root, d, PathKind::File)
                    .map_err(|why| {
                        note = Some(format!(
                            "builds from {d}, which {why}, so no Dockerfile is recorded"
                        ));
                    })
                    .ok()
            });
            if let Some(d) = &dockerfile {
                built.insert(d.clone());
            }
            out.push(Candidate {
                entry: Entry::Service(AppService {
                    name: unique(&svc.name),
                    dockerfile,
                    compose_file: Some(compose_file),
                    compose_service: Some(svc.name.clone()),
                    image: svc.image.clone(),
                }),
                note,
            });
        }
    }
    for d in dockerfiles.iter().filter(|d| !built.contains(*d)) {
        out.push(Candidate {
            entry: Entry::Service(AppService {
                name: unique(&service_name_for_dockerfile(d, project)),
                dockerfile: Some(d.clone()),
                compose_file: None,
                compose_service: None,
                image: None,
            }),
            note: None,
        });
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
    if let Some(n) = suffix.or(prefix).map(str::trim).filter(|n| !n.is_empty()) {
        return n.to_string();
    }
    match dir.rsplit('/').next().map(str::trim) {
        Some(d) if !d.is_empty() && d != "." => d.to_string(),
        _ => project.to_string(),
    }
}

/// Asks with `inquire` in a terminal.
pub struct InquirePrompter {
    pub root: PathBuf,
}

const OTHER_CLOUD: &str = "Another cloud, or none (leave it unset)";
const NO_ROOT: &str = "None of these (write no [iac] section)";

fn required(input: &str) -> Result<inquire::validator::Validation, inquire::CustomUserError> {
    Ok(if input.trim().is_empty() {
        inquire::validator::Validation::Invalid("this must not be empty".into())
    } else {
        inquire::validator::Validation::Valid
    })
}

impl Prompter for InquirePrompter {
    fn name(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(inquire::Text::new("Project name:")
            .with_default(default)
            .with_validator(required)
            .prompt()?)
    }

    fn default_branch(&mut self, suggested: Option<&str>) -> anyhow::Result<String> {
        let mut text = inquire::Text::new("Default branch:").with_validator(required);
        if let Some(branch) = suggested {
            text = text
                .with_default(branch)
                .with_help_message("preselected: origin's default branch");
        } else {
            text = text.with_help_message("this clone records no default branch for origin");
        }
        Ok(text.prompt()?)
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

    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<Option<String>> {
        let mut options = roots.to_vec();
        options.push(NO_ROOT.to_string());
        let help = if roots.len() == 1 {
            "preselected: the only root module found"
        } else {
            "several root modules were found"
        };
        let picked =
            inquire::Select::new("Which root module should `makefast plan` plan?", options)
                .with_help_message(help)
                .prompt()?;
        Ok((picked != NO_ROOT).then_some(picked))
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
                .with_help_message("Dockerfiles and compose files; leave empty to record none")
                .with_validator(move |input: &str| {
                    Ok(match read_typed_paths(&root, &split_paths(input)) {
                        Ok(_) => inquire::validator::Validation::Valid,
                        Err(why) => inquire::validator::Validation::Invalid(why.into()),
                    })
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
        assert_eq!(
            database_engine_of_image("mysql/mysql-server:8.0"),
            Some("mysql")
        );
        assert_eq!(
            database_engine_of_image("mongodb/mongodb-community-server:7.0-ubi8"),
            Some("mongodb")
        );
        assert_eq!(database_engine_of_image("mongo-express"), None);
        assert_eq!(
            database_engine_of_image("prometheuscommunity/postgres-exporter"),
            None
        );
    }

    #[test]
    fn interpolated_images_are_read_by_their_default() {
        assert_eq!(
            database_engine_of_image("${DB_IMAGE:-postgres:16}"),
            Some("postgres")
        );
        assert_eq!(
            database_engine_of_image("${REGISTRY-docker.io}/library/mysql:${TAG:-8}"),
            Some("mysql")
        );
        assert_eq!(database_engine_of_image("${DB_IMAGE}"), None);
        assert_eq!(database_engine_of_image("$DB_IMAGE"), None);
        assert_eq!(
            database_engine_of_image("${DB_IMAGE:-ghcr.io/acme/api}"),
            None
        );
    }

    #[test]
    fn interpolations_without_a_default_name_no_engine_of_their_own() {
        for image in [
            "${IMG:?need-postgres}",
            "${IMG?need-postgres}",
            "${IMG:+postgres}",
            "${IMG+postgres}",
            "postgres${SUFFIX}",
            "${IMG:?need}:16",
        ] {
            assert_eq!(database_engine_of_image(image), None, "{image}");
        }
        assert_eq!(
            database_engine_of_image("${REGISTRY:?set it}/library/postgres:${TAG:?}"),
            Some("postgres"),
            "the written-out part names the engine"
        );
        assert_eq!(
            database_engine_of_image("$$postgres"),
            None,
            "`$$` is a literal `$`"
        );
        assert_eq!(
            database_engine_of_image("${IMG:-postgres"),
            None,
            "unclosed"
        );
    }

    #[test]
    fn an_unforced_write_never_replaces_a_file_that_appeared_after_the_check() {
        // Called directly, as if the file appeared between `check_target` and the write.
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("makefast.toml");
        fs::write(&cfg, "theirs\n").unwrap();
        let err = write_config(dir.path(), &cfg, "ours\n", false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(fs::read_to_string(&cfg).unwrap(), "theirs\n");
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["makefast.toml"], "no temporary file is left");
    }

    #[test]
    fn a_file_already_holding_a_temporary_name_is_neither_written_nor_removed() {
        let dir = tempfile::tempdir().unwrap();
        let next = NEXT_TEMP.load(std::sync::atomic::Ordering::Relaxed);
        let theirs: Vec<_> = (next..next + 3)
            .map(|n| dir.path().join(temp_name(n)))
            .collect();
        for path in &theirs {
            fs::write(path, "theirs\n").unwrap();
        }
        let ours = TempFile::create(dir.path(), "ours\n").unwrap();
        assert!(!theirs.contains(&ours.path));
        assert_eq!(fs::read_to_string(&ours.path).unwrap(), "ours\n");
        let ours_path = ours.path.clone();
        drop(ours);
        assert!(!ours_path.exists(), "the file it created is removed");
        for path in &theirs {
            assert_eq!(fs::read_to_string(path).unwrap(), "theirs\n");
        }
    }

    #[cfg(unix)]
    #[test]
    fn paths_that_cannot_be_resolved_report_the_real_reason() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("Dockerfile"), "FROM scratch\n").unwrap();
        symlink("loop.b", root.join("loop.a")).unwrap();
        symlink("loop.a", root.join("loop.b")).unwrap();
        fs::create_dir(root.join("sealed")).unwrap();
        fs::write(root.join("sealed/Dockerfile"), "FROM scratch\n").unwrap();
        fs::set_permissions(root.join("sealed"), fs::Permissions::from_mode(0o000)).unwrap();

        let why = |path: &str| resolve_inside(root, path, PathKind::File).unwrap_err();
        assert_eq!(why("absent/Dockerfile"), "does not exist");
        assert!(
            why("loop.a").starts_with("cannot be resolved: "),
            "{}",
            why("loop.a")
        );
        assert!(
            why("Dockerfile/x").starts_with("cannot be resolved: "),
            "a path through a regular file: {}",
            why("Dockerfile/x")
        );
        let sealed = why("sealed/Dockerfile");
        fs::set_permissions(root.join("sealed"), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(sealed, "cannot be read: permission denied");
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
        for blank in [
            "./ .Dockerfile",
            "Dockerfile. ",
            "Containerfile. ",
            " /Dockerfile",
            "./Dockerfile",
        ] {
            assert_eq!(
                service_name_for_dockerfile(blank, "shop"),
                "shop",
                "{blank:?}"
            );
        }
        assert_eq!(
            service_name_for_dockerfile(" docker/ web .Dockerfile", "shop"),
            "web"
        );
        assert_eq!(
            service_name_for_dockerfile(" api /Dockerfile", "shop"),
            "api"
        );
    }

    #[test]
    fn cockroachdb_images_and_nested_default_interpolations_resolve_cleanly() {
        assert_eq!(
            database_engine_of_image("cockroachdb/cockroach:v24.1.0"),
            Some("cockroachdb")
        );
        assert_eq!(
            database_engine_of_image("cockroachdb:v24.1.0"),
            Some("cockroachdb")
        );
        assert_eq!(
            database_engine_of_image("${A:-${B:-postgres:16}}"),
            Some("postgres")
        );
        assert_eq!(
            database_engine_of_image("${DB_IMAGE:-docker.io/${DB_NAME:-postgres}}"),
            Some("postgres")
        );
        assert_eq!(
            database_engine_of_image("${A-${B:-cockroachdb:v24.1}}"),
            Some("cockroachdb")
        );
        assert_eq!(
            database_engine_of_image("${DB_IMAGE:-docker.io/${DB_NAME}}"),
            None
        );
        assert_eq!(database_engine_of_image("${A:-${B:-postgres:16}"), None);
    }

    #[cfg(unix)]
    #[test]
    fn parent_segments_resolve_after_symlinks_on_the_real_filesystem() {
        use std::os::unix::fs::symlink;
        let parent = tempfile::tempdir().unwrap();
        let outside_sub = parent.path().join("outside/sub");
        fs::create_dir_all(&outside_sub).unwrap();
        fs::write(parent.path().join("outside/Dockerfile"), "FROM scratch\n").unwrap();

        let root = parent.path().join("repo");
        fs::create_dir_all(root.join("services/web")).unwrap();
        fs::create_dir_all(root.join("services/shared")).unwrap();
        fs::write(root.join("Dockerfile"), "FROM scratch\n").unwrap();
        fs::write(root.join("README.md"), "hi\n").unwrap();
        fs::write(root.join("services/shared/Dockerfile"), "FROM scratch\n").unwrap();

        symlink(&outside_sub, root.join("escape")).unwrap();
        symlink("nowhere", root.join("dangling")).unwrap();
        symlink("services/web", root.join("link")).unwrap();

        let escaped = resolve_inside(&root, "escape/../Dockerfile", PathKind::File).unwrap_err();
        assert!(
            escaped.contains("outside the repository"),
            "escape/../Dockerfile must not resolve to root Dockerfile: {escaped}"
        );
        assert_eq!(
            resolve_inside(&root, "dangling/../Dockerfile", PathKind::File).unwrap_err(),
            "does not exist"
        );
        assert_eq!(
            resolve_inside(&root, "missing/../Dockerfile", PathKind::File).unwrap_err(),
            "does not exist"
        );
        let not_dir = resolve_inside(&root, "README.md/../Dockerfile", PathKind::File).unwrap_err();
        assert!(not_dir.starts_with("cannot be resolved: "), "{not_dir}");
        assert!(
            resolve_inside(&root, "Dockerfile\0extra", PathKind::File).is_err(),
            "NUL bytes must be rejected"
        );
        assert_eq!(
            resolve_inside(&root, "link/../shared/Dockerfile", PathKind::File).unwrap(),
            "services/shared/Dockerfile"
        );
    }
}
