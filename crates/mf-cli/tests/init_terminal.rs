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
        "services:\n  web:\n    build: .\n  db:\n    image: postgres:16\n",
    );
    write("Dockerfile", "FROM scratch\n");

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
    answer("Default branch", &[ENTER]);
    // AWS is preselected from infra/main.tf; Enter confirms it.
    answer("Which cloud", &[ENTER]);
    answer("Which engine", &[DOWN, ENTER]);
    answer("Dockerfiles and compose files", &[DOWN, ENTER]);
    // All found entries are preselected; the first (service web) is unticked.
    answer("Record these", &[" ", ENTER]);
    answer("Approval mode", &[DOWN, ENTER]);
    p.expect("Wrote").expect("init finishes");
    p.expect(expectrl::Eof).ok();

    let cfg = MakefastConfig::from_toml_str(
        &fs::read_to_string(repo.path().join("makefast.toml")).unwrap(),
    )
    .unwrap();
    assert_eq!(cfg.project.name, "shop");
    assert_eq!(cfg.project.cloud, Some(CloudProvider::Aws));
    assert_eq!(cfg.iac.engine, Some(IacEngineKind::Terraform));
    assert_eq!(cfg.iac.dir, "infra");
    assert_eq!(cfg.approval.mode, ApprovalMode::Auto);
    assert!(cfg.app.services.is_empty(), "{:?}", cfg.app.services);
    assert_eq!(cfg.app.databases.len(), 1);
    assert_eq!(cfg.app.databases[0].engine, "postgres");
    assert!(!repo.path().join(".makefast").exists());
}
