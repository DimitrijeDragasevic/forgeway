import { Fragment, useEffect, useId, useMemo, useState } from 'react';
import {
  Badge,
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
  formatNumber,
  formatRps,
  verdictDisplay,
  type BadgeTone,
} from '../formatters';
import {
  buildRouteP99Promql,
  findMatchingRunForProfile,
  scrollToElementId,
  type ConsoleNavigator,
  type EndpointFilterKind,
  type SequencedJourneyIntent,
} from '../navigation';
import {
  buildProfileGraphLineage,
  type GraphLineageContext,
} from '../prLineage';
import type {
  AwsEdgeTelemetry,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  EndpointLatencyStats,
  FeatureComparisonProfile,
  FeaturePortfolioAggregate,
  ForkHandle,
  ProofRunSummary,
  SignedChangeLogEntry,
  TrafficTierRecommendation,
} from '../types';
import { BuildProfileChart } from './charts/BuildProfileChart';
import { CiWaterfallChart } from './charts/CiWaterfallChart';
import {
  EndpointLatencyDeltaChart,
  type EndpointComparisonDatum,
} from './charts/EndpointLatencyDeltaChart';
import { LatencyComparisonChart } from './charts/LatencyComparisonChart';
import { FeaturePortfolioView } from './FeaturePortfolioView';
import { GraphContextStrip } from './GraphContextStrip';

type EndpointFilter = EndpointFilterKind;

interface ClassifiedEndpoint {
  key: string;
  endpoint: EndpointLatencyStats;
  baselineEndpoint: EndpointLatencyStats | null;
  candidateEndpoint: EndpointLatencyStats | null;
  category: Exclude<EndpointFilter, 'all'>;
  p99DeltaMs: number | null;
  p99DeltaPct: number | null;
}

export interface MeasureTestCard {
  id: string;
  name: string;
  status: 'pass' | 'warn' | 'fail';
  tested: string;
  why: string;
  benefit: string;
}

export interface FeatureProfileViewProps {
  profiles: FeatureComparisonProfile[];
  featureAggregate?: FeaturePortfolioAggregate | null;
  selectedProfileId?: string | null;
  onSelectProfile?: (profileId: string) => void;
  recentRuns?: ProofRunSummary[];
  changelog?: SignedChangeLogEntry[];
  activeForks?: ForkHandle[];
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'profiles' }> | null;
}

function pickPrimaryStatus(ep: EndpointLatencyStats): number | null {
  if (ep.candidate_status != null) return ep.candidate_status;
  if (ep.baseline_status != null) return ep.baseline_status;
  const entries = Object.entries(ep.status_codes ?? {});
  if (entries.length === 0) return null;
  entries.sort((a, b) => Number(b[1]) - Number(a[1]));
  const parsed = Number.parseInt(entries[0][0], 10);
  return Number.isNaN(parsed) ? null : parsed;
}

function classifyEndpoint(
  cand: EndpointLatencyStats | null,
  base: EndpointLatencyStats | null
): ClassifiedEndpoint {
  if (!cand && base) {
    const key = `${base.method.toUpperCase()} ${base.path}`;
    return {
      key,
      endpoint: base,
      baselineEndpoint: base,
      candidateEndpoint: null,
      category: 'removed',
      p99DeltaMs: null,
      p99DeltaPct: null,
    };
  }

  const active = cand!;
  const key = `${active.method.toUpperCase()} ${active.path}`;
  const baseStatus = active.baseline_status ?? (base ? pickPrimaryStatus(base) : null);
  const candStatus = active.candidate_status ?? pickPrimaryStatus(active);

  const p99DeltaMs = base ? active.p99_ms - base.p99_ms : null;
  const p99DeltaPct =
    base && base.p99_ms > 0.0001 ? ((active.p99_ms - base.p99_ms) / base.p99_ms) * 100 : null;

  const isRemoved =
    baseStatus !== null &&
    baseStatus >= 200 &&
    baseStatus < 400 &&
    candStatus === 404;

  const isAdded =
    !isRemoved &&
    (baseStatus === null ||
      (baseStatus === 404 && candStatus !== null && candStatus >= 200 && candStatus < 400));

  const isRegressed =
    !isRemoved &&
    !isAdded &&
    ((p99DeltaPct !== null && p99DeltaPct > 15 && (p99DeltaMs ?? 0) > 2) ||
      (candStatus !== null && candStatus >= 500 && (baseStatus === null || baseStatus < 500)) ||
      (base !== null && active.errors > base.errors));

  const isChanged =
    !isRemoved &&
    !isAdded &&
    !isRegressed &&
    (Boolean(active.body_changed) ||
      Boolean(active.json_diff_summary) ||
      (baseStatus !== null && candStatus !== null && baseStatus !== candStatus));

  const category: Exclude<EndpointFilter, 'all'> = isRemoved
    ? 'removed'
    : isAdded
      ? 'added'
      : isRegressed
        ? 'regressed'
        : isChanged
          ? 'changed'
          : 'identical';

  return {
    key,
    endpoint: active,
    baselineEndpoint: base,
    candidateEndpoint: active,
    category,
    p99DeltaMs,
    p99DeltaPct,
  };
}

function methodBadgeClass(method: string): string {
  switch (method.toUpperCase()) {
    case 'GET':
      return 'method-badge method-get';
    case 'POST':
      return 'method-badge method-post';
    case 'PUT':
    case 'PATCH':
      return 'method-badge method-put';
    case 'DELETE':
      return 'method-badge method-delete';
    default:
      return 'method-badge';
  }
}

function categoryBadgeTone(cat: Exclude<EndpointFilter, 'all'>): BadgeTone {
  switch (cat) {
    case 'added':
      return 'info';
    case 'changed':
      return 'warn';
    case 'regressed':
    case 'removed':
      return 'err';
    case 'identical':
      return 'ok';
  }
}

function formatRamGib(gib: number): string {
  return Math.abs(gib - Math.round(gib)) < 0.01 ? `${Math.round(gib)}` : gib.toFixed(1);
}

export function buildMeasureTests(
  profile: FeatureComparisonProfile,
  linkedRun: ProofRunSummary | null
): MeasureTestCard[] {
  const cards: MeasureTestCard[] = [];
  const baseWl = profile.baseline_workload;
  const candWl = profile.candidate_workload;
  const d = profile.delta;

  // 1. HTTP Latency & Reliability Benchmark
  if (candWl.total_requests > 0 || baseWl.total_requests > 0) {
    const latFail =
      candWl.total_errors > baseWl.total_errors ||
      (d.p99_delta_pct > 50 && d.p99_delta_ms > 25);
    const latWarn = !latFail && d.p99_delta_pct > 15 && d.p99_delta_ms > 5;
    cards.push({
      id: 'http-latency',
      name: 'HTTP Workload',
      status: latFail ? 'fail' : latWarn ? 'warn' : 'pass',
      tested: `${candWl.endpoints.length} routes · ${formatNumber(candWl.total_requests)} reqs`,
      why: 'Prevents tail-latency & 5xx regressions',
      benefit: `p99 ${formatDurationMs(candWl.p99_ms)} (${formatDeltaPct(d.p99_delta_pct)}) · ${candWl.total_errors} err`,
    });
  }

  // 2. API Response & Status Contract Diff
  if (candWl.endpoints.length > 0) {
    cards.push({
      id: 'api-contract',
      name: 'API Contract Diff',
      status: d.endpoints_regressed > 0 ? 'fail' : d.endpoints_changed > 0 ? 'warn' : 'pass',
      tested: `${candWl.endpoints.length} HTTP endpoints A/B`,
      why: 'Catches breaking status or payload changes',
      benefit: `+${d.endpoints_added} new · ${d.endpoints_changed} changed · ${d.endpoints_regressed} broken`,
    });
  }

  // 3. SQL Query Amplification Guard
  if (candWl.sql_queries_total > 0 || baseWl.sql_queries_total > 0) {
    cards.push({
      id: 'sql-guard',
      name: 'SQL Query Budget',
      status: d.sql_queries_delta > 4 ? 'warn' : 'pass',
      tested: `${baseWl.sql_queries_total} → ${candWl.sql_queries_total} SQL queries`,
      why: 'Detects N+1 query growth early',
      benefit:
        d.sql_queries_delta <= 0
          ? `${d.sql_queries_delta} SQL delta (clean)`
          : `+${d.sql_queries_delta} extra SQL queries`,
    });
  }

  // 4. Build / Compile Benchmark
  if (profile.candidate_build) {
    const cb = profile.candidate_build;
    cards.push({
      id: 'build-speed',
      name: 'Build Benchmark',
      status: !cb.succeeded ? 'fail' : d.build_duration_delta_pct > 25 ? 'warn' : 'pass',
      tested: cb.command.length > 34 ? `${cb.command.slice(0, 33)}…` : cb.command,
      why: 'Keeps compile & deploy cycles fast',
      benefit: `${formatDurationMs(cb.duration_ms)} (${formatDeltaMs(d.build_duration_delta_ms)})`,
    });
  }

  // 5. Memory & Target Sandbox OOM Safety
  if (profile.emulated_target) {
    const et = profile.emulated_target;
    cards.push({
      id: 'sandbox-oom',
      name: `Target Cap (${et.preset_name})`,
      status: et.oom_safe ? 'pass' : 'fail',
      tested: `${et.target_vcpus} vCPU · ${et.target_ram_mb} MB (${et.enforced ? 'cgroup' : 'cap'})`,
      why: 'Proves container fits memory without OOM',
      benefit: `${candWl.peak_rss_mb.toFixed(0)} / ${et.target_ram_mb} MB (${et.memory_utilization_pct.toFixed(0)}%)`,
    });
  } else if (candWl.peak_rss_mb > 0) {
    cards.push({
      id: 'rss-footprint',
      name: 'Memory Footprint',
      status: d.peak_rss_delta_mb > 64 ? 'warn' : 'pass',
      tested: 'Process RSS under live load',
      why: 'Catches memory leaks before deploy',
      benefit: `${candWl.peak_rss_mb.toFixed(1)} MB (${d.peak_rss_delta_mb >= 0 ? '+' : ''}${d.peak_rss_delta_mb.toFixed(1)} MB)`,
    });
  }

  // 6. Browser Visual Determinism (when linked proof run ran browser check)
  if (linkedRun?.browser_diff_pixels != null) {
    const px = linkedRun.browser_diff_pixels;
    cards.push({
      id: 'browser-determinism',
      name: 'Browser Visual Proof',
      status: px === 0 ? 'pass' : 'fail',
      tested: 'DOM + screenshot hash comparison',
      why: 'Prevents unintended UI pixel drift',
      benefit: `${px} px diff`,
    });
  }

  // 7. Explicit CI Verification Steps
  for (const step of profile.ci_steps) {
    const norm = step.status.toLowerCase();
    const status: 'pass' | 'warn' | 'fail' =
      norm === 'failed' ? 'fail' : norm === 'skipped' ? 'warn' : 'pass';
    cards.push({
      id: `ci-${step.name}`,
      name: step.name,
      status,
      tested: step.detail ? step.detail.slice(0, 36) : 'Automated check suite',
      why: 'Verifies code & invariant regressions',
      benefit: `${step.status.toUpperCase()} in ${formatDurationMs(step.duration_ms)}`,
    });
  }

  return cards;
}

export function AwsEdgeTelemetryCard({
  edge,
  sourceLabel,
  lineage,
  navigator,
  onQueryEdgePromql,
  onOpenAwsCloud,
}: {
  edge: AwsEdgeTelemetry;
  sourceLabel?: string;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onQueryEdgePromql?: () => void;
  onOpenAwsCloud?: () => void;
}) {
  const clipId = `edge-cache-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const totalCacheOps = Math.max(0, edge.cache_hits + edge.cache_misses);
  const hitPct =
    totalCacheOps > 0
      ? (edge.cache_hits / totalCacheOps) * 100
      : Math.max(0, Math.min(100, edge.cache_hit_rate_pct));
  const coldMs = edge.cold_start_ms ?? null;
  const warmMs = edge.warm_p50_ms ?? null;

  return (
    <div className="panel-card" data-testid="aws-edge-telemetry-card">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">
            {sourceLabel ? `AWS EDGE • ${sourceLabel.toUpperCase()}` : 'AWS EDGE TELEMETRY'}
          </span>
          <h3 className="panel-card-title">CloudFront Cache &amp; Cold/Warm Latency</h3>
        </div>
        <div className="meta-pills">
          {edge.cloudfront_detected && <Badge label="CloudFront" tone="ok" />}
          {edge.http3_advertised && <Badge label="HTTP/3" tone="info" />}
          {edge.edge_pops.length > 0 && (
            <Badge label={`POPs: ${edge.edge_pops.join(', ')}`} tone="neutral" />
          )}
          {onQueryEdgePromql && (
            <button type="button" className="btn-ghost-sm" onClick={onQueryEdgePromql}>
              PromQL →
            </button>
          )}
          {onOpenAwsCloud && (
            <button type="button" className="btn-ghost-sm" onClick={onOpenAwsCloud}>
              Cloud →
            </button>
          )}
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      <div className="kpi-grid" style={{ marginBottom: 0 }}>
        <div className="card">
          <div className="kpi-label">Cache Hit Ratio</div>
          <div className="kpi-value mono tabular">{`${hitPct.toFixed(1)}%`}</div>
          <svg viewBox="0 0 200 10" style={{ width: '100%', height: 10, marginTop: 6 }}>
            <clipPath id={clipId}>
              <rect x="0" y="0" width="200" height="10" rx="4" />
            </clipPath>
            <g clipPath={`url(#${clipId})`}>
              <rect x="0" y="0" width="200" height="10" className="svg-track-bg" />
              <rect x="0" y="0" width={(hitPct / 100) * 200} height="10" className="svg-bar-ok" />
            </g>
          </svg>
        </div>
        {coldMs !== null && (
          <div className="card">
            <div className="kpi-label">Cold Start</div>
            <div className="kpi-value mono tabular">{formatDurationMs(coldMs)}</div>
          </div>
        )}
        {warmMs !== null && (
          <div className="card">
            <div className="kpi-label">Warm p50</div>
            <div className="kpi-value mono tabular">{formatDurationMs(warmMs)}</div>
          </div>
        )}
        {edge.db_health_latency_ms != null && (
          <div className="card">
            <div className="kpi-label">DB Health</div>
            <div className="kpi-value mono tabular">
              {formatDurationMs(edge.db_health_latency_ms)}
            </div>
          </div>
        )}
      </div>
    </div>
  );
}

export function FeatureProfileView({
  profiles,
  featureAggregate = null,
  selectedProfileId,
  onSelectProfile,
  recentRuns = [],
  changelog = [],
  activeForks = [],
  awsLive = null,
  awsEmulator = null,
  navigator,
  intent,
}: FeatureProfileViewProps) {
  const [internalProfileId, setInternalProfileId] = useState<string | null>(
    profiles[0]?.profile_id ?? null
  );
  const [viewMode, setViewMode] = useState<'single' | 'portfolio'>('single');
  const [endpointFilter, setEndpointFilter] = useState<EndpointFilter>('all');
  const [endpointQuery, setEndpointQuery] = useState('');
  const [expandedEndpoints, setExpandedEndpoints] = useState<Record<string, boolean>>({});
  const [selectedTierName, setSelectedTierName] = useState<string>('');

  const activeProfileId = selectedProfileId ?? internalProfileId ?? profiles[0]?.profile_id ?? null;
  const profile =
    profiles.find((p) => p.profile_id === activeProfileId) ?? profiles[0] ?? null;

  useEffect(() => {
    if (!intent) return;
    if (intent.profileId) {
      setInternalProfileId(intent.profileId);
      onSelectProfile?.(intent.profileId);
      setViewMode('single');
    }
    if (intent.endpointFilter) {
      setEndpointFilter(intent.endpointFilter);
    }
    if (intent.tierName) {
      setSelectedTierName(intent.tierName);
    }
    if (intent.focusSection) {
      const targetEl =
        intent.focusSection === 'endpoints'
          ? 'measure-endpoints-section'
          : intent.focusSection === 'sizing'
            ? 'measure-sizing-section'
            : intent.focusSection === 'build'
              ? 'measure-build-section'
              : intent.focusSection === 'latency'
                ? 'measure-latency-section'
                : 'measure-tests-section';
      scrollToElementId(targetEl);
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator, onSelectProfile]);

  const linkedRun = useMemo(
    () => (profile ? findMatchingRunForProfile(recentRuns, profile) : null),
    [recentRuns, profile]
  );

  const testCards = useMemo(
    () => (profile ? buildMeasureTests(profile, linkedRun) : []),
    [profile, linkedRun]
  );

  const classifiedEndpoints = useMemo<ClassifiedEndpoint[]>(() => {
    if (!profile) return [];
    const baseMap = new Map<string, EndpointLatencyStats>();
    for (const ep of profile.baseline_workload.endpoints) {
      baseMap.set(`${ep.method.toUpperCase()} ${ep.path}`, ep);
    }
    const seen = new Set<string>();
    const out: ClassifiedEndpoint[] = [];

    for (const cand of profile.candidate_workload.endpoints) {
      const key = `${cand.method.toUpperCase()} ${cand.path}`;
      seen.add(key);
      out.push(classifyEndpoint(cand, baseMap.get(key) ?? null));
    }
    for (const base of profile.baseline_workload.endpoints) {
      const key = `${base.method.toUpperCase()} ${base.path}`;
      if (!seen.has(key)) {
        out.push(classifyEndpoint(null, base));
      }
    }
    return out;
  }, [profile]);

  const endpointCounts = useMemo(() => {
    const counts: Record<EndpointFilter, number> = {
      all: classifiedEndpoints.length,
      added: 0,
      changed: 0,
      regressed: 0,
      removed: 0,
      identical: 0,
    };
    for (const item of classifiedEndpoints) {
      counts[item.category] += 1;
    }
    return counts;
  }, [classifiedEndpoints]);

  const visibleEndpoints = useMemo(() => {
    const q = endpointQuery.trim().toLowerCase();
    return classifiedEndpoints.filter((item) => {
      if (endpointFilter !== 'all' && item.category !== endpointFilter) return false;
      if (!q) return true;
      return (
        item.endpoint.path.toLowerCase().includes(q) ||
        item.endpoint.method.toLowerCase().includes(q) ||
        (item.endpoint.json_diff_summary ?? '').toLowerCase().includes(q)
      );
    });
  }, [classifiedEndpoints, endpointFilter, endpointQuery]);

  const endpointChartData = useMemo<EndpointComparisonDatum[]>(
    () =>
      classifiedEndpoints.map((item) => ({
        key: item.key,
        method: item.endpoint.method,
        path: item.endpoint.path,
        baseline: item.baselineEndpoint,
        candidate: item.candidateEndpoint,
        category: item.category,
      })),
    [classifiedEndpoints]
  );

  // Fallback when no FeatureComparisonProfile exists yet: show checks from recentRuns & changelog
  if (!profile) {
    const fallbackChecks = [
      ...recentRuns.map((r) => ({
        id: r.run_id,
        name: r.pr_number ? `${r.repo}#${r.pr_number}` : r.repo,
        status: r.decision.checks_passed ? ('pass' as const) : ('fail' as const),
        tested: `Commit ${r.candidate_commit.slice(0, 10)}`,
        why: 'Tri-Fork differential & release gate proof',
        benefit:
          r.tri_fork_p99_delta_ms != null
            ? `p99 Δ ${r.tri_fork_p99_delta_ms >= 0 ? '+' : ''}${r.tri_fork_p99_delta_ms.toFixed(1)}ms`
            : r.decision.action,
      })),
      ...changelog.flatMap((c) =>
        c.checks_ran.map((chk, idx) => ({
          id: `${c.entry_id}-${idx}`,
          name: chk,
          status: c.ai_council_passed ? ('pass' as const) : ('warn' as const),
          tested: c.pr_number ? `${c.repo}#${c.pr_number}` : c.what_changed,
          why: c.why_changed || 'Prevents regressions',
          benefit: c.gate_action,
        }))
      ),
    ];

    return (
      <section aria-label="Measure" className="view-stack">
        <div className="compact-view-bar">
          <div className="compact-view-title-group">
            <h2 className="compact-view-title">Measure</h2>
            <Badge label={`${fallbackChecks.length} checks`} tone="info" />
          </div>
        </div>

        {fallbackChecks.length === 0 ? (
          <div className="panel-card empty-state-card">
            <div className="empty">No benchmarks or test profiles recorded yet.</div>
            <div className="empty-cli-row">
              <code className="mono">
                {`makefast profile compare --baseline-url ${['http', ':'].join('')}//127.0.0.1:4101 --candidate-url ${['http', ':'].join('')}//127.0.0.1:4102`}
              </code>
            </div>
          </div>
        ) : (
          <div className="measure-tests-grid" data-testid="measure-tests-matrix">
            {fallbackChecks.map((card) => (
              <div key={card.id} className="panel-card measure-test-card">
                <div className="measure-test-head">
                  <span className="strong">{card.name}</span>
                  <Badge
                    label={card.status.toUpperCase()}
                    tone={card.status === 'pass' ? 'ok' : card.status === 'warn' ? 'warn' : 'err'}
                  />
                </div>
                <div className="measure-test-rows">
                  <div className="measure-kv">
                    <span>Tested</span>
                    <strong className="mono">{card.tested}</strong>
                  </div>
                  <div className="measure-kv">
                    <span>Why</span>
                    <strong>{card.why}</strong>
                  </div>
                  <div className="measure-kv">
                    <span>Outcome</span>
                    <strong className="mono tabular">{card.benefit}</strong>
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </section>
    );
  }

  if (viewMode === 'portfolio' && featureAggregate && featureAggregate.total_features > 1) {
    return (
      <section aria-label="Measure Portfolio" className="view-stack">
        <div className="compact-view-bar">
          <div className="compact-view-title-group">
            <h2 className="compact-view-title">Measure</h2>
            <Badge label={`${featureAggregate.total_features} benchmarks`} tone="info" />
          </div>
          <button
            type="button"
            className="btn-ghost-sm"
            data-testid="back-to-single-btn"
            onClick={() => setViewMode('single')}
          >
            ← Single Benchmark
          </button>
        </div>
        <FeaturePortfolioView
          aggregate={featureAggregate}
          navigator={navigator}
          onInspectFeature={(id) => {
            setInternalProfileId(id);
            onSelectProfile?.(id);
            setViewMode('single');
          }}
        />
      </section>
    );
  }

  const verdict = verdictDisplay(profile.delta.verdict);
  const passedTestsCount = testCards.filter((t) => t.status === 'pass').length;
  const lineage = buildProfileGraphLineage(profile, {
    runs: recentRuns,
    forks: activeForks,
    awsLive,
    awsEmulator,
  });
  const edgeTelemetry =
    profile.candidate_workload.aws_edge_metrics ??
    profile.baseline_workload.aws_edge_metrics ??
    awsLive?.edge_telemetry ??
    null;

  return (
    <section aria-label="Measure" className="view-stack">
      {/* Compact Header & Selector Bar */}
      <div className="compact-view-bar" data-testid="verdict-hero">
        <div className="compact-view-title-group">
          <h2 className="compact-view-title">Measure</h2>
          <span data-testid="ship-verdict">
            <Badge label={verdict.label} tone={verdict.tone} />
          </span>
          <Badge
            label={`${passedTestsCount}/${testCards.length} passed`}
            tone={passedTestsCount === testCards.length ? 'ok' : 'warn'}
          />
          <span className="muted-text mono tabular" data-testid="hardware-telemetry-card">
            {`${profile.hardware.cpu_model} · ${profile.hardware.physical_cores}c · ${profile.hardware.total_ram_gib.toFixed(0)} GiB`}
          </span>
          {profile.emulated_target && (
            <span data-testid="emulated-target-banner">
              <Badge
                label={`${profile.emulated_target.preset_name} · ${profile.emulated_target.target_vcpus} vCPU / ${profile.emulated_target.target_ram_mb} MiB · ${profile.emulated_target.enforcement_mode} · ${profile.emulated_target.memory_utilization_pct.toFixed(1)}% (${profile.emulated_target.oom_safe ? 'OOM Safe' : 'Near OOM'})`}
                tone={profile.emulated_target.oom_safe ? 'ok' : 'err'}
              />
            </span>
          )}
        </div>

        <div className="meta-pills">
          {profiles.length > 1 && (
            <select
              aria-label="Select feature profile"
              value={profile.profile_id}
              onChange={(e) => {
                setInternalProfileId(e.target.value);
                onSelectProfile?.(e.target.value);
              }}
            >
              {profiles.map((p) => (
                <option key={p.profile_id} value={p.profile_id}>
                  {`${p.app_name} / ${p.feature_name} (${p.candidate_ref} ← ${p.baseline_ref})`}
                </option>
              ))}
            </select>
          )}
          {featureAggregate && featureAggregate.total_features > 1 && (
            <button
              type="button"
              className="btn-ghost-sm"
              data-testid="back-to-portfolio-btn"
              onClick={() => setViewMode('portfolio')}
            >
              {`All ${featureAggregate.total_features} Benchmarks`}
            </button>
          )}
          {profile.receipt_id && (
            <button
              type="button"
              className="btn-ghost-sm mono"
              disabled={!navigator}
              onClick={() =>
                navigator?.openReceipt(
                  profile.receipt_id!,
                  `${profile.app_name} / ${profile.feature_name}`
                )
              }
            >
              {profile.receipt_verified
                ? `Ed25519 DSSE Verified (${profile.receipt_id})`
                : `Receipt (${profile.receipt_id})`}
            </button>
          )}
          {navigator && (
            <button
              type="button"
              className="btn-accent"
              onClick={() => {
                const prefill =
                  linkedRun && linkedRun.pr_number !== null
                    ? {
                        repo: linkedRun.repo,
                        prNumber: linkedRun.pr_number,
                        commitSha: linkedRun.candidate_commit,
                        sourceLabel: `${profile.app_name} / ${profile.feature_name}`,
                        runId: linkedRun.run_id,
                      }
                    : undefined;
                navigator.navigate({
                  tab: 'approvals',
                  prefill,
                  reason: `Measure ${profile.feature_name} → Approvals`,
                });
              }}
            >
              Approve &amp; Ship PR →
            </button>
          )}
        </div>
      </div>

      {/* Headline Delta Strip (Numbers Only — Zero Paragraphs) */}
      <div className="kpi-grid measure-kpi-strip" data-testid="measure-delta-strip">
        <div className="card">
          <div className="kpi-label">p99 Latency</div>
          <div className="kpi-value mono tabular">
            {formatDurationMs(profile.candidate_workload.p99_ms)}
          </div>
          <div
            className={`mono tabular ${
              profile.delta.p99_delta_ms <= 0 ? 'delta-ok' : 'delta-warn'
            }`}
          >
            {`${formatDeltaMs(profile.delta.p99_delta_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`}
          </div>
        </div>

        <div className="card">
          <div className="kpi-label">Throughput</div>
          <div className="kpi-value mono tabular">
            {formatRps(profile.candidate_workload.throughput_rps)}
          </div>
          <div
            className={`mono tabular ${
              profile.delta.rps_delta_pct >= 0 ? 'delta-ok' : 'delta-warn'
            }`}
          >
            {formatDeltaPct(profile.delta.rps_delta_pct)}
          </div>
        </div>

        <div className="card">
          <div className="kpi-label">Peak Memory</div>
          <div className="kpi-value mono tabular">
            {`${profile.candidate_workload.peak_rss_mb.toFixed(1)} MB`}
          </div>
          <div
            className={`mono tabular ${
              profile.delta.peak_rss_delta_mb <= 0 ? 'delta-ok' : 'delta-warn'
            }`}
          >
            {`${profile.delta.peak_rss_delta_mb >= 0 ? '+' : ''}${profile.delta.peak_rss_delta_mb.toFixed(1)} MB`}
          </div>
        </div>

        <div className="card">
          <div className="kpi-label">Build Time</div>
          <div className="kpi-value mono tabular">
            {profile.candidate_build
              ? formatDurationMs(profile.candidate_build.duration_ms)
              : '—'}
          </div>
          <div className="mono tabular muted-text">
            {profile.candidate_build
              ? formatDeltaMs(profile.delta.build_duration_delta_ms)
              : 'not measured'}
          </div>
        </div>
      </div>

      {/* 1. Concise Test & Proof Breakdown: What Was Tested, Why, Benefit */}
      <div id="measure-tests-section" className="panel-card">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">TESTS &amp; PROOFS EXECUTED</span>
            <h3 className="panel-card-title">
              {`${profile.app_name} / ${profile.feature_name} (${profile.candidate_ref} ← ${profile.baseline_ref})`}
            </h3>
          </div>
          <Badge
            label={`${passedTestsCount} of ${testCards.length} passed`}
            tone={passedTestsCount === testCards.length ? 'ok' : 'warn'}
          />
        </div>

        <div className="measure-tests-grid" data-testid="measure-tests-matrix">
          {testCards.map((card) => (
            <div
              key={card.id}
              className={`measure-test-card measure-test-${card.status}`}
              data-testid={`measure-test-${card.id}`}
            >
              <div className="measure-test-head">
                <span className="strong">{card.name}</span>
                <Badge
                  label={card.status.toUpperCase()}
                  tone={
                    card.status === 'pass'
                      ? 'ok'
                      : card.status === 'warn'
                        ? 'warn'
                        : 'err'
                  }
                />
              </div>
              <div className="measure-test-rows">
                <div className="measure-kv">
                  <span>Tested</span>
                  <strong className="mono">{card.tested}</strong>
                </div>
                <div className="measure-kv">
                  <span>Why</span>
                  <strong>{card.why}</strong>
                </div>
                <div className="measure-kv">
                  <span>Benefit</span>
                  <strong className="mono tabular">{card.benefit}</strong>
                </div>
              </div>
            </div>
          ))}
        </div>
      </div>

      {/* 2. Visual Latency & Endpoint Diffs */}
      <div id="measure-latency-section" className="charts-two-col">
        <LatencyComparisonChart
          baseline={profile.baseline_workload}
          candidate={profile.candidate_workload}
          lineage={lineage}
          navigator={navigator}
        />
        <EndpointLatencyDeltaChart
          endpoints={endpointChartData}
          lineage={lineage}
          navigator={navigator}
          onSelectEndpoint={(key) => {
            setExpandedEndpoints((prev) => ({ ...prev, [key]: true }));
            scrollToElementId('measure-endpoints-section');
          }}
        />
      </div>

      {/* Endpoint Diff Table */}
      {classifiedEndpoints.length > 0 && (
        <div id="measure-endpoints-section" className="panel-card" data-testid="endpoint-diff-explorer">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">API ROUTES</span>
              <h3 className="panel-card-title">Endpoint Diffs</h3>
            </div>
            <div className="meta-pills">
              <div className="filter-pills" role="group" aria-label="Filter endpoints by diff kind">
                {(
                  [
                    { id: 'all', label: 'All' },
                    { id: 'added', label: 'Added' },
                    { id: 'changed', label: 'Changed' },
                    { id: 'regressed', label: 'Regressed' },
                    { id: 'removed', label: 'Removed' },
                    { id: 'identical', label: 'Identical' },
                  ] as const
                ).map((f) => {
                  if (f.id !== 'all' && endpointCounts[f.id] === 0) return null;
                  return (
                    <button
                      key={f.id}
                      type="button"
                      className={`filter-pill ${endpointFilter === f.id ? 'filter-pill-active' : ''}`}
                      aria-pressed={endpointFilter === f.id}
                      onClick={() => setEndpointFilter(f.id)}
                    >
                      <span>{f.label}</span>
                      <span className="pill-count mono tabular">{endpointCounts[f.id]}</span>
                    </button>
                  );
                })}
              </div>
              <input
                type="search"
                className="explorer-search"
                aria-label="Search endpoints"
                placeholder="Filter routes…"
                value={endpointQuery}
                onChange={(e) => setEndpointQuery(e.target.value)}
              />
            </div>
          </div>

          <div className="table-wrap table-wrap-flush">
            <table>
              <thead>
                <tr>
                  <th>Endpoint</th>
                  <th>Diff</th>
                  <th>Status</th>
                  <th>Base p99</th>
                  <th>Cand p99</th>
                  <th>Δ p99</th>
                  <th>Detail</th>
                </tr>
              </thead>
              <tbody>
                {visibleEndpoints.map((item) => {
                  const ep = item.endpoint;
                  const baseStatus =
                    ep.baseline_status ??
                    (item.baselineEndpoint ? pickPrimaryStatus(item.baselineEndpoint) : null);
                  const candStatus =
                    ep.candidate_status ??
                    (item.candidateEndpoint ? pickPrimaryStatus(item.candidateEndpoint) : null);
                  const isExpanded = Boolean(expandedEndpoints[item.key]);
                  const hasDetail = Boolean(ep.json_diff_summary || ep.body_changed);

                  return (
                    <Fragment key={item.key}>
                      <tr className={item.category === 'regressed' ? 'row-regressed' : ''}>
                        <td>
                          <div className="endpoint-cell">
                            <span className={methodBadgeClass(ep.method)}>
                              {ep.method.toUpperCase()}
                            </span>
                            <span className="mono endpoint-path">{ep.path}</span>
                          </div>
                        </td>
                        <td>
                          <Badge
                            label={item.category.toUpperCase()}
                            tone={categoryBadgeTone(item.category)}
                          />
                        </td>
                        <td className="mono tabular">
                          {baseStatus !== null && candStatus !== null && baseStatus !== candStatus
                            ? `${baseStatus} → ${candStatus}`
                            : String(candStatus ?? baseStatus ?? 200)}
                        </td>
                        <td className="mono tabular">
                          {item.baselineEndpoint
                            ? formatDurationMs(item.baselineEndpoint.p99_ms)
                            : '—'}
                        </td>
                        <td className="mono tabular strong">
                          {item.candidateEndpoint
                            ? formatDurationMs(item.candidateEndpoint.p99_ms)
                            : '—'}
                        </td>
                        <td
                          className={`mono tabular ${
                            (item.p99DeltaMs ?? 0) <= 0 ? 'delta-ok' : 'delta-warn'
                          }`}
                        >
                          {item.p99DeltaMs !== null
                            ? `${formatDeltaMs(item.p99DeltaMs)} (${formatDeltaPct(item.p99DeltaPct ?? 0)})`
                            : 'new'}
                        </td>
                        <td>
                          <div className="row-actions-inline">
                            {hasDetail && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                aria-expanded={isExpanded}
                                onClick={() =>
                                  setExpandedEndpoints((prev) => ({
                                    ...prev,
                                    [item.key]: !prev[item.key],
                                  }))
                                }
                              >
                                {isExpanded ? 'Hide' : 'Diff'}
                              </button>
                            )}
                            {navigator && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() =>
                                  navigator.navigate({
                                    tab: 'observability',
                                    service: profile.app_name,
                                    promqlQuery: buildRouteP99Promql(profile.app_name, ep.path),
                                    unitHint: 'ms',
                                    autoRun: true,
                                    reason: `Measure ${ep.method} ${ep.path} → PromQL`,
                                  })
                                }
                              >
                                PromQL
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                      {isExpanded && hasDetail && (
                        <tr className="diff-drawer-row">
                          <td colSpan={7}>
                            <div className="diff-drawer mono">
                              {ep.json_diff_summary ?? 'Response payload body modified'}
                            </div>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}

      {/* 3. Build, CI Steps & Edge Telemetry */}
      {(profile.baseline_build || profile.candidate_build || profile.ci_steps.length > 0) && (
        <div id="measure-build-section" className="charts-two-col">
          {(profile.baseline_build || profile.candidate_build) && (
            <BuildProfileChart
              baselineBuild={profile.baseline_build ?? null}
              candidateBuild={profile.candidate_build ?? null}
              baselinePeakRssMb={profile.baseline_workload.peak_rss_mb}
              candidatePeakRssMb={profile.candidate_workload.peak_rss_mb}
              lineage={lineage}
              navigator={navigator}
            />
          )}
          {profile.ci_steps.length > 0 && (
            <CiWaterfallChart
              steps={profile.ci_steps}
              lineage={lineage}
              navigator={navigator}
            />
          )}
        </div>
      )}

      {edgeTelemetry && (
        <AwsEdgeTelemetryCard
          edge={edgeTelemetry}
          sourceLabel={awsLive?.region}
          lineage={lineage}
          navigator={navigator}
        />
      )}

      {/* 4. Hardware-Normalized Machine Capacity Sizing (Zero Cost / Zero Pricing Clutter) */}
      {profile.recommendations.length > 0 && (
        <div id="measure-sizing-section" className="panel-card" data-testid="machine-sizing-table">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">CAPACITY SIZING</span>
              <h3 className="panel-card-title">Machine &amp; Database Sizing by Traffic Tier</h3>
            </div>
          </div>
          <div className="table-wrap table-wrap-flush">
            <table>
              <thead>
                <tr>
                  <th>Traffic Tier</th>
                  <th>Target RPM</th>
                  <th>Compute Instance</th>
                  <th>Capacity</th>
                  <th>Database</th>
                  <th>CI Runner</th>
                  <th>Proj. p99</th>
                  <th>Headroom</th>
                </tr>
              </thead>
              <tbody>
                {profile.recommendations.map((rec: TrafficTierRecommendation) => {
                  const isFocused = selectedTierName === rec.tier_name;
                  return (
                    <tr
                      key={rec.tier_name}
                      className={isFocused ? 'row-highlighted' : ''}
                      onClick={() => setSelectedTierName(rec.tier_name)}
                    >
                      <td className="strong">{rec.tier_name}</td>
                      <td className="mono tabular">{`${formatNumber(rec.target_rpm)} rpm`}</td>
                      <td className="mono">{`${rec.compute_instance} ×${rec.replicas}`}</td>
                      <td className="mono tabular">
                        {`${rec.compute_vcpus * rec.replicas} vCPU · ${formatRamGib(rec.compute_ram_gib * rec.replicas)} GiB`}
                      </td>
                      <td className="mono">{rec.database_instance}</td>
                      <td className="mono">{`${rec.ci_runner_class} (${rec.projected_ci_build_secs.toFixed(0)}s)`}</td>
                      <td className="mono tabular">{formatDurationMs(rec.projected_p99_ms)}</td>
                      <td>
                        <Badge
                          label={`${rec.headroom_pct.toFixed(0)}%`}
                          tone={rec.headroom_pct >= 25 ? 'ok' : 'warn'}
                        />
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        </div>
      )}
    </section>
  );
}
