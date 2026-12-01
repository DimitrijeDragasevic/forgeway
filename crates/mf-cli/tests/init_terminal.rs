//! `makefast init` in a pseudo-terminal: the questions are asked, preselected from the
//! evidence, and only the answers are recorded. The rules behind each question are proved
//! in `init_cli.rs`; this proves the binary wires them to a real terminal.
#![cfg(unix)]

use std::fs;
use std::process::Command;
use std::time::Duration;

use expectrl::{Expect, Session};
use mf_protocol::{ApprovalMode, CloudProvider, IacEngineKind, MakefastConfig};

const ENTER: &str = "\r";
const DOWN: &str = "\x1b[B";

const BACKSPACE: &str = "\x7f";

#[test]
fn terminal_init_asks_preselects_and_records_the_answers() {
    let repo = tempfile::tempdir().unwrap();
    let write = |path: &str, body: &str| {
        let path = repo.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    write("infra/main.tf", "provider \"aws\" {}\n");
    write(
        "docker-compose.yml",
        "services:\n  web:\n    build: .\n  db:\n    image: registry.acme.dev/store:3\n",
    );
    write("Dockerfile", "FROM scratch\n");
    write(".github/workflows/ci.yml", "on: push\njobs: {}\n");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makefast"));
    cmd.arg("--root")
        .arg(repo.path())
        .arg("init")
        .env("TERM", "xterm");
    let mut p = Session::spawn(cmd).expect("spawn in a pseudo-terminal");
    p.set_expect_timeout(Some(Duration::from_secs(30)));

    let mut answer = |question: &str, keys: &[&str]| {
        p.expect(question)
            .unwrap_or_else(|e| panic!("waiting for `{question}`: {e}"));
        // Let the prompt finish drawing before keys arrive.
        std::thread::sleep(Duration::from_millis(150));
        for k in keys {
            p.send(k).unwrap();
        }
    };
    answer("Project name", &["shop", ENTER]);
    // No git repository, so nothing is preselected and an answer is required.
    answer("Default branch", &["main", ENTER]);
    // AWS is preselected from infra/main.tf; Enter confirms it.
    answer("Which cloud", &[ENTER]);
    // The lone root module is preselected; Enter confirms it.
    answer("Which root module", &[ENTER]);
    answer("Which engine", &[DOWN, ENTER]);
    answer("Dockerfiles and compose files", &[ENTER]);
    let bad = ".github/workflows/ci.yml";
    answer("Paths, relative", &[bad, ENTER]);
    // The answer is checked as init will read it, and asked again.
    let erase: Vec<&str> = vec![BACKSPACE; bad.len()];
    answer("has no `services` mapping", &erase);
    answer("", &["docker-compose.yml", ENTER]);
    // Both entries are preselected; Enter confirms them.
    answer("Record these", &[ENTER]);
    // `db` runs an image that names no engine; the second option is mysql.
    answer("Which database engine does `db`", &[DOWN, ENTER]);
    answer("Approval mode", &[DOWN, ENTER]);
    p.expect("Wrote").expect("init finishes");
    p.expect(expectrl::Eof).ok();

    let cfg = MakefastConfig::from_toml_str(
        &fs::read_to_string(repo.path().join("makefast.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(cfg.project.name, "shop");
    assert_eq!(cfg.project.default_branch, "main");
    assert_eq!(cfg.project.cloud, Some(CloudProvider::Aws));
    assert_eq!(cfg.iac.engine, Some(IacEngineKind::Terraform));
    assert_eq!(cfg.iac.dir, "infra");
    assert_eq!(cfg.approval.mode, ApprovalMode::Auto);
    let services: Vec<(&str, Option<&str>)> = cfg
        .app
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.dockerfile.as_deref()))
        .collect();
    assert_eq!(services, vec![("web", Some("Dockerfile"))]);
    let dbs: Vec<(&str, &str)> = cfg
        .app
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.engine.as_str()))
        .collect();
    assert_eq!(dbs, vec![("db", "mysql")]);
    assert!(!repo.path().join(".makefast").exists());
}
