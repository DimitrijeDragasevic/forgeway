import type {
  AlarmState,
  ConsoleExtendedSnapshot,
  ConsoleTabId,
  FeatureComparisonProfile,
  ForkHandle,
  IncidentReport,
  ProofRunSummary,
  RiskLevel,
  SignedAuditReceipt,
  SignedChangeLogEntry,
} from './types';

export type FeatureLabSection = 'latency' | 'build' | 'endpoints' | 'cost';
export type EndpointFilterKind =
  | 'all'
  | 'added'
  | 'changed'
  | 'regressed'
  | 'removed'
  | 'identical';

export interface ApprovalPrefill {
  repo: string;
  prNumber: number;
  commitSha: string;
  sourceLabel?: string;
  runId?: string;
}

export type ConsoleJourneyIntent =
  | {
      tab: 'overview';
      highlightSection?: 'jobs' | 'receipts';
      jobStatusFilter?: 'all' | 'succeeded' | 'active' | 'failed';
      reason?: string;
    }
  | {
      tab: 'profiles';
      profileId?: string;
      focusSection?: FeatureLabSection;
      endpointFilter?: EndpointFilterKind;
      tierName?: string;
      reason?: string;
    }
  | {
      tab: 'aws';
      highlightServiceId?: string;
      focusTierName?: string;
      reason?: string;
    }
  | {
      tab: 'alarms';
      stateFilter?: 'all' | AlarmState;
      severityFilter?: 'all' | RiskLevel;
      serviceFilter?: string;
      focusIncidentId?: string;
      focusSection?: 'alarms' | 'incidents';
      reason?: string;
    }
  | {
      tab: 'forks';
      focusForkId?: string;
      reason?: string;
    }
  | {
      tab: 'runs';
      statusFilter?: 'all' | 'pass' | 'regression';
      searchQuery?: string;
      focusRunId?: string;
      reason?: string;
    }
  | {
      tab: 'approvals';
      prefill?: ApprovalPrefill;
      councilFilter?: 'all' | 'pass' | 'block';
      focusEntryId?: string;
      reason?: string;
    }
  | {
      tab: 'observability';
      service?: string;
      promqlQuery?: string;
      unitHint?: string;
      autoRun?: boolean;
      reason?: string;
    };

export type SequencedJourneyIntent = ConsoleJourneyIntent & { seq: number };

export interface JourneyHistoryEntry {
  tab: ConsoleTabId;
  label: string;
  reason?: string;
}

export interface ConsoleNavigator {
  navigate: (intent: ConsoleJourneyIntent) => void;
  openReceipt: (receiptId: string, sourceLabel?: string) => void;
  copyText: (text: string, label: string) => void;
  goBack: () => void;
}

export function tabLabel(tab: ConsoleTabId): string {
  switch (tab) {
    case 'profiles':
      return 'Feature Lab';
    case 'aws':
      return 'AWS Cloud & Edge';
    case 'overview':
      return 'Fleet Overview';
    case 'alarms':
      return 'Alarms & On-Call';
    case 'forks':
      return 'System Forks';
    case 'runs':
      return 'Proof Runs & Replays';
    case 'approvals':
      return 'Approvals & Change Log';
    case 'observability':
      return 'Observability & Dashboards';
  }
}

export function extractPrNumberFromForkId(forkId: string): number | null {
  const match = forkId.match(/(?:^|[-_])pr[-_]?(\d+)(?:$|[-_])/i);
  if (!match) return null;
  const parsed = Number.parseInt(match[1], 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

export function buildServiceErrorRatePromql(service: string, windowRange = '5m'): string {
  const safeSvc = service.trim() || 'service';
  return `100 * sum(rate(http_requests_total{service="${safeSvc}",status=~"5.."}[${windowRange}])) / clamp_min(sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}])), 1e-9)`;
}

export function buildServiceP99Promql(service: string, windowRange = '5m'): string {
  const safeSvc = service.trim() || 'service';
  return `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="${safeSvc}"}[${windowRange}]))) * 1000`;
}

export function buildServiceRpsPromql(service: string, windowRange = '5m'): string {
  const safeSvc = service.trim() || 'service';
  return `sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}]))`;
}

export function buildEdgeCachePromql(service: string): string {
  const safeSvc = service.trim() || 'service';
  return `aws_cloudfront_cache_hit_ratio{service="${safeSvc}"}`;
}

export function findReceiptConnections(
  data: ConsoleExtendedSnapshot,
  receiptId: string
): {
  receipt: SignedAuditReceipt | null;
  run: ProofRunSummary | null;
  profile: FeatureComparisonProfile | null;
  changelogEntry: SignedChangeLogEntry | null;
  incident: IncidentReport | null;
} {
  const receipt =
    data.snapshot.recent_receipts.find((r) => r.receipt_id === receiptId) ?? null;
  const run =
    data.snapshot.recent_runs.find((r) => r.receipt_id === receiptId) ?? null;
  const profile =
    (data.feature_profiles ?? []).find((p) => p.receipt_id === receiptId) ?? null;
  const changelogEntry =
    data.changelog.find((c) => c.receipt_id === receiptId) ?? null;
  const incident =
    data.snapshot.recent_incidents.find((i) => i.receipt_id === receiptId) ?? null;
  return { receipt, run, profile, changelogEntry, incident };
}

export function findMatchingForkForRun(
  forks: ForkHandle[],
  run: ProofRunSummary
): ForkHandle | null {
  if (run.pr_number === null) return null;
  return (
    forks.find((f) => extractPrNumberFromForkId(f.fork_id) === run.pr_number) ?? null
  );
}

export function findMatchingProfileForService(
  profiles: FeatureComparisonProfile[],
  service: string
): FeatureComparisonProfile | null {
  const needle = service.trim().toLowerCase();
  if (!needle) return null;
  return (
    profiles.find((p) => {
      const app = p.app_name.toLowerCase();
      return app === needle || app.includes(needle) || needle.includes(app);
    }) ?? null
  );
}

export function scrollToElementId(id: string): void {
  if (typeof document === 'undefined') return;
  window.setTimeout(() => {
    const el = document.getElementById(id);
    if (el && typeof el.scrollIntoView === 'function') {
      el.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  }, 40);
}
