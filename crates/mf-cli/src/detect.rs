//! Finds what a repository already uses to build, deliver and run infrastructure, for
//! `makefast init`: OpenTofu/Terraform root modules and which engine the repository points
//! to, CI workflows, Kubernetes manifests, Helm charts, Flux, Argo CD and Ansible.
//!
//! The scan only reads files. It does not follow symlinks, skips vendored and generated
//! directories, reads at most [`MAX_READ_BYTES`] of any file, and stops after
//! [`MAX_ENTRIES`] entries or below [`MAX_DEPTH`] levels; a truncated scan says so.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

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
    /// `false` for directories under a `modules` path segment, which are called by root
    /// modules rather than planned on their own.
    pub root_module: bool,
}

/// What points to one engine, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineEvidence {
    pub engine: IacEngineKind,
    pub reason: String,
}

/// The result of scanning a repository.
#[derive(Debug, Clone, Serialize)]
pub struct RepoScan {
    pub iac_dirs: Vec<IacDir>,
    /// Every piece of evidence for an engine, in path order.
    pub engine_evidence: Vec<EngineEvidence>,
    /// Cloud the configuration targets, when exactly one is used.
    pub cloud: Option<CloudProvider>,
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

    /// Directories that are root modules, in path order.
    pub fn root_modules(&self) -> Vec<&IacDir> {
        self.iac_dirs.iter().filter(|d| d.root_module).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.iac_dirs.is_empty() && self.findings.is_empty()
    }

    /// Lines describing what was found, and nothing about what was not.
    pub fn render_report(&self) -> String {
        let mut out = String::new();
        if !self.iac_dirs.is_empty() {
            out.push_str("  OpenTofu/Terraform configuration\n");
            for d in self.iac_dirs.iter().take(REPORT_PATHS_PER_KIND) {
                let role = if d.root_module {
                    "root module"
                } else {
                    "module"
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

    let mut iac: BTreeMap<String, (Vec<String>, bool)> = BTreeMap::new();
    let mut evidence = Vec::new();
    let mut clouds: Vec<CloudProvider> = Vec::new();
    let mut findings: BTreeMap<FindingKind, Vec<String>> = BTreeMap::new();
    let mut add = |kind: FindingKind, path: String| findings.entry(kind).or_default().push(path);

    for path in &files {
        let name = file_name(path);
        let relative = rel(path);
        let parent_rel = path
            .parent()
            .map(&rel)
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| ".".to_string());

        if is_iac_file(name) {
            let under_modules = relative.split('/').any(|seg| seg == "modules");
            iac.entry(parent_rel.clone())
                .or_insert_with(|| (Vec::new(), !under_modules))
                .0
                .push(name.to_string());
            if name.ends_with(".tofu") || name.ends_with(".tofu.json") {
                evidence.push(EngineEvidence {
                    engine: IacEngineKind::OpenTofu,
                    reason: format!("{relative} uses the OpenTofu-only .tofu extension"),
                });
            }
            if let Some(body) = read_prefix(path) {
                for cloud in clouds_in_configuration(&body) {
                    if !clouds.contains(&cloud) {
                        clouds.push(cloud);
                    }
                }
            }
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
        if relative.starts_with(".github/workflows/") && !relative[18..].contains('/') {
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
        .map(|(dir, (mut files, root_module))| {
            files.sort();
            IacDir {
                dir,
                files,
                root_module,
            }
        })
        .collect();
    for paths in findings.values_mut() {
        paths.sort();
        paths.dedup();
    }
    let cloud = if clouds.len() == 1 {
        clouds.into_iter().next()
    } else {
        None
    };

    RepoScan {
        iac_dirs,
        engine_evidence: evidence,
        cloud,
        findings,
        truncated,
    }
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

/// Cloud providers configured or used in one configuration file.
fn clouds_in_configuration(body: &str) -> Vec<CloudProvider> {
    let mut found = Vec::new();
    for (prefix, cloud) in [
        ("aws", CloudProvider::Aws),
        ("google", CloudProvider::Gcp),
        ("azurerm", CloudProvider::Azure),
    ] {
        let used = body.contains(&format!("provider \"{prefix}\""))
            || body.contains(&format!("resource \"{prefix}_"))
            || body.contains(&format!("data \"{prefix}_"));
        if used {
            found.push(cloud);
        }
    }
    found
}

/// Kinds of the YAML documents in `body` that declare a top-level `apiVersion` and `kind`.
fn classify_yaml(body: &str) -> BTreeSet<FindingKind> {
    let mut kinds = BTreeSet::new();
    for doc in split_yaml_documents(body) {
        let api_version = top_level_value(doc, "apiVersion");
        let kind = top_level_value(doc, "kind");
        let (Some(api_version), Some(kind)) = (api_version, kind) else {
            continue;
        };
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

/// The default branch: `origin`'s HEAD when the clone records it, else the checked-out
/// branch when it is `main` or `master`, else `main`.
pub fn default_branch(root: &Path) -> String {
    let git = root.join(".git");
    let symbolic = |file: PathBuf, prefix: &str| -> Option<String> {
        let raw = fs::read_to_string(file).ok()?;
        raw.trim()
            .strip_prefix("ref: ")?
            .strip_prefix(prefix)
            .map(str::to_string)
    };
    if let Some(b) = symbolic(git.join("refs/remotes/origin/HEAD"), "refs/remotes/origin/") {
        return b;
    }
    match symbolic(git.join("HEAD"), "refs/heads/") {
        Some(b) if b == "main" || b == "master" => b,
        _ => "main".to_string(),
    }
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
    fn cloud_comes_from_providers_and_resource_types() {
        assert_eq!(
            clouds_in_configuration("resource \"azurerm_resource_group\" \"x\" {}"),
            vec![CloudProvider::Azure]
        );
        assert!(clouds_in_configuration("resource \"random_pet\" \"x\" {}").is_empty());
    }
}
