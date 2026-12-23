export type ApprovalMode = 'shadow' | 'ask' | 'auto' | 'propose';
export type CloudProvider = 'aws' | 'gcp' | 'azure';
export type RiskLevel = 'low' | 'medium' | 'high' | 'critical';
export type GateAction =
  | 'shadow_report_only'
  | 'propose_only'
  | 'await_human_approval'
  | 'auto_merge_allowed'
  | 'blocked_failed_checks'
  | 'blocked_self_approval';

export type StorageBackendKind =
  | 'btrfs'
  | 'zfs'
  | 'apfs_clone'
  | 'xfs_reflink'
  | 'hardlink_copy';

export type IncidentReproStatus =
  | 'pending'
  | 'reproduced'
  | 'not_reproduced'
  | 'fix_proven'
  | 'fix_failed';

export type AlertSource = 'pager_duty' | 'datadog' | 'open_telemetry' | 'generic';
export type JobKind = 'pr_proof' | 'merge_group_proof' | 'incident_repro';
export type JobStatus = 'pending' | 'running' | 'succeeded' | 'failed';
export type AlarmState = 'firing' | 'acknowledged' | 'resolved';

export type SseConnectionState = 'connecting' | 'live' | 'reconnecting' | 'unavailable';
export type ConsoleTheme = 'dark' | 'light';
export type ConsoleAccent = 'gold' | 'mono' | 'ember' | 'crimson';

export interface MaskingReport {
  files_scanned: number;
  fields_masked: number;
  secrets_scrubbed: number;
  seeded_accounts: string[];
}

export interface ForkHandle {
  fork_id: string;
  created_at_utc: string;
  source_dir: string;
  fork_dir: string;
  backend_used: StorageBackendKind;
  duration_ms: number;
  physical_delta_bytes: number;
  logical_bytes: number;
  db_port: number | null;
  virtual_time_offset_sec: number;
  network_sealed: boolean;
  egress_stub_endpoint: string | null;
  masking: MaskingReport | null;
}

export interface GateDecision {
  effective_mode: ApprovalMode;
  computed_risk: RiskLevel;
  checks_passed: boolean;
  distinct_approver_satisfied: boolean;
  action: GateAction;
  reasons: string[];
}

export interface ProofRunSummary {
  run_id: string;
  created_at_utc: string;
  repo: string;
  pr_number: number | null;
  candidate_commit: string;
  decision: GateDecision;
  receipt_id: string | null;
  tri_fork_p99_delta_ms?: number | null;
  browser_diff_pixels?: number | null;
}

export interface DsseSignature {
  keyid: string;
  sig_base64: string;
}

export interface DsseEnvelope {
  payload_type: string;
  payload_base64: string;
  signatures: DsseSignature[];
}

export interface SignedAuditReceipt {
  receipt_id: string;
  created_at_utc: string;
  statement_sha256: string;
  compliance_controls: string[];
  decision: GateDecision;
  envelope: DsseEnvelope;
}

export interface IncidentAlert {
  incident_id: string;
  source: AlertSource;
  service: string;
  title: string;
  triggered_at_utc: string;
  failing_route: string | null;
  error_rate_pct: number | null;
  metadata: Record<string, string>;
}

export interface IncidentReport {
  incident_id: string;
  alert: IncidentAlert;
  selected_snapshot_id: string | null;
  repro_fork_id: string | null;
  status: IncidentReproStatus;
  failing_exchange_ids: string[];
  before_5xx_count: number;
  after_5xx_count: number | null;
  proven_fix_commit: string | null;
  receipt_id: string | null;
  pr_title: string | null;
  pr_body_markdown: string | null;
}

export interface ControlJob {
  job_id: string;
  kind: JobKind;
  status: JobStatus;
  repo: string;
  pr_number: number | null;
  commit_sha: string;
  payload_json: string;
  worker_id: string | null;
  created_at_utc: string;
  updated_at_utc: string;
  attempts: number;
  last_error: string | null;
}

export interface DashboardSnapshot {
  project_name: string;
  approval_mode: ApprovalMode;
  cloud: CloudProvider | null;
  public_key_hex: string;
  active_forks: ForkHandle[];
  recent_runs: ProofRunSummary[];
  recent_receipts: SignedAuditReceipt[];
  recent_incidents: IncidentReport[];
  queued_jobs: ControlJob[];
}

export interface ActiveAlarm {
  alarm_id: string;
  rule_id: string;
  service: string;
  severity: RiskLevel;
  state: AlarmState;
  title: string;
  summary: string;
  error_rate: number;
  p99_ms: number;
  failing_route: string | null;
  triggered_at_utc: string;
  acknowledged_by: string | null;
  acknowledged_at_utc: string | null;
  escalation_level: number;
  assigned_oncall: string | null;
}

export interface PersesDisplay {
  name: string;
  description?: string;
}

export interface PersesPluginSpec {
  kind: string;
  spec: Record<string, unknown>;
}

export interface PersesQuerySpec {
  kind: string;
  spec: PersesPluginSpec;
}

export interface PersesPanel {
  kind: string;
  spec: {
    display: PersesDisplay;
    plugin: PersesPluginSpec;
    queries: PersesQuerySpec[];
  };
}

export interface PersesDashboardSpec {
  kind: string;
  metadata: {
    name: string;
    project: string;
    version: number;
  };
  spec: {
    display: PersesDisplay;
    duration: string;
    datasources: Record<string, { default: boolean; plugin: PersesPluginSpec }>;
    panels: Record<string, PersesPanel>;
    layouts: unknown[];
  };
}

export interface SignedChangeLogEntry {
  entry_id: string;
  created_at_utc: string;
  repo: string;
  pr_number: number | null;
  commit_sha: string;
  what_changed: string;
  why_changed: string;
  checks_ran: string[];
  ai_council_passed: boolean;
  approved_by: string;
  approval_source: string;
  gate_action: GateAction;
  receipt_id: string | null;
  payload_sha256: string;
  key_id: string;
  signature_hex: string;
}

// ---------------------------------------------------------------------------
// Hardware-Aware Performance Profiler & Machine Sizing
// ---------------------------------------------------------------------------

export interface HostHardwareProfile {
  hostname: string;
  os: string;
  arch: string;
  cpu_model: string;
  physical_cores: number;
  logical_cores: number;
  total_ram_gib: number;
  available_ram_gib: number;
  disk_total_gib: number;
  disk_free_gib: number;
  load_avg_1m: number;
  load_avg_5m: number;
  load_avg_15m: number;
  compute_power_index: number;
  machine_tier: string;
}

export interface BuildTimingReport {
  label: string;
  command: string;
  duration_ms: number;
  peak_rss_mb: number;
  cpu_user_ms: number;
  cpu_sys_ms: number;
  exit_code: number;
  succeeded: boolean;
  artifact_size_bytes?: number | null;
}

export interface EndpointLatencyStats {
  method: string;
  path: string;
  requests: number;
  errors: number;
  status_codes?: Record<string, number>;
  min_ms: number;
  p50_ms: number;
  p90_ms: number;
  p95_ms: number;
  p99_ms: number;
  max_ms: number;
  rps: number;
  avg_bytes: number;
  baseline_status?: number | null;
  candidate_status?: number | null;
  body_changed?: boolean;
  json_diff_summary?: string | null;
}

export interface AwsEdgeTelemetry {
  cloudfront_detected: boolean;
  http3_advertised: boolean;
  edge_pops: string[];
  cache_hits: number;
  cache_misses: number;
  cache_hit_rate_pct: number;
  cold_start_ms?: number | null;
  warm_p50_ms?: number | null;
  runtime_platform?: string | null;
  runtime_region?: string | null;
  db_health_latency_ms?: number | null;
}

export interface TelemetryServiceOverview {
  service: string;
  total_spans: number;
  error_spans: number;
  error_rate: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms: number;
  top_failing_route?: string | null;
}

export interface TelemetryConsoleSummary {
  total_spans: number;
  total_metrics: number;
  total_logs: number;
  services: TelemetryServiceOverview[];
}

export interface AwsEmulatorServiceStatus {
  service: string;
  resources: number;
  requests: number;
  detail: string;
}

export interface AwsEmulatorStatus {
  running: boolean;
  endpoint: string;
  region: string;
  updated_at_utc: string;
  total_requests: number;
  total_errors: number;
  snapshot_count: number;
  services: AwsEmulatorServiceStatus[];
}

export interface AwsLiveDeploymentOverview {
  account_id?: string | null;
  region: string;
  architecture: string;
  live_url?: string | null;
  cloudfront_distribution_id?: string | null;
  cloudfront_domain?: string | null;
  lambda_function_name?: string | null;
  s3_assets_bucket?: string | null;
  ecr_repository?: string | null;
  cloudformation_stack?: string | null;
  acm_certificate_arn?: string | null;
  edge_telemetry?: AwsEdgeTelemetry | null;
}

export interface PromqlVectorSample {
  metric: Record<string, string>;
  value: [number, string];
}

export interface PromqlInstantResponse {
  status: string;
  data: {
    resultType: 'vector' | string;
    result: PromqlVectorSample[];
  };
  error?: string;
}

export interface PromqlMatrixSeries {
  metric: Record<string, string>;
  values: [number, string][];
}

export interface PromqlRangeResponse {
  status: string;
  data: {
    resultType: 'matrix' | string;
    result: PromqlMatrixSeries[];
  };
  error?: string;
}

export interface PromqlLabelsResponse {
  status: string;
  data: string[];
  error?: string;
}

export interface FunctionSample {
  symbol: string;
  module?: string | null;
  file?: string | null;
  line?: number | null;
  category?: 'app' | 'dependency' | 'runtime' | 'gc' | string;
  self_ms: number;
  total_ms: number;
  self_pct: number;
  total_pct: number;
  samples: number;
  baseline_self_ms?: number | null;
  candidate_self_ms?: number | null;
  delta_self_ms?: number | null;
  delta_total_ms?: number | null;
  delta_pct?: number | null;
}

export interface CpuProfileSummary {
  sampler: string;
  sample_rate_hz: number;
  total_samples: number;
  total_cpu_ms: number;
  gc_ms?: number;
  overhead_pct?: number | null;
  hot_functions: FunctionSample[];
}

export interface CpuProfileDelta {
  baseline_cpu_ms: number;
  candidate_cpu_ms: number;
  delta_cpu_ms: number;
  delta_pct: number;
  gc_delta_ms?: number;
  top_regressed: FunctionSample[];
  top_improved: FunctionSample[];
}

export interface WorkloadProfile {
  label: string;
  origin: string;
  total_requests: number;
  total_errors: number;
  error_rate: number;
  p50_ms: number;
  p95_ms: number;
  p99_ms: number;
  max_ms: number;
  throughput_rps: number;
  peak_rss_mb: number;
  estimated_cpu_cores_used: number;
  sql_queries_total: number;
  endpoints: EndpointLatencyStats[];
  aws_edge_metrics?: AwsEdgeTelemetry | null;
  cpu_profile?: CpuProfileSummary | null;
}

export interface CiStepReport {
  name: string;
  status: string;
  duration_ms: number;
  detail?: string | null;
}

export interface EmulatedTargetSpec {
  preset_name: string;
  target_vcpus: number;
  target_ram_mb: number;
  enforcement_mode: string;
  enforced: boolean;
  oom_safe: boolean;
  memory_utilization_pct: number;
  notes: string;
}

export interface TrafficTierRecommendation {
  tier_name: string;
  target_rpm: number;
  compute_instance: string;
  compute_vcpus: number;
  compute_ram_gib: number;
  replicas: number;
  database_instance: string;
  ci_runner_class: string;
  projected_ci_build_secs: number;
  projected_p99_ms: number;
  headroom_pct: number;
  rationale: string;
}

export interface FeatureComparisonDelta {
  p50_delta_ms: number;
  p95_delta_ms: number;
  p99_delta_ms: number;
  p99_delta_pct: number;
  rps_delta_pct: number;
  error_rate_delta: number;
  build_duration_delta_ms: number;
  build_duration_delta_pct: number;
  peak_rss_delta_mb: number;
  sql_queries_delta: number;
  endpoints_added: number;
  endpoints_changed: number;
  endpoints_regressed: number;
  verdict: string;
  summary: string;
  failure_reasons?: string[];
}

export interface DiscoveredChangedFile {
  path: string;
  status: string;
  added_lines: number;
  deleted_lines: number;
  changed_symbols?: string[];
}

export interface DiscoveredHttpRoute {
  method: string;
  path: string;
  source_file: string;
  line: number;
  framework: string;
  touched_by_diff: boolean;
  sample_body_utf8?: string | null;
  headers?: Record<string, string>;
  rationale?: string | null;
  measures?: string | null;
}

export interface DiscoveredTestOrBenchTarget {
  name: string;
  language: string;
  source_file: string;
  command: string[];
  origin: string;
  baseline_duration_ms?: number | null;
  candidate_duration_ms?: number | null;
  baseline_peak_rss_mb?: number | null;
  candidate_peak_rss_mb?: number | null;
  delta_ms?: number | null;
  passed: boolean;
  rationale?: string | null;
  measures?: string | null;
  source_code?: string | null;
  exit_code?: number | null;
  failure_output?: string | null;
  timed_out?: boolean;
}

export interface AutoMeasureAgentSummary {
  invoked: boolean;
  provider?: string | null;
  model?: string | null;
  turns_used: number;
  synthesized_endpoints: number;
  synthesized_tests: number;
  rationale: string;
  synthesized_files?: string[];
}

export interface AutoMeasureDiscoveryReport {
  mode: string;
  baseline_ref: string;
  candidate_ref: string;
  changed_files: DiscoveredChangedFile[];
  discovered_routes: DiscoveredHttpRoute[];
  measured_test_targets: DiscoveredTestOrBenchTarget[];
  detected_build_cmd?: string | null;
  detected_start_cmd?: string | null;
  generated_corpus_path?: string | null;
  exported_tests_dir?: string | null;
  agent: AutoMeasureAgentSummary;
  coverage_notes: string[];
}

export interface AutoMeasureRequest {
  app_name?: string | null;
  feature_name?: string | null;
  baseline_ref?: string | null;
  candidate_ref?: string | null;
  rounds?: number | null;
  warmup_rounds?: number | null;
  concurrency?: number | null;
  emulate_target?: string | null;
  export_tests_dir?: string | null;
  build_cmd?: string | null;
  start_cmd?: string | null;
  health_path?: string | null;
  extra_endpoints?: string[];
  llm_endpoint?: string | null;
  llm_provider?: string | null;
  llm_model?: string | null;
  llm_api_key?: string | null;
  max_agent_turns?: number | null;
}

export interface AutoMeasureResponse {
  profile: FeatureComparisonProfile;
  discovery: AutoMeasureDiscoveryReport;
}

export interface ExportProfileTestsRequest {
  profile_id: string;
  target_dir?: string | null;
}

export interface ExportProfileTestsResponse {
  profile_id: string;
  target_dir: string;
  exported_files: string[];
  exported_corpus_path?: string | null;
}

export type CiProviderKind = 'github_actions' | 'gitlab_ci';
export type CiApplyMode = 'preview' | 'write_file' | 'create_branch';

export interface CiInitRequest {
  provider?: CiProviderKind | null;
  workflow_path?: string | null;
  write?: boolean;
  overwrite?: boolean;
}

export interface CiInitResponse {
  provider: CiProviderKind;
  workflow_path: string;
  detected_language: string;
  detected_build_cmd?: string | null;
  detected_test_cmd: string;
  cache_strategy: string;
  workflow_yaml: string;
  action_yml_present: boolean;
  written: boolean;
}

export interface CiBottleneckFinding {
  id: string;
  kind:
    | 'serial_critical_path'
    | 'missing_cache'
    | 'unscoped_test_suite'
    | 'duplicate_compile'
    | 'runner_sizing_mismatch'
    | string;
  job_id: string;
  step_name?: string | null;
  estimated_savings_ms: number;
  recommendation: string;
}

export interface CiRunnerSizingAdvice {
  current_runs_on: string;
  recommended_tier: string;
  recommended_vcpus: number;
  recommended_ram_gb: number;
  measured_peak_rss_mb: number;
  measured_cpu_saturation_cores: number;
  rationale: string;
}

export interface CiOptimizationRequest {
  workflow_path?: string | null;
  verify_in_forks?: boolean;
  apply_mode?: CiApplyMode | null;
  target_branch?: string | null;
  output_path?: string | null;
}

export interface CiOptimizationReport {
  report_id: string;
  generated_at_utc: string;
  source_workflow_path: string;
  hardware_profile: HostHardwareProfile;
  findings: CiBottleneckFinding[];
  baseline_critical_path_ms: number;
  optimized_critical_path_ms: number;
  speedup_factor: number;
  savings_pct: number;
  baseline_steps: CiStepReport[];
  optimized_steps: CiStepReport[];
  verified_empirically: boolean;
  preserved_test_count: number;
  runner_sizing: CiRunnerSizingAdvice[];
  original_yaml: string;
  optimized_yaml: string;
  unified_diff: string;
  written_path?: string | null;
  proposed_branch?: string | null;
}

export interface DbTableStateDelta {
  table: string;
  base_row_count: number;
  candidate_row_count: number;
  auto_masked_columns?: string[];
  missing_rows: number;
  extra_rows: number;
  sample_differences?: string[];
  identical: boolean;
}

export interface DbPostStateDiffReport {
  engine: string;
  tables_checked: number;
  tables_changed: number;
  auto_masked_columns_total: number;
  integrity_ok: boolean;
  foreign_key_violations: number;
  table_deltas: DbTableStateDelta[];
  passed: boolean;
  summary: string;
}

export interface InvariantOutcome {
  name: string;
  kind: string;
  route?: string | null;
  evaluations: number;
  vacuous: boolean;
  passed: boolean;
  detail: string;
}

export interface InvariantVerificationReport {
  total_rules: number;
  passed_rules: number;
  failed_rules: number;
  vacuous_rules: number;
  outcomes: InvariantOutcome[];
  passed: boolean;
}

export interface EndpointStatisticalSummary {
  method: string;
  path: string;
  sample_pairs: number;
  hodges_lehmann_shift_ms: number;
  ci_low_ms: number;
  ci_high_ms: number;
  mann_whitney_p_value: number;
  cliffs_delta: number;
  sql_queries_per_req_base?: number;
  sql_queries_per_req_candidate?: number;
  n_plus_one_detected?: boolean;
  statistically_regressed: boolean;
}

export interface StatisticalComparisonReport {
  schedule: string;
  confidence_level: number;
  abba_quartets_completed: number;
  baseline_samples: number;
  candidate_samples: number;
  hodges_lehmann_p50_shift_ms: number;
  p50_ci_low_ms: number;
  p50_ci_high_ms: number;
  p95_shift_ms: number;
  p95_ci_low_ms: number;
  p95_ci_high_ms: number;
  mann_whitney_u: number;
  mann_whitney_p_value: number;
  cliffs_delta: number;
  sprt_log_likelihood_ratio: number;
  sprt_decision: string;
  early_stopped: boolean;
  n_plus_one_endpoints?: string[];
  endpoints: EndpointStatisticalSummary[];
  summary: string;
}

export interface CounterexampleStep {
  method: string;
  path: string;
  headers?: Record<string, string>;
  body?: string;
  observed_status: number;
  response_excerpt?: string;
}

export interface ShrunkCounterexample {
  property: string;
  original_steps: number;
  shrunk_steps: number;
  shrink_rounds: number;
  steps: CounterexampleStep[];
  replay_corpus_path?: string | null;
  explanation: string;
}

export interface PropertyCheckOutcome {
  property: string;
  cases_tested: number;
  passed: boolean;
  detail: string;
}

export interface PropertyExplorationReport {
  seed: number;
  routes_explored: number;
  cases_executed: number;
  total_requests_sent: number;
  properties_checked: PropertyCheckOutcome[];
  counterexamples: ShrunkCounterexample[];
  passed: boolean;
  summary: string;
}

export interface IsolationAnomalyFinding {
  anomaly_kind: string;
  route: string;
  concurrency: number;
  schedule: string;
  cycle_edges?: string[];
  responses_summary: string;
  replay_corpus_path?: string | null;
  explanation: string;
}

export interface ConcurrencyRaceProofReport {
  schedules_tested: number;
  concurrency: number;
  pg_wire_barrier_used: boolean;
  routes_tested: string[];
  anomalies: IsolationAnomalyFinding[];
  passed: boolean;
  summary: string;
}

export interface BrowserBoundaryFinding {
  route: string;
  mutation_kind: string;
  console_errors: number;
  dom_leak_tokens: string[];
  explanation: string;
}

export interface BrowserBoundaryProbeReport {
  routes_probed: number;
  mutations_tested: number;
  findings: BrowserBoundaryFinding[];
  passed: boolean;
  summary: string;
}

export interface MutantOutcome {
  mutant_id: string;
  file: string;
  line: number;
  operator: string;
  original_snippet: string;
  mutated_snippet: string;
  killed: boolean;
  killed_by?: string | null;
  duration_ms: number;
}

export interface DiffMutationReport {
  files_scanned: number;
  total_mutants: number;
  killed_mutants: number;
  survived_mutants: number;
  mutation_score_pct: number;
  min_required_score_pct?: number | null;
  parallel_workers: number;
  mutants: MutantOutcome[];
  passed: boolean;
  summary: string;
}

export interface ExternalProverAttestation {
  name: string;
  kind: string;
  command: string;
  sandbox_backend: string;
  network_denied: boolean;
  exit_code: number;
  duration_ms: number;
  output_sha256: string;
  passed: boolean;
  summary: string;
}

export interface FeatureComparisonProfile {
  profile_id: string;
  created_at_utc: string;
  app_name: string;
  feature_name: string;
  baseline_ref: string;
  candidate_ref: string;
  fork_latency_ms?: number | null;
  hardware: HostHardwareProfile;
  baseline_build?: BuildTimingReport | null;
  candidate_build?: BuildTimingReport | null;
  baseline_workload: WorkloadProfile;
  candidate_workload: WorkloadProfile;
  delta: FeatureComparisonDelta;
  recommendations: TrafficTierRecommendation[];
  ci_steps: CiStepReport[];
  receipt_id?: string | null;
  receipt_verified?: boolean;
  emulated_target?: EmulatedTargetSpec | null;
  discovery?: AutoMeasureDiscoveryReport | null;
  cpu_profile_delta?: CpuProfileDelta | null;
  genai?: GenAiDelta | null;
  statistical_comparison?: StatisticalComparisonReport | null;
  db_post_state_diff?: DbPostStateDiffReport | null;
  invariants?: InvariantVerificationReport | null;
  property_exploration?: PropertyExplorationReport | null;
  race_proof?: ConcurrencyRaceProofReport | null;
  browser_boundary_probe?: BrowserBoundaryProbeReport | null;
  diff_mutations?: DiffMutationReport | null;
  prover_attestations?: ExternalProverAttestation[];
}

export interface GenAiMetrics {
  calls: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens?: number;
  tokens_per_req: number;
  cache_hit_rate: number;
  total_cost_usd: number;
  cost_per_req_usd: number;
  llm_p95_ms: number;
  handoffs: number;
  handoff_p95_ms: number;
  handoff_success_rate: number;
  guardrail_violations: number;
  guardrail_rate: number;
  eval_scores?: Record<string, number>;
}

export interface GenAiDelta {
  base: GenAiMetrics;
  candidate: GenAiMetrics;
  cost_delta_pct: number;
  tokens_delta_pct: number;
  llm_p95_delta_ms: number;
  handoff_p95_delta_ms: number;
  handoff_success_delta: number;
  guardrail_rate_delta: number;
  eval_deltas?: Record<string, number>;
}

export interface MetricDistributionStats {
  count: number;
  min: number;
  p50: number;
  mean: number;
  p95: number;
  max: number;
  std_dev: number;
  sum: number;
}

export interface TierAggregateSummary {
  tier_name: string;
  target_rpm: number;
  feature_count: number;
  mean_total_vcpus: number;
  mean_projected_p99_ms: number;
  mean_headroom_pct: number;
}

export interface EndpointAggregateImpact {
  method: string;
  path: string;
  features_count: number;
  total_requests: number;
  total_errors: number;
  error_rate_pct: number;
  mean_baseline_p99_ms: number;
  mean_candidate_p99_ms: number;
  mean_delta_p99_ms: number;
  max_delta_p99_ms: number;
  mean_delta_pct: number;
  times_changed: number;
  times_regressed: number;
}

export interface FeatureAggregateRow {
  index: number;
  profile_id: string;
  feature_name: string;
  baseline_ref: string;
  candidate_ref: string;
  verdict: string;
  receipt_verified: boolean;
  baseline_requests: number;
  candidate_requests: number;
  baseline_p50_ms: number;
  candidate_p50_ms: number;
  p50_delta_ms: number;
  baseline_p95_ms: number;
  candidate_p95_ms: number;
  p95_delta_ms: number;
  baseline_p99_ms: number;
  candidate_p99_ms: number;
  p99_delta_ms: number;
  p99_delta_pct: number;
  baseline_rps: number;
  candidate_rps: number;
  rps_delta_pct: number;
  baseline_rss_mb: number;
  candidate_rss_mb: number;
  peak_rss_delta_mb: number;
  build_duration_ms: number;
  build_duration_delta_ms: number;
  fork_latency_ms?: number | null;
  candidate_error_rate_pct: number;
  endpoints_added: number;
  endpoints_changed: number;
  endpoints_regressed: number;
}

export interface FeaturePortfolioAggregate {
  app_name: string;
  total_features: number;
  verified_receipts_count: number;
  ship_ready_count: number;
  review_perf_count: number;
  blocked_regression_count: number;
  ship_ready_pct: number;
  review_perf_pct: number;
  blocked_regression_pct: number;
  total_requests_measured: number;
  total_errors_observed: number;
  aggregate_error_rate_pct: number;
  total_endpoints_added: number;
  total_endpoints_changed: number;
  total_endpoints_regressed: number;
  p50_delta_ms: MetricDistributionStats;
  p95_delta_ms: MetricDistributionStats;
  p99_delta_ms: MetricDistributionStats;
  p99_delta_pct: MetricDistributionStats;
  rps_delta_pct: MetricDistributionStats;
  candidate_p50_ms: MetricDistributionStats;
  candidate_p95_ms: MetricDistributionStats;
  candidate_p99_ms: MetricDistributionStats;
  candidate_rps: MetricDistributionStats;
  candidate_rss_mb: MetricDistributionStats;
  peak_rss_delta_mb: MetricDistributionStats;
  build_duration_ms: MetricDistributionStats;
  build_duration_delta_ms: MetricDistributionStats;
  fork_latency_ms: MetricDistributionStats;
  tiers: TierAggregateSummary[];
  endpoints: EndpointAggregateImpact[];
  features: FeatureAggregateRow[];
  fastest_feature_id?: string | null;
  heaviest_regression_id?: string | null;
  precision_verified: boolean;
  invariants_checked: number;
}

export type ForkObjectKind =
  | 'source_snapshot'
  | 'service'
  | 'cow_volume'
  | 'database'
  | 'egress_seal'
  | 'cloud_dependency';

export interface ForkObjectNode {
  object_id: string;
  fork_id?: string | null;
  name: string;
  kind: ForkObjectKind;
  parent_id?: string | null;
  source_label: string;
  status: string;
  endpoint_or_path?: string | null;
  metadata: Record<string, string>;
}

export interface ForkObjectEdge {
  from_id: string;
  to_id: string;
  relation: string;
}

export interface ForkTopologyGraph {
  nodes: ForkObjectNode[];
  edges: ForkObjectEdge[];
}

export interface ReplayDiagramNode {
  node_id: string;
  label: string;
  role: 'client' | 'service' | 'database' | 'cache' | 'queue' | 'egress' | string;
  detail?: string | null;
}

export interface ReplayFlowHop {
  hop_id: string;
  seq: number;
  offset_ms: number;
  duration_ms: number;
  recorded_at_utc: string;
  from_node: string;
  to_node: string;
  protocol:
    | 'HTTP'
    | 'GRPC'
    | 'SQL'
    | 'REDIS'
    | 'QUEUE'
    | 'EGRESS'
    | 'GENAI'
    | 'INTERNAL'
    | 'TRACE'
    | string;
  method: string;
  route: string;
  status: number;
  sql_queries: number;
  request_preview?: string | null;
  response_preview?: string | null;
  diff_note?: string | null;
  request_headers?: Record<string, string>;
  response_headers?: Record<string, string>;
  payload_sha256?: string | null;
  trace_id?: string | null;
  span_id?: string | null;
  parent_span_id?: string | null;
  depth?: number;
  span_kind?: string | null;
  service_name?: string | null;
  child_count?: number;
  self_duration_ms?: number | null;
  sql_statement?: string | null;
  genai_model?: string | null;
  genai_input_tokens?: number | null;
  genai_output_tokens?: number | null;
  genai_cost_usd?: number | null;
  genai_agent?: string | null;
}

export interface ConsolePrApproval {
  repo: string;
  pr_number: number;
  commit_sha: string;
  actor_handle: string;
  approved: boolean;
  source: string;
  recorded_at_utc: string;
}

export interface TestSourceInspection {
  test_id: string;
  test_name: string;
  file_path: string;
  start_line: number;
  language: string;
  source_code: string;
  cli_command: string;
}

export interface TestReplayRequest {
  test_id: string;
  test_name: string;
  fork_id?: string | null;
  session_id?: string | null;
}

export interface TestReplayAssertion {
  check: string;
  passed: boolean;
  detail: string;
}

export interface TestReplayResult {
  test_id: string;
  test_name: string;
  fork_id?: string | null;
  session_id?: string | null;
  passed: boolean;
  duration_ms: number;
  executed_at_utc: string;
  cli_command: string;
  assertions: TestReplayAssertion[];
  output_log: string;
  executed_command?: string[] | null;
  exit_code?: number | null;
  peak_rss_mb?: number | null;
  stdout_utf8?: string | null;
  stderr_utf8?: string | null;
  sandbox_backend?: string | null;
}

export interface ReplayTimelineSession {
  session_id: string;
  title: string;
  source: 'replay_corpus' | 'otel_trace' | 'workload_probe' | string;
  created_at_utc: string;
  pii_scrubbed: boolean;
  total_duration_ms: number;
  linked_run_id?: string | null;
  linked_fork_id?: string | null;
  nodes: ReplayDiagramNode[];
  hops: ReplayFlowHop[];
  cpu_profile?: CpuProfileSummary | null;
}

export interface ConsoleExtendedSnapshot {
  snapshot: DashboardSnapshot;
  active_alarms: ActiveAlarm[];
  dashboards: PersesDashboardSpec[];
  changelog: SignedChangeLogEntry[];
  pr_approvals?: ConsolePrApproval[];
  push_subscriptions_count: number;
  feature_profiles?: FeatureComparisonProfile[];
  feature_aggregate?: FeaturePortfolioAggregate | null;
  telemetry_summary?: TelemetryConsoleSummary;
  aws_emulator?: AwsEmulatorStatus | null;
  aws_live?: AwsLiveDeploymentOverview | null;
  fork_topology?: ForkTopologyGraph | null;
  replay_sessions?: ReplayTimelineSession[];
}

export interface AckAlarmRequest {
  alarm_id: string;
  actor: string;
}

export interface AckAlarmResponse {
  acknowledged: boolean;
  alarm: ActiveAlarm;
}

export interface ApprovePrRequest {
  repo: string;
  pr_number: number;
  commit_sha: string;
  actor: string;
  approved: boolean;
}

export interface ApprovePrResponse {
  recorded: boolean;
  repo: string;
  pr_number: number;
  commit_sha: string;
  actor: string;
  approved: boolean;
  detail: unknown;
}

export interface DestroyForkRequest {
  fork_id: string;
}

export interface DestroyForkResponse {
  fork_id: string;
  removed: boolean;
}

export interface VapidPublicKeyResponse {
  public_key: string;
}

export interface PushSubscriptionRequest {
  endpoint: string;
  p256dh: string;
  auth: string;
}

export interface PushSubscribeResponse {
  subscribed: boolean;
  push_subscriptions_count: number;
}

export type ConsoleTabId = 'profiles' | 'forks' | 'runs';
