//! Model-Based Testing (MBT) suite for `crates/fw-cli`.
//!
//! Exercises three stateful action-sequence state machines with `proptest` against real
//! temporary repositories and the compiled `forgeway` binary:
//! 1. **Repo Detection & `forgeway init` Idempotent State Machine** (`InitRepoOracle`):
//!    mutates real repo topologies (Terraform, OpenTofu, Docker Compose, Dockerfiles,
//!    Kubernetes manifests, manual `forgeway.toml` edits) and verifies `detect::scan_repository`,
//!    `init::run`, `--force` vs non-destructive preservation, and CLI `--json` vs text parity.
//! 2. **CLI `fork` Lifecycle & `--json` vs Text Differential State Machine** (`CliForkOracle`):
//!    drives `forgeway fork create`, `fork list`, `fork destroy`, and invalid-ID/nonexistent
//!    operations via `CARGO_BIN_EXE_forgeway` in both `--json` and text modes.
//! 3. **`ForgewayEngine` Orchestrator State Machine** (`EngineOracle`):
//!    drives config load/corruption/recovery, `confine_config_path_within_root`, state-dir
//!    confinement, `persist_replay_corpus_in_state_dir` / `fw_replay::load_corpus`, Ed25519
//!    signer persistence, proof receipts, and signed audit entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use fw_cli::detect::{scan_repository, FindingKind};
use fw_cli::init::{self, InitFlags};
use fw_cli::{
    confine_config_path_within_root, persist_replay_corpus_in_state_dir, read_forgeway_toml_raw,
    ForgewayEngine,
};
use fw_control::AuditSurface;
use fw_protocol::{
    ApprovalMode, CloudProvider, ForgewayConfig, ForgewayOperations, HttpMessage, IacEngineKind,
    ProofBundleInput, RecordedExchange, ReplayCorpus,
};
use proptest::prelude::*;
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_forgeway");

fn run_cli(root: &Path, json_mode: bool, args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.arg("--root").arg(root).arg("--no-prompt");
    if json_mode {
        cmd.arg("--json");
    }
    cmd.args(args);
    cmd.output().expect("spawn forgeway binary")
}

// ============================================================================
// 1. Repo Detection & `forgeway init` Idempotent State Machine
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TofuEvidenceKind {
    TofuExt,
    VersionPin,
    LockRegistry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TfEvidenceKind {
    VersionPin,
    LockRegistry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ComposeDbKind {
    None,
    Postgres,
    Redis,
}

#[derive(Debug, Clone)]
enum InitAction {
    AddTerraformFile {
        dir: &'static str,
        stem: &'static str,
        cloud: Option<CloudProvider>,
    },
    AddOpenTofuEvidence {
        dir: &'static str,
        kind: TofuEvidenceKind,
    },
    AddTerraformEvidence {
        dir: &'static str,
        kind: TfEvidenceKind,
    },
    AddDockerCompose {
        path: &'static str,
        services: Vec<&'static str>,
        db: ComposeDbKind,
    },
    AddDockerfile {
        path: &'static str,
    },
    AddK8sManifest {
        path: &'static str,
    },
    RunInit {
        name: Option<&'static str>,
        cloud: Option<CloudProvider>,
        mode: Option<ApprovalMode>,
        engine: Option<IacEngineKind>,
        iac_dir: Option<&'static str>,
        pass_compose: bool,
        force: bool,
        json: bool,
    },
    EditForgewayToml {
        marker: u16,
    },
    ReRunInit {
        force: bool,
        json: bool,
    },
}

#[derive(Debug, Default)]
struct InitRepoOracle {
    /// Directory -> set of IaC filenames (`.tf`, `.tofu`).
    iac_dirs: BTreeMap<String, BTreeSet<String>>,
    /// Relative path -> engine evidence present in that file.
    engine_evidence_by_file: BTreeMap<String, IacEngineKind>,
    /// Relative path -> Dockerfiles created.
    dockerfiles: BTreeSet<String>,
    /// Relative path -> service names declared in that compose file.
    compose_files: BTreeMap<String, BTreeSet<String>>,
    /// Relative path -> Kubernetes manifests created.
    k8s_manifests: BTreeSet<String>,
    /// Directories known to exist inside root (always includes ".").
    existing_dirs: BTreeSet<String>,
    /// Current `forgeway.toml` content if it exists.
    toml_content: Option<String>,
    /// Last flags used for a `RunInit` so `ReRunInit` can replay them.
    last_flags: Option<InitFlags>,
}

impl InitRepoOracle {
    fn new() -> Self {
        let mut s = Self::default();
        s.existing_dirs.insert(".".to_string());
        s
    }

    fn record_dir(&mut self, dir: &str) {
        if dir == "." || dir.is_empty() {
            return;
        }
        let mut acc = String::new();
        for seg in dir.split('/') {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            self.existing_dirs.insert(acc.clone());
        }
    }

    fn is_non_root_path(dir: &str) -> bool {
        dir.split('/').any(|seg| {
            matches!(
                seg,
                "modules" | "examples" | "example" | "fixtures" | "test-fixtures" | "testdata"
            )
        })
    }

    fn expected_root_modules(&self) -> Vec<String> {
        self.iac_dirs
            .keys()
            .filter(|d| !Self::is_non_root_path(d))
            .cloned()
            .collect()
    }

    fn engine_presence(&self) -> (bool, bool) {
        let mut has_tofu = false;
        let mut has_tf = false;
        for &e in self.engine_evidence_by_file.values() {
            match e {
                IacEngineKind::OpenTofu => has_tofu = true,
                IacEngineKind::Terraform => has_tf = true,
            }
        }
        (has_tofu, has_tf)
    }

    fn expected_engine_hint(&self) -> Option<IacEngineKind> {
        match self.engine_presence() {
            (true, false) => Some(IacEngineKind::OpenTofu),
            (false, true) => Some(IacEngineKind::Terraform),
            _ => None,
        }
    }

    fn expected_engine_conflict(&self) -> bool {
        matches!(self.engine_presence(), (true, true))
    }

    fn verify_scan(&self, root: &Path) {
        let scan = scan_repository(root);

        let actual_iac_dirs: BTreeMap<String, BTreeSet<String>> = scan
            .iac_dirs
            .iter()
            .map(|d| (d.dir.clone(), d.files.iter().cloned().collect()))
            .collect();
        assert_eq!(
            actual_iac_dirs, self.iac_dirs,
            "detected iac_dirs diverged from oracle"
        );

        let actual_roots: Vec<String> = scan
            .root_modules()
            .into_iter()
            .map(|d| d.dir.clone())
            .collect();
        assert_eq!(
            actual_roots,
            self.expected_root_modules(),
            "detected root modules diverged from oracle"
        );

        assert_eq!(
            scan.engine_hint().map(|e| e.engine),
            self.expected_engine_hint(),
            "detected engine_hint diverged from oracle"
        );
        assert_eq!(
            scan.engine_conflict(),
            self.expected_engine_conflict(),
            "detected engine_conflict diverged from oracle"
        );

        let actual_dockerfiles: BTreeSet<String> = scan.dockerfiles.iter().cloned().collect();
        assert_eq!(
            actual_dockerfiles, self.dockerfiles,
            "detected dockerfiles diverged from oracle"
        );

        let actual_composes: BTreeMap<String, BTreeSet<String>> = scan
            .compose_files
            .iter()
            .map(|c| {
                assert!(c.error.is_none(), "compose parse error: {:?}", c.error);
                (
                    c.path.clone(),
                    c.services.iter().map(|s| s.name.clone()).collect(),
                )
            })
            .collect();
        assert_eq!(
            actual_composes, self.compose_files,
            "detected compose_files diverged from oracle"
        );

        let actual_k8s: BTreeSet<String> = scan
            .findings
            .get(&FindingKind::Kubernetes)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        assert_eq!(
            actual_k8s, self.k8s_manifests,
            "detected Kubernetes manifests diverged from oracle"
        );
    }

    /// Predicts whether `init::run` should succeed and, if so, the expected
    /// `(expected_iac_dir, expected_iac_engine)`.
    fn predict_init(
        &self,
        flags: &InitFlags,
        force: bool,
    ) -> Result<(Option<String>, Option<IacEngineKind>), &'static str> {
        if self.toml_content.is_some() && !force {
            return Err("already exists");
        }

        let iac_dir = if let Some(ref d) = flags.iac_dir {
            if !self.existing_dirs.contains(d.as_str()) {
                return Err("does not exist");
            }
            Some(d.clone())
        } else {
            let roots = self.expected_root_modules();
            match roots.as_slice() {
                [] => None,
                [only] => Some(only.clone()),
                _ => return Err("root modules were found"),
            }
        };

        let engine = match &iac_dir {
            None => {
                if flags.engine.is_some() {
                    return Err("no root module to plan");
                }
                None
            }
            Some(_) => {
                if let Some(e) = flags.engine {
                    Some(e)
                } else if self.expected_engine_conflict() {
                    return Err("points to both OpenTofu and Terraform");
                } else if let Some(hint) = self.expected_engine_hint() {
                    Some(hint)
                } else {
                    Some(IacEngineKind::OpenTofu)
                }
            }
        };

        for cf in &flags.compose_files {
            if !self.compose_files.contains_key(cf.as_str()) {
                return Err("does not exist");
            }
        }

        Ok((iac_dir, engine))
    }
}

fn arb_cloud_opt() -> impl Strategy<Value = Option<CloudProvider>> {
    prop_oneof![
        Just(None),
        Just(Some(CloudProvider::Aws)),
        Just(Some(CloudProvider::Gcp)),
        Just(Some(CloudProvider::Azure)),
    ]
}

fn arb_mode_opt() -> impl Strategy<Value = Option<ApprovalMode>> {
    prop_oneof![
        Just(None),
        Just(Some(ApprovalMode::Ask)),
        Just(Some(ApprovalMode::Auto)),
        Just(Some(ApprovalMode::Propose)),
    ]
}

fn arb_engine_opt() -> impl Strategy<Value = Option<IacEngineKind>> {
    prop_oneof![
        Just(None),
        Just(Some(IacEngineKind::OpenTofu)),
        Just(Some(IacEngineKind::Terraform)),
    ]
}

fn arb_iac_dir() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("."),
        Just("infra"),
        Just("env/prod"),
        Just("modules/vpc"),
        Just("examples/demo"),
    ]
}

fn arb_init_action() -> impl Strategy<Value = InitAction> {
    prop_oneof![
        3 => (
            arb_iac_dir(),
            prop_oneof![Just("main"), Just("network")],
            arb_cloud_opt(),
        ).prop_map(|(dir, stem, cloud)| InitAction::AddTerraformFile { dir, stem, cloud }),
        2 => (
            arb_iac_dir(),
            prop_oneof![
                Just(TofuEvidenceKind::TofuExt),
                Just(TofuEvidenceKind::VersionPin),
                Just(TofuEvidenceKind::LockRegistry),
            ],
        ).prop_map(|(dir, kind)| InitAction::AddOpenTofuEvidence { dir, kind }),
        2 => (
            arb_iac_dir(),
            prop_oneof![
                Just(TfEvidenceKind::VersionPin),
                Just(TfEvidenceKind::LockRegistry),
            ],
        ).prop_map(|(dir, kind)| InitAction::AddTerraformEvidence { dir, kind }),
        2 => (
            prop_oneof![Just("compose.yaml"), Just("deploy/docker-compose.yml")],
            prop::collection::vec(prop_oneof![Just("api"), Just("web"), Just("worker")], 1..=2),
            prop_oneof![
                Just(ComposeDbKind::None),
                Just(ComposeDbKind::Postgres),
                Just(ComposeDbKind::Redis),
            ],
        ).prop_map(|(path, services, db)| InitAction::AddDockerCompose { path, services, db }),
        1 => prop_oneof![Just("Dockerfile"), Just("services/api/Dockerfile")]
            .prop_map(|path| InitAction::AddDockerfile { path }),
        1 => prop_oneof![Just("k8s/deployment.yaml"), Just("deploy/service.yml")]
            .prop_map(|path| InitAction::AddK8sManifest { path }),
        4 => (
            prop_oneof![Just(None), Just(Some("acme-app")), Just(Some("billing-svc"))],
            arb_cloud_opt(),
            arb_mode_opt(),
            arb_engine_opt(),
            prop_oneof![Just(None), Just(Some("infra")), Just(Some("env/prod")), Just(Some("missing-dir"))],
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ).prop_map(|(name, cloud, mode, engine, iac_dir, pass_compose, force, json)| {
            InitAction::RunInit {
                name,
                cloud,
                mode,
                engine,
                iac_dir,
                pass_compose,
                force,
                json,
            }
        }),
        2 => (1u16..500u16).prop_map(|marker| InitAction::EditForgewayToml { marker }),
        3 => (any::<bool>(), any::<bool>()).prop_map(|(force, json)| InitAction::ReRunInit { force, json }),
    ]
}

fn rel_join(dir: &str, file: &str) -> String {
    if dir == "." {
        file.to_string()
    } else {
        format!("{dir}/{file}")
    }
}

fn write_rel_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(full, content).expect("write file");
}

fn execute_init_and_verify(
    root: &Path,
    oracle: &mut InitRepoOracle,
    flags: &InitFlags,
    force: bool,
    json: bool,
) {
    let pred = oracle.predict_init(flags, force);
    let mut buf = Vec::new();
    let res = init::run(root, flags.clone(), force, None, json, &mut buf);
    let cfg_path = root.join("forgeway.toml");

    match pred {
        Err(expected_substr) => {
            let err = res.expect_err(&format!(
                "expected init::run to fail with `{expected_substr}`, but it succeeded"
            ));
            let msg = format!("{err:#}");
            assert!(
                msg.contains(expected_substr),
                "expected error containing `{expected_substr}`, got `{msg}`"
            );
            // Non-destructive guarantee: forgeway.toml must be untouched on failure.
            let actual_toml = fs::read_to_string(&cfg_path).ok();
            assert_eq!(
                actual_toml, oracle.toml_content,
                "failed init::run mutated forgeway.toml!"
            );
        }
        Ok((expected_iac_dir, expected_engine)) => {
            let written_path = res.unwrap_or_else(|e| {
                panic!("expected init::run to succeed, got error: {e:#}");
            });
            assert_eq!(written_path, cfg_path);
            let raw = fs::read_to_string(&cfg_path).expect("read written forgeway.toml");
            let parsed = ForgewayConfig::from_toml_str(&raw).expect("parse written forgeway.toml");

            let dir_name = root
                .canonicalize()
                .ok()
                .and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "service".to_string());
            let expected_name = flags.name.as_deref().unwrap_or(&dir_name);
            assert_eq!(parsed.project.name, expected_name);
            // Cloud must NEVER be inferred from .tf evidence without --cloud.
            assert_eq!(parsed.project.cloud, flags.cloud);
            assert_eq!(
                parsed.approval.mode,
                flags.mode.unwrap_or(ApprovalMode::Ask)
            );
            assert_eq!(parsed.iac.engine, expected_engine);
            if let Some(ref exp_dir) = expected_iac_dir {
                assert_eq!(&parsed.iac.dir, exp_dir);
            } else {
                assert!(
                    !raw.contains("[iac]"),
                    "unexpected [iac] section when no root module was chosen:\n{raw}"
                );
            }

            if flags.compose_files.is_empty() && flags.dockerfiles.is_empty() {
                assert!(
                    parsed.app.is_empty(),
                    "non-interactive init must not record unconfirmed services/databases"
                );
            } else {
                assert!(
                    !parsed.app.is_empty(),
                    "explicitly passed --compose-file must record services/databases"
                );
            }

            if json {
                let v: Value =
                    serde_json::from_slice(&buf).expect("init --json must emit valid JSON");
                assert_eq!(v["project"], expected_name);
                assert_eq!(
                    v["iac"]["engine"].as_str(),
                    expected_engine.map(|e| e.config_name())
                );
                assert_eq!(v["iac"]["dir"].as_str(), expected_iac_dir.as_deref());
            } else {
                let text = String::from_utf8_lossy(&buf);
                assert!(text.contains("Wrote "), "expected summary header:\n{text}");
                assert!(
                    text.contains(expected_name),
                    "expected project name in summary:\n{text}"
                );
            }

            oracle.toml_content = Some(raw.clone());

            // Idempotence check: immediately re-running with `--force` and identical flags
            // on the unchanged repo must produce byte-for-byte identical `forgeway.toml`.
            let mut buf2 = Vec::new();
            init::run(root, flags.clone(), true, None, json, &mut buf2)
                .expect("idempotent --force re-init must succeed");
            let raw2 = fs::read_to_string(&cfg_path).expect("read re-init forgeway.toml");
            assert_eq!(
                raw2, raw,
                "idempotent `init --force` diverged on unchanged repository"
            );
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_init_repo_detection_and_idempotent_state_machine(
        actions in prop::collection::vec(arb_init_action(), 4..=14)
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path();
        let mut oracle = InitRepoOracle::new();

        for action in actions {
            match action {
                InitAction::AddTerraformFile { dir, stem, cloud } => {
                    let filename = format!("{stem}.tf");
                    let rel = rel_join(dir, &filename);
                    let body = match cloud {
                        Some(CloudProvider::Aws) => "provider \"aws\" {\n  region = \"us-east-1\"\n}\n",
                        Some(CloudProvider::Gcp) => "provider \"google\" {\n  project = \"demo\"\n}\n",
                        Some(CloudProvider::Azure) => "provider \"azurerm\" {\n  features {}\n}\n",
                        None => "locals {\n  env = \"dev\"\n}\n",
                    };
                    write_rel_file(root, &rel, body);
                    oracle.record_dir(dir);
                    oracle
                        .iac_dirs
                        .entry(dir.to_string())
                        .or_default()
                        .insert(filename);
                    oracle.verify_scan(root);
                }

                InitAction::AddOpenTofuEvidence { dir, kind } => {
                    oracle.record_dir(dir);
                    match kind {
                        TofuEvidenceKind::TofuExt => {
                            let filename = "stack.tofu";
                            let rel = rel_join(dir, filename);
                            write_rel_file(root, &rel, "locals {\n  tofu = true\n}\n");
                            oracle
                                .iac_dirs
                                .entry(dir.to_string())
                                .or_default()
                                .insert(filename.to_string());
                            oracle
                                .engine_evidence_by_file
                                .insert(rel, IacEngineKind::OpenTofu);
                        }
                        TofuEvidenceKind::VersionPin => {
                            let rel = rel_join(dir, ".opentofu-version");
                            write_rel_file(root, &rel, "1.8.0\n");
                            oracle
                                .engine_evidence_by_file
                                .insert(rel, IacEngineKind::OpenTofu);
                        }
                        TofuEvidenceKind::LockRegistry => {
                            let rel = rel_join(dir, ".terraform.lock.hcl");
                            write_rel_file(
                                root,
                                &rel,
                                "provider \"registry.opentofu.org/hashicorp/null\" {\n  version = \"3.2.2\"\n}\n",
                            );
                            oracle
                                .engine_evidence_by_file
                                .insert(rel, IacEngineKind::OpenTofu);
                        }
                    }
                    oracle.verify_scan(root);
                }

                InitAction::AddTerraformEvidence { dir, kind } => {
                    oracle.record_dir(dir);
                    match kind {
                        TfEvidenceKind::VersionPin => {
                            let rel = rel_join(dir, ".terraform-version");
                            write_rel_file(root, &rel, "1.9.5\n");
                            oracle
                                .engine_evidence_by_file
                                .insert(rel, IacEngineKind::Terraform);
                        }
                        TfEvidenceKind::LockRegistry => {
                            let rel = rel_join(dir, ".terraform.lock.hcl");
                            write_rel_file(
                                root,
                                &rel,
                                "provider \"registry.terraform.io/hashicorp/null\" {\n  version = \"3.2.2\"\n}\n",
                            );
                            oracle
                                .engine_evidence_by_file
                                .insert(rel, IacEngineKind::Terraform);
                        }
                    }
                    oracle.verify_scan(root);
                }

                InitAction::AddDockerCompose { path, services, db } => {
                    if let Some((parent, _)) = path.rsplit_once('/') {
                        oracle.record_dir(parent);
                    }
                    let mut svc_names = BTreeSet::new();
                    let mut yaml = String::from("services:\n");
                    for s in &services {
                        if svc_names.insert((*s).to_string()) {
                            yaml.push_str(&format!("  {s}:\n    image: nginx:1.27\n"));
                        }
                    }
                    match db {
                        ComposeDbKind::None => {}
                        ComposeDbKind::Postgres => {
                            if svc_names.insert("db".to_string()) {
                                yaml.push_str("  db:\n    image: postgres:16\n");
                            }
                        }
                        ComposeDbKind::Redis => {
                            if svc_names.insert("cache".to_string()) {
                                yaml.push_str("  cache:\n    image: redis:7\n");
                            }
                        }
                    }
                    write_rel_file(root, path, &yaml);
                    oracle.compose_files.insert(path.to_string(), svc_names);
                    oracle.verify_scan(root);
                }

                InitAction::AddDockerfile { path } => {
                    if let Some((parent, _)) = path.rsplit_once('/') {
                        oracle.record_dir(parent);
                    }
                    write_rel_file(root, path, "FROM scratch\n");
                    oracle.dockerfiles.insert(path.to_string());
                    oracle.verify_scan(root);
                }

                InitAction::AddK8sManifest { path } => {
                    if let Some((parent, _)) = path.rsplit_once('/') {
                        oracle.record_dir(parent);
                    }
                    write_rel_file(
                        root,
                        path,
                        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n",
                    );
                    oracle.k8s_manifests.insert(path.to_string());
                    oracle.verify_scan(root);
                }

                InitAction::RunInit {
                    name,
                    cloud,
                    mode,
                    engine,
                    iac_dir,
                    pass_compose,
                    force,
                    json,
                } => {
                    let compose_files = if pass_compose {
                        oracle.compose_files.keys().take(1).cloned().collect()
                    } else {
                        Vec::new()
                    };
                    let flags = InitFlags {
                        name: name.map(str::to_string),
                        default_branch: None,
                        cloud,
                        engine,
                        iac_dir: iac_dir.map(str::to_string),
                        mode,
                        dockerfiles: Vec::new(),
                        compose_files,
                    };
                    execute_init_and_verify(root, &mut oracle, &flags, force, json);
                    oracle.last_flags = Some(flags);
                }

                InitAction::EditForgewayToml { marker } => {
                    if let Some(ref mut existing) = oracle.toml_content {
                        let line = format!("# custom-user-edit-{marker}\n");
                        existing.push_str(&line);
                        fs::write(root.join("forgeway.toml"), existing.as_bytes())
                            .expect("edit forgeway.toml");
                    }
                }

                InitAction::ReRunInit { force, json } => {
                    let flags = oracle.last_flags.clone().unwrap_or_default();
                    execute_init_and_verify(root, &mut oracle, &flags, force, json);
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 12,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_init_cli_binary_json_vs_text_differential(
        cloud in arb_cloud_opt(),
        mode in arb_mode_opt(),
        has_tofu in any::<bool>(),
        has_tf in any::<bool>(),
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo_json = temp.path().join("repo-json");
        let repo_text = temp.path().join("repo-text");
        fs::create_dir_all(&repo_json).unwrap();
        fs::create_dir_all(&repo_text).unwrap();

        for repo in [&repo_json, &repo_text] {
            write_rel_file(repo, "infra/main.tf", "locals {\n  a = 1\n}\n");
            if has_tofu {
                write_rel_file(repo, "infra/.opentofu-version", "1.8.0\n");
            }
            if has_tf {
                write_rel_file(repo, "infra/.terraform-version", "1.9.5\n");
            }
        }

        let mut args = vec!["init", "--name", "mbt-diff-svc"];
        if let Some(c) = cloud {
            args.push("--cloud");
            args.push(match c {
                CloudProvider::Aws => "aws",
                CloudProvider::Gcp => "gcp",
                CloudProvider::Azure => "azure",
            });
        }
        if let Some(m) = mode {
            args.push("--mode");
            args.push(match m {
                ApprovalMode::Ask => "ask",
                ApprovalMode::Auto => "auto",
                ApprovalMode::Propose => "propose",
                ApprovalMode::Shadow => "ask",
            });
        }

        let out_j = run_cli(&repo_json, true, &args);
        let out_t = run_cli(&repo_text, false, &args);
        assert_eq!(out_j.status.code(), out_t.status.code());

        if has_tofu && has_tf {
            // Engine conflict must fail in both modes and leave no forgeway.toml behind.
            assert!(!out_j.status.success());
            assert!(!repo_json.join("forgeway.toml").exists());
            assert!(!repo_text.join("forgeway.toml").exists());
        } else {
            assert!(out_j.status.success());
            let parsed_json: Value =
                serde_json::from_slice(&out_j.stdout).expect("valid init --json output");
            assert_eq!(parsed_json["project"], "mbt-diff-svc");
            let toml_j = fs::read_to_string(repo_json.join("forgeway.toml")).unwrap();
            let toml_t = fs::read_to_string(repo_text.join("forgeway.toml")).unwrap();
            assert_eq!(toml_j, toml_t);

            // Second init without --force must fail in both modes and preserve forgeway.toml.
            let rerun_j = run_cli(&repo_json, true, &args);
            let rerun_t = run_cli(&repo_text, false, &args);
            assert!(!rerun_j.status.success());
            assert_eq!(rerun_j.status.code(), rerun_t.status.code());
            assert_eq!(fs::read_to_string(repo_json.join("forgeway.toml")).unwrap(), toml_j);
        }
    }
}

// ============================================================================
// 2. CLI `fork` Lifecycle & `--json` vs Text Differential State Machine
// ============================================================================

#[derive(Debug, Clone)]
enum ForkAction {
    Create { fork_id: &'static str, json: bool },
    CreateInvalid { bad_id: &'static str, json: bool },
    ListDifferential,
    Destroy { fork_id: &'static str, json: bool },
    DestroyInvalid { bad_id: &'static str, json: bool },
}

fn arb_valid_fork_id() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("mbt-f0"),
        Just("mbt-f1"),
        Just("mbt-f2"),
        Just("mbt-f3"),
    ]
}

fn arb_invalid_fork_id() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        Just("../escape"),
        Just("bad/slash"),
        Just(".hidden"),
        Just("a..b"),
        Just("bad space"),
    ]
}

fn arb_fork_action() -> impl Strategy<Value = ForkAction> {
    prop_oneof![
        4 => (arb_valid_fork_id(), any::<bool>())
            .prop_map(|(fork_id, json)| ForkAction::Create { fork_id, json }),
        2 => (arb_invalid_fork_id(), any::<bool>())
            .prop_map(|(bad_id, json)| ForkAction::CreateInvalid { bad_id, json }),
        3 => Just(ForkAction::ListDifferential),
        4 => (arb_valid_fork_id(), any::<bool>())
            .prop_map(|(fork_id, json)| ForkAction::Destroy { fork_id, json }),
        2 => (arb_invalid_fork_id(), any::<bool>())
            .prop_map(|(bad_id, json)| ForkAction::DestroyInvalid { bad_id, json }),
    ]
}

struct CliForkOracle {
    active_forks: BTreeSet<String>,
}

impl CliForkOracle {
    fn new() -> Self {
        Self {
            active_forks: BTreeSet::new(),
        }
    }
}

/// Ensures any active forks created during a proptest case are destroyed on drop.
struct ForkCleanupGuard {
    repo: PathBuf,
    active: BTreeSet<String>,
}

impl Drop for ForkCleanupGuard {
    fn drop(&mut self) {
        for id in &self.active {
            let _ = run_cli(&self.repo, true, &["fork", "destroy", id]);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 14,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_cli_fork_lifecycle_and_json_vs_text_differential(
        actions in prop::collection::vec(arb_fork_action(), 4..=10)
    ) {
        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let src = temp.path().join("src-data");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&src).unwrap();
        fs::write(
            repo.join("forgeway.toml"),
            "[project]\nname = \"fork-mbt\"\n\n[approval]\nmode = \"ask\"\n",
        )
        .unwrap();
        fs::write(src.join("seed.txt"), "hello-mbt-fork\n").unwrap();
        let src_str = src.to_string_lossy().to_string();

        let mut oracle = CliForkOracle::new();
        let mut guard = ForkCleanupGuard {
            repo: repo.clone(),
            active: BTreeSet::new(),
        };

        for action in actions {
            match action {
                ForkAction::Create { fork_id, json } => {
                    let already_exists = oracle.active_forks.contains(fork_id);
                    let out = run_cli(
                        &repo,
                        json,
                        &[
                            "fork",
                            "create",
                            fork_id,
                            "--source",
                            &src_str,
                            "--egress-stub",
                            "http://127.0.0.1:18999",
                            "--no-mask",
                        ],
                    );

                    if already_exists {
                        assert!(
                            !out.status.success(),
                            "duplicate fork create `{fork_id}` must fail"
                        );
                    } else {
                        if !out.status.success() {
                            let stderr = String::from_utf8_lossy(&out.stderr);
                            #[cfg(not(target_os = "macos"))]
                            if stderr.contains("Copy-on-Write")
                                || stderr.contains("network namespace")
                            {
                                // Non-CoW or unprivileged Linux CI filesystem: skip gracefully.
                                return Ok(());
                            }
                            panic!(
                                "fork create `{fork_id}` failed unexpectedly:\nstdout: {}\nstderr: {}",
                                String::from_utf8_lossy(&out.stdout),
                                stderr
                            );
                        }
                        if json {
                            let v: Value = serde_json::from_slice(&out.stdout)
                                .expect("fork create --json must emit valid JSON");
                            assert_eq!(v["fork_id"], fork_id);
                            assert_eq!(v["network_sealed"], true);
                            assert!(v["fork_dir"].as_str().is_some());
                            assert!(v["runtime"].is_object());
                        } else {
                            let text = String::from_utf8_lossy(&out.stdout);
                            assert!(
                                text.contains("Created fork") && text.contains(fork_id),
                                "unexpected fork create text output:\n{text}"
                            );
                        }
                        oracle.active_forks.insert(fork_id.to_string());
                        guard.active.insert(fork_id.to_string());
                        assert!(
                            repo.join(".forgeway/forks").join(fork_id).is_dir(),
                            "created fork directory must exist on disk"
                        );
                    }
                }

                ForkAction::CreateInvalid { bad_id, json } => {
                    let out = run_cli(
                        &repo,
                        json,
                        &[
                            "fork",
                            "create",
                            bad_id,
                            "--source",
                            &src_str,
                            "--egress-stub",
                            "http://127.0.0.1:18999",
                            "--no-mask",
                        ],
                    );
                    assert!(
                        !out.status.success(),
                        "invalid fork_id `{bad_id}` must be rejected by fork create"
                    );
                }

                ForkAction::ListDifferential => {
                    let out_j = run_cli(&repo, true, &["fork", "list"]);
                    let out_t = run_cli(&repo, false, &["fork", "list"]);
                    assert_eq!(out_j.status.code(), Some(0));
                    assert_eq!(out_j.status.code(), out_t.status.code());

                    let arr: Value = serde_json::from_slice(&out_j.stdout)
                        .expect("fork list --json must emit valid JSON array");
                    let items = arr.as_array().expect("fork list JSON must be an array");
                    let actual_ids: BTreeSet<String> = items
                        .iter()
                        .map(|item| {
                            assert!(item["runtime"].is_object(), "missing runtime object");
                            assert!(item["backend_used"].is_string(), "missing backend_used");
                            item["fork_id"]
                                .as_str()
                                .expect("fork_id string")
                                .to_string()
                        })
                        .collect();
                    assert_eq!(
                        actual_ids, oracle.active_forks,
                        "fork list --json active set diverged from oracle"
                    );

                    let text = String::from_utf8_lossy(&out_t.stdout);
                    if oracle.active_forks.is_empty() {
                        assert!(
                            text.contains("No active forks."),
                            "expected empty fork list message:\n{text}"
                        );
                    } else {
                        for id in &oracle.active_forks {
                            assert!(
                                text.contains(id),
                                "fork list text missing active fork `{id}`:\n{text}"
                            );
                        }
                    }
                }

                ForkAction::Destroy { fork_id, json } => {
                    let existed = oracle.active_forks.remove(fork_id);
                    guard.active.remove(fork_id);
                    let out = run_cli(&repo, json, &["fork", "destroy", fork_id]);
                    assert_eq!(
                        out.status.code(),
                        Some(0),
                        "fork destroy on valid id `{fork_id}` must exit 0; stderr={}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    if json {
                        let v: Value = serde_json::from_slice(&out.stdout)
                            .expect("fork destroy --json must emit valid JSON");
                        assert_eq!(v["fork_id"], fork_id);
                        assert_eq!(v["removed"], existed);
                    } else {
                        let text = String::from_utf8_lossy(&out.stdout);
                        if existed {
                            assert!(
                                text.contains("Destroyed fork") && text.contains(fork_id),
                                "expected destroy confirmation:\n{text}"
                            );
                        } else {
                            assert!(
                                text.contains("did not exist") && text.contains(fork_id),
                                "expected nonexistent notice:\n{text}"
                            );
                        }
                    }
                    assert!(
                        !repo.join(".forgeway/forks").join(fork_id).exists(),
                        "destroyed fork directory must be removed"
                    );
                }

                ForkAction::DestroyInvalid { bad_id, json } => {
                    let out = run_cli(&repo, json, &["fork", "destroy", bad_id]);
                    assert!(
                        !out.status.success(),
                        "invalid fork_id `{bad_id}` must be rejected by fork destroy"
                    );
                }
            }
        }

        // Clean teardown of all remaining active forks and final verification.
        let remaining: Vec<String> = oracle.active_forks.iter().cloned().collect();
        for id in remaining {
            let out = run_cli(&repo, true, &["fork", "destroy", &id]);
            assert!(out.status.success(), "teardown destroy `{id}` failed");
            let v: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(v["removed"], true);
            oracle.active_forks.remove(&id);
            guard.active.remove(&id);
        }

        let final_j = run_cli(&repo, true, &["fork", "list"]);
        let final_t = run_cli(&repo, false, &["fork", "list"]);
        assert_eq!(final_j.status.code(), Some(0));
        assert_eq!(final_t.status.code(), Some(0));
        let final_arr: Value = serde_json::from_slice(&final_j.stdout).unwrap();
        assert!(final_arr.as_array().unwrap().is_empty());
        assert!(String::from_utf8_lossy(&final_t.stdout).contains("No active forks."));
    }
}

// ============================================================================
// 3. `ForgewayEngine` Orchestrator State Machine
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum TomlState {
    Absent,
    Valid {
        name: String,
        cloud: Option<CloudProvider>,
        mode: ApprovalMode,
    },
    InvalidSyntax,
    IsDirectory,
    #[cfg(unix)]
    DanglingSymlink,
}

#[derive(Debug, Clone)]
enum PathCandidate {
    ValidExisting(&'static str),
    ValidMissing(&'static str),
    Empty,
    NulByte,
    Absolute,
    ParentTraversal,
    DotOnly,
    SymlinkEscape,
    SymlinkInternal,
}

#[derive(Debug, Clone)]
enum EngineAction {
    WriteValidConfig {
        name: &'static str,
        cloud: Option<CloudProvider>,
        mode: ApprovalMode,
    },
    WriteInvalidToml,
    RemoveConfig,
    CorruptConfigAsDir,
    #[cfg(unix)]
    CorruptConfigAsDanglingSymlink,
    OpenAndVerifyEngine,
    CheckPathConfinement(PathCandidate),
    PersistAndReloadCorpus {
        corpus_id: String,
        exchange_count: usize,
    },
    RecordProofAndAudit {
        pr_number: u64,
    },
    CheckStateDirConfinement {
        as_symlink: bool,
    },
}

struct EngineOracle {
    default_project_name: String,
    toml_state: TomlState,
    expected_pubkey: Option<String>,
    persisted_corpora: BTreeMap<String, ReplayCorpus>,
    receipts_count: usize,
    runs_count: usize,
    audits_count: usize,
}

impl EngineOracle {
    fn new(root: &Path) -> Self {
        let default_project_name = root
            .canonicalize()
            .ok()
            .as_deref()
            .unwrap_or(root)
            .file_name()
            .and_then(|s| s.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "forgeway-service".to_string());
        Self {
            default_project_name,
            toml_state: TomlState::Absent,
            expected_pubkey: None,
            persisted_corpora: BTreeMap::new(),
            receipts_count: 0,
            runs_count: 0,
            audits_count: 0,
        }
    }

    fn sanitize_corpus_id(raw: &str) -> String {
        let safe: String = raw
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(64)
            .collect();
        if safe.is_empty() {
            "corpus".to_string()
        } else {
            safe
        }
    }
}

fn clear_forgeway_toml_entry(root: &Path) {
    let p = root.join("forgeway.toml");
    if let Ok(meta) = fs::symlink_metadata(&p) {
        if meta.file_type().is_dir() {
            fs::remove_dir_all(&p).expect("remove dir forgeway.toml");
        } else {
            fs::remove_file(&p).expect("remove file/symlink forgeway.toml");
        }
    }
}

fn arb_corpus_id() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("checkout-v1".to_string()),
        Just("  spaced id/with:slashes  ".to_string()),
        Just("".to_string()),
        Just("   ".to_string()),
        Just("a".repeat(90)),
        Just("../traversal-attempt".to_string()),
        "[a-zA-Z0-9 _./:-]{1,24}",
    ]
}

fn arb_path_candidate() -> impl Strategy<Value = PathCandidate> {
    prop_oneof![
        Just(PathCandidate::ValidExisting("data/pg")),
        Just(PathCandidate::ValidMissing("sub/new_dir/file.txt")),
        Just(PathCandidate::Empty),
        Just(PathCandidate::NulByte),
        Just(PathCandidate::Absolute),
        Just(PathCandidate::ParentTraversal),
        Just(PathCandidate::DotOnly),
        Just(PathCandidate::SymlinkEscape),
        Just(PathCandidate::SymlinkInternal),
    ]
}

fn arb_engine_action() -> impl Strategy<Value = EngineAction> {
    #[cfg(unix)]
    let corrupt_symlink = Just(EngineAction::CorruptConfigAsDanglingSymlink);
    #[cfg(not(unix))]
    let corrupt_symlink = Just(EngineAction::CorruptConfigAsDir);

    prop_oneof![
        3 => (
            prop_oneof![Just("svc-alpha"), Just("svc-beta"), Just("payments-core")],
            arb_cloud_opt(),
            prop_oneof![Just(ApprovalMode::Ask), Just(ApprovalMode::Auto), Just(ApprovalMode::Propose)],
        ).prop_map(|(name, cloud, mode)| EngineAction::WriteValidConfig { name, cloud, mode }),
        1 => Just(EngineAction::WriteInvalidToml),
        1 => Just(EngineAction::RemoveConfig),
        1 => Just(EngineAction::CorruptConfigAsDir),
        1 => corrupt_symlink,
        4 => Just(EngineAction::OpenAndVerifyEngine),
        3 => arb_path_candidate().prop_map(EngineAction::CheckPathConfinement),
        3 => (arb_corpus_id(), 0usize..=3usize)
            .prop_map(|(corpus_id, exchange_count)| EngineAction::PersistAndReloadCorpus {
                corpus_id,
                exchange_count,
            }),
        2 => (1u64..1000u64).prop_map(|pr_number| EngineAction::RecordProofAndAudit { pr_number }),
        1 => any::<bool>().prop_map(|as_symlink| EngineAction::CheckStateDirConfinement { as_symlink }),
    ]
}

fn build_sample_corpus(corpus_id: String, exchange_count: usize) -> ReplayCorpus {
    let exchanges = (0..exchange_count)
        .map(|i| RecordedExchange {
            exchange_id: format!("ex-{i}"),
            recorded_at_utc: "2026-01-01T00:00:00Z".to_string(),
            inbound_request: HttpMessage {
                method: Some("GET".to_string()),
                path: Some(format!("/api/v1/item/{i}")),
                status: None,
                headers: BTreeMap::new(),
                body_utf8: String::new(),
            },
            recorded_response: HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::new(),
                body_utf8: format!(r#"{{"id":{i}}}"#),
            },
            outbound_calls: Vec::new(),
            sql_query_count: Some(i as u64),
        })
        .collect();
    ReplayCorpus {
        corpus_id,
        created_at_utc: "2026-01-01T00:00:00Z".to_string(),
        pii_scrubbed: true,
        exchanges,
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_forgeway_engine_orchestrator_state_machine(
        actions in prop::collection::vec(arb_engine_action(), 5..=14)
    ) {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let outside = tempfile::tempdir().expect("outside tempdir");
        let root = workspace.path().join("repo");
        fs::create_dir_all(root.join("data/pg")).unwrap();
        fs::write(outside.path().join("secret.txt"), "outside").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(outside.path(), root.join("link_escape")).unwrap();
            symlink(root.join("data/pg"), root.join("link_internal")).unwrap();
        }

        let mut oracle = EngineOracle::new(&root);

        for action in actions {
            match action {
                EngineAction::WriteValidConfig { name, cloud, mode } => {
                    clear_forgeway_toml_entry(&root);
                    let mut toml = format!("[project]\nname = \"{name}\"\n");
                    if let Some(c) = cloud {
                        let cs = match c {
                            CloudProvider::Aws => "aws",
                            CloudProvider::Gcp => "gcp",
                            CloudProvider::Azure => "azure",
                        };
                        toml.push_str(&format!("cloud = \"{cs}\"\n"));
                    }
                    let ms = match mode {
                        ApprovalMode::Ask => "ask",
                        ApprovalMode::Auto => "auto",
                        ApprovalMode::Propose => "propose",
                        ApprovalMode::Shadow => "shadow",
                    };
                    toml.push_str(&format!("\n[approval]\nmode = \"{ms}\"\n"));
                    fs::write(root.join("forgeway.toml"), toml).unwrap();
                    oracle.toml_state = TomlState::Valid {
                        name: name.to_string(),
                        cloud,
                        mode,
                    };
                }

                EngineAction::WriteInvalidToml => {
                    clear_forgeway_toml_entry(&root);
                    fs::write(root.join("forgeway.toml"), "[project\nname = broken").unwrap();
                    oracle.toml_state = TomlState::InvalidSyntax;
                }

                EngineAction::RemoveConfig => {
                    clear_forgeway_toml_entry(&root);
                    oracle.toml_state = TomlState::Absent;
                }

                EngineAction::CorruptConfigAsDir => {
                    clear_forgeway_toml_entry(&root);
                    fs::create_dir(root.join("forgeway.toml")).unwrap();
                    oracle.toml_state = TomlState::IsDirectory;
                }

                #[cfg(unix)]
                EngineAction::CorruptConfigAsDanglingSymlink => {
                    clear_forgeway_toml_entry(&root);
                    std::os::unix::fs::symlink("does-not-exist.toml", root.join("forgeway.toml"))
                        .unwrap();
                    oracle.toml_state = TomlState::DanglingSymlink;
                }

                EngineAction::OpenAndVerifyEngine => {
                    let raw_res = read_forgeway_toml_raw(&root);
                    let eng_res = ForgewayEngine::open_or_default(&root);

                    match &oracle.toml_state {
                        TomlState::Absent => {
                            assert!(raw_res.unwrap().is_none());
                            let eng = eng_res.expect("open_or_default must succeed without toml");
                            assert_eq!(eng.config().project.name, oracle.default_project_name);
                            assert_eq!(eng.config().project.cloud, None);
                            assert_eq!(eng.state_dir(), root.join(".forgeway"));
                            if let Some(ref pk) = oracle.expected_pubkey {
                                assert_eq!(&eng.public_key_hex(), pk);
                            } else {
                                oracle.expected_pubkey = Some(eng.public_key_hex());
                            }
                            let snap = eng.dashboard_snapshot().unwrap();
                            assert_eq!(snap.recent_receipts.len(), oracle.receipts_count.min(50));
                            assert_eq!(snap.recent_runs.len(), oracle.runs_count.min(50));
                        }
                        TomlState::Valid { name, cloud, mode } => {
                            assert!(raw_res.unwrap().is_some());
                            let eng = eng_res.expect("open_or_default must succeed with valid toml");
                            assert_eq!(&eng.config().project.name, name);
                            assert_eq!(&eng.config().project.cloud, cloud);
                            assert_eq!(&eng.config().approval.mode, mode);
                            assert_eq!(eng.state_dir(), root.join(".forgeway"));
                            if let Some(ref pk) = oracle.expected_pubkey {
                                assert_eq!(&eng.public_key_hex(), pk);
                            } else {
                                oracle.expected_pubkey = Some(eng.public_key_hex());
                            }
                            let snap = eng.dashboard_snapshot().unwrap();
                            assert_eq!(snap.project_name, *name);
                            assert_eq!(snap.recent_receipts.len(), oracle.receipts_count.min(50));
                            assert_eq!(snap.recent_runs.len(), oracle.runs_count.min(50));
                        }
                        TomlState::InvalidSyntax => {
                            assert!(raw_res.unwrap().is_some());
                            assert!(
                                eng_res.is_err(),
                                "invalid forgeway.toml must fail open_or_default"
                            );
                        }
                        TomlState::IsDirectory => {
                            assert!(raw_res.is_err());
                            assert!(eng_res.is_err());
                        }
                        #[cfg(unix)]
                        TomlState::DanglingSymlink => {
                            assert!(raw_res.is_err());
                            assert!(eng_res.is_err());
                        }
                    }
                }

                EngineAction::CheckPathConfinement(candidate) => match candidate {
                    PathCandidate::ValidExisting(rel) | PathCandidate::ValidMissing(rel) => {
                        let resolved = confine_config_path_within_root(&root, rel, "test.field")
                            .expect("valid relative path must be confined");
                        assert_eq!(resolved, root.join(rel));
                    }
                    PathCandidate::Empty => {
                        assert!(confine_config_path_within_root(&root, "   ", "test.field").is_err());
                    }
                    PathCandidate::NulByte => {
                        assert!(confine_config_path_within_root(&root, "data\0pg", "test.field").is_err());
                    }
                    PathCandidate::Absolute => {
                        let abs = outside.path().join("secret.txt");
                        assert!(
                            confine_config_path_within_root(&root, abs.to_str().unwrap(), "test.field")
                                .is_err()
                        );
                    }
                    PathCandidate::ParentTraversal => {
                        assert!(
                            confine_config_path_within_root(&root, "../outside/secret.txt", "test.field")
                                .is_err()
                        );
                    }
                    PathCandidate::DotOnly => {
                        assert!(confine_config_path_within_root(&root, "./.", "test.field").is_err());
                    }
                    PathCandidate::SymlinkEscape => {
                        #[cfg(unix)]
                        assert!(
                            confine_config_path_within_root(&root, "link_escape/secret.txt", "test.field")
                                .is_err()
                        );
                    }
                    PathCandidate::SymlinkInternal => {
                        #[cfg(unix)]
                        assert!(
                            confine_config_path_within_root(&root, "link_internal", "test.field")
                                .is_err()
                        );
                    }
                },

                EngineAction::PersistAndReloadCorpus {
                    corpus_id,
                    exchange_count,
                } => {
                    let state_dir = root.join(".forgeway");
                    fs::create_dir_all(&state_dir).unwrap();
                    let corpus = build_sample_corpus(corpus_id.clone(), exchange_count);
                    let written = persist_replay_corpus_in_state_dir(&state_dir, &corpus)
                        .expect("persist_replay_corpus_in_state_dir must succeed");

                    let expected_safe = EngineOracle::sanitize_corpus_id(&corpus_id);
                    let expected_path = state_dir
                        .join("replays")
                        .join(format!("{expected_safe}.json"));
                    assert_eq!(written, expected_path);
                    assert!(written.starts_with(state_dir.join("replays")));

                    let loaded = fw_replay::load_corpus(&written).expect("load_corpus round-trip");
                    assert_eq!(loaded.corpus_id, corpus.corpus_id);
                    assert_eq!(loaded.pii_scrubbed, corpus.pii_scrubbed);
                    assert_eq!(loaded.exchanges.len(), corpus.exchanges.len());
                    oracle.persisted_corpora.insert(expected_safe, corpus);

                    // Verify every previously persisted corpus in the oracle still loads cleanly.
                    for (safe_key, exp) in &oracle.persisted_corpora {
                        let p = state_dir.join("replays").join(format!("{safe_key}.json"));
                        let re = fw_replay::load_corpus(&p).expect("reload archived corpus");
                        assert_eq!(re.corpus_id, exp.corpus_id);
                        assert_eq!(re.exchanges.len(), exp.exchanges.len());
                    }
                }

                EngineAction::RecordProofAndAudit { pr_number } => {
                    if matches!(oracle.toml_state, TomlState::Absent | TomlState::Valid { .. }) {
                        let eng = ForgewayEngine::open_or_default(&root).unwrap();
                        if let Some(ref pk) = oracle.expected_pubkey {
                            assert_eq!(&eng.public_key_hex(), pk);
                        } else {
                            oracle.expected_pubkey = Some(eng.public_key_hex());
                        }
                        let bundle = ProofBundleInput {
                            repo: "acme/mbt-engine".to_string(),
                            pr_number: Some(pr_number),
                            base_commit: "aaa111".to_string(),
                            candidate_commit: format!("bbb{pr_number}"),
                            change_category: None,
                            environment: None,
                            triggering_actor: "alice".to_string(),
                            approving_actor: Some("bob".to_string()),
                            tri_fork: None,
                            browser: None,
                            iac: None,
                            sql_lint: None,
                            external_signals: Vec::new(),
                        };
                        let (_decision, receipt, _md) = eng.prove_evaluate(bundle).unwrap();
                        assert!(eng.receipt_verify(&receipt, &eng.public_key_hex()).unwrap());
                        oracle.receipts_count += 1;
                        oracle.runs_count += 1;

                        let audit = eng
                            .record_audit(
                                AuditSurface::Cli,
                                "alice",
                                "mbt.prove",
                                &format!("pr#{pr_number}"),
                                true,
                                &serde_json::json!({ "pr": pr_number }),
                            )
                            .unwrap();
                        assert!(eng.audit_verify(&audit, &eng.public_key_hex()).unwrap());
                        oracle.audits_count += 1;
                    }
                }

                EngineAction::CheckStateDirConfinement { as_symlink } => {
                    let probe_ws = tempfile::tempdir().expect("probe tempdir");
                    let probe_repo = probe_ws.path().join("repo");
                    fs::create_dir_all(&probe_repo).unwrap();
                    if as_symlink {
                        #[cfg(unix)]
                        {
                            let decoy = probe_ws.path().join("decoy");
                            fs::create_dir_all(&decoy).unwrap();
                            std::os::unix::fs::symlink(&decoy, probe_repo.join(".forgeway"))
                                .unwrap();
                            let err = ForgewayEngine::open_or_default(&probe_repo)
                                .err()
                                .expect("symlinked .forgeway must be refused");
                            assert!(
                                err.to_string().contains("symlink"),
                                "expected symlink error, got: {err:#}"
                            );
                            assert!(
                                fs::read_dir(&decoy).unwrap().next().is_none(),
                                "decoy directory outside repo must remain untouched"
                            );
                        }
                    } else {
                        fs::write(probe_repo.join(".forgeway"), "not-a-dir").unwrap();
                        let err = ForgewayEngine::open_or_default(&probe_repo)
                            .err()
                            .expect("regular file .forgeway must be refused");
                        assert!(
                            err.to_string().contains("not a directory"),
                            "expected non-directory error, got: {err:#}"
                        );
                    }
                }
            }
        }
    }
}
