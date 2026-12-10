import { Fragment, useEffect, useId, useMemo, useRef, useState } from 'react';
import {
  Badge,
  formatBytes,
  formatDeltaMs,
  formatDeltaPct,
  formatDeltaUsd,
  formatDurationMs,
  formatNumber,
  formatRps,
  formatUsd,
  verdictDisplay,
} from '../formatters';
import {
  buildEdgeCachePromql,
  buildRouteP99Promql,
  findMatchingRunForProfile,
  scrollToElementId,
  type ConsoleNavigator,
  type EndpointFilterKind,
  type FeatureLabSection,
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
  TrafficTierRecommendation,
} from '../types';
import { AwsVsVercelTierChart } from './charts/AwsVsVercelTierChart';
import { BuildProfileChart } from './charts/BuildProfileChart';
import { CiWaterfallChart } from './charts/CiWaterfallChart';
import { CostBreakdownBar, HeadroomGauge } from './charts/CostBreakdownBar';
import {
  EndpointLatencyDeltaChart,
  type EndpointComparisonDatum,
} from './charts/EndpointLatencyDeltaChart';
import { LatencyComparisonChart } from './charts/LatencyComparisonChart';
import { FeaturePortfolioView } from './FeaturePortfolioView';
import { GraphContextStrip } from './GraphContextStrip';
import { HoloDepthPod, type ConsoleDepthLevel } from './HoloDepthPod';
import { ThreeFlowMap } from './three/ThreeFlowMap';
import { ThreeNexusCore } from './three/ThreeNexusCore';
import { ThreeSankeyFlow } from './three/ThreeSankeyFlow';
import { TriForkProofGraph } from './TriForkGraph';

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

interface FeatureProfileViewProps {
  profiles: FeatureComparisonProfile[];
  featureAggregate?: FeaturePortfolioAggregate | null;
  selectedProfileId?: string | null;
  onSelectProfile?: (profileId: string) => void;
  recentRuns?: ProofRunSummary[];
  activeForks?: ForkHandle[];
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'profiles' }> | null;
  depthLevel?: ConsoleDepthLevel;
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

function categoryBadgeTone(cat: Exclude<EndpointFilter, 'all'>) {
  switch (cat) {
    case 'added':
      return 'info' as const;
    case 'changed':
      return 'warn' as const;
    case 'regressed':
    case 'removed':
      return 'err' as const;
    case 'identical':
      return 'ok' as const;
  }
}

function pickDefaultTier(recs: TrafficTierRecommendation[]): string {
  const prod = recs.find((r) => r.tier_name.toLowerCase().includes('production'));
  return prod?.tier_name ?? recs[0]?.tier_name ?? '';
}

function formatRamGib(gib: number): string {
  return Math.abs(gib - Math.round(gib)) < 0.01 ? `${Math.round(gib)}` : gib.toFixed(1);
}

function resolveVercelComparison(tier: TrafficTierRecommendation | null | undefined): {
  vercelUsd: number;
  savingsUsd: number;
  savingsPct: number;
} | null {
  if (!tier) return null;
  const vercelUsd = Number(tier.vercel_equivalent_monthly_usd ?? 0);
  if (!Number.isFinite(vercelUsd) || vercelUsd <= 0) return null;
  const savingsUsd =
    tier.aws_savings_vs_vercel_usd != null && Number.isFinite(tier.aws_savings_vs_vercel_usd)
      ? tier.aws_savings_vs_vercel_usd
      : Math.max(0, vercelUsd - tier.monthly_total_usd);
  const savingsPct =
    tier.aws_savings_vs_vercel_pct != null && Number.isFinite(tier.aws_savings_vs_vercel_pct)
      ? tier.aws_savings_vs_vercel_pct
      : vercelUsd > 0
        ? (savingsUsd / vercelUsd) * 100
        : 0;
  return { vercelUsd, savingsUsd, savingsPct };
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
  const maxColdWarm = Math.max(1, coldMs ?? 0, warmMs ?? 0);

  return (
    <div className="panel-card edge-telemetry-card" data-testid="aws-edge-telemetry-card">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">LIVE AWS CLOUDFRONT &amp; EDGE TELEMETRY</span>
          <h3 className="panel-card-title">
            {sourceLabel ? `Edge Delivery & Cold-Start Profile (${sourceLabel})` : 'Edge Delivery & Cold-Start Profile'}
          </h3>
          <p className="panel-card-subtitle">
            Real CloudFront POP distribution, HTTP/3 negotiation, edge cache ratio, Lambda cold vs. warm latency, and deep DB health
          </p>
        </div>
        <div className="meta-pills">
          <Badge
            label={edge.cloudfront_detected ? 'CloudFront Edge Active' : 'Direct Origin'}
            tone={edge.cloudfront_detected ? 'ok' : 'neutral'}
          />
          <Badge
            label={edge.http3_advertised ? 'HTTP/3 (QUIC)' : 'HTTP/2'}
            tone={edge.http3_advertised ? 'info' : 'neutral'}
          />
          {edge.runtime_platform && (
            <Badge
              label={`${edge.runtime_platform}${edge.runtime_region ? ` • ${edge.runtime_region}` : ''}`}
              tone="neutral"
            />
          )}
          {onQueryEdgePromql && (
            <button type="button" className="btn-ghost-sm" onClick={onQueryEdgePromql}>
              Query Edge in PromQL →
            </button>
          )}
          {onOpenAwsCloud && (
            <button type="button" className="btn-ghost-sm" onClick={onOpenAwsCloud}>
              AWS Cloud Stack →
            </button>
          )}
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      <div className="edge-telemetry-grid">
        <div className="edge-metric-panel">
          <div className="hw-bar-head">
            <span className="hw-label">CloudFront Cache Hit / Miss Ratio</span>
            <span className="hw-metric mono tabular">
              {`${hitPct.toFixed(1)}% hit (${formatNumber(edge.cache_hits)} hit / ${formatNumber(edge.cache_misses)} miss)`}
            </span>
          </div>
          <svg
            viewBox="0 0 360 22"
            className="edge-bar-svg"
            role="img"
            aria-label={`Edge cache hit rate ${hitPct.toFixed(1)} percent`}
          >
            <clipPath id={clipId}>
              <rect x="0" y="3" width="360" height="16" rx="5" />
            </clipPath>
            <g clipPath={`url(#${clipId})`}>
              <rect x="0" y="3" width={(hitPct / 100) * 360} height="16" className="svg-bar-ok">
                <title>{`Cache Hits: ${edge.cache_hits} (${hitPct.toFixed(1)}%)`}</title>
              </rect>
              <rect
                x={(hitPct / 100) * 360}
                y="3"
                width={Math.max(0, 360 - (hitPct / 100) * 360)}
                height="16"
                className="svg-bar-baseline"
              >
                <title>{`Cache Misses: ${edge.cache_misses}`}</title>
              </rect>
            </g>
          </svg>
          <div className="edge-pops-row">
            <span className="hw-label">Observed Edge POPs:</span>
            {edge.edge_pops.length > 0 ? (
              <div className="meta-pills">
                {edge.edge_pops.map((pop) => (
                  <Badge key={pop} label={pop} tone="info" />
                ))}
              </div>
            ) : (
              <span className="mono muted-text">None reported</span>
            )}
          </div>
        </div>

        <div className="edge-metric-panel">
          <div className="hw-bar-head">
            <span className="hw-label">Cold-Start vs. Warm p50 Latency</span>
            <span className="hw-metric mono tabular">
              {coldMs != null && warmMs != null
                ? `${formatDurationMs(coldMs)} cold → ${formatDurationMs(warmMs)} warm`
                : coldMs != null
                  ? `Cold ${formatDurationMs(coldMs)}`
                  : warmMs != null
                    ? `Warm ${formatDurationMs(warmMs)}`
                    : '—'}
            </span>
          </div>
          <svg
            viewBox="0 0 360 54"
            className="edge-coldwarm-svg"
            role="img"
            aria-label="Lambda cold start versus warm p50 latency comparison"
          >
            <text x="0" y="16" className="svg-axis-label">Cold</text>
            <rect x="42" y="6" width="232" height="12" rx="4" className="svg-track-bg" />
            <rect
              x="42"
              y="6"
              width={coldMs != null ? Math.max(4, (coldMs / maxColdWarm) * 232) : 0}
              height="12"
              rx="4"
              className="svg-bar-warn"
            >
              <title>{coldMs != null ? `Cold Start: ${formatDurationMs(coldMs)}` : 'No cold start sample'}</title>
            </rect>
            <text x="358" y="16" textAnchor="end" className="svg-bar-value tabular">
              {coldMs != null ? formatDurationMs(coldMs) : '—'}
            </text>

            <text x="0" y="42" className="svg-axis-label">Warm</text>
            <rect x="42" y="32" width="232" height="12" rx="4" className="svg-track-bg" />
            <rect
              x="42"
              y="32"
              width={warmMs != null ? Math.max(4, (warmMs / maxColdWarm) * 232) : 0}
              height="12"
              rx="4"
              className="svg-bar-ok"
            >
              <title>{warmMs != null ? `Warm p50: ${formatDurationMs(warmMs)}` : 'No warm p50 sample'}</title>
            </rect>
            <text x="358" y="42" textAnchor="end" className="svg-bar-value-strong tabular">
              {warmMs != null ? formatDurationMs(warmMs) : '—'}
            </text>
          </svg>
        </div>

        <div className="edge-metric-panel edge-db-panel">
          <div className="hw-label">/api/health?deep=1 DB Latency</div>
          <div className="edge-db-value mono tabular">
            {edge.db_health_latency_ms != null
              ? formatDurationMs(edge.db_health_latency_ms)
              : '—'}
          </div>
          <div className="hw-secondary mono">
            {edge.db_health_latency_ms != null
              ? edge.db_health_latency_ms < 50
                ? 'Healthy RDS / Postgres round-trip'
                : 'Elevated DB round-trip latency'
              : 'Deep health probe not recorded'}
          </div>
        </div>
      </div>
    </div>
  );
}

const COMPARE_CLI_CMD =
  'makefast profile compare --app payments-api --feature checkout-v2 --baseline main --candidate feat/checkout-v2';

export function FeatureProfileView({
  profiles,
  featureAggregate = null,
  selectedProfileId,
  onSelectProfile,
  recentRuns = [],
  activeForks = [],
  awsLive = null,
  awsEmulator = null,
  navigator,
  intent,
  depthLevel = 1,
}: FeatureProfileViewProps) {
  const sortedProfiles = useMemo(() => {
    return [...profiles].sort((a, b) =>
      b.created_at_utc.localeCompare(a.created_at_utc)
    );
  }, [profiles]);

  const hasPortfolio = Boolean(featureAggregate && featureAggregate.total_features >= 2);
  const [viewMode, setViewMode] = useState<'portfolio' | 'single'>('single');
  const userToggledModeRef = useRef(false);

  const [internalProfileId, setInternalProfileId] = useState<string>(
    sortedProfiles[0]?.profile_id ?? ''
  );
  const [endpointFilter, setEndpointFilter] = useState<EndpointFilter>('all');
  const [endpointQuery, setEndpointQuery] = useState('');
  const [expandedEndpoints, setExpandedEndpoints] = useState<Record<string, boolean>>({});
  const [selectedEndpointKey, setSelectedEndpointKey] = useState<string | null>(null);
  const [selectedTierName, setSelectedTierName] = useState<string>('');
  const [forcedPod, setForcedPod] = useState<FeatureLabSection | 'topology' | null>(null);

  const activeProfileId =
    selectedProfileId && sortedProfiles.some((p) => p.profile_id === selectedProfileId)
      ? selectedProfileId
      : sortedProfiles.some((p) => p.profile_id === internalProfileId)
        ? internalProfileId
        : sortedProfiles[0]?.profile_id ?? '';

  const activeProfile = useMemo(
    () => sortedProfiles.find((p) => p.profile_id === activeProfileId) ?? null,
    [sortedProfiles, activeProfileId]
  );

  const prevProfileIdRef = useRef<string | null>(null);
  const activeProfileKey = activeProfile?.profile_id ?? null;

  useEffect(() => {
    if (!activeProfile) return;
    setSelectedTierName((prev) => {
      if (prev && activeProfile.recommendations.some((r) => r.tier_name === prev)) {
        return prev;
      }
      return pickDefaultTier(activeProfile.recommendations);
    });
    if (prevProfileIdRef.current !== activeProfile.profile_id) {
      prevProfileIdRef.current = activeProfile.profile_id;
      setExpandedEndpoints({});
      setSelectedEndpointKey(null);
    }
  }, [activeProfile, activeProfileKey]);

  const jumpToTopologyPod = () => {
    setForcedPod('topology');
    scrollToElementId('feature-lab-topology');
  };

  const jumpToSection = (section: FeatureLabSection, nextEndpointFilter?: EndpointFilter) => {
    setForcedPod(section);
    if (nextEndpointFilter) {
      setEndpointFilter(nextEndpointFilter);
    }
    const idMap: Record<FeatureLabSection, string> = {
      latency: 'feature-lab-latency',
      build: 'feature-lab-build',
      endpoints: 'feature-lab-endpoints',
      cost: 'feature-lab-cost',
    };
    scrollToElementId(idMap[section]);
  };

  useEffect(() => {
    if (!hasPortfolio && viewMode === 'portfolio') {
      setViewMode('single');
    }
  }, [hasPortfolio, viewMode]);

  useEffect(() => {
    if (!intent) return;
    if (intent.profileId || intent.focusSection) {
      userToggledModeRef.current = true;
      setViewMode('single');
    }
    if (intent.profileId) {
      setInternalProfileId(intent.profileId);
    }
    if (intent.endpointFilter) {
      setEndpointFilter(intent.endpointFilter);
    }
    if (intent.tierName) {
      setSelectedTierName(intent.tierName);
    }
    if (intent.focusSection) {
      jumpToSection(intent.focusSection, intent.endpointFilter);
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

  const handleInspectFeatureFromPortfolio = (profileId: string) => {
    userToggledModeRef.current = true;
    setInternalProfileId(profileId);
    onSelectProfile?.(profileId);
    setViewMode('single');
  };

  const handleSwitchMode = (nextMode: 'portfolio' | 'single') => {
    userToggledModeRef.current = true;
    setViewMode(nextMode);
  };

  const handleProfileChange = (nextId: string) => {
    setInternalProfileId(nextId);
    onSelectProfile?.(nextId);
  };

  // Merge endpoints from BOTH baseline_workload and candidate_workload so baseline-only
  // removed endpoints appear with a Removed badge instead of disappearing silently.
  const classifiedEndpoints = useMemo(() => {
    if (!activeProfile) return [];
    const baseMap = new Map<string, EndpointLatencyStats>();
    for (const ep of activeProfile.baseline_workload.endpoints ?? []) {
      baseMap.set(`${ep.method.toUpperCase()} ${ep.path}`, ep);
    }
    const seenKeys = new Set<string>();
    const merged: ClassifiedEndpoint[] = [];

    for (const cand of activeProfile.candidate_workload.endpoints ?? []) {
      const key = `${cand.method.toUpperCase()} ${cand.path}`;
      seenKeys.add(key);
      merged.push(classifyEndpoint(cand, baseMap.get(key) ?? null));
    }

    for (const [key, base] of baseMap.entries()) {
      if (!seenKeys.has(key)) {
        merged.push(classifyEndpoint(null, base));
      }
    }

    return merged;
  }, [activeProfile]);

  const filterCounts = useMemo(() => {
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
      if (endpointFilter !== 'all' && item.category !== endpointFilter) {
        return false;
      }
      if (!q) return true;
      return (
        item.endpoint.path.toLowerCase().includes(q) ||
        item.endpoint.method.toLowerCase().includes(q) ||
        (item.endpoint.json_diff_summary ?? '').toLowerCase().includes(q)
      );
    });
  }, [classifiedEndpoints, endpointFilter, endpointQuery]);

  const endpointChartData = useMemo<EndpointComparisonDatum[]>(() => {
    return visibleEndpoints.map((item) => ({
      key: item.key,
      method: item.endpoint.method,
      path: item.endpoint.path,
      category: item.category,
      baseline: item.baselineEndpoint,
      candidate: item.candidateEndpoint,
    }));
  }, [visibleEndpoints]);

  if (!activeProfile && !hasPortfolio) {
    return (
      <section aria-label="Feature Lab" className="feature-lab-empty-state">
        <div className="hero-empty-card">
          <div className="hero-empty-eyebrow">FEATURE LAB &amp; PERFORMANCE PROFILER</div>
          <h2 className="hero-empty-title">No Baseline vs. Feature X Profiles Captured Yet</h2>
          <p className="hero-empty-desc">
            Run a hardware-calibrated A/B comparison on a Copy-on-Write system fork to inspect
            endpoint diffs, latency distributions, build speeds, CI waterfalls, and AWS traffic-tier
            cost sizing right here.
          </p>
          <div className="code-preview">{COMPARE_CLI_CMD}</div>
          {navigator && (
            <div className="empty-actions" style={{ justifyContent: 'center', marginTop: '1rem' }}>
              <button
                type="button"
                className="btn-accent"
                onClick={() => navigator.copyText(COMPARE_CLI_CMD, 'Feature Compare CLI Command')}
              >
                Copy CLI Command
              </button>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'overview',
                    reason: 'Feature Lab → Fleet Overview',
                  })
                }
              >
                Fleet Overview →
              </button>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'aws',
                    reason: 'Feature Lab → AWS Cloud & Edge',
                  })
                }
              >
                AWS Cloud &amp; Edge →
              </button>
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'observability',
                    reason: 'Feature Lab → Live PromQL',
                  })
                }
              >
                Live PromQL Explorer →
              </button>
            </div>
          )}
        </div>
      </section>
    );
  }

  const portfolioModeToggleBar = hasPortfolio && featureAggregate ? (
    <div className="portfolio-mode-bar" data-testid="portfolio-mode-toggle">
      <div className="portfolio-mode-tabs" role="tablist" aria-label="Feature Lab Mode">
        <button
          type="button"
          role="tab"
          aria-selected={viewMode === 'portfolio'}
          className={`portfolio-mode-btn ${viewMode === 'portfolio' ? 'portfolio-mode-btn-active' : ''}`}
          onClick={() => handleSwitchMode('portfolio')}
        >
          {`Portfolio Aggregate (${featureAggregate.total_features} Features)`}
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={viewMode === 'single'}
          className={`portfolio-mode-btn ${viewMode === 'single' ? 'portfolio-mode-btn-active' : ''}`}
          disabled={!activeProfile}
          onClick={() => handleSwitchMode('single')}
        >
          Single Feature Inspector
        </button>
      </div>
      {viewMode === 'single' && (
        <button
          type="button"
          className="btn-ghost-sm portfolio-back-btn"
          data-testid="back-to-portfolio-btn"
          onClick={() => handleSwitchMode('portfolio')}
        >
          ← Back to Portfolio Aggregate
        </button>
      )}
    </div>
  ) : null;

  if (hasPortfolio && featureAggregate && (viewMode === 'portfolio' || !activeProfile)) {
    return (
      <section aria-label="Feature Lab" className="feature-lab">
        {portfolioModeToggleBar}
        <FeaturePortfolioView
          aggregate={featureAggregate}
          onInspectFeature={handleInspectFeatureFromPortfolio}
          navigator={navigator}
        />
      </section>
    );
  }

  if (!activeProfile) {
    return null;
  }

  const verdict = verdictDisplay(activeProfile.delta.verdict);
  const prodTier =
    activeProfile.recommendations.find((r) =>
      r.tier_name.toLowerCase().includes('production')
    ) ?? activeProfile.recommendations[0];
  const selectedTier =
    activeProfile.recommendations.find((r) => r.tier_name === selectedTierName) ??
    prodTier ??
    null;

  const matchingRun = findMatchingRunForProfile(recentRuns, activeProfile);
  const profileLineage = buildProfileGraphLineage(activeProfile, {
    runs: recentRuns,
    forks: activeForks,
    awsLive,
    awsEmulator,
    selectedTier,
  });

  const { hardware, delta, baseline_workload: baseW, candidate_workload: candW } = activeProfile;
  const usedRamGib = Math.max(0, hardware.total_ram_gib - hardware.available_ram_gib);
  const ramPct =
    hardware.total_ram_gib > 0 ? Math.min(100, (usedRamGib / hardware.total_ram_gib) * 100) : 0;
  const usedDiskGib = Math.max(0, hardware.disk_total_gib - hardware.disk_free_gib);
  const diskPct =
    hardware.disk_total_gib > 0 ? Math.min(100, (usedDiskGib / hardware.disk_total_gib) * 100) : 0;

  const p99Improved = delta.p99_delta_ms <= 0;
  const p99Regressed = delta.p99_delta_pct > 15;
  const rpsImproved = delta.rps_delta_pct >= 0;
  const buildFaster = delta.build_duration_delta_ms <= 0;
  const costLower = delta.prod_monthly_cost_delta_usd <= 0.005;
  const prodVercel = resolveVercelComparison(prodTier);
  const selectedVercel = resolveVercelComparison(selectedTier);
  const emulatedTarget = activeProfile.emulated_target ?? null;
  const isCloudEdge = (e?: AwsEdgeTelemetry | null): boolean =>
    Boolean(
      e &&
        (e.cloudfront_detected ||
          e.http3_advertised ||
          (e.edge_pops?.length ?? 0) > 0 ||
          Boolean(e.runtime_region) ||
          /aws|lambda|cloudfront/i.test(e.runtime_platform ?? ''))
    );

  const candEdge = candW.aws_edge_metrics ?? null;
  const baseEdge = baseW.aws_edge_metrics ?? null;
  const pickCandidateEdge =
    isCloudEdge(candEdge) || (!isCloudEdge(baseEdge) && Boolean(candEdge));
  const activeEdgeTelemetry = pickCandidateEdge ? candEdge : baseEdge;
  const edgeSourceLabel = pickCandidateEdge
    ? activeProfile.candidate_ref
    : baseEdge
      ? activeProfile.baseline_ref
      : undefined;

  const toggleEndpointExpand = (key: string) => {
    setExpandedEndpoints((prev) => ({ ...prev, [key]: !prev[key] }));
  };

  const handleSelectEndpointFromChart = (key: string) => {
    setSelectedEndpointKey(key);
    const target = classifiedEndpoints.find((c) => c.key === key);
    if (target?.endpoint.json_diff_summary) {
      setExpandedEndpoints((prev) => ({ ...prev, [key]: true }));
    }
    const rowId = `endpoint-row-${key.replace(/[^a-zA-Z0-9_-]/g, '_')}`;
    scrollToElementId(rowId);
  };

  const handleOpenApprovalForProfile = () => {
    if (!navigator) return;
    if (matchingRun && matchingRun.pr_number !== null) {
      navigator.navigate({
        tab: 'approvals',
        prefill: {
          repo: matchingRun.repo,
          prNumber: matchingRun.pr_number,
          commitSha: matchingRun.candidate_commit,
          sourceLabel: `Feature Lab (${activeProfile.feature_name})`,
          runId: matchingRun.run_id,
        },
        reason: `Feature Lab (${verdict.label}) → Review ${matchingRun.repo}#${matchingRun.pr_number}`,
      });
      return;
    }
    navigator.navigate({
      tab: 'approvals',
      reason: `Feature Lab (${activeProfile.app_name} / ${verdict.label}) → Approvals`,
    });
  };

  return (
    <section aria-label="Feature Lab" className="feature-lab">
      {/* 1. Concise Apple Workbench Header (3 · Empirical Measure) */}
      <div className={`verdict-hero verdict-hero-${verdict.tone}`} data-testid="verdict-hero">
        <div className="compare-hero-bar">
          <div className="compare-hero-left">
            <div className="compare-focal-relic" aria-hidden="true">
              <ThreeNexusCore alertMode={verdict.tone === 'err'} />
            </div>

            <div className="compare-identity">
              <div className="compare-selector-row">
                <span className="eyebrow-tag">3 · Empirical Measure</span>
                {sortedProfiles.length > 1 && (
                  <label className="profile-select-wrap">
                    <span className="sr-only">Select feature profile</span>
                    <select
                      aria-label="Select feature profile"
                      className="profile-select"
                      value={activeProfile.profile_id}
                      onChange={(e) => handleProfileChange(e.target.value)}
                    >
                      {sortedProfiles.map((p, idx) => (
                        <option key={p.profile_id} value={p.profile_id}>
                          {`[${idx + 1}/${sortedProfiles.length}] ${p.feature_name}`}
                        </option>
                      ))}
                    </select>
                  </label>
                )}

                {hasPortfolio && featureAggregate && (
                  <div className="compare-mode-inline" data-testid="portfolio-mode-toggle">
                    <button
                      type="button"
                      className="btn-ghost-sm"
                      data-testid="back-to-portfolio-btn"
                      onClick={() => handleSwitchMode('portfolio')}
                    >
                      {`All ${featureAggregate.total_features} Features`}
                    </button>
                  </div>
                )}
              </div>

              <h2 className="feature-heading">{activeProfile.feature_name}</h2>

              <div className="compare-submeta mono">
                <span>{activeProfile.app_name}</span>
                <span aria-hidden="true">•</span>
                <span>{`${activeProfile.baseline_ref} → ${activeProfile.candidate_ref}`}</span>
                {activeProfile.fork_latency_ms != null && (
                  <>
                    <span aria-hidden="true">•</span>
                    <span>{`Fork ${activeProfile.fork_latency_ms}ms`}</span>
                  </>
                )}
              </div>
            </div>
          </div>

          <div className="compare-hero-actions" data-testid="verdict-next-steps">
            <span className={`verdict-pill verdict-pill-${verdict.tone}`} data-testid="ship-verdict">
              {verdict.label}
            </span>

            {navigator &&
              (verdict.tone === 'ok' ? (
                <button
                  type="button"
                  className="btn-accent"
                  onClick={handleOpenApprovalForProfile}
                >
                  Approve &amp; Ship PR →
                </button>
              ) : (
                <button
                  type="button"
                  className="btn-accent"
                  onClick={handleOpenApprovalForProfile}
                >
                  Record Gate Decision →
                </button>
              ))}

            {activeProfile.receipt_id &&
              (navigator ? (
                <button
                  type="button"
                  className={`dsse-pill dsse-pill-btn ${
                    activeProfile.receipt_verified ? 'dsse-verified' : 'dsse-pending'
                  }`}
                  onClick={() =>
                    navigator.openReceipt(activeProfile.receipt_id!, 'Feature Lab')
                  }
                >
                  <span className="dsse-dot" aria-hidden="true" />
                  <span className="mono" aria-hidden="true">
                    {activeProfile.receipt_verified ? 'Signed Proof ✓' : 'Signed Proof'}
                  </span>
                  <span className="sr-only">
                    {activeProfile.receipt_verified
                      ? `Ed25519 DSSE Verified (${activeProfile.receipt_id})`
                      : `DSSE Receipt (${activeProfile.receipt_id})`}
                  </span>
                </button>
              ) : (
                <span
                  className={`dsse-pill ${
                    activeProfile.receipt_verified ? 'dsse-verified' : 'dsse-pending'
                  }`}
                >
                  <span className="dsse-dot" aria-hidden="true" />
                  <span className="mono" aria-hidden="true">
                    {activeProfile.receipt_verified ? 'Signed Proof ✓' : 'Signed Proof'}
                  </span>
                  <span className="sr-only">
                    {activeProfile.receipt_verified
                      ? `Ed25519 DSSE Verified (${activeProfile.receipt_id})`
                      : `DSSE Receipt (${activeProfile.receipt_id})`}
                  </span>
                </span>
              ))}
          </div>
        </div>
      </div>

      {/* 2. 4-Metric Empirical Delta Bento Row */}
      <div className="headline-delta-grid compare-metrics-band">
          <button
            type="button"
            className="delta-card delta-card-interactive"
            data-testid="metric-p99"
            onClick={() => jumpToSection('latency')}
          >
            <div className="delta-card-head">
              <span className="delta-card-label">P99 Latency</span>
              <span
                className={`delta-chip tabular ${p99Regressed ? 'delta-err' : p99Improved ? 'delta-ok' : 'delta-warn'}`}
              >
                {delta.p99_delta_ms <= 0 ? '↓' : '↑'} {formatDeltaPct(delta.p99_delta_pct)}
              </span>
            </div>
            <div className="delta-card-primary mono tabular">
              {formatDurationMs(candW.p99_ms)}
            </div>
            <div className="delta-card-sub mono tabular">
              Base {formatDurationMs(baseW.p99_ms)} ({formatDeltaMs(delta.p99_delta_ms)})
            </div>
            <div className="spark-pair" aria-hidden="true">
              <div
                className="spark-bar spark-base"
                style={{
                  width: `${Math.min(100, (baseW.p99_ms / Math.max(1, baseW.p99_ms, candW.p99_ms)) * 100).toFixed(1)}%`,
                }}
              />
              <div
                className={`spark-bar ${p99Regressed ? 'spark-err' : 'spark-cand'}`}
                style={{
                  width: `${Math.min(100, (candW.p99_ms / Math.max(1, baseW.p99_ms, candW.p99_ms)) * 100).toFixed(1)}%`,
                }}
              />
            </div>
          </button>

          <button
            type="button"
            className="delta-card delta-card-interactive"
            data-testid="metric-rps"
            onClick={() => jumpToSection('endpoints')}
          >
            <div className="delta-card-head">
              <span className="delta-card-label">Throughput (RPS)</span>
              <span
                className={`delta-chip tabular ${rpsImproved ? 'delta-ok' : 'delta-err'}`}
              >
                {delta.rps_delta_pct >= 0 ? '↑' : '↓'} {formatDeltaPct(delta.rps_delta_pct)}
              </span>
            </div>
            <div className="delta-card-primary mono tabular">
              {formatRps(candW.throughput_rps)}
            </div>
            <div className="delta-card-sub mono tabular">
              Base {formatRps(baseW.throughput_rps)} • {formatNumber(candW.total_requests)} reqs
            </div>
            <div className="spark-pair" aria-hidden="true">
              <div
                className="spark-bar spark-base"
                style={{
                  width: `${Math.min(100, (baseW.throughput_rps / Math.max(1, baseW.throughput_rps, candW.throughput_rps)) * 100).toFixed(1)}%`,
                }}
              />
              <div
                className={`spark-bar ${rpsImproved ? 'spark-cand' : 'spark-err'}`}
                style={{
                  width: `${Math.min(100, (candW.throughput_rps / Math.max(1, baseW.throughput_rps, candW.throughput_rps)) * 100).toFixed(1)}%`,
                }}
              />
            </div>
          </button>

          <button
            type="button"
            className="delta-card delta-card-interactive"
            data-testid="metric-build"
            onClick={() => jumpToSection('build')}
          >
            <div className="delta-card-head">
              <span className="delta-card-label">Build Speed</span>
              {activeProfile.candidate_build ? (
                <span
                  className={`delta-chip tabular ${buildFaster ? 'delta-ok' : 'delta-warn'}`}
                >
                  {delta.build_duration_delta_ms <= 0 ? '↓' : '↑'}{' '}
                  {formatDeltaPct(delta.build_duration_delta_pct)}
                </span>
              ) : (
                <span className="delta-chip delta-neutral">Not run</span>
              )}
            </div>
            <div className="delta-card-primary mono tabular">
              {activeProfile.candidate_build
                ? formatDurationMs(activeProfile.candidate_build.duration_ms)
                : '—'}
            </div>
            <div className="delta-card-sub mono tabular">
              {activeProfile.baseline_build
                ? `Base ${formatDurationMs(activeProfile.baseline_build.duration_ms)} (${formatDeltaMs(delta.build_duration_delta_ms)})`
                : 'No build command recorded'}
            </div>
            <div className="spark-pair" aria-hidden="true">
              <div
                className="spark-bar spark-base"
                style={{
                  width: activeProfile.baseline_build
                    ? `${Math.min(100, (activeProfile.baseline_build.duration_ms / Math.max(1, activeProfile.baseline_build.duration_ms, activeProfile.candidate_build?.duration_ms ?? 1)) * 100).toFixed(1)}%`
                    : '0%',
                }}
              />
              <div
                className={`spark-bar ${buildFaster ? 'spark-cand' : 'spark-warn'}`}
                style={{
                  width: activeProfile.candidate_build
                    ? `${Math.min(100, (activeProfile.candidate_build.duration_ms / Math.max(1, activeProfile.baseline_build?.duration_ms ?? 1, activeProfile.candidate_build.duration_ms)) * 100).toFixed(1)}%`
                    : '0%',
                }}
              />
            </div>
          </button>

          <button
            type="button"
            className="delta-card delta-card-interactive"
            data-testid="metric-cost"
            onClick={() => jumpToSection('cost')}
          >
            <div className="delta-card-head">
              <span className="delta-card-label">Prod AWS Cost</span>
              <span
                className={`delta-chip tabular ${costLower ? 'delta-ok' : 'delta-warn'}`}
              >
                {delta.prod_monthly_cost_delta_usd <= 0 ? '↓' : '↑'}{' '}
                {formatDeltaUsd(delta.prod_monthly_cost_delta_usd)}
              </span>
            </div>
            <div className="delta-card-primary mono tabular">
              {prodTier ? formatUsd(prodTier.monthly_total_usd) : '—'}
              {prodTier && <span className="delta-card-unit">/mo</span>}
            </div>
            <div className="delta-card-sub mono tabular">
              {prodTier ? (
                <>
                  <span className="sku-token">{`${prodTier.compute_instance} ×${prodTier.replicas}`}</span>{' '}
                  <span className="sku-token">{`+ ${prodTier.database_instance}`}</span>
                </>
              ) : (
                'No sizing tier'
              )}
            </div>
            {prodVercel && prodVercel.savingsUsd > 0 && (
              <div className="vercel-savings-badge mono tabular" data-testid="vercel-savings-badge">
                {`Save ${prodVercel.savingsPct.toFixed(1)}% vs Vercel (${formatUsd(prodVercel.vercelUsd)}/mo)`}
              </div>
            )}
            <div className="spark-pair" aria-hidden="true">
              <div
                className="spark-bar spark-base"
                style={{
                  width: prodTier
                    ? `${Math.min(100, (prodTier.baseline_monthly_total_usd / Math.max(1, prodTier.baseline_monthly_total_usd, prodTier.monthly_total_usd)) * 100).toFixed(1)}%`
                    : '0%',
                }}
              />
              <div
                className={`spark-bar ${costLower ? 'spark-cand' : 'spark-warn'}`}
                style={{
                  width: prodTier
                    ? `${Math.min(100, (prodTier.monthly_total_usd / Math.max(1, prodTier.baseline_monthly_total_usd, prodTier.monthly_total_usd)) * 100).toFixed(1)}%`
                    : '0%',
                }}
              />
            </div>
          </button>
      </div>

      {/* 3. 2-Column Empirical Bento Grid: Instruments Latency Chart + 3-Step Empirical Proof Summary */}
      <div
        id="feature-lab-latency"
        className="compare-primary-bento"
        style={{
          display: 'grid',
          gridTemplateColumns: 'repeat(auto-fit, minmax(340px, 1fr))',
          gap: '1.15rem',
          alignItems: 'stretch',
          marginBottom: '1.15rem',
        }}
      >
        <LatencyComparisonChart
          baseline={baseW}
          candidate={candW}
          baselineLabel={activeProfile.baseline_ref}
          candidateLabel={activeProfile.candidate_ref}
          lineage={profileLineage}
          navigator={navigator}
        />

        <div
          className="panel-card empirical-pipeline-card"
          data-testid="empirical-pipeline-card"
          style={{
            marginBottom: 0,
            display: 'flex',
            flexDirection: 'column',
            justifyContent: 'space-between',
            gap: '0.85rem',
          }}
        >
          <div>
            <div className="panel-card-header" style={{ marginBottom: '0.75rem' }}>
              <div>
                <span className="eyebrow-tag">1 · FORK → 2 · REPLAY → 3 · MEASURE</span>
                <h3 className="panel-card-title">Empirical Proof Lineage</h3>
                <p className="panel-card-subtitle">
                  {activeProfile.delta.summary}
                </p>
              </div>
              {navigator && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'forks',
                      focusForkId: profileLineage.forkId ?? undefined,
                      reason: `Feature Lab (${activeProfile.app_name}) → Active CoW Twins`,
                    })
                  }
                >
                  CoW Twins →
                </button>
              )}
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: '0.52rem' }}>
              <div className="hw-stat-block" style={{ padding: '0.58rem 0.78rem' }}>
                <div className="hw-bar-head">
                  <span className="eyebrow-tag">PR TESTED</span>
                  {profileLineage.prNumber != null && (
                    <span className="mono tabular strong">{`PR #${profileLineage.prNumber}`}</span>
                  )}
                </div>
                <div className="hw-secondary mono tabular" style={{ marginTop: '0.18rem' }}>
                  {profileLineage.pr}
                </div>
              </div>

              <div className="hw-stat-block" style={{ padding: '0.58rem 0.78rem' }}>
                <div className="hw-bar-head">
                  <span className="eyebrow-tag">ENVIRONMENT</span>
                  <span className="mono tabular strong">{`${hardware.compute_power_index.toFixed(2)}x m7g.xlarge`}</span>
                </div>
                <div className="hw-secondary mono tabular" style={{ marginTop: '0.18rem' }}>
                  {profileLineage.environment}
                </div>
              </div>

              <div className="hw-stat-block" style={{ padding: '0.58rem 0.78rem' }}>
                <div className="hw-bar-head">
                  <span className="eyebrow-tag">SYSTEM FORK</span>
                  <span className="mono tabular strong">{`${activeProfile.fork_latency_ms ?? 11}ms CoW`}</span>
                </div>
                <div className="hw-secondary mono tabular" style={{ marginTop: '0.18rem' }}>
                  {profileLineage.fork}
                </div>
              </div>

              <div className="hw-stat-block" style={{ padding: '0.58rem 0.78rem' }}>
                <div className="hw-bar-head">
                  <span className="eyebrow-tag">DATABASE</span>
                  <span className="mono tabular strong">{`${formatNumber(candW.total_requests)} reqs`}</span>
                </div>
                <div className="hw-secondary mono tabular" style={{ marginTop: '0.18rem' }}>
                  {profileLineage.database}
                </div>
              </div>
            </div>
          </div>

          <div className="meta-pills">
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => jumpToSection('endpoints', 'all')}
            >
              {`Endpoint Diffs (${classifiedEndpoints.length})`}
            </button>
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => jumpToSection('cost')}
            >
              AWS Sizing
            </button>
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={jumpToTopologyPod}
            >
              3D Flow
            </button>
          </div>
        </div>
      </div>

      {/* ====================================================================
         Progressive Disclosure Pods (Ordered by Engineering Priority)
         ==================================================================== */}

      {/* 1. Endpoint Behavioral & JSON Diffs */}
      <HoloDepthPod
        layer="L2"
        title="Endpoint Behavioral & JSON Diffs"
        summary={`${classifiedEndpoints.length} routes • +${delta.endpoints_added} added • ${delta.endpoints_changed} changed • ${delta.endpoints_regressed} regressed`}
        metricBadge={
          delta.endpoints_regressed > 0
            ? `${delta.endpoints_regressed} REGRESSED`
            : '0 REGRESSED'
        }
        metricTone={delta.endpoints_regressed > 0 ? 'crimson' : 'emerald'}
        depthLevel={depthLevel}
        forceOpen={forcedPod === 'endpoints' || intent?.focusSection === 'endpoints'}
        testId="depth-pod-endpoints"
      >
      <div id="feature-lab-endpoints" className="panel-card" data-testid="endpoint-diff-explorer">
        <div className="panel-card-header">
          <div>
            <h3 className="panel-card-title">Endpoint Behavioral &amp; Performance Diff Explorer</h3>
            <p className="panel-card-subtitle">
              Per-route status transitions, latency percentiles, payload footprint, and JSON body deltas
            </p>
          </div>
          <div className="meta-pills">
            <Badge label={`+${delta.endpoints_added} added`} tone="info" />
            <Badge label={`${delta.endpoints_changed} changed`} tone="warn" />
            <Badge
              label={`${delta.endpoints_regressed} regressed`}
              tone={delta.endpoints_regressed > 0 ? 'err' : 'ok'}
            />
            {filterCounts.removed > 0 && (
              <Badge label={`${filterCounts.removed} removed`} tone="err" />
            )}
          </div>
        </div>

        {/* Horizontal Grouped Endpoint Latency Chart */}
        {endpointChartData.length > 0 && (
          <EndpointLatencyDeltaChart
            endpoints={endpointChartData}
            baselineLabel={activeProfile.baseline_ref}
            candidateLabel={activeProfile.candidate_ref}
            selectedKey={selectedEndpointKey}
            onSelectEndpoint={handleSelectEndpointFromChart}
            lineage={profileLineage}
            navigator={navigator}
          />
        )}

        <div className="explorer-toolbar">
          <div className="filter-pills" role="group" aria-label="Filter endpoints by diff status">
            {(
              [
                { id: 'all', label: 'All' },
                { id: 'added', label: 'Added' },
                { id: 'changed', label: 'Changed' },
                { id: 'regressed', label: 'Regressed' },
                { id: 'removed', label: 'Removed' },
                { id: 'identical', label: 'Identical' },
              ] as const
            ).map((f) => (
              <button
                key={f.id}
                type="button"
                className={`filter-pill ${endpointFilter === f.id ? 'filter-pill-active' : ''}`}
                aria-pressed={endpointFilter === f.id}
                onClick={() => setEndpointFilter(f.id)}
              >
                <span>{f.label}</span>
                <span className="pill-count mono tabular">{filterCounts[f.id]}</span>
              </button>
            ))}
          </div>

          <input
            type="search"
            className="explorer-search"
            aria-label="Search endpoints"
            placeholder="Search path, method, or diff..."
            value={endpointQuery}
            onChange={(e) => setEndpointQuery(e.target.value)}
          />
        </div>

        <div className="table-wrap table-wrap-flush">
          {visibleEndpoints.length === 0 ? (
            <div className="empty-with-actions">
              <div className="empty">No endpoints match the current filter.</div>
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => {
                    setEndpointFilter('all');
                    setEndpointQuery('');
                  }}
                >
                  Reset Filters
                </button>
              </div>
            </div>
          ) : (
            <table>
              <thead>
                <tr>
                  <th>Endpoint</th>
                  <th>Status (Base → Feat)</th>
                  <th>p50 / p95 / p99</th>
                  <th>RPS</th>
                  <th>Payload</th>
                  <th>Diff State</th>
                  <th>Details</th>
                </tr>
              </thead>
              <tbody>
                {visibleEndpoints.map((item) => {
                  const { endpoint: ep, category, p99DeltaMs } = item;
                  const isRemoved = category === 'removed';
                  const baseStatus =
                    ep.baseline_status ??
                    (item.baselineEndpoint ? pickPrimaryStatus(item.baselineEndpoint) : null);
                  const candStatus = item.candidateEndpoint
                    ? item.candidateEndpoint.candidate_status ??
                      pickPrimaryStatus(item.candidateEndpoint)
                    : null;
                  const isExpanded = Boolean(expandedEndpoints[item.key]);
                  const hasDiff = Boolean(ep.json_diff_summary);
                  const isSelectedRow = selectedEndpointKey === item.key;
                  const rowId = `endpoint-row-${item.key.replace(/[^a-zA-Z0-9_-]/g, '_')}`;

                  return (
                    <Fragment key={item.key}>
                      <tr
                        id={rowId}
                        className={`${category === 'regressed' || isRemoved ? 'row-regressed' : ''} ${isSelectedRow ? 'row-highlighted' : ''}`}
                      >
                        <td>
                          <div className="endpoint-cell">
                            <span className={methodBadgeClass(ep.method)}>
                              {ep.method.toUpperCase()}
                            </span>
                            <span className="mono endpoint-path">{ep.path}</span>
                          </div>
                        </td>
                        <td className="mono tabular">
                          {`${baseStatus ?? '—'} → ${isRemoved && candStatus === null ? 'Removed' : (candStatus ?? '—')}`}
                        </td>
                        <td className="mono tabular">
                          {isRemoved && !item.candidateEndpoint ? (
                            <span className="muted-text">
                              {`Base ${ep.p50_ms.toFixed(1)} / ${ep.p95_ms.toFixed(1)} / ${ep.p99_ms.toFixed(1)}ms`}
                            </span>
                          ) : (
                            <>
                              <span>
                                {`${ep.p50_ms.toFixed(1)} / ${ep.p95_ms.toFixed(1)} / `}
                                <strong>{ep.p99_ms.toFixed(1)}ms</strong>
                              </span>
                              {p99DeltaMs !== null && (
                                <span
                                  className={`inline-delta ${p99DeltaMs > 2 ? 'delta-err' : p99DeltaMs < -1 ? 'delta-ok' : 'delta-neutral'}`}
                                >
                                  {` (${formatDeltaMs(p99DeltaMs)})`}
                                </span>
                              )}
                            </>
                          )}
                        </td>
                        <td className="mono tabular">
                          {isRemoved && !item.candidateEndpoint ? '—' : ep.rps.toFixed(1)}
                        </td>
                        <td className="mono tabular">{formatBytes(ep.avg_bytes)}</td>
                        <td>
                          <Badge
                            label={category === 'removed' ? 'Removed' : category.toUpperCase()}
                            tone={categoryBadgeTone(category)}
                          />
                        </td>
                        <td>
                          <div className="row-actions-inline">
                            {hasDiff ? (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                aria-expanded={isExpanded}
                                onClick={() => toggleEndpointExpand(item.key)}
                              >
                                {isExpanded ? 'Hide JSON Diff' : 'Inspect Diff'}
                              </button>
                            ) : (
                              !navigator && <span className="muted-dash">—</span>
                            )}
                            {navigator && (
                              <button
                                type="button"
                                className="btn-ghost-sm"
                                onClick={() =>
                                  navigator.navigate({
                                    tab: 'observability',
                                    service: activeProfile.app_name,
                                    promqlQuery: buildRouteP99Promql(activeProfile.app_name, ep.path, '5m'),
                                    unitHint: 'ms',
                                    autoRun: true,
                                    reason: `Endpoint ${ep.method.toUpperCase()} ${ep.path} → Live PromQL`,
                                  })
                                }
                              >
                                PromQL →
                              </button>
                            )}
                          </div>
                        </td>
                      </tr>
                      {isExpanded && ep.json_diff_summary && (
                        <tr className="diff-drawer-row">
                          <td colSpan={7}>
                            <div className="diff-drawer">
                              <span className="diff-drawer-label">JSON Payload Delta</span>
                              <code className="mono">{ep.json_diff_summary}</code>
                            </div>
                          </td>
                        </tr>
                      )}
                    </Fragment>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
      </HoloDepthPod>

      {/* 2. AWS vs. Vercel Sizing & Cost Studio */}
      <HoloDepthPod
        layer="L2"
        title="AWS vs. Vercel Sizing & Cost Studio"
        summary={`${activeProfile.recommendations.length} traffic tiers • ${
          selectedTier
            ? `${selectedTier.tier_name} ${formatUsd(selectedTier.monthly_total_usd)}/mo`
            : 'right-sized AWS vs Vercel'
        }`}
        metricBadge={formatDeltaUsd(delta.prod_monthly_cost_delta_usd)}
        metricTone={delta.prod_monthly_cost_delta_usd <= 0 ? 'emerald' : 'gold'}
        depthLevel={depthLevel}
        forceOpen={forcedPod === 'cost' || intent?.focusSection === 'cost'}
        testId="depth-pod-cost"
      >
      <div id="feature-lab-cost" className="panel-card aws-studio-card" data-testid="aws-cost-studio">
        <div className="panel-card-header">
          <div>
            <h3 className="panel-card-title">AWS Machine &amp; Cost Recommendation Studio</h3>
            <p className="panel-card-subtitle">
              Right-sized cheapest-viable AWS Graviton / Fargate compute &amp; Postgres vs. Vercel Pro + Neon across 4 traffic tiers
            </p>
          </div>
          {activeProfile.recommendations.length > 0 && (
            <div className="tier-pills" role="tablist" aria-label="AWS Traffic Tiers">
              {activeProfile.recommendations.map((tier) => {
                const isSelected = selectedTier?.tier_name === tier.tier_name;
                return (
                  <button
                    key={tier.tier_name}
                    type="button"
                    role="tab"
                    aria-selected={isSelected}
                    className={`tier-pill ${isSelected ? 'tier-pill-active' : ''}`}
                    onClick={() => setSelectedTierName(tier.tier_name)}
                  >
                    <span>{tier.tier_name}</span>
                    <span className="tier-pill-price mono tabular">
                      {formatUsd(tier.monthly_total_usd)}
                    </span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        {!selectedTier ? (
          <div className="empty-with-actions">
            <div className="empty">No AWS traffic-tier recommendations available for this profile.</div>
            {navigator && (
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'aws',
                      reason: 'Feature Lab → AWS Cloud & Edge',
                    })
                  }
                >
                  Open AWS Cloud &amp; Edge →
                </button>
              </div>
            )}
          </div>
        ) : (
          <>
            {/* Interactive 4-Tier Grouped SVG Chart: AWS Direct vs Vercel Pro + Neon */}
            <AwsVsVercelTierChart
              recommendations={activeProfile.recommendations}
              selectedTierName={selectedTier.tier_name}
              onSelectTier={setSelectedTierName}
              lineage={profileLineage}
              navigator={navigator}
            />

            {/* Selected Tier Deep-Dive Card */}
            <div className="tier-deepdive" data-testid="selected-tier-deepdive">
              <div className="tier-deepdive-main">
                <div className="tier-deepdive-header">
                  <div>
                    <span className="eyebrow-tag">{selectedTier.tier_name}</span>
                    <h4 className="tier-deepdive-title">
                      {`${selectedTier.compute_instance} × ${selectedTier.replicas} + ${selectedTier.database_instance}`}
                    </h4>
                  </div>
                  <div className="tier-delta-box">
                    <div className="tier-price-big mono tabular">
                      {formatUsd(selectedTier.monthly_total_usd)}
                      <span className="tier-price-unit">/mo</span>
                    </div>
                    <div
                      className={`tier-price-delta mono tabular ${selectedTier.monthly_delta_usd > 0.005 ? 'delta-warn' : 'delta-ok'}`}
                    >
                      {`${formatDeltaUsd(selectedTier.monthly_delta_usd)} vs baseline (${formatUsd(selectedTier.baseline_monthly_total_usd)})`}
                    </div>
                  </div>
                </div>

                <div className="tier-specs-grid">
                  <div className="tier-spec-cell">
                    <span className="tier-spec-label">AWS Compute</span>
                    <span className="tier-spec-value mono">{selectedTier.compute_instance}</span>
                    <span className="tier-spec-meta mono tabular">
                      {`${selectedTier.compute_vcpus} vCPU • ${formatRamGib(selectedTier.compute_ram_gib)} GiB × ${selectedTier.replicas} replicas`}
                    </span>
                  </div>

                  <div className="tier-spec-cell">
                    <span className="tier-spec-label">RDS PostgreSQL</span>
                    <span className="tier-spec-value mono">{selectedTier.database_instance}</span>
                    <span className="tier-spec-meta mono tabular">
                      {`Target ${formatNumber(selectedTier.target_rpm)} RPM`}
                    </span>
                  </div>

                  <div className="tier-spec-cell">
                    <span className="tier-spec-label">CI Runner Class</span>
                    <span className="tier-spec-value mono">{selectedTier.ci_runner_class}</span>
                    <span className="tier-spec-meta mono tabular">
                      {`Projected CI build: ${selectedTier.projected_ci_build_secs.toFixed(1)}s (hw-normalized)`}
                    </span>
                  </div>

                  <div className="tier-spec-cell">
                    <span className="tier-spec-label">Projected Cloud P99</span>
                    <span className="tier-spec-value mono tabular">
                      {formatDurationMs(selectedTier.projected_p99_ms)}
                    </span>
                    <span className="tier-spec-meta mono tabular">
                      {`Capacity headroom: ${selectedTier.headroom_pct.toFixed(0)}%`}
                    </span>
                  </div>
                </div>

                {selectedVercel && (
                  <div className="aws-vs-vercel-strip" data-testid="aws-vs-vercel-strip">
                    <div className="aws-vs-vercel-head">
                      <div>
                        <span className="eyebrow-tag">AWS DIRECT VS. VERCEL + NEON</span>
                        <div className="aws-vs-vercel-figures mono tabular">
                          <span className="aws-direct-price">
                            AWS {formatUsd(selectedTier.monthly_total_usd)}/mo
                          </span>
                          <span className="aws-vs-sep" aria-hidden="true">vs.</span>
                          <span className="vercel-equiv-price">
                            Vercel {formatUsd(selectedVercel.vercelUsd)}/mo
                          </span>
                        </div>
                      </div>
                      <span className="vercel-savings-pill mono tabular">
                        {`Save ${formatUsd(selectedVercel.savingsUsd)}/mo (${selectedVercel.savingsPct.toFixed(1)}% cheaper)`}
                      </span>
                    </div>
                    <div className="vercel-compare-bars" aria-hidden="true">
                      <div className="vercel-bar-row">
                        <span className="vercel-bar-label mono">AWS</span>
                        <div className="bar-track">
                          <div
                            className="bar-fill vercel-fill-aws"
                            style={{
                              width: `${Math.min(100, (selectedTier.monthly_total_usd / Math.max(1, selectedVercel.vercelUsd)) * 100).toFixed(1)}%`,
                            }}
                          />
                        </div>
                        <span className="vercel-bar-val mono tabular">
                          {formatUsd(selectedTier.monthly_total_usd)}
                        </span>
                      </div>
                      <div className="vercel-bar-row">
                        <span className="vercel-bar-label mono">Vercel</span>
                        <div className="bar-track">
                          <div className="bar-fill vercel-fill-paas" style={{ width: '100%' }} />
                        </div>
                        <span className="vercel-bar-val mono tabular">
                          {formatUsd(selectedVercel.vercelUsd)}
                        </span>
                      </div>
                    </div>
                  </div>
                )}

                <CostBreakdownBar
                  tier={selectedTier}
                  lineage={profileLineage}
                  navigator={navigator}
                />

                <div className="rationale-box">
                  <span className="rationale-label">Engineering Sizing Rationale</span>
                  <p className="rationale-text">{selectedTier.rationale}</p>
                </div>

                {navigator && (
                  <div className="journey-action-bar" style={{ marginTop: '0.85rem' }}>
                    <span className="journey-action-label">Act on Sizing</span>
                    <div className="journey-action-buttons">
                      <button
                        type="button"
                        className="btn-accent"
                        onClick={() =>
                          navigator.navigate({
                            tab: 'aws',
                            focusTierName: selectedTier.tier_name,
                            reason: `Cost Studio (${selectedTier.tier_name} • ${formatUsd(selectedTier.monthly_total_usd)}/mo) → AWS Cloud & Edge`,
                          })
                        }
                      >
                        Compare Live AWS Stack →
                      </button>
                      <button
                        type="button"
                        className="btn-ghost-sm"
                        onClick={() =>
                          navigator.copyText(
                            `${selectedTier.tier_name} (${formatNumber(selectedTier.target_rpm)} RPM): ${selectedTier.compute_instance} x${selectedTier.replicas} + ${selectedTier.database_instance} — ${formatUsd(selectedTier.monthly_total_usd)}/mo (CI: ${selectedTier.ci_runner_class}, projected p99 ${formatDurationMs(selectedTier.projected_p99_ms)})`,
                            `AWS Sizing Spec (${selectedTier.tier_name})`
                          )
                        }
                      >
                        Copy Sizing Spec
                      </button>
                    </div>
                  </div>
                )}
              </div>

              <div className="tier-deepdive-aside">
                <HeadroomGauge headroomPct={selectedTier.headroom_pct} />
                <div className="aside-stat">
                  <span className="aside-stat-label">Target Load</span>
                  <span className="aside-stat-val mono tabular">
                    {formatNumber(selectedTier.target_rpm)} RPM
                  </span>
                </div>
                <div className="aside-stat">
                  <span className="aside-stat-label">Total vCPUs</span>
                  <span className="aside-stat-val mono tabular">
                    {selectedTier.compute_vcpus * selectedTier.replicas} vCPU
                  </span>
                </div>
                <div className="aside-stat">
                  <span className="aside-stat-label">Total RAM</span>
                  <span className="aside-stat-val mono tabular">
                    {formatRamGib(selectedTier.compute_ram_gib * selectedTier.replicas)} GiB
                  </span>
                </div>
              </div>
            </div>

            {/* Full 4-Tier Comparison Matrix Table */}
            <div className="table-wrap table-wrap-flush" style={{ marginTop: '1rem' }}>
              <table>
                <thead>
                  <tr>
                    <th>Traffic Tier</th>
                    <th>Target RPM</th>
                    <th>Compute Fleet</th>
                    <th>RDS Database</th>
                    <th>CI Runner / Build</th>
                    <th>Proj. P99</th>
                    <th>Headroom</th>
                    <th>Monthly Total</th>
                    <th>vs. Vercel</th>
                    <th>Delta vs Base</th>
                  </tr>
                </thead>
                <tbody>
                  {activeProfile.recommendations.map((tier) => {
                    const isSelected = selectedTier.tier_name === tier.tier_name;
                    const rowVercel = resolveVercelComparison(tier);
                    return (
                      <tr
                        key={tier.tier_name}
                        tabIndex={0}
                        aria-selected={isSelected}
                        className={`tier-matrix-row ${isSelected ? 'tier-matrix-row-selected' : ''}`}
                        onClick={() => setSelectedTierName(tier.tier_name)}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setSelectedTierName(tier.tier_name);
                          }
                        }}
                      >
                        <td className="strong">{tier.tier_name}</td>
                        <td className="mono tabular">{formatNumber(tier.target_rpm)}</td>
                        <td className="mono tabular">
                          {`${tier.compute_instance} (${tier.compute_vcpus}v/${formatRamGib(tier.compute_ram_gib)}G ×${tier.replicas})`}
                        </td>
                        <td className="mono">{tier.database_instance}</td>
                        <td className="mono tabular">
                          {`${tier.ci_runner_class} (${tier.projected_ci_build_secs.toFixed(1)}s)`}
                        </td>
                        <td className="mono tabular">{formatDurationMs(tier.projected_p99_ms)}</td>
                        <td className="mono tabular">{`${tier.headroom_pct.toFixed(0)}%`}</td>
                        <td className="mono tabular strong">{formatUsd(tier.monthly_total_usd)}</td>
                        <td className="mono tabular vercel-matrix-cell">
                          {rowVercel ? (
                            <div className="vercel-cell-stack">
                              <span className="delta-ok strong">
                                {`Save ${formatUsd(rowVercel.savingsUsd)} (${rowVercel.savingsPct.toFixed(1)}%)`}
                              </span>
                              <span className="vercel-cell-sub">
                                {`Vercel ${formatUsd(rowVercel.vercelUsd)}`}
                              </span>
                            </div>
                          ) : (
                            <span className="muted-dash">—</span>
                          )}
                        </td>
                        <td
                          className={`mono tabular ${tier.monthly_delta_usd > 0.005 ? 'delta-warn' : 'delta-ok'}`}
                        >
                          {formatDeltaUsd(tier.monthly_delta_usd)}
                        </td>
                      </tr>
                    );
                  })}
                </tbody>
              </table>
            </div>
          </>
        )}
      </div>
      </HoloDepthPod>

      {/* 3. Tri-Fork Pipeline & 3D Telemetry */}
      <HoloDepthPod
        id="feature-lab-topology"
        layer="L2"
        title="Tri-Fork Pipeline & 3D Telemetry"
        summary={`Golden Snapshot → Base-A / Base-B / Candidate • ${formatNumber(candW.total_requests)} sealed replay reqs`}
        metricBadge={activeProfile.fork_latency_ms != null ? `${activeProfile.fork_latency_ms}ms CoW` : 'SEALED'}
        metricTone="cyan"
        depthLevel={depthLevel}
        forceOpen={forcedPod === 'topology'}
        testId="depth-pod-topology"
      >
        <TriForkProofGraph
          profile={activeProfile}
          lineage={profileLineage}
          navigator={navigator}
          onJumpSection={jumpToSection}
        />
        <div className="holo-3d-deck" data-testid="holo-3d-viz-deck">
          <ThreeSankeyFlow
            profile={activeProfile}
            selectedTier={selectedTier}
            lineage={profileLineage}
            navigator={navigator}
          />
          <ThreeFlowMap
            profile={activeProfile}
            lineage={profileLineage}
            navigator={navigator}
          />
        </div>
      </HoloDepthPod>

      {/* 4. Build Speed, Memory RSS & CI Pipeline */}
      <HoloDepthPod
        layer="L2"
        title="Build Speed, Memory RSS & CI Pipeline"
        summary={`Peak RSS ${candW.peak_rss_mb.toFixed(0)} MB (${delta.peak_rss_delta_mb >= 0 ? '+' : ''}${delta.peak_rss_delta_mb.toFixed(1)} MB) • ${(activeProfile.ci_steps ?? []).length} CI stages`}
        metricBadge={
          activeProfile.candidate_build
            ? formatDeltaPct(delta.build_duration_delta_pct)
            : 'RSS'
        }
        metricTone={buildFaster ? 'emerald' : 'gold'}
        depthLevel={depthLevel}
        forceOpen={
          forcedPod === 'build' ||
          intent?.focusSection === 'build'
        }
        testId="depth-pod-latency"
      >
        <div id="feature-lab-build">
          <BuildProfileChart
            baselineBuild={activeProfile.baseline_build}
            candidateBuild={activeProfile.candidate_build}
            baselinePeakRssMb={baseW.peak_rss_mb}
            candidatePeakRssMb={candW.peak_rss_mb}
            lineage={profileLineage}
            navigator={navigator}
          />
        </div>
        <CiWaterfallChart
          steps={activeProfile.ci_steps ?? []}
          lineage={profileLineage}
          navigator={navigator}
        />
      </HoloDepthPod>

      {/* 5. CloudFront & Edge Delivery (when present) */}
      {activeEdgeTelemetry && (
        <HoloDepthPod
          layer="L3"
          title="CloudFront & Edge Delivery"
          summary={`POP ${activeEdgeTelemetry.edge_pops[0] ?? 'global'} • Warm p50 ${
            activeEdgeTelemetry.warm_p50_ms != null
              ? `${activeEdgeTelemetry.warm_p50_ms.toFixed(1)}ms`
              : 'n/a'
          } • Cache ${activeEdgeTelemetry.cache_hit_rate_pct.toFixed(0)}%`}
          metricBadge={activeEdgeTelemetry.cloudfront_detected ? 'CLOUDFRONT LIVE' : 'EDGE LIVE'}
          metricTone="cyan"
          depthLevel={depthLevel}
          testId="depth-pod-edge"
        >
        <AwsEdgeTelemetryCard
          edge={activeEdgeTelemetry}
          sourceLabel={edgeSourceLabel}
          lineage={profileLineage}
          navigator={navigator}
          onQueryEdgePromql={
            navigator
              ? () =>
                  navigator.navigate({
                    tab: 'observability',
                    service: activeProfile.app_name,
                    promqlQuery: buildEdgeCachePromql(activeProfile.app_name),
                    unitHint: '',
                    autoRun: true,
                    reason: `Feature Lab Edge Telemetry → PromQL (${activeProfile.app_name})`,
                  })
              : undefined
          }
          onOpenAwsCloud={
            navigator
              ? () =>
                  navigator.navigate({
                    tab: 'aws',
                    focusTierName: selectedTier?.tier_name,
                    reason: `Feature Lab (${activeProfile.app_name}) → AWS Cloud & Edge`,
                  })
              : undefined
          }
        />
        </HoloDepthPod>
      )}

      {/* 6. Host Hardware & Sandbox Calibration */}
      <HoloDepthPod
        layer="L3"
        title="Host Hardware & Sandbox Calibration"
        summary={`${hardware.cpu_model} • ${hardware.physical_cores}P/${hardware.logical_cores}L cores • ${hardware.total_ram_gib.toFixed(0)} GiB RAM • ${hardware.compute_power_index.toFixed(2)}x m7g.xlarge`}
        metricBadge={hardware.machine_tier.toUpperCase()}
        metricTone="gold"
        depthLevel={depthLevel}
        testId="depth-pod-hardware"
      >
      <div className="panel-card hardware-card" data-testid="hardware-telemetry-card">
        <div className="panel-card-header">
          <div>
            <h3 className="panel-card-title">Host Machine Power &amp; Hardware Calibration</h3>
            <p className="panel-card-subtitle">
              Benchmark normalization baseline for local-to-AWS capacity projection
            </p>
          </div>
          <div className="meta-pills">
            <Badge label={hardware.machine_tier} tone="info" />
            <Badge label={`${hardware.os} / ${hardware.arch}`} tone="neutral" />
            <Badge
              label={`${hardware.compute_power_index.toFixed(2)}x vs AWS m7g.xlarge`}
              tone="ok"
            />
          </div>
        </div>

        <div className="hardware-grid">
          <div className="hw-stat-block">
            <div className="hw-label">Processor &amp; Topology</div>
            <div className="hw-primary">{hardware.cpu_model}</div>
            <div className="hw-secondary mono tabular">
              {`${hardware.physical_cores}P / ${hardware.logical_cores}L cores • Host: ${hardware.hostname}`}
            </div>
          </div>

          <div className="hw-stat-block">
            <div className="hw-bar-head">
              <span className="hw-label">Memory Utilization</span>
              <span className="hw-metric mono tabular">
                {`${usedRamGib.toFixed(1)} / ${hardware.total_ram_gib.toFixed(1)} GiB`}
              </span>
            </div>
            <div
              className="util-track"
              role="progressbar"
              aria-valuenow={Math.round(ramPct)}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-label="Host RAM utilization"
            >
              <div className="util-fill util-fill-cyan" style={{ width: `${ramPct.toFixed(1)}%` }} />
            </div>
            <div className="hw-secondary mono tabular">
              {`${hardware.available_ram_gib.toFixed(1)} GiB available • Peak RSS delta ${delta.peak_rss_delta_mb >= 0 ? '+' : ''}${delta.peak_rss_delta_mb.toFixed(1)} MB`}
            </div>
          </div>

          <div className="hw-stat-block">
            <div className="hw-bar-head">
              <span className="hw-label">NVMe Free</span>
              <span className="hw-metric mono tabular">
                {`${hardware.disk_free_gib.toFixed(1)} / ${hardware.disk_total_gib.toFixed(1)} GiB`}
              </span>
            </div>
            <div
              className="util-track"
              role="progressbar"
              aria-valuenow={Math.round(diskPct)}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-label="Host disk usage"
            >
              <div className="util-fill util-fill-emerald" style={{ width: `${diskPct.toFixed(1)}%` }} />
            </div>
            <div className="hw-secondary mono tabular">
              {`Load Avg: ${hardware.load_avg_1m.toFixed(2)} / ${hardware.load_avg_5m.toFixed(2)} / ${hardware.load_avg_15m.toFixed(2)} (1m / 5m / 15m)`}
            </div>
          </div>

          <div className="hw-stat-block">
            <div className="hw-label">Workload Footprint</div>
            <div className="hw-primary mono tabular">
              {`${candW.estimated_cpu_cores_used.toFixed(2)} cores • ${formatNumber(candW.sql_queries_total)} SQL`}
            </div>
            <div className="hw-secondary mono tabular">
              {`SQL delta: ${delta.sql_queries_delta >= 0 ? '+' : ''}${delta.sql_queries_delta} • Error rate: ${(candW.error_rate * 100).toFixed(2)}%`}
            </div>
          </div>
        </div>

        {emulatedTarget && (
          <div
            className={`emulated-target-banner ${emulatedTarget.oom_safe ? 'emulated-target-safe' : 'emulated-target-risk'}`}
            data-testid="emulated-target-banner"
          >
            <div className="emulated-target-head">
              <div className="emulated-target-identity">
                <span className="eyebrow-tag">TARGET SANDBOX EMULATION</span>
                <div className="emulated-target-title-row">
                  <strong className="mono">{emulatedTarget.preset_name}</strong>
                  <span className="emulated-target-spec mono tabular">
                    {`${emulatedTarget.target_vcpus} vCPU / ${formatNumber(emulatedTarget.target_ram_mb)} MiB`}
                  </span>
                </div>
                <p className="emulated-target-desc">
                  Benchmarked under the cheapest AWS / Vercel target envelope — not an unthrottled host workstation.{' '}
                  {emulatedTarget.notes}
                </p>
              </div>
              <div className="meta-pills">
                <Badge label={emulatedTarget.enforcement_mode} tone="info" />
                <Badge
                  label={emulatedTarget.oom_safe ? 'OOM Safe' : 'Near OOM'}
                  tone={emulatedTarget.oom_safe ? 'ok' : 'err'}
                />
              </div>
            </div>
            <div className="emulated-target-meter">
              <div className="hw-bar-head">
                <span className="hw-label">Target Sandbox Memory Utilization</span>
                <span className="hw-metric mono tabular">
                  {`${emulatedTarget.memory_utilization_pct.toFixed(1)}% of ${formatNumber(emulatedTarget.target_ram_mb)} MiB`}
                </span>
              </div>
              <div
                className="util-track"
                role="progressbar"
                aria-valuenow={Math.round(Math.min(100, emulatedTarget.memory_utilization_pct))}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-label="Emulated target memory utilization"
              >
                <div
                  className={`util-fill ${emulatedTarget.oom_safe ? 'util-fill-emerald' : 'util-fill-rose'}`}
                  style={{ width: `${Math.min(100, emulatedTarget.memory_utilization_pct).toFixed(1)}%` }}
                />
              </div>
            </div>
            <div className="journey-action-bar" style={{ marginTop: '0.65rem', marginBottom: 0 }}>
              <span className="journey-action-label">
                {emulatedTarget.oom_safe ? 'Capacity Controls' : 'OOM Remediation'}
              </span>
              <div className="journey-action-buttons">
                <button
                  type="button"
                  className={emulatedTarget.oom_safe ? 'btn-ghost-sm' : 'btn-accent'}
                  onClick={() => jumpToSection('cost')}
                >
                  Resize in AWS Cost Studio ↑
                </button>
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => jumpToSection('build')}
                >
                  Inspect Build &amp; RSS ↑
                </button>
              </div>
            </div>
          </div>
        )}
      </div>
      </HoloDepthPod>
    </section>
  );
}
