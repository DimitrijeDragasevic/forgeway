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

export interface ConsoleExtendedSnapshot {
  snapshot: DashboardSnapshot;
  active_alarms: ActiveAlarm[];
  dashboards: PersesDashboardSpec[];
  changelog: SignedChangeLogEntry[];
  push_subscriptions_count: number;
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

export type ConsoleTabId =
  | 'overview'
  | 'alarms'
  | 'forks'
  | 'runs'
  | 'approvals'
  | 'observability';
