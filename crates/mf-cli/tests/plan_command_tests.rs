//! `makefast plan` end to end: the binary is run as a user would run it.
//!
//! Tests marked "real engine" run OpenTofu and Terraform from `MAKEFAST_TEST_TOFU` and
//! `MAKEFAST_TEST_TERRAFORM`; without them they skip, unless `MAKEFAST_REQUIRE_ENGINES=1`
//! (set in CI), which makes a missing engine a failure. The others use a stand-in engine
//! script, because what they prove happens before an engine would do any work.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use tempfile::TempDir;

const ENGINES: [(&str, &str); 2] = [
    ("tofu", "MAKEFAST_TEST_TOFU"),
    ("terraform", "MAKEFAST_TEST_TERRAFORM"),
];

fn engines() -> Vec<(&'static str, PathBuf)> {
    ENGINES
        .iter()
        .filter_map(|(name, var)| match std::env::var_os(var) {
            Some(p) if !p.is_empty() => Some((*name, PathBuf::from(p))),
            _ => {
                assert!(
                    std::env::var("MAKEFAST_REQUIRE_ENGINES").as_deref() != Ok("1"),
                    "MAKEFAST_REQUIRE_ENGINES=1 but {var} is not set"
                );
                eprintln!("skipping {name}: set {var} to the path of its binary");
                None
            }
        })
        .collect()
}

/// `makefast` with no inherited engine settings that would change what these tests see.
fn makefast(cwd: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_makefast"));
    cmd.current_dir(cwd)
        .env_remove("TF_CLI_ARGS")
        .env_remove("TF_CLI_ARGS_plan")
        .env_remove("TF_CLI_ARGS_init")
        .env_remove("TF_WORKSPACE")
        .env("CHECKPOINT_DISABLE", "1");
    cmd
}

fn text(out: &Output) -> String {
    format!(
        "status {:?}\n--- stdout\n{}--- stderr\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[cfg(unix)]
fn stand_in_engine(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    write(path, script);
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A state backend that serves no state and records each request's `Authorization`
/// header. The engine reads state over HTTP during `init` and `plan`.
struct StateServer {
    url: String,
    authorizations: Arc<Mutex<Vec<Option<String>>>>,
}

impl StateServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/state", listener.local_addr().unwrap());
        let authorizations = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&authorizations);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut auth = None;
                let mut body_len = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                    let (name, value) = header.split_once(':').unwrap_or((&header, ""));
                    match name.to_ascii_lowercase().as_str() {
                        "authorization" => auth = Some(value.trim().to_string()),
                        "content-length" => body_len = value.trim().parse().unwrap_or(0),
                        _ => {}
                    }
                }
                let mut body = vec![0; body_len];
                let _ = reader.read_exact(&mut body);
                seen.lock().unwrap().push(auth);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        Self {
            url,
            authorizations,
        }
    }
}

/// Real engine. The engine must get the user's credentials (here the HTTP backend's
/// password, which the old allowlist dropped) and must not get `TF_CLI_ARGS_plan`, which
/// would turn this plan into a destroy plan.
#[test]
fn engine_gets_backend_credentials_but_not_cli_args_variables() {
    for (engine, bin) in engines() {
        let server = StateServer::start();
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        write(
            &repo.join("main.tf"),
            &format!(
                "terraform {{\n  backend \"http\" {{\n    address = \"{}\"\n  }}\n}}\n\
                 resource \"terraform_data\" \"a\" {{\n  input = \"hello\"\n}}\n",
                server.url
            ),
        );
        let out = makefast(repo)
            .args(["plan", "--no-prompt", "--engine", engine, "--iac-binary"])
            .arg(&bin)
            .env("TF_HTTP_USERNAME", "makefast")
            .env("TF_HTTP_PASSWORD", "backend-password")
            .env("TF_CLI_ARGS_plan", "-destroy")
            .output()
            .unwrap();
        let shown = text(&out);
        assert!(out.status.success(), "{engine}: {shown}");
        assert!(shown.contains("+ terraform_data.a"), "{engine}: {shown}");
        assert!(
            shown.contains("Plan: 1 to create, 0 to update, 0 to replace, 0 to delete."),
            "{engine}: {shown}"
        );

        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("makefast:backend-password")
        );
        let seen = server.authorizations.lock().unwrap().clone();
        assert!(!seen.is_empty(), "{engine}: the backend was never read");
        assert!(
            seen.iter()
                .all(|auth| auth.as_deref() == Some(expected.as_str())),
            "{engine}: {seen:?}"
        );
    }
}

/// Real engine. `[iac].var_files` and `binary` are relative to `makefast.toml`; `--var-file`
/// and `--iac-binary` are relative to the current directory; flag files come last, so their
/// values win; a variable that no file sets makes the plan fail.
#[cfg(unix)]
#[test]
fn var_files_from_config_and_flags_reach_the_plan_in_order() {
    for (engine, bin) in engines() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let cwd = tmp.path().join("elsewhere");
        fs::create_dir_all(&cwd).unwrap();
        write(
            &repo.join("infra/main.tf"),
            "variable \"stage\" {}\nvariable \"region\" {}\n\
             resource \"terraform_data\" \"where\" {\n  input = \"${var.stage}/${var.region}\"\n}\n",
        );
        write(
            &repo.join("vars/common.tfvars"),
            "stage = \"dev\"\nregion = \"eu\"\n",
        );
        write(&cwd.join("prod.tfvars"), "stage = \"prod\"\n");
        std::os::unix::fs::symlink(&bin, cwd.join("engine")).unwrap();
        write(
            &repo.join("makefast.toml"),
            &format!(
                "[project]\nname = \"vars\"\n\n[iac]\nengine = \"{}\"\ndir = \"infra\"\n\
                 var_files = [\"vars/common.tfvars\"]\n",
                if engine == "tofu" {
                    "opentofu"
                } else {
                    "terraform"
                }
            ),
        );

        let out = makefast(&cwd)
            .args(["--root", "../repo", "plan", "--no-prompt", "--json"])
            .args(["--iac-binary", "engine", "--var-file", "prod.tfvars"])
            .output()
            .unwrap();
        let shown = text(&out);
        assert!(out.status.success(), "{engine}: {shown}");
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(json["dir"], "infra", "{engine}");
        let attributes = json["plan"]["resources"][0]["attributes"]
            .as_array()
            .unwrap();
        let input = attributes.iter().find(|a| a["path"] == "input");
        assert_eq!(input.unwrap()["after"], "\"prod/eu\"", "{engine}: {shown}");

        // Without the config's file, `region` has no value and no plan can be made.
        write(
            &repo.join("makefast.toml"),
            "[project]\nname = \"vars\"\n\n[iac]\ndir = \"infra\"\n",
        );
        let out = makefast(&cwd)
            .args([
                "--root",
                "../repo",
                "plan",
                "--no-prompt",
                "--engine",
                engine,
            ])
            .args(["--iac-binary", "engine", "--var-file", "prod.tfvars"])
            .output()
            .unwrap();
        let shown = text(&out);
        assert!(!out.status.success(), "{engine}: {shown}");
        assert!(shown.contains("region"), "{engine}: {shown}");
    }
}

/// True while a process with this pid exists.
#[cfg(unix)]
fn process_exists(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

/// Waits up to `seconds` for `check` to hold.
fn eventually(seconds: u64, check: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    while std::time::Instant::now() < deadline {
        if check() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    check()
}

/// A stand-in `tofu` that records each command line in `trace` and succeeds with an empty
/// plan, except that `hang_in` (`version`, `init` or `plan`) forks a `sleep`, records its
/// pid in `child.pid` and the `-out` path in `plan.path` next to `trace`, then waits for
/// it. With a `make-lock` file next to `trace`, `init` writes `.terraform.lock.hcl`.
#[cfg(unix)]
fn recording_engine(path: &Path, trace: &Path, hang_in: &str) {
    let dir = trace.parent().unwrap().display();
    stand_in_engine(
        path,
        &format!(
            r#"#!/bin/sh
echo "$*" >> "{trace}"
if [ "$1" = "{hang_in}" ]; then
  for arg in "$@"; do
    case "$arg" in -out=*) echo "${{arg#-out=}}" > "{dir}/plan.path" ;; esac
  done
  sleep 30 &
  echo $! > "{dir}/child.pid"
  wait
  exit 1
fi
case "$1" in
  version) echo "OpenTofu v1.13.11" ;;
  init) if [ -f "{dir}/make-lock" ]; then : > .terraform.lock.hcl; fi ;;
  show) echo '{{"format_version":"1.2","resource_changes":[]}}' ;;
esac
"#,
            trace = trace.display()
        ),
    );
}

/// The time limit from `--timeout` overrides `[iac].timeout`, `[iac].timeout` applies
/// without the flag, and a command past the limit is stopped with everything it started
/// (the stand-in forks a child rather than `exec`, so stopping the shell alone would
/// leave it). The error says how to raise the limit.
#[cfg(unix)]
#[test]
fn timeout_stops_an_engine_command_and_its_children() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let trace = tmp.path().join("trace.log");
    recording_engine(&repo.join("bin/tofu"), &trace, "version");
    let config = |timeout: &str| {
        write(
            &repo.join("makefast.toml"),
            &format!(
                "[project]\nname = \"slow\"\n\n[iac]\nengine = \"opentofu\"\n\
                 timeout = \"{timeout}\"\n"
            ),
        );
    };
    let child_gone = || {
        let pid = fs::read_to_string(tmp.path().join("child.pid")).unwrap();
        eventually(5, || !process_exists(pid.trim()))
    };

    for (config_timeout, flag) in [("1h", Some("5s")), ("5s", None)] {
        config(config_timeout);
        let mut cmd = makefast(&repo);
        cmd.args(["plan", "--no-prompt", "--iac-binary", "bin/tofu"]);
        if let Some(flag) = flag {
            cmd.args(["--timeout", flag]);
        }
        let started = std::time::Instant::now();
        let out = cmd.output().unwrap();
        let shown = text(&out);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "{shown}"
        );
        assert!(!out.status.success(), "{shown}");
        assert!(shown.contains("time limit 5s per command"), "{shown}");
        assert!(
            shown.contains(
                "`tofu version` did not finish within 5s and was stopped. Raise the limit with \
                 `--timeout` or `timeout` under [iac] in makefast.toml"
            ),
            "{shown}"
        );
        assert!(child_gone(), "the engine's child still runs: {shown}");
    }

    let out = makefast(&repo)
        .args([
            "plan",
            "--no-prompt",
            "--iac-binary",
            "bin/tofu",
            "--timeout",
            "30",
        ])
        .output()
        .unwrap();
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains("add a unit: s, m or h"), "{shown}");
}

/// Runs `makefast plan` with an engine that hangs in `hang_in`, sends `signal` once the
/// engine's child has started, and returns the output, the child's pid and the plan file
/// path (when `plan` was reached).
#[cfg(unix)]
fn interrupt_plan(hang_in: &str, signal: &str) -> (Output, String, Option<PathBuf>) {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    let trace = tmp.path().join("trace.log");
    recording_engine(&repo.join("bin/tofu"), &trace, hang_in);
    let child = makefast(&repo)
        .args(["plan", "--no-prompt", "--engine", "opentofu"])
        .args(["--iac-binary", "bin/tofu"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid_file = tmp.path().join("child.pid");
    assert!(
        eventually(20, || pid_file.exists()),
        "the engine never reached `{hang_in}`"
    );
    let engine_child = fs::read_to_string(&pid_file).unwrap().trim().to_string();
    let plan_file = fs::read_to_string(tmp.path().join("plan.path"))
        .ok()
        .map(|p| PathBuf::from(p.trim()));

    let sent = Command::new("kill")
        .args([format!("-{signal}"), child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    (child.wait_with_output().unwrap(), engine_child, plan_file)
}

/// SIGHUP, SIGINT, SIGQUIT and SIGTERM during the engine's `plan` stop the engine and what
/// it started, delete the plan file and its directory, and exit with 128 + the signal.
#[cfg(unix)]
#[test]
fn a_signal_during_the_plan_stops_the_engine_and_deletes_the_plan_file() {
    for (signal, code) in [("HUP", 129), ("INT", 130), ("QUIT", 131), ("TERM", 143)] {
        let (out, engine_child, plan_file) = interrupt_plan("plan", signal);
        let plan_file = plan_file.expect("the plan file path");
        let shown = text(&out);
        assert_eq!(out.status.code(), Some(code), "{signal}: {shown}");
        assert!(
            shown.contains("Interrupted: the engine was stopped and the plan file deleted"),
            "{shown}"
        );
        assert!(!plan_file.exists(), "{signal}: the plan file is left");
        assert!(
            !plan_file.parent().unwrap().exists(),
            "{signal}: the plan directory is left"
        );
        assert!(
            eventually(5, || !process_exists(&engine_child)),
            "{signal}: the engine's child still runs"
        );
    }
}

/// Stopped during `init`, before there is a plan file, the message does not claim one
/// was deleted.
#[cfg(unix)]
#[test]
fn a_signal_before_the_plan_says_no_plan_file_was_made() {
    let (out, engine_child, plan_file) = interrupt_plan("init", "INT");
    let shown = text(&out);
    assert_eq!(out.status.code(), Some(130), "{shown}");
    assert!(plan_file.is_none());
    assert!(
        shown.contains("Interrupted: the engine was stopped before it made a plan file"),
        "{shown}"
    );
    assert!(!shown.contains("plan file deleted"), "{shown}");
    assert!(
        eventually(5, || !process_exists(&engine_child)),
        "the engine's child still runs"
    );
}

/// `[iac].backend_config` (files relative to `makefast.toml`) and `--backend-config` (files
/// relative to the current directory) reach `init` only, in that order, with `key=value`
/// settings passed as they are; a missing file stops the plan before the engine runs.
/// Files are passed relative to the module directory. The lock-file note is printed only
/// when `init` created one.
#[cfg(unix)]
#[test]
fn backend_config_from_config_and_flags_reaches_init_in_order() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    let cwd = tmp.path().join("elsewhere");
    let trace = tmp.path().join("trace.log");
    recording_engine(&repo.join("bin/tofu"), &trace, "none");
    write(&repo.join("backend.hcl"), "bucket = \"b\"\n");
    write(&cwd.join("flag.hcl"), "key = \"k\"\n");
    write(
        &repo.join("makefast.toml"),
        "[project]\nname = \"b\"\n\n[iac]\nengine = \"opentofu\"\n\
         backend_config = [\"backend.hcl\", \"region=eu\"]\n",
    );
    let run = |flag_file: &str| {
        makefast(&cwd)
            .args(["--root", "../repo", "plan", "--no-prompt"])
            .args(["--iac-binary", "../repo/bin/tofu"])
            .args(["--backend-config", flag_file, "--backend-config", "a=b=c"])
            .output()
            .unwrap()
    };

    let lock_note = "tofu init created .terraform.lock.hcl in .; commit it";
    fs::write(tmp.path().join("make-lock"), "").unwrap();
    let out = run("flag.hcl");
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(shown.contains(lock_note), "{shown}");
    let commands = fs::read_to_string(&trace).unwrap();
    let init = commands.lines().find(|l| l.starts_with("init")).unwrap();
    assert!(
        init.starts_with("init -input=false -no-color -backend-config="),
        "{init}"
    );
    // Files are passed relative to the module directory (here the repository); compare
    // them after resolving symlinks and `..`.
    let backend: Vec<String> = init
        .split(' ')
        .filter_map(|a| a.strip_prefix("-backend-config="))
        .map(|v| match v.contains('=') {
            true => v.to_string(),
            false => {
                assert!(Path::new(v).is_relative(), "{init}");
                fs::canonicalize(repo.join(v))
                    .unwrap()
                    .display()
                    .to_string()
            }
        })
        .collect();
    let real = |p: PathBuf| fs::canonicalize(p).unwrap().display().to_string();
    assert_eq!(
        backend,
        [
            real(repo.join("backend.hcl")),
            "region=eu".to_string(),
            real(cwd.join("flag.hcl")),
            "a=b=c".to_string(),
        ],
        "{init}"
    );
    assert!(
        commands
            .lines()
            .filter(|l| !l.starts_with("init"))
            .all(|l| !l.contains("backend")),
        "{commands}"
    );

    // A second run finds the lock file there already, so says nothing about it.
    fs::remove_file(&trace).unwrap();
    let out = run("flag.hcl");
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(!shown.contains(".terraform.lock.hcl"), "{shown}");

    fs::remove_file(&trace).unwrap();
    let out = run("missing.hcl");
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(
        shown.contains("backend config file `missing.hcl` is not a file"),
        "{shown}"
    );
    assert!(!trace.exists(), "no engine may run: {shown}");
}

/// A backend `init` refuses: the error names the command it ran with each backend setting
/// shown as `(hidden)`, so a password given with `--backend-config` is never printed, in
/// text or with `--json`. Runs each real engine found.
#[test]
fn backend_settings_are_hidden_in_engine_errors() {
    const PASSWORD: &str = "BACKEND-PASSWORD-7731";
    for (name, bin) in engines() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        write(
            &repo.join("main.tf"),
            "terraform {\n  backend \"http\" {}\n}\n",
        );
        for json in [false, true] {
            let mut cmd = makefast(&repo);
            if json {
                cmd.arg("--json");
            }
            let out = cmd
                .args(["plan", "--no-prompt", "--engine", name])
                .arg("--iac-binary")
                .arg(&bin)
                .args(["--backend-config", "address=http://127.0.0.1:9/state"])
                .args(["--backend-config", "retry_max=0"])
                .args(["--backend-config", "no_such_setting=1"])
                .args(["--backend-config", &format!("password={PASSWORD}")])
                .output()
                .unwrap();
            let shown = text(&out);
            assert!(!out.status.success(), "{name}: {shown}");
            assert!(
                shown.contains("-backend-config=(hidden) -backend-config=(hidden)"),
                "{name}: {shown}"
            );
            assert!(!shown.contains(PASSWORD), "{name} json={json}: {shown}");
            assert!(!shown.contains("127.0.0.1"), "{name} json={json}: {shown}");
        }
    }
}

/// A module directory outside the repository is refused before any engine runs, whether
/// it comes from `--dir` or `[iac].dir`, and with `--from-json` as well as without.
#[cfg(unix)]
#[test]
fn module_dir_outside_the_repository_is_refused() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(tmp.path().join("outside")).unwrap();
    let trace = tmp.path().join("ran");
    stand_in_engine(
        &repo.join("bin/tofu"),
        &format!("#!/bin/sh\ntouch {}\n", trace.display()),
    );
    let saved = tmp.path().join("plan.json");
    write(
        &saved,
        "{\"format_version\":\"1.2\",\"resource_changes\":[]}",
    );
    for from_json in [false, true] {
        for (config, flag) in [("", Some("../outside")), ("dir = \"../outside\"\n", None)] {
            write(
                &repo.join("makefast.toml"),
                &format!("[project]\nname = \"x\"\n\n[iac]\n{config}"),
            );
            let mut cmd = makefast(&repo);
            cmd.args(["plan", "--no-prompt", "--iac-binary", "bin/tofu"]);
            if let Some(dir) = flag {
                cmd.args(["--dir", dir]);
            }
            if from_json {
                cmd.arg("--from-json").arg(&saved);
            }
            let out = cmd.output().unwrap();
            let shown = text(&out);
            assert!(!out.status.success(), "{shown}");
            assert!(shown.contains("outside the repository"), "{shown}");
            assert!(!trace.exists(), "no engine may run: {shown}");
        }
    }
}

/// With `--from-json`, the directory that names the plan (and its pull request comment) is
/// normalised as for an engine run, so `infra/./` and `infra` are the same plan.
#[cfg(unix)]
#[test]
fn saved_plan_directory_is_normalised() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    fs::create_dir_all(repo.join("infra")).unwrap();
    let saved = repo.join("plan.json");
    write(
        &saved,
        "{\"format_version\":\"1.2\",\"resource_changes\":[]}",
    );
    let out = makefast(repo)
        .args(["plan", "--no-prompt", "--json", "--dir", "infra/./"])
        .arg("--from-json")
        .arg(&saved)
        .output()
        .unwrap();
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["dir"], "infra", "{shown}");
}

/// An `[iac]` key that `plan` does not know stops it before any engine runs, naming the key
/// and the closest known one.
#[cfg(unix)]
#[test]
fn unknown_iac_key_stops_the_plan_and_suggests_the_known_key() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path();
    let trace = tmp.path().join("ran");
    stand_in_engine(
        &repo.join("bin/tofu"),
        &format!("#!/bin/sh\ntouch {}\n", trace.display()),
    );
    write(
        &repo.join("makefast.toml"),
        "[project]\nname = \"x\"\n\n[iac]\nvar_file = \"a.tfvars\"\n",
    );
    let out = makefast(repo)
        .args(["plan", "--no-prompt", "--iac-binary", "bin/tofu"])
        .output()
        .unwrap();
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(
        shown.contains(
            "makefast.toml: unknown key under [iac]: `var_file` (did you mean `var_files`?)"
        ),
        "{shown}"
    );
    assert!(!trace.exists(), "no engine may run: {shown}");
}
