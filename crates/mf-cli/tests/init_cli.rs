//! `makefast init` and the no-project-file fallback, on real directory trees.
//!
//! The rules are exercised through `mf_cli::init::run` with no prompter (as with
//! `--no-prompt` or without a terminal) or with a scripted one standing in for the terminal;
//! the last tests run the built binary.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::process::Command;

use mf_cli::iac_setup::{mode_description, mode_name, INIT_MODES};
use mf_cli::init::{run, Candidate, ContainerAnswer, InitFlags, Prompter};
use mf_cli::MakefastEngine;
use mf_protocol::{AppDatabase, ApprovalMode, CloudProvider, IacEngineKind, MakefastConfig};

fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, body) in files {
        let path = dir.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    dir
}

/// Runs init without a terminal; returns the written file's text and the printed output.
fn init_no_prompt(root: &Path, flags: InitFlags) -> anyhow::Result<(String, String)> {
    init_with(root, flags, None)
}

fn init_with(
    root: &Path,
    flags: InitFlags,
    prompter: Option<&mut dyn Prompter>,
) -> anyhow::Result<(String, String)> {
    let mut out = Vec::new();
    let path = run(root, flags, false, prompter, false, &mut out)?;
    Ok((
        fs::read_to_string(path).unwrap(),
        String::from_utf8(out).unwrap(),
    ))
}

fn parse(text: &str) -> MakefastConfig {
    MakefastConfig::from_toml_str(text).unwrap()
}

/// Answers each question from its queue and records what it was asked. A question with no
/// queued answer fails the test, which proves it was not expected to be asked.
#[derive(Default)]
struct Scripted {
    clouds: VecDeque<Option<CloudProvider>>,
    roots: VecDeque<String>,
    engines: VecDeque<IacEngineKind>,
    containers: VecDeque<ContainerAnswer>,
    confirms: VecDeque<Vec<usize>>,
    db_engines: VecDeque<String>,
    /// Asked: cloud suggestions, root lists, engine suggestions, offered candidates.
    cloud_suggested: Vec<Option<CloudProvider>>,
    roots_offered: Vec<Vec<String>>,
    engine_suggested: Vec<Option<IacEngineKind>>,
    offered: Vec<Vec<Candidate>>,
}

impl Prompter for Scripted {
    fn name(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(default.to_string())
    }
    fn default_branch(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(default.to_string())
    }
    fn cloud(&mut self, suggested: Option<CloudProvider>) -> anyhow::Result<Option<CloudProvider>> {
        self.cloud_suggested.push(suggested);
        Ok(self.clouds.pop_front().expect("unexpected cloud question"))
    }
    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<String> {
        self.roots_offered.push(roots.to_vec());
        Ok(self.roots.pop_front().expect("unexpected root question"))
    }
    fn engine(
        &mut self,
        suggested: Option<IacEngineKind>,
        _evidence: &[mf_cli::detect::EngineEvidence],
    ) -> anyhow::Result<IacEngineKind> {
        self.engine_suggested.push(suggested);
        Ok(self
            .engines
            .pop_front()
            .expect("unexpected engine question"))
    }
    fn container_files(&mut self) -> anyhow::Result<ContainerAnswer> {
        Ok(self
            .containers
            .pop_front()
            .expect("unexpected container question"))
    }
    fn confirm(&mut self, candidates: &[Candidate]) -> anyhow::Result<Vec<usize>> {
        self.offered.push(candidates.to_vec());
        Ok(self.confirms.pop_front().expect("unexpected confirmation"))
    }
    fn database_engine(&mut self, _db: &str, _image: Option<&str>) -> anyhow::Result<String> {
        Ok(self
            .db_engines
            .pop_front()
            .expect("unexpected database engine question"))
    }
    fn mode(&mut self) -> anyhow::Result<ApprovalMode> {
        Ok(ApprovalMode::Ask)
    }
}

const AWS_ROOT: &str = "provider \"aws\" {\n  region = \"eu-west-1\"\n}\n";

const COMPOSE: &str = "services:
  web:
    build: .
    ports: [\"8080:8080\"]
  worker:
    image: ghcr.io/acme/worker:1
  postgres:
    image: postgres:16-alpine
  cache:
    image: redis:7
";

#[test]
fn cloud_named_in_the_configuration_is_not_recorded_without_the_flag() {
    let repo = tree(&[("infra/main.tf", AWS_ROOT)]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).project.cloud, None, "{text}");
    assert!(!text.lines().any(|l| l.starts_with("cloud")), "{text}");
    assert!(out.contains("not set: pass --cloud"), "{out}");
    assert!(out.contains("infra/main.tf"), "evidence is named: {out}");
}

#[test]
fn hetzner_project_is_offered_no_cloud_and_records_none() {
    let hetzner = "# provider \"aws\" {}\n/* resource \"aws_s3_bucket\" \"old\" {} */\n\
                   provider \"hcloud\" {}\nresource \"hcloud_server\" \"web\" {}\n";
    let repo = tree(&[("infra/main.tf", hetzner)]);
    let (text, _) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).project.cloud, None);

    let repo = tree(&[("infra/main.tf", hetzner)]);
    let mut p = Scripted {
        clouds: [None].into(),
        engines: [IacEngineKind::OpenTofu].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(p.cloud_suggested, vec![None], "nothing is preselected");
    assert_eq!(parse(&text).project.cloud, None);
}

#[test]
fn cloud_is_recorded_from_the_flag_or_the_answer_not_the_evidence() {
    let repo = tree(&[("infra/main.tf", AWS_ROOT)]);
    let flags = InitFlags {
        cloud: Some(CloudProvider::Gcp),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    assert_eq!(parse(&text).project.cloud, Some(CloudProvider::Gcp));

    let repo = tree(&[("infra/main.tf", AWS_ROOT)]);
    let mut p = Scripted {
        clouds: [Some(CloudProvider::Azure)].into(),
        engines: [IacEngineKind::OpenTofu].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(
        p.cloud_suggested,
        vec![Some(CloudProvider::Aws)],
        "evidence preselects"
    );
    assert_eq!(
        parse(&text).project.cloud,
        Some(CloudProvider::Azure),
        "the answer wins"
    );
}

#[test]
fn conflicting_engine_evidence_is_refused_without_a_terminal() {
    let files = [
        ("infra/main.tf", AWS_ROOT),
        ("infra/.opentofu-version", "1.8.0\n"),
        (".terraform-version", "1.9.0\n"),
    ];
    let repo = tree(&files);
    let err = init_no_prompt(repo.path(), InitFlags::default())
        .unwrap_err()
        .to_string();
    assert!(err.contains("infra/.opentofu-version"), "{err}");
    assert!(err.contains(".terraform-version"), "{err}");
    assert!(err.contains("--engine"), "{err}");
    assert!(
        !repo.path().join("makefast.toml").exists(),
        "nothing is written"
    );

    let flags = InitFlags {
        engine: Some(IacEngineKind::Terraform),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::Terraform));

    let repo = tree(&files);
    let mut p = Scripted {
        clouds: [None].into(),
        engines: [IacEngineKind::OpenTofu].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(
        p.engine_suggested,
        vec![None],
        "a conflict preselects nothing"
    );
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::OpenTofu));
}

#[test]
fn examples_fixtures_and_called_modules_are_not_chosen_as_the_root() {
    let repo = tree(&[
        (
            "infra/main.tf",
            "module \"net\" {\n  source = \"../shared/network\"\n}\n",
        ),
        ("shared/network/main.tf", "resource \"aws_vpc\" \"x\" {}\n"),
        ("modules/db/main.tf", "variable \"x\" {}\n"),
        ("examples/basic/main.tf", AWS_ROOT),
        ("test/fixtures/simple/main.tf", AWS_ROOT),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
    assert!(out.contains("called by infra/main.tf"), "{out}");
}

#[test]
fn several_root_modules_are_asked_about_or_refused_without_iac_dir() {
    let files = [
        ("live/prod/main.tf", AWS_ROOT),
        ("live/staging/main.tf", AWS_ROOT),
    ];
    let repo = tree(&files);
    let err = init_no_prompt(repo.path(), InitFlags::default())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("live/prod") && err.contains("live/staging"),
        "{err}"
    );
    assert!(err.contains("--iac-dir"), "{err}");
    assert!(!repo.path().join("makefast.toml").exists());

    let flags = InitFlags {
        iac_dir: Some("live/staging/".to_string()),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    assert_eq!(parse(&text).iac.dir, "live/staging");

    let repo = tree(&files);
    let mut p = Scripted {
        clouds: [None].into(),
        roots: ["live/prod".to_string()].into(),
        engines: [IacEngineKind::OpenTofu].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(
        p.roots_offered,
        vec![vec!["live/prod".to_string(), "live/staging".to_string()]]
    );
    assert_eq!(parse(&text).iac.dir, "live/prod");
}

#[test]
fn iac_dir_must_be_a_directory_inside_the_root() {
    let repo = tree(&[("infra/main.tf", AWS_ROOT)]);
    for bad in ["../elsewhere", "/etc", "infra/../../x", "missing"] {
        let flags = InitFlags {
            iac_dir: Some(bad.to_string()),
            ..Default::default()
        };
        let err = init_no_prompt(repo.path(), flags).unwrap_err().to_string();
        assert!(err.contains("--iac-dir"), "{bad}: {err}");
    }
}

#[test]
fn no_root_module_writes_no_iac_section_and_refuses_a_bare_engine() {
    let repo = tree(&[("modules/db/main.tf", "variable \"x\" {}\n")]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert!(!text.contains("[iac]"), "{text}");
    assert!(out.contains("no root module was found"), "{out}");

    let repo = tree(&[("README.md", "hi")]);
    let flags = InitFlags {
        engine: Some(IacEngineKind::Terraform),
        ..Default::default()
    };
    let err = init_no_prompt(repo.path(), flags).unwrap_err().to_string();
    assert!(err.contains("--iac-dir"), "{err}");
}

#[test]
fn containers_found_are_reported_but_not_recorded_without_confirmation() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("docker-compose.yml", COMPOSE),
        ("tools/Dockerfile.migrate", "FROM scratch\n"),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert!(parse(&text).app.is_empty());
    assert!(
        !text.contains("[[app.") && !text.contains("[database]"),
        "{text}"
    );
    assert!(
        out.contains("Compose files") && out.contains("Dockerfiles"),
        "{out}"
    );
    assert!(
        out.contains("Found, not recorded: database postgres: postgres"),
        "{out}"
    );
    assert!(
        out.contains("Found, not recorded: service migrate"),
        "{out}"
    );
}

#[test]
fn pointed_compose_file_records_its_services_and_databases() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("docker-compose.yml", COMPOSE),
    ]);
    let flags = InitFlags {
        compose_files: vec!["docker-compose.yml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<(&str, Option<&str>)> = app
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.dockerfile.as_deref()))
        .collect();
    assert_eq!(
        services,
        vec![("web", Some("Dockerfile")), ("worker", None)]
    );
    let dbs: Vec<(&str, &str)> = app
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.engine.as_str()))
        .collect();
    assert_eq!(dbs, vec![("postgres", "postgres"), ("cache", "redis")]);
}

#[test]
fn pointed_paths_must_be_files_inside_the_root() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("bad.yml", "services: [\n"),
    ]);
    for (dockerfile, compose) in [
        (Some("../Dockerfile"), None),
        (Some("nope/Dockerfile"), None),
        (None, Some("bad.yml")),
    ] {
        let flags = InitFlags {
            dockerfiles: dockerfile.map(str::to_string).into_iter().collect(),
            compose_files: compose.map(str::to_string).into_iter().collect(),
            ..Default::default()
        };
        assert!(init_no_prompt(repo.path(), flags).is_err());
    }
}

#[test]
fn search_answer_records_only_what_the_user_confirms() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("docker-compose.yml", COMPOSE),
    ]);
    let mut p = Scripted {
        clouds: [None].into(),
        containers: [ContainerAnswer::Search].into(),
        confirms: [vec![0, 2]].into(),
        ..Default::default()
    };
    let (text, out) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    let offered: Vec<String> = p.offered[0].iter().map(Candidate::label).collect();
    assert_eq!(offered.len(), 4, "{offered:?}");
    let app = parse(&text).app;
    assert_eq!(app.services.len(), 1);
    assert_eq!(app.services[0].name, "web");
    assert_eq!(app.databases.len(), 1);
    assert_eq!(app.databases[0].name, "postgres");
    assert!(out.contains("Found, not recorded: service worker"), "{out}");
    assert!(out.contains("Found, not recorded: database cache"), "{out}");
}

#[test]
fn typed_paths_are_offered_for_confirmation() {
    let repo = tree(&[
        ("api/Dockerfile", "FROM scratch\n"),
        ("web/Dockerfile", "FROM scratch\n"),
    ]);
    let mut p = Scripted {
        clouds: [None].into(),
        containers: [ContainerAnswer::Paths(vec!["api/Dockerfile".to_string()])].into(),
        confirms: [vec![0]].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(p.offered[0].len(), 1, "only the typed path is offered");
    let app = parse(&text).app;
    assert_eq!(app.services[0].name, "api");
    assert_eq!(
        app.services[0].dockerfile.as_deref(),
        Some("api/Dockerfile")
    );
}

#[test]
fn database_with_an_unknown_image_is_asked_about_or_recorded_as_unknown() {
    let compose = "services:\n  db:\n    image: registry.acme.dev/store:3\n";
    let repo = tree(&[("compose.yaml", compose)]);
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags.clone()).unwrap();
    assert_eq!(parse(&text).app.databases[0].engine, "unknown");

    let repo = tree(&[("compose.yaml", compose)]);
    let mut p = Scripted {
        clouds: [None].into(),
        db_engines: ["mysql".to_string()].into(),
        ..Default::default()
    };
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), flags, Some(&mut p)).unwrap();
    assert_eq!(
        parse(&text).app.databases,
        vec![AppDatabase {
            name: "db".to_string(),
            engine: "mysql".to_string(),
            image: Some("registry.acme.dev/store:3".to_string()),
            compose_file: Some("compose.yaml".to_string()),
            compose_service: Some("db".to_string()),
        }]
    );
}

#[test]
fn init_writes_only_project_iac_approval_and_app_and_creates_no_state() {
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("migrations/0001.sql", "create table t (id int);\n"),
        ("pgdata/PG_VERSION", "16\n"),
        ("docker-compose.yml", COMPOSE),
    ]);
    let flags = InitFlags {
        compose_files: vec!["docker-compose.yml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let table: toml::Table = text.parse().unwrap();
    let keys: Vec<&str> = table.keys().map(String::as_str).collect();
    assert_eq!(keys, vec!["app", "approval", "iac", "project"], "{text}");
    let approval = table["approval"].as_table().unwrap();
    assert_eq!(
        approval.keys().collect::<Vec<_>>(),
        vec!["mode"],
        "no overrides"
    );
    assert!(!repo.path().join(".makefast").exists());
}

#[test]
fn no_project_file_assumes_no_database_cloud_or_overrides() {
    let repo = tree(&[
        ("main.tf", "resource \"aws_s3_bucket\" \"b\" {}\n"),
        ("migrations/0001.sql", "create table t (id int);\n"),
        ("pgdata/PG_VERSION", "16\n"),
    ]);
    let engine = MakefastEngine::open_or_default(repo.path()).unwrap();
    let cfg = engine.config();
    assert!(cfg.database.is_none(), "{:?}", cfg.database);
    assert_eq!(cfg.project.cloud, None);
    assert!(cfg.approval.overrides.is_empty());
    assert_eq!(cfg.approval.mode, ApprovalMode::Ask);
    assert!(cfg.app.is_empty());
}

#[test]
fn approval_modes_are_auto_ask_and_propose_worded_as_the_product_plan() {
    let described: Vec<(&str, &str)> = INIT_MODES
        .iter()
        .map(|m| (mode_name(*m), mode_description(*m)))
        .collect();
    assert_eq!(
        described,
        vec![
            (
                "ask",
                "opens the pull request and waits for a person to approve"
            ),
            (
                "auto",
                "opens the pull request and merges it itself once the checks pass"
            ),
            (
                "propose",
                "reports what it would change and opens nothing until told to"
            ),
        ]
    );
    let repo = tree(&[]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(
        parse(&text).approval.mode,
        ApprovalMode::Ask,
        "ask is the default"
    );
    for (name, description) in described {
        assert!(
            text.contains(&format!("{name}:")) && text.contains(description),
            "{text}"
        );
    }
    assert!(!text.contains("shadow"), "{text}");
    assert!(out.contains("Approval mode:   ask"), "{out}");
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(status.status.success(), "git {args:?}: {status:?}");
}

#[test]
fn default_branch_is_the_one_the_repository_uses() {
    let repo = tree(&[("README.md", "hi")]);
    git(repo.path(), &["init", "-q", "-b", "develop"]);
    let (text, _) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).project.default_branch, "develop");

    let upstream = tree(&[("README.md", "hi")]);
    git(upstream.path(), &["init", "-q", "-b", "trunk"]);
    git(upstream.path(), &["add", "."]);
    git(upstream.path(), &["commit", "-q", "-m", "one"]);
    let parent = tempfile::tempdir().unwrap();
    let clone = parent.path().join("clone");
    git(
        parent.path(),
        &["clone", "-q", upstream.path().to_str().unwrap(), "clone"],
    );
    git(&clone, &["checkout", "-q", "-b", "feature"]);
    let (text, _) = init_no_prompt(&clone, InitFlags::default()).unwrap();
    assert_eq!(
        parse(&text).project.default_branch,
        "trunk",
        "origin/HEAD, not HEAD"
    );
}

const SAMPLE: &[(&str, &str)] = &[
    ("deploy/terraform/main.tf", AWS_ROOT),
    ("docker-compose.yml", COMPOSE),
    ("Dockerfile", "FROM scratch\n"),
    (
        "charts/shop/Chart.yaml",
        "apiVersion: v2\nname: shop\nversion: 0.1.0\n",
    ),
    (".github/workflows/ci.yml", "on: push\njobs: {}\n"),
];

fn makefast(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_makefast"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("PATH", "")
        .output()
        .unwrap()
}

#[test]
fn binary_init_no_prompt_writes_the_file_and_reports_what_it_found() {
    let repo = tree(SAMPLE);
    let out = makefast(
        repo.path(),
        &[
            "--no-prompt",
            "init",
            "--name",
            "shop",
            "--cloud",
            "aws",
            "--default-branch",
            "main",
            "--mode",
            "propose",
            "--compose-file",
            "docker-compose.yml",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    for expected in [
        "deploy/terraform  (root module: main.tf)",
        "Clouds named in the configuration",
        "Dockerfiles\n    Dockerfile",
        "docker-compose.yml  (services: web, worker, postgres, cache)",
        "Helm charts",
        "GitHub Actions workflows",
        "Cloud:           aws (given with --cloud)",
        "Plans:           deploy/terraform (the only root module)",
        "Approval mode:   propose",
        "Database:        postgres: postgres",
    ] {
        assert!(
            stdout.contains(expected),
            "missing `{expected}` in:\n{stdout}"
        );
    }
    let cfg = parse(&fs::read_to_string(repo.path().join("makefast.toml")).unwrap());
    assert_eq!(cfg.project.name, "shop");
    assert_eq!(cfg.project.cloud, Some(CloudProvider::Aws));
    assert_eq!(cfg.iac.dir, "deploy/terraform");
    assert_eq!(cfg.approval.mode, ApprovalMode::Propose);
    assert_eq!(cfg.app.services.len(), 2);
    assert_eq!(cfg.app.databases.len(), 2);
    assert!(!repo.path().join(".makefast").exists());

    let again = makefast(repo.path(), &["--no-prompt", "init"]);
    assert!(
        !again.status.success(),
        "an existing file is not overwritten without --force"
    );
}

#[test]
fn binary_rejects_shadow_as_an_init_mode() {
    let repo = tree(&[]);
    let out = makefast(repo.path(), &["--no-prompt", "init", "--mode", "shadow"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ask, auto, propose"), "{stderr}");
    assert!(!repo.path().join("makefast.toml").exists());
}

#[test]
fn binary_plan_creates_no_state_directory() {
    let repo = tree(SAMPLE);
    let _ = makefast(
        repo.path(),
        &["--no-prompt", "plan", "--dir", "deploy/terraform"],
    );
    assert!(!repo.path().join(".makefast").exists());
}
