//! Model-Based Testing (MBT) suites for `crates/mf-fork`:
//! 1. `ForkManager` CoW Lifecycle & Isolation State Machine
//! 2. Live SQLite CoW Fork & Deterministic PII Masking State Machine
//! 3. `ShadowMasker` / Stream Masking State Machine

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use mf_fork::{
    clone_directory_cow, mask_sqlite_file, ForkError, ForkManager, IsolationManifest,
    SeededAccountsManifest, ShadowMasker, SEEDED_ADMIN_EMAIL, SEEDED_MEMBER_EMAIL,
};
use mf_protocol::{ForkSpec, StorageBackendPreference};
use proptest::prelude::*;
use rusqlite::{params, Connection};
use tempfile::tempdir;

// ---------------------------------------------------------------------------
// Shared Proptest Generators & Helpers
// ---------------------------------------------------------------------------

/// Selects native CoW (`Auto`) when supported by the host filesystem (e.g., APFS
/// on macOS, Btrfs/ZFS/XFS reflink on Linux), falling back to explicit `Copy`
/// only when running on a non-CoW filesystem (e.g., ext4 CI runners).
fn detect_workspace_backend(root: &Path) -> StorageBackendPreference {
    let probe_src = root.join(".backend_probe_src");
    let probe_dst = root.join(".backend_probe_dst");
    let _ = fs::create_dir_all(&probe_src);
    let _ = fs::write(probe_src.join("probe.txt"), b"probe");
    let pref = match clone_directory_cow(&probe_src, &probe_dst, StorageBackendPreference::Auto) {
        Ok(_) => StorageBackendPreference::Auto,
        Err(ForkError::BackendFailed { .. }) => StorageBackendPreference::Copy,
        Err(other) => panic!("unexpected error probing CoW backend: {other}"),
    };
    let _ = fs::remove_dir_all(&probe_src);
    let _ = fs::remove_dir_all(&probe_dst);
    pref
}

fn arb_salt() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9_:-]{6,20}"
}

fn arb_email() -> impl Strategy<Value = String> {
    (
        "[a-z][a-z0-9._-]{1,8}",
        prop_oneof![Just("acme"), Just("corp"), Just("widgets"), Just("billing")],
        prop_oneof![Just("io"), Just("dev"), Just("org"), Just("net")],
    )
        .prop_map(|(local, domain, tld)| format!("{local}@{domain}.{tld}"))
}

fn arb_us_phone() -> impl Strategy<Value = String> {
    (200u16..=999u16, 200u16..=999u16, 1000u16..=9999u16)
        .prop_filter("avoid already-masked 555 exchange", |&(area, _, _)| {
            area != 555
        })
        .prop_map(|(area, exch, line)| format!("{area:03}-{exch:03}-{line:04}"))
}

fn arb_ssn() -> impl Strategy<Value = String> {
    // Avoid 9XX-00-XXXX which is the synthetic masked SSN format.
    (100u16..=899u16, 10u8..=99u8, 1000u16..=9999u16)
        .prop_map(|(area, group, serial)| format!("{area:03}-{group:02}-{serial:04}"))
}

fn arb_secret_token() -> impl Strategy<Value = String> {
    prop_oneof![
        "[0-9A-Z]{16}".prop_map(|s| format!("AKIA{s}")),
        "[A-Za-z0-9]{24}".prop_map(|s| format!("ghp_{s}")),
        "[A-Za-z0-9]{20}".prop_map(|s| format!("sk_live_{s}")),
        "[0-9A-Za-z]{16}".prop_map(|s| format!("xoxb-{s}")),
    ]
}

fn arb_safe_plain_word() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("alpha".to_string()),
        Just("bravo".to_string()),
        Just("charlie".to_string()),
        Just("delta".to_string()),
        Just("order_note".to_string()),
        Just("status_ok".to_string()),
        Just("region_us_east".to_string()),
        Just("tier_enterprise".to_string()),
    ]
}

// ===========================================================================
// 1. ForkManager CoW Lifecycle & Isolation State Machine
// ===========================================================================

const FORK_SLOTS: usize = 4;
const WORKSPACE_FILES: &[&str] = &[
    "app.txt",
    "nested/config.json",
    "nested/data.bin",
    "readme.txt",
];

#[derive(Debug, Clone)]
enum ForkManagerAction {
    WriteSourceFile {
        file_idx: usize,
        bytes: Vec<u8>,
    },
    CreateFork {
        slot: usize,
        mask_pii: bool,
    },
    MutateForkFile {
        slot: usize,
        file_idx: usize,
        bytes: Vec<u8>,
    },
    ReadSourceFile {
        file_idx: usize,
    },
    ListForks,
    GetFork {
        slot: usize,
    },
    DestroyFork {
        slot: usize,
    },
    DestroyNonexistent {
        id_suffix: u16,
    },
}

fn arb_fork_file_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        // Clean ASCII text payloads
        "[a-zA-Z0-9 _\n-]{0,48}".prop_map(|s| s.into_bytes()),
        // Text payloads containing PII/secrets to exercise CoW masking isolation
        (arb_email(), arb_us_phone(), arb_secret_token())
            .prop_map(|(e, p, t)| format!("contact={e} phone={p} tok={t}\n").into_bytes()),
        // Arbitrary binary payloads (including NUL bytes)
        proptest::collection::vec(any::<u8>(), 0..=48),
    ]
}

fn arb_fork_manager_action() -> impl Strategy<Value = ForkManagerAction> {
    prop_oneof![
        3 => (0..WORKSPACE_FILES.len(), arb_fork_file_bytes())
            .prop_map(|(file_idx, bytes)| ForkManagerAction::WriteSourceFile { file_idx, bytes }),
        4 => (0..FORK_SLOTS, any::<bool>())
            .prop_map(|(slot, mask_pii)| ForkManagerAction::CreateFork { slot, mask_pii }),
        4 => (0..FORK_SLOTS, 0..WORKSPACE_FILES.len(), arb_fork_file_bytes())
            .prop_map(|(slot, file_idx, bytes)| ForkManagerAction::MutateForkFile { slot, file_idx, bytes }),
        2 => (0..WORKSPACE_FILES.len())
            .prop_map(|file_idx| ForkManagerAction::ReadSourceFile { file_idx }),
        2 => Just(ForkManagerAction::ListForks),
        2 => (0..FORK_SLOTS).prop_map(|slot| ForkManagerAction::GetFork { slot }),
        3 => (0..FORK_SLOTS).prop_map(|slot| ForkManagerAction::DestroyFork { slot }),
        1 => (100u16..999u16).prop_map(|id_suffix| ForkManagerAction::DestroyNonexistent { id_suffix }),
    ]
}

#[derive(Debug, Clone)]
struct OracleForkState {
    fork_id: String,
    fork_dir: PathBuf,
    mask_pii: bool,
    /// Expected file contents for every relative path tracked in this fork.
    files: BTreeMap<String, Vec<u8>>,
}

/// Independent reference model for `ForkManager` CoW lifecycle and isolation.
#[derive(Debug, Default)]
struct ForkManagerOracle {
    source_files: BTreeMap<String, Vec<u8>>,
    active_forks: BTreeMap<String, OracleForkState>,
}

impl ForkManagerOracle {
    fn fork_id_for_slot(slot: usize) -> String {
        format!("mbt-slot-{slot}")
    }

    fn expected_masked_bytes(rel_path: &str, raw: &[u8], masker: &ShadowMasker) -> Vec<u8> {
        let is_text_ext = Path::new(rel_path)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| {
                matches!(
                    ext.to_ascii_lowercase().as_str(),
                    "txt" | "json" | "sql" | "csv" | "env" | "toml" | "yaml" | "yml"
                )
            });
        if !is_text_ext || raw.contains(&0) {
            return raw.to_vec();
        }
        match std::str::from_utf8(raw) {
            Ok(s) => masker.mask_str(s).0.into_bytes(),
            Err(_) => raw.to_vec(),
        }
    }

    fn verify_all_invariants(
        &self,
        mgr: &ForkManager,
        state_dir: &Path,
        source_dir: &Path,
    ) -> Result<(), TestCaseError> {
        // 1. Source workspace files must match oracle byte-for-byte (never mutated by forks).
        for (rel, expected_bytes) in &self.source_files {
            let actual = fs::read(source_dir.join(rel))
                .map_err(|e| TestCaseError::fail(format!("read source `{rel}`: {e}")))?;
            prop_assert_eq!(
                &actual,
                expected_bytes,
                "source file `{}` diverged from oracle (CoW isolation breach)",
                rel
            );
        }

        // 2. Active fork set from `list_forks` must match oracle (sorted by fork_id).
        let listed = mgr
            .list_forks()
            .map_err(|e| TestCaseError::fail(format!("list_forks: {e}")))?;
        let actual_ids: Vec<String> = listed.iter().map(|h| h.fork_id.clone()).collect();
        let expected_ids: Vec<String> = self.active_forks.keys().cloned().collect();
        prop_assert_eq!(
            &actual_ids,
            &expected_ids,
            "active fork list mismatch with oracle"
        );

        // 3. Fresh ForkManager instance over the same `state_dir` must observe identical persisted metadata.
        let reloaded_mgr = ForkManager::new(state_dir)
            .map_err(|e| TestCaseError::fail(format!("reload ForkManager: {e}")))?;
        let reloaded_listed = reloaded_mgr
            .list_forks()
            .map_err(|e| TestCaseError::fail(format!("reloaded list_forks: {e}")))?;
        let reloaded_ids: Vec<String> = reloaded_listed.iter().map(|h| h.fork_id.clone()).collect();
        prop_assert_eq!(
            &reloaded_ids,
            &expected_ids,
            "persisted fork metadata mismatch after manager reload"
        );

        // 4. Every active fork must have exact isolated file contents and valid `.makefast/isolation.json`.
        for (fork_id, fork_state) in &self.active_forks {
            prop_assert!(
                fork_state.fork_dir.is_dir(),
                "active fork dir missing for `{fork_id}`"
            );

            let iso_path = fork_state.fork_dir.join(".makefast").join("isolation.json");
            let iso_raw = fs::read(&iso_path)
                .map_err(|e| TestCaseError::fail(format!("read isolation.json: {e}")))?;
            let iso: IsolationManifest = serde_json::from_slice(&iso_raw)
                .map_err(|e| TestCaseError::fail(format!("parse isolation.json: {e}")))?;
            prop_assert_eq!(&iso.fork_id, fork_id);

            if fork_state.mask_pii {
                let seeded_path = fork_state
                    .fork_dir
                    .join(".makefast")
                    .join("seeded_accounts.json");
                let seeded_raw = fs::read(&seeded_path)
                    .map_err(|e| TestCaseError::fail(format!("read seeded_accounts.json: {e}")))?;
                let seeded: SeededAccountsManifest = serde_json::from_slice(&seeded_raw)
                    .map_err(|e| TestCaseError::fail(format!("parse seeded_accounts.json: {e}")))?;
                prop_assert_eq!(seeded.accounts.len(), 2);
                prop_assert_eq!(&seeded.accounts[0].email, SEEDED_ADMIN_EMAIL);
                prop_assert_eq!(&seeded.accounts[1].email, SEEDED_MEMBER_EMAIL);
            }

            for (rel, expected_bytes) in &fork_state.files {
                let actual = fs::read(fork_state.fork_dir.join(rel)).map_err(|e| {
                    TestCaseError::fail(format!("read fork `{fork_id}` file `{rel}`: {e}"))
                })?;
                prop_assert_eq!(
                    &actual,
                    expected_bytes,
                    "fork `{}` file `{}` diverged from oracle (sibling/source isolation breach)",
                    fork_id,
                    rel
                );
            }
        }

        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 24,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_fork_manager_cow_lifecycle_and_isolation_state_machine(
        mask_salt in arb_salt(),
        actions in proptest::collection::vec(arb_fork_manager_action(), 8..=24),
    ) {
        let ws = tempdir().expect("tempdir");
        let state_dir = ws.path().join("state");
        let source_dir = ws.path().join("source");
        let target_root = ws.path().join("forks");
        fs::create_dir_all(source_dir.join("nested")).expect("create source");
        fs::create_dir_all(&target_root).expect("create target_root");

        let backend = detect_workspace_backend(ws.path());
        let mgr = ForkManager::new(&state_dir)
            .expect("init ForkManager")
            .with_allow_unsealed(true);
        let masker = ShadowMasker::new(&mask_salt);
        let mut oracle = ForkManagerOracle::default();

        // Seed an initial file so forks always have at least one tracked file.
        let initial_bytes = b"initial-golden-parent-state\n".to_vec();
        fs::write(source_dir.join(WORKSPACE_FILES[0]), &initial_bytes).expect("seed source");
        oracle
            .source_files
            .insert(WORKSPACE_FILES[0].to_string(), initial_bytes);

        for action in actions {
            match action {
                ForkManagerAction::WriteSourceFile { file_idx, bytes } => {
                    let rel = WORKSPACE_FILES[file_idx];
                    let path = source_dir.join(rel);
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent).expect("create source parent");
                    }
                    fs::write(&path, &bytes).expect("write source file");
                    oracle.source_files.insert(rel.to_string(), bytes);
                }

                ForkManagerAction::CreateFork { slot, mask_pii } => {
                    let fork_id = ForkManagerOracle::fork_id_for_slot(slot);
                    let spec = ForkSpec {
                        fork_id: fork_id.clone(),
                        source_dir: source_dir.to_string_lossy().into_owned(),
                        target_root: target_root.to_string_lossy().into_owned(),
                        backend,
                        mask_pii,
                        mask_salt: mask_salt.clone(),
                        virtual_time_offset_sec: 0,
                        db_port: None,
                        egress_stub_endpoint: None,
                    };

                    if oracle.active_forks.contains_key(&fork_id) {
                        let err = mgr
                            .create_fork(&spec)
                            .expect_err("duplicate fork creation must fail");
                        prop_assert!(
                            matches!(err, ForkError::ForkAlreadyExists(_)),
                            "expected ForkAlreadyExists for `{fork_id}`, got {err:?}"
                        );
                    } else {
                        let handle = mgr
                            .create_fork(&spec)
                            .map_err(|e| TestCaseError::fail(format!("create_fork `{fork_id}`: {e}")))?;
                        prop_assert_eq!(&handle.fork_id, &fork_id);
                        prop_assert_eq!(Path::new(&handle.source_dir), source_dir.as_path());
                        let expected_fork_dir = target_root.join(&fork_id);
                        prop_assert_eq!(Path::new(&handle.fork_dir), expected_fork_dir.as_path());
                        prop_assert_eq!(handle.masking.is_some(), mask_pii);

                        let mut fork_files = BTreeMap::new();
                        for (rel, raw_bytes) in &oracle.source_files {
                            let expected_bytes = if mask_pii {
                                ForkManagerOracle::expected_masked_bytes(rel, raw_bytes, &masker)
                            } else {
                                raw_bytes.clone()
                            };
                            fork_files.insert(rel.clone(), expected_bytes);
                        }

                        oracle.active_forks.insert(
                            fork_id.clone(),
                            OracleForkState {
                                fork_id,
                                fork_dir: expected_fork_dir,
                                mask_pii,
                                files: fork_files,
                            },
                        );
                    }
                }

                ForkManagerAction::MutateForkFile {
                    slot,
                    file_idx,
                    bytes,
                } => {
                    let fork_id = ForkManagerOracle::fork_id_for_slot(slot);
                    let rel = WORKSPACE_FILES[file_idx];
                    if let Some(fork_state) = oracle.active_forks.get_mut(&fork_id) {
                        let target_path = fork_state.fork_dir.join(rel);
                        if let Some(parent) = target_path.parent() {
                            fs::create_dir_all(parent).expect("create fork parent");
                        }
                        fs::write(&target_path, &bytes).expect("mutate fork file");
                        fork_state.files.insert(rel.to_string(), bytes);
                    } else {
                        // Inactive slot must not have a lingering fork directory on disk.
                        prop_assert!(!target_root.join(&fork_id).exists());
                    }
                }

                ForkManagerAction::ReadSourceFile { file_idx } => {
                    let rel = WORKSPACE_FILES[file_idx];
                    let path = source_dir.join(rel);
                    match oracle.source_files.get(rel) {
                        Some(expected) => {
                            let actual = fs::read(&path).expect("read existing source file");
                            prop_assert_eq!(&actual, expected);
                        }
                        None => {
                            prop_assert!(!path.exists());
                        }
                    }
                }

                ForkManagerAction::ListForks => {
                    let listed = mgr.list_forks().expect("list_forks");
                    prop_assert_eq!(listed.len(), oracle.active_forks.len());
                    for (handle, (expected_id, expected_state)) in
                        listed.iter().zip(oracle.active_forks.iter())
                    {
                        prop_assert_eq!(&handle.fork_id, expected_id);
                        prop_assert_eq!(
                            Path::new(&handle.fork_dir),
                            expected_state.fork_dir.as_path()
                        );
                    }
                }

                ForkManagerAction::GetFork { slot } => {
                    let fork_id = ForkManagerOracle::fork_id_for_slot(slot);
                    let actual = mgr.get_fork(&fork_id).expect("get_fork");
                    match oracle.active_forks.get(&fork_id) {
                        Some(expected) => {
                            let handle = actual.expect("expected active fork from get_fork");
                            prop_assert_eq!(&handle.fork_id, &expected.fork_id);
                            prop_assert_eq!(Path::new(&handle.fork_dir), expected.fork_dir.as_path());
                        }
                        None => {
                            prop_assert!(actual.is_none(), "expected None for inactive `{fork_id}`");
                        }
                    }
                }

                ForkManagerAction::DestroyFork { slot } => {
                    let fork_id = ForkManagerOracle::fork_id_for_slot(slot);
                    let removed = mgr.destroy_fork(&fork_id).expect("destroy_fork");
                    let existed = oracle.active_forks.remove(&fork_id).is_some();
                    prop_assert_eq!(removed, existed);
                    prop_assert!(
                        !target_root.join(&fork_id).exists(),
                        "destroyed fork directory `{fork_id}` must be removed"
                    );
                    prop_assert!(
                        mgr.get_fork(&fork_id).expect("get after destroy").is_none(),
                        "destroyed fork metadata `{fork_id}` must be removed"
                    );
                }

                ForkManagerAction::DestroyNonexistent { id_suffix } => {
                    let ghost_id = format!("nonexistent-ghost-{id_suffix}");
                    let removed = mgr
                        .destroy_fork(&ghost_id)
                        .expect("destroy nonexistent fork");
                    prop_assert!(!removed);
                }
            }

            oracle.verify_all_invariants(&mgr, &state_dir, &source_dir)?;
        }
    }
}

// ===========================================================================
// 2. Live SQLite CoW Fork & Deterministic PII Masking State Machine
// ===========================================================================

const SQLITE_FORK_SLOTS: usize = 3;

#[derive(Debug, Clone)]
struct OracleUser {
    email: String,
    phone: String,
    ssn: String,
    stripe_token: String,
    api_key: String,
    note: String,
}

#[derive(Debug, Clone)]
struct OracleOrder {
    order_id: i64,
    user_email: String,
    contact_phone: String,
    memo: String,
}

#[derive(Debug, Clone)]
struct OracleAuditLog {
    log_id: i64,
    actor_email: String,
    payload: String,
}

#[derive(Debug, Clone)]
enum SqliteMbtAction {
    InsertUser {
        email: String,
        phone: String,
        ssn: String,
        stripe_token: String,
        api_key: String,
        note: String,
    },
    InsertOrder {
        user_pick: usize,
        contact_phone: String,
        memo: String,
    },
    InsertAuditLog {
        user_pick: usize,
        extra_phone: String,
        extra_token: String,
        note: String,
    },
    CreateAndMaskFork {
        slot: usize,
        use_alt_salt: bool,
    },
    RemaskFork {
        slot: usize,
    },
    MutateForkDb {
        slot: usize,
        new_note: String,
    },
    VerifyFork {
        slot: usize,
    },
    DestroyFork {
        slot: usize,
    },
}

fn arb_opaque_api_key() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9]{12,20}".prop_map(|s| format!("opaque_key_{s}"))
}

fn arb_sqlite_mbt_action() -> impl Strategy<Value = SqliteMbtAction> {
    prop_oneof![
        4 => (
            arb_email(),
            arb_us_phone(),
            arb_ssn(),
            arb_secret_token(),
            arb_opaque_api_key(),
            arb_safe_plain_word(),
        )
            .prop_map(|(email, phone, ssn, stripe_token, api_key, note)| {
                SqliteMbtAction::InsertUser {
                    email,
                    phone,
                    ssn,
                    stripe_token,
                    api_key,
                    note,
                }
            }),
        4 => (0usize..8usize, arb_us_phone(), arb_safe_plain_word()).prop_map(
            |(user_pick, contact_phone, memo)| SqliteMbtAction::InsertOrder {
                user_pick,
                contact_phone,
                memo,
            },
        ),
        3 => (
            0usize..8usize,
            arb_us_phone(),
            arb_secret_token(),
            arb_safe_plain_word(),
        )
            .prop_map(|(user_pick, extra_phone, extra_token, note)| {
                SqliteMbtAction::InsertAuditLog {
                    user_pick,
                    extra_phone,
                    extra_token,
                    note,
                }
            }),
        4 => (0..SQLITE_FORK_SLOTS, any::<bool>()).prop_map(|(slot, use_alt_salt)| {
            SqliteMbtAction::CreateAndMaskFork { slot, use_alt_salt }
        }),
        2 => (0..SQLITE_FORK_SLOTS).prop_map(|slot| SqliteMbtAction::RemaskFork { slot }),
        3 => (0..SQLITE_FORK_SLOTS, arb_safe_plain_word())
            .prop_map(|(slot, new_note)| SqliteMbtAction::MutateForkDb { slot, new_note }),
        3 => (0..SQLITE_FORK_SLOTS).prop_map(|slot| SqliteMbtAction::VerifyFork { slot }),
        2 => (0..SQLITE_FORK_SLOTS).prop_map(|slot| SqliteMbtAction::DestroyFork { slot }),
    ]
}

#[derive(Debug, Clone)]
struct OracleSqliteForkSnapshot {
    fork_id: String,
    fork_db_path: PathBuf,
    salt: String,
    users: BTreeMap<String, OracleUser>,
    orders: Vec<OracleOrder>,
    audit_logs: Vec<OracleAuditLog>,
    raw_pii_literals: Vec<String>,
}

#[derive(Debug, Default)]
struct SqliteMaskingOracle {
    users: BTreeMap<String, OracleUser>,
    orders: Vec<OracleOrder>,
    audit_logs: Vec<OracleAuditLog>,
    next_order_id: i64,
    next_log_id: i64,
    active_forks: BTreeMap<usize, OracleSqliteForkSnapshot>,
}

impl SqliteMaskingOracle {
    fn init_source_db(db_path: &Path) -> Connection {
        let conn = Connection::open(db_path).expect("open source sqlite");
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE users (
                 email TEXT PRIMARY KEY,
                 phone TEXT NOT NULL,
                 ssn TEXT NOT NULL,
                 stripe_token TEXT NOT NULL,
                 api_key TEXT NOT NULL,
                 note TEXT NOT NULL
             );
             CREATE TABLE orders (
                 order_id INTEGER PRIMARY KEY,
                 user_email TEXT NOT NULL REFERENCES users(email),
                 contact_phone TEXT NOT NULL,
                 memo TEXT NOT NULL
             );
             CREATE TABLE audit_logs (
                 log_id INTEGER PRIMARY KEY,
                 actor_email TEXT NOT NULL REFERENCES users(email),
                 payload TEXT NOT NULL
             );",
        )
        .expect("create sqlite schema");
        conn
    }

    fn collect_raw_pii_literals(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for u in self.users.values() {
            set.insert(u.email.clone());
            set.insert(u.phone.clone());
            set.insert(u.ssn.clone());
            set.insert(u.stripe_token.clone());
            set.insert(u.api_key.clone());
        }
        for o in &self.orders {
            set.insert(o.user_email.clone());
            set.insert(o.contact_phone.clone());
        }
        for l in &self.audit_logs {
            set.insert(l.actor_email.clone());
        }
        set.into_iter().collect()
    }

    fn verify_source_untouched(&self, source_db_path: &Path) -> Result<(), TestCaseError> {
        let conn = Connection::open(source_db_path)
            .map_err(|e| TestCaseError::fail(format!("open source db: {e}")))?;

        let mut stmt = conn
            .prepare(
                "SELECT email, phone, ssn, stripe_token, api_key, note FROM users ORDER BY email",
            )
            .map_err(|e| TestCaseError::fail(format!("prepare source users: {e}")))?;
        let actual_users: Vec<(String, String, String, String, String, String)> = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            })
            .map_err(|e| TestCaseError::fail(format!("query source users: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| TestCaseError::fail(format!("collect source users: {e}")))?;

        let expected_users: Vec<(String, String, String, String, String, String)> = self
            .users
            .values()
            .map(|u| {
                (
                    u.email.clone(),
                    u.phone.clone(),
                    u.ssn.clone(),
                    u.stripe_token.clone(),
                    u.api_key.clone(),
                    u.note.clone(),
                )
            })
            .collect();
        prop_assert_eq!(
            actual_users,
            expected_users,
            "source SQLite `users` table was mutated by a fork"
        );

        let order_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM orders", [], |r| r.get(0))
            .map_err(|e| TestCaseError::fail(format!("count source orders: {e}")))?;
        prop_assert_eq!(order_count as usize, self.orders.len());

        let log_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))
            .map_err(|e| TestCaseError::fail(format!("count source audit_logs: {e}")))?;
        prop_assert_eq!(log_count as usize, self.audit_logs.len());

        Ok(())
    }

    fn verify_fork_snapshot(&self, snap: &OracleSqliteForkSnapshot) -> Result<(), TestCaseError> {
        let masker = ShadowMasker::new(&snap.salt);
        let conn = Connection::open(&snap.fork_db_path)
            .map_err(|e| TestCaseError::fail(format!("open fork db: {e}")))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")
            .map_err(|e| TestCaseError::fail(format!("enable FK on fork db: {e}")))?;

        // 1. PRAGMA foreign_key_check must report 0 violations.
        let mut fk_stmt = conn
            .prepare("PRAGMA foreign_key_check;")
            .map_err(|e| TestCaseError::fail(format!("prepare fk check: {e}")))?;
        let mut fk_rows = fk_stmt
            .query([])
            .map_err(|e| TestCaseError::fail(format!("run fk check: {e}")))?;
        prop_assert!(
            fk_rows
                .next()
                .map_err(|e| TestCaseError::fail(format!("step fk check: {e}")))?
                .is_none(),
            "PRAGMA foreign_key_check reported violations in fork `{}`",
            snap.fork_id
        );

        // 2. Verify every user row matches deterministic oracle masking and preserves non-PII note.
        let mut user_stmt = conn
            .prepare("SELECT email, phone, ssn, stripe_token, api_key, note FROM users")
            .map_err(|e| TestCaseError::fail(format!("prepare fork users: {e}")))?;
        let actual_users: BTreeMap<String, (String, String, String, String, String)> = user_stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    (
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ),
                ))
            })
            .map_err(|e| TestCaseError::fail(format!("query fork users: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| TestCaseError::fail(format!("collect fork users: {e}")))?;

        prop_assert_eq!(actual_users.len(), snap.users.len());
        for raw_user in snap.users.values() {
            let expected_email = masker.mask_str(&raw_user.email).0;
            let expected_phone = masker.mask_str(&raw_user.phone).0;
            let expected_ssn = masker.mask_str(&raw_user.ssn).0;
            let expected_tok = masker.mask_str(&raw_user.stripe_token).0;
            let expected_api_key = masker.scrub_token(&raw_user.api_key);

            let row = actual_users.get(&expected_email).ok_or_else(|| {
                TestCaseError::fail(format!(
                    "expected masked email `{expected_email}` not found in fork `{}`",
                    snap.fork_id
                ))
            })?;
            prop_assert_eq!(&row.0, &expected_phone);
            prop_assert_eq!(&row.1, &expected_ssn);
            prop_assert_eq!(&row.2, &expected_tok);
            prop_assert_eq!(&row.3, &expected_api_key);
            prop_assert_eq!(&row.4, &raw_user.note);
        }

        // 3. Verify FK JOIN referential integrity for `orders` and `audit_logs`.
        let joined_orders: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM orders o JOIN users u ON o.user_email = u.email",
                [],
                |r| r.get(0),
            )
            .map_err(|e| TestCaseError::fail(format!("join orders: {e}")))?;
        prop_assert_eq!(
            joined_orders as usize,
            snap.orders.len(),
            "FK join between masked `orders` and `users` lost rows"
        );

        let mut order_stmt = conn
            .prepare(
                "SELECT order_id, user_email, contact_phone, memo FROM orders ORDER BY order_id",
            )
            .map_err(|e| TestCaseError::fail(format!("prepare fork orders: {e}")))?;
        let actual_orders: Vec<(i64, String, String, String)> = order_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .map_err(|e| TestCaseError::fail(format!("query fork orders: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| TestCaseError::fail(format!("collect fork orders: {e}")))?;

        prop_assert_eq!(actual_orders.len(), snap.orders.len());
        for (actual, raw_order) in actual_orders.iter().zip(snap.orders.iter()) {
            prop_assert_eq!(actual.0, raw_order.order_id);
            prop_assert_eq!(&actual.1, &masker.mask_str(&raw_order.user_email).0);
            prop_assert_eq!(&actual.2, &masker.mask_str(&raw_order.contact_phone).0);
            prop_assert_eq!(&actual.3, &raw_order.memo);
        }

        let joined_logs: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM audit_logs a JOIN users u ON a.actor_email = u.email",
                [],
                |r| r.get(0),
            )
            .map_err(|e| TestCaseError::fail(format!("join audit_logs: {e}")))?;
        prop_assert_eq!(
            joined_logs as usize,
            snap.audit_logs.len(),
            "FK join between masked `audit_logs` and `users` lost rows"
        );

        let mut log_stmt = conn
            .prepare("SELECT log_id, actor_email, payload FROM audit_logs ORDER BY log_id")
            .map_err(|e| TestCaseError::fail(format!("prepare fork logs: {e}")))?;
        let actual_logs: Vec<(i64, String, String)> = log_stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| TestCaseError::fail(format!("query fork logs: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| TestCaseError::fail(format!("collect fork logs: {e}")))?;

        prop_assert_eq!(actual_logs.len(), snap.audit_logs.len());
        for (actual, raw_log) in actual_logs.iter().zip(snap.audit_logs.iter()) {
            prop_assert_eq!(actual.0, raw_log.log_id);
            prop_assert_eq!(&actual.1, &masker.mask_str(&raw_log.actor_email).0);
            prop_assert_eq!(&actual.2, &masker.mask_str(&raw_log.payload).0);
        }

        // 4. Zero raw PII leaks anywhere in raw SQLite bytes on disk (VACUUM wipes freelist/overflow pages).
        let raw_db_bytes = fs::read(&snap.fork_db_path)
            .map_err(|e| TestCaseError::fail(format!("read fork db bytes: {e}")))?;
        let raw_db_lossy = String::from_utf8_lossy(&raw_db_bytes);
        for pii in &snap.raw_pii_literals {
            prop_assert!(
                !raw_db_lossy.contains(pii.as_str()),
                "raw PII literal `{pii}` leaked into masked SQLite file bytes for `{}`",
                snap.fork_id
            );
        }

        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 20,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_live_sqlite_cow_fork_and_deterministic_pii_masking(
        salt_primary in arb_salt(),
        salt_alt in arb_salt(),
        actions in proptest::collection::vec(arb_sqlite_mbt_action(), 8..=20),
    ) {
        prop_assume!(salt_primary != salt_alt);

        let ws = tempdir().expect("tempdir");
        let state_dir = ws.path().join("state");
        let source_dir = ws.path().join("source");
        let target_root = ws.path().join("forks");
        fs::create_dir_all(&source_dir).expect("create source");
        fs::create_dir_all(&target_root).expect("create target_root");

        let backend = detect_workspace_backend(ws.path());
        let source_db_path = source_dir.join("app.sqlite3");
        let source_conn = SqliteMaskingOracle::init_source_db(&source_db_path);

        let mgr = ForkManager::new(&state_dir)
            .expect("init ForkManager")
            .with_allow_unsealed(true);
        let mut oracle = SqliteMaskingOracle {
            next_order_id: 1,
            next_log_id: 1,
            ..Default::default()
        };

        for action in actions {
            match action {
                SqliteMbtAction::InsertUser {
                    email,
                    phone,
                    ssn,
                    stripe_token,
                    api_key,
                    note,
                } => {
                    if !oracle.users.contains_key(&email) {
                        source_conn
                            .execute(
                                "INSERT INTO users (email, phone, ssn, stripe_token, api_key, note) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                                params![email, phone, ssn, stripe_token, api_key, note],
                            )
                            .expect("insert user into source db");
                        oracle.users.insert(
                            email.clone(),
                            OracleUser {
                                email,
                                phone,
                                ssn,
                                stripe_token,
                                api_key,
                                note,
                            },
                        );
                    }
                }

                SqliteMbtAction::InsertOrder {
                    user_pick,
                    contact_phone,
                    memo,
                } => {
                    if !oracle.users.is_empty() {
                        let emails: Vec<&String> = oracle.users.keys().collect();
                        let user_email = emails[user_pick % emails.len()].clone();
                        let order_id = oracle.next_order_id;
                        oracle.next_order_id += 1;

                        source_conn
                            .execute(
                                "INSERT INTO orders (order_id, user_email, contact_phone, memo) VALUES (?1, ?2, ?3, ?4)",
                                params![order_id, user_email, contact_phone, memo],
                            )
                            .expect("insert order into source db");
                        oracle.orders.push(OracleOrder {
                            order_id,
                            user_email,
                            contact_phone,
                            memo,
                        });
                    }
                }

                SqliteMbtAction::InsertAuditLog {
                    user_pick,
                    extra_phone,
                    extra_token,
                    note,
                } => {
                    if !oracle.users.is_empty() {
                        let emails: Vec<&String> = oracle.users.keys().collect();
                        let actor_email = emails[user_pick % emails.len()].clone();
                        let log_id = oracle.next_log_id;
                        oracle.next_log_id += 1;
                        let payload = format!(
                            "event={note} actor={actor_email} cb={extra_phone} tok={extra_token}"
                        );

                        source_conn
                            .execute(
                                "INSERT INTO audit_logs (log_id, actor_email, payload) VALUES (?1, ?2, ?3)",
                                params![log_id, actor_email, payload],
                            )
                            .expect("insert audit_log into source db");
                        oracle.audit_logs.push(OracleAuditLog {
                            log_id,
                            actor_email,
                            payload,
                        });
                    }
                }

                SqliteMbtAction::CreateAndMaskFork { slot, use_alt_salt } => {
                    let fork_id = format!("sql-slot-{slot}");
                    let salt = if use_alt_salt {
                        salt_alt.clone()
                    } else {
                        salt_primary.clone()
                    };

                    if oracle.active_forks.contains_key(&slot) {
                        // Destroy existing fork in slot first to cycle cleanly, or verify duplicate error.
                        let dup_spec = ForkSpec {
                            fork_id: fork_id.clone(),
                            source_dir: source_dir.to_string_lossy().into_owned(),
                            target_root: target_root.to_string_lossy().into_owned(),
                            backend,
                            mask_pii: true,
                            mask_salt: salt,
                            virtual_time_offset_sec: 0,
                            db_port: None,
                            egress_stub_endpoint: None,
                        };
                        let err = mgr
                            .create_fork(&dup_spec)
                            .expect_err("duplicate sqlite fork must fail");
                        prop_assert!(matches!(err, ForkError::ForkAlreadyExists(_)));
                    } else {
                        let spec = ForkSpec {
                            fork_id: fork_id.clone(),
                            source_dir: source_dir.to_string_lossy().into_owned(),
                            target_root: target_root.to_string_lossy().into_owned(),
                            backend,
                            mask_pii: true,
                            mask_salt: salt.clone(),
                            virtual_time_offset_sec: 0,
                            db_port: None,
                            egress_stub_endpoint: None,
                        };
                        let handle = mgr
                            .create_fork(&spec)
                            .map_err(|e| TestCaseError::fail(format!("create sqlite fork: {e}")))?;
                        let fork_db_path = PathBuf::from(&handle.fork_dir).join("app.sqlite3");
                        prop_assert!(fork_db_path.is_file());

                        let snap = OracleSqliteForkSnapshot {
                            fork_id,
                            fork_db_path,
                            salt,
                            users: oracle.users.clone(),
                            orders: oracle.orders.clone(),
                            audit_logs: oracle.audit_logs.clone(),
                            raw_pii_literals: oracle.collect_raw_pii_literals(),
                        };
                        oracle.verify_fork_snapshot(&snap)?;
                        oracle.active_forks.insert(slot, snap);
                    }
                }

                SqliteMbtAction::RemaskFork { slot } => {
                    if let Some(snap) = oracle.active_forks.get(&slot) {
                        let masker = ShadowMasker::new(&snap.salt);
                        let report = mask_sqlite_file(&snap.fork_db_path, &masker)
                            .map_err(|e| TestCaseError::fail(format!("remask sqlite fork: {e}")))?;
                        prop_assert_eq!(
                            report.fields_masked,
                            0,
                            "re-masking an already masked SQLite fork must mask 0 additional fields"
                        );
                        prop_assert_eq!(
                            report.secrets_scrubbed,
                            0,
                            "re-masking an already masked SQLite fork must scrub 0 additional secrets"
                        );
                        oracle.verify_fork_snapshot(snap)?;
                    }
                }

                SqliteMbtAction::MutateForkDb { slot, new_note } => {
                    if let Some(snap) = oracle.active_forks.get_mut(&slot) {
                        if !snap.users.is_empty() {
                            let conn = Connection::open(&snap.fork_db_path)
                                .expect("open fork db for mutation");
                            conn.execute("UPDATE users SET note = ?1", [&new_note])
                                .expect("mutate note in fork db");
                            for u in snap.users.values_mut() {
                                u.note = new_note.clone();
                            }
                        }
                    }
                    // Verify all sibling forks remain completely unaffected by this fork's SQLite write.
                    for (other_slot, other_snap) in &oracle.active_forks {
                        if *other_slot != slot {
                            oracle.verify_fork_snapshot(other_snap)?;
                        }
                    }
                }

                SqliteMbtAction::VerifyFork { slot } => {
                    if let Some(snap) = oracle.active_forks.get(&slot) {
                        oracle.verify_fork_snapshot(snap)?;
                    }
                }

                SqliteMbtAction::DestroyFork { slot } => {
                    let fork_id = format!("sql-slot-{slot}");
                    let removed = mgr.destroy_fork(&fork_id).expect("destroy sqlite fork");
                    let existed = oracle.active_forks.remove(&slot).is_some();
                    prop_assert_eq!(removed, existed);
                }
            }

            // Source DB must NEVER be mutated by any fork creation, masking, or teardown.
            oracle.verify_source_untouched(&source_db_path)?;
        }

        // Cross-fork determinism & salt-sensitivity check if 2+ forks remain with users.
        let active: Vec<&OracleSqliteForkSnapshot> = oracle.active_forks.values().collect();
        for pair in active.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let shared_emails: Vec<&String> = a
                .users
                .keys()
                .filter(|k| b.users.contains_key(*k))
                .collect();
            if let Some(raw_email) = shared_emails.first() {
                let conn_a = Connection::open(&a.fork_db_path).expect("open fork a");
                let conn_b = Connection::open(&b.fork_db_path).expect("open fork b");
                let masked_a = ShadowMasker::new(&a.salt).mask_str(raw_email).0;
                let masked_b = ShadowMasker::new(&b.salt).mask_str(raw_email).0;
                let exists_a: i64 = conn_a
                    .query_row("SELECT COUNT(*) FROM users WHERE email = ?1", [&masked_a], |r| r.get(0))
                    .expect("query fork a");
                let exists_b: i64 = conn_b
                    .query_row("SELECT COUNT(*) FROM users WHERE email = ?1", [&masked_b], |r| r.get(0))
                    .expect("query fork b");
                prop_assert_eq!(exists_a, 1);
                prop_assert_eq!(exists_b, 1);
                if a.salt == b.salt {
                    prop_assert_eq!(&masked_a, &masked_b);
                } else {
                    prop_assert_ne!(&masked_a, &masked_b);
                }
            }
        }
    }
}

// ===========================================================================
// 3. ShadowMasker / Stream Masking State Machine
// ===========================================================================

#[derive(Debug, Clone)]
enum StreamItem {
    Email(usize),
    EmailUpper(usize),
    Phone(usize),
    Ssn(usize),
    SecretToken(usize),
    Plain(String),
}

#[derive(Debug, Clone)]
enum StreamMaskAction {
    MaskMixedChunk { items: Vec<StreamItem> },
    RemaskPrevious { chunk_pick: usize },
    CrossSaltCheck { chunk_pick: usize },
    ConcatTwoChunks { left_pick: usize, right_pick: usize },
}

fn arb_stream_item() -> impl Strategy<Value = StreamItem> {
    // Pool indices 0..4 ensure entities repeat frequently across chunks.
    prop_oneof![
        3 => (0usize..4usize).prop_map(StreamItem::Email),
        2 => (0usize..4usize).prop_map(StreamItem::EmailUpper),
        3 => (0usize..4usize).prop_map(StreamItem::Phone),
        3 => (0usize..4usize).prop_map(StreamItem::Ssn),
        3 => (0usize..4usize).prop_map(StreamItem::SecretToken),
        2 => arb_safe_plain_word().prop_map(StreamItem::Plain),
    ]
}

fn arb_stream_mask_action() -> impl Strategy<Value = StreamMaskAction> {
    prop_oneof![
        5 => proptest::collection::vec(arb_stream_item(), 1..=6)
            .prop_map(|items| StreamMaskAction::MaskMixedChunk { items }),
        2 => (0usize..16usize).prop_map(|chunk_pick| StreamMaskAction::RemaskPrevious { chunk_pick }),
        2 => (0usize..16usize).prop_map(|chunk_pick| StreamMaskAction::CrossSaltCheck { chunk_pick }),
        2 => (0usize..16usize, 0usize..16usize)
            .prop_map(|(left_pick, right_pick)| StreamMaskAction::ConcatTwoChunks { left_pick, right_pick }),
    ]
}

#[derive(Debug, Clone)]
struct RecordedChunk {
    raw: String,
    masked: String,
    fields: usize,
    secrets: usize,
}

/// Independent oracle tracking consistent cross-chunk token mappings for `ShadowMasker`.
#[derive(Debug, Default)]
struct StreamMaskingOracle {
    email_map: BTreeMap<String, String>,
    phone_map: BTreeMap<String, String>,
    ssn_map: BTreeMap<String, String>,
    secret_map: BTreeMap<String, String>,
    history: Vec<RecordedChunk>,
}

impl StreamMaskingOracle {
    fn check_and_record_mapping(
        map: &mut BTreeMap<String, String>,
        raw_key: &str,
        masked_val: &str,
        kind: &str,
    ) -> Result<(), TestCaseError> {
        prop_assert_ne!(raw_key, masked_val, "{} `{}` was not masked", kind, raw_key);
        if let Some(prev) = map.get(raw_key) {
            prop_assert_eq!(
                prev.as_str(),
                masked_val,
                "inconsistent cross-chunk mapping for {} `{}`",
                kind,
                raw_key
            );
        } else {
            map.insert(raw_key.to_string(), masked_val.to_string());
        }
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 96,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    #[test]
    fn mbt_shadow_masker_stream_masking_state_machine(
        salt in arb_salt(),
        other_salt in arb_salt(),
        emails in proptest::collection::vec(arb_email(), 4),
        phones in proptest::collection::vec(arb_us_phone(), 4),
        ssns in proptest::collection::vec(arb_ssn(), 4),
        secrets in proptest::collection::vec(arb_secret_token(), 4),
        actions in proptest::collection::vec(arb_stream_mask_action(), 10..=28),
    ) {
        prop_assume!(salt != other_salt);

        let masker = ShadowMasker::new(&salt);
        let masker_clone = ShadowMasker::new(&salt);
        let other_masker = ShadowMasker::new(&other_salt);
        let mut oracle = StreamMaskingOracle::default();

        for action in actions {
            match action {
                StreamMaskAction::MaskMixedChunk { items } => {
                    let mut raw_parts = Vec::with_capacity(items.len());
                    let mut expected_fields = 0usize;
                    let mut expected_secrets = 0usize;

                    for (idx, item) in items.iter().enumerate() {
                        match item {
                            StreamItem::Email(i) => {
                                raw_parts.push(format!("e{idx}={}", emails[*i]));
                                expected_fields += 1;
                            }
                            StreamItem::EmailUpper(i) => {
                                raw_parts.push(format!("e{idx}={}", emails[*i].to_ascii_uppercase()));
                                expected_fields += 1;
                            }
                            StreamItem::Phone(i) => {
                                raw_parts.push(format!("p{idx}={}", phones[*i]));
                                expected_fields += 1;
                            }
                            StreamItem::Ssn(i) => {
                                raw_parts.push(format!("s{idx}={}", ssns[*i]));
                                expected_fields += 1;
                            }
                            StreamItem::SecretToken(i) => {
                                raw_parts.push(format!("k{idx}={}", secrets[*i]));
                                expected_secrets += 1;
                            }
                            StreamItem::Plain(word) => {
                                raw_parts.push(format!("w{idx}={word}"));
                            }
                        }
                    }

                    let raw_chunk = raw_parts.join(" | ");
                    let (masked_1, fields_1, secrets_1) = masker.mask_str(&raw_chunk);
                    let (masked_2, fields_2, secrets_2) = masker_clone.mask_str(&raw_chunk);

                    // 1. Determinism across masker instances with same salt.
                    prop_assert_eq!(&masked_1, &masked_2);
                    prop_assert_eq!(fields_1, fields_2);
                    prop_assert_eq!(secrets_1, secrets_2);
                    prop_assert_eq!(fields_1, expected_fields);
                    prop_assert_eq!(secrets_1, expected_secrets);

                    // 2. Parse masked chunk segments back and verify zero raw PII survival,
                    // non-PII preservation, and consistent cross-chunk token mapping.
                    let masked_parts: Vec<&str> = masked_1.split(" | ").collect();
                    prop_assert_eq!(masked_parts.len(), items.len());

                    for (idx, (item, segment)) in items.iter().zip(masked_parts.iter()).enumerate() {
                        match item {
                            StreamItem::Email(i) | StreamItem::EmailUpper(i) => {
                                let raw_email = &emails[*i];
                                let raw_upper = raw_email.to_ascii_uppercase();
                                prop_assert!(
                                    !masked_1.contains(raw_email.as_str())
                                        && !masked_1.contains(raw_upper.as_str()),
                                    "raw email `{raw_email}` survived in `{masked_1}`"
                                );
                                let val = segment
                                    .strip_prefix(&format!("e{idx}="))
                                    .ok_or_else(|| TestCaseError::fail("missing email prefix"))?;
                                prop_assert!(val.ends_with("@masked.invalid"));
                                StreamMaskingOracle::check_and_record_mapping(
                                    &mut oracle.email_map,
                                    &raw_email.to_ascii_lowercase(),
                                    val,
                                    "email",
                                )?;
                            }
                            StreamItem::Phone(i) => {
                                let raw_phone = &phones[*i];
                                prop_assert!(
                                    !masked_1.contains(raw_phone.as_str()),
                                    "raw phone `{raw_phone}` survived in `{masked_1}`"
                                );
                                let val = segment
                                    .strip_prefix(&format!("p{idx}="))
                                    .ok_or_else(|| TestCaseError::fail("missing phone prefix"))?;
                                prop_assert!(val.starts_with("+1-555-"));
                                StreamMaskingOracle::check_and_record_mapping(
                                    &mut oracle.phone_map,
                                    raw_phone,
                                    val,
                                    "phone",
                                )?;
                            }
                            StreamItem::Ssn(i) => {
                                let raw_ssn = &ssns[*i];
                                prop_assert!(
                                    !masked_1.contains(raw_ssn.as_str()),
                                    "raw SSN `{raw_ssn}` survived in `{masked_1}`"
                                );
                                let val = segment
                                    .strip_prefix(&format!("s{idx}="))
                                    .ok_or_else(|| TestCaseError::fail("missing ssn prefix"))?;
                                prop_assert!(val.starts_with('9') && &val[3..7] == "-00-");
                                StreamMaskingOracle::check_and_record_mapping(
                                    &mut oracle.ssn_map,
                                    raw_ssn,
                                    val,
                                    "ssn",
                                )?;
                            }
                            StreamItem::SecretToken(i) => {
                                let raw_tok = &secrets[*i];
                                prop_assert!(
                                    !masked_1.contains(raw_tok.as_str()),
                                    "raw token `{raw_tok}` survived in `{masked_1}`"
                                );
                                let val = segment
                                    .strip_prefix(&format!("k{idx}="))
                                    .ok_or_else(|| TestCaseError::fail("missing token prefix"))?;
                                prop_assert!(val.starts_with("SCRUBBED_"));
                                StreamMaskingOracle::check_and_record_mapping(
                                    &mut oracle.secret_map,
                                    raw_tok,
                                    val,
                                    "secret",
                                )?;
                            }
                            StreamItem::Plain(word) => {
                                prop_assert_eq!(*segment, format!("w{idx}={word}"));
                            }
                        }
                    }

                    oracle.history.push(RecordedChunk {
                        raw: raw_chunk,
                        masked: masked_1,
                        fields: fields_1,
                        secrets: secrets_1,
                    });
                }

                StreamMaskAction::RemaskPrevious { chunk_pick } => {
                    if !oracle.history.is_empty() {
                        let rec = &oracle.history[chunk_pick % oracle.history.len()];
                        let (remasked, fields, secrets) = masker.mask_str(&rec.masked);
                        prop_assert_eq!(
                            &remasked,
                            &rec.masked,
                            "re-masking must be strictly idempotent"
                        );
                        prop_assert_eq!(fields, 0);
                        prop_assert_eq!(secrets, 0);
                    }
                }

                StreamMaskAction::CrossSaltCheck { chunk_pick } => {
                    if !oracle.history.is_empty() {
                        let rec = &oracle.history[chunk_pick % oracle.history.len()];
                        let (other_masked, other_fields, other_secrets) =
                            other_masker.mask_str(&rec.raw);
                        prop_assert_eq!(other_fields, rec.fields);
                        prop_assert_eq!(other_secrets, rec.secrets);
                        if rec.fields > 0 || rec.secrets > 0 {
                            prop_assert_ne!(
                                &other_masked,
                                &rec.masked,
                                "distinct salts must produce distinct masked stream chunks"
                            );
                        } else {
                            prop_assert_eq!(&other_masked, &rec.masked);
                        }
                    }
                }

                StreamMaskAction::ConcatTwoChunks {
                    left_pick,
                    right_pick,
                } => {
                    if !oracle.history.is_empty() {
                        let left = &oracle.history[left_pick % oracle.history.len()];
                        let right = &oracle.history[right_pick % oracle.history.len()];
                        let combined_raw = format!("{}\n---\n{}", left.raw, right.raw);
                        let (combined_masked, combined_fields, combined_secrets) =
                            masker.mask_str(&combined_raw);
                        prop_assert_eq!(
                            combined_masked,
                            format!("{}\n---\n{}", left.masked, right.masked),
                            "stream masking must be homomorphic across chunk boundaries"
                        );
                        prop_assert_eq!(combined_fields, left.fields + right.fields);
                        prop_assert_eq!(combined_secrets, left.secrets + right.secrets);
                    }
                }
            }
        }
    }
}
