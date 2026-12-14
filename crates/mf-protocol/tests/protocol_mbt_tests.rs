//! Model-Based Testing (MBT) suite for `mf-protocol`.
//!
//! Exercises stateful transition sequences against independent reference oracles:
//! 1. Config & Approval-Mode Reference-Model State Machine (`MakefastConfig`,
//!    `ApprovalConfig`, `IacConfig`, `AppConfig`, `ForkPolicyConfig`, `AwsDeploymentConfig`).
//! 2. Fork Contract State Machine (`ForkSpec`, `ForkHandle`, `ForkRuntimeStatus`,
//!    `ForkCommandRecord`, `ForkStandinRule`, `IsolationProbeReport`, `ForkComputeMode`).
//! 3. Binary HTTP Codec & Wire Frame Oracle (`encode_base64`, `decode_base64`,
//!    `strip_internal_replay_headers`, `HttpMessage`, `OutboundCall`, `ReplayCorpus`).

use std::collections::BTreeMap;

use mf_protocol::{
    decode_base64, encode_base64, sha256_hex, strip_internal_replay_headers, AppConfig,
    AppDatabase, AppService, ApprovalMode, AwsDeploymentConfig, CloudProvider, ForkCommandRecord,
    ForkComputeMode, ForkDatabaseEndpoint, ForkHandle, ForkRuntimeState, ForkRuntimeStatus,
    ForkServiceEndpoint, ForkSpec, ForkStandinRule, HttpMessage, IacConfig, IacEngineKind,
    IsolationProbeReport, MakefastConfig, MaskingReport, OutboundCall, RecordedExchange,
    ReplayCorpus, StorageBackendKind, StorageBackendPreference, INTERNAL_BODY_BASE64_HEADER,
};
use proptest::prelude::*;

// ===========================================================================
// Shared Generators
// ===========================================================================

fn arb_ident() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9_-]{0,15}".prop_map(|s| s)
}

fn arb_blank_str() -> impl Strategy<Value = String> {
    "[ \t\r\n]{0,6}".prop_map(|s| s)
}

fn arb_path() -> impl Strategy<Value = String> {
    "/[a-z0-9_/-]{0,20}".prop_map(|s| s)
}

fn arb_safe_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 _.:/@-]{1,28}".prop_map(|s| s)
}

fn arb_toml_u64() -> impl Strategy<Value = u64> {
    0u64..=(i64::MAX as u64)
}

fn arb_cloud_provider() -> impl Strategy<Value = CloudProvider> {
    prop_oneof![
        Just(CloudProvider::Aws),
        Just(CloudProvider::Gcp),
        Just(CloudProvider::Azure),
    ]
}

fn arb_approval_mode() -> impl Strategy<Value = ApprovalMode> {
    prop_oneof![
        Just(ApprovalMode::Shadow),
        Just(ApprovalMode::Ask),
        Just(ApprovalMode::Auto),
        Just(ApprovalMode::Propose),
    ]
}

fn arb_iac_engine() -> impl Strategy<Value = IacEngineKind> {
    prop_oneof![
        Just(IacEngineKind::OpenTofu),
        Just(IacEngineKind::Terraform),
    ]
}

fn arb_storage_backend_pref() -> impl Strategy<Value = StorageBackendPreference> {
    prop_oneof![
        Just(StorageBackendPreference::Auto),
        Just(StorageBackendPreference::Btrfs),
        Just(StorageBackendPreference::Zfs),
        Just(StorageBackendPreference::Apfs),
        Just(StorageBackendPreference::XfsReflink),
        Just(StorageBackendPreference::Copy),
    ]
}

fn arb_compute_mode() -> impl Strategy<Value = ForkComputeMode> {
    prop_oneof![
        Just(ForkComputeMode::Auto),
        Just(ForkComputeMode::Process),
        Just(ForkComputeMode::Criu),
        Just(ForkComputeMode::Firecracker),
        Just(ForkComputeMode::Cluster),
    ]
}

fn arb_override_key() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("production".to_string()),
        Just("staging".to_string()),
        Just("preview".to_string()),
        Just("dependencies".to_string()),
        Just("migrations".to_string()),
        Just("security".to_string()),
        Just("docs".to_string()),
    ]
}

fn arb_standin_rule() -> impl Strategy<Value = ForkStandinRule> {
    (
        prop_oneof![
            Just("*".to_string()),
            Just("api.stripe.com".to_string()),
            Just("hooks.slack.com".to_string()),
            arb_ident().prop_map(|h| format!("{h}.example.com")),
        ],
        prop_oneof![Just("/".to_string()), arb_path()],
        200u16..=599u16,
        prop_oneof![
            Just("application/json".to_string()),
            Just("text/plain".to_string()),
            Just("application/octet-stream".to_string()),
        ],
        arb_safe_text(),
    )
        .prop_map(
            |(host_pattern, path_prefix, status, content_type, body)| ForkStandinRule {
                host_pattern,
                path_prefix,
                status,
                content_type,
                body,
            },
        )
}

// ===========================================================================
// 1. Config & Approval-Mode Reference-Model State Machine
// ===========================================================================

/// Independent reference model for `MakefastConfig`.
#[derive(Debug, Clone)]
struct ConfigModelOracle {
    project_name: String,
    default_branch: String,
    cloud: Option<CloudProvider>,
    default_approval_mode: ApprovalMode,
    require_distinct_approver: bool,
    approval_overrides: BTreeMap<String, ApprovalMode>,
    iac_engine: Option<IacEngineKind>,
    iac_dir: String,
    iac_binary: Option<String>,
    iac_var_files: Vec<String>,
    iac_backend_config: Vec<String>,
    iac_timeout: Option<String>,
    fork_backend: StorageBackendPreference,
    fork_compute: ForkComputeMode,
    fork_data_dir: Option<String>,
    fork_target_root: Option<String>,
    fork_golden_parent_path: Option<String>,
    fork_mask_pii: bool,
    fork_max_lock_ms: u64,
    fork_standin_rules: Vec<ForkStandinRule>,
    app_services: Vec<AppService>,
    app_databases: Vec<AppDatabase>,
    aws_region: Option<String>,
    aws_account_id: Option<String>,
}

impl ConfigModelOracle {
    fn new(project_name: String) -> Self {
        Self {
            project_name,
            default_branch: "main".to_string(),
            cloud: None,
            default_approval_mode: ApprovalMode::Ask,
            require_distinct_approver: true,
            approval_overrides: BTreeMap::new(),
            iac_engine: None,
            iac_dir: ".".to_string(),
            iac_binary: None,
            iac_var_files: Vec::new(),
            iac_backend_config: Vec::new(),
            iac_timeout: None,
            fork_backend: StorageBackendPreference::Auto,
            fork_compute: ForkComputeMode::Auto,
            fork_data_dir: None,
            fork_target_root: None,
            fork_golden_parent_path: None,
            fork_mask_pii: true,
            fork_max_lock_ms: 250,
            fork_standin_rules: Vec::new(),
            app_services: Vec::new(),
            app_databases: Vec::new(),
            aws_region: None,
            aws_account_id: None,
        }
    }

    fn expected_project_valid(&self) -> bool {
        !self.project_name.trim().is_empty()
    }

    fn expected_app_valid(&self) -> bool {
        let services_ok = self.app_services.iter().all(|s| {
            !s.name.trim().is_empty()
                && (s.dockerfile.is_some() || s.compose_file.is_some() || s.image.is_some())
        });
        let dbs_ok = self
            .app_databases
            .iter()
            .all(|d| !d.name.trim().is_empty() && (d.compose_file.is_some() || d.image.is_some()));
        services_ok && dbs_ok
    }

    fn expected_valid(&self) -> bool {
        self.expected_project_valid() && self.expected_app_valid()
    }

    fn expected_approval_mode(
        &self,
        category: Option<&str>,
        environment: Option<&str>,
    ) -> ApprovalMode {
        if let Some(env) = environment {
            if let Some(&m) = self.approval_overrides.get(env) {
                return m;
            }
        }
        if let Some(cat) = category {
            if let Some(&m) = self.approval_overrides.get(cat) {
                return m;
            }
        }
        self.default_approval_mode
    }

    fn expected_app_empty(&self) -> bool {
        self.app_services.is_empty() && self.app_databases.is_empty()
    }

    fn expected_aws_empty(&self) -> bool {
        self.aws_region.is_none() && self.aws_account_id.is_none()
    }
}

#[derive(Debug, Clone)]
enum ConfigOp {
    SetProjectName(String),
    SetBlankProjectName(String),
    SetDefaultBranch(String),
    SetCloudProvider(Option<CloudProvider>),
    SetDefaultApprovalMode(ApprovalMode),
    SetRequireDistinctApprover(bool),
    UpsertApprovalOverride {
        key: String,
        mode: ApprovalMode,
    },
    RemoveApprovalOverride(String),
    SetIacEngine(Option<IacEngineKind>),
    SetIacDir(String),
    SetIacBinary(Option<String>),
    PushIacVarFile(String),
    ClearIacVarFiles,
    PushIacBackendConfig(String),
    SetIacTimeout(Option<String>),
    SetForkBackend(StorageBackendPreference),
    SetForkCompute(ForkComputeMode),
    SetForkPaths {
        data_dir: Option<String>,
        target_root: Option<String>,
        golden_parent_path: Option<String>,
    },
    SetForkMaskPii(bool),
    SetForkMaxLockMs(u64),
    AddForkStandinRule(ForkStandinRule),
    ClearForkStandinRules,
    AddValidAppService {
        name: String,
        dockerfile: Option<String>,
        compose_file: Option<String>,
        image: Option<String>,
    },
    AddInvalidAppService {
        blank_name: bool,
        name: String,
    },
    AddValidAppDatabase {
        name: String,
        engine: String,
        image: Option<String>,
        compose_file: Option<String>,
    },
    AddInvalidAppDatabase {
        blank_name: bool,
        name: String,
    },
    RepairInvalidEntries {
        fallback_project_name: String,
    },
    ClearApp,
    SetAwsMetadata {
        region: Option<String>,
        account_id: Option<String>,
    },
}

fn arb_config_op() -> impl Strategy<Value = ConfigOp> {
    prop_oneof![
        3 => arb_ident().prop_map(ConfigOp::SetProjectName),
        1 => arb_blank_str().prop_map(ConfigOp::SetBlankProjectName),
        2 => arb_ident().prop_map(ConfigOp::SetDefaultBranch),
        2 => proptest::option::of(arb_cloud_provider()).prop_map(ConfigOp::SetCloudProvider),
        3 => arb_approval_mode().prop_map(ConfigOp::SetDefaultApprovalMode),
        2 => any::<bool>().prop_map(ConfigOp::SetRequireDistinctApprover),
        4 => (arb_override_key(), arb_approval_mode())
            .prop_map(|(key, mode)| ConfigOp::UpsertApprovalOverride { key, mode }),
        2 => arb_override_key().prop_map(ConfigOp::RemoveApprovalOverride),
        3 => proptest::option::of(arb_iac_engine()).prop_map(ConfigOp::SetIacEngine),
        2 => prop_oneof![Just(".".to_string()), arb_ident()].prop_map(ConfigOp::SetIacDir),
        2 => proptest::option::of(arb_path()).prop_map(ConfigOp::SetIacBinary),
        2 => arb_ident().prop_map(|n| ConfigOp::PushIacVarFile(format!("{n}.tfvars"))),
        1 => Just(ConfigOp::ClearIacVarFiles),
        2 => arb_ident().prop_map(|n| ConfigOp::PushIacBackendConfig(format!("bucket={n}"))),
        2 => proptest::option::of(prop_oneof![
            Just("15m".to_string()),
            Just("30m".to_string()),
            Just("2h".to_string()),
        ])
        .prop_map(ConfigOp::SetIacTimeout),
        2 => arb_storage_backend_pref().prop_map(ConfigOp::SetForkBackend),
        2 => arb_compute_mode().prop_map(ConfigOp::SetForkCompute),
        2 => (
            proptest::option::of(arb_path()),
            proptest::option::of(arb_path()),
            proptest::option::of(arb_path()),
        )
            .prop_map(|(data_dir, target_root, golden_parent_path)| {
                ConfigOp::SetForkPaths {
                    data_dir,
                    target_root,
                    golden_parent_path,
                }
            }),
        2 => any::<bool>().prop_map(ConfigOp::SetForkMaskPii),
        2 => arb_toml_u64().prop_map(ConfigOp::SetForkMaxLockMs),
        2 => arb_standin_rule().prop_map(ConfigOp::AddForkStandinRule),
        1 => Just(ConfigOp::ClearForkStandinRules),
        2 => (
            arb_ident(),
            proptest::option::of(arb_ident().prop_map(|d| format!("{d}/Dockerfile"))),
            proptest::option::of(Just("docker-compose.yml".to_string())),
            proptest::option::of(arb_ident().prop_map(|i| format!("ghcr.io/acme/{i}:latest"))),
        )
            .prop_map(|(name, dockerfile, compose_file, image)| {
                let dockerfile = if dockerfile.is_none() && compose_file.is_none() && image.is_none()
                {
                    Some("Dockerfile".to_string())
                } else {
                    dockerfile
                };
                ConfigOp::AddValidAppService {
                    name,
                    dockerfile,
                    compose_file,
                    image,
                }
            }),
        1 => (any::<bool>(), arb_ident())
            .prop_map(|(blank_name, name)| ConfigOp::AddInvalidAppService { blank_name, name }),
        2 => (
            arb_ident(),
            prop_oneof![Just("postgres".to_string()), Just("redis".to_string())],
            any::<bool>(),
        )
            .prop_map(|(name, engine, use_image)| ConfigOp::AddValidAppDatabase {
                name,
                engine: engine.clone(),
                image: if use_image {
                    Some(format!("{engine}:16"))
                } else {
                    None
                },
                compose_file: if use_image {
                    None
                } else {
                    Some("docker-compose.yml".to_string())
                },
            }),
        1 => (any::<bool>(), arb_ident())
            .prop_map(|(blank_name, name)| ConfigOp::AddInvalidAppDatabase { blank_name, name }),
        2 => arb_ident().prop_map(|fallback_project_name| ConfigOp::RepairInvalidEntries {
            fallback_project_name,
        }),
        1 => Just(ConfigOp::ClearApp),
        2 => (
            proptest::option::of(prop_oneof![
                Just("us-east-1".to_string()),
                Just("eu-west-1".to_string()),
            ]),
            proptest::option::of(Just("123456789012".to_string())),
        )
            .prop_map(|(region, account_id)| ConfigOp::SetAwsMetadata { region, account_id }),
    ]
}

fn apply_config_op(cfg: &mut MakefastConfig, oracle: &mut ConfigModelOracle, op: ConfigOp) {
    match op {
        ConfigOp::SetProjectName(name) => {
            cfg.project.name = name.clone();
            oracle.project_name = name;
        }
        ConfigOp::SetBlankProjectName(ws) => {
            cfg.project.name = ws.clone();
            oracle.project_name = ws;
        }
        ConfigOp::SetDefaultBranch(branch) => {
            cfg.project.default_branch = branch.clone();
            oracle.default_branch = branch;
        }
        ConfigOp::SetCloudProvider(cloud) => {
            cfg.project.cloud = cloud;
            oracle.cloud = cloud;
        }
        ConfigOp::SetDefaultApprovalMode(mode) => {
            cfg.approval.mode = mode;
            oracle.default_approval_mode = mode;
        }
        ConfigOp::SetRequireDistinctApprover(req) => {
            cfg.approval.require_distinct_approver = req;
            oracle.require_distinct_approver = req;
        }
        ConfigOp::UpsertApprovalOverride { key, mode } => {
            cfg.approval.overrides.insert(key.clone(), mode);
            oracle.approval_overrides.insert(key, mode);
        }
        ConfigOp::RemoveApprovalOverride(key) => {
            cfg.approval.overrides.remove(&key);
            oracle.approval_overrides.remove(&key);
        }
        ConfigOp::SetIacEngine(engine) => {
            cfg.iac.engine = engine;
            oracle.iac_engine = engine;
        }
        ConfigOp::SetIacDir(dir) => {
            cfg.iac.dir = dir.clone();
            oracle.iac_dir = dir;
        }
        ConfigOp::SetIacBinary(binary) => {
            cfg.iac.binary = binary.clone();
            oracle.iac_binary = binary;
        }
        ConfigOp::PushIacVarFile(vf) => {
            if cfg.iac.var_files.len() < 4 {
                cfg.iac.var_files.push(vf.clone());
                oracle.iac_var_files.push(vf);
            }
        }
        ConfigOp::ClearIacVarFiles => {
            cfg.iac.var_files.clear();
            oracle.iac_var_files.clear();
        }
        ConfigOp::PushIacBackendConfig(bc) => {
            if cfg.iac.backend_config.len() < 4 {
                cfg.iac.backend_config.push(bc.clone());
                oracle.iac_backend_config.push(bc);
            }
        }
        ConfigOp::SetIacTimeout(timeout) => {
            cfg.iac.timeout = timeout.clone();
            oracle.iac_timeout = timeout;
        }
        ConfigOp::SetForkBackend(backend) => {
            cfg.fork.backend = backend;
            oracle.fork_backend = backend;
        }
        ConfigOp::SetForkCompute(compute) => {
            cfg.fork.compute = compute;
            oracle.fork_compute = compute;
        }
        ConfigOp::SetForkPaths {
            data_dir,
            target_root,
            golden_parent_path,
        } => {
            cfg.fork.data_dir = data_dir.clone();
            cfg.fork.target_root = target_root.clone();
            cfg.fork.golden_parent_path = golden_parent_path.clone();
            oracle.fork_data_dir = data_dir;
            oracle.fork_target_root = target_root;
            oracle.fork_golden_parent_path = golden_parent_path;
        }
        ConfigOp::SetForkMaskPii(mask) => {
            cfg.fork.mask_pii = mask;
            oracle.fork_mask_pii = mask;
        }
        ConfigOp::SetForkMaxLockMs(ms) => {
            cfg.fork.max_lock_ms = ms;
            oracle.fork_max_lock_ms = ms;
        }
        ConfigOp::AddForkStandinRule(rule) => {
            if cfg.fork.standin_rules.len() < 4 {
                cfg.fork.standin_rules.push(rule.clone());
                oracle.fork_standin_rules.push(rule);
            }
        }
        ConfigOp::ClearForkStandinRules => {
            cfg.fork.standin_rules.clear();
            oracle.fork_standin_rules.clear();
        }
        ConfigOp::AddValidAppService {
            name,
            dockerfile,
            compose_file,
            image,
        } => {
            if cfg.app.services.len() < 3 {
                let svc = AppService {
                    name,
                    dockerfile,
                    compose_file,
                    compose_service: None,
                    image,
                };
                cfg.app.services.push(svc.clone());
                oracle.app_services.push(svc);
            }
        }
        ConfigOp::AddInvalidAppService { blank_name, name } => {
            let svc = AppService {
                name: if blank_name { "   ".to_string() } else { name },
                dockerfile: if blank_name {
                    Some("Dockerfile".to_string())
                } else {
                    None
                },
                compose_file: None,
                compose_service: None,
                image: None,
            };
            cfg.app.services.push(svc.clone());
            oracle.app_services.push(svc);
        }
        ConfigOp::AddValidAppDatabase {
            name,
            engine,
            image,
            compose_file,
        } => {
            if cfg.app.databases.len() < 3 {
                let db = AppDatabase {
                    name,
                    engine,
                    image,
                    compose_file,
                    compose_service: None,
                };
                cfg.app.databases.push(db.clone());
                oracle.app_databases.push(db);
            }
        }
        ConfigOp::AddInvalidAppDatabase { blank_name, name } => {
            let db = AppDatabase {
                name: if blank_name { "\t ".to_string() } else { name },
                engine: "postgres".to_string(),
                image: if blank_name {
                    Some("postgres:16".to_string())
                } else {
                    None
                },
                compose_file: None,
                compose_service: None,
            };
            cfg.app.databases.push(db.clone());
            oracle.app_databases.push(db);
        }
        ConfigOp::RepairInvalidEntries {
            fallback_project_name,
        } => {
            if cfg.project.name.trim().is_empty() {
                cfg.project.name = fallback_project_name.clone();
                oracle.project_name = fallback_project_name;
            }
            cfg.app.services.retain(|s| {
                !s.name.trim().is_empty()
                    && (s.dockerfile.is_some() || s.compose_file.is_some() || s.image.is_some())
            });
            oracle.app_services.retain(|s| {
                !s.name.trim().is_empty()
                    && (s.dockerfile.is_some() || s.compose_file.is_some() || s.image.is_some())
            });
            cfg.app.databases.retain(|d| {
                !d.name.trim().is_empty() && (d.compose_file.is_some() || d.image.is_some())
            });
            oracle.app_databases.retain(|d| {
                !d.name.trim().is_empty() && (d.compose_file.is_some() || d.image.is_some())
            });
        }
        ConfigOp::ClearApp => {
            cfg.app = AppConfig::default();
            oracle.app_services.clear();
            oracle.app_databases.clear();
        }
        ConfigOp::SetAwsMetadata { region, account_id } => {
            cfg.aws = AwsDeploymentConfig {
                region: region.clone(),
                account_id: account_id.clone(),
                ..Default::default()
            };
            oracle.aws_region = region;
            oracle.aws_account_id = account_id;
        }
    }
}

fn assert_config_matches_oracle(
    cfg: &MakefastConfig,
    oracle: &ConfigModelOracle,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(&cfg.project.name, &oracle.project_name);
    prop_assert_eq!(&cfg.project.default_branch, &oracle.default_branch);
    prop_assert_eq!(cfg.project.cloud, oracle.cloud);
    prop_assert_eq!(cfg.approval.mode, oracle.default_approval_mode);
    prop_assert_eq!(
        cfg.approval.require_distinct_approver,
        oracle.require_distinct_approver
    );
    prop_assert_eq!(&cfg.approval.overrides, &oracle.approval_overrides);
    prop_assert_eq!(cfg.iac.engine, oracle.iac_engine);
    prop_assert_eq!(&cfg.iac.dir, &oracle.iac_dir);
    prop_assert_eq!(&cfg.iac.binary, &oracle.iac_binary);
    prop_assert_eq!(&cfg.iac.var_files, &oracle.iac_var_files);
    prop_assert_eq!(&cfg.iac.backend_config, &oracle.iac_backend_config);
    prop_assert_eq!(&cfg.iac.timeout, &oracle.iac_timeout);
    prop_assert_eq!(cfg.fork.backend, oracle.fork_backend);
    prop_assert_eq!(cfg.fork.compute, oracle.fork_compute);
    prop_assert_eq!(&cfg.fork.data_dir, &oracle.fork_data_dir);
    prop_assert_eq!(&cfg.fork.target_root, &oracle.fork_target_root);
    prop_assert_eq!(
        &cfg.fork.golden_parent_path,
        &oracle.fork_golden_parent_path
    );
    prop_assert_eq!(cfg.fork.mask_pii, oracle.fork_mask_pii);
    prop_assert_eq!(cfg.fork.max_lock_ms, oracle.fork_max_lock_ms);
    prop_assert_eq!(&cfg.fork.standin_rules, &oracle.fork_standin_rules);
    prop_assert_eq!(&cfg.app.services, &oracle.app_services);
    prop_assert_eq!(&cfg.app.databases, &oracle.app_databases);
    prop_assert_eq!(cfg.app.is_empty(), oracle.expected_app_empty());
    prop_assert_eq!(cfg.aws.is_empty(), oracle.expected_aws_empty());
    prop_assert_eq!(&cfg.aws.region, &oracle.aws_region);
    prop_assert_eq!(&cfg.aws.account_id, &oracle.aws_account_id);

    // Verify `resolve_approval_mode` precedence across a full query matrix.
    let probe_keys = [
        None,
        Some("production"),
        Some("staging"),
        Some("dependencies"),
        Some("migrations"),
        Some("unconfigured_key"),
    ];
    for &cat in &probe_keys {
        for &env in &probe_keys {
            prop_assert_eq!(
                cfg.resolve_approval_mode(cat, env),
                oracle.expected_approval_mode(cat, env),
                "approval mode mismatch for category={:?}, env={:?}",
                cat,
                env
            );
        }
    }

    // Verify `IacEngineKind` metadata invariants when set.
    if let Some(engine) = cfg.iac.engine {
        match engine {
            IacEngineKind::OpenTofu => {
                prop_assert_eq!(engine.binary_name(), "tofu");
                prop_assert_eq!(engine.config_name(), "opentofu");
                prop_assert_eq!(engine.to_string(), "OpenTofu");
            }
            IacEngineKind::Terraform => {
                prop_assert_eq!(engine.binary_name(), "terraform");
                prop_assert_eq!(engine.config_name(), "terraform");
                prop_assert_eq!(engine.to_string(), "Terraform");
            }
        }
    }
    Ok(())
}

/// Independent reference Levenshtein distance for `[iac]` key suggestion verification.
fn ref_levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut dp = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in dp.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in dp[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
        }
    }
    dp[a.len()][b.len()]
}

// ===========================================================================
// 2. Fork Contract State Machine (`src/fork.rs`)
// ===========================================================================

fn resolve_backend_kind(pref: StorageBackendPreference) -> StorageBackendKind {
    match pref {
        StorageBackendPreference::Auto | StorageBackendPreference::Apfs => {
            StorageBackendKind::ApfsClone
        }
        StorageBackendPreference::Btrfs => StorageBackendKind::Btrfs,
        StorageBackendPreference::Zfs => StorageBackendKind::Zfs,
        StorageBackendPreference::XfsReflink => StorageBackendKind::XfsReflink,
        StorageBackendPreference::Copy => StorageBackendKind::HardlinkCopy,
    }
}

#[derive(Debug, Clone)]
struct ForkModelEntry {
    spec: ForkSpec,
    record: ForkCommandRecord,
    standin_rules: Vec<ForkStandinRule>,
    last_probe: Option<IsolationProbeReport>,
}

#[derive(Debug, Default)]
struct ForkRegistryOracle {
    active: BTreeMap<String, ForkModelEntry>,
    destroyed_ids: Vec<String>,
}

#[derive(Debug, Clone)]
enum ForkOp {
    CreateFork {
        slot: usize,
        backend: StorageBackendPreference,
        compute_mode: ForkComputeMode,
        mask_pii: bool,
        virtual_time_offset_sec: i64,
        db_port: Option<u16>,
        egress_stub: Option<String>,
        logical_bytes: u64,
        physical_delta_bytes: u64,
    },
    StartService {
        slot: usize,
        name: String,
        port: u16,
        pid: u32,
        compute_mode: ForkComputeMode,
        healthy: bool,
    },
    SetServiceHealth {
        slot: usize,
        svc_idx: usize,
        healthy: bool,
    },
    AttachDatabase {
        slot: usize,
        name: String,
        engine: String,
        port: u16,
        pid: Option<u32>,
        pgdata: Option<String>,
    },
    SealNetwork {
        slot: usize,
        isolation_kind: String,
        netns_name: Option<String>,
        nft_table: Option<String>,
        seatbelt_profile: Option<String>,
        standin_endpoint: String,
        standin_pid: u32,
    },
    AddStandinRule {
        slot: usize,
        rule: ForkStandinRule,
    },
    RunIsolationProbe {
        slot: usize,
        tcp_blocked: bool,
        udp_blocked: bool,
        dns_blocked: bool,
        dropped_before: Option<u64>,
        dropped_delta: u64,
        positive_control_passed: bool,
    },
    ConfigureCluster {
        slot: usize,
        cluster_namespace: String,
        source_namespace: String,
        kube_context: String,
        snapshot_name: String,
    },
    AttachAwsEmulator {
        slot: usize,
        port: u16,
        pid: u32,
        helper_pid: u32,
    },
    RecordMasking {
        slot: usize,
        files_scanned: usize,
        fields_masked: usize,
        secrets_scrubbed: usize,
        seeded_account: String,
    },
    StopFork {
        slot: usize,
    },
    DestroyFork {
        slot: usize,
    },
}

fn arb_fork_op() -> impl Strategy<Value = ForkOp> {
    prop_oneof![
        4 => (
            0usize..4usize,
            arb_storage_backend_pref(),
            arb_compute_mode(),
            any::<bool>(),
            -86_400i64..=86_400i64,
            proptest::option::of(5432u16..=5600u16),
            proptest::option::of(Just("http://127.0.0.1:4199".to_string())),
            1024u64..=10_000_000u64,
            0u64..=1024u64,
        )
            .prop_map(
                |(
                    slot,
                    backend,
                    compute_mode,
                    mask_pii,
                    virtual_time_offset_sec,
                    db_port,
                    egress_stub,
                    logical_bytes,
                    physical_delta_bytes,
                )| ForkOp::CreateFork {
                    slot,
                    backend,
                    compute_mode,
                    mask_pii,
                    virtual_time_offset_sec,
                    db_port,
                    egress_stub,
                    logical_bytes,
                    physical_delta_bytes,
                },
            ),
        3 => (
            0usize..4usize,
            arb_ident(),
            3000u16..=9000u16,
            1000u32..=60000u32,
            arb_compute_mode(),
            any::<bool>(),
        )
            .prop_map(|(slot, name, port, pid, compute_mode, healthy)| {
                ForkOp::StartService {
                    slot,
                    name,
                    port,
                    pid,
                    compute_mode,
                    healthy,
                }
            }),
        2 => (0usize..4usize, 0usize..4usize, any::<bool>()).prop_map(
            |(slot, svc_idx, healthy)| ForkOp::SetServiceHealth {
                slot,
                svc_idx,
                healthy,
            },
        ),
        2 => (
            0usize..4usize,
            arb_ident(),
            prop_oneof![Just("postgres".to_string()), Just("mysql".to_string())],
            5432u16..=5600u16,
            proptest::option::of(1000u32..=60000u32),
            proptest::option::of(arb_path()),
        )
            .prop_map(|(slot, name, engine, port, pid, pgdata)| {
                ForkOp::AttachDatabase {
                    slot,
                    name,
                    engine,
                    port,
                    pid,
                    pgdata,
                }
            }),
        3 => (
            0usize..4usize,
            prop_oneof![
                Just("linux_netns_nftables".to_string()),
                Just("macos_seatbelt".to_string()),
                Just("k8s_network_policy".to_string()),
            ],
            proptest::option::of(arb_ident().prop_map(|n| format!("mf-ns-{n}"))),
            proptest::option::of(Just("inet mf_seal".to_string())),
            proptest::option::of(Just("/tmp/mf-seal.sb".to_string())),
            4100u16..=4500u16,
            1000u32..=60000u32,
        )
            .prop_map(
                |(
                    slot,
                    isolation_kind,
                    netns_name,
                    nft_table,
                    seatbelt_profile,
                    port,
                    standin_pid,
                )| ForkOp::SealNetwork {
                    slot,
                    isolation_kind,
                    netns_name,
                    nft_table,
                    seatbelt_profile,
                    standin_endpoint: format!("http://127.0.0.1:{port}"),
                    standin_pid,
                },
            ),
        2 => (0usize..4usize, arb_standin_rule())
            .prop_map(|(slot, rule)| ForkOp::AddStandinRule { slot, rule }),
        3 => (
            0usize..4usize,
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            proptest::option::of(0u64..=1000u64),
            0u64..=100u64,
            any::<bool>(),
        )
            .prop_map(
                |(
                    slot,
                    tcp_blocked,
                    udp_blocked,
                    dns_blocked,
                    dropped_before,
                    dropped_delta,
                    positive_control_passed,
                )| ForkOp::RunIsolationProbe {
                    slot,
                    tcp_blocked,
                    udp_blocked,
                    dns_blocked,
                    dropped_before,
                    dropped_delta,
                    positive_control_passed,
                },
            ),
        2 => (
            0usize..4usize,
            arb_ident().prop_map(|n| format!("mf-fork-{n}")),
            Just("production".to_string()),
            Just("eks-prod".to_string()),
            arb_ident().prop_map(|n| format!("snap-{n}")),
        )
            .prop_map(
                |(slot, cluster_namespace, source_namespace, kube_context, snapshot_name)| {
                    ForkOp::ConfigureCluster {
                        slot,
                        cluster_namespace,
                        source_namespace,
                        kube_context,
                        snapshot_name,
                    }
                },
            ),
        2 => (0usize..4usize, 4566u16..=4600u16, 1000u32..=60000u32, 1000u32..=60000u32)
            .prop_map(|(slot, port, pid, helper_pid)| ForkOp::AttachAwsEmulator {
                slot,
                port,
                pid,
                helper_pid,
            }),
        2 => (
            0usize..4usize,
            1usize..=500usize,
            0usize..=1000usize,
            0usize..=50usize,
            arb_ident().prop_map(|u| format!("{u}@example.test")),
        )
            .prop_map(
                |(slot, files_scanned, fields_masked, secrets_scrubbed, seeded_account)| {
                    ForkOp::RecordMasking {
                        slot,
                        files_scanned,
                        fields_masked,
                        secrets_scrubbed,
                        seeded_account,
                    }
                },
            ),
        2 => (0usize..4usize).prop_map(|slot| ForkOp::StopFork { slot }),
        1 => (0usize..4usize).prop_map(|slot| ForkOp::DestroyFork { slot }),
    ]
}

fn verify_fork_entry_invariants(entry: &mut ForkModelEntry) -> Result<(), TestCaseError> {
    // 1. Round-trip ForkSpec through JSON and TOML.
    let spec_json = serde_json::to_string(&entry.spec).expect("serialize ForkSpec JSON");
    let spec_rt: ForkSpec = serde_json::from_str(&spec_json).expect("deserialize ForkSpec JSON");
    prop_assert_eq!(
        serde_json::to_value(&entry.spec).unwrap(),
        serde_json::to_value(&spec_rt).unwrap()
    );
    let spec_toml = toml::to_string_pretty(&entry.spec).expect("serialize ForkSpec TOML");
    let spec_toml_rt: ForkSpec = toml::from_str(&spec_toml).expect("deserialize ForkSpec TOML");
    prop_assert_eq!(
        serde_json::to_value(&entry.spec).unwrap(),
        serde_json::to_value(&spec_toml_rt).unwrap()
    );

    // 2. Round-trip ForkCommandRecord through JSON and check flattened wire shape.
    let rec_val = serde_json::to_value(&entry.record).expect("ForkCommandRecord to Value");
    let rec_obj = rec_val
        .as_object()
        .expect("ForkCommandRecord must be JSON object");
    prop_assert!(
        !rec_obj.contains_key("handle"),
        "#[serde(flatten)] must flatten ForkHandle fields to top level"
    );
    prop_assert_eq!(
        rec_obj.get("fork_id").and_then(|v| v.as_str()),
        Some(entry.spec.fork_id.as_str())
    );
    prop_assert!(rec_obj.contains_key("runtime"));

    // Check skip_serializing_if invariants on ForkRuntimeStatus.
    let rt_obj = rec_obj
        .get("runtime")
        .and_then(|v| v.as_object())
        .expect("runtime must be JSON object");
    prop_assert_eq!(
        rt_obj.contains_key("helper_pids"),
        !entry.record.runtime.helper_pids.is_empty()
    );
    prop_assert_eq!(
        rt_obj.contains_key("databases"),
        !entry.record.runtime.databases.is_empty()
    );
    prop_assert_eq!(
        rt_obj.contains_key("services"),
        !entry.record.runtime.services.is_empty()
    );
    prop_assert_eq!(
        rt_obj.contains_key("volume_snapshots"),
        !entry.record.runtime.volume_snapshots.is_empty()
    );
    prop_assert_eq!(
        rt_obj.contains_key("cluster_namespace"),
        entry.record.runtime.cluster_namespace.is_some()
    );

    let rec_json = serde_json::to_string(&entry.record).expect("serialize ForkCommandRecord");
    let rec_rt: ForkCommandRecord =
        serde_json::from_str(&rec_json).expect("deserialize ForkCommandRecord");
    prop_assert_eq!(
        rec_val,
        serde_json::to_value(&rec_rt).expect("rt ForkCommandRecord to Value")
    );
    // Feed deserialized record back into the state machine to catch drift.
    entry.record = rec_rt;

    // 3. Domain invariants.
    prop_assert_eq!(&entry.record.handle.fork_id, &entry.spec.fork_id);
    prop_assert_eq!(
        entry.record.handle.network_sealed,
        entry.record.runtime.network_sealed
    );
    if entry.record.runtime.state == ForkRuntimeState::Stopped {
        prop_assert!(entry.record.runtime.standin_pid.is_none());
        prop_assert!(entry.record.runtime.aws_emulator_pid.is_none());
        prop_assert!(entry.record.runtime.helper_pids.is_empty());
        for svc in &entry.record.runtime.services {
            prop_assert!(svc.pid.is_none());
        }
        for db in &entry.record.runtime.databases {
            prop_assert!(db.pid.is_none());
        }
    }
    if entry.record.runtime.state == ForkRuntimeState::Degraded {
        prop_assert!(
            entry.record.runtime.services.iter().any(|s| !s.healthy),
            "Degraded state requires at least one unhealthy service"
        );
    }

    // 4. Stand-in rules round-trip.
    for rule in &entry.standin_rules {
        let j = serde_json::to_string(rule).expect("serialize ForkStandinRule");
        let rt: ForkStandinRule = serde_json::from_str(&j).expect("deserialize ForkStandinRule");
        prop_assert_eq!(rule, &rt);
    }

    // 5. Isolation probe report round-trip & monotonicity invariant.
    if let Some(probe) = &entry.last_probe {
        prop_assert_eq!(&probe.fork_id, &entry.spec.fork_id);
        if let (Some(before), Some(after)) = (probe.dropped_before, probe.dropped_after) {
            prop_assert!(after >= before, "dropped_after must be >= dropped_before");
        }
        let j = serde_json::to_string(probe).expect("serialize IsolationProbeReport");
        let rt: IsolationProbeReport =
            serde_json::from_str(&j).expect("deserialize IsolationProbeReport");
        prop_assert_eq!(probe, &rt);
    }

    Ok(())
}

// ===========================================================================
// 3. Binary HTTP Codec & Wire Frame Oracle
// ===========================================================================

/// Independent first-principles RFC 4648 base64 encoder (bit-stream oracle).
fn ref_encode_base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bits: Vec<u8> = Vec::with_capacity(input.len() * 8);
    for &byte in input {
        for shift in (0..8).rev() {
            bits.push((byte >> shift) & 1);
        }
    }
    let mut out = String::new();
    for group in bits.chunks(6) {
        let mut idx = 0u8;
        for (pos, &bit) in group.iter().enumerate() {
            idx |= bit << (5 - pos);
        }
        out.push(ALPHABET[idx as usize] as char);
    }
    while !out.len().is_multiple_of(4) {
        out.push('=');
    }
    out
}

fn ref_lossy_preview(bytes: &[u8]) -> String {
    const MAX_PREVIEW: usize = 512;
    if bytes.len() <= MAX_PREVIEW {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let mut s = String::from_utf8_lossy(&bytes[..MAX_PREVIEW]).into_owned();
        s.push_str("...");
        s
    }
}

/// Independent reference model for `HttpMessage` and `OutboundCall` body + header fidelity.
#[derive(Debug, Clone)]
struct WireBodyOracle {
    raw_bytes: Vec<u8>,
    is_binary: bool,
    headers: BTreeMap<String, String>,
    method: Option<String>,
    path: Option<String>,
    status: Option<u16>,
}

impl WireBodyOracle {
    fn new() -> Self {
        Self {
            raw_bytes: Vec::new(),
            is_binary: false,
            headers: BTreeMap::new(),
            method: None,
            path: None,
            status: None,
        }
    }

    fn expected_body_utf8(&self) -> String {
        if self.is_binary {
            ref_lossy_preview(&self.raw_bytes)
        } else {
            String::from_utf8(self.raw_bytes.clone()).expect("non-binary oracle holds valid UTF-8")
        }
    }
}

#[derive(Debug, Clone)]
enum WireOp {
    SetBodyUtf8(String),
    SetBodyBinary(Vec<u8>),
    SetBodyExplicitBase64(Vec<u8>),
    InsertNormalHeader {
        key: String,
        value: String,
    },
    RemoveNormalHeader(String),
    AttemptSpoofInternalHeader {
        casing_variant: usize,
        value: String,
    },
    StripInternal,
    SetMethod(Option<String>),
    SetPath(Option<String>),
    SetStatus(Option<u16>),
    JsonRoundTrip,
}

fn arb_non_utf8_bytes() -> impl Strategy<Value = Vec<u8>> {
    (
        proptest::collection::vec(any::<u8>(), 0..=640),
        prop_oneof![
            Just(vec![0xffu8, 0xfeu8, 0x00u8, 0x80u8]),
            Just(vec![0xc0u8, 0xafu8]),
            Just(vec![
                0x89u8, b'P', b'N', b'G', 0x0du8, 0x0au8, 0x1au8, 0x0au8, 0xffu8
            ]),
        ],
    )
        .prop_map(|(mut prefix, invalid_tail)| {
            prefix.extend_from_slice(&invalid_tail);
            prefix
        })
}

fn arb_wire_op() -> impl Strategy<Value = WireOp> {
    prop_oneof![
        3 => prop_oneof![
            Just(String::new()),
            arb_safe_text(),
            Just("{\"hello\":\"world\",\"emoji\":\"🚀\"}".to_string()),
            Just("a".repeat(700)),
        ]
        .prop_map(WireOp::SetBodyUtf8),
        4 => arb_non_utf8_bytes().prop_map(WireOp::SetBodyBinary),
        3 => proptest::collection::vec(any::<u8>(), 0..=640).prop_map(WireOp::SetBodyExplicitBase64),
        3 => (
            prop_oneof![
                Just("content-type".to_string()),
                Just("x-trace-id".to_string()),
                Just("cache-control".to_string()),
                Just("accept".to_string()),
            ],
            arb_safe_text(),
        )
            .prop_map(|(key, value)| WireOp::InsertNormalHeader { key, value }),
        1 => prop_oneof![
            Just("content-type".to_string()),
            Just("x-trace-id".to_string()),
        ]
        .prop_map(WireOp::RemoveNormalHeader),
        2 => (0usize..4usize, Just("c3Bvb2ZlZA==".to_string()))
            .prop_map(|(casing_variant, value)| WireOp::AttemptSpoofInternalHeader {
                casing_variant,
                value,
            }),
        1 => Just(WireOp::StripInternal),
        1 => proptest::option::of(prop_oneof![
            Just("GET".to_string()),
            Just("POST".to_string()),
            Just("PUT".to_string()),
        ])
        .prop_map(WireOp::SetMethod),
        1 => proptest::option::of(arb_path()).prop_map(WireOp::SetPath),
        1 => proptest::option::of(200u16..=599u16).prop_map(WireOp::SetStatus),
        3 => Just(WireOp::JsonRoundTrip),
    ]
}

fn spoof_header_name(variant: usize) -> &'static str {
    match variant % 4 {
        0 => "x-makefast-body-base64",
        1 => "X-Makefast-Body-Base64",
        2 => "X-MAKEFAST-BODY-BASE64",
        _ => "x-MaKeFaSt-BoDy-BaSe64",
    }
}

// ===========================================================================
// Proptest MBT Suite
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// MBT 1: Stateful Config & Approval-Mode Reference-Model State Machine.
    ///
    /// Executes sequences of config mutations against `MakefastConfig` and an independent
    /// `ConfigModelOracle`, verifying TOML serialize->parse roundtrips, validation
    /// invariants (including invalid input rejection and recovery), `[iac]` key checks,
    /// `skip_serializing_if` empty-section omission, and `resolve_approval_mode` precedence
    /// at every step.
    #[test]
    fn mbt_config_and_approval_state_machine(
        initial_name in arb_ident(),
        ops in proptest::collection::vec(arb_config_op(), 1..=25),
    ) {
        let mut cfg = MakefastConfig::named(initial_name.clone());
        let mut oracle = ConfigModelOracle::new(initial_name);

        assert_config_matches_oracle(&cfg, &oracle)?;

        for op in ops {
            apply_config_op(&mut cfg, &mut oracle, op);

            // In-memory state and approval precedence must always match oracle.
            assert_config_matches_oracle(&cfg, &oracle)?;

            // AppConfig::validate must match oracle's app validity rule.
            prop_assert_eq!(cfg.app.validate().is_ok(), oracle.expected_app_valid());

            // TOML serialize -> parse roundtrip must match oracle validity & values.
            let toml_str = cfg.to_toml_pretty().expect("MakefastConfig::to_toml_pretty");
            if oracle.expected_valid() {
                let parsed = MakefastConfig::from_toml_str(&toml_str)
                    .expect("valid config must round-trip through TOML");
                assert_config_matches_oracle(&parsed, &oracle)?;

                let orig_val = serde_json::to_value(&cfg).expect("orig to JSON Value");
                let parsed_val = serde_json::to_value(&parsed).expect("parsed to JSON Value");
                prop_assert_eq!(orig_val, parsed_val);

                // Generated TOML must have zero unknown [iac] keys.
                prop_assert!(IacConfig::unknown_keys(&toml_str).is_empty());
                prop_assert!(IacConfig::check_keys(&toml_str).is_ok());

                // Empty `[app]` and `[aws]` sections must be omitted from TOML.
                let doc: toml::Table = toml_str.parse().expect("valid TOML table");
                prop_assert_eq!(doc.contains_key("app"), !oracle.expected_app_empty());
                prop_assert_eq!(doc.contains_key("aws"), !oracle.expected_aws_empty());

                // Re-feed the round-tripped config into the next step.
                cfg = parsed;
            } else {
                let err = MakefastConfig::from_toml_str(&toml_str);
                prop_assert!(
                    err.is_err(),
                    "invalid config (project_valid={}, app_valid={}) must be rejected",
                    oracle.expected_project_valid(),
                    oracle.expected_app_valid()
                );
            }
        }
    }

    /// MBT 2: `[iac]` unknown-key detection & Levenshtein suggestion oracle.
    ///
    /// Verifies that unknown `[iac]` keys never prevent `MakefastConfig::from_toml_str`
    /// from parsing, while `IacConfig::unknown_keys` and `IacConfig::check_keys` match an
    /// independent Levenshtein reference oracle.
    #[test]
    fn mbt_iac_unknown_keys_and_suggestions(
        project_name in arb_ident(),
        engine in proptest::option::of(arb_iac_engine()),
        extra_keys in proptest::collection::btree_set(
            prop_oneof![
                Just("var_file".to_string()),
                Just("engnie".to_string()),
                Just("backend_conf".to_string()),
                Just("timout".to_string()),
                Just("binry".to_string()),
                Just("completely_unrelated_key".to_string()),
                Just("colour".to_string()),
            ],
            0..=4
        ),
    ) {
        let mut raw = format!("[project]\nname = \"{project_name}\"\n\n[iac]\ndir = \".\"\n");
        if let Some(eng) = engine {
            raw.push_str(&format!("engine = \"{}\"\n", eng.config_name()));
        }
        for k in &extra_keys {
            raw.push_str(&format!("{k} = \"placeholder\"\n"));
        }

        // Unknown `[iac]` keys must NOT break MakefastConfig parsing.
        let cfg = MakefastConfig::from_toml_str(&raw)
            .expect("unknown [iac] keys must not make makefast.toml unreadable");
        prop_assert_eq!(cfg.project.name, project_name);
        prop_assert_eq!(cfg.iac.engine, engine);

        let expected_sorted: Vec<String> = extra_keys.iter().cloned().collect();
        prop_assert_eq!(IacConfig::unknown_keys(&raw), expected_sorted.clone());

        let check_res = IacConfig::check_keys(&raw);
        if expected_sorted.is_empty() {
            prop_assert!(check_res.is_ok());
        } else {
            let err_msg = check_res.unwrap_err();
            for key in &expected_sorted {
                let quoted = format!("`{key}`");
                prop_assert!(
                    err_msg.contains(&quoted),
                    "expected {} in: {}",
                    quoted,
                    err_msg
                );
                let expected_suggestion = IacConfig::KEYS
                    .iter()
                    .map(|known| (ref_levenshtein(key, known), *known))
                    .filter(|(d, known)| *d <= (key.len().max(known.len()) / 3).max(1))
                    .min()
                    .map(|(_, known)| known);
                if let Some(suggestion) = expected_suggestion {
                    prop_assert!(
                        err_msg.contains(&format!("`{key}` (did you mean `{suggestion}`?)")),
                        "expected suggestion `{suggestion}` for `{key}` in: {err_msg}"
                    );
                } else {
                    prop_assert!(
                        !err_msg.contains(&format!("`{key}` (did you mean")),
                        "unexpected suggestion for `{key}` in: {err_msg}"
                    );
                }
            }
        }
    }

    /// MBT 3: Fork Contract Lifecycle State Machine (`src/fork.rs`).
    ///
    /// Executes multi-fork lifecycle transitions (`ForkSpec`, `ForkHandle`,
    /// `ForkRuntimeStatus`, `ForkCommandRecord`, `ForkStandinRule`, `IsolationProbeReport`,
    /// cluster fork metadata, compute modes) and verifies wire-contract serialization
    /// roundtrips and state invariants at every step against `ForkRegistryOracle`.
    #[test]
    fn mbt_fork_lifecycle_contract_state_machine(
        ops in proptest::collection::vec(arb_fork_op(), 1..=30),
    ) {
        let mut oracle = ForkRegistryOracle::default();

        for (step_idx, op) in ops.into_iter().enumerate() {
            match op {
                ForkOp::CreateFork {
                    slot,
                    backend,
                    compute_mode,
                    mask_pii,
                    virtual_time_offset_sec,
                    db_port,
                    egress_stub,
                    logical_bytes,
                    physical_delta_bytes,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    let spec = ForkSpec {
                        fork_id: fork_id.clone(),
                        source_dir: "/var/lib/makefast/golden".to_string(),
                        target_root: "/var/lib/makefast/forks".to_string(),
                        backend,
                        mask_pii,
                        mask_salt: format!("salt-{step_idx}"),
                        virtual_time_offset_sec,
                        db_port,
                        egress_stub_endpoint: egress_stub.clone(),
                    };
                    let handle = ForkHandle {
                        fork_id: fork_id.clone(),
                        created_at_utc: "2026-06-15T12:00:00Z".to_string(),
                        source_dir: spec.source_dir.clone(),
                        fork_dir: format!("{}/{fork_id}", spec.target_root),
                        backend_used: resolve_backend_kind(backend),
                        duration_ms: 42,
                        physical_delta_bytes,
                        logical_bytes,
                        db_port,
                        virtual_time_offset_sec,
                        network_sealed: false,
                        egress_stub_endpoint: egress_stub,
                        masking: None,
                    };
                    let mut runtime = ForkRuntimeStatus::default();
                    prop_assert_eq!(runtime.state, ForkRuntimeState::FilesOnly);
                    if compute_mode == ForkComputeMode::Cluster {
                        runtime.isolation_kind = "k8s_namespace".to_string();
                    }
                    let entry = ForkModelEntry {
                        spec,
                        record: ForkCommandRecord { handle, runtime },
                        standin_rules: Vec::new(),
                        last_probe: None,
                    };
                    oracle.active.insert(fork_id, entry);
                }
                ForkOp::StartService {
                    slot,
                    name,
                    port,
                    pid,
                    compute_mode,
                    healthy,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        if entry.record.runtime.services.len() < 4 {
                            entry.record.runtime.services.push(ForkServiceEndpoint {
                                name,
                                url: format!("http://127.0.0.1:{port}"),
                                port,
                                pid: Some(pid),
                                compute_mode,
                                healthy,
                            });
                            entry.record.runtime.state =
                                if entry.record.runtime.services.iter().all(|s| s.healthy) {
                                    ForkRuntimeState::Running
                                } else {
                                    ForkRuntimeState::Degraded
                                };
                        }
                    }
                }
                ForkOp::SetServiceHealth {
                    slot,
                    svc_idx,
                    healthy,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        if !entry.record.runtime.services.is_empty()
                            && entry.record.runtime.state != ForkRuntimeState::Stopped
                        {
                            let idx = svc_idx % entry.record.runtime.services.len();
                            entry.record.runtime.services[idx].healthy = healthy;
                            entry.record.runtime.state =
                                if entry.record.runtime.services.iter().all(|s| s.healthy) {
                                    ForkRuntimeState::Running
                                } else {
                                    ForkRuntimeState::Degraded
                                };
                        }
                    }
                }
                ForkOp::AttachDatabase {
                    slot,
                    name,
                    engine,
                    port,
                    pid,
                    pgdata,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        if entry.record.runtime.databases.len() < 3 {
                            let live_pid = if entry.record.runtime.state == ForkRuntimeState::Stopped
                            {
                                None
                            } else {
                                pid
                            };
                            entry.record.runtime.databases.push(ForkDatabaseEndpoint {
                                name: name.clone(),
                                engine: engine.clone(),
                                port,
                                pid: live_pid,
                                pgdata,
                                pg_ctl_bin: None,
                                run_as_user: None,
                                connection_uri: format!("{engine}://127.0.0.1:{port}/{name}"),
                            });
                            entry.record.handle.db_port = Some(port);
                        }
                    }
                }
                ForkOp::SealNetwork {
                    slot,
                    isolation_kind,
                    netns_name,
                    nft_table,
                    seatbelt_profile,
                    standin_endpoint,
                    standin_pid,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        entry.record.handle.network_sealed = true;
                        entry.record.handle.egress_stub_endpoint = Some(standin_endpoint.clone());
                        entry.record.runtime.network_sealed = true;
                        entry.record.runtime.isolation_kind = isolation_kind;
                        entry.record.runtime.netns_name = netns_name;
                        entry.record.runtime.nft_table = nft_table;
                        entry.record.runtime.seatbelt_profile = seatbelt_profile;
                        entry.record.runtime.standin_endpoint = Some(standin_endpoint);
                        if entry.record.runtime.state != ForkRuntimeState::Stopped {
                            entry.record.runtime.standin_pid = Some(standin_pid);
                        }
                    }
                }
                ForkOp::AddStandinRule { slot, rule } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        if entry.standin_rules.len() < 4 {
                            entry.standin_rules.push(rule);
                        }
                    }
                }
                ForkOp::RunIsolationProbe {
                    slot,
                    tcp_blocked,
                    udp_blocked,
                    dns_blocked,
                    dropped_before,
                    dropped_delta,
                    positive_control_passed,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        let dropped_after = dropped_before.map(|b| b.saturating_add(dropped_delta));
                        entry.last_probe = Some(IsolationProbeReport {
                            fork_id: fork_id.clone(),
                            isolation_kind: entry.record.runtime.isolation_kind.clone(),
                            tcp_blocked,
                            udp_blocked,
                            dns_blocked,
                            dropped_before,
                            dropped_after,
                            positive_control_passed,
                            details: format!("probe step {step_idx}"),
                        });
                    }
                }
                ForkOp::ConfigureCluster {
                    slot,
                    cluster_namespace,
                    source_namespace,
                    kube_context,
                    snapshot_name,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        entry.record.runtime.cluster_namespace = Some(cluster_namespace);
                        entry.record.runtime.source_namespace = Some(source_namespace);
                        entry.record.runtime.kube_context = Some(kube_context);
                        if entry.record.runtime.volume_snapshots.len() < 4 {
                            entry.record.runtime.volume_snapshots.push(snapshot_name);
                        }
                    }
                }
                ForkOp::AttachAwsEmulator {
                    slot,
                    port,
                    pid,
                    helper_pid,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        entry.record.runtime.aws_emulator_endpoint =
                            Some(format!("http://127.0.0.1:{port}"));
                        if entry.record.runtime.state != ForkRuntimeState::Stopped {
                            entry.record.runtime.aws_emulator_pid = Some(pid);
                            if entry.record.runtime.helper_pids.len() < 4 {
                                entry.record.runtime.helper_pids.push(helper_pid);
                            }
                        }
                    }
                }
                ForkOp::RecordMasking {
                    slot,
                    files_scanned,
                    fields_masked,
                    secrets_scrubbed,
                    seeded_account,
                } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        if entry.spec.mask_pii {
                            entry.record.handle.masking = Some(MaskingReport {
                                files_scanned,
                                fields_masked,
                                secrets_scrubbed,
                                seeded_accounts: vec![seeded_account],
                            });
                        }
                    }
                }
                ForkOp::StopFork { slot } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if let Some(entry) = oracle.active.get_mut(&fork_id) {
                        entry.record.runtime.state = ForkRuntimeState::Stopped;
                        entry.record.runtime.standin_pid = None;
                        entry.record.runtime.aws_emulator_pid = None;
                        entry.record.runtime.helper_pids.clear();
                        for svc in &mut entry.record.runtime.services {
                            svc.pid = None;
                        }
                        for db in &mut entry.record.runtime.databases {
                            db.pid = None;
                        }
                    }
                }
                ForkOp::DestroyFork { slot } => {
                    let fork_id = format!("fork-slot-{slot}");
                    if oracle.active.remove(&fork_id).is_some() {
                        oracle.destroyed_ids.push(fork_id);
                    }
                }
            }

            // Verify every active fork's wire contracts and invariants after every transition.
            for entry in oracle.active.values_mut() {
                verify_fork_entry_invariants(entry)?;
            }
        }
    }

    /// MBT 4: `ForkStandinRule` serde defaults & round-trip oracle.
    #[test]
    fn mbt_fork_standin_rule_defaults_and_roundtrip(
        host in arb_ident().prop_map(|h| format!("{h}.api.local")),
        body in arb_safe_text(),
    ) {
        let minimal_json = serde_json::json!({
            "host_pattern": host,
            "body": body,
        });
        let parsed: ForkStandinRule =
            serde_json::from_value(minimal_json).expect("deserialize minimal ForkStandinRule");
        prop_assert_eq!(parsed.path_prefix.as_str(), "/");
        prop_assert_eq!(parsed.status, 200);
        prop_assert_eq!(parsed.content_type.as_str(), "application/json");

        let toml_str = toml::to_string_pretty(&parsed).expect("serialize ForkStandinRule TOML");
        let parsed_toml: ForkStandinRule =
            toml::from_str(&toml_str).expect("deserialize ForkStandinRule TOML");
        prop_assert_eq!(parsed, parsed_toml);
    }

    /// MBT 5: Differential RFC 4648 Base64 Codec Oracle.
    ///
    /// Compares `encode_base64` / `decode_base64` against an independent bit-stream
    /// RFC 4648 encoder, verifies ASCII whitespace tolerance, and verifies rejection of
    /// malformed lengths, invalid characters, and misplaced padding.
    #[test]
    fn mbt_base64_codec_differential_oracle(
        bytes in proptest::collection::vec(any::<u8>(), 0..=1024),
        ws_positions in proptest::collection::vec((0usize..=1400usize, 0usize..4usize), 0..=16),
        bad_char in prop_oneof![Just('!'), Just('@'), Just('#'), Just('$'), Just('*'), Just('_')],
    ) {
        let encoded = encode_base64(&bytes);
        let expected = ref_encode_base64(&bytes);
        prop_assert_eq!(&encoded, &expected, "encode_base64 diverged from bit-stream oracle");
        prop_assert_eq!(decode_base64(&encoded), Some(bytes.clone()));

        // Inject arbitrary ASCII whitespace and verify decoder still recovers exact bytes.
        let mut with_ws = encoded.clone();
        for (pos, ws_kind) in ws_positions {
            let ws = match ws_kind {
                0 => ' ',
                1 => '\t',
                2 => '\n',
                _ => '\r',
            };
            let idx = pos % (with_ws.len() + 1);
            with_ws.insert(idx, ws);
        }
        prop_assert_eq!(decode_base64(&with_ws), Some(bytes.clone()));

        // Non-multiple-of-4 length must be rejected.
        let mut truncated = encoded.clone();
        truncated.push('A');
        prop_assert_eq!(decode_base64(&truncated), None);

        // Invalid alphabet character in a 4-char block must be rejected.
        let bad_block = format!("AAA{bad_char}");
        prop_assert_eq!(decode_base64(&bad_block), None);

        // Misplaced padding must be rejected.
        prop_assert_eq!(decode_base64("AA=A"), None);
        if !encoded.is_empty() {
            let mid_pad = format!("Zg=={encoded}");
            prop_assert_eq!(decode_base64(&mid_pad), None);
        }
    }

    /// MBT 6: Binary HTTP Message & OutboundCall Wire-Frame State Machine.
    ///
    /// Executes stateful sequences of UTF-8 body updates, binary body updates, explicit
    /// base64 updates, header edits, spoofed internal-header injection attempts, and JSON
    /// wire roundtrips against both `HttpMessage` and `OutboundCall`, verifying exact
    /// byte fidelity and wire-frame security invariants against `WireBodyOracle`.
    #[test]
    fn mbt_http_message_and_outbound_call_state_machine(
        ops in proptest::collection::vec(arb_wire_op(), 1..=25),
    ) {
        let mut msg = HttpMessage::default();
        let mut call = OutboundCall {
            target_origin: "https://upstream.example.test".to_string(),
            method: "POST".to_string(),
            path_and_query: "/v1/events".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 200,
            response_headers: BTreeMap::new(),
            response_body_utf8: String::new(),
        };
        let mut oracle = WireBodyOracle::new();

        for op in ops {
            match op {
                WireOp::SetBodyUtf8(text) => {
                    msg.set_body_bytes(text.as_bytes());
                    call.set_response_body_bytes(text.as_bytes());
                    oracle.raw_bytes = text.into_bytes();
                    oracle.is_binary = false;
                }
                WireOp::SetBodyBinary(bytes) => {
                    msg.set_body_bytes(&bytes);
                    call.set_response_body_bytes(&bytes);
                    oracle.is_binary = std::str::from_utf8(&bytes).is_err();
                    oracle.raw_bytes = bytes;
                }
                WireOp::SetBodyExplicitBase64(bytes) => {
                    msg.set_body_bytes_base64(&bytes);
                    call.set_response_body_bytes_base64(&bytes);
                    oracle.raw_bytes = bytes;
                    oracle.is_binary = true;
                }
                WireOp::InsertNormalHeader { key, value } => {
                    msg.headers.insert(key.clone(), value.clone());
                    call.response_headers.insert(key.clone(), value.clone());
                    oracle.headers.insert(key, value);
                }
                WireOp::RemoveNormalHeader(key) => {
                    msg.headers.remove(&key);
                    call.response_headers.remove(&key);
                    oracle.headers.remove(&key);
                }
                WireOp::AttemptSpoofInternalHeader {
                    casing_variant,
                    value,
                } => {
                    // Simulate untrusted wire JSON attempting to inject a reserved internal
                    // header into `headers` / `response_headers` without top-level `body_base64`.
                    let spoof_key = spoof_header_name(casing_variant);
                    let mut wire_msg = serde_json::to_value(&msg).expect("msg to Value");
                    wire_msg
                        .get_mut("headers")
                        .and_then(|v| v.as_object_mut())
                        .expect("headers object")
                        .insert(spoof_key.to_string(), serde_json::Value::String(value.clone()));
                    let parsed_msg: HttpMessage =
                        serde_json::from_value(wire_msg).expect("deserialize spoofed HttpMessage");
                    prop_assert_eq!(parsed_msg.raw_body_bytes(), oracle.raw_bytes.clone());
                    prop_assert_eq!(parsed_msg.is_binary_body(), oracle.is_binary);

                    let mut wire_call = serde_json::to_value(&call).expect("call to Value");
                    wire_call
                        .get_mut("response_headers")
                        .and_then(|v| v.as_object_mut())
                        .expect("response_headers object")
                        .insert(spoof_key.to_string(), serde_json::Value::String(value));
                    let parsed_call: OutboundCall =
                        serde_json::from_value(wire_call).expect("deserialize spoofed OutboundCall");
                    prop_assert_eq!(parsed_call.raw_response_body_bytes(), oracle.raw_bytes.clone());
                    prop_assert_eq!(parsed_call.is_binary_response_body(), oracle.is_binary);
                }
                WireOp::StripInternal => {
                    strip_internal_replay_headers(&mut msg.headers);
                    strip_internal_replay_headers(&mut call.response_headers);
                    if oracle.is_binary {
                        // Stripping internal header drops binary payload; body falls back to preview.
                        oracle.raw_bytes = oracle.expected_body_utf8().into_bytes();
                        oracle.is_binary = false;
                    }
                }
                WireOp::SetMethod(m) => {
                    msg.method = m.clone();
                    oracle.method = m;
                }
                WireOp::SetPath(p) => {
                    msg.path = p.clone();
                    oracle.path = p;
                }
                WireOp::SetStatus(s) => {
                    msg.status = s;
                    oracle.status = s;
                }
                WireOp::JsonRoundTrip => {
                    let msg_json = serde_json::to_string(&msg).expect("serialize HttpMessage");
                    let msg_val: serde_json::Value =
                        serde_json::from_str(&msg_json).expect("parse HttpMessage JSON");
                    // Internal header must NEVER appear inside serialized wire `headers`.
                    let wire_hdrs = msg_val
                        .get("headers")
                        .and_then(|v| v.as_object())
                        .expect("wire headers object");
                    for k in wire_hdrs.keys() {
                        prop_assert!(!k.eq_ignore_ascii_case(INTERNAL_BODY_BASE64_HEADER));
                    }
                    prop_assert_eq!(msg_val.get("body_base64").is_some(), oracle.is_binary);
                    msg = serde_json::from_str(&msg_json).expect("deserialize HttpMessage");

                    let call_json = serde_json::to_string(&call).expect("serialize OutboundCall");
                    let call_val: serde_json::Value =
                        serde_json::from_str(&call_json).expect("parse OutboundCall JSON");
                    let call_hdrs = call_val
                        .get("response_headers")
                        .and_then(|v| v.as_object())
                        .expect("wire response_headers object");
                    for k in call_hdrs.keys() {
                        prop_assert!(!k.eq_ignore_ascii_case(INTERNAL_BODY_BASE64_HEADER));
                    }
                    prop_assert_eq!(
                        call_val.get("response_body_base64").is_some(),
                        oracle.is_binary
                    );
                    call = serde_json::from_str(&call_json).expect("deserialize OutboundCall");
                }
            }

            // Step-level invariants against WireBodyOracle.
            prop_assert_eq!(msg.is_binary_body(), oracle.is_binary);
            prop_assert_eq!(msg.raw_body_bytes(), oracle.raw_bytes.clone());
            prop_assert_eq!(&msg.body_utf8, &oracle.expected_body_utf8());
            prop_assert_eq!(&msg.method, &oracle.method);
            prop_assert_eq!(&msg.path, &oracle.path);
            prop_assert_eq!(msg.status, oracle.status);

            prop_assert_eq!(call.is_binary_response_body(), oracle.is_binary);
            prop_assert_eq!(call.raw_response_body_bytes(), oracle.raw_bytes.clone());
            prop_assert_eq!(call.raw_body_bytes(), oracle.raw_bytes.clone());
            prop_assert_eq!(&call.response_body_utf8, &oracle.expected_body_utf8());

            // Non-internal headers must match oracle exactly.
            let mut visible_msg_headers = msg.headers.clone();
            strip_internal_replay_headers(&mut visible_msg_headers);
            prop_assert_eq!(&visible_msg_headers, &oracle.headers);

            let mut visible_call_headers = call.response_headers.clone();
            strip_internal_replay_headers(&mut visible_call_headers);
            prop_assert_eq!(&visible_call_headers, &oracle.headers);
        }
    }

    /// MBT 7: Full `ReplayCorpus` Binary Wire-Frame Fidelity Oracle.
    ///
    /// Builds multi-exchange corpora mixing arbitrary UTF-8 and raw binary payloads across
    /// inbound requests, recorded responses, and outbound calls, verifying JSON roundtrips
    /// preserve bit-exact payloads and SHA-256 digests without leaking internal headers.
    #[test]
    fn mbt_replay_corpus_wire_frame_fidelity(
        payloads in proptest::collection::vec(
            (
                proptest::collection::vec(any::<u8>(), 0..=600),
                proptest::collection::vec(any::<u8>(), 0..=600),
                proptest::collection::vec(any::<u8>(), 0..=600),
            ),
            1..=4
        ),
    ) {
        let mut exchanges = Vec::with_capacity(payloads.len());
        let mut expected_digests = Vec::with_capacity(payloads.len());

        for (idx, (req_bytes, resp_bytes, out_bytes)) in payloads.iter().enumerate() {
            let mut inbound_request = HttpMessage {
                method: Some("POST".to_string()),
                path: Some(format!("/api/v1/items/{idx}")),
                status: None,
                headers: BTreeMap::from([(
                    "content-type".to_string(),
                    "application/octet-stream".to_string(),
                )]),
                body_utf8: String::new(),
            };
            inbound_request.set_body_bytes(req_bytes);

            let mut recorded_response = HttpMessage {
                method: None,
                path: None,
                status: Some(200),
                headers: BTreeMap::from([("x-seq".to_string(), idx.to_string())]),
                body_utf8: String::new(),
            };
            recorded_response.set_body_bytes(resp_bytes);

            let mut outbound = OutboundCall {
                target_origin: "https://downstream.example.test".to_string(),
                method: "GET".to_string(),
                path_and_query: format!("/blob/{idx}"),
                request_body_sha256: sha256_hex(req_bytes),
                status: 200,
                response_headers: BTreeMap::from([("x-out".to_string(), "1".to_string())]),
                response_body_utf8: String::new(),
            };
            outbound.set_response_body_bytes(out_bytes);

            expected_digests.push((
                sha256_hex(req_bytes),
                sha256_hex(resp_bytes),
                sha256_hex(out_bytes),
            ));

            exchanges.push(RecordedExchange {
                exchange_id: format!("ex-{idx}"),
                recorded_at_utc: "2026-06-15T12:00:00Z".to_string(),
                inbound_request,
                recorded_response,
                outbound_calls: vec![outbound],
                sql_query_count: Some(idx as u64),
            });
        }

        let corpus = ReplayCorpus {
            corpus_id: "corpus-mbt".to_string(),
            created_at_utc: "2026-06-15T12:00:00Z".to_string(),
            pii_scrubbed: true,
            exchanges,
        };

        let json = serde_json::to_string(&corpus).expect("serialize ReplayCorpus");
        prop_assert!(
            !json.to_ascii_lowercase().contains(INTERNAL_BODY_BASE64_HEADER),
            "internal replay header must never leak into serialized ReplayCorpus JSON"
        );

        let rt: ReplayCorpus = serde_json::from_str(&json).expect("deserialize ReplayCorpus");
        prop_assert_eq!(rt.exchanges.len(), payloads.len());

        for ((ex, (req_bytes, resp_bytes, out_bytes)), (req_sha, resp_sha, out_sha)) in rt
            .exchanges
            .iter()
            .zip(payloads.iter())
            .zip(expected_digests.iter())
        {
            prop_assert_eq!(&ex.inbound_request.raw_body_bytes(), req_bytes);
            prop_assert_eq!(&sha256_hex(&ex.inbound_request.raw_body_bytes()), req_sha);

            prop_assert_eq!(&ex.recorded_response.raw_body_bytes(), resp_bytes);
            prop_assert_eq!(&sha256_hex(&ex.recorded_response.raw_body_bytes()), resp_sha);

            let out = &ex.outbound_calls[0];
            prop_assert_eq!(&out.raw_response_body_bytes(), out_bytes);
            prop_assert_eq!(&sha256_hex(&out.raw_response_body_bytes()), out_sha);
            prop_assert_eq!(&out.request_body_sha256, req_sha);
        }
    }
}
