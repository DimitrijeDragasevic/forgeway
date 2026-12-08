//! Shared configuration (`makefast.toml`), wire contracts, and cross-subsystem
//! domain models for the Makefast workspace.

pub mod fork;
pub use fork::*;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid makefast.toml: {0}")]
    InvalidConfig(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("operation failed: {0}")]
    Operation(String),
}

// ---------------------------------------------------------------------------
// 1. Project Configuration (`makefast.toml`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CloudProvider {
    Aws,
    Gcp,
    Azure,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalMode {
    /// Runs all proof checks and posts evidence without gating merge (calibration mode).
    Shadow,
    /// Opens/checks the PR and waits for a distinct human approver.
    #[default]
    Ask,
    /// Merges automatically when every check passes and risk is Low.
    Auto,
    /// Reports intended changes without opening or merging anything automatically.
    Propose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackendPreference {
    #[default]
    Auto,
    Btrfs,
    Zfs,
    Apfs,
    XfsReflink,
    Copy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MakefastConfig {
    pub project: ProjectConfig,
    #[serde(default)]
    pub iac: IacConfig,
    #[serde(default)]
    pub approval: ApprovalConfig,
    /// `[app]`: the services and databases the user confirmed during `makefast init`.
    #[serde(default, skip_serializing_if = "AppConfig::is_empty")]
    pub app: AppConfig,
    #[serde(default)]
    pub fork: ForkPolicyConfig,
    /// Older shape, still read by the worker and incident code. `init` does not write it.
    #[serde(default)]
    pub database: Option<DatabaseSpec>,
    /// Older shape, still read by the worker and telemetry code. `init` does not write it.
    #[serde(default)]
    pub services: Vec<ServiceSpec>,
    #[serde(default)]
    pub replay: ReplayPolicyConfig,
    #[serde(default)]
    pub browser: BrowserPolicyConfig,
    /// Optional `[aws]` live production deployment metadata (account, region, CloudFront, Lambda, S3, ECR, ACM).
    #[serde(default, skip_serializing_if = "AwsDeploymentConfig::is_empty")]
    pub aws: AwsDeploymentConfig,
}

/// `[aws]` section of `makefast.toml` linking a project to its live AWS Serverless or BYOC stack.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsDeploymentConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub architecture: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudfront_distribution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudfront_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lambda_function_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_assets_bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecr_repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudformation_stack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acm_certificate_arn: Option<String>,
}

impl AwsDeploymentConfig {
    pub fn is_empty(&self) -> bool {
        self.account_id.is_none()
            && self.region.is_none()
            && self.architecture.is_none()
            && self.live_url.is_none()
            && self.cloudfront_distribution_id.is_none()
            && self.cloudfront_domain.is_none()
            && self.lambda_function_name.is_none()
            && self.s3_assets_bucket.is_none()
            && self.ecr_repository.is_none()
            && self.cloudformation_stack.is_none()
            && self.acm_certificate_arn.is_none()
    }
}

/// `[project]` section of `makefast.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    #[serde(default = "default_branch_name")]
    pub default_branch: String,
    /// The cloud the user named. Never inferred from file contents (slice 1, Decision 1).
    #[serde(default)]
    pub cloud: Option<CloudProvider>,
}

impl ProjectConfig {
    /// A project with only a name: the default branch is `main` and no cloud is set.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            default_branch: default_branch_name(),
            cloud: None,
        }
    }
}

fn default_branch_name() -> String {
    "main".to_string()
}

/// Infrastructure-as-code engine Makefast drives (`product-plan.md §3.2`). OpenTofu is
/// the default; Terraform is always the customer's own binary and is never shipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IacEngineKind {
    OpenTofu,
    Terraform,
}

impl IacEngineKind {
    /// Executable basename looked up on `PATH`.
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::OpenTofu => "tofu",
            Self::Terraform => "terraform",
        }
    }

    /// Value written in `makefast.toml` and accepted by `--engine`.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::OpenTofu => "opentofu",
            Self::Terraform => "terraform",
        }
    }
}

impl std::fmt::Display for IacEngineKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::OpenTofu => "OpenTofu",
            Self::Terraform => "Terraform",
        })
    }
}

/// `[iac]` section of `makefast.toml`: which engine runs plans, where, with which binary,
/// variable files, backend settings and time limit. Unknown keys are ignored when the file
/// is read, like everywhere else in it, so other commands are not affected;
/// [`IacConfig::check_keys`] refuses them for `makefast plan`, which reads this section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacConfig {
    /// Engine chosen by the customer. When absent, `makefast plan` uses what the repository
    /// indicates (lock file registry, `.tofu` files, version files) and otherwise OpenTofu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<IacEngineKind>,
    /// Root module directory, relative to `makefast.toml`.
    #[serde(default = "default_iac_dir")]
    pub dir: String,
    /// Path to the engine binary, relative to `makefast.toml`. When absent, the binary is
    /// looked up on `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Variable files passed to `plan` with `-var-file`, in order, relative to
    /// `makefast.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub var_files: Vec<String>,
    /// Backend settings passed to `init` with `-backend-config`, in order: a `key=value`
    /// setting, or a file relative to `makefast.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backend_config: Vec<String>,
    /// Limit for each engine command, such as `45m` or `2h` (default 30 minutes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
}

impl IacConfig {
    /// Every key this section reads.
    pub const KEYS: [&'static str; 6] = [
        "engine",
        "dir",
        "binary",
        "var_files",
        "backend_config",
        "timeout",
    ];

    /// An error naming each key under `[iac]` in `raw` (a whole `makefast.toml`) that this
    /// section does not read, with the closest known key when one is near.
    pub fn check_keys(raw: &str) -> Result<(), String> {
        let unknown = Self::unknown_keys(raw);
        if unknown.is_empty() {
            return Ok(());
        }
        let described: Vec<String> = unknown
            .iter()
            .map(|key| match Self::closest_key(key) {
                Some(known) => format!("`{key}` (did you mean `{known}`?)"),
                None => format!("`{key}`"),
            })
            .collect();
        Err(format!(
            "unknown key{} under [iac]: {}. The keys are {}",
            if unknown.len() == 1 { "" } else { "s" },
            described.join(", "),
            Self::KEYS.join(", ")
        ))
    }

    /// The known key nearest to `key` by edit distance, when it is at most a third of the
    /// longer name away (at least 1): `var_file` gives `var_files`, `colour` nothing.
    fn closest_key(key: &str) -> Option<&'static str> {
        Self::KEYS
            .iter()
            .map(|known| (edit_distance(key, known), *known))
            .filter(|(d, known)| *d <= (key.len().max(known.len()) / 3).max(1))
            .min()
            .map(|(_, known)| known)
    }

    /// Keys under `[iac]` in `raw` (a whole `makefast.toml`) that this section does not
    /// read, sorted. Empty when the text does not parse or has no `[iac]` table.
    pub fn unknown_keys(raw: &str) -> Vec<String> {
        let Ok(doc) = raw.parse::<toml::Table>() else {
            return Vec::new();
        };
        let Some(iac) = doc.get("iac").and_then(toml::Value::as_table) else {
            return Vec::new();
        };
        iac.keys()
            .filter(|k| !Self::KEYS.contains(&k.as_str()))
            .cloned()
            .collect()
    }
}

/// Levenshtein distance between two strings, by characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = diagonal + usize::from(ca != *cb);
            diagonal = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[b.len()]
}

fn default_iac_dir() -> String {
    ".".to_string()
}

impl Default for IacConfig {
    fn default() -> Self {
        Self {
            engine: None,
            dir: default_iac_dir(),
            binary: None,
            var_files: Vec::new(),
            backend_config: Vec::new(),
            timeout: None,
        }
    }
}

/// `[approval]` section of `makefast.toml` (`product-plan.md §3.4`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalConfig {
    /// Default mode for every change: `auto`, `ask` (the default) or `propose`.
    #[serde(default)]
    pub mode: ApprovalMode,
    #[serde(default = "default_true")]
    pub require_distinct_approver: bool,
    #[serde(default)]
    pub overrides: BTreeMap<String, ApprovalMode>,
}

impl Default for ApprovalConfig {
    fn default() -> Self {
        Self {
            mode: ApprovalMode::Ask,
            require_distinct_approver: true,
            overrides: BTreeMap::new(),
        }
    }
}

fn default_true() -> bool {
    true
}

/// `[app]` section of `makefast.toml`: what the user confirmed runs the application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<AppService>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub databases: Vec<AppDatabase>,
}

impl AppConfig {
    pub fn is_empty(&self) -> bool {
        self.services.is_empty() && self.databases.is_empty()
    }

    /// Every entry needs a name and at least one of `dockerfile`, `compose_file` or `image`.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        let entries = self
            .services
            .iter()
            .map(|s| ("app.services", &s.name, s.has_source()))
            .chain(
                self.databases
                    .iter()
                    .map(|d| ("app.databases", &d.name, d.has_source())),
            );
        for (section, name, has_source) in entries {
            if name.trim().is_empty() {
                return Err(ProtocolError::InvalidConfig(format!(
                    "an entry in [[{section}]] has an empty name"
                )));
            }
            if !has_source {
                return Err(ProtocolError::InvalidConfig(format!(
                    "[[{section}]] `{name}` needs at least one of dockerfile, compose_file or image"
                )));
            }
        }
        Ok(())
    }
}

/// A service the user confirmed: built from a Dockerfile, declared in a compose file, or both.
/// Paths are relative to `makefast.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppService {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dockerfile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_file: Option<String>,
    /// The service's key in `compose_file`, when it differs from `name` or is needed to find it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

impl AppService {
    fn has_source(&self) -> bool {
        self.dockerfile.is_some() || self.compose_file.is_some() || self.image.is_some()
    }
}

/// A database the user confirmed, usually declared in a compose file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppDatabase {
    pub name: String,
    /// `postgres`, `mysql`, `mariadb`, `mongodb`, `redis`, ..., or `unknown`.
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compose_service: Option<String>,
}

impl AppDatabase {
    fn has_source(&self) -> bool {
        self.compose_file.is_some() || self.image.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkPolicyConfig {
    #[serde(default)]
    pub backend: StorageBackendPreference,
    #[serde(default)]
    pub compute: ForkComputeMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_root: Option<String>,
    #[serde(default)]
    pub golden_parent_path: Option<String>,
    #[serde(default = "default_true")]
    pub mask_pii: bool,
    #[serde(default = "default_max_lock_ms")]
    pub max_lock_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub standin_rules: Vec<ForkStandinRule>,
}

impl Default for ForkPolicyConfig {
    fn default() -> Self {
        Self {
            backend: StorageBackendPreference::Auto,
            compute: ForkComputeMode::Auto,
            data_dir: None,
            target_root: None,
            golden_parent_path: None,
            mask_pii: true,
            max_lock_ms: default_max_lock_ms(),
            standin_rules: Vec::new(),
        }
    }
}

fn default_max_lock_ms() -> u64 {
    250
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseSpec {
    #[serde(default = "default_db_engine")]
    pub engine: String,
    #[serde(default = "default_pg_port")]
    pub port: u16,
    #[serde(default)]
    pub data_dir: Option<String>,
    #[serde(default)]
    pub migrations_dir: Option<String>,
}

fn default_db_engine() -> String {
    "postgres".to_string()
}

fn default_pg_port() -> u16 {
    5432
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServiceSpec {
    pub name: String,
    pub command: String,
    pub port: u16,
    #[serde(default = "default_health_path")]
    pub health_path: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_health_path() -> String {
    "/healthz".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayPolicyConfig {
    #[serde(default = "default_max_added_queries")]
    pub max_added_queries_per_req: i64,
    #[serde(default = "default_true")]
    pub fail_on_5xx_increase: bool,
    #[serde(default = "default_true")]
    pub fail_on_schema_break: bool,
    #[serde(default)]
    pub ignore_headers: Vec<String>,
}

impl Default for ReplayPolicyConfig {
    fn default() -> Self {
        Self {
            max_added_queries_per_req: default_max_added_queries(),
            fail_on_5xx_increase: true,
            fail_on_schema_break: true,
            ignore_headers: vec!["date".to_string(), "x-request-id".to_string()],
        }
    }
}

fn default_max_added_queries() -> i64 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserPolicyConfig {
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default = "default_viewport_w")]
    pub viewport_width: u32,
    #[serde(default = "default_viewport_h")]
    pub viewport_height: u32,
    #[serde(default = "default_seed")]
    pub seed: u64,
    #[serde(default)]
    pub max_pixel_diff: u64,
    #[serde(default)]
    pub routes: Vec<String>,
}

impl Default for BrowserPolicyConfig {
    fn default() -> Self {
        Self {
            binary_path: None,
            viewport_width: default_viewport_w(),
            viewport_height: default_viewport_h(),
            seed: default_seed(),
            max_pixel_diff: 0,
            routes: vec!["/".to_string()],
        }
    }
}

fn default_viewport_w() -> u32 {
    1280
}
fn default_viewport_h() -> u32 {
    720
}
fn default_seed() -> u64 {
    0x4d41_4b45_4641_5354
}

impl MakefastConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ProtocolError> {
        let cfg: Self =
            toml::from_str(raw).map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
        if cfg.project.name.trim().is_empty() {
            return Err(ProtocolError::InvalidConfig(
                "project.name must not be empty".to_string(),
            ));
        }
        cfg.app.validate()?;
        Ok(cfg)
    }

    /// The configuration used when a repository has no `makefast.toml`: the project name and
    /// defaults, with no cloud, database, services or approval overrides.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            project: ProjectConfig::named(name),
            iac: IacConfig::default(),
            approval: ApprovalConfig::default(),
            app: AppConfig::default(),
            fork: ForkPolicyConfig::default(),
            database: None,
            services: Vec::new(),
            replay: ReplayPolicyConfig::default(),
            browser: BrowserPolicyConfig::default(),
            aws: AwsDeploymentConfig::default(),
        }
    }

    pub fn to_toml_pretty(&self) -> Result<String, ProtocolError> {
        toml::to_string_pretty(self).map_err(|e| ProtocolError::Serialization(e.to_string()))
    }

    pub fn resolve_approval_mode(
        &self,
        category: Option<&str>,
        environment: Option<&str>,
    ) -> ApprovalMode {
        if let Some(env_name) = environment {
            if let Some(mode) = self.approval.overrides.get(env_name) {
                return *mode;
            }
        }
        if let Some(cat) = category {
            if let Some(mode) = self.approval.overrides.get(cat) {
                return *mode;
            }
        }
        self.approval.mode
    }
}

// ---------------------------------------------------------------------------
// 2. Subsystem: CoW Fork & Shadow-Masked Golden Parent (`mf-fork`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackendKind {
    Btrfs,
    Zfs,
    ApfsClone,
    XfsReflink,
    HardlinkCopy,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkSpec {
    pub fork_id: String,
    pub source_dir: String,
    pub target_root: String,
    pub backend: StorageBackendPreference,
    pub mask_pii: bool,
    pub mask_salt: String,
    pub virtual_time_offset_sec: i64,
    pub db_port: Option<u16>,
    pub egress_stub_endpoint: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MaskingReport {
    pub files_scanned: usize,
    pub fields_masked: usize,
    pub secrets_scrubbed: usize,
    pub seeded_accounts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForkHandle {
    pub fork_id: String,
    pub created_at_utc: String,
    pub source_dir: String,
    pub fork_dir: String,
    pub backend_used: StorageBackendKind,
    pub duration_ms: u64,
    pub physical_delta_bytes: u64,
    pub logical_bytes: u64,
    pub db_port: Option<u16>,
    pub virtual_time_offset_sec: i64,
    pub network_sealed: bool,
    pub egress_stub_endpoint: Option<String>,
    pub masking: Option<MaskingReport>,
}

// ---------------------------------------------------------------------------
// 3. Subsystem: L7 Record/Replay & Tri-Fork Proof (`mf-replay`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpMessage {
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_utf8: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboundCall {
    pub target_origin: String,
    pub method: String,
    pub path_and_query: String,
    pub request_body_sha256: String,
    pub status: u16,
    pub response_headers: BTreeMap<String, String>,
    pub response_body_utf8: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedExchange {
    pub exchange_id: String,
    pub recorded_at_utc: String,
    pub inbound_request: HttpMessage,
    pub recorded_response: HttpMessage,
    #[serde(default)]
    pub outbound_calls: Vec<OutboundCall>,
    #[serde(default)]
    pub sql_query_count: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayCorpus {
    pub corpus_id: String,
    pub created_at_utc: String,
    pub pii_scrubbed: bool,
    pub exchanges: Vec<RecordedExchange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehavioralDiffKind {
    StatusChanged,
    JsonFieldAdded,
    JsonFieldRemoved,
    JsonTypeChanged,
    JsonValueChanged,
    BodyTextChanged,
    SqlQueryRegression,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointDelta {
    pub exchange_id: String,
    pub method: String,
    pub path: String,
    pub base_status: u16,
    pub candidate_status: u16,
    pub kind: BehavioralDiffKind,
    pub json_path: String,
    pub base_summary: String,
    pub candidate_summary: String,
    pub is_breaking: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbLockProof {
    pub migration_files_applied: usize,
    pub max_access_exclusive_ms: u64,
    pub max_allowed_lock_ms: u64,
    pub blocked_queries_observed: u64,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TriForkProofReport {
    pub total_exchanges: usize,
    pub identical_count: usize,
    pub auto_masked_noise_paths: Vec<String>,
    pub deltas: Vec<EndpointDelta>,
    pub breaking_deltas: usize,
    pub base_5xx_count: usize,
    pub candidate_5xx_count: usize,
    pub base_sql_queries: u64,
    pub candidate_sql_queries: u64,
    pub db_lock_proof: Option<DbLockProof>,
    pub passed: bool,
}

// ---------------------------------------------------------------------------
// 4. Subsystem: Deterministic Browser Harness & DeFlaker (`mf-browser`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlakeVerdict {
    DeterministicPass,
    TrueCandidateRegression,
    PreExistingBaseFlake,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserRouteProof {
    pub route: String,
    pub base_dom_sha256: String,
    pub candidate_dom_sha256: String,
    pub base_png_sha256: String,
    pub candidate_png_sha256: String,
    pub diff_pixels: u64,
    pub console_errors_added: usize,
    pub unmatched_network_requests: usize,
    pub verdict: FlakeVerdict,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserProofReport {
    pub seed: u64,
    pub viewport: (u32, u32),
    pub routes_checked: usize,
    pub pixel_identical_routes: usize,
    pub true_regressions: usize,
    pub flakes_quarantined: usize,
    pub route_proofs: Vec<BrowserRouteProof>,
    pub passed: bool,
}

// ---------------------------------------------------------------------------
// 5. Subsystem: IaC Plan, SQL Lint, Asymmetric Risk Gate & DSSE (`mf-gate`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceActionCounts {
    pub create: usize,
    pub update: usize,
    pub replace: usize,
    pub delete: usize,
    pub no_op: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IacBlastRadiusReport {
    pub engine: String,
    pub actions: ResourceActionCounts,
    pub destructive_resources: Vec<String>,
    pub iam_or_network_changes: Vec<String>,
    pub estimated_monthly_delta_usd: f64,
    pub risk_floor: RiskLevel,
    pub passed_policy: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlLintFinding {
    pub file: String,
    pub statement_index: usize,
    pub rule_id: String,
    pub severity: RiskLevel,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlMigrationLintReport {
    pub files_checked: usize,
    pub statements_checked: usize,
    pub findings: Vec<SqlLintFinding>,
    pub risk_floor: RiskLevel,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalCheckSignal {
    pub source: String,
    pub passed: bool,
    pub raised_risk: Option<RiskLevel>,
    pub summary: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateAction {
    ShadowReportOnly,
    ProposeOnly,
    AwaitHumanApproval,
    AutoMergeAllowed,
    BlockedFailedChecks,
    BlockedSelfApproval,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofBundleInput {
    pub repo: String,
    pub pr_number: Option<u64>,
    pub base_commit: String,
    pub candidate_commit: String,
    #[serde(default)]
    pub change_category: Option<String>,
    #[serde(default)]
    pub environment: Option<String>,
    pub triggering_actor: String,
    #[serde(default)]
    pub approving_actor: Option<String>,
    #[serde(default)]
    pub tri_fork: Option<TriForkProofReport>,
    #[serde(default)]
    pub browser: Option<BrowserProofReport>,
    #[serde(default)]
    pub iac: Option<IacBlastRadiusReport>,
    #[serde(default)]
    pub sql_lint: Option<SqlMigrationLintReport>,
    #[serde(default)]
    pub external_signals: Vec<ExternalCheckSignal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateDecision {
    pub effective_mode: ApprovalMode,
    pub computed_risk: RiskLevel,
    pub checks_passed: bool,
    pub distinct_approver_satisfied: bool,
    pub action: GateAction,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DsseSignature {
    pub keyid: String,
    pub sig_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DsseEnvelope {
    pub payload_type: String,
    pub payload_base64: String,
    pub signatures: Vec<DsseSignature>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedAuditReceipt {
    pub receipt_id: String,
    pub created_at_utc: String,
    pub statement_sha256: String,
    pub compliance_controls: Vec<String>,
    pub decision: GateDecision,
    pub envelope: DsseEnvelope,
}

// ---------------------------------------------------------------------------
// 6. Subsystem: State Store, PR Proof Adapter & MCP Operations (`mf-forge-mcp`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProofRunSummary {
    pub run_id: String,
    pub created_at_utc: String,
    pub repo: String,
    pub pr_number: Option<u64>,
    pub candidate_commit: String,
    pub decision: GateDecision,
    pub receipt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tri_fork_p99_delta_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_diff_pixels: Option<u64>,
}

/// Service interface bridging the unified orchestrator (`mf-cli`) and the
/// stateless MCP server (`mf-forge-mcp`).
pub trait MakefastOperations: Send + Sync {
    fn fork_create(&self, spec: ForkSpec) -> Result<ForkHandle, ProtocolError>;
    fn fork_list(&self) -> Result<Vec<ForkHandle>, ProtocolError>;
    fn fork_destroy(&self, fork_id: &str) -> Result<bool, ProtocolError>;
    fn plan_score(&self, raw_plan_json: &str) -> Result<IacBlastRadiusReport, ProtocolError>;
    fn prove_evaluate(
        &self,
        bundle: ProofBundleInput,
    ) -> Result<(GateDecision, SignedAuditReceipt, String), ProtocolError>;
    fn receipt_verify(
        &self,
        receipt: &SignedAuditReceipt,
        public_key_hex: &str,
    ) -> Result<bool, ProtocolError>;
}

// ---------------------------------------------------------------------------
// 7. Phase 2 Contracts: Incidents, Control Plane, UI Snapshot & Cloud IaC
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertSource {
    PagerDuty,
    Datadog,
    OpenTelemetry,
    Generic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncidentAlert {
    pub incident_id: String,
    pub source: AlertSource,
    pub service: String,
    pub title: String,
    pub triggered_at_utc: String,
    #[serde(default)]
    pub failing_route: Option<String>,
    #[serde(default)]
    pub error_rate_pct: Option<f64>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoldenSnapshotEntry {
    pub snapshot_id: String,
    pub created_at_utc: String,
    pub path: String,
    pub commit_sha: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentReproStatus {
    Pending,
    Reproduced,
    NotReproduced,
    FixProven,
    FixFailed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IncidentReport {
    pub incident_id: String,
    pub alert: IncidentAlert,
    #[serde(default)]
    pub selected_snapshot_id: Option<String>,
    #[serde(default)]
    pub repro_fork_id: Option<String>,
    pub status: IncidentReproStatus,
    #[serde(default)]
    pub failing_exchange_ids: Vec<String>,
    pub before_5xx_count: usize,
    #[serde(default)]
    pub after_5xx_count: Option<usize>,
    #[serde(default)]
    pub proven_fix_commit: Option<String>,
    #[serde(default)]
    pub receipt_id: Option<String>,
    #[serde(default)]
    pub pr_title: Option<String>,
    #[serde(default)]
    pub pr_body_markdown: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    PrProof,
    MergeGroupProof,
    IncidentRepro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Pending,
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlJob {
    pub job_id: String,
    pub kind: JobKind,
    pub status: JobStatus,
    pub repo: String,
    #[serde(default)]
    pub pr_number: Option<u64>,
    pub commit_sha: String,
    pub payload_json: String,
    #[serde(default)]
    pub worker_id: Option<String>,
    pub created_at_utc: String,
    pub updated_at_utc: String,
    pub attempts: u32,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlEvent {
    pub seq: u64,
    pub timestamp_utc: String,
    pub event_type: String,
    pub summary: String,
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardSnapshot {
    pub project_name: String,
    pub approval_mode: ApprovalMode,
    #[serde(default)]
    pub cloud: Option<CloudProvider>,
    pub public_key_hex: String,
    #[serde(default)]
    pub active_forks: Vec<ForkHandle>,
    #[serde(default)]
    pub recent_runs: Vec<ProofRunSummary>,
    #[serde(default)]
    pub recent_receipts: Vec<SignedAuditReceipt>,
    #[serde(default)]
    pub recent_incidents: Vec<IncidentReport>,
    #[serde(default)]
    pub queued_jobs: Vec<ControlJob>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedFile {
    pub relative_path: String,
    pub content: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudGenerationPlan {
    pub provider: CloudProvider,
    pub project_name: String,
    pub region: String,
    pub include_managed_k8s: bool,
    pub include_flux_gitops: bool,
    pub estimated_base_monthly_usd: f64,
    pub files: Vec<GeneratedFile>,
}

// ---------------------------------------------------------------------------
// 8. Phase 3 Contracts: Workflow Runner, Agent Harness, VPC Worker,
//    Brownfield Drift/Policy & Progressive Rollouts/FinOps
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowStepResult {
    pub step_index: usize,
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    pub outcome: String,
    #[serde(default)]
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    #[serde(default)]
    pub snapshot_dir: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowJobRunReport {
    pub run_id: String,
    pub workflow_name: String,
    pub job_id: String,
    pub commit_sha: String,
    #[serde(default)]
    pub resumed_from_step: Option<usize>,
    pub passed: bool,
    pub steps: Vec<WorkflowStepResult>,
    #[serde(default)]
    pub slsa_provenance_dsse: Option<DsseEnvelope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSandboxBackend {
    MacosSeatbelt,
    LinuxBubblewrap,
    MicroVm,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OtelGenAiSpan {
    pub trace_id: String,
    pub span_id: String,
    pub gen_ai_system: String,
    pub request_model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub estimated_cost_usd: f64,
    pub quarantine_nonce: String,
    pub injection_attempts_stripped: usize,
    pub pii_redacted_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProposalReceipt {
    pub session_id: String,
    pub base_commit: String,
    pub proposed_branch: String,
    pub pr_title: String,
    pub pr_body: String,
    pub sandbox_backend: AgentSandboxBackend,
    pub network_denied: bool,
    pub cloud_write_blocked: bool,
    pub genai_spans: Vec<OtelGenAiSpan>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    UnmanagedInCloud,
    ModifiedInCloud,
    MissingFromCloud,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftFinding {
    pub resource_type: String,
    pub resource_id: String,
    pub address: String,
    pub kind: DriftKind,
    #[serde(default)]
    pub changed_attributes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftAndImportReport {
    pub provider: CloudProvider,
    pub scanned_resources: usize,
    pub findings: Vec<DriftFinding>,
    pub generated_import_hcl: String,
    pub zero_diff_ready: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackComponentEntry {
    pub layer: String,
    pub name: String,
    pub version: String,
    pub spdx_license: String,
    pub oci_digest: String,
    #[serde(default)]
    pub replaces: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryDecisionKind {
    Promote,
    Hold,
    Rollback,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CanarySloEvaluation {
    pub service: String,
    pub step_weight_pct: u8,
    pub baseline_error_rate: f64,
    pub canary_error_rate: f64,
    pub baseline_p99_ms: f64,
    pub canary_p99_ms: f64,
    pub decision: CanaryDecisionKind,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeQueueEntryStatus {
    Queued,
    Speculating,
    ReadyToMerge,
    EvictedRegression,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MergeQueueItem {
    pub pr_number: u64,
    pub commit_sha: String,
    pub author: String,
    pub status: MergeQueueEntryStatus,
    #[serde(default)]
    pub eviction_reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FocusCostSummary {
    pub total_billed_usd: f64,
    pub total_effective_usd: f64,
    pub by_provider_usd: BTreeMap<String, f64>,
    pub by_service_usd: BTreeMap<String, f64>,
    pub records_ingested: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerExecutionOutcome {
    pub job_id: String,
    pub worker_id: String,
    pub envelope_verified: bool,
    pub succeeded: bool,
    #[serde(default)]
    pub decision: Option<GateDecision>,
    #[serde(default)]
    pub receipt_id: Option<String>,
    pub detail: String,
}

// ---------------------------------------------------------------------------
// 8b. Hardware-Aware Performance Profiler, Machine Sizing & Cloud Cost Engine
// ---------------------------------------------------------------------------

/// Hardware profile of the host machine where local/CI benchmarks executed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostHardwareProfile {
    pub hostname: String,
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub physical_cores: u32,
    pub logical_cores: u32,
    pub total_ram_gib: f64,
    pub available_ram_gib: f64,
    pub disk_total_gib: f64,
    pub disk_free_gib: f64,
    pub load_avg_1m: f64,
    pub load_avg_5m: f64,
    pub load_avg_15m: f64,
    /// Compute capacity index normalized relative to a 4-vCPU AWS `m7g.xlarge` baseline (`1.0`).
    pub compute_power_index: f64,
    /// Classification of the host environment: `"workstation" | "ci-runner" | "cloud-node"`.
    pub machine_tier: String,
}

/// Measured timing, CPU, and peak RSS report for a real build or test command execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildTimingReport {
    pub label: String,
    pub command: String,
    pub duration_ms: u64,
    pub peak_rss_mb: f64,
    pub cpu_user_ms: u64,
    pub cpu_sys_ms: u64,
    pub exit_code: i32,
    pub succeeded: bool,
    #[serde(default)]
    pub artifact_size_bytes: Option<u64>,
}

/// Per-endpoint HTTP latency percentiles, error rate, throughput, and A/B diff metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndpointLatencyStats {
    pub method: String,
    pub path: String,
    pub requests: u64,
    pub errors: u64,
    #[serde(default)]
    pub status_codes: BTreeMap<u16, u64>,
    pub min_ms: f64,
    pub p50_ms: f64,
    pub p90_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub rps: f64,
    pub avg_bytes: u64,
    #[serde(default)]
    pub baseline_status: Option<u16>,
    #[serde(default)]
    pub candidate_status: Option<u16>,
    #[serde(default)]
    pub body_changed: bool,
    #[serde(default)]
    pub json_diff_summary: Option<String>,
}

/// Live AWS CloudFront / Lambda edge telemetry observed during HTTP workload benchmarking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AwsEdgeTelemetry {
    pub cloudfront_detected: bool,
    pub http3_advertised: bool,
    #[serde(default)]
    pub edge_pops: Vec<String>,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_hit_rate_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_start_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warm_p50_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_platform: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_health_latency_ms: Option<f64>,
}

/// Per-service counters reported by the local 9-service AWS Emulator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsEmulatorServiceMetric {
    pub service: String,
    pub resources: u64,
    pub requests: u64,
    pub detail: String,
}

/// Live or last-persisted status snapshot of the local 9-service AWS Emulator.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsEmulatorStatus {
    pub running: bool,
    pub endpoint: String,
    pub region: String,
    pub updated_at_utc: String,
    pub total_requests: u64,
    pub total_errors: u64,
    pub snapshot_count: u64,
    #[serde(default)]
    pub services: Vec<AwsEmulatorServiceMetric>,
}

/// Per-service RED/SLO overview surfaced in the Web Console.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetryServiceOverview {
    pub service: String,
    pub total_spans: u64,
    pub error_spans: u64,
    pub error_rate: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_failing_route: Option<String>,
}

/// Aggregated OTLP telemetry counts and per-service SLO summaries for the Web Console.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetryConsoleSummary {
    pub total_spans: u64,
    pub total_metrics: u64,
    pub total_logs: u64,
    #[serde(default)]
    pub services: Vec<TelemetryServiceOverview>,
}

/// Live AWS deployment inventory and latest observed edge telemetry surfaced in the Web Console.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AwsLiveDeploymentOverview {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    pub region: String,
    pub architecture: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudfront_distribution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudfront_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lambda_function_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_assets_bucket: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ecr_repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloudformation_stack: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acm_certificate_arn: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge_telemetry: Option<AwsEdgeTelemetry>,
}

/// Aggregated HTTP workload benchmark profile for a baseline or candidate build.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkloadProfile {
    pub label: String,
    pub origin: String,
    pub total_requests: u64,
    pub total_errors: u64,
    pub error_rate: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub throughput_rps: f64,
    pub peak_rss_mb: f64,
    pub estimated_cpu_cores_used: f64,
    pub sql_queries_total: u64,
    #[serde(default)]
    pub endpoints: Vec<EndpointLatencyStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_edge_metrics: Option<AwsEdgeTelemetry>,
}

/// Execution result of a CI verification step attached to a feature comparison profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiStepReport {
    pub name: String,
    /// `"passed" | "failed" | "skipped"`
    pub status: String,
    pub duration_ms: u64,
    #[serde(default)]
    pub detail: Option<String>,
}

/// Target machine resource envelope emulated while benchmarking a workload,
/// ensuring performance and OOM safety are measured against the cheapest viable
/// AWS/Vercel compute profile rather than an unthrottled developer workstation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EmulatedTargetSpec {
    pub preset_name: String,
    pub target_vcpus: f64,
    pub target_ram_mb: u64,
    pub enforcement_mode: String,
    pub enforced: bool,
    pub oom_safe: bool,
    pub memory_utilization_pct: f64,
    pub notes: String,
}

/// Hardware-normalized cloud compute, RDS database, CI runner, and monthly cost sizing
/// recommendation for a specific traffic tier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrafficTierRecommendation {
    /// `"Dev / Preview" | "Staging" | "Production 1x" | "Peak 5x"`
    pub tier_name: String,
    pub target_rpm: u64,
    pub compute_instance: String,
    pub compute_vcpus: u32,
    pub compute_ram_gib: f64,
    pub replicas: u32,
    pub database_instance: String,
    pub ci_runner_class: String,
    pub projected_ci_build_secs: f64,
    pub projected_p99_ms: f64,
    pub monthly_compute_usd: f64,
    pub monthly_database_usd: f64,
    pub monthly_ci_usd: f64,
    pub monthly_storage_egress_usd: f64,
    pub monthly_total_usd: f64,
    pub baseline_monthly_total_usd: f64,
    pub monthly_delta_usd: f64,
    #[serde(default)]
    pub vercel_equivalent_monthly_usd: f64,
    #[serde(default)]
    pub aws_savings_vs_vercel_usd: f64,
    #[serde(default)]
    pub aws_savings_vs_vercel_pct: f64,
    pub headroom_pct: f64,
    pub rationale: String,
}

/// Baseline-vs-candidate performance, build, memory, SQL, endpoint, and monthly cost delta.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureComparisonDelta {
    pub p50_delta_ms: f64,
    pub p95_delta_ms: f64,
    pub p99_delta_ms: f64,
    pub p99_delta_pct: f64,
    pub rps_delta_pct: f64,
    pub error_rate_delta: f64,
    pub build_duration_delta_ms: i64,
    pub build_duration_delta_pct: f64,
    pub peak_rss_delta_mb: f64,
    pub sql_queries_delta: i64,
    pub endpoints_added: u32,
    pub endpoints_changed: u32,
    pub endpoints_regressed: u32,
    pub prod_monthly_cost_delta_usd: f64,
    /// `"ship_ready" | "review_perf" | "blocked_regression"`
    pub verdict: String,
    pub summary: String,
}

/// Complete persisted A/B feature performance comparison, hardware calibration,
/// AWS traffic-tier sizing recommendations, CI step timings, and DSSE receipt link.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureComparisonProfile {
    pub profile_id: String,
    pub created_at_utc: String,
    pub app_name: String,
    pub feature_name: String,
    pub baseline_ref: String,
    pub candidate_ref: String,
    #[serde(default)]
    pub fork_latency_ms: Option<u64>,
    pub hardware: HostHardwareProfile,
    #[serde(default)]
    pub baseline_build: Option<BuildTimingReport>,
    #[serde(default)]
    pub candidate_build: Option<BuildTimingReport>,
    pub baseline_workload: WorkloadProfile,
    pub candidate_workload: WorkloadProfile,
    pub delta: FeatureComparisonDelta,
    #[serde(default)]
    pub recommendations: Vec<TrafficTierRecommendation>,
    #[serde(default)]
    pub ci_steps: Vec<CiStepReport>,
    #[serde(default)]
    pub receipt_id: Option<String>,
    #[serde(default)]
    pub receipt_verified: bool,
    #[serde(default)]
    pub emulated_target: Option<EmulatedTargetSpec>,
}

/// Exact descriptive statistics computed over a series of feature measurements.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MetricDistributionStats {
    pub count: usize,
    pub min: f64,
    pub p50: f64,
    pub mean: f64,
    pub p95: f64,
    pub max: f64,
    pub std_dev: f64,
    pub sum: f64,
}

/// Aggregated AWS Direct vs. Vercel Pro + Neon sizing statistics for a single traffic tier
/// across all evaluated features in a portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierAggregateSummary {
    pub tier_name: String,
    pub target_rpm: u64,
    pub feature_count: usize,
    pub mean_aws_monthly_usd: f64,
    pub min_aws_monthly_usd: f64,
    pub max_aws_monthly_usd: f64,
    pub mean_vercel_monthly_usd: f64,
    pub mean_savings_usd: f64,
    pub mean_savings_pct: f64,
    pub annual_savings_usd: f64,
    pub mean_projected_p99_ms: f64,
    pub mean_headroom_pct: f64,
}

/// Cross-feature endpoint performance and regression rollup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndpointAggregateImpact {
    pub method: String,
    pub path: String,
    pub features_count: usize,
    pub total_requests: u64,
    pub total_errors: u64,
    pub error_rate_pct: f64,
    pub mean_baseline_p99_ms: f64,
    pub mean_candidate_p99_ms: f64,
    pub mean_delta_p99_ms: f64,
    pub max_delta_p99_ms: f64,
    pub mean_delta_pct: f64,
    pub times_changed: usize,
    pub times_regressed: usize,
}

/// Compact per-feature precision rollup row inside a [`FeaturePortfolioAggregate`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeatureAggregateRow {
    pub index: usize,
    pub profile_id: String,
    pub feature_name: String,
    pub baseline_ref: String,
    pub candidate_ref: String,
    pub verdict: String,
    pub receipt_verified: bool,
    pub baseline_requests: u64,
    pub candidate_requests: u64,
    pub baseline_p50_ms: f64,
    pub candidate_p50_ms: f64,
    pub p50_delta_ms: f64,
    pub baseline_p95_ms: f64,
    pub candidate_p95_ms: f64,
    pub p95_delta_ms: f64,
    pub baseline_p99_ms: f64,
    pub candidate_p99_ms: f64,
    pub p99_delta_ms: f64,
    pub p99_delta_pct: f64,
    pub baseline_rps: f64,
    pub candidate_rps: f64,
    pub rps_delta_pct: f64,
    pub baseline_rss_mb: f64,
    pub candidate_rss_mb: f64,
    pub peak_rss_delta_mb: f64,
    pub build_duration_ms: u64,
    pub build_duration_delta_ms: i64,
    pub fork_latency_ms: Option<u64>,
    pub candidate_error_rate_pct: f64,
    pub prod_aws_monthly_usd: f64,
    pub prod_vercel_monthly_usd: f64,
    pub prod_savings_usd: f64,
    pub prod_savings_pct: f64,
    pub prod_cost_delta_usd: f64,
    pub endpoints_added: u32,
    pub endpoints_changed: u32,
    pub endpoints_regressed: u32,
}

/// Mathematically verified multi-feature portfolio aggregation across persisted
/// [`FeatureComparisonProfile`] runs, serving CLI, API, and Web Console analytics from a
/// single source of truth.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeaturePortfolioAggregate {
    pub app_name: String,
    pub total_features: usize,
    pub verified_receipts_count: usize,
    pub ship_ready_count: usize,
    pub review_perf_count: usize,
    pub blocked_regression_count: usize,
    pub ship_ready_pct: f64,
    pub review_perf_pct: f64,
    pub blocked_regression_pct: f64,
    pub total_requests_measured: u64,
    pub total_errors_observed: u64,
    pub aggregate_error_rate_pct: f64,
    pub total_endpoints_added: u32,
    pub total_endpoints_changed: u32,
    pub total_endpoints_regressed: u32,
    pub p50_delta_ms: MetricDistributionStats,
    pub p95_delta_ms: MetricDistributionStats,
    pub p99_delta_ms: MetricDistributionStats,
    pub p99_delta_pct: MetricDistributionStats,
    pub rps_delta_pct: MetricDistributionStats,
    pub candidate_p50_ms: MetricDistributionStats,
    pub candidate_p95_ms: MetricDistributionStats,
    pub candidate_p99_ms: MetricDistributionStats,
    pub candidate_rps: MetricDistributionStats,
    pub candidate_rss_mb: MetricDistributionStats,
    pub peak_rss_delta_mb: MetricDistributionStats,
    pub build_duration_ms: MetricDistributionStats,
    pub build_duration_delta_ms: MetricDistributionStats,
    pub fork_latency_ms: MetricDistributionStats,
    pub prod_aws_monthly_usd: MetricDistributionStats,
    pub prod_vercel_monthly_usd: MetricDistributionStats,
    pub prod_savings_usd: MetricDistributionStats,
    pub prod_cost_delta_usd: MetricDistributionStats,
    #[serde(default)]
    pub tiers: Vec<TierAggregateSummary>,
    #[serde(default)]
    pub endpoints: Vec<EndpointAggregateImpact>,
    #[serde(default)]
    pub features: Vec<FeatureAggregateRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fastest_feature_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heaviest_regression_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowest_cost_feature_id: Option<String>,
    pub precision_verified: bool,
    pub invariants_checked: usize,
}

// ---------------------------------------------------------------------------
// 9. Deterministic Hashing & Time Helpers
// ---------------------------------------------------------------------------

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn now_utc_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_iac_key_is_listed_and_does_not_make_the_file_unreadable() {
        let raw = r#"
[project]
name = "infra"

[iac]
engine = "terraform"
var_file = "prod.tfvars"
timeout = "45m"
var_files = ["common.tfvars", "prod.tfvars"]
"#;
        let cfg = MakefastConfig::from_toml_str(raw).expect("readable despite the typo");
        assert_eq!(cfg.iac.engine, Some(IacEngineKind::Terraform));
        assert_eq!(cfg.iac.var_files, ["common.tfvars", "prod.tfvars"]);
        assert_eq!(cfg.iac.timeout.as_deref(), Some("45m"));
        assert_eq!(IacConfig::unknown_keys(raw), ["var_file"]);
        assert!(IacConfig::unknown_keys("[project]\nname = \"x\"\n").is_empty());
    }

    #[test]
    fn unknown_iac_keys_are_refused_with_the_closest_known_key() {
        let raw = "[iac]\nvar_file = \"a\"\nbackend_conf = \"b\"\ncolour = \"c\"\ndir = \".\"\n";
        assert_eq!(
            IacConfig::check_keys(raw).unwrap_err(),
            "unknown keys under [iac]: `backend_conf` (did you mean `backend_config`?), \
             `colour`, `var_file` (did you mean `var_files`?). The keys are engine, dir, \
             binary, var_files, backend_config, timeout"
        );
        assert_eq!(
            IacConfig::check_keys("[iac]\nengnie = \"terraform\"\n").unwrap_err(),
            "unknown key under [iac]: `engnie` (did you mean `engine`?). The keys are engine, \
             dir, binary, var_files, backend_config, timeout"
        );
        let known = "[iac]\nbackend_config = [\"bucket=b\", \"backend.hcl\"]\n";
        assert_eq!(IacConfig::check_keys(known), Ok(()));
        assert_eq!(
            MakefastConfig::from_toml_str(&format!("[project]\nname = \"x\"\n{known}"))
                .unwrap()
                .iac
                .backend_config,
            ["bucket=b", "backend.hcl"]
        );
    }

    #[test]
    fn parses_makefast_toml_and_resolves_overrides() {
        let raw = r#"
[project]
name = "checkout-platform"
cloud = "aws"

[approval]
mode = "ask"

[approval.overrides]
dependencies = "auto"
staging = "auto"
production = "ask"
"#;
        let cfg = MakefastConfig::from_toml_str(raw).expect("valid config");
        assert_eq!(cfg.project.name, "checkout-platform");
        assert_eq!(cfg.project.default_branch, "main");
        assert!(cfg.approval.require_distinct_approver);
        assert_eq!(
            cfg.resolve_approval_mode(Some("dependencies"), None),
            ApprovalMode::Auto
        );
        assert_eq!(
            cfg.resolve_approval_mode(Some("dependencies"), Some("production")),
            ApprovalMode::Ask
        );
        assert_eq!(cfg.resolve_approval_mode(None, None), ApprovalMode::Ask);
    }

    #[test]
    fn parses_azure_cloud_provider_in_toml_and_json() {
        let raw = r#"
[project]
name = "azure-ledger"
cloud = "azure"
"#;
        let cfg = MakefastConfig::from_toml_str(raw).expect("valid azure config");
        assert_eq!(cfg.project.cloud, Some(CloudProvider::Azure));
        assert_eq!(
            serde_json::to_string(&CloudProvider::Azure).expect("serialize azure"),
            "\"azure\""
        );
    }

    #[test]
    fn app_section_reads_confirmed_services_and_databases() {
        let raw = r#"
[project]
name = "shop"

[[app.services]]
name = "api"
dockerfile = "api/Dockerfile"
compose_file = "docker-compose.yml"

[[app.databases]]
name = "db"
engine = "postgres"
image = "postgres:16"
compose_file = "docker-compose.yml"
"#;
        let cfg = MakefastConfig::from_toml_str(raw).expect("valid config");
        assert_eq!(
            cfg.app.services[0].dockerfile.as_deref(),
            Some("api/Dockerfile")
        );
        assert_eq!(cfg.app.databases[0].engine, "postgres");
        assert!(cfg.database.is_none() && cfg.services.is_empty());
    }

    #[test]
    fn app_entry_without_a_source_is_refused_with_its_name() {
        let service = "[project]\nname = \"x\"\n[[app.services]]\nname = \"api\"\n";
        let err = MakefastConfig::from_toml_str(service)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`api`") && err.contains("dockerfile, compose_file or image"),
            "{err}"
        );
        let database =
            "[project]\nname = \"x\"\n[[app.databases]]\nname = \"db\"\nengine = \"redis\"\n";
        let err = MakefastConfig::from_toml_str(database)
            .unwrap_err()
            .to_string();
        assert!(err.contains("[[app.databases]] `db`"), "{err}");
    }
}
