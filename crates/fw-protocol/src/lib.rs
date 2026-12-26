//! Shared configuration (`forgeway.toml`), wire contracts, and cross-subsystem
//! domain models for the Forgeway workspace.

pub mod fork;
pub use fork::*;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("invalid forgeway.toml: {0}")]
    InvalidConfig(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("operation failed: {0}")]
    Operation(String),
}

// ---------------------------------------------------------------------------
// 1. Project Configuration (`forgeway.toml`)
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
pub struct ForgewayConfig {
    pub project: ProjectConfig,
    #[serde(default)]
    pub iac: IacConfig,
    #[serde(default)]
    pub approval: ApprovalConfig,
    /// `[app]`: the services and databases the user confirmed during `forgeway init`.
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
    /// Optional `[genai]` budget thresholds for pre-merge AI/agent checks.
    #[serde(default, skip_serializing_if = "GenAiBudgetConfig::is_empty")]
    pub genai: GenAiBudgetConfig,
    /// Optional `[verify]` configuration for Plane 1 mathematical verification and Plane 2 SPRT stats.
    #[serde(default, skip_serializing_if = "VerifyPolicyConfig::is_default")]
    pub verify: VerifyPolicyConfig,
    /// Optional `[[invariants]]` declarative SQL, CEL, and hermetic Wasm invariants checked during Plane 1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invariants: Vec<InvariantRuleConfig>,
}

/// Declarative mathematical / domain invariant (`[[invariants]]` in `forgeway.toml`)
/// checked automatically during Plane 1 of `forgeway compare` and `verify_properties`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantRuleConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Read-only boolean SQL query evaluated against the post-state database (`SELECT ...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql: Option<String>,
    /// Bounded CEL boolean expression evaluated over `{request, response, baseline_response, trace, workload, db_diff}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cel: Option<String>,
    /// Optional route filter (`"POST /api/checkout"` or `"/api/checkout"`) scoping CEL/Wasm checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    /// Optional workspace-relative hermetic WebAssembly check module (`.wasm`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_module: Option<String>,
    /// Expected SHA-256 hex digest of `wasm_module` (verified fail-closed before instantiation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_sha256: Option<String>,
    /// When `false` (default), an invariant that matched 0 rows / 0 evaluations fails closed (`vacuous`).
    #[serde(default)]
    pub allow_vacuous: bool,
}

impl InvariantRuleConfig {
    pub fn validate(&self) -> Result<(), ProtocolError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(ProtocolError::InvalidConfig(
                "[[invariants]] entry `name` must not be empty".to_string(),
            ));
        }
        let has_sql = self.sql.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_cel = self.cel.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_wasm = self
            .wasm_module
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if !has_sql && !has_cel && !has_wasm {
            return Err(ProtocolError::InvalidConfig(format!(
                "[[invariants]] `{name}` must specify at least one of `sql`, `cel`, or `wasm_module`"
            )));
        }
        if has_wasm
            && self
                .wasm_sha256
                .as_deref()
                .is_none_or(|s| s.trim().is_empty())
        {
            return Err(ProtocolError::InvalidConfig(format!(
                "[[invariants]] `{name}` specifies `wasm_module` and must also specify `wasm_sha256`"
            )));
        }
        Ok(())
    }
}

fn default_custom_suite_kind() -> String {
    "custom".to_string()
}

/// Optional external formal / property-based test suite executed inside Forgeway's network-denied
/// OS sandbox and bound by SHA-256 digest into the Ed25519 DSSE receipt (`[[verify.suites]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalProverSuiteConfig {
    pub name: String,
    #[serde(default = "default_custom_suite_kind")]
    pub kind: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
}

fn default_verify_post_state_db_diff() -> bool {
    true
}
fn default_explore_cases() -> usize {
    24
}
fn default_race_concurrency() -> usize {
    2
}
fn default_max_mutants() -> usize {
    12
}
fn default_sprt_confidence() -> f64 {
    0.99
}
fn default_sprt_max_rounds() -> usize {
    24
}

/// `[verify]` section of `forgeway.toml` configuring Plane 1 mathematical verification
/// and Plane 2 statistical SPRT benchmarking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyPolicyConfig {
    #[serde(default = "default_verify_post_state_db_diff")]
    pub post_state_db_diff: bool,
    #[serde(default)]
    pub explore_properties: bool,
    #[serde(default = "default_explore_cases")]
    pub explore_cases: usize,
    #[serde(default)]
    pub prove_races: bool,
    #[serde(default = "default_race_concurrency")]
    pub race_concurrency: usize,
    #[serde(default)]
    pub mutate_diff: bool,
    #[serde(default = "default_max_mutants")]
    pub max_mutants: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_mutation_score_pct: Option<f64>,
    #[serde(default, alias = "browser_fuzz")]
    pub browser_boundary_fuzz: bool,
    #[serde(default = "default_sprt_confidence")]
    pub sprt_confidence: f64,
    #[serde(default = "default_sprt_max_rounds")]
    pub sprt_max_rounds: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suites: Vec<ExternalProverSuiteConfig>,
}

impl Default for VerifyPolicyConfig {
    fn default() -> Self {
        Self {
            post_state_db_diff: default_verify_post_state_db_diff(),
            explore_properties: false,
            explore_cases: default_explore_cases(),
            prove_races: false,
            race_concurrency: default_race_concurrency(),
            mutate_diff: false,
            max_mutants: default_max_mutants(),
            min_mutation_score_pct: None,
            browser_boundary_fuzz: false,
            sprt_confidence: default_sprt_confidence(),
            sprt_max_rounds: default_sprt_max_rounds(),
            suites: Vec::new(),
        }
    }
}

impl VerifyPolicyConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !self.sprt_confidence.is_finite()
            || self.sprt_confidence <= 0.50
            || self.sprt_confidence > 0.9999
        {
            return Err(ProtocolError::InvalidConfig(
                "[verify] `sprt_confidence` must be in (0.50, 0.9999]".to_string(),
            ));
        }
        if let Some(min_score) = self.min_mutation_score_pct {
            if !min_score.is_finite() || !(0.0..=100.0).contains(&min_score) {
                return Err(ProtocolError::InvalidConfig(
                    "[verify] `min_mutation_score_pct` must be between 0.0 and 100.0".to_string(),
                ));
            }
        }
        for s in &self.suites {
            if s.name.trim().is_empty() || s.command.trim().is_empty() {
                return Err(ProtocolError::InvalidConfig(
                    "[[verify.suites]] entries must have non-empty `name` and `command`"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// Optional `[genai]` budget thresholds in `forgeway.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenAiBudgetConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_regression_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_token_regression_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_guardrail_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_handoff_success_rate: Option<f64>,
}

impl GenAiBudgetConfig {
    pub fn is_empty(&self) -> bool {
        self.max_cost_regression_pct.is_none()
            && self.max_token_regression_pct.is_none()
            && self.max_guardrail_rate.is_none()
            && self.min_handoff_success_rate.is_none()
    }
}

/// `[aws]` section of `forgeway.toml` linking a project to its live AWS Serverless or BYOC stack.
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

/// `[project]` section of `forgeway.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub name: String,
    #[serde(default = "default_branch_name")]
    pub default_branch: String,
    /// The cloud the user named. Never inferred from file contents (see `docs/init.md`).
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

/// Infrastructure-as-code engine Forgeway drives (see `docs/plan.md`). OpenTofu is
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

    /// Value written in `forgeway.toml` and accepted by `--engine`.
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

/// `[iac]` section of `forgeway.toml`: which engine runs plans, where, with which binary,
/// variable files, backend settings and time limit. Unknown keys are ignored when the file
/// is read, like everywhere else in it, so other commands are not affected;
/// [`IacConfig::check_keys`] refuses them for `forgeway plan`, which reads this section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IacConfig {
    /// Engine chosen by the customer. When absent, `forgeway plan` uses what the repository
    /// indicates (lock file registry, `.tofu` files, version files) and otherwise OpenTofu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<IacEngineKind>,
    /// Root module directory, relative to `forgeway.toml`.
    #[serde(default = "default_iac_dir")]
    pub dir: String,
    /// Bare engine binary name (`tofu` or `terraform`) resolved via `PATH`. Explicit paths
    /// must be passed on the CLI via `--iac-binary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    /// Variable files passed to `plan` with `-var-file`, in order, relative to
    /// `forgeway.toml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub var_files: Vec<String>,
    /// Backend settings passed to `init` with `-backend-config`, in order: a `key=value`
    /// setting, or a file relative to `forgeway.toml`.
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

    /// An error naming each key under `[iac]` in `raw` (a whole `forgeway.toml`) that this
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

    /// Keys under `[iac]` in `raw` (a whole `forgeway.toml`) that this section does not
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

/// `[approval]` section of `forgeway.toml` (see `docs/e2e-platform-status.md`).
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

/// `[app]` section of `forgeway.toml`: what the user confirmed runs the application.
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
/// Paths are relative to `forgeway.toml`.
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
    #[serde(default = "default_ignore_headers")]
    pub ignore_headers: Vec<String>,
    /// Match recorded JSON POST cassettes after stripping volatile keys (`timestamp`, `request_id`, etc.).
    #[serde(default)]
    pub canonical_json_matching: bool,
}

impl Default for ReplayPolicyConfig {
    fn default() -> Self {
        Self {
            max_added_queries_per_req: default_max_added_queries(),
            fail_on_5xx_increase: true,
            fail_on_schema_break: true,
            ignore_headers: default_ignore_headers(),
            canonical_json_matching: false,
        }
    }
}

fn default_ignore_headers() -> Vec<String> {
    vec!["date".to_string(), "x-request-id".to_string()]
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
    #[serde(default = "default_browser_routes")]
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
            routes: default_browser_routes(),
        }
    }
}

fn default_browser_routes() -> Vec<String> {
    vec!["/".to_string()]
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

impl ForgewayConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ProtocolError> {
        let cfg: Self =
            toml::from_str(raw).map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
        if cfg.project.name.trim().is_empty() {
            return Err(ProtocolError::InvalidConfig(
                "project.name must not be empty".to_string(),
            ));
        }
        cfg.app.validate()?;
        cfg.verify.validate()?;
        let mut seen_invariants = std::collections::BTreeSet::new();
        for inv in &cfg.invariants {
            inv.validate()?;
            let key = inv.name.trim().to_string();
            if !seen_invariants.insert(key.clone()) {
                return Err(ProtocolError::InvalidConfig(format!(
                    "duplicate [[invariants]] name `{key}`"
                )));
            }
        }
        Ok(cfg)
    }

    /// The configuration used when a repository has no `forgeway.toml`: the project name and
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
            genai: GenAiBudgetConfig::default(),
            verify: VerifyPolicyConfig::default(),
            invariants: Vec::new(),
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
// 2. Subsystem: CoW Fork & Shadow-Masked Golden Parent (`fw-fork`)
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
// 3. Subsystem: L7 Record/Replay & Tri-Fork Proof (`fw-replay`)
// ---------------------------------------------------------------------------

/// Reserved internal header key backing exact binary body base64 storage on
/// [`HttpMessage`] and [`OutboundCall`] without changing struct literal shapes
/// across downstream callers. Serialized cleanly as top-level `body_base64` /
/// `response_body_base64` JSON fields and never transmitted on the wire.
pub const INTERNAL_BODY_BASE64_HEADER: &str = "x-forgeway-body-base64";

const BINARY_PREVIEW_MAX_BYTES: usize = 512;

/// Encodes `input` into standard RFC 4648 base64 (with `=` padding).
pub fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Decodes a standard RFC 4648 base64 string (with optional ASCII whitespace).
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    if !cleaned.len().is_multiple_of(4) {
        return None;
    }

    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    let num_chunks = cleaned.len() / 4;
    for (idx, chunk) in cleaned.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == num_chunks;
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';

        if pad2 && !pad3 {
            return None;
        }
        if (pad2 || pad3) && !is_last {
            return None;
        }

        let c = if pad2 { 0 } else { val(chunk[2])? };
        let d = if pad3 { 0 } else { val(chunk[3])? };

        out.push((a << 2) | (b >> 4));
        if !pad2 {
            out.push((b << 4) | (c >> 2));
        }
        if !pad3 {
            out.push((c << 6) | d);
        }
    }
    Some(out)
}

/// Removes any reserved internal replay metadata headers from `headers`
/// (case-insensitive) so untrusted wire traffic can never spoof binary payloads.
pub fn strip_internal_replay_headers(headers: &mut BTreeMap<String, String>) {
    headers.retain(|k, _| !k.eq_ignore_ascii_case(INTERNAL_BODY_BASE64_HEADER));
}

fn lossy_binary_preview(bytes: &[u8]) -> String {
    if bytes.len() <= BINARY_PREVIEW_MAX_BYTES {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        let mut preview = String::from_utf8_lossy(&bytes[..BINARY_PREVIEW_MAX_BYTES]).into_owned();
        preview.push_str("...");
        preview
    }
}

#[derive(Debug, Clone, Default)]
pub struct HttpMessage {
    pub method: Option<String>,
    pub path: Option<String>,
    pub status: Option<u16>,
    pub headers: BTreeMap<String, String>,
    pub body_utf8: String,
}

#[derive(Serialize, Deserialize)]
struct HttpMessageWire<'a> {
    #[serde(default)]
    method: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    path: Option<std::borrow::Cow<'a, str>>,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    headers: std::borrow::Cow<'a, BTreeMap<String, String>>,
    #[serde(default)]
    body_utf8: std::borrow::Cow<'a, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_base64: Option<std::borrow::Cow<'a, str>>,
}

impl Serialize for HttpMessage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let body_base64 = self.body_base64().map(std::borrow::Cow::Borrowed);
        let headers = if body_base64.is_some() {
            let mut filtered = self.headers.clone();
            strip_internal_replay_headers(&mut filtered);
            std::borrow::Cow::Owned(filtered)
        } else {
            std::borrow::Cow::Borrowed(&self.headers)
        };
        let wire = HttpMessageWire {
            method: self.method.as_deref().map(std::borrow::Cow::Borrowed),
            path: self.path.as_deref().map(std::borrow::Cow::Borrowed),
            status: self.status,
            headers,
            body_utf8: std::borrow::Cow::Borrowed(&self.body_utf8),
            body_base64,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for HttpMessage {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = HttpMessageWire::deserialize(deserializer)?;
        let mut headers = wire.headers.into_owned();
        strip_internal_replay_headers(&mut headers);
        if let Some(b64) = wire.body_base64 {
            headers.insert(INTERNAL_BODY_BASE64_HEADER.to_string(), b64.into_owned());
        }
        Ok(Self {
            method: wire.method.map(std::borrow::Cow::into_owned),
            path: wire.path.map(std::borrow::Cow::into_owned),
            status: wire.status,
            headers,
            body_utf8: wire.body_utf8.into_owned(),
        })
    }
}

impl HttpMessage {
    /// Returns the exact base64-encoded binary body if present.
    pub fn body_base64(&self) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(INTERNAL_BODY_BASE64_HEADER))
            .map(|(_, v)| v.as_str())
    }

    /// Returns `true` when this message carries an exact base64-encoded binary payload.
    pub fn is_binary_body(&self) -> bool {
        self.body_base64().is_some()
    }

    /// Stores `bytes` losslessly: valid UTF-8 is stored directly in `body_utf8` with no
    /// base64 bloat, while non-UTF-8 binary payloads are stored bit-for-bit in
    /// `body_base64` with a safe lossy preview in `body_utf8`.
    pub fn set_body_bytes(&mut self, bytes: &[u8]) {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                strip_internal_replay_headers(&mut self.headers);
                self.body_utf8 = text.to_string();
            }
            Err(_) => {
                self.set_body_bytes_base64(bytes);
            }
        }
    }

    /// Explicitly stores `bytes` as exact base64 alongside a lossy UTF-8 preview.
    pub fn set_body_bytes_base64(&mut self, bytes: &[u8]) {
        strip_internal_replay_headers(&mut self.headers);
        self.headers.insert(
            INTERNAL_BODY_BASE64_HEADER.to_string(),
            encode_base64(bytes),
        );
        self.body_utf8 = lossy_binary_preview(bytes);
    }

    /// Returns the exact raw body bytes (decoding `body_base64` when present,
    /// otherwise `body_utf8.as_bytes()`).
    pub fn raw_body_bytes(&self) -> Vec<u8> {
        if let Some(b64) = self.body_base64() {
            if let Some(decoded) = decode_base64(b64) {
                return decoded;
            }
        }
        self.body_utf8.as_bytes().to_vec()
    }
}

#[derive(Debug, Clone)]
pub struct OutboundCall {
    pub target_origin: String,
    pub method: String,
    pub path_and_query: String,
    pub request_body_sha256: String,
    pub status: u16,
    pub response_headers: BTreeMap<String, String>,
    pub response_body_utf8: String,
}

#[derive(Serialize, Deserialize)]
struct OutboundCallWire<'a> {
    target_origin: std::borrow::Cow<'a, str>,
    method: std::borrow::Cow<'a, str>,
    path_and_query: std::borrow::Cow<'a, str>,
    request_body_sha256: std::borrow::Cow<'a, str>,
    status: u16,
    response_headers: std::borrow::Cow<'a, BTreeMap<String, String>>,
    response_body_utf8: std::borrow::Cow<'a, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_body_base64: Option<std::borrow::Cow<'a, str>>,
}

impl Serialize for OutboundCall {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let response_body_base64 = self.response_body_base64().map(std::borrow::Cow::Borrowed);
        let response_headers = if response_body_base64.is_some() {
            let mut filtered = self.response_headers.clone();
            strip_internal_replay_headers(&mut filtered);
            std::borrow::Cow::Owned(filtered)
        } else {
            std::borrow::Cow::Borrowed(&self.response_headers)
        };
        let wire = OutboundCallWire {
            target_origin: std::borrow::Cow::Borrowed(&self.target_origin),
            method: std::borrow::Cow::Borrowed(&self.method),
            path_and_query: std::borrow::Cow::Borrowed(&self.path_and_query),
            request_body_sha256: std::borrow::Cow::Borrowed(&self.request_body_sha256),
            status: self.status,
            response_headers,
            response_body_utf8: std::borrow::Cow::Borrowed(&self.response_body_utf8),
            response_body_base64,
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for OutboundCall {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let wire = OutboundCallWire::deserialize(deserializer)?;
        let mut response_headers = wire.response_headers.into_owned();
        strip_internal_replay_headers(&mut response_headers);
        if let Some(b64) = wire.response_body_base64 {
            response_headers.insert(INTERNAL_BODY_BASE64_HEADER.to_string(), b64.into_owned());
        }
        Ok(Self {
            target_origin: wire.target_origin.into_owned(),
            method: wire.method.into_owned(),
            path_and_query: wire.path_and_query.into_owned(),
            request_body_sha256: wire.request_body_sha256.into_owned(),
            status: wire.status,
            response_headers,
            response_body_utf8: wire.response_body_utf8.into_owned(),
        })
    }
}

impl OutboundCall {
    /// Returns the exact base64-encoded binary response body if present.
    pub fn response_body_base64(&self) -> Option<&str> {
        self.response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(INTERNAL_BODY_BASE64_HEADER))
            .map(|(_, v)| v.as_str())
    }

    /// Returns `true` when this outbound call carries an exact base64-encoded binary response.
    pub fn is_binary_response_body(&self) -> bool {
        self.response_body_base64().is_some()
    }

    /// Stores `bytes` losslessly: valid UTF-8 is stored in `response_body_utf8` with no
    /// base64 bloat, while non-UTF-8 binary payloads are stored bit-for-bit in
    /// `response_body_base64` with a safe lossy preview in `response_body_utf8`.
    pub fn set_response_body_bytes(&mut self, bytes: &[u8]) {
        match std::str::from_utf8(bytes) {
            Ok(text) => {
                strip_internal_replay_headers(&mut self.response_headers);
                self.response_body_utf8 = text.to_string();
            }
            Err(_) => {
                self.set_response_body_bytes_base64(bytes);
            }
        }
    }

    /// Explicitly stores `bytes` as exact base64 alongside a lossy UTF-8 preview.
    pub fn set_response_body_bytes_base64(&mut self, bytes: &[u8]) {
        strip_internal_replay_headers(&mut self.response_headers);
        self.response_headers.insert(
            INTERNAL_BODY_BASE64_HEADER.to_string(),
            encode_base64(bytes),
        );
        self.response_body_utf8 = lossy_binary_preview(bytes);
    }

    /// Returns the exact raw response body bytes (decoding `response_body_base64` when
    /// present, otherwise `response_body_utf8.as_bytes()`).
    pub fn raw_response_body_bytes(&self) -> Vec<u8> {
        if let Some(b64) = self.response_body_base64() {
            if let Some(decoded) = decode_base64(b64) {
                return decoded;
            }
        }
        self.response_body_utf8.as_bytes().to_vec()
    }

    /// Alias for [`Self::raw_response_body_bytes`].
    pub fn raw_body_bytes(&self) -> Vec<u8> {
        self.raw_response_body_bytes()
    }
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
// 4. Subsystem: Deterministic Browser Harness & DeFlaker (`fw-browser`)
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
// 5. Subsystem: IaC Plan, SQL Lint, Asymmetric Risk Gate & DSSE (`fw-gate`)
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
// 6. Subsystem: State Store, PR Proof Adapter & MCP Operations (`fw-forge-mcp`)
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

/// Service interface bridging the unified orchestrator (`fw-cli`) and the
/// stateless MCP server (`fw-forge-mcp`).
pub trait ForgewayOperations: Send + Sync {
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
    pub files: Vec<GeneratedFile>,
}

// ---------------------------------------------------------------------------
// 8. Phase 3 Contracts: Workflow Runner, Agent Harness, VPC Worker,
//    Brownfield Drift/Policy & Progressive Rollouts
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
    #[serde(default)]
    pub duration_ms: f64,
    #[serde(default)]
    pub cost_usd: f64,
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
// 8b. Hardware-Aware Performance Profiler & Machine Sizing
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

/// Single sampled function frame from a low-overhead CPU profiler (V8 `--cpu-prof`,
/// `perf`, `py-spy`, `sample`), optionally enriched with baseline vs. candidate deltas.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FunctionSample {
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// `"app" | "dependency" | "runtime" | "gc"`
    #[serde(default)]
    pub category: String,
    pub self_ms: f64,
    pub total_ms: f64,
    pub self_pct: f64,
    pub total_pct: f64,
    pub samples: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_self_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_self_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_self_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_total_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_pct: Option<f64>,
}

/// Low-overhead sampling CPU profile summary attached to a workload benchmark or trace session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuProfileSummary {
    /// `"v8-cpuprof" | "perf" | "py-spy" | "sample"`
    pub sampler: String,
    pub sample_rate_hz: u32,
    pub total_samples: u64,
    pub total_cpu_ms: f64,
    #[serde(default)]
    pub gc_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overhead_pct: Option<f64>,
    #[serde(default)]
    pub hot_functions: Vec<FunctionSample>,
}

/// Baseline vs. candidate function-level CPU sampling diff showing top regressed and improved functions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuProfileDelta {
    pub baseline_cpu_ms: f64,
    pub candidate_cpu_ms: f64,
    pub delta_cpu_ms: f64,
    pub delta_pct: f64,
    #[serde(default)]
    pub gc_delta_ms: f64,
    #[serde(default)]
    pub top_regressed: Vec<FunctionSample>,
    #[serde(default)]
    pub top_improved: Vec<FunctionSample>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_profile: Option<CpuProfileSummary>,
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

/// Hardware-normalized cloud compute, database, and CI runner sizing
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
    pub headroom_pct: f64,
    pub rationale: String,
}

/// Baseline-vs-candidate performance, build, memory, SQL, and endpoint delta.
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
    /// `"ship_ready" | "review_perf" | "blocked_regression"`
    pub verdict: String,
    pub summary: String,
    /// Concrete human-readable reasons why the PR failed or needs review (including failed AI-written tests).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failure_reasons: Vec<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery: Option<AutoMeasureDiscoveryReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_profile_delta: Option<CpuProfileDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai: Option<GenAiDelta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statistical_comparison: Option<StatisticalComparisonReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_post_state_diff: Option<DbPostStateDiffReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invariants: Option<InvariantVerificationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_exploration: Option<PropertyExplorationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub race_proof: Option<ConcurrencyRaceProofReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_boundary_probe: Option<BrowserBoundaryProbeReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_mutations: Option<DiffMutationReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prover_attestations: Vec<ExternalProverAttestation>,
}

/// Aggregated GenAI observability, cost, efficiency, guardrail, and eval metrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenAiMetrics {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    pub tokens_per_req: f64,
    pub cache_hit_rate: f64,
    pub total_cost_usd: f64,
    pub cost_per_req_usd: f64,
    pub llm_p95_ms: f64,
    pub handoffs: u64,
    pub handoff_p95_ms: f64,
    pub handoff_success_rate: f64,
    pub guardrail_violations: u64,
    pub guardrail_rate: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub eval_scores: BTreeMap<String, f64>,
}

/// Baseline vs. candidate GenAI comparison delta.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GenAiDelta {
    pub base: GenAiMetrics,
    pub candidate: GenAiMetrics,
    pub cost_delta_pct: f64,
    pub tokens_delta_pct: f64,
    pub llm_p95_delta_ms: f64,
    pub handoff_p95_delta_ms: f64,
    pub handoff_success_delta: f64,
    pub guardrail_rate_delta: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub eval_deltas: BTreeMap<String, f64>,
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

/// Aggregated capacity sizing statistics for a single traffic tier across all evaluated
/// features in a portfolio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TierAggregateSummary {
    pub tier_name: String,
    pub target_rpm: u64,
    pub feature_count: usize,
    pub mean_total_vcpus: f64,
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
    pub precision_verified: bool,
    pub invariants_checked: usize,
}

// ---------------------------------------------------------------------------
// 8c. Console Visualizers: Fork Object Topology & Replay Data-Flow Timeline
// ---------------------------------------------------------------------------

/// Kind of infrastructure or application object represented in the Fork topology visualizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForkObjectKind {
    SourceSnapshot,
    Service,
    CowVolume,
    Database,
    EgressSeal,
    CloudDependency,
}

/// Concrete forked object node with attached live metadata for the Fork visualizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkObjectNode {
    pub object_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_id: Option<String>,
    pub name: String,
    pub kind: ForkObjectKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub source_label: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_or_path: Option<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Directed dependency or clone lineage edge between two [`ForkObjectNode`] items.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkObjectEdge {
    pub from_id: String,
    pub to_id: String,
    pub relation: String,
}

/// Complete interactive object graph of everything forked in the workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkTopologyGraph {
    #[serde(default)]
    pub nodes: Vec<ForkObjectNode>,
    #[serde(default)]
    pub edges: Vec<ForkObjectEdge>,
}

/// Node in the Replay service diagram (`client`, `service`, `database`, `egress`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayDiagramNode {
    pub node_id: String,
    pub label: String,
    /// `"client" | "service" | "database" | "egress"`
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Single timestamped data-flow hop across the service diagram for timeline scrubbing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReplayFlowHop {
    pub hop_id: String,
    pub seq: usize,
    /// Millisecond offset from session start (`0.0 ..= total_duration_ms`).
    pub offset_ms: f64,
    pub duration_ms: f64,
    pub recorded_at_utc: String,
    pub from_node: String,
    pub to_node: String,
    /// `"HTTP" | "SQL" | "EGRESS" | "TRACE"`
    pub protocol: String,
    pub method: String,
    pub route: String,
    pub status: u16,
    #[serde(default)]
    pub sql_queries: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_note: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub request_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub response_headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    #[serde(default)]
    pub depth: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
    #[serde(default)]
    pub child_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_duration_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql_statement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai_cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub genai_agent: Option<String>,
}

/// Scrubbable recorded traffic or distributed trace session surfaced in the Replay view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReplayTimelineSession {
    pub session_id: String,
    pub title: String,
    /// `"replay_corpus" | "otel_trace" | "workload_probe"`
    pub source: String,
    pub created_at_utc: String,
    pub pii_scrubbed: bool,
    pub total_duration_ms: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_fork_id: Option<String>,
    #[serde(default)]
    pub nodes: Vec<ReplayDiagramNode>,
    #[serde(default)]
    pub hops: Vec<ReplayFlowHop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_profile: Option<CpuProfileSummary>,
}

/// Human PR approval or rejection record surfaced in the Web Console (`pr_approvals`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolePrApproval {
    pub repo: String,
    pub pr_number: u64,
    pub commit_sha: String,
    pub actor_handle: String,
    pub approved: bool,
    pub source: String,
    pub recorded_at_utc: String,
}

/// Source code snippet, detected language, and reproducible CLI command for a named check or test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestSourceInspection {
    pub test_id: String,
    pub test_name: String,
    pub file_path: String,
    pub start_line: usize,
    pub language: String,
    pub source_code: String,
    pub cli_command: String,
}

/// Request payload for `POST /api/v1/tests/replay`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReplayRequest {
    pub test_id: String,
    #[serde(default)]
    pub test_name: String,
    #[serde(default)]
    pub fork_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// Single verification assertion produced during a fork/corpus/SQL test replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestReplayAssertion {
    pub check: String,
    pub passed: bool,
    pub detail: String,
}

/// Result payload returned by `POST /api/v1/tests/replay`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TestReplayResult {
    pub test_id: String,
    pub test_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub passed: bool,
    pub duration_ms: f64,
    pub executed_at_utc: String,
    pub cli_command: String,
    pub assertions: Vec<TestReplayAssertion>,
    pub output_log: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executed_command: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_utf8: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_utf8: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_backend: Option<AgentSandboxBackend>,
}

// ---------------------------------------------------------------------------
// 8d. Automatic Diff-Exploring & Agent-Driven A/B Measurement Contracts
// ---------------------------------------------------------------------------

/// Diff statistics and modified symbols extracted from a single changed repository file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredChangedFile {
    pub path: String,
    /// `"added" | "modified" | "deleted" | "renamed"`
    pub status: String,
    pub added_lines: usize,
    pub deleted_lines: usize,
    #[serde(default)]
    pub changed_symbols: Vec<String>,
}

/// HTTP endpoint discovered via static framework route analysis, existing replay corpora,
/// OpenAPI specifications, or sandboxed LLM benchmark synthesis.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredHttpRoute {
    pub method: String,
    pub path: String,
    pub source_file: String,
    pub line: usize,
    pub framework: String,
    pub touched_by_diff: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_body_utf8: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Why this route probe was added (especially for AI-synthesized routes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// What this route probe verifies or measures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measures: Option<String>,
}

/// Impacted or agent-generated unit test, microbenchmark, CLI command, or SQL migration
/// verification target measured across baseline and candidate CoW forks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredTestOrBenchTarget {
    pub name: String,
    pub language: String,
    pub source_file: String,
    pub command: Vec<String>,
    /// `"tia_impacted" | "diff_symbol_match" | "workspace_test" | "sql_migration_lint" | "agent_generated"`
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_peak_rss_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_peak_rss_mb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_ms: Option<i64>,
    pub passed: bool,
    /// Why this test was written (populated for AI-authored tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// What this test measures or verifies (e.g. latency, status contract, invariant, memory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measures: Option<String>,
    /// Full source code of the test (captured verbatim for AI-authored tests).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_code: Option<String>,
    /// Real exit code returned when executed in the isolated sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Masked, bounded stdout/stderr excerpt when the test fails (or key output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_output: Option<String>,
    /// True if execution hit the sandbox timeout.
    #[serde(default, skip_serializing_if = "is_false")]
    pub timed_out: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Audit summary of the optional sandboxed BYOK LLM benchmark-authoring agent pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMeasureAgentSummary {
    pub invoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub turns_used: usize,
    pub synthesized_endpoints: usize,
    pub synthesized_tests: usize,
    pub rationale: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub synthesized_files: Vec<String>,
}

/// Complete codebase/diff exploration, route & test discovery, and agent synthesis provenance
/// attached to an automatically generated [`FeatureComparisonProfile`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoMeasureDiscoveryReport {
    /// `"full_hybrid_agent" | "static_and_tia"`
    pub mode: String,
    pub baseline_ref: String,
    pub candidate_ref: String,
    #[serde(default)]
    pub changed_files: Vec<DiscoveredChangedFile>,
    #[serde(default)]
    pub discovered_routes: Vec<DiscoveredHttpRoute>,
    #[serde(default)]
    pub measured_test_targets: Vec<DiscoveredTestOrBenchTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_build_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_start_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_corpus_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_tests_dir: Option<String>,
    pub agent: AutoMeasureAgentSummary,
    #[serde(default)]
    pub coverage_notes: Vec<String>,
}

/// Request payload driving automatic diff-exploring A/B measurement across CLI
/// (`forgeway profile auto`), Web Console (`POST /api/v1/profiles/auto-measure`), and MCP
/// (`profile_auto_measure`).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoMeasureRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulate_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_tests_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_endpoints: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agent_turns: Option<usize>,
}

impl std::fmt::Debug for AutoMeasureRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutoMeasureRequest")
            .field("app_name", &self.app_name)
            .field("feature_name", &self.feature_name)
            .field("baseline_ref", &self.baseline_ref)
            .field("candidate_ref", &self.candidate_ref)
            .field("rounds", &self.rounds)
            .field("warmup_rounds", &self.warmup_rounds)
            .field("concurrency", &self.concurrency)
            .field("emulate_target", &self.emulate_target)
            .field("export_tests_dir", &self.export_tests_dir)
            .field("build_cmd", &self.build_cmd)
            .field("start_cmd", &self.start_cmd)
            .field("health_path", &self.health_path)
            .field("extra_endpoints", &self.extra_endpoints)
            .field("llm_endpoint", &self.llm_endpoint)
            .field("llm_provider", &self.llm_provider)
            .field("llm_model", &self.llm_model)
            .field(
                "llm_api_key",
                &self.llm_api_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("max_agent_turns", &self.max_agent_turns)
            .finish()
    }
}

/// Complete response payload returned by automatic diff-exploring A/B measurement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutoMeasureResponse {
    pub profile: FeatureComparisonProfile,
    pub discovery: AutoMeasureDiscoveryReport,
}

/// Request payload for `POST /api/v1/profiles/export-tests` promoting archived
/// sandbox-verified tests from `.forgeway/profiles/<profile_id>/synthesized-tests/`
/// into a repository-relative test directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportProfileTestsRequest {
    pub profile_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<String>,
}

/// Response payload returned by `POST /api/v1/profiles/export-tests`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportProfileTestsResponse {
    pub profile_id: String,
    pub target_dir: String,
    #[serde(default)]
    pub exported_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_corpus_path: Option<String>,
}

// ---------------------------------------------------------------------------
// 8d-bis. Unified Split-Plane Verification Oracle (`compare_branch`, `sql_prove`,
//         `replay_traffic`, `browser_prove`, `inspect_trace`)
// ---------------------------------------------------------------------------

/// Request payload for unified Split-Plane branch comparison (`forgeway compare` & MCP `compare_branch`).
/// Runs Plane 1 (correctness: tests, SQL/Postgres migration lock proof, traffic replay, browser visual diff)
/// and Plane 2 (unperturbed A/B speed, RSS, SQL & CPU traces) into one verdict and one Ed25519 DSSE receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompareBranchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warmup_rounds: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emulate_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    #[serde(default)]
    pub extra_endpoints: Vec<String>,
    /// Optional SQL migrations directory (auto-detected `migrations/` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrations_dir: Option<String>,
    /// Optional SQLite file path or `postgres://` / `postgresql://` connection URI for live lock proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_db: Option<String>,
    /// Concurrent read probe queries executed during live migration lock proof.
    #[serde(default)]
    pub workload_queries: Vec<String>,
    /// Optional recorded HTTP corpus path for Plane 1 Tri-Fork functional replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corpus_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_a_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_b_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_url: Option<String>,
    /// Optional Plane 1 deterministic Headless Chrome visual diff endpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_candidate_url: Option<String>,
    #[serde(default)]
    pub browser_routes: Vec<String>,
    /// Optional SQLite paths or PostgreSQL URIs for post-state DB equivalence & SQL `[[invariants]]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_a_db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_b_db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_db: Option<String>,
    /// Optional OpenAPI 3.0/3.1 JSON path for Day-0 stateful property exploration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openapi_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explore_properties: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explore_cases: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prove_races: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutate_diff: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mutants: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_boundary_fuzz: Option<bool>,
}

/// Complete Split-Plane comparison result combining Plane 1 correctness + Plane 2 speed + signed DSSE receipt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompareBranchResponse {
    pub profile: FeatureComparisonProfile,
    pub discovery: AutoMeasureDiscoveryReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sql_lint: Option<SqlMigrationLintReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_lock_proof: Option<DbLockProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tri_fork: Option<TriForkProofReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_proof: Option<BrowserProofReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statistical_comparison: Option<StatisticalComparisonReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_post_state_diff: Option<DbPostStateDiffReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invariants: Option<InvariantVerificationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_exploration: Option<PropertyExplorationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub race_proof: Option<ConcurrencyRaceProofReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_boundary_probe: Option<BrowserBoundaryProbeReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_mutations: Option<DiffMutationReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prover_attestations: Vec<ExternalProverAttestation>,
    pub receipt_id: String,
    pub receipt_verified: bool,
    pub verdict: String,
    pub passed: bool,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
    pub markdown_report: String,
}

// ---------------------------------------------------------------------------
// 8d-ter. Mathematical Verification Contracts (DB Post-State Diff, Invariants,
//         Statistical SPRT, Stateful PBT Shrinker, Concurrency Race Prover,
//         CDP Boundary Fuzzer, Diff-Scoped CoW Mutation Gate)
// ---------------------------------------------------------------------------

/// Per-table multiset comparison across `Base-A`, optional `Base-B` (noise oracle), and `Candidate`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbTableStateDelta {
    pub table: String,
    pub base_row_count: usize,
    pub candidate_row_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub auto_masked_columns: Vec<String>,
    pub missing_rows: usize,
    pub extra_rows: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample_differences: Vec<String>,
    pub identical: bool,
}

/// Post-replay / post-workload relational database state equivalence & integrity proof.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbPostStateDiffReport {
    pub engine: String,
    pub tables_checked: usize,
    pub tables_changed: usize,
    pub auto_masked_columns_total: usize,
    pub integrity_ok: bool,
    pub foreign_key_violations: usize,
    #[serde(default)]
    pub table_deltas: Vec<DbTableStateDelta>,
    pub passed: bool,
    pub summary: String,
}

/// Outcome of a single declarative `[[invariants]]` rule (with non-vacuity witness count).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantOutcome {
    pub name: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    pub evaluations: usize,
    pub vacuous: bool,
    pub passed: bool,
    pub detail: String,
}

/// Aggregated evaluation report across all `[[invariants]]` configured in `forgeway.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvariantVerificationReport {
    pub total_rules: usize,
    pub passed_rules: usize,
    pub failed_rules: usize,
    pub vacuous_rules: usize,
    #[serde(default)]
    pub outcomes: Vec<InvariantOutcome>,
    pub passed: bool,
}

/// Per-endpoint non-parametric latency shift, confidence bounds, and SQL scaling check.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EndpointStatisticalSummary {
    pub method: String,
    pub path: String,
    pub sample_pairs: usize,
    pub hodges_lehmann_shift_ms: f64,
    pub ci_low_ms: f64,
    pub ci_high_ms: f64,
    pub mann_whitney_p_value: f64,
    pub cliffs_delta: f64,
    #[serde(default)]
    pub sql_queries_per_req_base: f64,
    #[serde(default)]
    pub sql_queries_per_req_candidate: f64,
    #[serde(default)]
    pub n_plus_one_detected: bool,
    pub statistically_regressed: bool,
}

/// Plane 2 statistical comparison report (paired `A-B-B-A` schedule, Hodges–Lehmann shift,
/// Bootstrap CI, Mann–Whitney U, Cliff's delta, and Wald's SPRT stopping verdict).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StatisticalComparisonReport {
    pub schedule: String,
    pub confidence_level: f64,
    pub abba_quartets_completed: usize,
    pub baseline_samples: usize,
    pub candidate_samples: usize,
    pub hodges_lehmann_p50_shift_ms: f64,
    pub p50_ci_low_ms: f64,
    pub p50_ci_high_ms: f64,
    pub p95_shift_ms: f64,
    pub p95_ci_low_ms: f64,
    pub p95_ci_high_ms: f64,
    pub mann_whitney_u: f64,
    pub mann_whitney_p_value: f64,
    pub cliffs_delta: f64,
    pub sprt_log_likelihood_ratio: f64,
    pub sprt_decision: String,
    pub early_stopped: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub n_plus_one_endpoints: Vec<String>,
    #[serde(default)]
    pub endpoints: Vec<EndpointStatisticalSummary>,
    pub summary: String,
}

/// Single HTTP exchange step inside a shrunk minimal counterexample trace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CounterexampleStep {
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    pub observed_status: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub response_excerpt: String,
}

/// Minimal counterexample shrunk via typed choice-sequence reduction across CoW / DB resets.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShrunkCounterexample {
    pub property: String,
    pub original_steps: usize,
    pub shrunk_steps: usize,
    pub shrink_rounds: usize,
    #[serde(default)]
    pub steps: Vec<CounterexampleStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_corpus_path: Option<String>,
    pub explanation: String,
}

/// Summary of an individual algebraic or stateful property checked during API exploration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyCheckOutcome {
    pub property: String,
    pub cases_tested: usize,
    pub passed: bool,
    pub detail: String,
}

/// Report produced by the Day-0 choice-sequence stateful API explorer and shrinker.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PropertyExplorationReport {
    pub seed: u64,
    pub routes_explored: usize,
    pub cases_executed: usize,
    pub total_requests_sent: usize,
    #[serde(default)]
    pub properties_checked: Vec<PropertyCheckOutcome>,
    #[serde(default)]
    pub counterexamples: Vec<ShrunkCounterexample>,
    pub passed: bool,
    pub summary: String,
}

/// Concrete concurrency race or Adya transaction-isolation anomaly discovered on a mutating route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IsolationAnomalyFinding {
    pub anomaly_kind: String,
    pub route: String,
    pub concurrency: usize,
    pub schedule: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycle_edges: Vec<String>,
    pub responses_summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replay_corpus_path: Option<String>,
    pub explanation: String,
}

/// Report produced by the language-agnostic concurrency & isolation-anomaly prover.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcurrencyRaceProofReport {
    pub schedules_tested: usize,
    pub concurrency: usize,
    pub pg_wire_barrier_used: bool,
    #[serde(default)]
    pub routes_tested: Vec<String>,
    #[serde(default)]
    pub anomalies: Vec<IsolationAnomalyFinding>,
    pub passed: bool,
    pub summary: String,
}

/// Frontend nullability or schema-boundary failure caught via Headless Chrome CDP probing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBoundaryFinding {
    pub route: String,
    pub mutation_kind: String,
    pub console_errors: usize,
    #[serde(default)]
    pub dom_leak_tokens: Vec<String>,
    pub explanation: String,
}

/// Report produced by the Headless Chrome CDP schema-edge & nullability boundary prober.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserBoundaryProbeReport {
    pub routes_probed: usize,
    pub mutations_tested: usize,
    #[serde(default)]
    pub findings: Vec<BrowserBoundaryFinding>,
    pub passed: bool,
    pub summary: String,
}

/// Result of testing a single diff-scoped semantic mutant in an isolated CoW fork.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutantOutcome {
    pub mutant_id: String,
    pub file: String,
    pub line: usize,
    pub operator: String,
    pub original_snippet: String,
    pub mutated_snippet: String,
    pub killed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killed_by: Option<String>,
    pub duration_ms: u64,
}

/// Report produced by the parallel CoW diff-scoped mutation adequacy engine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DiffMutationReport {
    pub files_scanned: usize,
    pub total_mutants: usize,
    pub killed_mutants: usize,
    pub survived_mutants: usize,
    pub mutation_score_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_required_score_pct: Option<f64>,
    pub parallel_workers: usize,
    #[serde(default)]
    pub mutants: Vec<MutantOutcome>,
    pub passed: bool,
    pub summary: String,
}

/// Sandboxed execution attestation for an external formal or PBT suite (`[[verify.suites]]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalProverAttestation {
    pub name: String,
    pub kind: String,
    pub command: String,
    pub sandbox_backend: String,
    pub network_denied: bool,
    pub exit_code: i32,
    pub duration_ms: u64,
    pub output_sha256: String,
    pub passed: bool,
    pub summary: String,
}

/// Request payload for MCP `verify_properties` (stateful API exploration + DB post-state diff + `[[invariants]]` + race proof).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyPropertiesRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openapi_path: Option<String>,
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_a_db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_b_db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_db: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explore_cases: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prove_races: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub race_concurrency: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
}

/// Response payload returned by MCP `verify_properties`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VerifyPropertiesResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_post_state_diff: Option<DbPostStateDiffReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invariants: Option<InvariantVerificationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub property_exploration: Option<PropertyExplorationReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub race_proof: Option<ConcurrencyRaceProofReport>,
    pub passed: bool,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
}

/// Request payload for MCP `verify_diff_mutations` (parallel CoW diff-scoped mutation testing).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VerifyDiffMutationsRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_mutants: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_mutation_score_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_cmd: Option<String>,
}

/// Response payload returned by MCP `verify_diff_mutations`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VerifyDiffMutationsResponse {
    pub report: DiffMutationReport,
    pub passed: bool,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
}

/// Request payload for `sql_prove` (static SQL migration lock lint + optional live SQLite/Postgres `pg_locks` proof).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SqlProveRequest {
    pub migrations_dir: String,
    /// Optional SQLite file path or `postgres://` / `postgresql://` connection URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_db: Option<String>,
    #[serde(default)]
    pub workload_queries: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_allowed_lock_ms: Option<u64>,
}

/// Response payload returned by `sql_prove`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SqlProveResponse {
    pub sql_lint: SqlMigrationLintReport,
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_lock_proof: Option<DbLockProof>,
    pub passed: bool,
    #[serde(default)]
    pub failure_reasons: Vec<String>,
}

/// Request payload for `replay_traffic` (Tri-Fork differential HTTP traffic proof).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayTrafficRequest {
    pub corpus_path: String,
    pub base_a: String,
    pub base_b: String,
    pub candidate: String,
}

/// Request payload for `browser_prove` (deterministic Headless Chrome screenshot & DOM proof).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserProveRequest {
    pub base_url: String,
    pub candidate_url: String,
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_ms: Option<i64>,
}

/// Request payload for `inspect_trace` (live profiles, failure reasons, trace waterfalls, active sandboxes).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectTraceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

/// Response payload for `inspect_trace`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InspectTraceResponse {
    pub profiles: Vec<FeatureComparisonProfile>,
    pub replay_sessions: Vec<ReplayTimelineSession>,
    pub active_forks: Vec<ForkHandle>,
}

// ---------------------------------------------------------------------------
// 8e. Automated CI Pipeline Bootstrapper & Empirical CI Speed Optimizer Contracts
// ---------------------------------------------------------------------------

/// Target CI provider for `forgeway ci init` workflow generation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiProviderKind {
    #[default]
    GithubActions,
    GitlabCi,
}

/// Delivery mode for `forgeway ci optimize` (`Preview`, `WriteFile`, or `CreateBranch`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiApplyMode {
    #[default]
    Preview,
    WriteFile,
    CreateBranch,
}

/// Request payload for `forgeway ci init` / `POST /api/v1/ci/init`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiInitRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<CiProviderKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_path: Option<String>,
    #[serde(default)]
    pub write: bool,
    #[serde(default)]
    pub overwrite: bool,
}

/// Response payload returned by `forgeway ci init` / `POST /api/v1/ci/init`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiInitResponse {
    pub provider: CiProviderKind,
    pub workflow_path: String,
    pub detected_language: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_build_cmd: Option<String>,
    pub detected_test_cmd: String,
    pub cache_strategy: String,
    pub workflow_yaml: String,
    pub action_yml_present: bool,
    pub written: bool,
}

/// Classification of a CI pipeline speed or efficiency bottleneck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CiBottleneckKind {
    SerialCriticalPath,
    MissingCache,
    UnscopedTestSuite,
    DuplicateCompile,
    RunnerSizingMismatch,
}

/// Concrete bottleneck finding detected in an existing CI pipeline or execution waterfall.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiBottleneckFinding {
    pub id: String,
    pub kind: CiBottleneckKind,
    pub job_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_name: Option<String>,
    pub estimated_savings_ms: u64,
    pub recommendation: String,
}

/// Concrete CI runner hardware sizing recommendation derived from measured Peak RSS
/// and CPU core saturation (`AGENTS.md` Reporting & Performance Profile Standards).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CiRunnerSizingAdvice {
    pub current_runs_on: String,
    pub recommended_tier: String,
    pub recommended_vcpus: u32,
    pub recommended_ram_gb: u32,
    pub measured_peak_rss_mb: f64,
    pub measured_cpu_saturation_cores: f64,
    pub rationale: String,
}

/// Request payload for `forgeway ci optimize` / `POST /api/v1/ci/optimize` / MCP `ci_optimize_pipeline`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiOptimizationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_path: Option<String>,
    #[serde(default)]
    pub verify_in_forks: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_mode: Option<CiApplyMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_path: Option<String>,
}

/// Complete baseline-vs-optimized CI speed report with hardware context, DAG critical-path
/// comparison, preserved-test audit, runner-sizing recommendations, and unified YAML diff.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CiOptimizationReport {
    pub report_id: String,
    pub generated_at_utc: String,
    pub source_workflow_path: String,
    pub hardware_profile: HostHardwareProfile,
    #[serde(default)]
    pub findings: Vec<CiBottleneckFinding>,
    pub baseline_critical_path_ms: u64,
    pub optimized_critical_path_ms: u64,
    pub speedup_factor: f64,
    pub savings_pct: f64,
    #[serde(default)]
    pub baseline_steps: Vec<CiStepReport>,
    #[serde(default)]
    pub optimized_steps: Vec<CiStepReport>,
    pub verified_empirically: bool,
    pub preserved_test_count: usize,
    #[serde(default)]
    pub runner_sizing: Vec<CiRunnerSizingAdvice>,
    pub original_yaml: String,
    pub optimized_yaml: String,
    pub unified_diff: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_branch: Option<String>,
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

/// Returns `true` iff an HTTP `Origin` header (`http://host[:port]` or `https://host[:port]`)
/// matches the request's `Host` header (normalizing explicit default ports `:80`/`:443` and
/// rejecting paths, queries, fragments, userinfo, and whitespace).
pub fn is_same_origin_for_host(origin: &str, host_header: Option<&str>) -> bool {
    let Some(host_raw) = host_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let trimmed = origin.trim().to_ascii_lowercase();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else {
        return false;
    };
    let (origin_hp, trail) = rest.split_once('/').unwrap_or((rest, ""));
    if !trail.is_empty()
        || origin_hp.is_empty()
        || origin_hp.contains('?')
        || origin_hp.contains('#')
        || origin_hp.contains('@')
        || origin_hp.chars().any(char::is_whitespace)
    {
        return false;
    }
    let host_lower = host_raw.to_ascii_lowercase();
    if host_lower.chars().any(char::is_whitespace) {
        return false;
    }
    if origin_hp == host_lower {
        return true;
    }
    let default_suffix = format!(":{default_port}");
    let origin_norm = origin_hp.strip_suffix(&default_suffix).unwrap_or(origin_hp);
    let host_norm = host_lower
        .strip_suffix(&default_suffix)
        .unwrap_or(&host_lower);
    origin_norm == host_norm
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
        let cfg = ForgewayConfig::from_toml_str(raw).expect("readable despite the typo");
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
            ForgewayConfig::from_toml_str(&format!("[project]\nname = \"x\"\n{known}"))
                .unwrap()
                .iac
                .backend_config,
            ["bucket=b", "backend.hcl"]
        );
    }

    #[test]
    fn parses_forgeway_toml_and_resolves_overrides() {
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
        let cfg = ForgewayConfig::from_toml_str(raw).expect("valid config");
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
        let cfg = ForgewayConfig::from_toml_str(raw).expect("valid azure config");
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
        let cfg = ForgewayConfig::from_toml_str(raw).expect("valid config");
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
        let err = ForgewayConfig::from_toml_str(service)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("`api`") && err.contains("dockerfile, compose_file or image"),
            "{err}"
        );
        let database =
            "[project]\nname = \"x\"\n[[app.databases]]\nname = \"db\"\nengine = \"redis\"\n";
        let err = ForgewayConfig::from_toml_str(database)
            .unwrap_err()
            .to_string();
        assert!(err.contains("[[app.databases]] `db`"), "{err}");
    }

    #[test]
    fn base64_codec_and_binary_http_messages_round_trip_losslessly() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(decode_base64(""), Some(Vec::new()));
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(decode_base64("Zg=="), Some(b"f".to_vec()));
        assert_eq!(decode_base64("Zm8="), Some(b"fo".to_vec()));
        assert_eq!(decode_base64("Zm9v"), Some(b"foo".to_vec()));
        assert_eq!(decode_base64("bad!"), None);
        assert_eq!(decode_base64("A=AA"), None);

        let all_bytes: Vec<u8> = (0u8..=255u8).collect();
        let enc = encode_base64(&all_bytes);
        assert_eq!(decode_base64(&enc), Some(all_bytes.clone()));

        let mut msg = HttpMessage {
            status: Some(200),
            headers: BTreeMap::from([(
                "content-type".to_string(),
                "application/octet-stream".to_string(),
            )]),
            ..Default::default()
        };
        msg.set_body_bytes(&all_bytes);
        assert!(msg.is_binary_body());
        assert_eq!(msg.raw_body_bytes(), all_bytes);

        let json = serde_json::to_string(&msg).expect("serialize binary HttpMessage");
        assert!(json.contains("\"body_base64\""));
        assert!(!json.contains(INTERNAL_BODY_BASE64_HEADER));
        let round_tripped: HttpMessage =
            serde_json::from_str(&json).expect("deserialize binary HttpMessage");
        assert_eq!(round_tripped.raw_body_bytes(), all_bytes);

        // Plain UTF-8 emits no body_base64 field.
        let mut text_msg = HttpMessage::default();
        text_msg.set_body_bytes(br#"{"ok":true}"#);
        assert!(!text_msg.is_binary_body());
        let text_json = serde_json::to_string(&text_msg).expect("serialize utf8 HttpMessage");
        assert!(!text_json.contains("body_base64"));

        // OutboundCall binary round-trip.
        let mut call = OutboundCall {
            target_origin: "https://api.example.com".to_string(),
            method: "GET".to_string(),
            path_and_query: "/blob".to_string(),
            request_body_sha256: sha256_hex(b""),
            status: 200,
            response_headers: BTreeMap::new(),
            response_body_utf8: String::new(),
        };
        call.set_response_body_bytes(&all_bytes);
        let call_json = serde_json::to_string(&call).expect("serialize binary OutboundCall");
        assert!(call_json.contains("\"response_body_base64\""));
        assert!(!call_json.contains(INTERNAL_BODY_BASE64_HEADER));
        let call_rt: OutboundCall =
            serde_json::from_str(&call_json).expect("deserialize binary OutboundCall");
        assert_eq!(call_rt.raw_body_bytes(), all_bytes);
    }

    #[test]
    fn parses_verify_and_invariants_in_forgeway_toml() {
        let raw = r#"
[project]
name = "ledger-app"

[verify]
post_state_db_diff = true
explore_properties = true
explore_cases = 32
prove_races = true
race_concurrency = 4
mutate_diff = true
max_mutants = 8
min_mutation_score_pct = 80.0
sprt_confidence = 0.99

[[verify.suites]]
name = "ledger-proptest"
kind = "proptest"
command = "cargo test --test ledger_props"

[[invariants]]
name = "ledger-balanced"
sql = "SELECT COALESCE(SUM(debit_cents) - SUM(credit_cents), 0) = 0 FROM entries"

[[invariants]]
name = "checkout-bounded-sql"
route = "POST /api/checkout"
cel = "trace.sql_queries <= 5 && response.status < 500"
"#;
        let cfg = ForgewayConfig::from_toml_str(raw).expect("valid verify + invariants config");
        assert!(cfg.verify.explore_properties);
        assert_eq!(cfg.verify.explore_cases, 32);
        assert!(cfg.verify.prove_races);
        assert_eq!(cfg.verify.race_concurrency, 4);
        assert!(cfg.verify.mutate_diff);
        assert_eq!(cfg.verify.suites.len(), 1);
        assert_eq!(cfg.invariants.len(), 2);
        assert_eq!(cfg.invariants[0].name, "ledger-balanced");
        assert_eq!(
            cfg.invariants[1].route.as_deref(),
            Some("POST /api/checkout")
        );

        // Duplicate invariant names or empty predicates fail closed.
        let dup = r#"
[project]
name = "dup"
[[invariants]]
name = "same"
sql = "SELECT 1 = 1"
[[invariants]]
name = "same"
cel = "response.status == 200"
"#;
        assert!(ForgewayConfig::from_toml_str(dup).is_err());

        let empty_pred = r#"
[project]
name = "empty"
[[invariants]]
name = "no-predicate"
"#;
        assert!(ForgewayConfig::from_toml_str(empty_pred).is_err());
    }

    #[test]
    fn browser_section_without_routes_defaults_to_root_route() {
        let cfg = ForgewayConfig::from_toml_str(
            "[project]\nname = \"web\"\n[browser]\nviewport_width = 1440\n",
        )
        .expect("valid browser config");
        assert_eq!(cfg.browser.viewport_width, 1440);
        assert_eq!(cfg.browser.routes, vec!["/".to_string()]);
    }
}
