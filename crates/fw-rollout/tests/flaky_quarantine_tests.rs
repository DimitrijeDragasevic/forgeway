use std::path::Path;

use fw_protocol::FlakeVerdict;
use fw_rollout::{select_impacted_tests, FlakyTestStore, TestQuarantineStatus};

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(full, content).expect("write");
}

#[test]
fn flaky_test_store_quarantines_same_commit_flakes_and_filters_tia_selected_tests() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_path = tmp.path().join("flaky.sqlite");
    let store = FlakyTestStore::open(&store_path).expect("open wal flaky store");
    assert_eq!(store.journal_mode().expect("journal mode"), "wal");

    // 1. Deterministic passing test remains Healthy
    let st = store
        .record_test_observation("tests/checkout_flow.rs", "rust", "sha-base-001", true)
        .unwrap();
    assert_eq!(st, TestQuarantineStatus::Healthy);
    assert!(!store.is_quarantined("tests/checkout_flow.rs").unwrap());

    // 2. Deterministic failure on a NEW commit (without passing on that same commit) is NOT quarantined!
    let st_reg = store
        .record_test_observation("tests/checkout_flow.rs", "rust", "sha-cand-002", false)
        .unwrap();
    assert_eq!(st_reg, TestQuarantineStatus::FailingDeterministic);
    assert!(!store.is_quarantined("tests/checkout_flow.rs").unwrap());

    // 3. Same commit (`sha-base-001`) exhibits BOTH pass and fail -> automatically quarantined as Flake!
    let st_pass = store
        .record_test_observation(
            "web/clock_timer.test.ts",
            "typescript",
            "sha-base-001",
            true,
        )
        .unwrap();
    assert_eq!(st_pass, TestQuarantineStatus::Healthy);
    let st_flake = store
        .record_test_observation(
            "web/clock_timer.test.ts",
            "typescript",
            "sha-base-001",
            false,
        )
        .unwrap();
    assert_eq!(st_flake, TestQuarantineStatus::QuarantinedFlake);
    assert!(store.is_quarantined("web/clock_timer.test.ts").unwrap());

    // 4. Twin-Fork DeFlaker `PreExistingBaseFlake` verdict immediately quarantines test
    let st_twin = store
        .record_flake_verdict(
            "py/test_async_webhook.py",
            "python",
            "sha-base-001",
            FlakeVerdict::PreExistingBaseFlake,
        )
        .unwrap();
    assert_eq!(st_twin, TestQuarantineStatus::QuarantinedFlake);

    let quarantined = store.list_quarantined_tests().expect("list quarantined");
    assert_eq!(quarantined.len(), 2);
    assert_eq!(quarantined[0].test_id, "py/test_async_webhook.py");
    assert_eq!(quarantined[1].test_id, "web/clock_timer.test.ts");
    assert_eq!(quarantined[1].pass_count, 1);
    assert_eq!(quarantined[1].fail_count, 1);

    // 5. Combine with cross-language TIA (`select_impacted_tests`) to partition gating vs non-blocking tests
    let repo_dir = tmp.path().join("repo");
    write_file(
        &repo_dir,
        "Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    );
    write_file(&repo_dir, "src/lib.rs", "pub fn calc() -> i32 { 42 }\n");
    write_file(
        &repo_dir,
        "tests/checkout_flow.rs",
        "use demo::calc;\n#[test]\nfn t() { assert_eq!(calc(), 42); }\n",
    );
    write_file(
        &repo_dir,
        "web/clock_timer.test.ts",
        "export const flaky = true;\n",
    );
    write_file(
        &repo_dir,
        "py/test_async_webhook.py",
        "def test_hook():\n    assert True\n",
    );

    // Trigger full-suite TIA selection via Cargo.toml touch
    let impacted =
        select_impacted_tests(&repo_dir, &["Cargo.toml".to_string()]).expect("tia selection");
    assert_eq!(impacted.len(), 3);

    let plan = store
        .filter_selected_tests_excluding_quarantined(&impacted)
        .expect("filter quarantined");
    assert_eq!(
        plan.must_gate_tests,
        vec!["tests/checkout_flow.rs".to_string()]
    );
    assert_eq!(
        plan.quarantined_non_blocking_tests,
        vec![
            "py/test_async_webhook.py".to_string(),
            "web/clock_timer.test.ts".to_string(),
        ]
    );

    // Releasing quarantine restores gating enforcement
    assert!(store.release_quarantine("web/clock_timer.test.ts").unwrap());
    let updated_plan = store
        .filter_selected_tests_excluding_quarantined(&impacted)
        .unwrap();
    assert_eq!(
        updated_plan.must_gate_tests,
        vec![
            "tests/checkout_flow.rs".to_string(),
            "web/clock_timer.test.ts".to_string(),
        ]
    );
}
