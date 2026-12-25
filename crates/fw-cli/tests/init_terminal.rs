//! `forgeway init` in a pseudo-terminal: the questions are asked, preselected from the
//! evidence, and only the answers are recorded. The rules behind each question are proved
//! in `init_cli.rs`; this proves the binary wires them to a real terminal.
#![cfg(unix)]

use std::fs;
use std::process::Command;
use std::time::Duration;

use expectrl::{Expect, Session};
use fw_protocol::{ApprovalMode, CloudProvider, ForgewayConfig, IacEngineKind};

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

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_forgeway"));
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

    let cfg = ForgewayConfig::from_toml_str(
        &fs::read_to_string(repo.path().join("forgeway.toml")).unwrap(),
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
    assert!(!repo.path().join(".forgeway").exists());
}

#[test]
fn terminal_json_init_never_prompts_and_emits_matching_json() {
    let repo = tempfile::tempdir().unwrap();
    let write = |path: &str, body: &str| {
        let path = repo.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    write("infra/main.tf", "provider \"aws\" {}\n");
    write(
        "docker-compose.yml",
        "services:\n  web:\n    build: .\n  postgres:\n    image: postgres:16-alpine\n",
    );
    write("Dockerfile", "FROM scratch\n");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_forgeway"));
    cmd.arg("--root")
        .arg(repo.path())
        .args([
            "--json",
            "init",
            "--name",
            "shop",
            "--cloud",
            "aws",
            "--default-branch",
            "main",
            "--compose-file",
            "docker-compose.yml",
        ])
        .env("TERM", "xterm");
    let mut p = Session::spawn(cmd).expect("spawn in a pseudo-terminal");
    p.set_expect_timeout(Some(Duration::from_secs(15)));

    let captured = p
        .expect(expectrl::Regex(r"(?s)\A.*\n\}\r?\n"))
        .expect("exits with JSON output without prompting");
    p.expect(expectrl::Eof).ok();
    let output = String::from_utf8_lossy(captured.get(0).unwrap());
    assert!(!output.contains("Project name:"), "{output}");
    assert!(!output.contains("Which cloud"), "{output}");

    let json: serde_json::Value = serde_json::from_str(&output)
        .unwrap_or_else(|e| panic!("expected pure JSON on PTY stdout ({e}):\n{output}"));
    let cfg = ForgewayConfig::from_toml_str(
        &fs::read_to_string(repo.path().join("forgeway.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(json["project"], cfg.project.name);
    assert_eq!(json["default_branch"], cfg.project.default_branch);
    assert_eq!(json["cloud"], "aws");
    assert_eq!(json["iac"]["dir"], cfg.iac.dir);
    assert_eq!(json["iac"]["engine"], cfg.iac.engine.unwrap().config_name());
    assert_eq!(json["mode"], "ask");
    assert_eq!(
        json["app"]["services"].as_array().unwrap().len(),
        cfg.app.services.len()
    );
    assert_eq!(
        json["app"]["databases"].as_array().unwrap().len(),
        cfg.app.databases.len()
    );
}
