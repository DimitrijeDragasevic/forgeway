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

export type FeatureLabSection = 'tests' | 'latency' | 'build' | 'endpoints' | 'sizing';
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
      prNumber?: number;
      repo?: string;
      focusRunId?: string;
      focusSessionId?: string;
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
  reason?: string | null;
}

export interface ConsoleNavigator {
  navigate: (intent: ConsoleJourneyIntent) => void;
  consumeIntent: (seq: number) => void;
  openReceipt: (receiptId: string, sourceLabel?: string) => void;
  copyText: (text: string, label: string) => void;
  goBack: () => void;
}

export function tabLabel(tab: ConsoleTabId): string {
  switch (tab) {
    case 'profiles':
      return 'Pull Requests';
    case 'runs':
      return 'Replay Traces';
    case 'forks':
      return 'Sandboxes';
    case 'approvals':
      return 'Review Queue';
    case 'aws':
      return 'Cloud & Emulator';
    case 'alarms':
      return 'SLO Alarms';
    case 'observability':
      return 'PromQL Metrics';
    case 'overview':
      return 'Fleet Overview';
  }
}

export function escapePromqlLabelValue(raw: string): string {
  return raw
    .replace(/\\/g, '\\\\')
    .replace(/"/g, '\\"')
    .replace(/\r?\n/g, '\\n')
    .replace(/\r/g, '\\r');
}

export function sortProfilesNewestFirst(
  profiles: FeatureComparisonProfile[] | undefined
): FeatureComparisonProfile[] {
  if (!Array.isArray(profiles) || profiles.length === 0) return [];
  return [...profiles].sort((a, b) =>
    b.created_at_utc.localeCompare(a.created_at_utc)
  );
}

export function extractPrNumberFromForkId(forkId: string): number | null {
  const match = forkId.match(/(?:^|[-_])pr[-_]?(\d+)(?:$|[-_])/i);
  if (!match) return null;
  const parsed = Number.parseInt(match[1], 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

export function buildServiceErrorRatePromql(service: string, windowRange = '5m'): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  return `100 * sum(rate(http_requests_total{service="${safeSvc}",status=~"5.."}[${windowRange}])) / clamp_min(sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}])), 1e-9)`;
}

export function buildServiceP99Promql(service: string, windowRange = '5m'): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  return `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="${safeSvc}"}[${windowRange}]))) * 1000`;
}

export function buildServiceRpsPromql(service: string, windowRange = '5m'): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  return `sum(rate(http_requests_total{service="${safeSvc}"}[${windowRange}]))`;
}

export function buildEdgeCachePromql(service: string): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  return `aws_cloudfront_cache_hit_ratio{service="${safeSvc}"}`;
}

export function buildRouteP99Promql(
  service: string,
  route: string,
  windowRange = '5m'
): string {
  const safeSvc = escapePromqlLabelValue(service.trim() || 'service');
  const safeRoute = escapePromqlLabelValue(route.trim() || '/');
  return `histogram_quantile(0.99, sum by (le) (rate(http_request_duration_seconds_bucket{service="${safeSvc}",route="${safeRoute}"}[${windowRange}]))) * 1000`;
}

function findFirstUnquotedSelectorSpan(query: string): { openIdx: number; closeIdx: number } | null {
  let quote: '"' | "'" | '`' | null = null;
  let openIdx = -1;
  for (let i = 0; i < query.length; i += 1) {
    const ch = query[i];
    if (quote !== null) {
      if (quote !== '`' && ch === '\\') {
        i += 1;
        continue;
      }
      if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'" || ch === '`') {
      quote = ch;
      continue;
    }
    if (ch === '{' && openIdx === -1) {
      openIdx = i;
    } else if (ch === '}' && openIdx !== -1) {
      return { openIdx, closeIdx: i };
    }
  }
  return null;
}

function selectorHasLabelMatcher(inside: string, labelName: string): boolean {
  let i = 0;
  while (i < inside.length) {
    while (i < inside.length && /[\s,]/.test(inside[i])) {
      i += 1;
    }
    if (i >= inside.length) break;
    const start = i;
    while (i < inside.length && /[a-zA-Z0-9_]/.test(inside[i])) {
      i += 1;
    }
    const name = inside.slice(start, i);
    while (i < inside.length && /\s/.test(inside[i])) {
      i += 1;
    }
    const op2 = inside.slice(i, i + 2);
    const hasOp = op2 === '=~' || op2 === '!=' || op2 === '!~' || inside[i] === '=';
    if (hasOp && name === labelName) {
      return true;
    }
    if (op2 === '=~' || op2 === '!=' || op2 === '!~') {
      i += 2;
    } else if (inside[i] === '=') {
      i += 1;
    }
    while (i < inside.length && /\s/.test(inside[i])) {
      i += 1;
    }
    // Skip quoted matcher value so commas/labels inside string values are ignored.
    const q = inside[i];
    if (q === '"' || q === "'" || q === '`') {
      i += 1;
      while (i < inside.length) {
        if (q !== '`' && inside[i] === '\\') {
          i += 2;
          continue;
        }
        if (inside[i] === q) {
          i += 1;
          break;
        }
        i += 1;
      }
    } else {
      while (i < inside.length && inside[i] !== ',') {
        i += 1;
      }
    }
  }
  return false;
}

export function insertPromqlLabelMatcher(query: string, labelName: string): string {
  const cleanLabel = labelName.replace(/[^a-zA-Z0-9_]/g, '').replace(/^[0-9]+/, '');
  if (!cleanLabel) return query;
  const trimmed = query.trim();
  if (!trimmed) {
    return `{${cleanLabel}=~".+"}`;
  }
  // Insert safely inside the first unquoted metric selector braces `{...}` if present.
  const span = findFirstUnquotedSelectorSpan(trimmed);
  if (span !== null) {
    const inside = trimmed.slice(span.openIdx + 1, span.closeIdx).trim();
    if (selectorHasLabelMatcher(inside, cleanLabel)) {
      return trimmed;
    }
    const normalizedInside = inside.replace(/,\s*$/, '');
    const nextInside = normalizedInside
      ? `${normalizedInside},${cleanLabel}=~".+"`
      : `${cleanLabel}=~".+"`;
    return `${trimmed.slice(0, span.openIdx + 1)}${nextInside}${trimmed.slice(span.closeIdx)}`;
  }
  // Bare metric identifier without braces -> attach selector cleanly.
  if (/^[a-zA-Z_:][a-zA-Z0-9_:]*$/.test(trimmed)) {
    return `${trimmed}{${cleanLabel}=~".+"}`;
  }
  // Avoid double-wrapping if already aggregated by this exact label.
  const alreadyWrapped = new RegExp(`^sum\\s+by\\s*\\(\\s*${cleanLabel}\\s*\\)\\s*\\(`);
  if (alreadyWrapped.test(trimmed)) {
    return trimmed;
  }
  // Safe fallback: wrap in sum by (label) aggregation.
  return `sum by (${cleanLabel}) (${trimmed})`;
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

export function findMatchingRunForProfile(
  runs: ProofRunSummary[],
  profile: FeatureComparisonProfile
): ProofRunSummary | null {
  // Pass 1: exact receipt_id match
  if (profile.receipt_id) {
    const byReceipt = runs.find((r) => r.receipt_id === profile.receipt_id);
    if (byReceipt) return byReceipt;
  }
  // Pass 2: match candidate commit hash suffix (e.g. feat/branch@deadbeef)
  const atIdx = profile.candidate_ref.lastIndexOf('@');
  const candidateSha = atIdx >= 0 ? profile.candidate_ref.slice(atIdx + 1).trim().toLowerCase() : '';
  if (candidateSha.length >= 6) {
    const bySha = runs.find((r) => r.candidate_commit.toLowerCase().startsWith(candidateSha));
    if (bySha) return bySha;
  }
  return null;
}

export function findMatchingProfileForRun(
  profiles: FeatureComparisonProfile[],
  run: ProofRunSummary
): FeatureComparisonProfile | null {
  if (run.receipt_id) {
    const byReceipt = profiles.find((p) => p.receipt_id === run.receipt_id);
    if (byReceipt) return byReceipt;
  }
  const shortSha = run.candidate_commit.trim().slice(0, 7).toLowerCase();
  if (shortSha.length >= 6) {
    const byRef = profiles.find((p) => p.candidate_ref.toLowerCase().includes(shortSha));
    if (byRef) return byRef;
  }
  const repoSlug = run.repo.split('/').pop()?.toLowerCase() ?? '';
  if (repoSlug.length >= 3) {
    const byApp = profiles.find((p) => p.app_name.toLowerCase() === repoSlug);
    if (byApp) return byApp;
  }
  return null;
}

export function findMatchingForkForRun(
  forks: ForkHandle[],
  run: ProofRunSummary
): ForkHandle | null {
  if (run.pr_number === null) return null;
  const repoSlug = run.repo.split('/').pop()?.toLowerCase() ?? '';
  const exactMatches = forks.filter((f) => extractPrNumberFromForkId(f.fork_id) === run.pr_number);
  if (exactMatches.length === 0) return null;
  if (exactMatches.length === 1) return exactMatches[0];
  return (
    exactMatches.find((f) => repoSlug && f.fork_id.toLowerCase().includes(repoSlug)) ??
    exactMatches[0]
  );
}

export function findMatchingProfileForService(
  profiles: FeatureComparisonProfile[],
  service: string
): FeatureComparisonProfile | null {
  const needle = service.trim().toLowerCase();
  if (needle.length < 2) return null;
  const exact = profiles.find((p) => p.app_name.toLowerCase() === needle);
  if (exact) return exact;
  // Require meaningful length (>= 4) before prefix/suffix matching to avoid generic collisions like "api"
  if (needle.length < 4) return null;
  return (
    profiles.find((p) => {
      const app = p.app_name.toLowerCase();
      return app.length >= 4 && (app.startsWith(needle) || needle.startsWith(app));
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
