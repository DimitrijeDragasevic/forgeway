//! End-to-End Integration, Multi-Host Plugin Launcher Matrix, Security Confinement, and
//! Real Headless Chrome `<iframe>` (`@modelcontextprotocol/ext-apps` `postMessage` + Blink
//! `getBoundingClientRect()` non-overlap) verification suite for Forgeway MCP Apps.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use fw_browser::{
    decode_png_to_rgba, discover_chromium_binary, BrowserSupervisor, CdpClient, PNG_SIGNATURE,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_forgeway");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_stdio_jsonrpc(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    envs: &[(&str, &str)],
    env_removals: &[&str],
    requests: &[Value],
) -> (i32, Vec<Value>, String) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in env_removals {
        cmd.env_remove(key);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().expect("spawn MCP command");
    {
        let stdin = child.stdin.as_mut().expect("open stdin");
        for req in requests {
            writeln!(stdin, "{req}").expect("write jsonrpc line");
        }
    }
    let out = child.wait_with_output().expect("wait MCP command");
    let code = out.status.code().unwrap_or(-1);
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let replies = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str::<Value>(l)
                .unwrap_or_else(|e| panic!("invalid JSON-RPC line `{l}`: {e} (stderr: {stderr})"))
        })
        .collect();
    (code, replies, stderr)
}

#[test]
fn multi_host_plugin_manifests_and_skill_satisfy_schema_and_oracle_bijection() {
    let root = repo_root();
    let plugin_dir = root.join("plugin");
    let expected_version = env!("CARGO_PKG_VERSION");

    // 1. Validate Antigravity, Claude, and Codex plugin manifests
    let agy_manifest: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("plugin.json")).unwrap()).unwrap();
    let claude_manifest: Value = serde_json::from_str(
        &fs::read_to_string(plugin_dir.join(".claude-plugin/plugin.json")).unwrap(),
    )
    .unwrap();
    let codex_manifest: Value = serde_json::from_str(
        &fs::read_to_string(plugin_dir.join(".codex-plugin/plugin.json")).unwrap(),
    )
    .unwrap();

    for (host, manifest) in [
        ("antigravity", &agy_manifest),
        ("claude", &claude_manifest),
        ("codex", &codex_manifest),
    ] {
        assert_eq!(
            manifest["name"], "forgeway",
            "{host} manifest name mismatch"
        );
        assert_eq!(
            manifest["version"], expected_version,
            "{host} manifest version must match workspace Cargo.toml version"
        );
        assert!(
            !manifest["description"]
                .as_str()
                .unwrap_or("")
                .trim()
                .is_empty(),
            "{host} manifest missing description"
        );
    }

    // Check referenced assets & configs exist and parse cleanly
    let logo_rel = agy_manifest["logo"].as_str().expect("logo field");
    let logo_svg = fs::read_to_string(plugin_dir.join(logo_rel)).expect("read logo.svg");
    assert!(logo_svg.contains("<svg") && logo_svg.contains("</svg>"));

    let agy_mcp_cfg: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(agy_mcp_cfg["mcpServers"]["forgeway"]["command"], "bash");
    assert_eq!(
        agy_mcp_cfg["mcpServers"]["forgeway"]["args"][0],
        "${PLUGIN_ROOT}/bin/forgeway-mcp"
    );

    let dot_mcp_cfg: Value =
        serde_json::from_str(&fs::read_to_string(plugin_dir.join(".mcp.json")).unwrap()).unwrap();
    assert_eq!(dot_mcp_cfg["mcpServers"]["forgeway"]["command"], "bash");
    assert_eq!(dot_mcp_cfg["mcpServers"]["forgeway"]["args"][0], "-c");
    let dot_mcp_script = dot_mcp_cfg["mcpServers"]["forgeway"]["args"][1]
        .as_str()
        .expect(".mcp.json bash -c script");
    assert!(
        dot_mcp_script.contains("CLAUDE_PLUGIN_ROOT")
            && dot_mcp_script.contains("PLUGIN_ROOT")
            && dot_mcp_script.contains("/bin/forgeway-mcp"),
        "expected portable root fallback in .mcp.json script, got: {dot_mcp_script}"
    );
    assert_eq!(dot_mcp_cfg["mcpServers"]["forgeway"]["args"][2], "--");
    assert_eq!(
        dot_mcp_cfg["mcpServers"]["forgeway"]["args"][3],
        "${CLAUDE_PLUGIN_ROOT}"
    );
    assert_eq!(
        dot_mcp_cfg["mcpServers"]["forgeway"]["args"][4],
        "${PLUGIN_ROOT}"
    );

    // Verify `.mcp.json` actually launches under BOTH Claude Code (CLAUDE_PLUGIN_ROOT env or
    // literal `${CLAUDE_PLUGIN_ROOT}` host replacement, even with spaces/$ / quotes in the path)
    // and Codex (cwd = plugin_dir, no env vars).
    #[cfg(unix)]
    {
        let dot_args: Vec<&str> = dot_mcp_cfg["mcpServers"]["forgeway"]["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let probe_tmp = TempDir::new().unwrap();
        let probe_req = [json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})];
        // 1. Codex-style invocation: cwd = plugin_dir, neither CLAUDE_PLUGIN_ROOT nor PLUGIN_ROOT set
        let (rc_codex, rep_codex, err_codex) = run_stdio_jsonrpc(
            Path::new("bash"),
            &dot_args,
            &plugin_dir,
            &[
                ("FORGEWAY_BIN", BIN),
                ("FORGEWAY_ROOT", probe_tmp.path().to_str().unwrap()),
            ],
            &["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"],
            &probe_req,
        );
        assert_eq!(rc_codex, 0, "Codex-style .mcp.json failed: {err_codex}");
        assert_eq!(
            rep_codex[0]["result"]["tools"].as_array().unwrap().len(),
            17
        );

        // 2. Claude Code env-var invocation from arbitrary cwd
        let (rc_claude_env, rep_claude_env, err_claude_env) = run_stdio_jsonrpc(
            Path::new("bash"),
            &dot_args,
            probe_tmp.path(),
            &[
                ("CLAUDE_PLUGIN_ROOT", plugin_dir.to_str().unwrap()),
                ("FORGEWAY_BIN", BIN),
                ("FORGEWAY_ROOT", probe_tmp.path().to_str().unwrap()),
            ],
            &["PLUGIN_ROOT"],
            &probe_req,
        );
        assert_eq!(
            rc_claude_env, 0,
            "Claude env-var .mcp.json failed: {err_claude_env}"
        );
        assert_eq!(
            rep_claude_env[0]["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            17
        );

        // 3. Host literal `${CLAUDE_PLUGIN_ROOT}` string substitution across args, using a
        //    symlink path containing spaces, `$`, and quotes to prove shell-injection safety.
        let weird_link = probe_tmp.path().join("plugin $root \"quoted\"");
        std::os::unix::fs::symlink(&plugin_dir, &weird_link).unwrap();
        let weird_root = weird_link.to_str().unwrap();
        let substituted_owned: Vec<String> = dot_args
            .iter()
            .map(|a| a.replace("${CLAUDE_PLUGIN_ROOT}", weird_root))
            .collect();
        let sub_args: Vec<&str> = substituted_owned.iter().map(|s| s.as_str()).collect();
        let (rc_claude_sub, rep_claude_sub, err_claude_sub) = run_stdio_jsonrpc(
            Path::new("bash"),
            &sub_args,
            probe_tmp.path(),
            &[
                ("FORGEWAY_BIN", BIN),
                ("FORGEWAY_ROOT", probe_tmp.path().to_str().unwrap()),
            ],
            &["CLAUDE_PLUGIN_ROOT", "PLUGIN_ROOT"],
            &probe_req,
        );
        assert_eq!(
            rc_claude_sub, 0,
            "Claude literal-substitution .mcp.json failed: {err_claude_sub}"
        );
        assert_eq!(
            rep_claude_sub[0]["result"]["tools"]
                .as_array()
                .unwrap()
                .len(),
            17
        );
    }

    let codex_mcp_rel = codex_manifest["mcpServers"].as_str().unwrap();
    assert!(plugin_dir.join(codex_mcp_rel).is_file());
    let codex_skills_rel = codex_manifest["skills"].as_str().unwrap();
    let skill_md_path = plugin_dir
        .join(codex_skills_rel)
        .join("forgeway-verify/SKILL.md");
    let skill_md = fs::read_to_string(&skill_md_path).expect("read SKILL.md");
    assert!(
        skill_md.starts_with("---\nname: forgeway-verify\ndescription:"),
        "SKILL.md must begin with valid YAML frontmatter"
    );
    assert!(skill_md.contains("ui://forgeway/console.html"));

    // 2. Query default `forgeway mcp` 12-tool Verification Oracle catalog and verify every tool
    //    named in SKILL.md exists in the default 12-tool catalog.
    let tmp = TempDir::new().unwrap();
    let (rc, replies, _) = run_stdio_jsonrpc(
        Path::new(BIN),
        &["--root", tmp.path().to_str().unwrap(), "mcp"],
        tmp.path(),
        &[],
        &[],
        &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})],
    );
    assert_eq!(rc, 0);
    let oracle_tools: BTreeSet<String> = replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(oracle_tools.len(), 12);

    for mentioned_tool in [
        "compare_branch",
        "sql_prove",
        "verify_properties",
        "verify_diff_mutations",
        "inspect_trace",
        "fork_list",
        "status_snapshot",
    ] {
        assert!(
            skill_md.contains(mentioned_tool),
            "expected SKILL.md to document `{mentioned_tool}`"
        );
        assert!(
            oracle_tools.contains(mentioned_tool),
            "SKILL.md tool `{mentioned_tool}` missing from 12-tool Verification Oracle"
        );
    }
}

#[cfg(unix)]
#[test]
fn plugin_launcher_matrix_resolves_symlinks_spaces_git_roots_readonly_fallbacks_and_legacy_binaries(
) {
    let root = repo_root();
    let real_plugin_dir = root.join("plugin");
    let launcher = real_plugin_dir.join("bin/forgeway-mcp");
    assert!(launcher.is_file());

    let tmp = TempDir::new().unwrap();

    // 1. Directory symlink inside path with spaces + invocation from nested git subdirectory
    let spaced_plugins = tmp.path().join("host config with spaces/plugins");
    fs::create_dir_all(&spaced_plugins).unwrap();
    let symlinked_plugin = spaced_plugins.join("forgeway");
    symlink(&real_plugin_dir, &symlinked_plugin).unwrap();

    let user_repo = tmp.path().join("workspace_repo");
    let nested_cwd = user_repo.join("crates/sub/deep");
    fs::create_dir_all(&nested_cwd).unwrap();
    assert!(Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&user_repo)
        .output()
        .unwrap()
        .status
        .success());

    let symlinked_launcher = symlinked_plugin.join("bin/forgeway-mcp");
    let (rc, replies, stderr) = run_stdio_jsonrpc(
        Path::new("bash"),
        &[symlinked_launcher.to_str().unwrap()],
        &nested_cwd,
        &[("FORGEWAY_BIN", BIN)],
        &["FORGEWAY_ROOT"],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "ui_extended_snapshot", "arguments": {}}}),
        ],
    );
    assert_eq!(rc, 0, "symlinked launcher failed: {stderr}");
    assert_eq!(replies[0]["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(replies[1]["result"]["tools"].as_array().unwrap().len(), 17);
    let reported_root = PathBuf::from(
        replies[2]["result"]["structuredContent"]["workspace_root"]
            .as_str()
            .expect("workspace_root"),
    );
    assert_eq!(
        fs::canonicalize(&reported_root).unwrap(),
        fs::canonicalize(&user_repo).unwrap(),
        "launcher from nested git subdirectory must resolve top-level git workspace root"
    );

    // 2. Forwarding `--platform-tools` through `forgeway-mcp` yields all 30 (25 model + 5 app) tools
    let (rc_plat, replies_plat, _) = run_stdio_jsonrpc(
        Path::new("bash"),
        &[symlinked_launcher.to_str().unwrap(), "--platform-tools"],
        &user_repo,
        &[("FORGEWAY_BIN", BIN)],
        &["FORGEWAY_ROOT"],
        &[json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}})],
    );
    assert_eq!(rc_plat, 0);
    assert_eq!(
        replies_plat[0]["result"]["tools"].as_array().unwrap().len(),
        30
    );

    // 3. Host sets CWD == read-only standalone plugin directory (`${CLAUDE_PLUGIN_ROOT:-.}`):
    //    launcher must NOT pollute `plugin/` and must fall back cleanly to `PLUGIN_DATA`!
    let standalone_plugin = tmp.path().join("standalone_ro_plugin");
    fs::create_dir_all(standalone_plugin.join("bin")).unwrap();
    fs::copy(&launcher, standalone_plugin.join("bin/forgeway-mcp")).unwrap();
    fs::set_permissions(
        standalone_plugin.join("bin/forgeway-mcp"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let plugin_data = tmp.path().join("host_plugin_data");

    // Make standalone_plugin and its parent non-git and read-only (`0555`)
    fs::set_permissions(&standalone_plugin, fs::Permissions::from_mode(0o555)).unwrap();
    let (rc_ro, replies_ro, stderr_ro) = run_stdio_jsonrpc(
        Path::new("bash"),
        &["./bin/forgeway-mcp"],
        &standalone_plugin,
        &[
            ("FORGEWAY_BIN", BIN),
            ("PLUGIN_DATA", plugin_data.to_str().unwrap()),
        ],
        &["FORGEWAY_ROOT"],
        &[json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "ui_extended_snapshot", "arguments": {} }
        })],
    );
    // Restore write permission immediately so TempDir cleanup always succeeds
    fs::set_permissions(&standalone_plugin, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(
        rc_ro, 0,
        "read-only plugin dir fallback failed: {stderr_ro}"
    );
    assert!(!standalone_plugin.join(".forgeway").exists());
    let fallback_root = PathBuf::from(
        replies_ro[0]["result"]["structuredContent"]["workspace_root"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(
        fs::canonicalize(&fallback_root).unwrap(),
        fs::canonicalize(&plugin_data).unwrap()
    );

    // 4. Legacy binary fallback (`supports_ui_apps` false) & missing-binary fail-closed exit 1
    let stub_dir = tmp.path().join("legacy_bin");
    fs::create_dir_all(&stub_dir).unwrap();
    let legacy_stub = stub_dir.join("forgeway");
    fs::write(
        &legacy_stub,
        "#!/usr/bin/env bash\nif [ \"${2:-}\" = \"--help\" ] || [ \"${1:-}\" = \"mcp\" ]; then\n  echo \"Usage: forgeway mcp [--platform-tools]\"\n  exit 0\nfi\nprintf 'ARGS:%s\\n' \"$*\"\n",
    )
    .unwrap();
    fs::set_permissions(&legacy_stub, fs::Permissions::from_mode(0o755)).unwrap();

    let legacy_out = Command::new("bash")
        .arg(&launcher)
        .current_dir(&user_repo)
        .env("FORGEWAY_BIN", &legacy_stub)
        .env("FORGEWAY_ROOT", &user_repo)
        .output()
        .unwrap();
    assert!(legacy_out.status.success());
    let legacy_stdout = String::from_utf8_lossy(&legacy_out.stdout);
    assert!(
        !legacy_stdout.contains("--ui-apps"),
        "legacy binary without --ui-apps must fall back cleanly without passing --ui-apps: {legacy_stdout}"
    );

    // Isolated plugin copy with empty PATH and nonexistent HOME -> fails closed with exit 1
    let isolated_plugin = tmp.path().join("isolated_no_bin/plugin");
    fs::create_dir_all(isolated_plugin.join("bin")).unwrap();
    fs::copy(&launcher, isolated_plugin.join("bin/forgeway-mcp")).unwrap();
    let missing_out = Command::new("/bin/bash")
        .arg(isolated_plugin.join("bin/forgeway-mcp"))
        .current_dir(&user_repo)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", tmp.path().join("empty_home"))
        .output()
        .unwrap();
    assert_eq!(missing_out.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing_out.stderr).contains("could not find 'forgeway' binary")
    );
}

#[test]
fn live_forgeway_mcp_ui_apps_executes_all_5_workbench_tools_enforces_confinement_and_audits() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("wb_repo");
    fs::create_dir_all(repo.join("tests")).unwrap();

    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "verify@forgeway.io"][..],
        &["config", "user.name", "Verify"][..],
    ] {
        assert!(Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap()
            .status
            .success());
    }

    fs::write(
        repo.join("forgeway.toml"),
        "[project]\nname = \"workbench-e2e\"\ndefault_branch = \"main\"\n\n[approval]\nmode = \"ask\"\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests/test_checkout.py"),
        "import unittest\n\nclass TestCheckout(unittest.TestCase):\n    def test_checkout(self):\n        self.assertEqual(2 + 2, 4)\n\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .args(["add", "."])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    assert!(Command::new("git")
        .args(["commit", "-m", "base"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());

    // Create feature branch with a touched line + create a live CoW fork
    assert!(Command::new("git")
        .args(["checkout", "-b", "feat/workbench"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());
    fs::write(
        repo.join("tests/test_checkout.py"),
        "import unittest\n\nclass TestCheckout(unittest.TestCase):\n    def test_checkout(self):\n        total = 40 + 2\n        self.assertEqual(total, 42)\n\nif __name__ == '__main__':\n    unittest.main()\n",
    )
    .unwrap();
    assert!(Command::new("git")
        .args(["commit", "-am", "candidate"])
        .current_dir(&repo)
        .output()
        .unwrap()
        .status
        .success());

    let golden = tmp.path().join("golden_src");
    fs::create_dir_all(golden.join("tests")).unwrap();
    fs::copy(
        repo.join("tests/test_checkout.py"),
        golden.join("tests/test_checkout.py"),
    )
    .unwrap();

    // 1. Test `FORGEWAY_APP_HTML` dev override vs empty/missing fallback
    let override_html = tmp.path().join("custom-app.html");
    fs::write(
        &override_html,
        "<!doctype html><html><body>CUSTOM_MCP_APP_OVERRIDE</body></html>",
    )
    .unwrap();
    let (_, ov_replies, _) = run_stdio_jsonrpc(
        Path::new(BIN),
        &["--root", repo.to_str().unwrap(), "mcp", "--ui-apps"],
        &repo,
        &[("FORGEWAY_APP_HTML", override_html.to_str().unwrap())],
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "resources/read", "params": {"uri": "ui://forgeway/console.html"}}),
        ],
    );
    assert!(ov_replies[0]["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("CUSTOM_MCP_APP_OVERRIDE"));

    let (_, fb_replies, _) = run_stdio_jsonrpc(
        Path::new(BIN),
        &["--root", repo.to_str().unwrap(), "mcp", "--ui-apps"],
        &repo,
        &[("FORGEWAY_APP_HTML", "/nonexistent/missing-mcp-app.html")],
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "resources/read", "params": {"uri": "ui://forgeway/console.html"}}),
        ],
    );
    assert!(fb_replies[0]["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains(r#"<meta name="forgeway-surface" content="mcp-app" />"#));

    // 2. Drive all 5 `ui_*` workbench tools + fork creation + path-confinement attacks over stdio
    let outside_dir = tmp.path().join("outside_secret_export");
    let fork_target = repo.join(".forgeway/forks");
    let (rc, replies, stderr) = run_stdio_jsonrpc(
        Path::new(BIN),
        &["--root", repo.to_str().unwrap(), "mcp", "--ui-apps"],
        &repo,
        &[],
        &["FORGEWAY_APP_HTML"],
        &[
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "fork_create",
                    "arguments": {
                        "fork_id": "wb-fork-1",
                        "source_dir": golden.to_str().unwrap(),
                        "target_root": fork_target.to_str().unwrap(),
                        "backend": "auto",
                        "mask_pii": true,
                        "mask_salt": "wb-salt",
                        "virtual_time_offset_sec": 0
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "ui_auto_measure",
                    "arguments": {
                        "feature_name": "PR #55 · Workbench Math",
                        "baseline_ref": "main",
                        "candidate_ref": "HEAD",
                        "rounds": 1,
                        "warmup_rounds": 0
                    }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "ui_extended_snapshot", "arguments": {} }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "ui_test_source",
                    "arguments": { "test_id": "tests/test_checkout.py", "test_name": "test_checkout" }
                }
            }),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "ui_replay_test",
                    "arguments": {
                        "test_id": "tests/test_checkout.py",
                        "test_name": "test_checkout",
                        "fork_id": "wb-fork-1"
                    }
                }
            }),
            // Path traversal attack (`../outside_secret_export`) -> MUST fail closed (`isError: true`)
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "ui_export_tests",
                    "arguments": {
                        "profile_id": "unknown-or-any",
                        "target_dir": "../outside_secret_export"
                    }
                }
            }),
            // Absolute path outside workspace -> MUST fail closed (`isError: true`)
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "ui_export_tests",
                    "arguments": {
                        "profile_id": "unknown-or-any",
                        "target_dir": outside_dir.to_str().unwrap()
                    }
                }
            }),
        ],
    );
    assert_eq!(rc, 0, "forgeway mcp --ui-apps failed: {stderr}");
    assert_eq!(replies.len(), 7);

    // Verify fork_create, ui_auto_measure, ui_extended_snapshot, ui_test_source, ui_replay_test
    assert_eq!(
        replies[0]["result"]["isError"], false,
        "fork_create: {}",
        replies[0]
    );
    assert_eq!(
        replies[1]["result"]["isError"], false,
        "ui_auto_measure: {}",
        replies[1]
    );
    let created_profile_id = replies[1]["result"]["structuredContent"]["profile"]["profile_id"]
        .as_str()
        .expect("created profile_id");

    assert_eq!(
        replies[2]["result"]["isError"], false,
        "ui_extended_snapshot: {}",
        replies[2]
    );
    let snap_profiles = replies[2]["result"]["structuredContent"]["feature_profiles"]
        .as_array()
        .unwrap();
    assert!(snap_profiles
        .iter()
        .any(|p| p["profile_id"] == created_profile_id));
    assert_eq!(
        fs::canonicalize(
            replies[2]["result"]["structuredContent"]["workspace_root"]
                .as_str()
                .unwrap()
        )
        .unwrap(),
        fs::canonicalize(&repo).unwrap()
    );

    assert_eq!(
        replies[3]["result"]["isError"], false,
        "ui_test_source: {}",
        replies[3]
    );
    assert!(replies[3]["result"]["structuredContent"]["source_code"]
        .as_str()
        .unwrap()
        .contains("total = 40 + 2"));

    assert_eq!(
        replies[4]["result"]["isError"], false,
        "ui_replay_test: {}",
        replies[4]
    );
    assert_eq!(
        replies[4]["result"]["structuredContent"]["passed"], true,
        "ui_replay_test must execute and pass inside CoW fork: {}",
        replies[4]
    );

    // Both path escapes fail closed with zero directory creation outside workspace
    assert_eq!(replies[5]["result"]["isError"], true);
    assert_eq!(replies[6]["result"]["isError"], true);
    assert!(!outside_dir.exists());

    // 3. Verify Ed25519 hash-chained audit entries recorded for MCP workbench invocations
    let audit_list = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "--json",
            "audit",
            "list",
            "--limit",
            "10",
        ])
        .output()
        .unwrap();
    assert!(audit_list.status.success());
    let entries: Vec<Value> = serde_json::from_slice(&audit_list.stdout).unwrap();
    assert!(entries.len() >= 5);
    let entry0_path = tmp.path().join("audit_entry0.json");
    fs::write(
        &entry0_path,
        serde_json::to_vec_pretty(&entries[0]).unwrap(),
    )
    .unwrap();
    let audit_verify = Command::new(BIN)
        .args([
            "--root",
            repo.to_str().unwrap(),
            "--json",
            "audit",
            "verify",
            entry0_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(audit_verify.status.success());
    let verify_json: Value = serde_json::from_slice(&audit_verify.stdout).unwrap();
    assert_eq!(verify_json["verified"], true);
}

async fn eval_cdp_json(cdp: &CdpClient, expression: &str) -> Value {
    let resp = cdp
        .send_command(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true
            }),
        )
        .await
        .expect("CDP Runtime.evaluate");
    if let Some(exc) = resp.get("exceptionDetails") {
        panic!("JS exception during Runtime.evaluate: {exc}");
    }
    resp.get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_headless_chrome_mcp_app_bundle_proves_container_responsiveness_and_zero_pixel_overlap(
) {
    let Some(chrome_bin) = discover_chromium_binary(None) else {
        assert!(
            std::env::var("FORGEWAY_REQUIRE_CHROME").as_deref() != Ok("1"),
            "FORGEWAY_REQUIRE_CHROME=1 is set, but no Chrome/Chromium binary was found"
        );
        eprintln!(
            "SKIPPED live_headless_chrome_mcp_app_bundle_proves_container_responsiveness_and_zero_pixel_overlap: no Chrome/Chromium binary found on host"
        );
        return;
    };

    // 1. Fetch the real single-file `ui://forgeway/console.html` via `forgeway mcp --ui-apps`
    let tmp = TempDir::new().unwrap();
    let (rc, replies, stderr) = run_stdio_jsonrpc(
        Path::new(BIN),
        &["--root", tmp.path().to_str().unwrap(), "mcp", "--ui-apps"],
        tmp.path(),
        &[],
        &["FORGEWAY_APP_HTML"],
        &[json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "resources/read",
            "params": { "uri": "ui://forgeway/console.html" }
        })],
    );
    assert_eq!(rc, 0, "resources/read failed: {stderr}");
    let mcp_app_html = replies[0]["result"]["contents"][0]["text"]
        .as_str()
        .expect("HTML string")
        .to_string();

    // 2. Serve a self-contained host harness over an ephemeral 127.0.0.1 HTTP listener so
    //    `/host.html` and `/app.html` (`ui://forgeway/console.html`) share a real HTTP origin
    //    in Chromium (`frame.contentDocument` + `getBoundingClientRect()` accessible) while
    //    speaking the real `@modelcontextprotocol/ext-apps` JSON-RPC 2.0 `postMessage` bridge.
    let host_html = r#"<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <style>
    body { margin: 0; background: #000; color: #fff; font-family: sans-serif; }
    #mcp-frame { border: 0; width: 420px; height: 820px; display: block; }
  </style>
</head>
<body>
  <iframe id="mcp-frame"></iframe>
  <script>
    window.__hostErrors = [];
    window.__appInitialized = false;
    window.__toolCalls = [];

    const samplePayload = {
      snapshot: {
        project_name: "chrome-mcp-app",
        approval_mode: "ask",
        cloud: "aws",
        public_key_hex: "aa".repeat(32),
        active_forks: [
          {
            fork_id: "fork-pr-101",
            created_at_utc: "2026-12-23T02:00:00Z",
            source_dir: "/golden/pg17",
            fork_dir: "/forks/fork-pr-101",
            backend_used: "apfs_clone",
            duration_ms: 14,
            physical_delta_bytes: 4096,
            logical_bytes: 16777216,
            db_port: 55401,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: "http://127.0.0.1:61001",
            masking: null
          },
          {
            fork_id: "fork-pr-102",
            created_at_utc: "2026-12-23T02:01:00Z",
            source_dir: "/golden/pg17",
            fork_dir: "/forks/fork-pr-102",
            backend_used: "apfs_clone",
            duration_ms: 19,
            physical_delta_bytes: 8192,
            logical_bytes: 16777216,
            db_port: 55402,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: "http://127.0.0.1:61002",
            masking: null
          }
        ],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: []
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      pr_approvals: [],
      push_subscriptions_count: 0,
      workspace_root: "/workspace/chrome-mcp-app",
      feature_profiles: [
        {
          profile_id: "prof-101",
          created_at_utc: "2026-12-23T02:05:00Z",
          app_name: "chrome-mcp-app",
          feature_name: "PR #101 · Checkout Lock Fix",
          baseline_ref: "main",
          candidate_ref: "feat/lock-fix",
          hardware: {
            hostname: "m4", os: "macos", arch: "aarch64", cpu_model: "Apple M4",
            physical_cores: 10, logical_cores: 10, total_ram_gib: 32, available_ram_gib: 24,
            disk_total_gib: 512, disk_free_gib: 250, load_avg_1m: 0.4, load_avg_5m: 0.4,
            load_avg_15m: 0.4, compute_power_index: 2.8, machine_tier: "workstation"
          },
          baseline_workload: {
            label: "main", origin: "http://127.0.0.1:4001", total_requests: 50,
            total_errors: 0, error_rate: 0, p50_ms: 12.0, p95_ms: 25.0, p99_ms: 48.0, max_ms: 52.0,
            throughput_rps: 240, peak_rss_mb: 54, estimated_cpu_cores_used: 0.3, sql_queries_total: 3, endpoints: []
          },
          candidate_workload: {
            label: "feat/lock-fix", origin: "http://127.0.0.1:4002", total_requests: 50,
            total_errors: 1, error_rate: 0.02, p50_ms: 12.1, p95_ms: 21.5, p99_ms: 58.0, max_ms: 64.0,
            throughput_rps: 225, peak_rss_mb: 56, estimated_cpu_cores_used: 0.35, sql_queries_total: 5, endpoints: []
          },
          delta: {
            p50_delta_ms: 0.1, p95_delta_ms: -3.5, p99_delta_ms: 10.0, p99_delta_pct: 20.8,
            rps_delta_pct: -6.2, error_rate_delta: 0.02, build_duration_delta_ms: 0,
            build_duration_delta_pct: 0, peak_rss_delta_mb: 2, sql_queries_delta: 2,
            endpoints_added: 0, endpoints_changed: 0, endpoints_regressed: 1,
            verdict: "blocked_regression", summary: "Tail latency regression",
            failure_reasons: ["Route POST /checkout p99 rose +10.0ms (+20.8%)"]
          },
          ci_steps: [{ name: "sql-lint", status: "passed", duration_ms: 25 }],
          recommendations: [],
          receipt_id: "rcpt-101",
          receipt_verified: true
        },
        {
          profile_id: "prof-100",
          created_at_utc: "2026-12-23T01:50:00Z",
          app_name: "chrome-mcp-app",
          feature_name: "PR #100 · Baseline Cache",
          baseline_ref: "main",
          candidate_ref: "feat/cache",
          hardware: {
            hostname: "m4", os: "macos", arch: "aarch64", cpu_model: "Apple M4",
            physical_cores: 10, logical_cores: 10, total_ram_gib: 32, available_ram_gib: 24,
            disk_total_gib: 512, disk_free_gib: 250, load_avg_1m: 0.4, load_avg_5m: 0.4,
            load_avg_15m: 0.4, compute_power_index: 2.8, machine_tier: "workstation"
          },
          baseline_workload: {
            label: "main", origin: "http://127.0.0.1:4001", total_requests: 50,
            total_errors: 0, error_rate: 0, p50_ms: 12.0, p95_ms: 25.0, p99_ms: 48.0, max_ms: 52.0,
            throughput_rps: 240, peak_rss_mb: 54, estimated_cpu_cores_used: 0.3, sql_queries_total: 3, endpoints: []
          },
          candidate_workload: {
            label: "feat/cache", origin: "http://127.0.0.1:4002", total_requests: 50,
            total_errors: 0, error_rate: 0, p50_ms: 8.0, p95_ms: 16.0, p99_ms: 28.0, max_ms: 34.0,
            throughput_rps: 310, peak_rss_mb: 51, estimated_cpu_cores_used: 0.25, sql_queries_total: 2, endpoints: []
          },
          delta: {
            p50_delta_ms: -4.0, p95_delta_ms: -9.0, p99_delta_ms: -20.0, p99_delta_pct: -41.7,
            rps_delta_pct: 29.1, error_rate_delta: 0, build_duration_delta_ms: 0,
            build_duration_delta_pct: 0, peak_rss_delta_mb: -3, sql_queries_delta: -1,
            endpoints_added: 0, endpoints_changed: 0, endpoints_regressed: 0,
            verdict: "ship_ready", summary: "Clean speedup", failure_reasons: []
          },
          ci_steps: [],
          recommendations: [],
          receipt_id: "rcpt-100",
          receipt_verified: true
        }
      ],
      replay_sessions: []
    };

    const frame = document.getElementById('mcp-frame');
    window.addEventListener('message', (ev) => {
      const msg = ev.data;
      if (!msg || typeof msg !== 'object' || msg.jsonrpc !== '2.0') return;
      if (msg.method === 'ui/initialize') {
        window.__appInitialized = true;
        frame.contentWindow.postMessage({
          jsonrpc: '2.0',
          id: msg.id,
          result: {
            protocolVersion: '2026-01-26',
            hostInfo: { name: 'Antigravity', version: '2.0.0' },
            hostCapabilities: {
              serverTools: {},
              message: {},
              updateModelContext: {},
              openLinks: {}
            },
            hostContext: {
              theme: 'dark',
              displayMode: 'inline',
              availableDisplayModes: ['inline', 'fullscreen']
            }
          }
        }, '*');
      } else if (msg.method === 'tools/call') {
        const toolName = msg.params?.name;
        window.__toolCalls.push(toolName);
        if (toolName === 'ui_extended_snapshot') {
          frame.contentWindow.postMessage({
            jsonrpc: '2.0',
            id: msg.id,
            result: {
              isError: false,
              structuredContent: samplePayload,
              content: [{ type: 'text', text: JSON.stringify(samplePayload) }]
            }
          }, '*');
        }
      }
    });

    frame.src = '/app.html';
  </script>
</body>
</html>"#
        .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind host harness HTTP");
    let harness_addr = listener.local_addr().unwrap();
    let app_bytes = mcp_app_html.into_bytes();
    let host_bytes = host_html.into_bytes();
    let server_task = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let app_b = app_bytes.clone();
            let host_b = host_bytes.clone();
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = stream.read(&mut req_buf).await.unwrap_or(0);
                let first_line = String::from_utf8_lossy(&req_buf[..n]);
                let body = if first_line.starts_with("GET /app.html") {
                    &app_b[..]
                } else {
                    &host_b[..]
                };
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                let _ = stream.write_all(body).await;
            });
        }
    });

    // 3. Boot real Headless Chrome at 1360x920 and navigate to the host harness
    let mut browser = BrowserSupervisor::spawn(Some(&chrome_bin), (1360, 920))
        .await
        .expect("spawn Chrome");
    let cdp = CdpClient::connect(browser.page_ws_url())
        .await
        .expect("connect CDP");
    cdp.send_command("Page.enable", json!({})).await.unwrap();
    cdp.send_command("Runtime.enable", json!({})).await.unwrap();

    let url = format!("http://{harness_addr}/host.html");
    cdp.send_command("Page.navigate", json!({ "url": url }))
        .await
        .expect("navigate host harness");

    // Wait for MCP App inside `<iframe id="mcp-frame">` to complete `ui/initialize` + `ui_extended_snapshot` hydration
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let ready = eval_cdp_json(
            &cdp,
            r#"(() => {
                const f = document.getElementById('mcp-frame');
                const doc = f && f.contentDocument;
                if (!doc) return false;
                const badge = doc.querySelector('[data-testid="mcp-host-status"]');
                const selector = doc.querySelector('.pr-selector-pane');
                return Boolean(window.__appInitialized && badge && badge.textContent.includes('Antigravity') && selector);
            })()"#,
        )
        .await;
        if ready.as_bool() == Some(true) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for MCP App iframe hydration in Headless Chrome"
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 4. Geometry 1 — Narrow 420px Antigravity Side-Pane Container Query Proof:
    //    `.pr-selector-pane` must be `position: static` (1-column) and strictly disjoint from `.pr-detail-pane`!
    let narrow_proof = eval_cdp_json(
        &cdp,
        r#"(() => {
            const doc = document.getElementById('mcp-frame').contentDocument;
            const win = document.getElementById('mcp-frame').contentWindow;
            const shell = doc.querySelector('.console-shell');
            const sel = doc.querySelector('.pr-selector-pane');
            const det = doc.querySelector('.pr-detail-pane');
            const selPos = win.getComputedStyle(sel).position;
            const rSel = sel.getBoundingClientRect();
            const rDet = det.getBoundingClientRect();
            const overlapX = Math.max(0, Math.min(rSel.right, rDet.right) - Math.max(rSel.left, rDet.left));
            const overlapY = Math.max(0, Math.min(rSel.bottom, rDet.bottom) - Math.max(rSel.top, rDet.top));
            return {
                surface: shell?.getAttribute('data-surface'),
                hasWebDeck: Boolean(doc.querySelector('[data-testid="topbar-system-deck"]')),
                selPosition: selPos,
                stackedVertically: rDet.top >= rSel.bottom - 0.5,
                overlapArea: overlapX * overlapY
            };
        })()"#,
    )
    .await;
    assert_eq!(narrow_proof["surface"], "mcp-app");
    assert_eq!(narrow_proof["hasWebDeck"], false);
    assert_eq!(
        narrow_proof["selPosition"], "static",
        "narrow 420px aux_pane must disable sticky selector pane: {narrow_proof}"
    );
    assert_eq!(narrow_proof["stackedVertically"], true, "{narrow_proof}");
    assert_eq!(
        narrow_proof["overlapArea"].as_f64(),
        Some(0.0),
        "{narrow_proof}"
    );

    // 5. Geometry 2 — Resize iframe to 1180px wide, switch to Metrics (`LatencyComparisonChart`)
    //    and Sandboxes (`ForksView`), and measure real Blink `getBoundingClientRect()` pairwise overlaps!
    let wide_chart_proof = eval_cdp_json(
        &cdp,
        r#"(async () => {
            const frame = document.getElementById('mcp-frame');
            frame.style.width = '1180px';
            await new Promise((r) => setTimeout(r, 40));
            const doc = frame.contentDocument;
            const sel = doc.querySelector('.pr-selector-pane');
            const det = doc.querySelector('.pr-detail-pane');
            const rSel = sel.getBoundingClientRect();
            const rDet = det.getBoundingClientRect();
            const twoColumn = rDet.left >= rSel.right - 1.0;

            // Switch to "Metrics" sub-tab so LatencyComparisonChart renders and await React commit
            const metricsBtn = Array.from(doc.querySelectorAll('button'))
                .find((b) => (b.textContent || '').trim() === 'Metrics');
            if (metricsBtn) metricsBtn.click();
            await new Promise((r) => setTimeout(r, 50));

            const chart = doc.querySelector('[data-testid="latency-comparison-chart"] svg');
            if (!chart) return { ok: false, reason: 'missing latency chart svg', twoColumn };

            const texts = Array.from(chart.querySelectorAll('text')).map((el, i) => ({
                label: `text-${i}:${el.textContent}`,
                r: el.getBoundingClientRect()
            }));
            const circles = Array.from(chart.querySelectorAll('circle')).map((el, i) => ({
                label: `circle-${i}`,
                r: el.getBoundingClientRect()
            }));

            const area = (a, b) => {
                const dx = Math.max(0, Math.min(a.right - 0.5, b.right - 0.5) - Math.max(a.left + 0.5, b.left + 0.5));
                const dy = Math.max(0, Math.min(a.bottom - 0.5, b.bottom - 0.5) - Math.max(a.top + 0.5, b.top + 0.5));
                return dx * dy;
            };

            const collisions = [];
            for (let i = 0; i < texts.length; i++) {
                for (let j = i + 1; j < texts.length; j++) {
                    if (area(texts[i].r, texts[j].r) > 0) {
                        collisions.push(`${texts[i].label} vs ${texts[j].label}`);
                    }
                }
                for (const c of circles) {
                    if (area(texts[i].r, c.r) > 0) {
                        collisions.push(`${texts[i].label} vs ${c.label}`);
                    }
                }
            }
            return { ok: twoColumn && collisions.length === 0, twoColumn, textCount: texts.length, collisions };
        })()"#,
    )
    .await;
    assert_eq!(
        wide_chart_proof["ok"], true,
        "wide container query or LatencyComparisonChart Blink bounding-box proof failed: {wide_chart_proof}"
    );

    let wide_forks_proof = eval_cdp_json(
        &cdp,
        r#"(async () => {
            const doc = document.getElementById('mcp-frame').contentDocument;
            const sandboxesTab = Array.from(doc.querySelectorAll('button[role="tab"]'))
                .find((b) => (b.getAttribute('aria-label') || b.textContent || '').includes('Sandboxes'));
            if (sandboxesTab) sandboxesTab.click();
            await new Promise((r) => setTimeout(r, 50));

            const svg = doc.querySelector('[data-testid="fork-object-visualizer"] svg');
            if (!svg) return { ok: false, reason: 'missing fork svg' };

            const headers = Array.from(svg.querySelectorAll('.svg-col-header')).map((el) => ({
                label: `hdr:${el.textContent}`,
                r: el.getBoundingClientRect()
            }));
            const nodes = Array.from(svg.querySelectorAll('[data-testid^="fork-object-node-"] > rect:first-of-type')).map((el, i) => ({
                label: `node-${i}`,
                r: el.getBoundingClientRect()
            }));
            const pills = Array.from(svg.querySelectorAll('[data-testid="fork-edge-pill"] > rect')).map((el, i) => ({
                label: `pill-${i}`,
                r: el.getBoundingClientRect()
            }));

            const all = [...headers, ...nodes, ...pills];
            const collisions = [];
            for (let i = 0; i < all.length; i++) {
                for (let j = i + 1; j < all.length; j++) {
                    const a = all[i].r;
                    const b = all[j].r;
                    const dx = Math.max(0, Math.min(a.right - 0.5, b.right - 0.5) - Math.max(a.left + 0.5, b.left + 0.5));
                    const dy = Math.max(0, Math.min(a.bottom - 0.5, b.bottom - 0.5) - Math.max(a.top + 0.5, b.top + 0.5));
                    if (dx * dy > 0) {
                        collisions.push(`${all[i].label} vs ${all[j].label}`);
                    }
                }
            }
            return {
                ok: nodes.length >= 7 && pills.length >= 6 && collisions.length === 0,
                nodeCount: nodes.length,
                pillCount: pills.length,
                collisions
            };
        })()"#,
    )
    .await;
    assert_eq!(
        wide_forks_proof["ok"], true,
        "ForksView Blink bounding-box proof failed: {wide_forks_proof}"
    );

    // 6. Capture real PNG screenshot and decode via pure-Rust RFC 2083 PNG verifier
    let shot = cdp
        .send_command("Page.captureScreenshot", json!({ "format": "png" }))
        .await
        .expect("capture screenshot");
    let b64 = shot["data"].as_str().expect("png base64");
    let png_bytes = BASE64_STANDARD.decode(b64).expect("decode base64");
    assert!(png_bytes.starts_with(&PNG_SIGNATURE));
    let decoded = decode_png_to_rgba(&png_bytes).expect("decode RGBA");
    assert!(decoded.width >= 1000 && decoded.height >= 700);
    assert_eq!(
        decoded.rgba.len(),
        (decoded.width as usize) * (decoded.height as usize) * 4
    );

    browser.shutdown().await;
    server_task.abort();
}
