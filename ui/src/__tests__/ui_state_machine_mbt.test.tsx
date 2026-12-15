import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import {
  formatAlertSource,
  formatBackend,
  formatBytes,
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
  formatNumber,
  formatReproStatus,
  formatRps,
  gateActionTone,
  riskTone,
  verdictDisplay,
} from '../formatters';
import {
  buildEdgeCachePromql,
  buildRouteP99Promql,
  buildServiceErrorRatePromql,
  buildServiceP99Promql,
  buildServiceRpsPromql,
  escapePromqlLabelValue,
  extractPrNumberFromForkId,
  findMatchingForkForRun,
  findMatchingProfileForRun,
  insertPromqlLabelMatcher,
  sortProfilesNewestFirst,
  tabLabel,
} from '../navigation';
import {
  buildAwsGraphLineage,
  buildFleetGraphLineage,
  buildForksGraphLineage,
  buildIncidentsGraphLineage,
  buildPortfolioGraphLineage,
  buildProfileGraphLineage,
  buildPromqlGraphLineage,
  buildPrTestMatrixRows,
  buildRunsGraphLineage,
  type GraphLineageContext,
} from '../prLineage';
import type {
  ActiveAlarm,
  ConsoleExtendedSnapshot,
  ConsolePrApproval,
  ConsoleTabId,
  FeatureComparisonProfile,
  ForkHandle,
  IncidentReport,
  ProofRunSummary,
  SignedChangeLogEntry,
  StorageBackendKind,
} from '../types';

// =============================================================================
// Zero-External-Dependency Deterministic Seeded PRNG + Delta-Debugging Shrinker
// =============================================================================

class SeededRng {
  private state: number;

  constructor(seed: number) {
    this.state = seed >>> 0 || 0x9e3779b9;
  }

  /** Mulberry32 deterministic PRNG returning float in [0, 1). */
  next(): number {
    this.state = (this.state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(this.state ^ (this.state >>> 15), 1 | this.state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  }

  int(min: number, max: number): number {
    return min + Math.floor(this.next() * (max - min + 1));
  }

  bool(prob = 0.5): boolean {
    return this.next() < prob;
  }

  pick<T>(items: readonly T[]): T {
    return items[this.int(0, items.length - 1)];
  }

  string(alphabet: string, minLen: number, maxLen: number): string {
    const len = this.int(minLen, maxLen);
    let out = '';
    for (let i = 0; i < len; i += 1) {
      out += alphabet[this.int(0, alphabet.length - 1)];
    }
    return out;
  }
}

interface ShrinkResult<T> {
  minimal: T[];
  error: string;
  shrinkSteps: number;
}

/**
 * Delta-debugging sequence shrinker:
 * 1. Binary chunk deletion (granularity 2, 4, ..., n) to rapidly prune large irrelevant blocks.
 * 2. Single-element deletion passes until a fixed point is reached.
 */
async function shrinkSequence<T>(
  failingSequence: readonly T[],
  evaluateFailure: (candidate: readonly T[]) => Promise<string | null>
): Promise<ShrinkResult<T>> {
  let current = [...failingSequence];
  let currentError = (await evaluateFailure(current)) ?? 'unknown failure';
  let shrinkSteps = 0;

  // Phase 1: Delta-debugging chunk removal
  let granularity = 2;
  while (current.length >= 2 && granularity <= current.length) {
    const chunkSize = Math.ceil(current.length / granularity);
    let reduced = false;
    for (let start = 0; start < current.length; start += chunkSize) {
      const candidate = [
        ...current.slice(0, start),
        ...current.slice(start + chunkSize),
      ];
      if (candidate.length === 0) continue;
      const err = await evaluateFailure(candidate);
      shrinkSteps += 1;
      if (err !== null) {
        current = candidate;
        currentError = err;
        granularity = Math.max(2, granularity - 1);
        reduced = true;
        break;
      }
    }
    if (!reduced) {
      if (granularity >= current.length) break;
      granularity = Math.min(current.length, granularity * 2);
    }
  }

  // Phase 2: Single-step deletion to fixed point
  let improved = true;
  while (improved && current.length > 1) {
    improved = false;
    for (let idx = current.length - 1; idx >= 0; idx -= 1) {
      const candidate = [...current.slice(0, idx), ...current.slice(idx + 1)];
      const err = await evaluateFailure(candidate);
      shrinkSteps += 1;
      if (err !== null) {
        current = candidate;
        currentError = err;
        improved = true;
        break;
      }
    }
  }

  return { minimal: current, error: currentError, shrinkSteps };
}

async function runStatefulMbt<TAction>(opts: {
  seed: number;
  actions: readonly TAction[];
  execute: (actions: readonly TAction[]) => Promise<string | null>;
}): Promise<void> {
  const initialErr = await opts.execute(opts.actions);
  if (initialErr === null) return;

  const shrunk = await shrinkSequence(opts.actions, opts.execute);
  throw new Error(
    [
      `[MBT FAILURE] seed=${opts.seed}`,
      `Original sequence length: ${opts.actions.length} -> Shrunk minimal length: ${shrunk.minimal.length} (${shrunk.shrinkSteps} shrink probes)`,
      `Error: ${shrunk.error}`,
      `Minimal failing action sequence:`,
      JSON.stringify(shrunk.minimal, null, 2),
    ].join('\n')
  );
}

// =============================================================================
// Shared Fixture Builders
// =============================================================================

function makeForkHandle(
  forkId: string,
  opts: {
    port?: number | null;
    sealed?: boolean;
    backend?: StorageBackendKind;
    durationMs?: number;
    physicalBytes?: number;
    logicalBytes?: number;
    fieldsMasked?: number | null;
  } = {}
): ForkHandle {
  return {
    fork_id: forkId,
    created_at_utc: '2026-12-10T10:00:00Z',
    source_dir: '/golden/main',
    fork_dir: `/forks/${forkId}`,
    backend_used: opts.backend ?? 'apfs_clone',
    duration_ms: opts.durationMs ?? 10,
    physical_delta_bytes: opts.physicalBytes ?? 16384,
    logical_bytes: opts.logicalBytes ?? 536870912,
    db_port: opts.port === undefined ? 15432 : opts.port,
    virtual_time_offset_sec: 0,
    network_sealed: opts.sealed ?? true,
    egress_stub_endpoint: 'http://127.0.0.1:19100',
    masking:
      opts.fieldsMasked === null
        ? null
        : {
            files_scanned: 4,
            fields_masked: opts.fieldsMasked ?? 12,
            secrets_scrubbed: 1,
            seeded_accounts: ['masked@example.test'],
          },
  };
}

function makeAlarm(
  alarmId: string,
  service: string,
  state: ActiveAlarm['state'] = 'firing',
  severity: ActiveAlarm['severity'] = 'critical'
): ActiveAlarm {
  return {
    alarm_id: alarmId,
    rule_id: `${service}-slo-burn`,
    service,
    severity,
    state,
    title: `5xx burn rate exceeded SLO on ${service}`,
    summary: 'error_rate=4.10%, p99=380ms',
    error_rate: 0.041,
    p99_ms: 380.0,
    failing_route: 'POST /v1/charges',
    triggered_at_utc: '2026-12-10T10:05:00Z',
    acknowledged_by: state === 'acknowledged' ? 'console-operator' : null,
    acknowledged_at_utc: state === 'acknowledged' ? '2026-12-10T10:06:00Z' : null,
    escalation_level: 1,
    assigned_oncall: 'sre-primary',
  };
}

function makeProofRun(
  runId: string,
  repo: string,
  prNumber: number | null,
  commitSha: string,
  passed: boolean,
  receiptId: string | null = null,
  p99DeltaMs: number | null = -3.5,
  browserDiffPixels: number | null = 0
): ProofRunSummary {
  return {
    run_id: runId,
    created_at_utc: '2026-12-10T10:05:00Z',
    repo,
    pr_number: prNumber,
    candidate_commit: commitSha,
    decision: {
      effective_mode: 'ask',
      computed_risk: passed ? 'low' : 'high',
      checks_passed: passed,
      distinct_approver_satisfied: passed,
      action: passed ? 'auto_merge_allowed' : 'blocked_failed_checks',
      reasons: [passed ? 'Tri-Fork and browser checks green' : 'P99 regression detected'],
    },
    receipt_id: receiptId,
    tri_fork_p99_delta_ms: p99DeltaMs,
    browser_diff_pixels: browserDiffPixels,
  };
}

function makeFeatureProfile(
  profileId: string,
  appName: string,
  featureName: string,
  opts: {
    createdAtUtc?: string;
    baselineRef?: string;
    candidateRef?: string;
    receiptId?: string | null;
    p99Ms?: number;
    p99DeltaPct?: number;
    sqlTotal?: number;
    sqlDelta?: number;
    verdict?: string;
    forkLatencyMs?: number | null;
  } = {}
): FeatureComparisonProfile {
  return {
    profile_id: profileId,
    created_at_utc: opts.createdAtUtc ?? '2026-12-10T10:05:00Z',
    app_name: appName,
    feature_name: featureName,
    baseline_ref: opts.baselineRef ?? 'main@1111111',
    candidate_ref: opts.candidateRef ?? 'feat/opt@2222222',
    fork_latency_ms: opts.forkLatencyMs === undefined ? 11 : opts.forkLatencyMs,
    hardware: {
      hostname: 'm3-max.local',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M3 Max',
      physical_cores: 16,
      logical_cores: 16,
      total_ram_gib: 64,
      available_ram_gib: 42,
      disk_total_gib: 1000,
      disk_free_gib: 600,
      load_avg_1m: 1.1,
      load_avg_5m: 1.0,
      load_avg_15m: 0.9,
      compute_power_index: 3.2,
      machine_tier: 'workstation',
    },
    baseline_build: null,
    candidate_build: null,
    baseline_workload: {
      label: 'baseline',
      origin: 'http://127.0.0.1:18080',
      total_requests: 1200,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 8.0,
      p95_ms: 18.0,
      p99_ms: 30.0,
      max_ms: 45.0,
      throughput_rps: 900,
      peak_rss_mb: 200,
      estimated_cpu_cores_used: 1.1,
      sql_queries_total: 2000,
      endpoints: [],
    },
    candidate_workload: {
      label: 'candidate',
      origin: 'http://127.0.0.1:18081',
      total_requests: 1400,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 6.5,
      p95_ms: 15.0,
      p99_ms: opts.p99Ms ?? 24.0,
      max_ms: 36.0,
      throughput_rps: 1080,
      peak_rss_mb: 190,
      estimated_cpu_cores_used: 1.0,
      sql_queries_total: opts.sqlTotal ?? 1600,
      endpoints: [],
    },
    delta: {
      p50_delta_ms: -1.5,
      p95_delta_ms: -3.0,
      p99_delta_ms: -6.0,
      p99_delta_pct: opts.p99DeltaPct ?? -20.0,
      rps_delta_pct: 20.0,
      error_rate_delta: 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: -10,
      sql_queries_delta: opts.sqlDelta ?? -400,
      endpoints_added: 0,
      endpoints_changed: 1,
      endpoints_regressed: 0,
      verdict: opts.verdict ?? 'ship_ready',
      summary: 'P99 improved 20% with zero regressions.',
    },
    recommendations: [
      {
        tier_name: 'Production 1x',
        target_rpm: 6000,
        compute_instance: 't4g.small',
        compute_vcpus: 2,
        compute_ram_gib: 2,
        replicas: 2,
        database_instance: 'db.t4g.small',
        ci_runner_class: 'arm64-4vcpu',
        projected_ci_build_secs: 20,
        projected_p99_ms: 25,
        headroom_pct: 72,
        rationale: 'Right-sized Graviton tier.',
      },
    ],
    ci_steps: [],
    receipt_id: opts.receiptId === undefined ? null : opts.receiptId,
    receipt_verified: Boolean(opts.receiptId),
  };
}

function createInitialConsoleSnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'payments-core',
      approval_mode: 'ask',
      cloud: 'aws',
      public_key_hex: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
      active_forks: [
        makeForkHandle('fork-pr-108', { port: 15432, sealed: true }),
        makeForkHandle('fork-pr-109', { port: 15433, sealed: false }),
      ],
      recent_runs: [
        makeProofRun('run-501', 'acme/payments', 108, '9988776655443322', true, 'rcpt-501', -4.2, 0),
        makeProofRun('run-502', 'acme/payments', 109, 'deadbeef00001111', false, null, 34.0, 96),
      ],
      recent_receipts: [
        {
          receipt_id: 'rcpt-501',
          created_at_utc: '2026-12-10T10:05:02Z',
          statement_sha256: 'deadbeefcafebabe00112233445566778899aabbccddeeff0011223344556677',
          compliance_controls: ['SOC2-CC8.1'],
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: ['Verified in Tri-Fork'],
          },
          envelope: {
            payload_type: 'application/vnd.in-toto+json',
            payload_base64: 'e30=',
            signatures: [{ keyid: 'a1b2c3d4', sig_base64: 'c2lnbmF0dXJl' }],
          },
        },
      ],
      recent_incidents: [
        {
          incident_id: 'inc-500',
          alert: {
            incident_id: 'inc-500',
            source: 'open_telemetry',
            service: 'payments-api',
            title: '5xx spike on POST /v1/charges',
            triggered_at_utc: '2026-12-10T10:01:00Z',
            failing_route: 'POST /v1/charges',
            error_rate_pct: 4.2,
            metadata: {},
          },
          selected_snapshot_id: 'snap-500',
          repro_fork_id: 'fork-pr-108',
          status: 'fix_proven',
          failing_exchange_ids: ['ex-1'],
          before_5xx_count: 14,
          after_5xx_count: 0,
          proven_fix_commit: '998877665544',
          receipt_id: 'rcpt-501',
          pr_title: 'fix(payments): guard null idempotency key',
          pr_body_markdown: 'Verified 14 -> 0 5xx.',
        },
      ],
      queued_jobs: [
        {
          job_id: 'job-108',
          kind: 'pr_proof',
          status: 'running',
          repo: 'acme/payments',
          pr_number: 108,
          commit_sha: '9988776655443322',
          payload_json: '{}',
          worker_id: 'vpc-worker-01',
          created_at_utc: '2026-12-10T10:04:00Z',
          updated_at_utc: '2026-12-10T10:04:02Z',
          attempts: 1,
          last_error: null,
        },
      ],
    },
    active_alarms: [makeAlarm('alm-burn-01', 'payments-api', 'firing', 'critical')],
    dashboards: [],
    changelog: [
      {
        entry_id: 'chg-001',
        created_at_utc: '2026-12-10T10:05:10Z',
        repo: 'acme/payments',
        pr_number: 108,
        commit_sha: '9988776655443322',
        what_changed: 'Add idempotency index on charges',
        why_changed: 'Eliminate duplicate retries',
        checks_ran: ['tri-fork-replay'],
        ai_council_passed: true,
        approved_by: 'staff-sre',
        approval_source: 'console',
        gate_action: 'auto_merge_allowed',
        receipt_id: 'rcpt-501',
        payload_sha256: 'aa'.repeat(32),
        key_id: 'a1b2c3d4',
        signature_hex: 'bb'.repeat(64),
      },
    ],
    pr_approvals: [],
    push_subscriptions_count: 1,
    feature_profiles: [
      makeFeatureProfile('prof-pay-01', 'payments-api', 'Zero-Copy Ledger Cache', {
        candidateRef: 'feat/cache@99887766',
        receiptId: 'rcpt-501',
      }),
    ],
    telemetry_summary: {
      total_spans: 8400,
      total_metrics: 420,
      total_logs: 1200,
      services: [
        {
          service: 'payments-api',
          total_spans: 8400,
          error_spans: 35,
          error_rate: 0.0042,
          p50_ms: 8.5,
          p95_ms: 21.0,
          p99_ms: 48.0,
          top_failing_route: 'POST /v1/charges',
        },
      ],
    },
    aws_live: {
      account_id: '123456789012',
      region: 'eu-central-1',
      architecture: 'Serverless ARM64 Lambda + CloudFront',
      live_url: 'https://payments.makefast.dev',
      cloudfront_distribution_id: 'E3LIVEPAY',
      lambda_function_name: 'payments-api-arm64',
    },
    aws_emulator: {
      running: true,
      endpoint: '127.0.0.1:4566',
      region: 'eu-central-1',
      updated_at_utc: '2026-12-10T10:00:00Z',
      total_requests: 250,
      total_errors: 0,
      snapshot_count: 4,
      services: [{ service: 's3', resources: 3, requests: 140, detail: '3 buckets' }],
    },
  };
}

// =============================================================================
// SUITE 1: Console Navigation, Back-Trail, Command Palette & Live Action MBT
// =============================================================================

const PRIMARY_TABS: readonly ConsoleTabId[] = ['forks', 'runs', 'profiles', 'approvals'];
const OPS_TABS: readonly ConsoleTabId[] = ['overview', 'aws', 'alarms', 'observability'];
const ALL_TABS: readonly ConsoleTabId[] = [...PRIMARY_TABS, ...OPS_TABS];

type ConsoleAction =
  | { kind: 'select_primary_tab'; tab: ConsoleTabId }
  | { kind: 'select_ops_tab'; tab: ConsoleTabId }
  | { kind: 'palette_jump_tab'; tab: ConsoleTabId; viaShortcut: boolean }
  | { kind: 'palette_escape' }
  | { kind: 'banner_jump'; target: 'alarms' | 'observability' }
  | { kind: 'go_back' }
  | { kind: 'dismiss_context' }
  | { kind: 'ack_alarm'; injectStatus: 200 | 401 | 500 }
  | { kind: 'approve_pr'; prNumber: number; approved: boolean; injectStatus: 200 | 401 | 500 }
  | { kind: 'destroy_fork'; injectStatus: 200 | 500 }
  | { kind: 'sse_mutation'; mutation: 'add_alarm' | 'resolve_all_alarms' | 'add_fork' }
  | { kind: 'sync_error_and_recover'; status: 401 | 500 };

interface OracleHistoryEntry {
  tab: ConsoleTabId;
  label: string;
  reason: string | null;
}

class ConsoleUiOracle {
  activeTab: ConsoleTabId = 'profiles';
  navHistory: OracleHistoryEntry[] = [];
  journeyReason: string | null = null;
  alarms: ActiveAlarm[];
  forks: ForkHandle[];
  changelog: SignedChangeLogEntry[];
  prApprovals: ConsolePrApproval[];
  nextAlarmSeq = 2;
  nextForkSeq = 210;

  constructor(initial: ConsoleExtendedSnapshot) {
    this.alarms = structuredClone(initial.active_alarms);
    this.forks = structuredClone(initial.snapshot.active_forks);
    this.changelog = structuredClone(initial.changelog);
    this.prApprovals = structuredClone(initial.pr_approvals ?? []);
  }

  get firingAlarms(): ActiveAlarm[] {
    return this.alarms.filter((a) => a.state === 'firing');
  }

  selectTab(tab: ConsoleTabId): void {
    this.activeTab = tab;
    this.navHistory = [];
    this.journeyReason = null;
  }

  navigateWithIntent(tab: ConsoleTabId, reason: string | null): void {
    if (this.activeTab !== tab) {
      const pruned = this.navHistory
        .filter((entry, idx) =>
          idx === this.navHistory.length - 1 ? entry.tab !== this.activeTab : true
        )
        .slice(-9);
      this.navHistory = [
        ...pruned,
        { tab: this.activeTab, label: tabLabel(this.activeTab), reason: this.journeyReason },
      ];
    }
    this.activeTab = tab;
    this.journeyReason = reason;
  }

  goBack(): void {
    if (this.navHistory.length === 0) return;
    const prev = this.navHistory[this.navHistory.length - 1];
    this.navHistory = this.navHistory.slice(0, -1);
    this.activeTab = prev.tab;
    this.journeyReason = prev.reason;
  }

  dismissContext(): void {
    this.navHistory = [];
    this.journeyReason = null;
  }
}

class MbtMockEventSource {
  static instances: MbtMockEventSource[] = [];
  url: string;
  onopen: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onmessage: ((ev: MessageEvent) => void) | null = null;
  private listeners = new Map<string, Array<(ev: MessageEvent) => void>>();

  constructor(url: string) {
    this.url = url;
    MbtMockEventSource.instances.push(this);
  }

  addEventListener(type: string, cb: (ev: MessageEvent) => void): void {
    const list = this.listeners.get(type) ?? [];
    list.push(cb);
    this.listeners.set(type, list);
  }

  removeEventListener(type: string, cb: (ev: MessageEvent) => void): void {
    const list = this.listeners.get(type) ?? [];
    this.listeners.set(
      type,
      list.filter((fn) => fn !== cb)
    );
  }

  emit(type: string, data = '{}'): void {
    const ev = { data } as MessageEvent;
    for (const cb of this.listeners.get(type) ?? []) {
      cb(ev);
    }
  }

  close(): void {
    this.listeners.clear();
  }
}

function generateConsoleActionSequence(seed: number, length: number): ConsoleAction[] {
  const rng = new SeededRng(seed);
  const actions: ConsoleAction[] = [];

  for (let i = 0; i < length; i += 1) {
    const roll = rng.int(1, 100);
    if (roll <= 16) {
      actions.push({ kind: 'select_primary_tab', tab: rng.pick(PRIMARY_TABS) });
    } else if (roll <= 32) {
      actions.push({ kind: 'select_ops_tab', tab: rng.pick(OPS_TABS) });
    } else if (roll <= 44) {
      actions.push({
        kind: 'palette_jump_tab',
        tab: rng.pick(ALL_TABS),
        viaShortcut: rng.bool(0.5),
      });
    } else if (roll <= 50) {
      actions.push({ kind: 'palette_escape' });
    } else if (roll <= 60) {
      actions.push({
        kind: 'banner_jump',
        target: rng.bool(0.5) ? 'alarms' : 'observability',
      });
    } else if (roll <= 68) {
      actions.push({ kind: 'go_back' });
    } else if (roll <= 72) {
      actions.push({ kind: 'dismiss_context' });
    } else if (roll <= 80) {
      actions.push({
        kind: 'ack_alarm',
        injectStatus: rng.pick([200, 200, 401, 500] as const),
      });
    } else if (roll <= 88) {
      actions.push({
        kind: 'approve_pr',
        prNumber: rng.pick([108, 109] as const),
        approved: rng.bool(0.65),
        injectStatus: rng.pick([200, 200, 401, 500] as const),
      });
    } else if (roll <= 93) {
      actions.push({
        kind: 'destroy_fork',
        injectStatus: rng.pick([200, 200, 500] as const),
      });
    } else if (roll <= 97) {
      actions.push({
        kind: 'sse_mutation',
        mutation: rng.pick(['add_alarm', 'resolve_all_alarms', 'add_fork'] as const),
      });
    } else {
      actions.push({
        kind: 'sync_error_and_recover',
        status: rng.bool(0.5) ? 401 : 500,
      });
    }
  }

  return actions;
}

function assertDomMatchesOracle(oracle: ConsoleUiOracle, uncaughtErrors: unknown[]): void {
  if (uncaughtErrors.length > 0) {
    throw new Error(`Uncaught runtime errors: ${uncaughtErrors.map(String).join('; ')}`);
  }

  // 1. Command Palette must be closed between actions
  expect(screen.queryByRole('dialog', { name: 'Command Palette' })).toBeNull();

  // 2. Active tab aria-selected invariant across all 8 tabs
  for (const tab of ALL_TABS) {
    const tabBtn = screen.getByRole('tab', { name: tabLabel(tab) });
    const expectedSelected = tab === oracle.activeTab ? 'true' : 'false';
    if (tabBtn.getAttribute('aria-selected') !== expectedSelected) {
      throw new Error(
        `Tab "${tab}" aria-selected=${tabBtn.getAttribute('aria-selected')}, expected ${expectedSelected} (oracle activeTab=${oracle.activeTab})`
      );
    }
  }

  // 3. Rendered view / heading invariant for active tab
  switch (oracle.activeTab) {
    case 'forks':
      if (oracle.forks.length > 0) {
        expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
        expect(screen.getAllByRole('button', { name: 'Destroy Fork' })).toHaveLength(
          oracle.forks.length
        );
      } else {
        expect(screen.getByText('No active CoW system forks.')).toBeInTheDocument();
      }
      break;
    case 'runs':
      expect(screen.getByLabelText('Search proof runs')).toBeInTheDocument();
      break;
    case 'profiles':
      expect(screen.getByText(/Zero-Copy Ledger Cache/)).toBeInTheDocument();
      break;
    case 'approvals':
      expect(screen.getByTestId('toggle-custom-pr-btn')).toBeInTheDocument();
      break;
    case 'overview':
      expect(screen.getByTestId('fleet-health-distribution')).toBeInTheDocument();
      break;
    case 'aws':
      expect(screen.getByTestId('aws-live-stack-card')).toBeInTheDocument();
      break;
    case 'alarms':
      expect(screen.getByText('Active SLO Alarms & On-Call Escalation')).toBeInTheDocument();
      break;
    case 'observability':
      expect(screen.getByLabelText('PromQL Expression')).toBeInTheDocument();
      break;
  }

  // 4. Firing alarm banner count & presence invariant
  const firing = oracle.firingAlarms;
  const alarmBanner = document.getElementById('active-alarm-banner');
  if (firing.length > 0) {
    if (!alarmBanner) {
      throw new Error(`Expected #active-alarm-banner to be mounted for ${firing.length} firing alarm(s)`);
    }
    expect(alarmBanner).toHaveAttribute('role', 'alert');
    for (const alarm of firing) {
      expect(alarmBanner).toHaveTextContent(alarm.alarm_id);
    }
    const opsTrigger = screen.getByTestId('ops-nav-toggle');
    expect(opsTrigger).toHaveTextContent(String(firing.length));
  } else {
    expect(alarmBanner).toBeNull();
  }

  // 5. Sandboxes tab badge count invariant
  const forkTab = screen.getByRole('tab', { name: 'Sandboxes' });
  if (oracle.forks.length > 0) {
    expect(forkTab).toHaveTextContent(String(oracle.forks.length));
  } else {
    expect(forkTab.textContent?.trim()).toBe('Sandboxes');
  }

  // 6. JourneyContextBar back-trail invariant
  const prev =
    oracle.navHistory.length > 0 ? oracle.navHistory[oracle.navHistory.length - 1] : null;
  if (prev || oracle.journeyReason) {
    const bar = screen.getByTestId('journey-context-bar');
    if (prev) {
      expect(bar).toHaveTextContent(`← Back to ${prev.label}`);
    }
    if (oracle.journeyReason) {
      expect(screen.getByTestId('journey-reason')).toHaveTextContent(oracle.journeyReason);
    }
  } else {
    expect(screen.queryByTestId('journey-context-bar')).toBeNull();
  }
}

async function executeConsoleActionSequence(actions: readonly ConsoleAction[]): Promise<string | null> {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();

  const backendState = createInitialConsoleSnapshot();
  const oracle = new ConsoleUiOracle(backendState);
  const uncaughtErrors: unknown[] = [];
  const onError = (ev: ErrorEvent) => uncaughtErrors.push(ev.error ?? ev.message);
  const onRejection = (ev: PromiseRejectionEvent) => uncaughtErrors.push(ev.reason);
  window.addEventListener('error', onError);
  window.addEventListener('unhandledrejection', onRejection);

  const overrides: Record<string, { status: number; body: unknown } | undefined> = {};
  MbtMockEventSource.instances = [];
  vi.stubGlobal('EventSource', MbtMockEventSource as unknown as typeof EventSource);

  const emitSse = (eventType: string) => {
    const payload = JSON.stringify({ event_type: eventType });
    for (const es of MbtMockEventSource.instances) {
      es.emit('makefast', payload);
    }
  };

  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      const method = init?.method ?? 'GET';
      const parsedBody = typeof init?.body === 'string' ? JSON.parse(init.body) : null;

      const override = overrides[`${method} ${url}`];
      if (override) {
        return new Response(JSON.stringify(override.body), {
          status: override.status,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (url === '/api/extended-snapshot' && method === 'GET') {
        return new Response(JSON.stringify(backendState), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (url.startsWith('/api/v1/labels')) {
        return new Response(
          JSON.stringify({ status: 'success', data: ['__name__', 'service', 'route', 'status'] }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }

      if (url.startsWith('/api/v1/query_range')) {
        return new Response(
          JSON.stringify({
            status: 'success',
            data: {
              resultType: 'matrix',
              result: [
                {
                  metric: { service: 'payments-api' },
                  values: [
                    [1733620000, '3.8'],
                    [1733620060, '3.5'],
                  ],
                },
              ],
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }

      if (url.startsWith('/api/v1/query?')) {
        return new Response(
          JSON.stringify({
            status: 'success',
            data: {
              resultType: 'vector',
              result: [{ metric: { service: 'payments-api' }, value: [1733620060, '3.5'] }],
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }

      if (url === '/api/actions/ack-alarm' && method === 'POST') {
        const req = parsedBody as { alarm_id: string; actor: string };
        const alarm = backendState.active_alarms.find((a) => a.alarm_id === req.alarm_id);
        if (!alarm) {
          return new Response(JSON.stringify({ error: 'alarm not found' }), { status: 404 });
        }
        alarm.state = 'acknowledged';
        alarm.acknowledged_by = req.actor;
        alarm.acknowledged_at_utc = '2026-12-10T10:08:00Z';
        return new Response(JSON.stringify({ acknowledged: true, alarm }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (url === '/api/actions/destroy-fork' && method === 'POST') {
        const req = parsedBody as { fork_id: string };
        backendState.snapshot.active_forks = backendState.snapshot.active_forks.filter(
          (f) => f.fork_id !== req.fork_id
        );
        return new Response(JSON.stringify({ fork_id: req.fork_id, removed: true }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }

      if (url === '/api/actions/approve-pr' && method === 'POST') {
        const req = parsedBody as {
          repo: string;
          pr_number: number;
          commit_sha: string;
          actor: string;
          approved: boolean;
        };
        const entry: SignedChangeLogEntry = {
          entry_id: `chg-mbt-${req.pr_number}-${backendState.changelog.length + 1}`,
          created_at_utc: '2026-12-10T10:12:00Z',
          repo: req.repo,
          pr_number: req.pr_number,
          commit_sha: req.commit_sha,
          what_changed: req.approved
            ? `Approved PR #${req.pr_number}`
            : `Rejected PR #${req.pr_number}`,
          why_changed: 'MBT operator decision',
          checks_ran: ['console-approval'],
          ai_council_passed: req.approved,
          approved_by: req.actor,
          approval_source: 'console',
          gate_action: req.approved ? 'auto_merge_allowed' : 'blocked_failed_checks',
          receipt_id: null,
          payload_sha256: 'aa'.repeat(32),
          key_id: 'a1b2c3d4',
          signature_hex: 'bb'.repeat(64),
        };
        backendState.changelog = [entry, ...backendState.changelog];
        const approval: ConsolePrApproval = {
          repo: req.repo,
          pr_number: req.pr_number,
          commit_sha: req.commit_sha,
          actor_handle: req.actor,
          approved: req.approved,
          source: 'console',
          recorded_at_utc: '2026-12-10T10:12:00Z',
        };
        backendState.pr_approvals = [approval, ...(backendState.pr_approvals ?? [])];
        return new Response(
          JSON.stringify({ recorded: true, ...req, detail: { total_recorded_approvals: 1 } }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }

      return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
    })
  );

  try {
    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('payments-core')).toBeInTheDocument();
      expect(screen.getByTestId('verdict-hero')).toBeInTheDocument();
    });
    assertDomMatchesOracle(oracle, uncaughtErrors);

    for (let stepIdx = 0; stepIdx < actions.length; stepIdx += 1) {
      const action = actions[stepIdx];

      switch (action.kind) {
        case 'select_primary_tab': {
          fireEvent.click(screen.getByRole('tab', { name: tabLabel(action.tab) }));
          oracle.selectTab(action.tab);
          break;
        }

        case 'select_ops_tab': {
          fireEvent.click(screen.getByTestId('ops-nav-toggle'));
          fireEvent.click(screen.getByRole('tab', { name: tabLabel(action.tab) }));
          oracle.selectTab(action.tab);
          break;
        }

        case 'palette_jump_tab': {
          if (action.viaShortcut) {
            fireEvent.keyDown(window, { key: 'k', ctrlKey: true });
          } else {
            fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
          }
          const dialog = screen.getByRole('dialog', { name: 'Command Palette' });
          const input = within(dialog).getByLabelText('Jump to view or action');
          const label = tabLabel(action.tab);
          fireEvent.change(input, { target: { value: label } });
          const option = within(dialog)
            .getAllByRole('option')
            .find((el) => el.textContent?.includes('Navigation') && el.textContent?.includes(label));
          if (!option) {
            throw new Error(`Command Palette missing Navigation option for "${label}"`);
          }
          fireEvent.click(option);
          oracle.selectTab(action.tab);
          break;
        }

        case 'palette_escape': {
          fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
          expect(screen.getByRole('dialog', { name: 'Command Palette' })).toBeInTheDocument();
          fireEvent.keyDown(window, { key: 'Escape' });
          expect(screen.queryByRole('dialog', { name: 'Command Palette' })).toBeNull();
          break;
        }

        case 'banner_jump': {
          const firstFiring = oracle.firingAlarms[0];
          if (!firstFiring) break;
          const banner = document.getElementById('active-alarm-banner');
          if (!banner) throw new Error('Expected #active-alarm-banner for banner_jump');
          if (action.target === 'alarms') {
            fireEvent.click(within(banner).getAllByRole('button', { name: 'Open Alarms →' })[0]);
            oracle.navigateWithIntent(
              'alarms',
              `Investigating firing alarm ${firstFiring.alarm_id} (${firstFiring.service})`
            );
          } else {
            fireEvent.click(
              within(banner).getAllByRole('button', { name: 'Query in PromQL →' })[0]
            );
            oracle.navigateWithIntent(
              'observability',
              `PromQL triage for firing alarm ${firstFiring.alarm_id} (${firstFiring.service})`
            );
            await waitFor(() => {
              expect(screen.getByLabelText('PromQL Expression')).toBeInTheDocument();
            });
          }
          break;
        }

        case 'go_back': {
          if (oracle.navHistory.length === 0) break;
          const prev = oracle.navHistory[oracle.navHistory.length - 1];
          fireEvent.click(screen.getByRole('button', { name: `← Back to ${prev.label}` }));
          oracle.goBack();
          break;
        }

        case 'dismiss_context': {
          if (oracle.navHistory.length === 0 && !oracle.journeyReason) break;
          fireEvent.click(screen.getByRole('button', { name: 'Clear journey context' }));
          oracle.dismissContext();
          break;
        }

        case 'ack_alarm': {
          const targetAlarm = oracle.firingAlarms[0];
          if (!targetAlarm) break;
          const banner = document.getElementById('active-alarm-banner');
          if (!banner) throw new Error('Expected #active-alarm-banner for ack_alarm');
          if (action.injectStatus !== 200) {
            overrides['POST /api/actions/ack-alarm'] = {
              status: action.injectStatus,
              body: { error: `injected ack ${action.injectStatus}` },
            };
          }
          fireEvent.click(within(banner).getAllByRole('button', { name: 'Acknowledge' })[0]);
          if (action.injectStatus === 200) {
            targetAlarm.state = 'acknowledged';
            await waitFor(() => {
              expect(screen.getByTestId('console-status')).toHaveTextContent(
                `Acknowledged alarm ${targetAlarm.alarm_id}`
              );
            });
          } else {
            await waitFor(() => {
              expect(screen.getByTestId('console-status')).toHaveTextContent(
                `Acknowledge error: injected ack ${action.injectStatus}`
              );
            });
            delete overrides['POST /api/actions/ack-alarm'];
          }
          break;
        }

        case 'approve_pr': {
          fireEvent.click(screen.getByRole('tab', { name: 'Review Queue' }));
          oracle.selectTab('approvals');
          fireEvent.click(screen.getByTestId(`project-pr-card-${action.prNumber}`));

          if (action.injectStatus !== 200) {
            overrides['POST /api/actions/approve-pr'] = {
              status: action.injectStatus,
              body: { error: `injected approve ${action.injectStatus}` },
            };
          }
          const btnName = action.approved
            ? `Approve PR #${action.prNumber}`
            : `Reject PR #${action.prNumber}`;
          fireEvent.click(screen.getByRole('button', { name: btnName }));

          if (action.injectStatus === 200) {
            await waitFor(() => {
              expect(screen.getByTestId('approval-next-steps')).toHaveTextContent(
                `Submitted ${action.approved ? 'Approval' : 'Rejection'} for acme/payments#${action.prNumber}`
              );
            });
            expect(screen.queryByTestId('approval-submit-error')).toBeNull();
          } else {
            await waitFor(() => {
              expect(screen.getByTestId('approval-submit-error')).toHaveTextContent(
                `injected approve ${action.injectStatus}`
              );
            });
            expect(screen.queryByTestId('approval-next-steps')).toBeNull();
            delete overrides['POST /api/actions/approve-pr'];
          }
          break;
        }

        case 'destroy_fork': {
          const targetFork = oracle.forks[0];
          if (!targetFork) break;
          fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
          oracle.selectTab('forks');
          if (action.injectStatus !== 200) {
            overrides['POST /api/actions/destroy-fork'] = {
              status: action.injectStatus,
              body: { error: `injected destroy ${action.injectStatus}` },
            };
          }
          const rows = screen.getAllByRole('row');
          const forkRow = rows.find((r) => r.textContent?.includes(targetFork.fork_id));
          if (!forkRow) {
            throw new Error(`Fork row for ${targetFork.fork_id} not found`);
          }
          fireEvent.click(within(forkRow).getByRole('button', { name: 'Destroy Fork' }));
          fireEvent.click(within(forkRow).getByRole('button', { name: 'Confirm Destroy' }));

          if (action.injectStatus === 200) {
            oracle.forks = oracle.forks.filter((f) => f.fork_id !== targetFork.fork_id);
            await waitFor(() => {
              expect(screen.getByTestId('console-status')).toHaveTextContent(
                `Destroyed fork ${targetFork.fork_id}`
              );
            });
          } else {
            await waitFor(() => {
              expect(screen.getByTestId('console-status')).toHaveTextContent(
                `Destroy fork error: injected destroy ${action.injectStatus}`
              );
            });
            delete overrides['POST /api/actions/destroy-fork'];
          }
          break;
        }

        case 'sse_mutation': {
          if (action.mutation === 'add_alarm') {
            const id = `alm-mbt-${oracle.nextAlarmSeq}`;
            oracle.nextAlarmSeq += 1;
            const newAlarm = makeAlarm(id, 'payments-api', 'firing', 'high');
            backendState.active_alarms = [...backendState.active_alarms, newAlarm];
            oracle.alarms = [...oracle.alarms, structuredClone(newAlarm)];
            await act(async () => {
              emitSse('alarm.firing');
            });
            await waitFor(() => {
              expect(document.getElementById('active-alarm-banner')).toHaveTextContent(id);
            });
          } else if (action.mutation === 'resolve_all_alarms') {
            backendState.active_alarms = [];
            oracle.alarms = [];
            await act(async () => {
              emitSse('alarm.resolved');
            });
            await waitFor(() => {
              expect(document.getElementById('active-alarm-banner')).toBeNull();
            });
          } else if (action.mutation === 'add_fork') {
            const id = `fork-pr-${oracle.nextForkSeq}`;
            oracle.nextForkSeq += 1;
            const newFork = makeForkHandle(id, { port: 15500 + oracle.nextForkSeq });
            backendState.snapshot.active_forks = [...backendState.snapshot.active_forks, newFork];
            oracle.forks = [...oracle.forks, structuredClone(newFork)];
            await act(async () => {
              emitSse('fork.created');
            });
            await waitFor(() => {
              expect(screen.getByRole('tab', { name: 'Sandboxes' })).toHaveTextContent(
                String(oracle.forks.length)
              );
            });
          }
          break;
        }

        case 'sync_error_and_recover': {
          overrides['GET /api/extended-snapshot'] = {
            status: action.status,
            body: { error: `transient sync ${action.status}` },
          };
          fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
          await waitFor(() => {
            expect(screen.getByTestId('console-status')).toHaveTextContent(
              `Sync error: transient sync ${action.status}`
            );
          });
          // Recovery
          delete overrides['GET /api/extended-snapshot'];
          fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
          await waitFor(() => {
            expect(screen.getByTestId('console-status')).toHaveTextContent('Synced payments-core');
          });
          break;
        }
      }

      assertDomMatchesOracle(oracle, uncaughtErrors);
    }

    return null;
  } catch (err) {
    return err instanceof Error ? err.message : String(err);
  } finally {
    window.removeEventListener('error', onError);
    window.removeEventListener('unhandledrejection', onRejection);
    cleanup();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
}

describe('MBT Framework Self-Test: Deterministic Shrinker', () => {
  it('shrinks a 16-step failing sequence down to its exact 2-step minimal counterexample', async () => {
    const seq = [
      'noop-1',
      'noop-2',
      'trigger-A',
      'noop-3',
      'noop-4',
      'noop-5',
      'noop-6',
      'trigger-B',
      'noop-7',
      'noop-8',
      'noop-9',
      'noop-10',
      'noop-11',
      'noop-12',
      'noop-13',
      'noop-14',
    ];
    const shrunk = await shrinkSequence(seq, async (candidate) => {
      const idxA = candidate.indexOf('trigger-A');
      const idxB = candidate.indexOf('trigger-B');
      if (idxA !== -1 && idxB > idxA) {
        return 'planted bug triggered';
      }
      return null;
    });
    expect(shrunk.minimal).toEqual(['trigger-A', 'trigger-B']);
    expect(shrunk.error).toBe('planted bug triggered');
  });
});

describe('Suite 1: Console Navigation, Back-Trail, Command Palette & Live Action State Machine MBT', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  const SEEDS = [101, 202, 303, 404, 505, 606, 707, 808];

  for (const seed of SEEDS) {
    it(`maintains full DOM/oracle parity across 16 seeded actions (seed=${seed})`, async () => {
      const actions = generateConsoleActionSequence(seed, 16);
      await runStatefulMbt({
        seed,
        actions,
        execute: executeConsoleActionSequence,
      });
    }, 15_000);
  }
});

// =============================================================================
// SUITE 2: Navigation & PromQL Escaping Reference-Model MBT (navigation.ts)
// =============================================================================

/**
 * Independent PromQL double-quoted string literal lexer oracle.
 * Parses `"..."` from index 0, verifying valid escape sequences, zero raw CR/LF,
 * and exact consumption of the entire literal.
 */
function lexPromqlDoubleQuotedStringOracle(literal: string): {
  ok: boolean;
  unescaped: string;
  error?: string;
} {
  if (literal.length < 2 || literal[0] !== '"') {
    return { ok: false, unescaped: '', error: 'missing opening quote' };
  }
  let out = '';
  let i = 1;
  while (i < literal.length) {
    const ch = literal[i];
    if (ch === '\n' || ch === '\r') {
      return { ok: false, unescaped: '', error: `raw newline/CR at index ${i}` };
    }
    if (ch === '"') {
      if (i !== literal.length - 1) {
        return {
          ok: false,
          unescaped: '',
          error: `premature closing quote at index ${i} (len=${literal.length})`,
        };
      }
      return { ok: true, unescaped: out };
    }
    if (ch === '\\') {
      if (i + 1 >= literal.length) {
        return { ok: false, unescaped: '', error: 'dangling backslash at end of string' };
      }
      const next = literal[i + 1];
      if (next === '\\') out += '\\';
      else if (next === '"') out += '"';
      else if (next === 'n') out += '\n';
      else if (next === 'r') out += '\r';
      else if (next === 't') out += '\t';
      else return { ok: false, unescaped: '', error: `unexpected escape \\${next}` };
      i += 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return { ok: false, unescaped: '', error: 'unterminated string literal' };
}

/**
 * Independent PromQL label matcher insertion oracle using a quote-aware tokenizer.
 */
function insertPromqlLabelMatcherOracle(query: string, labelName: string): string {
  const clean = labelName.replace(/[^a-zA-Z0-9_]/g, '').replace(/^[0-9]+/, '');
  if (!clean) return query;
  const trimmed = query.trim();
  if (!trimmed) return `{${clean}=~".+"}`;

  // Scan for first unquoted `{` and matching unquoted `}`
  let inQuote: '"' | "'" | '`' | null = null;
  let open = -1;
  let close = -1;
  for (let i = 0; i < trimmed.length; i += 1) {
    const c = trimmed[i];
    if (inQuote) {
      if (inQuote !== '`' && c === '\\') {
        i += 1;
        continue;
      }
      if (c === inQuote) inQuote = null;
      continue;
    }
    if (c === '"' || c === "'" || c === '`') {
      inQuote = c;
    } else if (c === '{' && open === -1) {
      open = i;
    } else if (c === '}' && open !== -1) {
      close = i;
      break;
    }
  }

  if (open !== -1 && close !== -1) {
    const inside = trimmed.slice(open + 1, close).trim();
    // Tokenize top-level matchers separated by unquoted commas
    const parts: string[] = [];
    let cur = '';
    let q: '"' | "'" | '`' | null = null;
    for (let i = 0; i < inside.length; i += 1) {
      const c = inside[i];
      if (q) {
        cur += c;
        if (q !== '`' && c === '\\' && i + 1 < inside.length) {
          cur += inside[i + 1];
          i += 1;
          continue;
        }
        if (c === q) q = null;
        continue;
      }
      if (c === '"' || c === "'" || c === '`') {
        q = c;
        cur += c;
      } else if (c === ',') {
        if (cur.trim()) parts.push(cur.trim());
        cur = '';
      } else {
        cur += c;
      }
    }
    if (cur.trim()) parts.push(cur.trim());

    for (const part of parts) {
      const m = part.match(/^([a-zA-Z_][a-zA-Z0-9_]*)\s*(=~|!=|!~|=)/);
      if (m && m[1] === clean) {
        return trimmed;
      }
    }

    const stripped = inside.replace(/,\s*$/, '');
    const nextInside = stripped ? `${stripped},${clean}=~".+"` : `${clean}=~".+"`;
    return `${trimmed.slice(0, open + 1)}${nextInside}${trimmed.slice(close)}`;
  }

  if (/^[a-zA-Z_:][a-zA-Z0-9_:]*$/.test(trimmed)) {
    return `${trimmed}{${clean}=~".+"}`;
  }
  if (new RegExp(`^sum\\s+by\\s*\\(\\s*${clean}\\s*\\)\\s*\\(`).test(trimmed)) {
    return trimmed;
  }
  return `sum by (${clean}) (${trimmed})`;
}

describe('Suite 2: Navigation & PromQL Escaping Reference-Model MBT', () => {
  it('escapePromqlLabelValue satisfies PromQL double-quoted string grammar across 250 seeded adversarial inputs', () => {
    const rng = new SeededRng(0x50a1b2c3);
    const alphabet =
      'abcXYZ0123/_-.:{}[]()*+?"\\\n\r\t éñü日本語🚀';

    for (let i = 0; i < 250; i += 1) {
      const raw =
        i === 0
          ? ''
          : i === 1
            ? 'a\\b"c\nd\r\ne\rf{g}'
            : rng.string(alphabet, 0, 48);

      const escaped = escapePromqlLabelValue(raw);
      const lexed = lexPromqlDoubleQuotedStringOracle(`"${escaped}"`);
      expect(lexed.ok, `seed-case=${i} raw=${JSON.stringify(raw)} escaped=${JSON.stringify(escaped)} err=${lexed.error}`).toBe(true);

      // Expected round-trip value (CRLF normalized to LF per contract)
      const normalizedRaw = raw.replace(/\r\n/g, '\n');
      expect(lexed.unescaped).toBe(normalizedRaw);
      expect(escaped).not.toMatch(/[\r\n]/);
    }
  });

  it('insertPromqlLabelMatcher matches quote-aware PromQL grammar oracle and is idempotent across 250 seeded cases', () => {
    const rng = new SeededRng(0x77c0ffee);
    const metrics = ['http_requests_total', 'app:latency_ms', 'grpc_server_handled_total', 'up'];
    const labels = ['service', 'route', 'status', 'region', 'env_tier', '123bad', '!!', 'pod_name'];
    const ops = ['=', '!=', '=~', '!~'] as const;
    const rawValues = [
      'payments-api',
      '/v1/users/{id}/orders/{order_id}',
      'a,route="fake",b',
      'quoted\\"val\\\\end',
      '5..',
      'eu-central-1',
    ];

    for (let i = 0; i < 250; i += 1) {
      const shape = rng.int(0, 6);
      let query = '';
      if (shape === 0) {
        query = rng.bool(0.5) ? '' : '   ';
      } else if (shape === 1) {
        query = rng.pick(metrics);
      } else if (shape === 2) {
        query = `${rng.pick(metrics)}{}`;
      } else if (shape === 3 || shape === 4) {
        const matcherCount = rng.int(1, 3);
        const matchers: string[] = [];
        for (let m = 0; m < matcherCount; m += 1) {
          const l = rng.pick(['service', 'route', 'status', 'region']);
          const op = rng.pick(ops);
          const v = escapePromqlLabelValue(rng.pick(rawValues));
          matchers.push(`${l}${op}"${v}"`);
        }
        const trailingComma = rng.bool(0.25) ? ',' : '';
        const selector = `${rng.pick(metrics)}{${matchers.join(',')}${trailingComma}}`;
        query = shape === 3 ? selector : `sum(rate(${selector}[5m]))`;
      } else if (shape === 5) {
        query = `100 * (${rng.pick(metrics)} + 1)`;
      } else {
        query = `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{route="/items/{item_id}"}[5m])))`;
      }

      const labelToInsert = rng.pick(labels);
      const actual = insertPromqlLabelMatcher(query, labelToInsert);
      const expected = insertPromqlLabelMatcherOracle(query, labelToInsert);
      expect(
        actual,
        `case=${i} query=${JSON.stringify(query)} label=${JSON.stringify(labelToInsert)}`
      ).toBe(expected);

      // Idempotency invariant: inserting the same label twice must be a fixed point
      const twice = insertPromqlLabelMatcher(actual, labelToInsert);
      expect(twice, `idempotency failed on case=${i} query=${JSON.stringify(query)}`).toBe(actual);
    }
  });

  it('PromQL query builders, PR extraction, and profile sorting uphold invariants across 250 seeded cases', () => {
    const rng = new SeededRng(0x99887766);
    const svcAlphabet = 'abc012_-/"\\{}\n\r ';

    for (let i = 0; i < 250; i += 1) {
      const svc = rng.string(svcAlphabet, 0, 20);
      const route = rng.string('/abc/{id}"\\\n', 0, 20);
      const queries = [
        buildServiceErrorRatePromql(svc, '5m'),
        buildServiceP99Promql(svc, '15m'),
        buildServiceRpsPromql(svc, '1m'),
        buildEdgeCachePromql(svc),
        buildRouteP99Promql(svc, route, '5m'),
      ];

      for (const q of queries) {
        expect(q).not.toMatch(/[\r\n]/);
        // Extract all double-quoted literals and verify each is a valid PromQL string literal
        let idx = 0;
        while (idx < q.length) {
          if (q[idx] === '"') {
            let end = idx + 1;
            while (end < q.length) {
              if (q[end] === '\\') {
                end += 2;
                continue;
              }
              if (q[end] === '"') break;
              end += 1;
            }
            expect(end).toBeLessThan(q.length);
            const lit = q.slice(idx, end + 1);
            expect(lexPromqlDoubleQuotedStringOracle(lit).ok).toBe(true);
            idx = end + 1;
          } else {
            idx += 1;
          }
        }
      }

      // PR number extraction oracle
      const prNum = rng.int(1, 99999);
      const sep = rng.pick(['-', '_', '']);
      const prefix = rng.pick(['', 'fork-', 'acme_']);
      const suffix = rng.pick(['', '-v2', '_run']);
      expect(extractPrNumberFromForkId(`${prefix}pr${sep}${prNum}${suffix}`)).toBe(prNum);
      expect(extractPrNumberFromForkId(`fork-pr-0`)).toBeNull();
      expect(extractPrNumberFromForkId(`snapshot-main-${prNum}`)).toBeNull();
    }

    // sortProfilesNewestFirst ordering invariant
    const timestamps = [
      '2026-12-01T00:00:00Z',
      '2026-12-05T12:30:00Z',
      '2026-12-10T08:15:00Z',
      '2026-12-03T23:59:59Z',
    ];
    const unsorted = timestamps.map((ts, idx) =>
      makeFeatureProfile(`p-${idx}`, 'svc', `feat-${idx}`, { createdAtUtc: ts })
    );
    const sorted = sortProfilesNewestFirst(unsorted);
    for (let i = 1; i < sorted.length; i += 1) {
      expect(sorted[i - 1].created_at_utc.localeCompare(sorted[i].created_at_utc)).toBeGreaterThanOrEqual(0);
    }
  });
});

// =============================================================================
// SUITE 3: PR Lineage & Formatter Invariants MBT (prLineage.ts & formatters.tsx)
// =============================================================================

function assertNoForbiddenNumericTokens(value: string, context: string): void {
  expect(value, `${context}: leaked NaN`).not.toContain('NaN');
  expect(value, `${context}: leaked undefined`).not.toContain('undefined');
  expect(value, `${context}: leaked Infinity`).not.toContain('Infinity');
  expect(value, `${context}: leaked ∞`).not.toContain('∞');
}

function assertLineageContextClean(ctx: GraphLineageContext, label: string): void {
  assertNoForbiddenNumericTokens(ctx.pr, `${label}.pr`);
  assertNoForbiddenNumericTokens(ctx.environment, `${label}.environment`);
  assertNoForbiddenNumericTokens(ctx.fork, `${label}.fork`);
  assertNoForbiddenNumericTokens(ctx.database, `${label}.database`);
  expect(ctx.pr.trim().length).toBeGreaterThan(0);
  expect(ctx.environment.trim().length).toBeGreaterThan(0);
  expect(ctx.fork.trim().length).toBeGreaterThan(0);
  expect(ctx.database.trim().length).toBeGreaterThan(0);
}

describe('Suite 3: PR Lineage & Formatter Invariants MBT', () => {
  it('all formatters uphold honest em-dash & zero NaN/undefined/Infinity invariants across 250+ seeded cases', () => {
    const rng = new SeededRng(0xfeedface);
    const nonFiniteInputs: number[] = [
      Number.NaN,
      Number.POSITIVE_INFINITY,
      Number.NEGATIVE_INFINITY,
      undefined as unknown as number,
    ];

    // Honest em-dash invariant for all non-finite inputs
    for (const bad of nonFiniteInputs) {
      expect(formatBytes(bad)).toBe('—');
      expect(formatDurationMs(bad)).toBe('—');
      expect(formatDeltaMs(bad)).toBe('—');
      expect(formatDeltaPct(bad)).toBe('—');
      expect(formatRps(bad)).toBe('—');
      expect(formatNumber(bad)).toBe('—');
    }

    // Honest em-dash for negative non-delta physical metrics (bytes, duration, RPS)
    for (const neg of [-0.1, -1, -1024, -60_000]) {
      expect(formatBytes(neg)).toBe('—');
      expect(formatDurationMs(neg)).toBe('—');
      expect(formatRps(neg)).toBe('—');
    }

    // Zero normalization (-0 must never produce "-0.0")
    expect(formatBytes(-0)).toBe('0 B');
    expect(formatDurationMs(-0)).toBe('0.0ms');
    expect(formatDeltaMs(-0)).toBe('0.0ms');
    expect(formatDeltaPct(-0)).toBe('0.0%');
    expect(formatRps(-0)).toBe('0.0 req/s');
    expect(formatNumber(-0)).toBe('0');

    // 250 seeded finite cases across orders of magnitude
    for (let i = 0; i < 250; i += 1) {
      const exp = rng.int(-3, 11);
      const mantissa = rng.next() * 9.99;
      const magnitude = mantissa * Math.pow(10, exp);
      const signed = rng.bool(0.5) ? magnitude : -magnitude;

      const bOut = formatBytes(magnitude);
      const dOut = formatDurationMs(magnitude);
      const dmOut = formatDeltaMs(signed);
      const dpOut = formatDeltaPct(signed);
      const rOut = formatRps(magnitude);
      const nOut = formatNumber(signed);

      for (const [name, out] of [
        ['formatBytes', bOut],
        ['formatDurationMs', dOut],
        ['formatDeltaMs', dmOut],
        ['formatDeltaPct', dpOut],
        ['formatRps', rOut],
        ['formatNumber', nOut],
      ] as const) {
        assertNoForbiddenNumericTokens(out, `${name}(case=${i})`);
      }

      // Unit threshold oracle checks
      if (magnitude < 1024) expect(bOut.endsWith(' B')).toBe(true);
      else if (magnitude < 1024 ** 2) expect(bOut.endsWith(' KiB')).toBe(true);
      else if (magnitude < 1024 ** 3) expect(bOut.endsWith(' MiB')).toBe(true);
      else expect(bOut.endsWith(' GiB')).toBe(true);

      if (magnitude >= 60_000) expect(dOut).toMatch(/^\d+m \d+\.\ds$/);
      else if (magnitude >= 1000) expect(dOut.endsWith('s')).toBe(true);
      else expect(dOut.endsWith('ms')).toBe(true);

      if (signed > 0) {
        expect(dmOut.startsWith('+')).toBe(true);
        expect(dpOut.startsWith('+')).toBe(true);
      } else if (signed < 0) {
        expect(dmOut.startsWith('-')).toBe(true);
        expect(dpOut.startsWith('-')).toBe(true);
      }
      expect(dmOut).not.toContain('+-');
      expect(dpOut).not.toContain('+-');
    }

    // Enum formatters & badge tones
    expect(formatBackend('apfs_clone')).toBe('ApfsClone');
    expect(formatBackend('custom_fs')).toBe('custom_fs');
    expect(formatReproStatus('fix_proven')).toBe('FixProven');
    expect(formatAlertSource('open_telemetry')).toBe('OpenTelemetry');
    expect(riskTone('low')).toBe('ok');
    expect(riskTone('medium')).toBe('warn');
    expect(riskTone('critical')).toBe('err');
    expect(gateActionTone('auto_merge_allowed')).toBe('ok');
    expect(gateActionTone('blocked_failed_checks')).toBe('err');
    expect(verdictDisplay('ship_ready')).toEqual({ label: 'Ship Ready', tone: 'ok' });
    expect(verdictDisplay('blocked_regression')).toEqual({
      label: 'Blocked Regression',
      tone: 'err',
    });
  });

  it('PR lineage joins, ordering, completeness, and clean formatting match reference oracle across 250 seeded topologies', () => {
    const rng = new SeededRng(0x13579bdf);
    const backends: StorageBackendKind[] = [
      'apfs_clone',
      'btrfs',
      'zfs',
      'xfs_reflink',
      'hardlink_copy',
    ];
    const verdicts = ['ship_ready', 'blocked_regression', 'review_perf'];

    for (let tc = 0; tc < 250; tc += 1) {
      const runCount = rng.int(0, 5);
      const forkCount = rng.int(0, 5);
      const profileCount = rng.int(0, 5);

      const prPool = [101, 202, 303, 404, 505];
      const runs: ProofRunSummary[] = [];
      for (let r = 0; r < runCount; r += 1) {
        const prNum = rng.bool(0.75) ? prPool[r % prPool.length] : null;
        const sha = `${(tc * 17 + r + 1).toString(16).padStart(8, 'a')}00112233`;
        const rcpt = rng.bool(0.5) ? `rcpt-${tc}-${r}` : null;
        // Occasionally inject NaN / Infinity p99 delta to verify resilience
        const p99Delta = rng.bool(0.1)
          ? Number.NaN
          : rng.bool(0.1)
            ? Number.POSITIVE_INFINITY
            : rng.bool(0.8)
              ? (rng.next() - 0.5) * 40
              : null;
        runs.push(
          makeProofRun(
            `run-${tc}-${r}`,
            `acme/svc-${r % 3}`,
            prNum,
            sha,
            rng.bool(0.6),
            rcpt,
            p99Delta,
            rng.bool(0.5) ? rng.int(0, 200) : null
          )
        );
      }

      const forks: ForkHandle[] = [];
      for (let f = 0; f < forkCount; f += 1) {
        const attachPr = rng.bool(0.65);
        const prNum = prPool[f % prPool.length];
        const forkId = attachPr ? `fork-svc-${f % 3}-pr-${prNum}-${f}` : `fork-dev-${tc}-${f}`;
        forks.push(
          makeForkHandle(forkId, {
            port: rng.bool(0.7) ? 15432 + f : null,
            sealed: rng.bool(0.8),
            backend: rng.pick(backends),
            durationMs: rng.int(1, 45),
            physicalBytes: rng.bool(0.05) ? Number.NaN : rng.int(0, 50_000_000),
            logicalBytes: rng.int(1024, 2_000_000_000),
            fieldsMasked: rng.bool(0.6) ? rng.int(0, 64) : null,
          })
        );
      }

      const profiles: FeatureComparisonProfile[] = [];
      for (let p = 0; p < profileCount; p += 1) {
        const linkedRun = runs.length > 0 && rng.bool(0.5) ? runs[p % runs.length] : null;
        const linkByReceipt = linkedRun?.receipt_id && rng.bool(0.6);
        const linkBySha = linkedRun && !linkByReceipt && rng.bool(0.6);
        profiles.push(
          makeFeatureProfile(
            `prof-${tc}-${p}`,
            `svc-${p % 3}`,
            `Feature-${p}`,
            {
              receiptId: linkByReceipt ? linkedRun!.receipt_id : null,
              candidateRef: linkBySha
                ? `feat/pr@${linkedRun!.candidate_commit.slice(0, 8)}`
                : `feat/solo-${p}@beef${p}000`,
              p99Ms: rng.bool(0.08) ? Number.NaN : rng.next() * 250,
              p99DeltaPct: rng.bool(0.08) ? Number.POSITIVE_INFINITY : (rng.next() - 0.5) * 80,
              sqlTotal: rng.int(0, 5000),
              sqlDelta: rng.int(-500, 500),
              verdict: rng.pick(verdicts),
              forkLatencyMs: rng.bool(0.5) ? rng.int(5, 25) : null,
            }
          )
        );
      }

      const snapshot: ConsoleExtendedSnapshot = {
        ...createInitialConsoleSnapshot(),
        snapshot: {
          ...createInitialConsoleSnapshot().snapshot,
          active_forks: forks,
          recent_runs: runs,
        },
        feature_profiles: profiles,
        aws_live: rng.bool(0.5) ? createInitialConsoleSnapshot().aws_live : null,
        aws_emulator: rng.bool(0.5) ? createInitialConsoleSnapshot().aws_emulator : null,
      };

      const rows = buildPrTestMatrixRows(snapshot);

      // Independent PrLineageOracle: compute exact expected row keys & ordering
      const oracleUsedProfiles = new Set<string>();
      const oracleUsedForks = new Set<string>();
      const expectedKeys: string[] = [];

      for (const run of runs) {
        const mp = findMatchingProfileForRun(profiles, run);
        const mf = findMatchingForkForRun(forks, run);
        if (mp) oracleUsedProfiles.add(mp.profile_id);
        if (mf) oracleUsedForks.add(mf.fork_id);
        expectedKeys.push(`run-${run.run_id}`);
      }
      for (const prof of profiles) {
        if (oracleUsedProfiles.has(prof.profile_id)) continue;
        const appSlug = prof.app_name.toLowerCase();
        const mf =
          forks.find((f) => f.fork_id.toLowerCase().includes(appSlug)) ??
          (forks.length === 1 ? forks[0] : null);
        if (mf) oracleUsedForks.add(mf.fork_id);
        expectedKeys.push(`prof-${prof.profile_id}`);
      }
      for (const fork of forks) {
        if (oracleUsedForks.has(fork.fork_id)) continue;
        expectedKeys.push(`fork-${fork.fork_id}`);
      }

      // 1. Exact key sequence & ordering parity
      expect(rows.map((r) => r.key)).toEqual(expectedKeys);
      // 2. All keys unique
      expect(new Set(rows.map((r) => r.key)).size).toBe(rows.length);
      // 3. Zero dropped entities: every run, profile, and fork is represented
      for (const run of runs) {
        expect(rows.some((r) => r.runId === run.run_id)).toBe(true);
      }
      for (const prof of profiles) {
        expect(rows.some((r) => r.profileId === prof.profile_id)).toBe(true);
      }
      for (const fork of forks) {
        expect(rows.some((r) => r.forkId === fork.fork_id)).toBe(true);
      }

      // 4. Zero NaN / undefined / Infinity in any matrix row string field
      for (const row of rows) {
        for (const field of [
          row.prBadge,
          row.repoLabel,
          row.branchDiff,
          row.environmentBadge,
          row.environmentDetail,
          row.forkBadge,
          row.forkDetail,
          row.databaseBadge,
          row.databaseDetail,
          row.verdictLabel,
          row.metricsSummary,
        ]) {
          assertNoForbiddenNumericTokens(field, `matrixRow(${row.key})`);
        }
      }

      // 5. All graph lineage builders produce clean, non-empty 4-pillar contexts
      assertLineageContextClean(buildFleetGraphLineage(snapshot), `fleet(${tc})`);
      assertLineageContextClean(
        buildForksGraphLineage(forks, forks[0] ?? null, runs, snapshot.aws_live, snapshot.aws_emulator),
        `forks(${tc})`
      );
      assertLineageContextClean(
        buildRunsGraphLineage(runs, runs[0] ?? null, forks, profiles, snapshot.aws_live, snapshot.aws_emulator),
        `runs(${tc})`
      );
      assertLineageContextClean(
        buildAwsGraphLineage(snapshot.aws_live, snapshot.aws_emulator, profiles[0] ?? null, forks, runs),
        `aws(${tc})`
      );
      assertLineageContextClean(
        buildPromqlGraphLineage('svc-0', profiles, forks, runs, snapshot.aws_live),
        `promql(${tc})`
      );
      const incidents: IncidentReport[] = snapshot.snapshot.recent_incidents;
      assertLineageContextClean(
        buildIncidentsGraphLineage(incidents, incidents[0] ?? null, forks, snapshot.active_alarms),
        `incidents(${tc})`
      );
      if (profiles[0]) {
        assertLineageContextClean(
          buildProfileGraphLineage(profiles[0], {
            runs,
            forks,
            awsLive: snapshot.aws_live,
            awsEmulator: snapshot.aws_emulator,
          }),
          `profile(${tc})`
        );
      }
    }

    // Portfolio lineage resilience under non-finite fork_latency_ms
    const dist = (v: number) => ({
      count: 1,
      min: v,
      p50: v,
      mean: v,
      p95: v,
      max: v,
      std_dev: 0,
      sum: v,
    });
    const portfolioCtx = buildPortfolioGraphLineage({
      app_name: 'payments-api',
      total_features: 2,
      verified_receipts_count: 2,
      ship_ready_count: 2,
      review_perf_count: 0,
      blocked_regression_count: 0,
      ship_ready_pct: 100,
      review_perf_pct: 0,
      blocked_regression_pct: 0,
      total_requests_measured: 4000,
      total_errors_observed: 0,
      aggregate_error_rate_pct: 0,
      total_endpoints_added: 0,
      total_endpoints_changed: 1,
      total_endpoints_regressed: 0,
      p50_delta_ms: dist(-1),
      p95_delta_ms: dist(-2),
      p99_delta_ms: dist(-3),
      p99_delta_pct: dist(-10),
      rps_delta_pct: dist(10),
      candidate_p50_ms: dist(5),
      candidate_p95_ms: dist(10),
      candidate_p99_ms: dist(15),
      candidate_rps: dist(1000),
      candidate_rss_mb: dist(180),
      peak_rss_delta_mb: dist(-5),
      build_duration_ms: dist(1000),
      build_duration_delta_ms: dist(0),
      fork_latency_ms: dist(Number.POSITIVE_INFINITY),
      tiers: [],
      endpoints: [],
      features: [],
      precision_verified: true,
      invariants_checked: 10,
    });
    assertLineageContextClean(portfolioCtx, 'portfolio(non-finite)');
  });
});
