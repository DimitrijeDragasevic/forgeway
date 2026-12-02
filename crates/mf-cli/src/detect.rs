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

/// Path segments whose OpenTofu/Terraform directories are never root modules, and why.
const NOT_ROOT_SEGMENTS: &[(&str, &str)] = &[
    ("modules", "under a modules directory"),
    ("examples", "an example"),
    ("example", "an example"),
    ("fixtures", "a test fixture"),
    ("test-fixtures", "a test fixture"),
    ("testdata", "a test fixture"),
];

/// Directory names whose module calls, and those of the directories below them, do not make
/// the module they call a child: a test calls the real module. They exclude nothing by
/// name, since `live/test/us-east-1` is as likely an environment as `test/fixture` a fixture.
const TEST_DIRS: &[&str] = &["test", "tests"];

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
    /// The Dockerfile its `build` points to, relative to the scanned root. Not yet checked
    /// to exist or to stay inside the root once symlinks are resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dockerfile: Option<String>,
    /// Whether it has a `build` key, whatever the reader made of it.
    pub builds: bool,
    /// What the reader could not follow: an inline Dockerfile, `extends`, or a Dockerfile
    /// given as an absolute path or outside the repository.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The override file that defines it, when the base file does not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defined_in: Option<String>,
}

/// A compose file and the services it declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ComposeFile {
    /// Path relative to the scanned root.
    pub path: String,
    pub services: Vec<ComposeService>,
    /// Override files applied on top of this one, as `docker compose` applies them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub overrides: Vec<String>,
    /// Services that could not be read, and why; none of them is recorded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unreadable: Vec<String>,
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
        !self.truncated
            && self.iac_dirs.is_empty()
            && self.engine_evidence.is_empty()
            && self.cloud_evidence.is_empty()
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
                    Some(err) => {
                        out.push_str(&format!("    {}  (not read: the file {err})\n", c.path))
                    }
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
                        for why in &c.unreadable {
                            out.push_str(&format!("      unreadable: {why}\n"));
                        }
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
    // Directory called as a local module -> the files that call it.
    let mut called: BTreeMap<String, Vec<String>> = BTreeMap::new();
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
                        called.entry(target).or_default().push(relative.clone());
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
                    let uncommented = strip_hcl_comments(&body);
                    if uncommented.contains("registry.opentofu.org/") {
                        evidence.push(EngineEvidence {
                            engine: IacEngineKind::OpenTofu,
                            reason: format!(
                                "{relative} locks providers from registry.opentofu.org"
                            ),
                        });
                    }
                    if uncommented.contains("registry.terraform.io/") {
                        evidence.push(EngineEvidence {
                            engine: IacEngineKind::Terraform,
                            reason: format!(
                                "{relative} locks providers from registry.terraform.io"
                            ),
                        });
                    }
                }
                continue;
            }
            ".opentofu-version" | ".terraform-version" => {
                if let Some(body) = read_prefix(path) {
                    let has_version = body
                        .lines()
                        .any(|line| !line.split('#').next().unwrap_or("").trim().is_empty());
                    if has_version {
                        let (engine, article) = if name == ".opentofu-version" {
                            (IacEngineKind::OpenTofu, "an")
                        } else {
                            (IacEngineKind::Terraform, "a")
                        };
                        evidence.push(EngineEvidence {
                            engine,
                            reason: format!("{relative} pins {article} {engine} version"),
                        });
                    }
                }
                continue;
            }
            ".tool-versions" => {
                if let Some(body) = read_prefix(path) {
                    for line in body.lines() {
                        let line = line.split('#').next().unwrap_or("");
                        let mut parts = line.split_whitespace();
                        let tool = parts.next().unwrap_or("");
                        if parts.next().is_none() {
                            continue;
                        }
                        let (engine, article) = match tool {
                            "opentofu" => (IacEngineKind::OpenTofu, "an"),
                            "terraform" => (IacEngineKind::Terraform, "a"),
                            _ => continue,
                        };
                        evidence.push(EngineEvidence {
                            engine,
                            reason: format!("{relative} pins {article} {engine} version"),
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
                    let uncommented = strip_yaml_comments(&body);
                    if uncommented.contains("opentofu/setup-opentofu") {
                        evidence.push(EngineEvidence {
                            engine: IacEngineKind::OpenTofu,
                            reason: format!("{relative} installs OpenTofu"),
                        });
                    }
                    if uncommented.contains("hashicorp/setup-terraform") {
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

/// Why `dir` is not a root module, or `None` when it is one. One rule set:
///
/// - a directory with a segment in [`NOT_ROOT_SEGMENTS`] is never a candidate, and no
///   other name excludes one;
/// - a directory another directory calls through a local `module` source is not a root,
///   unless every such caller is an example, fixture or test directory (a segment in
///   [`NOT_ROOT_SEGMENTS`] other than `modules`, or named `test`/`tests`, or below one).
///   Calls from `modules/` count.
fn not_root_reason(dir: &str, called: &BTreeMap<String, Vec<String>>) -> Option<String> {
    if let Some(why) = excluded_by_path(dir) {
        return Some(why);
    }
    called
        .get(dir)?
        .iter()
        .find(|caller| {
            let caller_dir = parent_of(caller);
            caller_dir != dir && !is_example_or_test(&caller_dir)
        })
        .map(|caller| format!("called by {caller}"))
}

/// Why a directory is not a candidate root module, from its path alone.
fn excluded_by_path(dir: &str) -> Option<String> {
    dir.split('/').find_map(|seg| {
        NOT_ROOT_SEGMENTS
            .iter()
            .find(|(name, _)| *name == seg)
            .map(|(_, why)| why.to_string())
    })
}

/// Whether a calling directory is an example, a test fixture or a test directory, whose
/// calls do not make the module it calls a child.
fn is_example_or_test(dir: &str) -> bool {
    dir.split('/').any(|seg| {
        TEST_DIRS.contains(&seg)
            || NOT_ROOT_SEGMENTS
                .iter()
                .any(|(name, _)| *name != "modules" && *name == seg)
    })
}

/// Reads one compose file, given relative to `root`, and lists its services. A file that is
/// not valid YAML, has no `services` mapping, or names a service with an empty name comes
/// back with `error` set.
pub fn read_compose_file(root: &Path, relative: &str) -> ComposeFile {
    read_compose_overlay(root, relative, &[])
}

/// Reads `base` with each of `overrides` applied on top, in order, as `docker compose`
/// applies `compose.override.yaml`: a service named in both is one service, and the later
/// file wins per field (mappings such as `build` merge key by key). An override that cannot
/// be read makes the whole result unreadable rather than wrong.
pub fn read_compose_overlay(root: &Path, base: &str, overrides: &[String]) -> ComposeFile {
    let mut file = ComposeFile {
        path: base.to_string(),
        services: Vec::new(),
        overrides: overrides.to_vec(),
        unreadable: Vec::new(),
        error: None,
    };
    let mut services = match load_services(root, base) {
        Ok(s) => s,
        Err(err) => {
            file.error = Some(err);
            return file;
        }
    };
    // Services the base file does not define -> the override file that first does.
    let mut defined_in: Vec<(serde_yaml_ng::Value, String)> = Vec::new();
    for over in overrides {
        match load_services(root, over) {
            Ok(layer) => {
                for (key, value) in layer {
                    match services.get_mut(&key) {
                        Some(existing) => merge_yaml(existing, value),
                        None => {
                            defined_in.push((key.clone(), over.clone()));
                            services.insert(key, value);
                        }
                    }
                }
            }
            Err(err) => {
                file.error = Some(format!("has the override {over}, which {err}"));
                return file;
            }
        }
    }
    let compose_dir = parent_of(base);
    for (key, spec) in &services {
        let Some(name) = key.as_str() else {
            let shown = serde_yaml_ng::to_string(key).unwrap_or_default();
            file.unreadable
                .push(format!("a service key `{}` is not a string", shown.trim()));
            continue;
        };
        if name.trim().is_empty() {
            file.error = Some("names a service with an empty name".to_string());
            file.services.clear();
            return file;
        }
        if !spec.is_mapping() {
            file.unreadable
                .push(format!("service `{name}` is not a mapping"));
            continue;
        }
        let mut service = read_service(root, &compose_dir, name, spec);
        service.defined_in = defined_in
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, over)| over.clone());
        file.services.push(service);
    }
    file
}

fn read_service(
    root: &Path,
    compose_dir: &str,
    name: &str,
    spec: &serde_yaml_ng::Value,
) -> ComposeService {
    let image = spec
        .get("image")
        .and_then(|i| i.as_str())
        .map(str::to_string);
    let build = spec.get("build");
    let mut note = None;
    let mut dockerfile = None;
    if let Some(build) = build {
        if build.get("dockerfile_inline").is_some() {
            note = Some("builds from an inline Dockerfile (dockerfile_inline)".to_string());
        } else {
            let context = build.get("context").and_then(|c| c.as_str()).unwrap_or(".");
            let file = build
                .get("dockerfile")
                .and_then(|d| d.as_str())
                .unwrap_or("Dockerfile");
            let written = if context == "." {
                file.to_string()
            } else {
                format!("{context}/{file}")
            };
            if Path::new(context).is_absolute() || Path::new(file).is_absolute() {
                note = Some(format!(
                    "builds from {written}, an absolute path, so no Dockerfile is recorded"
                ));
            } else {
                dockerfile = join_compose_build(root, compose_dir, &format!("{context}/{file}"));
                if dockerfile.is_none() {
                    note = Some(format!(
                        "builds from {written}, which is outside the repository, so no Dockerfile is recorded"
                    ));
                }
            }
        }
    }
    if note.is_none() && image.is_none() && build.is_none() {
        if let Some(extends) = spec.get("extends") {
            let from = extends
                .as_str()
                .or_else(|| extends.get("service").and_then(|s| s.as_str()))
                .unwrap_or("another service");
            note = Some(format!(
                "extends `{from}`; its image and build were not read"
            ));
        }
    }
    ComposeService {
        name: name.to_string(),
        image,
        dockerfile,
        builds: build.is_some(),
        note,
        defined_in: None,
    }
}

/// The `services` mapping of one compose file, with YAML merge keys (`<<: *anchor`) applied.
fn load_services(root: &Path, relative: &str) -> Result<serde_yaml_ng::Mapping, String> {
    let body = read_prefix(&root.join(relative)).ok_or("could not be read")?;
    let mut doc: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(&body).map_err(|err| format!("is not valid YAML ({err})"))?;
    // A merged anchor may itself hold a merge key; apply until none is left.
    let mut rounds = 0;
    while has_merge_key(&doc) {
        rounds += 1;
        if rounds > MAX_MERGE_ROUNDS {
            return Err("nests YAML merge keys too deeply to read".to_string());
        }
        doc.apply_merge()
            .map_err(|err| format!("has a YAML merge key that cannot be applied ({err})"))?;
    }
    let mut services = match doc.get("services") {
        Some(serde_yaml_ng::Value::Mapping(m)) => m.clone(),
        _ => return Err("has no `services` mapping".to_string()),
    };
    // `build: ./api` is short for `build: {context: ./api}`; written out, an override's
    // `build` mapping merges over it field by field, as `docker compose` merges it.
    for spec in services.values_mut() {
        if let Some(build) = spec.get_mut("build") {
            if let serde_yaml_ng::Value::String(context) = build {
                let mut long = serde_yaml_ng::Mapping::new();
                long.insert("context".into(), context.clone().into());
                *build = serde_yaml_ng::Value::Mapping(long);
            }
        }
    }
    Ok(services)
}

const MAX_MERGE_ROUNDS: usize = 16;

fn has_merge_key(value: &serde_yaml_ng::Value) -> bool {
    match value {
        serde_yaml_ng::Value::Mapping(m) => m.contains_key("<<") || m.values().any(has_merge_key),
        serde_yaml_ng::Value::Sequence(items) => items.iter().any(has_merge_key),
        serde_yaml_ng::Value::Tagged(t) => has_merge_key(&t.value),
        _ => false,
    }
}

/// Lays `over` on top of `base`: mappings merge key by key, anything else is replaced.
fn merge_yaml(base: &mut serde_yaml_ng::Value, over: serde_yaml_ng::Value) {
    match (base, over) {
        (serde_yaml_ng::Value::Mapping(b), serde_yaml_ng::Value::Mapping(o)) => {
            for (key, value) in o {
                match b.get_mut(&key) {
                    Some(existing) => merge_yaml(existing, value),
                    None => {
                        b.insert(key, value);
                    }
                }
            }
        }
        (b, o) => *b = o,
    }
}

/// Pairs each compose override file (`compose.override.yaml`, `docker-compose.override.yml`)
/// with the base file of the same name in the same directory, when that base is among
/// `paths`. Returns each base with its overrides, and every other file on its own, in the
/// order of `paths`.
pub fn group_compose_overrides(paths: &[String]) -> Vec<(String, Vec<String>)> {
    let base_of = |path: &str| -> Option<String> {
        let (dir, name) = match path.rsplit_once('/') {
            Some((d, n)) => (Some(d), n),
            None => (None, path),
        };
        let base_stem = match name {
            "compose.override.yml" | "compose.override.yaml" => "compose.",
            "docker-compose.override.yml" | "docker-compose.override.yaml" => "docker-compose.",
            _ => return None,
        };
        ["yml", "yaml"].iter().find_map(|ext| {
            let base_name = format!("{base_stem}{ext}");
            let base = match dir {
                Some(d) => format!("{d}/{base_name}"),
                None => base_name,
            };
            paths.contains(&base).then_some(base)
        })
    };
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for path in paths {
        if base_of(path).is_none() {
            groups.push((path.clone(), Vec::new()));
        }
    }
    for path in paths {
        if let Some(base) = base_of(path) {
            if let Some(group) = groups.iter_mut().find(|(b, _)| *b == base) {
                group.1.push(path.clone());
            }
        }
    }
    groups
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

/// Joins a compose `build` path onto `compose_dir` without collapsing `..` across
/// unverified segments that could be symlinks, so `resolve_inside` checks them on the real
/// filesystem. Returns `None` when the path is absolute or climbs above the repository root.
fn join_compose_build(root: &Path, compose_dir: &str, rel_build: &str) -> Option<String> {
    if Path::new(rel_build).is_absolute() {
        return None;
    }
    let mut parts: Vec<String> = if compose_dir == "." {
        Vec::new()
    } else {
        compose_dir.split('/').map(str::to_string).collect()
    };
    let mut real_prefix_len = 0usize;
    let mut cur = root.to_path_buf();
    for seg in &parts {
        cur.push(seg);
        if fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_dir()) {
            real_prefix_len += 1;
        } else {
            break;
        }
    }
    for comp in Path::new(rel_build).components() {
        match comp {
            Component::Normal(p) => parts.push(p.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.is_empty() {
                    return None;
                } else if parts.len() <= real_prefix_len {
                    parts.pop();
                    real_prefix_len = parts.len();
                } else {
                    parts.push("..".to_string());
                }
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

/// `true` for the names Dockerfiles go by: `Dockerfile`, `Containerfile`, `Dockerfile.*`,
/// `Containerfile.*`, `*.Dockerfile` and `*.dockerfile`.
pub fn is_dockerfile(name: &str) -> bool {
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

/// Strips YAML `#` comments (at start of line or preceded by whitespace outside single- and
/// double-quoted scalars), keeping quoted contents and line breaks.
fn strip_yaml_comments(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    for line in body.lines() {
        let mut chars = line.chars().peekable();
        let mut in_single = false;
        let mut in_double = false;
        let mut prev_ws_or_bol = true;
        while let Some(c) = chars.next() {
            if in_single {
                out.push(c);
                if c == '\'' {
                    if chars.peek() == Some(&'\'') {
                        out.push(chars.next().unwrap());
                    } else {
                        in_single = false;
                    }
                }
                continue;
            }
            if in_double {
                out.push(c);
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                } else if c == '"' {
                    in_double = false;
                }
                continue;
            }
            if c == '#' && prev_ws_or_bol {
                break;
            }
            if c == '\'' {
                in_single = true;
                prev_ws_or_bol = false;
            } else if c == '"' {
                in_double = true;
                prev_ws_or_bol = false;
            } else {
                prev_ws_or_bol = c == ' ' || c == '\t';
            }
            out.push(c);
        }
        out.push('\n');
    }
    out
}

/// Parses an HCL heredoc introducer (`<<MARKER` or `<<-MARKER`) at the start of `s`,
/// returning `(indented, marker, header_byte_len)`.
fn hcl_heredoc_header(s: &str) -> Option<(bool, &str, usize)> {
    let rest = s.strip_prefix("<<")?;
    let (indented, rest) = match rest.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let mut marker_len = first.len_utf8();
    for (idx, ch) in chars {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            marker_len = idx + ch.len_utf8();
        } else {
            break;
        }
    }
    let header_len = 2 + usize::from(indented) + marker_len;
    Some((indented, &rest[..marker_len], header_len))
}

/// Advances `i` past the heredoc body starting at `&body[i..]` (right after `\n`), appending
/// lines to `out` when `Some`.
fn consume_hcl_heredoc(
    body: &str,
    mut i: usize,
    indented: bool,
    marker: &str,
    mut out: Option<&mut String>,
) -> usize {
    while i < body.len() {
        let line_end = body[i..].find('\n').map_or(body.len(), |pos| i + pos + 1);
        let line = &body[i..line_end];
        if let Some(buf) = out.as_deref_mut() {
            buf.push_str(line);
        }
        i = line_end;
        let trimmed_eol = line.trim_end_matches('\n').trim_end_matches('\r');
        let closes = if indented {
            trimmed_eol.trim_start_matches([' ', '\t']) == marker
        } else {
            trimmed_eol == marker
        };
        if closes {
            break;
        }
    }
    i
}

/// Scans a double-quoted HCL string starting at `body[start_quote] == '"'`, handling `\"`,
/// `\\`, and arbitrarily nested `${...}` / `%{...}` template interpolations iteratively on an
/// explicit mode stack so deeply nested templates never overflow the call stack.
fn scan_hcl_string(body: &str, start_quote: usize) -> (String, usize) {
    #[derive(Clone, Copy)]
    enum ScanMode {
        TopString,
        NestedString,
        Interp(usize),
    }

    let mut i = start_quote + 1;
    let mut content = String::new();
    let mut modes = vec![ScanMode::TopString];

    while let Some(mode) = modes.last().copied() {
        if i >= body.len() {
            break;
        }
        let rest = &body[i..];
        match mode {
            ScanMode::TopString | ScanMode::NestedString => {
                let is_top = matches!(mode, ScanMode::TopString);
                if let Some(after_slash) = rest.strip_prefix('\\') {
                    i += 1;
                    if !is_top {
                        content.push('\\');
                    }
                    if let Some(escaped) = after_slash.chars().next() {
                        content.push(escaped);
                        i += escaped.len_utf8();
                    }
                } else if rest.starts_with("$${") {
                    content.push_str(if is_top { "${" } else { "$${" });
                    i += 3;
                } else if rest.starts_with("%%{") {
                    content.push_str(if is_top { "%{" } else { "%%{" });
                    i += 3;
                } else if rest.starts_with("${") || rest.starts_with("%{") {
                    content.push_str(&rest[..2]);
                    i += 2;
                    modes.push(ScanMode::Interp(1));
                } else if rest.starts_with('"') {
                    modes.pop();
                    if is_top {
                        return (content, i + 1);
                    }
                    content.push('"');
                    i += 1;
                } else if rest.starts_with('\n') {
                    modes.pop();
                    if is_top {
                        return (content, i);
                    }
                } else {
                    let ch = rest.chars().next().unwrap();
                    content.push(ch);
                    i += ch.len_utf8();
                }
            }
            ScanMode::Interp(depth) => {
                if rest.starts_with('"') {
                    content.push('"');
                    i += 1;
                    modes.push(ScanMode::NestedString);
                } else if rest.starts_with('#') || rest.starts_with("//") {
                    i = rest.find('\n').map_or(body.len(), |p| i + p);
                } else if rest.starts_with("/*") {
                    i += 2;
                    if let Some(end) = body[i..].find("*/") {
                        i += end + 2;
                    } else {
                        i = body.len();
                    }
                } else if rest.starts_with('{') {
                    *modes.last_mut().unwrap() = ScanMode::Interp(depth + 1);
                    content.push('{');
                    i += 1;
                } else if rest.starts_with('}') {
                    content.push('}');
                    i += 1;
                    if depth == 1 {
                        modes.pop();
                    } else {
                        *modes.last_mut().unwrap() = ScanMode::Interp(depth - 1);
                    }
                } else {
                    let ch = rest.chars().next().unwrap();
                    content.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }
    (content, i)
}

/// Removes `#`, `//` and `/* */` comments, keeping string contents, heredoc bodies and line
/// breaks.
fn strip_hcl_comments(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut pending_heredocs: Vec<(bool, &str)> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        if rest.starts_with('\n') {
            out.push('\n');
            i += 1;
            for (indented, marker) in pending_heredocs.drain(..) {
                i = consume_hcl_heredoc(body, i, indented, marker, Some(&mut out));
            }
        } else if rest.starts_with('"') {
            let (_, next_i) = scan_hcl_string(body, i);
            out.push_str(&body[i..next_i]);
            i = next_i;
        } else if let Some((indented, marker, len)) = hcl_heredoc_header(rest) {
            out.push_str(&rest[..len]);
            pending_heredocs.push((indented, marker));
            i += len;
        } else if rest.starts_with('#') || rest.starts_with("//") {
            i = rest.find('\n').map_or(body.len(), |p| i + p);
        } else if rest.starts_with("/*") {
            i += 2;
            let end = body[i..].find("*/").map_or(body.len(), |p| i + p + 2);
            for b in body[i..end].bytes() {
                if b == b'\n' {
                    out.push('\n');
                }
            }
            i = end;
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum HclToken {
    Ident(String),
    Str(String),
    LBrace,
    RBrace,
    Eq,
    Dot,
    Other,
}

fn tokenize_hcl(body: &str) -> Vec<HclToken> {
    let mut tokens = Vec::new();
    let mut pending_heredocs: Vec<(bool, &str)> = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let rest = &body[i..];
        if rest.starts_with([' ', '\t', '\r']) {
            i += 1;
        } else if rest.starts_with('\n') {
            i += 1;
            for (indented, marker) in pending_heredocs.drain(..) {
                i = consume_hcl_heredoc(body, i, indented, marker, None);
            }
        } else if rest.starts_with('#') || rest.starts_with("//") {
            i = rest.find('\n').map_or(body.len(), |p| i + p);
        } else if rest.starts_with("/*") {
            i += 2;
            i = body[i..].find("*/").map_or(body.len(), |p| i + p + 2);
        } else if rest.starts_with('"') {
            let (s, next_i) = scan_hcl_string(body, i);
            tokens.push(HclToken::Str(s));
            i = next_i;
        } else if let Some((indented, marker, len)) = hcl_heredoc_header(rest) {
            pending_heredocs.push((indented, marker));
            tokens.push(HclToken::Other);
            i += len;
        } else if rest.starts_with('{') {
            tokens.push(HclToken::LBrace);
            i += 1;
        } else if rest.starts_with('}') {
            tokens.push(HclToken::RBrace);
            i += 1;
        } else if rest.starts_with("==") || rest.starts_with("=>") || rest.starts_with("!=") {
            tokens.push(HclToken::Other);
            i += 2;
        } else if rest.starts_with('=') {
            tokens.push(HclToken::Eq);
            i += 1;
        } else if rest.starts_with('.') {
            tokens.push(HclToken::Dot);
            i += 1;
        } else {
            let ch = rest.chars().next().unwrap();
            if ch.is_ascii_alphabetic() || ch == '_' {
                let mut len = ch.len_utf8();
                for (idx, c) in rest[len..].char_indices() {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        len = ch.len_utf8() + idx + c.len_utf8();
                    } else {
                        break;
                    }
                }
                tokens.push(HclToken::Ident(rest[..len].to_string()));
                i += len;
            } else {
                tokens.push(HclToken::Other);
                i += ch.len_utf8();
            }
        }
    }
    tokens
}

/// Clouds and local module sources in an HCL file, ignoring comments, heredoc bodies and
/// braces inside string literals.
fn references_in_hcl(body: &str) -> ConfigReferences {
    let tokens = tokenize_hcl(body);
    let mut refs = ConfigReferences::default();
    let mut depth: i64 = 0;
    let mut in_module = false;
    let mut i = 0;
    while i < tokens.len() {
        if depth == 0 {
            if let HclToken::Ident(block) = &tokens[i] {
                let mut j = i + 1;
                let mut labels: Vec<&str> = Vec::new();
                while let Some(HclToken::Ident(s) | HclToken::Str(s)) = tokens.get(j) {
                    labels.push(s.as_str());
                    j += 1;
                }
                if matches!(tokens.get(j), Some(HclToken::LBrace)) {
                    match (block.as_str(), labels.as_slice()) {
                        ("provider", [name, ..]) => {
                            if let Some(cloud) = cloud_of_provider(name) {
                                refs.add_cloud(cloud, format!("configures provider \"{name}\""));
                            }
                        }
                        ("resource" | "data", [ty, ..]) => {
                            if let Some(cloud) = cloud_of_resource_type(ty) {
                                refs.add_cloud(cloud, format!("uses {block} type {ty}"));
                            }
                        }
                        ("module", [_, ..]) => in_module = true,
                        _ => {}
                    }
                    depth = 1;
                    i = j + 1;
                    continue;
                }
            }
        }
        match &tokens[i] {
            HclToken::Ident(name)
                if name == "source"
                    && !matches!(
                        i.checked_sub(1).and_then(|p| tokens.get(p)),
                        Some(HclToken::Dot)
                    ) =>
            {
                if let (Some(HclToken::Eq), Some(HclToken::Str(val))) =
                    (tokens.get(i + 1), tokens.get(i + 2))
                {
                    refs.add_source(val, in_module && depth == 1);
                    i += 3;
                    continue;
                }
            }
            HclToken::LBrace => depth += 1,
            HclToken::RBrace => {
                depth -= 1;
                if depth <= 0 {
                    depth = 0;
                    in_module = false;
                }
            }
            _ => {}
        }
        i += 1;
    }
    refs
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

/// The branch `origin` names as its default, read from `refs/remotes/origin/HEAD` in `.git`
/// without running git or touching the network. `.git` may be a directory or, in worktrees
/// and submodules, a `gitdir:` file. A local branch, however lone, and the checked-out branch
/// are not evidence: a single-branch clone of a feature branch has only that branch.
pub fn default_branch(root: &Path) -> Option<String> {
    let git_dir = git_dir(root)?;
    let common_dir = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|c| git_dir.join(c.trim()))
        .unwrap_or_else(|| git_dir.clone());
    let raw = fs::read_to_string(common_dir.join("refs/remotes/origin/HEAD")).ok()?;
    let branch = raw
        .trim()
        .strip_prefix("ref: ")?
        .strip_prefix("refs/remotes/origin/")?;
    (!branch.is_empty()).then(|| branch.to_string())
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

    fn compose_tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (path, body) in files {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        dir
    }

    fn images(file: &ComposeFile) -> Vec<(&str, Option<&str>)> {
        file.services
            .iter()
            .map(|s| (s.name.as_str(), s.image.as_deref()))
            .collect()
    }

    #[test]
    fn yaml_merge_keys_are_applied_including_nested_ones() {
        let body = "x-base: &base\n  image: postgres:16\nx-db: &db\n  <<: *base\n  restart: always\nservices:\n  db:\n    <<: *db\n  api:\n    <<: [*base]\n    image: ghcr.io/acme/api:1\n";
        let repo = compose_tree(&[("compose.yaml", body)]);
        let file = read_compose_file(repo.path(), "compose.yaml");
        assert_eq!(file.error, None);
        assert_eq!(
            images(&file),
            vec![
                ("db", Some("postgres:16")),
                ("api", Some("ghcr.io/acme/api:1"))
            ],
            "a merged key fills in; a key written in the service wins"
        );
    }

    #[test]
    fn a_merge_key_that_cannot_be_applied_makes_the_file_unreadable() {
        let body = "services:\n  db:\n    <<: not-a-mapping\n";
        let repo = compose_tree(&[("compose.yaml", body)]);
        let file = read_compose_file(repo.path(), "compose.yaml");
        let err = file.error.expect("unreadable, not read wrongly");
        assert!(err.contains("merge key"), "{err}");
        assert!(file.services.is_empty());
    }

    #[test]
    fn override_files_overlay_their_base_per_service_and_field() {
        let repo = compose_tree(&[
            (
                "compose.yaml",
                "services:\n  web:\n    build:\n      context: web\n    image: acme/web:1\n  db:\n    image: postgres:16\n",
            ),
            (
                "compose.override.yaml",
                "services:\n  web:\n    build:\n      dockerfile: Dockerfile.dev\n  cache:\n    image: redis:7\n",
            ),
        ]);
        let file = read_compose_overlay(
            repo.path(),
            "compose.yaml",
            &["compose.override.yaml".to_string()],
        );
        assert_eq!(file.error, None);
        let web = &file.services[0];
        assert_eq!(
            (
                web.name.as_str(),
                web.image.as_deref(),
                web.dockerfile.as_deref()
            ),
            ("web", Some("acme/web:1"), Some("web/Dockerfile.dev")),
            "build merges key by key; the base's image is kept"
        );
        assert_eq!(
            file.services
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["web", "db", "cache"],
            "one entry per service name"
        );

        let repo = compose_tree(&[
            ("compose.yaml", "services:\n  web:\n    image: a\n"),
            ("compose.override.yaml", "services: [\n"),
        ]);
        let file = read_compose_overlay(
            repo.path(),
            "compose.yaml",
            &["compose.override.yaml".to_string()],
        );
        assert!(
            file.error
                .as_deref()
                .unwrap_or("")
                .contains("compose.override.yaml"),
            "{:?}",
            file.error
        );
    }

    #[test]
    fn a_mapping_build_in_an_override_merges_over_a_string_build_as_its_context() {
        let repo = compose_tree(&[
            ("compose.yaml", "services:\n  api:\n    build: ./api\n"),
            (
                "compose.override.yaml",
                "services:\n  api:\n    build:\n      dockerfile: Dockerfile.dev\n",
            ),
        ]);
        let file = read_compose_overlay(
            repo.path(),
            "compose.yaml",
            &["compose.override.yaml".to_string()],
        );
        assert_eq!(file.error, None);
        assert_eq!(
            file.services[0].dockerfile.as_deref(),
            Some("api/Dockerfile.dev")
        );
    }

    #[test]
    fn a_service_only_an_override_defines_is_attributed_to_that_override() {
        let repo = compose_tree(&[
            ("compose.yaml", "services:\n  web:\n    image: acme/web:1\n"),
            (
                "compose.override.yaml",
                "services:\n  web:\n    image: acme/web:dev\n  cache:\n    image: redis:7\n",
            ),
        ]);
        let file = read_compose_overlay(
            repo.path(),
            "compose.yaml",
            &["compose.override.yaml".to_string()],
        );
        let defined_in: Vec<_> = file
            .services
            .iter()
            .map(|s| (s.name.as_str(), s.defined_in.as_deref()))
            .collect();
        assert_eq!(
            defined_in,
            vec![("web", None), ("cache", Some("compose.override.yaml"))]
        );
    }

    #[test]
    fn a_dockerfile_written_as_absolute_or_outside_the_repository_is_noted_not_recorded() {
        let body = "services:\n  up:\n    build: ..\n  abs:\n    build: /srv/app\n  out:\n    build:\n      context: .\n      dockerfile: ../outside/Dockerfile\n";
        let repo = compose_tree(&[("compose.yaml", body)]);
        let file = read_compose_file(repo.path(), "compose.yaml");
        for svc in &file.services {
            assert_eq!(svc.dockerfile, None, "{}", svc.name);
            assert!(svc.builds, "{}", svc.name);
        }
        let notes: Vec<_> = file.services.iter().map(|s| s.note.as_deref()).collect();
        assert_eq!(
            notes,
            vec![
                Some("builds from ../Dockerfile, which is outside the repository, so no Dockerfile is recorded"),
                Some("builds from /srv/app/Dockerfile, an absolute path, so no Dockerfile is recorded"),
                Some("builds from ../outside/Dockerfile, which is outside the repository, so no Dockerfile is recorded"),
            ]
        );
    }

    #[test]
    fn only_examples_fixtures_and_shared_modules_are_excluded_by_path() {
        for (dir, why) in [
            ("examples/basic", "an example"),
            ("example", "an example"),
            ("fixtures/simple", "a test fixture"),
            ("test-fixtures/simple", "a test fixture"),
            ("testdata/basic", "a test fixture"),
            ("modules/db", "under a modules directory"),
        ] {
            assert_eq!(excluded_by_path(dir).as_deref(), Some(why), "{dir}");
        }
        for dir in [
            ".",
            "infra",
            "test",
            "tests",
            "envs/test",
            "test/fixture",
            "infra/tests/setup",
            "live/test/us-east-1",
            "services/api/deploy/terraform",
        ] {
            assert_eq!(excluded_by_path(dir), None, "{dir}");
        }
    }

    #[test]
    fn calls_demote_unless_they_come_from_an_example_fixture_or_test_directory() {
        let called = |caller: &str| {
            BTreeMap::from([("infra".to_string(), vec![format!("{caller}/main.tf")])])
        };
        for caller in ["live/prod", "modules/app", "envs/prod"] {
            assert_eq!(
                not_root_reason("infra", &called(caller)).as_deref(),
                Some(format!("called by {caller}/main.tf").as_str()),
                "{caller}"
            );
        }
        for caller in [
            "examples/basic",
            "example",
            "fixtures/full",
            "test-fixtures/a",
            "testdata/x",
            "test",
            "tests",
            "envs/test",
            "test/fixture",
            "envs/test/x",
        ] {
            assert_eq!(not_root_reason("infra", &called(caller)), None, "{caller}");
        }
    }

    #[test]
    fn only_override_files_are_grouped_with_a_listed_base() {
        let paths: Vec<String> = [
            "app/docker-compose.override.yml",
            "app/docker-compose.override.staging.yml",
            "compose.prod.yaml",
            "compose.override.prod.yaml",
            "compose.yaml",
            "app/docker-compose.yml",
            "other/compose.override.yaml",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            group_compose_overrides(&paths),
            vec![
                (
                    "app/docker-compose.override.staging.yml".to_string(),
                    vec![]
                ),
                ("compose.prod.yaml".to_string(), vec![]),
                ("compose.override.prod.yaml".to_string(), vec![]),
                ("compose.yaml".to_string(), vec![]),
                (
                    "app/docker-compose.yml".to_string(),
                    vec!["app/docker-compose.override.yml".to_string()]
                ),
                ("other/compose.override.yaml".to_string(), vec![]),
            ],
            "only exact *.override.yml/.yaml group onto a base; compose.override.prod.yaml stands alone"
        );
    }

    #[test]
    fn hcl_heredocs_braces_in_strings_and_unquoted_labels_preserve_references() {
        let heredoc_body = "\
resource \"aws_instance\" \"web\" {
  user_data = <<-EOT
    rm -rf /tmp/*
    # { not a comment or brace
    module \"fake\" {
      source = \"../not-a-module\"
    }
    provider \"google\" {}
  EOT
  inline = <<EOF
/* still heredoc, not an unclosed block comment
EOF
}
module \"vpc\" {
  source = \"../shared/vpc\"
}
";
        let refs = references_in_hcl(heredoc_body);
        assert_eq!(refs.local_module_sources, vec!["../shared/vpc".to_string()]);
        let clouds: Vec<CloudProvider> = refs.clouds.iter().map(|(c, _)| *c).collect();
        assert_eq!(clouds, vec![CloudProvider::Aws]);

        let string_braces = "\
locals {
  sep     = \"{\"
  escaped = \"a\\\"{\\\"b\\\\\"
  interp  = \"prefix-${lookup({ a = \"{\" }, \"a\", \"}\")}\"
}
module \"vpc\" {
  prefix = \"{\"
  source = \"../shared/vpc\"
}
resource \"null_resource\" \"after\" {
  provisioner \"file\" {
    source = \"./ignored\"
  }
}
";
        let refs = references_in_hcl(string_braces);
        assert_eq!(refs.local_module_sources, vec!["../shared/vpc".to_string()]);

        let unquoted = "\
provider aws {}
resource terraform_data x {
  input = \"{\"
}
data google_project current {}
module vpc { source = \"../shared/vpc\" }
";
        let refs = references_in_hcl(unquoted);
        assert_eq!(refs.local_module_sources, vec!["../shared/vpc".to_string()]);
        let clouds: Vec<CloudProvider> = refs.clouds.iter().map(|(c, _)| *c).collect();
        assert_eq!(clouds, vec![CloudProvider::Aws, CloudProvider::Gcp]);
    }

    #[test]
    fn scan_is_not_empty_when_truncated_or_holding_only_engine_evidence() {
        let only_version = compose_tree(&[(".opentofu-version", "1.8.0\n")]);
        let scan = scan_repository(only_version.path());
        assert!(!scan.is_empty());
        assert!(scan.render_report().contains("Engine evidence"));

        let deep_dir: String = (1..=MAX_DEPTH + 1)
            .map(|n| format!("d{n:02}"))
            .collect::<Vec<_>>()
            .join("/");
        let deep_tf = format!("{deep_dir}/main.tf");
        let deep = compose_tree(&[(&deep_tf, "resource \"terraform_data\" \"x\" {}\n")]);
        let scan = scan_repository(deep.path());
        assert!(scan.truncated);
        assert!(scan.iac_dirs.is_empty());
        assert!(!scan.is_empty());
        assert!(scan.render_report().contains("the scan stopped after"));
    }

    #[test]
    fn compose_shapes_the_reader_cannot_follow_are_reported_as_such() {
        let body = "services:\n  inline:\n    build:\n      dockerfile_inline: FROM scratch\n  child:\n    extends:\n      file: base.yml\n      service: web\n  scalar: nope\n  1:\n    image: x\n";
        let repo = compose_tree(&[("compose.yaml", body)]);
        let file = read_compose_file(repo.path(), "compose.yaml");
        assert_eq!(file.error, None);
        let notes: Vec<(&str, Option<&str>, Option<&str>)> = file
            .services
            .iter()
            .map(|s| (s.name.as_str(), s.dockerfile.as_deref(), s.note.as_deref()))
            .collect();
        assert_eq!(
            notes,
            vec![
                (
                    "inline",
                    None,
                    Some("builds from an inline Dockerfile (dockerfile_inline)")
                ),
                (
                    "child",
                    None,
                    Some("extends `web`; its image and build were not read")
                ),
            ]
        );
        assert_eq!(
            file.unreadable,
            vec![
                "service `scalar` is not a mapping".to_string(),
                "a service key `1` is not a string".to_string()
            ]
        );

        let repo = compose_tree(&[("compose.yaml", "services:\n  \"\":\n    image: x\n")]);
        let file = read_compose_file(repo.path(), "compose.yaml");
        assert_eq!(
            file.error.as_deref(),
            Some("names a service with an empty name")
        );
    }

    #[test]
    fn default_branch_comes_only_from_origin_head() {
        let repo = compose_tree(&[
            (".git/HEAD", "ref: refs/heads/fix/login-bug\n"),
            (
                ".git/refs/heads/fix/login-bug",
                "0000000000000000000000000000000000000000\n",
            ),
        ]);
        assert_eq!(
            default_branch(repo.path()),
            None,
            "a lone local branch and the checked-out branch are not evidence"
        );
        fs::create_dir_all(repo.path().join(".git/refs/remotes/origin")).unwrap();
        fs::write(
            repo.path().join(".git/refs/remotes/origin/HEAD"),
            "ref: refs/remotes/origin/release/2026\n",
        )
        .unwrap();
        assert_eq!(default_branch(repo.path()).as_deref(), Some("release/2026"));

        let worktree = compose_tree(&[]);
        let linked = repo.path().join(".git/worktrees/wt");
        fs::create_dir_all(&linked).unwrap();
        fs::write(linked.join("commondir"), "../..\n").unwrap();
        fs::write(
            worktree.path().join(".git"),
            format!("gitdir: {}\n", linked.display()),
        )
        .unwrap();
        assert_eq!(
            default_branch(worktree.path()).as_deref(),
            Some("release/2026"),
            "a linked worktree reads the common directory"
        );
    }

    #[test]
    fn deeply_nested_hcl_template_strings_do_not_overflow_the_stack() {
        let depth = 50_000usize;
        let mut hcl = String::with_capacity(depth * 4 + 64);
        hcl.push_str("locals {\n  v = ");
        for _ in 0..depth {
            hcl.push_str("\"${");
        }
        hcl.push_str("\"leaf\"");
        for _ in 0..depth {
            hcl.push_str("}\"");
        }
        hcl.push_str("\n}\nmodule \"vpc\" {\n  source = \"../shared/vpc\"\n}\n");

        let repo = compose_tree(&[
            ("infra/main.tf", &hcl),
            (
                "shared/vpc/main.tf",
                "resource \"terraform_data\" \"x\" {}\n",
            ),
        ]);
        let scan = scan_repository(repo.path());
        let roots: Vec<_> = scan.root_modules().iter().map(|d| d.dir.as_str()).collect();
        assert_eq!(roots, vec!["infra"]);
    }

    #[test]
    fn comment_only_or_empty_version_files_are_not_engine_evidence() {
        let repo = compose_tree(&[
            ("infra/main.tf", "resource \"terraform_data\" \"x\" {}\n"),
            (
                "infra/.terraform-version",
                "# migrated away from terraform\n\n",
            ),
            ("infra/.opentofu-version", "1.13.11 # active\n"),
        ]);
        let scan = scan_repository(repo.path());
        assert!(!scan.engine_conflict(), "{:?}", scan.engine_evidence);
        assert_eq!(
            scan.engine_hint().map(|e| e.engine),
            Some(IacEngineKind::OpenTofu)
        );
    }
}
