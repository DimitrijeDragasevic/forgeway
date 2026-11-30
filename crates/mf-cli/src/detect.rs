//! Finds what a repository already uses to build, deliver and run infrastructure, for
//! `makefast init`: OpenTofu/Terraform root modules, the engine and cloud the configuration
//! points to, Dockerfiles and compose files, CI workflows, Kubernetes manifests, Helm
//! charts, Flux, Argo CD and Ansible.
//!
//! The scan only reads files and decides nothing: what it finds about the engine, the cloud
//! and the containers is evidence that `init` shows the user, never a choice it records.
//! It does not follow symlinks, skips vendored and generated directories, reads at most
//! [`MAX_READ_BYTES`] of any file, and stops after [`MAX_ENTRIES`] entries or below
//! [`MAX_DEPTH`] levels; a truncated scan says so.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use mf_protocol::{CloudProvider, IacEngineKind};
use serde::Serialize;

/// Largest prefix of a file read when classifying it.
pub const MAX_READ_BYTES: u64 = 1024 * 1024;
/// Most directory entries visited.
pub const MAX_ENTRIES: usize = 50_000;
/// Deepest directory level visited below the root.
pub const MAX_DEPTH: usize = 16;
/// Paths listed per kind in the readable report.
const REPORT_PATHS_PER_KIND: usize = 5;

const SKIPPED_DIRS: &[&str] = &[
    ".git",
    ".terraform",
    ".terragrunt-cache",
    ".makefast",
    "node_modules",
    "target",
    "vendor",
    ".venv",
    "venv",
    "__pycache__",
];

/// Path segments whose OpenTofu/Terraform directories are never planned on their own.
const NOT_ROOT_SEGMENTS: &[(&str, &str)] = &[
    ("modules", "under a modules directory"),
    ("examples", "an example"),
    ("example", "an example"),
    ("test", "a test fixture"),
    ("tests", "a test fixture"),
    ("testdata", "a test fixture"),
    ("testing", "a test fixture"),
    ("fixtures", "a test fixture"),
    ("test-fixtures", "a test fixture"),
];

/// One kind of thing `init` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingKind {
    GithubActions,
    GitlabCi,
    CircleCi,
    Jenkins,
    AzurePipelines,
    BitbucketPipelines,
    Kubernetes,
    Helm,
    Flux,
    ArgoCd,
    Ansible,
}

impl FindingKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::GithubActions => "GitHub Actions workflows",
            Self::GitlabCi => "GitLab CI",
            Self::CircleCi => "CircleCI",
            Self::Jenkins => "Jenkins pipelines",
            Self::AzurePipelines => "Azure Pipelines",
            Self::BitbucketPipelines => "Bitbucket Pipelines",
            Self::Kubernetes => "Kubernetes manifests",
            Self::Helm => "Helm charts",
            Self::Flux => "Flux resources",
            Self::ArgoCd => "Argo CD resources",
            Self::Ansible => "Ansible",
        }
    }
}

/// A directory holding OpenTofu/Terraform configuration files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IacDir {
    /// Path relative to the scanned root, `.` for the root itself.
    pub dir: String,
    /// Configuration file names in this directory.
    pub files: Vec<String>,
    /// `true` when the directory can be planned on its own.
    pub root_module: bool,
    /// Why it is not a root module: under `modules/`, an example, a test fixture, or called
    /// by another module.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_root_because: Option<String>,
}

/// What points to one engine, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineEvidence {
    pub engine: IacEngineKind,
    pub reason: String,
}

/// What in one configuration file names a cloud.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudEvidence {
    pub cloud: CloudProvider,
    pub reason: String,
}

/// One service in a compose file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComposeService {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// The Dockerfile its `build` points to, relative to the scanned root, when that file
    /// is inside the root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dockerfile: Option<String>,
}

/// A compose file and the services it declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComposeFile {
    /// Path relative to the scanned root.
    pub path: String,
    pub services: Vec<ComposeService>,
    /// Why the file could not be read as a compose file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The result of scanning a repository.
#[derive(Debug, Clone, Serialize)]
pub struct RepoScan {
    pub iac_dirs: Vec<IacDir>,
    /// Every piece of evidence for an engine, in path order.
    pub engine_evidence: Vec<EngineEvidence>,
    /// What names a cloud, in path order. Shown to the user; never recorded unconfirmed.
    pub cloud_evidence: Vec<CloudEvidence>,
    /// Dockerfiles and Containerfiles, relative to the root.
    pub dockerfiles: Vec<String>,
    pub compose_files: Vec<ComposeFile>,
    /// Paths per kind, sorted.
    pub findings: BTreeMap<FindingKind, Vec<String>>,
    /// `true` when the scan stopped at [`MAX_ENTRIES`] or [`MAX_DEPTH`].
    pub truncated: bool,
}

impl RepoScan {
    /// The engine the repository points to, when all evidence agrees.
    pub fn engine_hint(&self) -> Option<&EngineEvidence> {
        let first = self.engine_evidence.first()?;
        self.engine_evidence
            .iter()
            .all(|e| e.engine == first.engine)
            .then_some(first)
    }

    /// `true` when evidence points to both engines.
    pub fn engine_conflict(&self) -> bool {
        !self.engine_evidence.is_empty() && self.engine_hint().is_none()
    }

    /// The cloud to preselect in the `init` prompt, when the evidence names exactly one.
    pub fn suggested_cloud(&self) -> Option<CloudProvider> {
        let first = self.cloud_evidence.first()?.cloud;
        self.cloud_evidence
            .iter()
            .all(|e| e.cloud == first)
            .then_some(first)
    }

    /// Directories that are root modules, in path order.
    pub fn root_modules(&self) -> Vec<&IacDir> {
        self.iac_dirs.iter().filter(|d| d.root_module).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.iac_dirs.is_empty()
            && self.findings.is_empty()
            && self.dockerfiles.is_empty()
            && self.compose_files.is_empty()
    }

    /// Lines describing what was found, and nothing about what was not.
    pub fn render_report(&self) -> String {
        let mut out = String::new();
        if !self.iac_dirs.is_empty() {
            out.push_str("  OpenTofu/Terraform configuration\n");
            for d in self.iac_dirs.iter().take(REPORT_PATHS_PER_KIND) {
                let role = match &d.not_root_because {
                    None => "root module".to_string(),
                    Some(why) => format!("module, {why}"),
                };
                out.push_str(&format!(
                    "    {}  ({}: {})\n",
                    d.dir,
                    role,
                    d.files.join(", ")
                ));
            }
            push_more(&mut out, self.iac_dirs.len());
        }
        if !self.engine_evidence.is_empty() {
            out.push_str("  Engine evidence\n");
            for e in self.engine_evidence.iter().take(REPORT_PATHS_PER_KIND) {
                out.push_str(&format!("    {}\n", e.reason));
            }
            push_more(&mut out, self.engine_evidence.len());
        }
        if !self.cloud_evidence.is_empty() {
            out.push_str("  Clouds named in the configuration\n");
            for e in self.cloud_evidence.iter().take(REPORT_PATHS_PER_KIND) {
                out.push_str(&format!("    {}\n", e.reason));
            }
            push_more(&mut out, self.cloud_evidence.len());
        }
        if !self.dockerfiles.is_empty() {
            out.push_str("  Dockerfiles\n");
            for p in self.dockerfiles.iter().take(REPORT_PATHS_PER_KIND) {
                out.push_str(&format!("    {p}\n"));
            }
            push_more(&mut out, self.dockerfiles.len());
        }
        if !self.compose_files.is_empty() {
            out.push_str("  Compose files\n");
            for c in self.compose_files.iter().take(REPORT_PATHS_PER_KIND) {
                match &c.error {
                    Some(err) => out.push_str(&format!("    {}  (unreadable: {err})\n", c.path)),
                    None => {
                        let names: Vec<&str> = c.services.iter().map(|s| s.name.as_str()).collect();
                        out.push_str(&format!(
                            "    {}  (services: {})\n",
                            c.path,
                            if names.is_empty() {
                                "none".to_string()
                            } else {
                                names.join(", ")
                            }
                        ));
                    }
                }
            }
            push_more(&mut out, self.compose_files.len());
        }
        for (kind, paths) in &self.findings {
            out.push_str(&format!("  {}\n", kind.label()));
            for p in paths.iter().take(REPORT_PATHS_PER_KIND) {
                out.push_str(&format!("    {p}\n"));
            }
            push_more(&mut out, paths.len());
        }
        if self.truncated {
            out.push_str(&format!(
                "  (the scan stopped after {MAX_ENTRIES} entries or {MAX_DEPTH} levels; \
                 deeper files were not read)\n"
            ));
        }
        out
    }
}

fn push_more(out: &mut String, total: usize) {
    if total > REPORT_PATHS_PER_KIND {
        out.push_str(&format!("    and {} more\n", total - REPORT_PATHS_PER_KIND));
    }
}

/// Scans `root` and classifies what it finds.
pub fn scan_repository(root: &Path) -> RepoScan {
    let (files, truncated) = list_files(root);
    let rel = |p: &Path| -> String {
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/")
    };

    let chart_dirs: BTreeSet<PathBuf> = files
        .iter()
        .filter(|p| file_name(p) == "Chart.yaml")
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect();

    let mut iac: BTreeMap<String, Vec<String>> = BTreeMap::new();
    // Directory called as a local module -> the file that calls it.
    let mut called: BTreeMap<String, String> = BTreeMap::new();
    let mut evidence = Vec::new();
    let mut cloud_evidence: Vec<CloudEvidence> = Vec::new();
    let mut dockerfiles = Vec::new();
    let mut compose_files = Vec::new();
    let mut findings: BTreeMap<FindingKind, Vec<String>> = BTreeMap::new();
    let mut add = |kind: FindingKind, path: String| findings.entry(kind).or_default().push(path);

    for path in &files {
        let name = file_name(path);
        let relative = rel(path);
        let parent_rel = parent_of(&relative);

        if is_iac_file(name) {
            iac.entry(parent_rel.clone())
                .or_default()
                .push(name.to_string());
            if name.ends_with(".tofu") || name.ends_with(".tofu.json") {
                evidence.push(EngineEvidence {
                    engine: IacEngineKind::OpenTofu,
                    reason: format!("{relative} uses the OpenTofu-only .tofu extension"),
                });
            }
            if let Some(body) = read_prefix(path) {
                let refs = if name.ends_with(".json") {
                    references_in_json(&body)
                } else {
                    references_in_hcl(&body)
                };
                for (cloud, what) in refs.clouds {
                    let seen = cloud_evidence
                        .iter()
                        .any(|e| e.cloud == cloud && e.reason.starts_with(&relative));
                    if !seen {
                        cloud_evidence.push(CloudEvidence {
                            cloud,
                            reason: format!("{relative} {what}"),
                        });
                    }
                }
                for source in refs.local_module_sources {
                    if let Some(target) = join_relative(&parent_rel, &source) {
                        called.entry(target).or_insert_with(|| relative.clone());
                    }
                }
            }
            continue;
        }

        if is_dockerfile(name) {
            dockerfiles.push(relative);
            continue;
        }
        if is_compose_file(name) {
            compose_files.push(read_compose_file(root, &relative));
            continue;
        }

        match name {
            ".terraform.lock.hcl" => {
                if let Some(body) = read_prefix(path) {
                    let tofu = body.contains("registry.opentofu.org/");
                    let tf = body.contains("registry.terraform.io/");
                    if tofu != tf {
                        let (engine, registry) = if tofu {
                            (IacEngineKind::OpenTofu, "registry.opentofu.org")
                        } else {
                            (IacEngineKind::Terraform, "registry.terraform.io")
                        };
                        evidence.push(EngineEvidence {
                            engine,
                            reason: format!("{relative} locks providers from {registry}"),
                        });
                    }
                }
                continue;
            }
            ".opentofu-version" | ".terraform-version" => {
                let engine = if name == ".opentofu-version" {
                    IacEngineKind::OpenTofu
                } else {
                    IacEngineKind::Terraform
                };
                evidence.push(EngineEvidence {
                    engine,
                    reason: format!("{relative} pins a {engine} version"),
                });
                continue;
            }
            ".tool-versions" => {
                if let Some(body) = read_prefix(path) {
                    for line in body.lines() {
                        let tool = line.split_whitespace().next().unwrap_or("");
                        let engine = match tool {
                            "opentofu" => IacEngineKind::OpenTofu,
                            "terraform" => IacEngineKind::Terraform,
                            _ => continue,
                        };
                        evidence.push(EngineEvidence {
                            engine,
                            reason: format!("{relative} pins a {engine} version"),
                        });
                    }
                }
                continue;
            }
            "Jenkinsfile" => {
                add(FindingKind::Jenkins, relative);
                continue;
            }
            "ansible.cfg" => {
                add(FindingKind::Ansible, relative);
                continue;
            }
            "Chart.yaml" => {
                add(FindingKind::Helm, relative);
                continue;
            }
            _ => {}
        }

        if !is_yaml(name) {
            continue;
        }
        if relative == ".gitlab-ci.yml" {
            add(FindingKind::GitlabCi, relative);
            continue;
        }
        if relative == ".circleci/config.yml" || relative == ".circleci/config.yaml" {
            add(FindingKind::CircleCi, relative);
            continue;
        }
        if relative == "bitbucket-pipelines.yml" {
            add(FindingKind::BitbucketPipelines, relative);
            continue;
        }
        if name == "azure-pipelines.yml" || name == "azure-pipelines.yaml" {
            add(FindingKind::AzurePipelines, relative);
            continue;
        }
        if let Some(workflow) = relative.strip_prefix(".github/workflows/") {
            if !workflow.contains('/') {
                if let Some(body) = read_prefix(path) {
                    if body.contains("opentofu/setup-opentofu") {
                        evidence.push(EngineEvidence {
                            engine: IacEngineKind::OpenTofu,
                            reason: format!("{relative} installs OpenTofu"),
                        });
                    }
                    if body.contains("hashicorp/setup-terraform") {
                        evidence.push(EngineEvidence {
                            engine: IacEngineKind::Terraform,
                            reason: format!("{relative} installs Terraform"),
                        });
                    }
                }
                add(FindingKind::GithubActions, relative);
                continue;
            }
        }
        if chart_dirs.iter().any(|c| path.starts_with(c)) {
            // Chart templates and values belong to the chart already reported.
            continue;
        }
        if is_ansible_role_tasks(&relative) {
            add(FindingKind::Ansible, relative);
            continue;
        }
        let Some(body) = read_prefix(path) else {
            continue;
        };
        if name == "kustomization.yaml" || name == "kustomization.yml" {
            add(FindingKind::Kubernetes, relative);
            continue;
        }
        let kinds = classify_yaml(&body);
        if kinds.is_empty() && is_ansible_playbook(&body) {
            add(FindingKind::Ansible, relative);
            continue;
        }
        for kind in kinds {
            add(kind, relative.clone());
        }
    }

    let iac_dirs = iac
        .into_iter()
        .map(|(dir, mut files)| {
            files.sort();
            let not_root_because = not_root_reason(&dir, &called);
            IacDir {
                root_module: not_root_because.is_none(),
                dir,
                files,
                not_root_because,
            }
        })
        .collect();
    for paths in findings.values_mut() {
        paths.sort();
        paths.dedup();
    }

    RepoScan {
        iac_dirs,
        engine_evidence: evidence,
        cloud_evidence,
        dockerfiles,
        compose_files,
        findings,
        truncated,
    }
}

fn not_root_reason(dir: &str, called: &BTreeMap<String, String>) -> Option<String> {
    if let Some(caller) = called.get(dir) {
        return Some(format!("called by {caller}"));
    }
    dir.split('/').find_map(|seg| {
        NOT_ROOT_SEGMENTS
            .iter()
            .find(|(name, _)| *name == seg)
            .map(|(_, why)| why.to_string())
    })
}

/// Reads one compose file, given relative to `root`, and lists its services. A file that is
/// not valid YAML, or has no `services` mapping, comes back with `error` set.
pub fn read_compose_file(root: &Path, relative: &str) -> ComposeFile {
    let mut file = ComposeFile {
        path: relative.to_string(),
        services: Vec::new(),
        error: None,
    };
    let Some(body) = read_prefix(&root.join(relative)) else {
        file.error = Some("could not be read".to_string());
        return file;
    };
    let doc: serde_yaml_ng::Value = match serde_yaml_ng::from_str(&body) {
        Ok(v) => v,
        Err(err) => {
            file.error = Some(format!("not valid YAML ({err})"));
            return file;
        }
    };
    let Some(services) = doc.get("services").and_then(|s| s.as_mapping()) else {
        file.error = Some("has no `services` mapping".to_string());
        return file;
    };
    let compose_dir = parent_of(relative);
    for (key, spec) in services {
        let Some(name) = key.as_str() else { continue };
        let image = spec
            .get("image")
            .and_then(|i| i.as_str())
            .map(str::to_string);
        let dockerfile = match spec.get("build") {
            Some(serde_yaml_ng::Value::String(context)) => {
                join_relative(&compose_dir, &format!("{context}/Dockerfile"))
            }
            Some(build) if build.is_mapping() => {
                let context = build.get("context").and_then(|c| c.as_str()).unwrap_or(".");
                let dockerfile = build.get("dockerfile").and_then(|d| d.as_str());
                match dockerfile {
                    Some(d) if Path::new(d).is_absolute() => None,
                    Some(d) => join_relative(&compose_dir, &format!("{context}/{d}")),
                    None => join_relative(&compose_dir, &format!("{context}/Dockerfile")),
                }
            }
            _ => None,
        };
        file.services.push(ComposeService {
            name: name.to_string(),
            image,
            dockerfile,
        });
    }
    file
}

/// Lists regular files under `root` in path order, without following symlinks.
fn list_files(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut files = Vec::new();
    let mut truncated = false;
    let mut visited = 0usize;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.into_iter().rev() {
            visited += 1;
            if visited > MAX_ENTRIES {
                truncated = true;
                stack.clear();
                break;
            }
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            if ft.is_dir() {
                let name = entry.file_name();
                if SKIPPED_DIRS.iter().any(|s| name == *s) {
                    continue;
                }
                if depth + 1 > MAX_DEPTH {
                    truncated = true;
                    continue;
                }
                stack.push((path, depth + 1));
            } else if ft.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    (files, truncated)
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or("")
}

/// The directory of a root-relative path, `.` for the root.
fn parent_of(relative: &str) -> String {
    match relative.rsplit_once('/') {
        Some((dir, _)) if !dir.is_empty() => dir.to_string(),
        _ => ".".to_string(),
    }
}

/// Joins `path` onto the root-relative directory `base` and normalises it. `None` when the
/// result is absolute or leaves the root.
pub fn join_relative(base: &str, path: &str) -> Option<String> {
    if Path::new(path).is_absolute() {
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let joined = if base == "." {
        PathBuf::from(path)
    } else {
        Path::new(base).join(path)
    };
    for comp in joined.components() {
        match comp {
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

fn read_prefix(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_READ_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn is_iac_file(name: &str) -> bool {
    [".tf", ".tf.json", ".tofu", ".tofu.json"]
        .iter()
        .any(|ext| name.ends_with(ext))
}

fn is_yaml(name: &str) -> bool {
    name.ends_with(".yml") || name.ends_with(".yaml")
}

fn is_dockerfile(name: &str) -> bool {
    if name.ends_with(".dockerignore") {
        return false;
    }
    name == "Dockerfile"
        || name == "Containerfile"
        || name.starts_with("Dockerfile.")
        || name.starts_with("Containerfile.")
        || name.ends_with(".Dockerfile")
        || name.ends_with(".dockerfile")
}

fn is_compose_file(name: &str) -> bool {
    let Some(stem) = name
        .strip_suffix(".yml")
        .or_else(|| name.strip_suffix(".yaml"))
    else {
        return false;
    };
    ["compose", "docker-compose"]
        .iter()
        .any(|base| stem == *base || stem.starts_with(&format!("{base}.")))
}

/// What one configuration file refers to.
#[derive(Debug, Default, PartialEq)]
struct ConfigReferences {
    /// Each cloud named, with what names it.
    clouds: Vec<(CloudProvider, String)>,
    /// `source` of each module block that is a local path.
    local_module_sources: Vec<String>,
}

impl ConfigReferences {
    fn add_cloud(&mut self, cloud: CloudProvider, what: String) {
        if !self.clouds.iter().any(|(c, _)| *c == cloud) {
            self.clouds.push((cloud, what));
        }
    }

    fn add_source(&mut self, source: &str, in_module: bool) {
        if source.starts_with("./") || source.starts_with("../") {
            if in_module {
                self.local_module_sources.push(source.to_string());
            }
        } else if let Some(cloud) = cloud_of_registry_source(source) {
            self.add_cloud(cloud, format!("uses the source \"{source}\""));
        }
    }
}

fn cloud_of_provider(name: &str) -> Option<CloudProvider> {
    match name {
        "aws" => Some(CloudProvider::Aws),
        "google" | "google-beta" => Some(CloudProvider::Gcp),
        "azurerm" => Some(CloudProvider::Azure),
        _ => None,
    }
}

fn cloud_of_resource_type(ty: &str) -> Option<CloudProvider> {
    cloud_of_provider(ty.split('_').next()?)
}

/// The cloud of a registry provider (`hashicorp/aws`) or module (`ns/name/aws`) source.
/// Local paths, URLs and git sources name none.
fn cloud_of_registry_source(source: &str) -> Option<CloudProvider> {
    if source.contains("::") || source.contains("://") || source.starts_with('/') {
        return None;
    }
    let address = source.split("//").next()?.split('?').next()?;
    let segments: Vec<&str> = address.split('/').collect();
    if segments.len() < 2 {
        return None;
    }
    cloud_of_provider(segments.last()?)
}

/// Removes `#`, `//` and `/* */` comments, keeping string contents and line breaks.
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
            '#' => skip_line(&mut chars, &mut out),
            '/' if chars.peek() == Some(&'/') => skip_line(&mut chars, &mut out),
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

fn skip_line(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, out: &mut String) {
    for n in chars.by_ref() {
        if n == '\n' {
            out.push('\n');
            break;
        }
    }
}

/// The first quoted string in `s`.
fn first_quoted(s: &str) -> Option<&str> {
    let start = s.find('"')? + 1;
    let len = s[start..].find('"')?;
    Some(&s[start..start + len])
}

/// Clouds and local module sources in an HCL file, ignoring comments.
fn references_in_hcl(body: &str) -> ConfigReferences {
    let text = strip_hcl_comments(body);
    let mut refs = ConfigReferences::default();
    let mut depth: i64 = 0;
    let mut in_module = false;
    for line in text.lines() {
        let t = line.trim();
        if depth == 0 {
            let block = t.split_whitespace().next().unwrap_or("");
            let label = first_quoted(t);
            match (block, label) {
                ("provider", Some(name)) => {
                    if let Some(cloud) = cloud_of_provider(name) {
                        refs.add_cloud(cloud, format!("configures provider \"{name}\""));
                    }
                }
                ("resource" | "data", Some(ty)) => {
                    if let Some(cloud) = cloud_of_resource_type(ty) {
                        refs.add_cloud(cloud, format!("uses {block} type {ty}"));
                    }
                }
                ("module", Some(_)) => in_module = true,
                _ => {}
            }
        }
        for value in source_assignments(t) {
            refs.add_source(value, in_module);
        }
        depth += t.matches('{').count() as i64 - t.matches('}').count() as i64;
        if depth <= 0 {
            depth = 0;
            in_module = false;
        }
    }
    refs
}

/// Every `source = "..."` on one line.
fn source_assignments(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(pos) = rest.find("source") {
        let before_ok = rest[..pos]
            .chars()
            .last()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let after = rest[pos + "source".len()..].trim_start();
        rest = &rest[pos + "source".len()..];
        if !before_ok {
            continue;
        }
        if let Some(value) = after.strip_prefix('=').map(str::trim_start) {
            if value.starts_with('"') {
                if let Some(v) = first_quoted(value) {
                    out.push(v);
                }
            }
        }
    }
    out
}

/// Clouds and local module sources in a `.tf.json` file.
fn references_in_json(body: &str) -> ConfigReferences {
    let mut refs = ConfigReferences::default();
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(body) else {
        return refs;
    };
    // Blocks may be one object or a list of objects.
    let objects =
        |v: Option<&serde_json::Value>| -> Vec<serde_json::Map<String, serde_json::Value>> {
            match v {
                Some(serde_json::Value::Object(m)) => vec![m.clone()],
                Some(serde_json::Value::Array(items)) => items
                    .iter()
                    .filter_map(|i| i.as_object().cloned())
                    .collect(),
                _ => Vec::new(),
            }
        };
    for providers in objects(doc.get("provider")) {
        for name in providers.keys() {
            if let Some(cloud) = cloud_of_provider(name) {
                refs.add_cloud(cloud, format!("configures provider \"{name}\""));
            }
        }
    }
    for block in ["resource", "data"] {
        for types in objects(doc.get(block)) {
            for ty in types.keys() {
                if let Some(cloud) = cloud_of_resource_type(ty) {
                    refs.add_cloud(cloud, format!("uses {block} type {ty}"));
                }
            }
        }
    }
    for modules in objects(doc.get("module")) {
        for module in modules.values() {
            for m in objects(Some(module)) {
                if let Some(source) = m.get("source").and_then(|s| s.as_str()) {
                    refs.add_source(source, true);
                }
            }
        }
    }
    for terraform in objects(doc.get("terraform")) {
        for required in objects(terraform.get("required_providers")) {
            for spec in required.values() {
                if let Some(source) = spec.get("source").and_then(|s| s.as_str()) {
                    refs.add_source(source, false);
                }
            }
        }
    }
    refs
}

/// `true` for an `apiVersion` a Kubernetes cluster serves: the core `v1`, a built-in group
/// without a dot, or a dotted API group, with a Kubernetes-style version. Groups of tools
/// that borrow the format (Backstage, Skaffold, kind, k3d) are excluded.
fn is_kubernetes_api_version(api_version: &str) -> bool {
    const BUILT_IN: &[&str] = &["apps", "batch", "autoscaling", "policy", "extensions"];
    const NOT_CLUSTER: &[&str] = &[
        "backstage.io",
        "kind.x-k8s.io",
        "k3d.io",
        "skaffold",
        "ctlptl.dev",
        "tilt.dev",
        "kustomize.config.k8s.io",
    ];
    let (group, version) = match api_version.rsplit_once('/') {
        Some((g, v)) => (g, v),
        None => ("", api_version),
    };
    let version_ok = version
        .strip_prefix('v')
        .and_then(|v| v.chars().next())
        .is_some_and(|c| c.is_ascii_digit());
    if !version_ok || NOT_CLUSTER.contains(&group) {
        return false;
    }
    group.is_empty() && version == "v1" || BUILT_IN.contains(&group) || group.contains('.')
}

/// Kinds of the YAML documents in `body` that declare a top-level `apiVersion` and `kind`
/// a cluster serves.
fn classify_yaml(body: &str) -> BTreeSet<FindingKind> {
    let mut kinds = BTreeSet::new();
    for doc in split_yaml_documents(body) {
        let api_version = top_level_value(doc, "apiVersion");
        let kind = top_level_value(doc, "kind");
        let (Some(api_version), Some(kind)) = (api_version, kind) else {
            continue;
        };
        if !is_kubernetes_api_version(api_version) {
            continue;
        }
        let class = if api_version.contains("toolkit.fluxcd.io/") {
            FindingKind::Flux
        } else if api_version.starts_with("argoproj.io/")
            && matches!(kind, "Application" | "ApplicationSet" | "AppProject")
        {
            FindingKind::ArgoCd
        } else {
            FindingKind::Kubernetes
        };
        kinds.insert(class);
    }
    kinds
}

fn split_yaml_documents(body: &str) -> Vec<&str> {
    let mut docs = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        if line.starts_with("---") {
            docs.push(&body[start..offset]);
            start = offset + line.len();
        }
        offset += line.len();
    }
    docs.push(&body[start..]);
    docs
}

/// The value of an unindented `key: value` line, without quotes.
fn top_level_value<'a>(doc: &'a str, key: &str) -> Option<&'a str> {
    doc.lines().find_map(|line| {
        let rest = line.strip_prefix(key)?.strip_prefix(':')?;
        let value = rest.trim().trim_matches(|c| c == '"' || c == '\'');
        (!value.is_empty()).then_some(value)
    })
}

/// A playbook is a top-level YAML list whose plays name `hosts` or import other playbooks.
fn is_ansible_playbook(body: &str) -> bool {
    let first = body
        .lines()
        .map(str::trim_end)
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#') && *l != "---");
    let Some(first) = first else { return false };
    if !first.starts_with("- ") && first != "-" {
        return false;
    }
    body.lines().any(|l| {
        let item = l.strip_prefix("- ").unwrap_or(l).trim_start();
        let top_level_item = l.starts_with("- ") || l.starts_with("  ");
        top_level_item && (item.starts_with("hosts:") || item.starts_with("import_playbook:"))
    })
}

/// `roles/<name>/tasks/main.yml`, anywhere in the tree.
fn is_ansible_role_tasks(relative: &str) -> bool {
    let segs: Vec<&str> = relative.split('/').collect();
    segs.len() >= 4 && {
        let n = segs.len();
        segs[n - 4] == "roles"
            && segs[n - 2] == "tasks"
            && matches!(segs[n - 1], "main.yml" | "main.yaml")
    }
}

/// The repository's default branch, read from `.git` without running git: `origin`'s HEAD
/// when the clone records it; else the one local branch; else the one of `main`, `master`,
/// `develop` and `trunk` that exists locally; else the checked-out branch. `.git` may be a
/// directory or, in worktrees and submodules, a `gitdir:` file. `None` without a repository
/// or on a detached HEAD with nothing else to go on.
pub fn default_branch(root: &Path) -> Option<String> {
    let git_dir = git_dir(root)?;
    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|c| git_dir.join(c.trim()))
        .unwrap_or_else(|| git_dir.clone());
    let symbolic = |file: PathBuf, prefix: &str| -> Option<String> {
        let raw = fs::read_to_string(file).ok()?;
        raw.trim()
            .strip_prefix("ref: ")?
            .strip_prefix(prefix)
            .map(str::to_string)
    };
    if let Some(b) = symbolic(
        common_dir.join("refs/remotes/origin/HEAD"),
        "refs/remotes/origin/",
    ) {
        return Some(b);
    }
    let head = symbolic(git_dir.join("HEAD"), "refs/heads/");
    let local = local_branches(&common_dir);
    if local.len() == 1 {
        return local.into_iter().next();
    }
    let usual: Vec<&str> = ["main", "master", "develop", "trunk"]
        .into_iter()
        .filter(|b| local.contains(*b))
        .collect();
    if let [only] = usual.as_slice() {
        return Some(only.to_string());
    }
    head
}

fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let raw = fs::read_to_string(&dot_git).ok()?;
    let target = raw.trim().strip_prefix("gitdir:")?.trim();
    let path = Path::new(target);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    })
}

/// Local branch names from `refs/heads` and `packed-refs`.
fn local_branches(common_dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let heads = common_dir.join("refs/heads");
    let mut stack = vec![heads.clone()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(name) = path.strip_prefix(&heads) {
                out.insert(name.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    if let Ok(packed) = fs::read_to_string(common_dir.join("packed-refs")) {
        for line in packed.lines() {
            if let Some((_, name)) = line.split_once(' ') {
                if let Some(b) = name.strip_prefix("refs/heads/") {
                    out.insert(b.to_string());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_documents_are_classified_by_api_group() {
        let body = "apiVersion: apps/v1\nkind: Deployment\n---\napiVersion: kustomize.toolkit.fluxcd.io/v1\nkind: Kustomization\n---\napiVersion: argoproj.io/v1alpha1\nkind: Application\n---\napiVersion: argoproj.io/v1alpha1\nkind: Rollout\n";
        assert_eq!(
            classify_yaml(body).into_iter().collect::<Vec<_>>(),
            vec![
                FindingKind::Kubernetes,
                FindingKind::Flux,
                FindingKind::ArgoCd
            ]
        );
        // Nested keys and workflow files are not manifests.
        assert!(classify_yaml("on: push\njobs:\n  x:\n    kind: Deployment\n").is_empty());
    }

    #[test]
    fn tool_files_shaped_like_manifests_are_not_kubernetes() {
        for body in [
            "apiVersion: backstage.io/v1alpha1\nkind: Component\nmetadata:\n  name: x\n",
            "apiVersion: skaffold/v4beta6\nkind: Config\n",
            "apiVersion: kind.x-k8s.io/v1alpha4\nkind: Cluster\n",
            "apiVersion: 2\nkind: thing\n",
        ] {
            assert!(classify_yaml(body).is_empty(), "{body}");
        }
        for body in [
            "apiVersion: v1\nkind: ConfigMap\n",
            "apiVersion: batch/v1\nkind: Job\n",
            "apiVersion: networking.k8s.io/v1\nkind: Ingress\n",
        ] {
            assert_eq!(
                classify_yaml(body).into_iter().collect::<Vec<_>>(),
                vec![FindingKind::Kubernetes],
                "{body}"
            );
        }
    }

    #[test]
    fn playbooks_are_top_level_lists_of_plays() {
        assert!(is_ansible_playbook(
            "---\n- hosts: web\n  tasks:\n    - ping:\n"
        ));
        assert!(is_ansible_playbook(
            "- name: site\n  hosts: all\n  roles: [x]\n"
        ));
        assert!(is_ansible_playbook("- import_playbook: web.yml\n"));
        assert!(!is_ansible_playbook("items:\n  - hosts: web\n"));
        assert!(!is_ansible_playbook("- a\n- b\n"));
    }

    #[test]
    fn commented_out_providers_name_no_cloud() {
        let body = "# we no longer use provider \"aws\" here\n// resource \"aws_s3_bucket\" \"x\" {}\n/* data \"google_project\" \"p\" {} */\nterraform {\n  required_providers {\n    hcloud = { source = \"hetznercloud/hcloud\" }\n  }\n}\nprovider \"hcloud\" {}\nresource \"hcloud_server\" \"web\" { name = \"# not a comment\" }\n";
        assert_eq!(references_in_hcl(body), ConfigReferences::default());
    }

    #[test]
    fn clouds_come_from_providers_resource_types_and_registry_sources() {
        let refs = references_in_hcl(
            "resource \"azurerm_resource_group\" \"x\" {}\nmodule \"vpc\" {\n  source = \"terraform-aws-modules/vpc/aws//modules/x\"\n}\n",
        );
        let clouds: Vec<CloudProvider> = refs.clouds.iter().map(|(c, _)| *c).collect();
        assert_eq!(clouds, vec![CloudProvider::Azure, CloudProvider::Aws]);
        let only_required = references_in_hcl(
            "terraform {\n  required_providers {\n    google = {\n      source = \"hashicorp/google\"\n    }\n  }\n}\n",
        );
        assert_eq!(only_required.clouds[0].0, CloudProvider::Gcp);
        assert!(references_in_hcl(
            "module \"x\" {\n  source = \"git::https://e.com/aws.git\"\n}\n"
        )
        .clouds
        .is_empty());
    }

    #[test]
    fn json_configuration_names_clouds_and_local_modules() {
        let refs = references_in_json(
            r#"{"resource":{"google_storage_bucket":{"b":{}}},"module":{"net":{"source":"../shared/net"}},"terraform":{"required_providers":{"aws":{"source":"hashicorp/aws"}}}}"#,
        );
        let clouds: Vec<CloudProvider> = refs.clouds.iter().map(|(c, _)| *c).collect();
        assert_eq!(clouds, vec![CloudProvider::Gcp, CloudProvider::Aws]);
        assert_eq!(refs.local_module_sources, vec!["../shared/net".to_string()]);
    }

    #[test]
    fn only_module_block_sources_are_local_module_calls() {
        let refs = references_in_hcl(
            "module \"net\" {\n  source = \"./network\"\n  cidr   = \"10.0.0.0/16\"\n}\nresource \"null_resource\" \"x\" {\n  provisioner \"file\" {\n    source = \"./files\"\n  }\n}\n",
        );
        assert_eq!(refs.local_module_sources, vec!["./network".to_string()]);
    }

    #[test]
    fn relative_joins_stay_inside_the_root() {
        assert_eq!(
            join_relative("infra/live", "../shared/net").as_deref(),
            Some("infra/shared/net")
        );
        assert_eq!(
            join_relative(".", "./x/Dockerfile").as_deref(),
            Some("x/Dockerfile")
        );
        assert_eq!(join_relative("a", "..").as_deref(), Some("."));
        assert_eq!(join_relative("a", "../../out"), None);
        assert_eq!(join_relative(".", "/etc"), None);
    }

    #[test]
    fn container_file_names() {
        for yes in [
            "Dockerfile",
            "Dockerfile.worker",
            "api.Dockerfile",
            "Containerfile",
        ] {
            assert!(is_dockerfile(yes), "{yes}");
        }
        assert!(!is_dockerfile("Dockerfile.dockerignore"));
        for yes in [
            "compose.yaml",
            "docker-compose.yml",
            "docker-compose.override.yml",
            "compose.prod.yaml",
        ] {
            assert!(is_compose_file(yes), "{yes}");
        }
        assert!(!is_compose_file("composer.yml"));
        assert!(!is_compose_file("docker-compose.json"));
    }
}
