//! End-to-end runtime verification of `fw-cloud` systemd boot units across AWS, GCP,
//! and Azure against the real `forgeway` CLI (`WorkerArgs`) and a live `ControlPlaneServer`.

use std::fs;
use std::process::Command;
use std::sync::Arc;

use fw_cli::ForgewayEngine;
use fw_cloud::{generate_cloud_plan, CloudUpOptions};
use fw_control::{ControlPlaneConfig, ControlPlaneServer};
use fw_protocol::CloudProvider;

#[tokio::test]
async fn cloud_worker_boot_units_execute_real_forgeway_worker_against_live_control_plane() {
    let temp = tempfile::tempdir().expect("create tempdir");
    let cp_root = temp.path().join("control-plane-state");
    fs::create_dir_all(&cp_root).expect("create cp_root");

    let cp_engine =
        Arc::new(ForgewayEngine::open_or_default(&cp_root).expect("open ForgewayEngine"));
    let valid_token = "vpc-boot-unit-bearer-token-2026";
    let cp_server = Arc::new(ControlPlaneServer::new(
        Arc::clone(cp_engine.job_queue()),
        cp_engine.store_arc(),
        Arc::new(cp_engine.cluster_job_signer()),
        ControlPlaneConfig {
            webhook_secret: Some(b"whsec_cloud_boot_unit".to_vec()),
            agent_bearer_token: Some(valid_token.to_string()),
        },
    ));
    let cp_handle = cp_server
        .start_http_server("127.0.0.1:0".parse().unwrap())
        .await
        .expect("start live ControlPlaneServer");

    let cp_url = format!("http://{}", cp_handle.local_addr());
    let cp_pubkey = cp_engine.public_key_hex();
    let bin = env!("CARGO_BIN_EXE_forgeway");

    let providers = [
        (
            CloudProvider::Aws,
            "us-east-1",
            "infra/aws/fork_pool.tf",
            "infra/aws/variables.tf",
        ),
        (
            CloudProvider::Gcp,
            "us-central1",
            "infra/gcp/fork_pool.tf",
            "infra/gcp/variables.tf",
        ),
        (
            CloudProvider::Azure,
            "eastus2",
            "infra/azure/fork_pool.tf",
            "infra/azure/variables.tf",
        ),
    ];

    for (provider, region, fork_pool_rel, _vars_rel) in providers {
        let plan = generate_cloud_plan(&CloudUpOptions {
            provider,
            project_name: "testproj".to_string(),
            region: region.to_string(),
            fork_instance_type: None,
            include_managed_k8s: true,
            include_flux_gitops: true,
            control_plane_url: "https://control.forgeway.io".to_string(),
        })
        .expect("generate cloud plan");

        for file in &plan.files {
            assert!(
                !file.content.contains("forgeway-agent"),
                "{provider:?} `{}` still references `forgeway-agent`",
                file.relative_path
            );
            assert!(
                !file.content.contains("--dial-out"),
                "{provider:?} `{}` still references unsupported `--dial-out`",
                file.relative_path
            );
            assert!(
                !file.content.contains("--cow-root"),
                "{provider:?} `{}` still references unsupported `--cow-root`",
                file.relative_path
            );
        }

        let fork_pool_tf = &plan
            .files
            .iter()
            .find(|f| f.relative_path == fork_pool_rel)
            .expect("fork_pool.tf present")
            .content;
        assert!(fork_pool_tf.contains("/etc/systemd/system/forgeway-worker.service"));
        assert!(fork_pool_tf.contains("EnvironmentFile=/etc/forgeway/worker.env"));
        assert!(fork_pool_tf.contains("systemctl enable --now forgeway-worker.service"));

        let exec_start_raw = fork_pool_tf
            .lines()
            .map(str::trim)
            .find_map(|line| line.strip_prefix("ExecStart="))
            .expect("systemd unit must contain ExecStart=");
        assert!(
            exec_start_raw.contains("--root /var/lib/forgeway/cow-pool"),
            "{provider:?} ExecStart must pass --root /var/lib/forgeway/cow-pool: {exec_start_raw}"
        );

        let cow_dir = temp.path().join(format!("cow-pool-{region}"));
        fs::create_dir_all(&cow_dir).expect("create temp cow_dir");

        // 1. Substitute OpenTofu `${var.*}` and systemd `$${FORGEWAY_WORKER_*}` variables with live ControlPlaneServer values and run `forgeway`.
        let rendered_ok = exec_start_raw
            .replace("${var.control_plane_url}", &cp_url)
            .replace("$${FORGEWAY_WORKER_TOKEN}", valid_token)
            .replace("$${FORGEWAY_WORKER_ID}", "testproj-worker-1")
            .replace("/var/lib/forgeway/cow-pool", cow_dir.to_str().unwrap());

        let ok_tokens: Vec<String> = rendered_ok
            .split_whitespace()
            .map(|tok| tok.trim_matches('"').to_string())
            .collect();
        assert!(
            ok_tokens.len() >= 4,
            "ExecStart must specify binary, --root, and `worker` subcommand"
        );
        assert_eq!(ok_tokens[0], "/usr/local/bin/forgeway");
        assert_eq!(ok_tokens[1], "worker");
        assert!(ok_tokens.iter().any(|t| t == "--root"));

        let mut ok_args: Vec<String> = ok_tokens[1..].to_vec();
        ok_args.push("--pubkey".to_string());
        ok_args.push(cp_pubkey.clone());
        ok_args.push("--once".to_string());

        let bin_ok = bin.to_string();
        let ok_out = tokio::task::spawn_blocking(move || {
            Command::new(bin_ok)
                .args(&ok_args)
                .output()
                .expect("spawn forgeway worker with valid token")
        })
        .await
        .expect("join forgeway worker task");

        assert!(
            ok_out.status.success(),
            "{provider:?} boot unit ExecStart failed on live forgeway binary:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&ok_out.stdout),
            String::from_utf8_lossy(&ok_out.stderr)
        );
        assert!(
            cow_dir.join(".forgeway/worker/forks").is_dir(),
            "{provider:?} `--root` flag from ExecStart must place `.forgeway/worker/forks` inside cow_dir"
        );

        // 2. Substitute an invalid `--token` and verify live ControlPlaneServer rejects it with HTTP 401.
        let bad_cow_dir = temp.path().join(format!("cow-pool-bad-{region}"));
        fs::create_dir_all(&bad_cow_dir).expect("create bad_cow_dir");

        let rendered_bad = exec_start_raw
            .replace("${var.control_plane_url}", &cp_url)
            .replace("$${FORGEWAY_WORKER_TOKEN}", "wrong-worker-bearer-token")
            .replace("$${FORGEWAY_WORKER_ID}", "testproj-worker-bad")
            .replace("/var/lib/forgeway/cow-pool", bad_cow_dir.to_str().unwrap());

        let bad_tokens: Vec<String> = rendered_bad
            .split_whitespace()
            .map(|tok| tok.trim_matches('"').to_string())
            .collect();
        let mut bad_args: Vec<String> = bad_tokens[1..].to_vec();
        bad_args.push("--pubkey".to_string());
        bad_args.push(cp_pubkey.clone());
        bad_args.push("--once".to_string());

        let bin_bad = bin.to_string();
        let bad_out = tokio::task::spawn_blocking(move || {
            Command::new(bin_bad)
                .args(&bad_args)
                .output()
                .expect("spawn forgeway worker with wrong token")
        })
        .await
        .expect("join bad token worker task");

        assert!(
            !bad_out.status.success(),
            "{provider:?} worker must exit non-zero when --token is rejected by ControlPlaneServer"
        );
        let bad_stderr = String::from_utf8_lossy(&bad_out.stderr);
        assert!(
            bad_stderr.contains("401"),
            "expected HTTP 401 in stderr for invalid --token, got: {bad_stderr}"
        );
    }

    cp_handle.shutdown().await;
}
