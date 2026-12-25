//! `forgeway init` and the no-project-file fallback, on real directory trees.
//!
//! The rules are exercised through `fw_cli::init::run` with no prompter (as with
//! `--no-prompt` or without a terminal) or with a scripted one standing in for the terminal;
//! the last tests run the built binary.

use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::process::Command;

use fw_cli::iac_setup::{mode_description, mode_name, INIT_MODES};
#[cfg(unix)]
use std::os::unix::fs::symlink;

use fw_cli::init::{read_typed_paths, run, Candidate, ContainerAnswer, InitFlags, Prompter};
use fw_cli::ForgewayEngine;
use fw_protocol::{AppDatabase, ApprovalMode, CloudProvider, ForgewayConfig, IacEngineKind};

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
    init_run(root, flags, false, prompter)
}

fn init_run(
    root: &Path,
    flags: InitFlags,
    force: bool,
    prompter: Option<&mut dyn Prompter>,
) -> anyhow::Result<(String, String)> {
    let mut out = Vec::new();
    let path = run(root, flags, force, prompter, false, &mut out)?;
    Ok((
        fs::read_to_string(path).unwrap(),
        String::from_utf8(out).unwrap(),
    ))
}

fn parse(text: &str) -> ForgewayConfig {
    ForgewayConfig::from_toml_str(text).unwrap()
}

/// Answers each question from its queue and records what it was asked. A question with no
/// queued answer fails the test, which proves it was not expected to be asked.
#[derive(Default)]
struct Scripted {
    branches: VecDeque<String>,
    clouds: VecDeque<Option<CloudProvider>>,
    roots: VecDeque<Option<String>>,
    engines: VecDeque<IacEngineKind>,
    containers: VecDeque<ContainerAnswer>,
    confirms: VecDeque<Vec<usize>>,
    db_engines: VecDeque<String>,
    /// Asked: branch and cloud suggestions, root lists, engine suggestions, offered
    /// candidates.
    branch_suggested: Vec<Option<String>>,
    cloud_suggested: Vec<Option<CloudProvider>>,
    roots_offered: Vec<Vec<String>>,
    engine_suggested: Vec<Option<IacEngineKind>>,
    offered: Vec<Vec<Candidate>>,
}

impl Prompter for Scripted {
    fn name(&mut self, default: &str) -> anyhow::Result<String> {
        Ok(default.to_string())
    }
    /// Without a queued answer, accepts the suggestion, or `main`.
    fn default_branch(&mut self, suggested: Option<&str>) -> anyhow::Result<String> {
        self.branch_suggested.push(suggested.map(str::to_string));
        Ok(self
            .branches
            .pop_front()
            .unwrap_or_else(|| suggested.unwrap_or("main").to_string()))
    }
    fn cloud(&mut self, suggested: Option<CloudProvider>) -> anyhow::Result<Option<CloudProvider>> {
        self.cloud_suggested.push(suggested);
        Ok(self.clouds.pop_front().expect("unexpected cloud question"))
    }
    fn root_module(&mut self, roots: &[String]) -> anyhow::Result<Option<String>> {
        self.roots_offered.push(roots.to_vec());
        Ok(self.roots.pop_front().expect("unexpected root question"))
    }
    fn engine(
        &mut self,
        suggested: Option<IacEngineKind>,
        _evidence: &[fw_cli::detect::EngineEvidence],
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
        roots: [Some("infra".to_string())].into(),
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
        roots: [Some("infra".to_string())].into(),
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
        !repo.path().join("forgeway.toml").exists(),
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
        roots: [Some("infra".to_string())].into(),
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

/// Runs init with a terminal that declines every root module it offers, and returns them.
/// Any `forgeway.toml` from an earlier run is removed first.
fn roots_offered(root: &Path) -> Vec<String> {
    let mut p = Scripted {
        clouds: [None].into(),
        roots: [None].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let cfg = root.join("forgeway.toml");
    let _ = fs::remove_file(&cfg);
    init_with(root, InitFlags::default(), Some(&mut p)).unwrap();
    fs::remove_file(&cfg).unwrap();
    p.roots_offered.concat()
}

/// A module block calling `infra` from two directories down, as `examples/basic` would.
const CALLS_INFRA_FROM_TWO_DOWN: &str = "module \"shop\" {\n  source = \"../../infra\"\n}\n";

#[test]
fn directories_named_as_examples_fixtures_or_shared_modules_are_not_root_modules() {
    // Each excluded directory is caught by its segment alone: none sits below `test`.
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("examples/basic/main.tf", AWS_ROOT),
        ("example/main.tf", AWS_ROOT),
        ("fixtures/simple/main.tf", AWS_ROOT),
        ("test-fixtures/simple/main.tf", AWS_ROOT),
        ("testdata/basic/main.tf", AWS_ROOT),
        ("modules/db/main.tf", AWS_ROOT),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
    assert_eq!(roots_offered(repo.path()), vec!["infra".to_string()]);
}

#[test]
fn a_module_called_by_a_root_module_is_not_a_root_module() {
    let repo = tree(&[
        (
            "infra/main.tf",
            "module \"net\" {\n  source = \"../shared/network\"\n}\n",
        ),
        ("shared/network/main.tf", "resource \"aws_vpc\" \"x\" {}\n"),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
    assert!(out.contains("called by infra/main.tf"), "{out}");
}

#[test]
fn test_files_above_a_module_do_not_make_it_a_fixture() {
    let repo = tree(&[
        ("services/api/main_test.go", "package api\n"),
        ("services/api/deploy/plan.tftest.hcl", "run \"plan\" {}\n"),
        ("services/api/deploy/terraform/main.tf", AWS_ROOT),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(
        parse(&text).iac.dir,
        "services/api/deploy/terraform",
        "{out}"
    );
}

#[test]
fn examples_and_fixtures_calling_the_root_module_do_not_demote_it() {
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("examples/basic/main.tf", CALLS_INFRA_FROM_TWO_DOWN),
        ("fixtures/full/main.tf", CALLS_INFRA_FROM_TWO_DOWN),
        ("testdata/basic/main.tf", CALLS_INFRA_FROM_TWO_DOWN),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
}

#[test]
fn a_call_from_a_shared_module_demotes_the_module_it_calls() {
    let repo = tree(&[
        (
            "infra/main.tf",
            "module \"app\" {\n  source = \"../modules/app\"\n}\n",
        ),
        (
            "modules/app/main.tf",
            "module \"net\" {\n  source = \"../../lib/net\"\n}\n",
        ),
        ("lib/net/main.tf", "resource \"aws_vpc\" \"x\" {}\n"),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
    assert!(
        out.contains("lib/net  (module, called by modules/app/main.tf"),
        "{out}"
    );
}

/// Without a terminal init refuses, naming exactly `expected` as the root modules and
/// writing nothing; in one, it offers exactly `expected`.
fn assert_candidates(files: &[(&str, &str)], expected: &[&str]) {
    let repo = tree(files);
    let err = init_no_prompt(repo.path(), InitFlags::default())
        .unwrap_err()
        .to_string();
    let listed = format!(
        "{} root modules were found: {}.",
        expected.len(),
        expected.join(", ")
    );
    assert!(err.contains(&listed) && err.contains("--iac-dir"), "{err}");
    assert!(!repo.path().join("forgeway.toml").exists());
    assert_eq!(roots_offered(repo.path()), expected);
}

/// A module block calling `stacks/app` from three directories down.
const CALLS_STACK_FROM_THREE_DOWN: &str =
    "module \"app\" {\n  source = \"../../../stacks/app\"\n}\n";

#[test]
fn a_test_directory_calling_the_root_module_is_a_second_candidate() {
    assert_candidates(
        &[
            ("main.tf", AWS_ROOT),
            ("test/main.tf", "module \"shop\" {\n  source = \"..\"\n}\n"),
        ],
        &[".", "test"],
    );
}

#[test]
fn a_fixture_below_test_is_a_second_candidate_and_iac_dir_settles_it() {
    let files = [
        ("infra/main.tf", AWS_ROOT),
        ("test/fixture/main.tf", CALLS_INFRA_FROM_TWO_DOWN),
    ];
    assert_candidates(&files, &["infra", "test/fixture"]);
    let repo = tree(&files);
    let flags = InitFlags {
        iac_dir: Some("infra".to_string()),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra");
}

#[test]
fn environments_named_test_are_candidates_flat_or_nested() {
    assert_candidates(
        &[
            ("envs/prod/main.tf", AWS_ROOT),
            ("envs/test/main.tf", AWS_ROOT),
        ],
        &["envs/prod", "envs/test"],
    );
    assert_candidates(
        &[
            ("live/prod/us-east-1/main.tf", AWS_ROOT),
            ("live/test/us-east-1/main.tf", AWS_ROOT),
        ],
        &["live/prod/us-east-1", "live/test/us-east-1"],
    );
    let mut files = Vec::new();
    for env in ["dev", "test", "prod"] {
        for part in ["network", "app"] {
            files.push((format!("environments/{env}/{part}/main.tf"), AWS_ROOT));
        }
    }
    let files: Vec<(&str, &str)> = files.iter().map(|(p, b)| (p.as_str(), *b)).collect();
    assert_candidates(
        &files,
        &[
            "environments/dev/app",
            "environments/dev/network",
            "environments/prod/app",
            "environments/prod/network",
            "environments/test/app",
            "environments/test/network",
        ],
    );
}

#[test]
fn a_call_from_a_test_environment_alone_does_not_make_the_stack_the_root() {
    assert_candidates(
        &[
            ("environments/test/app/main.tf", CALLS_STACK_FROM_THREE_DOWN),
            ("stacks/app/main.tf", AWS_ROOT),
        ],
        &["environments/test/app", "stacks/app"],
    );
}

#[test]
fn a_stack_called_by_a_prod_environment_is_demoted_and_both_environments_are_candidates() {
    assert_candidates(
        &[
            ("envs/prod/app/main.tf", CALLS_STACK_FROM_THREE_DOWN),
            ("envs/test/app/main.tf", CALLS_STACK_FROM_THREE_DOWN),
            ("stacks/app/main.tf", AWS_ROOT),
        ],
        &["envs/prod/app", "envs/test/app"],
    );
}

#[test]
fn a_lone_root_module_and_its_engine_are_confirmed_in_a_terminal_and_recorded_without_one() {
    let files = [
        ("infra/main.tf", AWS_ROOT),
        ("infra/.opentofu-version", "1.8.0\n"),
    ];
    let repo = tree(&files);
    let mut p = Scripted {
        clouds: [None].into(),
        roots: [None].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, out) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(p.roots_offered, vec![vec!["infra".to_string()]]);
    assert!(!text.contains("[iac]"), "{text}");
    assert!(
        out.contains("no root module was chosen at the prompt"),
        "{out}"
    );
    assert!(p.engine_suggested.is_empty(), "no root, no engine question");

    let repo = tree(&files);
    let mut p = Scripted {
        clouds: [None].into(),
        roots: [Some("infra".to_string())].into(),
        engines: [IacEngineKind::Terraform].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(p.engine_suggested, vec![Some(IacEngineKind::OpenTofu)]);
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::Terraform));

    let repo = tree(&files);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    let cfg = parse(&text);
    assert_eq!(
        (cfg.iac.dir.as_str(), cfg.iac.engine),
        ("infra", Some(IacEngineKind::OpenTofu))
    );
    assert!(
        out.contains("Plans:           infra (the only root module found"),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|l| l.starts_with("  Engine:") && l.contains(".opentofu-version")),
        "{out}"
    );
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
    assert!(!repo.path().join("forgeway.toml").exists());

    let flags = InitFlags {
        iac_dir: Some("live/staging/".to_string()),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    assert_eq!(parse(&text).iac.dir, "live/staging");

    let repo = tree(&files);
    let mut p = Scripted {
        clouds: [None].into(),
        roots: [Some("live/prod".to_string())].into(),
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

/// A temporary directory holding `repo/` and, beside it, files outside the repository that
/// exist, so a path that escapes is refused for escaping and not for being missing.
fn repo_beside_outside(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
    let parent = tree(files);
    let repo = parent.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    (parent, repo)
}

#[cfg(unix)]
#[test]
fn iac_dir_must_be_a_directory_inside_the_root_once_symlinks_are_resolved() {
    let (parent, repo) = repo_beside_outside(&[
        ("repo/infra/main.tf", AWS_ROOT),
        ("repo/README.md", "hi"),
        ("outside/infra/main.tf", AWS_ROOT),
    ]);
    symlink("../outside/infra", repo.join("linked")).unwrap();
    symlink("infra", repo.join("alias")).unwrap();
    let outside_abs = parent.path().join("outside/infra");
    for (bad, why) in [
        ("../outside/infra", "relative path inside"),
        ("infra/../../outside/infra", "relative path inside"),
        (outside_abs.to_str().unwrap(), "relative path inside"),
        ("linked", "leads outside the repository through a symlink"),
        ("missing", "does not exist"),
        ("README.md", "is not a directory"),
        ("", "is empty"),
        ("  ", "is empty"),
    ] {
        let flags = InitFlags {
            iac_dir: Some(bad.to_string()),
            ..Default::default()
        };
        let err = init_no_prompt(&repo, flags).unwrap_err().to_string();
        assert!(
            err.contains("--iac-dir") && err.contains(why),
            "{bad}: {err}"
        );
        assert!(!repo.join("forgeway.toml").exists());
    }
    let flags = InitFlags {
        iac_dir: Some("alias/".to_string()),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(&repo, flags).unwrap();
    assert_eq!(
        parse(&text).iac.dir,
        "infra",
        "a link inside the root resolves to what it names"
    );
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
        ("tools/Dockerfile.migrate", "FROM scratch\n"),
    ]);
    let flags = InitFlags {
        compose_files: vec!["docker-compose.yml".to_string()],
        ..Default::default()
    };
    let (text, out) = init_no_prompt(repo.path(), flags).unwrap();
    assert!(
        out.contains("Found, not recorded: service migrate"),
        "a find the flags left out is reported: {out}"
    );
    assert!(
        !out.contains("Found, not recorded: service web"),
        "what the flags covered is not: {out}"
    );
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

#[cfg(unix)]
#[test]
fn pointed_paths_must_be_files_inside_the_root_once_symlinks_are_resolved() {
    let (parent, repo) = repo_beside_outside(&[
        ("repo/Dockerfile", "FROM scratch\n"),
        ("repo/bad.yml", "services: [\n"),
        ("outside/Dockerfile", "FROM scratch\n"),
        ("outside/compose.yaml", "services:\n  web:\n    image: a\n"),
        ("outside/web/Dockerfile", "FROM scratch\n"),
    ]);
    symlink("../outside/Dockerfile", repo.join("linked.Dockerfile")).unwrap();
    symlink("../outside/compose.yaml", repo.join("compose.yaml")).unwrap();
    symlink("../outside/web", repo.join("shared")).unwrap();
    let outside_abs = parent.path().join("outside/Dockerfile");
    for (dockerfile, compose, why) in [
        (Some("../outside/Dockerfile"), None, "relative path inside"),
        (outside_abs.to_str(), None, "relative path inside"),
        (
            Some("linked.Dockerfile"),
            None,
            "leads outside the repository",
        ),
        (
            Some("shared/Dockerfile"),
            None,
            "leads outside the repository",
        ),
        (None, Some("compose.yaml"), "leads outside the repository"),
        (Some("nope/Dockerfile"), None, "does not exist"),
        (Some(" "), None, "is empty"),
        (None, Some("bad.yml"), "is not valid YAML"),
    ] {
        let flags = InitFlags {
            dockerfiles: dockerfile.map(str::to_string).into_iter().collect(),
            compose_files: compose.map(str::to_string).into_iter().collect(),
            ..Default::default()
        };
        let err = init_no_prompt(&repo, flags).unwrap_err().to_string();
        assert!(err.contains(why), "{dockerfile:?} {compose:?}: {err}");
        assert!(!repo.join("forgeway.toml").exists());
    }

    // A compose service that builds through a symlinked directory records no Dockerfile.
    fs::write(
        repo.join("inside.yml"),
        "services:\n  web:\n    build: shared\n",
    )
    .unwrap();
    let flags = InitFlags {
        compose_files: vec!["inside.yml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(&repo, flags).unwrap();
    assert_eq!(parse(&text).app.services[0].dockerfile, None, "{text}");
}

#[cfg(unix)]
#[test]
fn forgeway_toml_is_written_whole_keeps_its_mode_on_force_and_leaves_no_temporary_file() {
    use std::os::unix::fs::PermissionsExt;
    let repo = tree(&[("README.md", "hi")]);
    let cfg = repo.path().join("forgeway.toml");
    let entries = || {
        let mut names: Vec<_> = fs::read_dir(repo.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let only_these = vec!["README.md".to_string(), "forgeway.toml".to_string()];

    let (text, _) = init_run(repo.path(), InitFlags::default(), false, None).unwrap();
    assert_eq!(fs::read_to_string(&cfg).unwrap(), text);
    assert_eq!(entries(), only_these);

    let err = init_run(repo.path(), InitFlags::default(), false, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("already exists"), "{err}");
    assert_eq!(fs::read_to_string(&cfg).unwrap(), text, "left as it was");
    assert_eq!(entries(), only_these);

    fs::write(&cfg, "old\n").unwrap();
    fs::set_permissions(&cfg, fs::Permissions::from_mode(0o444)).unwrap();
    init_run(repo.path(), InitFlags::default(), true, None).unwrap();
    let meta = fs::metadata(&cfg).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o444);
    assert_eq!(fs::read_to_string(&cfg).unwrap(), text);
    assert_eq!(entries(), only_these);
}

#[cfg(unix)]
#[test]
fn forgeway_toml_is_never_written_through_a_symlink_even_with_force() {
    let (parent, repo) =
        repo_beside_outside(&[("repo/README.md", "hi"), ("outside/theirs.toml", "keep\n")]);
    let cfg = repo.join("forgeway.toml");
    symlink("../outside/theirs.toml", &cfg).unwrap();
    for force in [false, true] {
        let err = init_run(&repo, InitFlags::default(), force, None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("is a symlink"), "force {force}: {err}");
    }
    assert_eq!(
        fs::read_to_string(parent.path().join("outside/theirs.toml")).unwrap(),
        "keep\n"
    );

    fs::remove_file(&cfg).unwrap();
    symlink("../outside/new.toml", &cfg).unwrap();
    for force in [false, true] {
        let err = init_run(&repo, InitFlags::default(), force, None)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("is a symlink"),
            "dangling, force {force}: {err}"
        );
    }
    assert!(!parent.path().join("outside/new.toml").exists());

    fs::remove_file(&cfg).unwrap();
    fs::write(&cfg, "old\n").unwrap();
    let err = init_run(&repo, InitFlags::default(), false, None)
        .unwrap_err()
        .to_string();
    assert!(err.contains("already exists"), "{err}");
    let (text, _) = init_run(&repo, InitFlags::default(), true, None).unwrap();
    assert!(
        text.contains("[project]"),
        "--force replaces a regular file"
    );
    let left: Vec<_> = fs::read_dir(&repo)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(left.len(), 2, "no temporary file is left: {left:?}");
}

#[cfg(unix)]
#[test]
fn a_file_given_twice_or_overridden_is_one_entry() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("api/Dockerfile", "FROM scratch\n"),
        (
            "compose.yaml",
            "services:\n  web:\n    build: .\n  db:\n    image: postgres:16\n",
        ),
        (
            "compose.override.yaml",
            "services:\n  web:\n    image: ghcr.io/acme/web:dev\n",
        ),
    ]);
    symlink("compose.yaml", repo.path().join("alias.yaml")).unwrap();
    let flags = InitFlags {
        compose_files: [
            "compose.yaml",
            "./compose.yaml",
            "alias.yaml",
            "compose.override.yaml",
        ]
        .map(String::from)
        .to_vec(),
        dockerfiles: ["api/Dockerfile", "api/../api/Dockerfile", "Dockerfile"]
            .map(String::from)
            .to_vec(),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<_> = app
        .services
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.dockerfile.as_deref(),
                s.image.as_deref(),
                s.compose_file.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        services,
        vec![
            (
                "web",
                Some("Dockerfile"),
                Some("ghcr.io/acme/web:dev"),
                Some("compose.yaml")
            ),
            ("api", Some("api/Dockerfile"), None, None),
        ]
    );
    let dbs: Vec<&str> = app.databases.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(dbs, vec!["db"]);
}

#[test]
fn compose_entries_the_reader_cannot_follow_are_named_not_misread() {
    let compose = "services:
  store:
    image: ${DB_IMAGE:-postgres:16}
  legacy:
    image: mysql/mysql-server:8.0
  inline:
    build:
      dockerfile_inline: FROM scratch
  child:
    extends:
      service: inline
  broken: nope
";
    let repo = tree(&[("compose.yaml", compose)]);
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, out) = init_no_prompt(repo.path(), flags.clone()).unwrap();
    let app = parse(&text).app;
    let dbs: Vec<(&str, &str)> = app
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.engine.as_str()))
        .collect();
    assert_eq!(dbs, vec![("store", "postgres"), ("legacy", "mysql")]);
    let services: Vec<(&str, Option<&str>)> = app
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.dockerfile.as_deref()))
        .collect();
    assert_eq!(services, vec![("inline", None), ("child", None)]);
    for expected in [
        "Note: `inline` builds from an inline Dockerfile (dockerfile_inline)",
        "Note: `child` extends `inline`; its image and build were not read",
        "Note: compose.yaml: service `broken` is not a mapping, so it is not recorded",
    ] {
        assert!(out.contains(expected), "missing `{expected}` in:\n{out}");
    }

    let repo = tree(&[("compose.yaml", "services:\n  \"\":\n    image: x\n")]);
    let err = init_no_prompt(repo.path(), flags).unwrap_err().to_string();
    assert!(
        err.contains("compose file `compose.yaml`") && err.contains("empty name"),
        "{err}"
    );
}

#[test]
fn a_compose_service_whose_dockerfile_cannot_be_recorded_says_why() {
    let compose = "services:
  missing:
    build: ./ctx
  up:
    build: ..
  out:
    build:
      context: .
      dockerfile: ../outside/Dockerfile
";
    let (_parent, repo) = repo_beside_outside(&[
        ("repo/compose.yaml", compose),
        ("outside/Dockerfile", "FROM scratch\n"),
        ("Dockerfile", "FROM scratch\n"),
    ]);
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, out) = init_no_prompt(&repo, flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<_> = app
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.dockerfile.as_deref()))
        .collect();
    assert_eq!(
        services,
        vec![("missing", None), ("up", None), ("out", None)]
    );
    for expected in [
        "Note: `missing` builds from ctx/Dockerfile, which does not exist, so no Dockerfile is recorded",
        "Note: `up` builds from ../Dockerfile, which is outside the repository, so no Dockerfile is recorded",
        "Note: `out` builds from ../outside/Dockerfile, which is outside the repository, so no Dockerfile is recorded",
    ] {
        assert!(out.contains(expected), "missing `{expected}` in:\n{out}");
    }
}

#[test]
fn a_service_without_an_image_is_never_a_database_by_its_name() {
    let repo = tree(&[(
        "compose.yaml",
        "services:\n  redis: {}\n  db: {}\n  postgres:\n    build: .\n  database:\n    image: registry.acme.dev/store:3\n",
    )]);
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<&str> = app.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(services, vec!["redis", "db", "postgres"]);
    let dbs: Vec<(&str, &str)> = app
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.engine.as_str()))
        .collect();
    assert_eq!(
        dbs,
        vec![("database", "unknown")],
        "an image and the name `database`"
    );
}

#[test]
fn a_service_only_an_override_defines_records_the_override_as_its_compose_file() {
    let repo = tree(&[
        ("compose.yaml", "services:\n  web:\n    image: acme/web:1\n"),
        (
            "compose.override.yaml",
            "services:\n  web:\n    image: acme/web:dev\n  cache:\n    image: redis:7\n  worker:\n    image: acme/worker:1\n",
        ),
    ]);
    let flags = InitFlags {
        compose_files: ["compose.yaml", "compose.override.yaml"]
            .map(String::from)
            .to_vec(),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<_> = app
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.compose_file.as_deref()))
        .collect();
    assert_eq!(
        services,
        vec![
            ("web", Some("compose.yaml")),
            ("worker", Some("compose.override.yaml"))
        ]
    );
    let dbs: Vec<_> = app
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.compose_file.as_deref()))
        .collect();
    assert_eq!(dbs, vec![("cache", Some("compose.override.yaml"))]);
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
fn typed_paths_are_checked_as_the_prompt_checks_them() {
    let repo = tree(&[
        ("Dockerfile", "FROM scratch\n"),
        ("docker-compose.yml", COMPOSE),
        (".github/workflows/ci.yml", "on: push\njobs: {}\n"),
        ("README.md", "hi"),
    ]);
    let paths = |v: &[&str]| v.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    assert!(read_typed_paths(repo.path(), &paths(&["Dockerfile", " docker-compose.yml"])).is_ok());
    for (bad, why) in [
        (".github/workflows/ci.yml", "has no `services` mapping"),
        ("README.md", "neither a Dockerfile"),
        ("missing/Dockerfile", "does not exist"),
        ("../Dockerfile", "relative path inside"),
    ] {
        let err = read_typed_paths(repo.path(), &paths(&["Dockerfile", bad])).unwrap_err();
        assert!(err.contains(bad) && err.contains(why), "{bad}: {err}");
    }

    let mut p = Scripted {
        clouds: [None].into(),
        containers: [ContainerAnswer::Paths(paths(&["README.md"]))].into(),
        ..Default::default()
    };
    let err = init_with(repo.path(), InitFlags::default(), Some(&mut p))
        .unwrap_err()
        .to_string();
    assert!(err.contains("neither a Dockerfile"), "{err}");
    assert!(!repo.path().join("forgeway.toml").exists());

    let mut p = Scripted {
        clouds: [None].into(),
        containers: [ContainerAnswer::Paths(Vec::new())].into(),
        ..Default::default()
    };
    let (text, out) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
    assert!(parse(&text).app.is_empty());
    assert!(p.offered.is_empty(), "nothing is offered");
    assert!(
        out.contains("Note: no paths were given, so no services or databases are recorded"),
        "{out}"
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
    assert!(!repo.path().join(".forgeway").exists());
}

#[test]
fn no_project_file_assumes_no_database_cloud_or_overrides() {
    let repo = tree(&[
        ("main.tf", "resource \"aws_s3_bucket\" \"b\" {}\n"),
        ("migrations/0001.sql", "create table t (id int);\n"),
        ("pgdata/PG_VERSION", "16\n"),
    ]);
    let engine = ForgewayEngine::open_or_default(repo.path()).unwrap();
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
fn default_branch_is_origins_or_left_unset() {
    let repo = tree(&[("README.md", "hi")]);
    git(repo.path(), &["init", "-q", "-b", "fix/login-bug"]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert!(
        !text.lines().any(|l| l.starts_with("default_branch")),
        "a lone local branch is not evidence: {text}"
    );
    assert_eq!(
        parse(&text).project.default_branch,
        "main",
        "unset reads as main"
    );
    assert!(
        out.contains("Default branch:  not set; Forgeway assumes main until it is set"),
        "{out}"
    );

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
    let (text, out) = init_no_prompt(&clone, InitFlags::default()).unwrap();
    assert_eq!(
        parse(&text).project.default_branch,
        "trunk",
        "origin/HEAD, not HEAD"
    );
    assert!(
        out.contains("Default branch:  trunk (origin's default branch"),
        "{out}"
    );

    fs::remove_file(clone.join("forgeway.toml")).unwrap();
    let mut p = Scripted {
        branches: ["release".to_string()].into(),
        clouds: [None].into(),
        containers: [ContainerAnswer::None].into(),
        ..Default::default()
    };
    let (text, _) = init_with(&clone, InitFlags::default(), Some(&mut p)).unwrap();
    assert_eq!(
        p.branch_suggested,
        vec![Some("trunk".to_string())],
        "preselected"
    );
    assert_eq!(
        parse(&text).project.default_branch,
        "release",
        "the answer wins"
    );
}

#[test]
fn names_are_trimmed_and_empty_values_and_a_missing_root_are_refused() {
    let repo = tree(&[("README.md", "hi")]);
    let flags = InitFlags {
        name: Some(" shop ".to_string()),
        default_branch: Some(" release/1 ".to_string()),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let cfg = parse(&text);
    assert_eq!(
        (
            cfg.project.name.as_str(),
            cfg.project.default_branch.as_str()
        ),
        ("shop", "release/1")
    );
    fs::remove_file(repo.path().join("forgeway.toml")).unwrap();

    for (flags, what) in [
        (
            InitFlags {
                name: Some("  ".to_string()),
                ..Default::default()
            },
            "--name",
        ),
        (
            InitFlags {
                default_branch: Some(String::new()),
                ..Default::default()
            },
            "--default-branch",
        ),
    ] {
        let err = init_no_prompt(repo.path(), flags).unwrap_err().to_string();
        assert!(err.contains(what) && err.contains("empty"), "{err}");
    }
    assert!(!repo.path().join("forgeway.toml").exists());

    let missing = repo.path().join("missing");
    let err = init_no_prompt(&missing, InitFlags::default())
        .unwrap_err()
        .to_string();
    assert!(err.contains("is not a directory"), "{err}");
    assert!(!missing.exists(), "the root is not created");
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

fn forgeway(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_forgeway"))
        .arg("--root")
        .arg(root)
        .args(args)
        .env("PATH", "")
        .output()
        .unwrap()
}

/// What `tofu show -json <planfile>` prints for a plan that creates one `terraform_data`.
const SAVED_PLAN: &str = r#"{
  "format_version": "1.2",
  "terraform_version": "1.8.0",
  "planned_values": {
    "root_module": {
      "resources": [
        {
          "address": "terraform_data.marker",
          "mode": "managed",
          "type": "terraform_data",
          "name": "marker",
          "provider_name": "terraform.io/builtin/terraform",
          "schema_version": 0,
          "values": { "input": "v1", "triggers_replace": null },
          "sensitive_values": {}
        }
      ]
    }
  },
  "resource_changes": [
    {
      "address": "terraform_data.marker",
      "mode": "managed",
      "type": "terraform_data",
      "name": "marker",
      "provider_name": "terraform.io/builtin/terraform",
      "change": {
        "actions": ["create"],
        "before": null,
        "after": { "input": "v1", "triggers_replace": null },
        "after_unknown": { "id": true, "output": true },
        "before_sensitive": false,
        "after_sensitive": {}
      }
    }
  ]
}
"#;

#[test]
fn binary_plan_from_a_saved_plan_succeeds_and_creates_no_state_directory() {
    // Decision 3: neither init nor plan creates `.forgeway/` state.
    let repo = tree(SAMPLE);
    let init = forgeway(repo.path(), &["--no-prompt", "init"]);
    assert!(init.status.success(), "{init:?}");
    let plan_path = repo.path().join("plan.json");
    fs::write(&plan_path, SAVED_PLAN).unwrap();

    let out = forgeway(
        repo.path(),
        &[
            "--no-prompt",
            "plan",
            "--from-json",
            plan_path.to_str().unwrap(),
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(
        stdout.contains("plan for deploy/terraform") && stdout.contains("terraform_data.marker"),
        "{stdout}"
    );
    assert!(!repo.path().join(".forgeway").exists());
}

#[test]
fn binary_rejects_shadow_as_an_init_mode() {
    // Decision 5: `shadow` is removed from the CLI.
    let repo = tree(&[]);
    let out = forgeway(repo.path(), &["--no-prompt", "init", "--mode", "shadow"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("ask, auto, propose"), "{stderr}");
    assert!(!repo.path().join("forgeway.toml").exists());
}

#[test]
fn binary_init_no_prompt_writes_the_file_and_reports_what_it_found() {
    let repo = tree(SAMPLE);
    let out = forgeway(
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
        "Plans:           deploy/terraform (the only root module found",
        "Approval mode:   propose",
        "Database:        postgres: postgres",
    ] {
        assert!(
            stdout.contains(expected),
            "missing `{expected}` in:\n{stdout}"
        );
    }
    let cfg = parse(&fs::read_to_string(repo.path().join("forgeway.toml")).unwrap());
    assert_eq!(cfg.project.name, "shop");
    assert_eq!(cfg.project.cloud, Some(CloudProvider::Aws));
    assert_eq!(cfg.iac.dir, "deploy/terraform");
    assert_eq!(cfg.approval.mode, ApprovalMode::Propose);
    assert_eq!(cfg.app.services.len(), 2);
    assert_eq!(cfg.app.databases.len(), 2);
    assert!(!repo.path().join(".forgeway").exists());

    let again = forgeway(repo.path(), &["--no-prompt", "init"]);
    assert!(
        !again.status.success(),
        "an existing file is not overwritten without --force"
    );
}

#[cfg(unix)]
#[test]
fn pointed_and_compose_paths_with_parent_segments_resolve_symlinks_first() {
    let (_parent, repo) = repo_beside_outside(&[
        ("outside/Dockerfile", "FROM scratch\n"),
        ("repo/Dockerfile", "FROM scratch\n"),
        ("repo/README.md", "hi\n"),
        ("repo/services/shared/Dockerfile", "FROM scratch\n"),
    ]);
    fs::create_dir_all(repo.parent().unwrap().join("outside/sub")).unwrap();
    fs::create_dir_all(repo.join("services/web")).unwrap();
    symlink("../outside/sub", repo.join("escape")).unwrap();
    symlink("nowhere", repo.join("dangling")).unwrap();
    symlink("services/web", repo.join("link")).unwrap();

    for (bad, why) in [
        ("escape/../Dockerfile", "outside the repository"),
        ("dangling/../Dockerfile", "does not exist"),
        ("README.md/../Dockerfile", "cannot be resolved"),
    ] {
        let flags = InitFlags {
            dockerfiles: vec![bad.to_string()],
            ..Default::default()
        };
        let err = init_no_prompt(&repo, flags).unwrap_err().to_string();
        assert!(err.contains(why), "{bad}: {err}");
        assert!(!repo.join("forgeway.toml").exists());
    }

    let flags = InitFlags {
        dockerfiles: vec!["link/../shared/Dockerfile".to_string()],
        ..Default::default()
    };
    let (text, _) = init_no_prompt(&repo, flags).unwrap();
    let app = parse(&text).app;
    assert_eq!(
        app.services[0].dockerfile.as_deref(),
        Some("services/shared/Dockerfile")
    );
    fs::remove_file(repo.join("forgeway.toml")).unwrap();

    fs::write(
        repo.join("compose.yaml"),
        "services:\n  escaped:\n    build:\n      context: escape\n      dockerfile: ../Dockerfile\n  valid:\n    build:\n      context: link\n      dockerfile: ../shared/Dockerfile\n",
    )
    .unwrap();
    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, out) = init_no_prompt(&repo, flags).unwrap();
    let app = parse(&text).app;
    assert_eq!(
        app.services
            .iter()
            .map(|s| (s.name.as_str(), s.dockerfile.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("escaped", None),
            ("valid", Some("services/shared/Dockerfile"))
        ]
    );
    assert!(
        out.contains("escape/../Dockerfile") && out.contains("outside the repository"),
        "{out}"
    );
}

#[test]
fn heredocs_string_braces_and_unquoted_module_labels_demote_called_modules() {
    let main_tf = "\
resource terraform_data bootstrap {
  input = \"{\"
}
resource \"aws_instance\" \"web\" {
  user_data = <<-EOT
    rm -rf /tmp/*
  EOT
}
locals {
  sep = \"{\"
}
module vpc {
  source = \"../shared/vpc\"
}
";
    let repo = tree(&[
        ("infra/main.tf", main_tf),
        ("shared/vpc/main.tf", "resource \"aws_vpc\" \"x\" {}\n"),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.dir, "infra", "{out}");
    assert!(out.contains("called by infra/main.tf"), "{out}");
}

#[test]
fn compose_override_env_variant_stands_on_its_own() {
    let repo = tree(&[
        ("compose.yaml", "services:\n  web:\n    image: acme/web:1\n"),
        (
            "compose.override.prod.yaml",
            "services:\n  web:\n    image: acme/web:prod\n  jobs:\n    image: acme/jobs:prod\n",
        ),
    ]);
    let (_, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert!(
        out.contains(
            "Found, not recorded: service web (compose.override.prod.yaml, acme/web:prod)"
        ),
        "compose.override.prod.yaml must stand on its own during scan: {out}"
    );
    assert!(
        out.contains("Found, not recorded: service web-2 (compose.yaml, acme/web:1)"),
        "compose.yaml must keep its own un-overridden service during scan: {out}"
    );
    fs::remove_file(repo.path().join("forgeway.toml")).unwrap();

    let flags = InitFlags {
        compose_files: ["compose.yaml", "compose.override.prod.yaml"]
            .map(String::from)
            .to_vec(),
        ..Default::default()
    };
    let (text, _) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    let services: Vec<_> = app
        .services
        .iter()
        .map(|s| {
            (
                s.name.as_str(),
                s.compose_file.as_deref(),
                s.image.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        services,
        vec![
            ("web", Some("compose.yaml"), Some("acme/web:1")),
            (
                "web-2",
                Some("compose.override.prod.yaml"),
                Some("acme/web:prod")
            ),
            (
                "jobs",
                Some("compose.override.prod.yaml"),
                Some("acme/jobs:prod")
            ),
        ]
    );
    fs::remove_file(repo.path().join("forgeway.toml")).unwrap();

    let flags = InitFlags {
        compose_files: vec!["compose.yaml".to_string()],
        ..Default::default()
    };
    let (text, out) = init_no_prompt(repo.path(), flags).unwrap();
    let app = parse(&text).app;
    assert_eq!(
        app.services[0].image.as_deref(),
        Some("acme/web:1"),
        "compose.override.prod.yaml must not override compose.yaml"
    );
    assert!(
        out.contains("Found, not recorded: service jobs (compose.override.prod.yaml"),
        "{out}"
    );
}

#[test]
fn broken_compose_override_marks_the_pair_unreadable_instead_of_using_base_alone() {
    for bad_override in [
        "services: [\n",
        "services:\n  web:\n    <<: not-a-mapping\n",
    ] {
        let repo = tree(&[
            ("compose.yaml", "services:\n  web:\n    image: acme/web:1\n"),
            ("compose.override.yaml", bad_override),
        ]);
        let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
        assert!(parse(&text).app.is_empty(), "{text}");
        assert!(
            !out.contains("Found, not recorded: service web"),
            "un-overridden compose.yaml service must not be listed: {out}"
        );
        assert!(
            out.contains("Note: compose.yaml: has the override compose.override.yaml"),
            "{out}"
        );

        fs::remove_file(repo.path().join("forgeway.toml")).unwrap();
        let mut p = Scripted {
            clouds: [None].into(),
            containers: [ContainerAnswer::Search].into(),
            ..Default::default()
        };
        let (text, out) = init_with(repo.path(), InitFlags::default(), Some(&mut p)).unwrap();
        assert!(
            p.offered.is_empty(),
            "un-overridden compose.yaml services must not be offered: {:?}",
            p.offered
        );
        assert!(parse(&text).app.is_empty(), "{text}");
        assert!(
            !out.contains("the search found no Dockerfiles or compose files"),
            "{out}"
        );
        assert!(
            out.contains("Note: compose.yaml: has the override compose.override.yaml"),
            "{out}"
        );
    }
}

#[test]
fn repo_with_only_files_past_max_depth_prints_truncation_instead_of_nothing_found() {
    let deep_dir: String = (1..=fw_cli::detect::MAX_DEPTH + 1)
        .map(|n| format!("d{n:02}"))
        .collect::<Vec<_>>()
        .join("/");
    let deep_tf = format!("{deep_dir}/main.tf");
    let repo = tree(&[(&deep_tf, AWS_ROOT)]);
    let (_, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert!(!out.contains("Found nothing to report"), "{out}");
    assert!(out.contains("the scan stopped after"), "{out}");
}

#[test]
fn engine_evidence_from_tofu_files_lockfiles_tool_versions_and_workflows() {
    // .tofu and .tofu.json
    for ext in ["main.tofu", "main.tofu.json"] {
        let body = if ext.ends_with(".json") {
            "{\"resource\":{\"terraform_data\":{\"x\":{}}}}\n"
        } else {
            "resource \"terraform_data\" \"x\" {}\n"
        };
        let repo = tree(&[(&format!("infra/{ext}"), body)]);
        let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
        assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::OpenTofu));
        assert!(out.contains(".tofu extension"), "{out}");
    }

    // Agreeing .terraform.lock.hcl with opposite registry in comments
    let tofu_lock = "# migrated from registry.terraform.io/hashicorp/aws\n\
                     /* registry.terraform.io/hashicorp/random */\n\
                     provider \"registry.opentofu.org/hashicorp/aws\" {\n  version = \"5.0.0\"\n}\n";
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("infra/.terraform.lock.hcl", tofu_lock),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::OpenTofu));
    assert!(
        out.contains("locks providers from registry.opentofu.org"),
        "{out}"
    );

    let tf_lock = "// previously registry.opentofu.org/hashicorp/aws\n\
                   provider \"registry.terraform.io/hashicorp/aws\" {\n  version = \"5.0.0\"\n}\n";
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("infra/.terraform.lock.hcl", tf_lock),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::Terraform));
    assert!(
        out.contains("locks providers from registry.terraform.io"),
        "{out}"
    );

    // Mixed .terraform.lock.hcl is a conflict, not silent default!
    let mixed_lock = "provider \"registry.opentofu.org/hashicorp/aws\" {}\n\
                      provider \"registry.terraform.io/hashicorp/random\" {}\n";
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        ("infra/.terraform.lock.hcl", mixed_lock),
    ]);
    let err = init_no_prompt(repo.path(), InitFlags::default())
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("registry.opentofu.org") && err.contains("registry.terraform.io"),
        "{err}"
    );
    assert!(!repo.path().join("forgeway.toml").exists());

    // .tool-versions ignoring `#` comments
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        (
            ".tool-versions",
            "# terraform 1.9.0\nnodejs 20.11.0\nopentofu 1.8.0 # replaces terraform\n",
        ),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::OpenTofu));
    assert!(
        out.contains(".tool-versions pins an OpenTofu version"),
        "{out}"
    );

    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        (
            ".tool-versions",
            "#opentofu 1.8.0\nterraform 1.9.0 # not opentofu\n",
        ),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::Terraform));
    assert!(
        out.contains(".tool-versions pins a Terraform version"),
        "{out}"
    );

    // GitHub Actions workflow ignoring YAML `#` comments
    let wf_tofu = "on: push\njobs:\n  plan:\n    steps:\n      # - uses: hashicorp/setup-terraform@v3\n      - uses: opentofu/setup-opentofu@v1 # was hashicorp/setup-terraform\n";
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        (".github/workflows/ci.yml", wf_tofu),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::OpenTofu));
    assert!(
        out.contains(".github/workflows/ci.yml installs OpenTofu"),
        "{out}"
    );

    let wf_tf = "on: push\njobs:\n  plan:\n    steps:\n      # uses: opentofu/setup-opentofu@v1\n      - uses: hashicorp/setup-terraform@v3\n";
    let repo = tree(&[
        ("infra/main.tf", AWS_ROOT),
        (".github/workflows/ci.yml", wf_tf),
    ]);
    let (text, out) = init_no_prompt(repo.path(), InitFlags::default()).unwrap();
    assert_eq!(parse(&text).iac.engine, Some(IacEngineKind::Terraform));
    assert!(
        out.contains(".github/workflows/ci.yml installs Terraform"),
        "{out}"
    );
}

#[test]
fn binary_json_init_emits_valid_json_matching_written_forgeway_toml() {
    let repo = tree(SAMPLE);
    let out = forgeway(
        repo.path(),
        &[
            "--json",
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
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON on stdout");
    let cfg = parse(&fs::read_to_string(repo.path().join("forgeway.toml")).unwrap());
    assert_eq!(json["project"], cfg.project.name);
    assert_eq!(json["default_branch"], cfg.project.default_branch);
    assert_eq!(json["cloud"], "aws");
    assert_eq!(json["iac"]["dir"], cfg.iac.dir);
    assert_eq!(json["iac"]["engine"], cfg.iac.engine.unwrap().config_name());
    assert_eq!(json["mode"], "propose");
    assert_eq!(
        json["app"]["services"].as_array().unwrap().len(),
        cfg.app.services.len()
    );
    assert_eq!(
        json["app"]["databases"].as_array().unwrap().len(),
        cfg.app.databases.len()
    );
}
