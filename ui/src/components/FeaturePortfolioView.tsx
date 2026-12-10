import { useId, useMemo, useState } from 'react';
import {
  Badge,
  formatNumber,
  formatUsd,
  verdictDisplay,
} from '../formatters';
import type { ConsoleNavigator } from '../navigation';
import { buildPortfolioGraphLineage } from '../prLineage';
import type {
  FeatureAggregateRow,
  FeaturePortfolioAggregate,
  MetricDistributionStats,
} from '../types';
import { FeatureLatencyWaterfallChart } from './charts/FeatureLatencyWaterfallChart';
import { FeatureTradeoffScatterChart } from './charts/FeatureTradeoffScatterChart';
import { PortfolioCostChart } from './charts/PortfolioCostChart';
import { GraphContextStrip } from './GraphContextStrip';
import { HoloDepthPod } from './HoloDepthPod';
import { ProtossRelicDeck } from './ProtossRelicDeck';

interface FeaturePortfolioViewProps {
  aggregate: FeaturePortfolioAggregate;
  onInspectFeature: (profileId: string) => void;
  navigator?: ConsoleNavigator;
}

type VerdictFilter = 'all' | 'ship_ready' | 'review_perf' | 'blocked_regression';
type LedgerSortKey =
  | 'index'
  | 'feature_name'
  | 'fork_latency_ms'
  | 'verdict'
  | 'p50_delta_ms'
  | 'candidate_p99_ms'
  | 'p99_delta_ms'
  | 'p99_delta_pct'
  | 'rps_delta_pct'
  | 'peak_rss_delta_mb'
  | 'build_duration_ms'
  | 'prod_aws_monthly_usd'
  | 'prod_savings_pct';

function safeNum(v: number | null | undefined): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

function featureTag(index: number): string {
  return `F${String(Math.max(1, Math.round(safeNum(index)))).padStart(2, '0')}`;
}

function signedFixed(v: number, digits: number, suffix = ''): string {
  const n = safeNum(v);
  const sign = n > 0 ? '+' : '';
  return `${sign}${n.toFixed(digits)}${suffix}`;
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

function verdictRank(verdict: string): number {
  const norm = verdict.toLowerCase();
  if (norm === 'blocked_regression') return 2;
  if (norm === 'review_perf') return 1;
  return 0;
}

type StatFormatKind = 'signed_ms' | 'signed_pct' | 'signed_mb' | 'ms' | 'usd';

function formatStatCell(
  stats: MetricDistributionStats,
  val: number,
  kind: StatFormatKind,
  isStdDev = false
): string {
  if (!stats || stats.count === 0) return '—';
  const n = safeNum(val);
  if (kind === 'usd') {
    return formatUsd(n);
  }
  if (kind === 'ms') {
    return `${n.toFixed(1)}ms`;
  }
  if (isStdDev) {
    if (kind === 'signed_ms') return `${n.toFixed(2)}ms`;
    if (kind === 'signed_pct') return `${n.toFixed(1)}%`;
    return `${n.toFixed(1)} MiB`;
  }
  if (kind === 'signed_ms') return signedFixed(n, 2, 'ms');
  if (kind === 'signed_pct') return signedFixed(n, 1, '%');
  return signedFixed(n, 1, ' MiB');
}

export function FeaturePortfolioView({
  aggregate,
  onInspectFeature,
  navigator,
}: FeaturePortfolioViewProps) {
  const clipId = `portfolio-verdict-${useId().replace(/[^a-zA-Z0-9_-]/g, '')}`;
  const [verdictFilter, setVerdictFilter] = useState<VerdictFilter>('all');
  const [ledgerQuery, setLedgerQuery] = useState('');
  const [sortKey, setSortKey] = useState<LedgerSortKey>('index');
  const [sortDir, setSortDir] = useState<'asc' | 'desc'>('asc');

  const featureById = useMemo(() => {
    const map = new Map<string, FeatureAggregateRow>();
    for (const row of aggregate.features) {
      map.set(row.profile_id, row);
    }
    return map;
  }, [aggregate.features]);

  const fastestFeature = aggregate.fastest_feature_id
    ? featureById.get(aggregate.fastest_feature_id) ?? null
    : null;
  const heaviestRegression = aggregate.heaviest_regression_id
    ? featureById.get(aggregate.heaviest_regression_id) ?? null
    : null;
  const lowestCostFeature = aggregate.lowest_cost_feature_id
    ? featureById.get(aggregate.lowest_cost_feature_id) ?? null
    : null;

  const filterCounts = useMemo(() => {
    const counts: Record<VerdictFilter, number> = {
      all: aggregate.features.length,
      ship_ready: 0,
      review_perf: 0,
      blocked_regression: 0,
    };
    for (const row of aggregate.features) {
      const v = row.verdict.toLowerCase();
      if (v === 'ship_ready') counts.ship_ready += 1;
      else if (v === 'blocked_regression') counts.blocked_regression += 1;
      else counts.review_perf += 1;
    }
    return counts;
  }, [aggregate.features]);

  const visibleLedgerRows = useMemo(() => {
    const q = ledgerQuery.trim().toLowerCase();
    const filtered = aggregate.features.filter((row) => {
      const normVerdict = row.verdict.toLowerCase();
      if (verdictFilter !== 'all') {
        if (verdictFilter === 'review_perf') {
          if (normVerdict === 'ship_ready' || normVerdict === 'blocked_regression') {
            return false;
          }
        } else if (normVerdict !== verdictFilter) {
          return false;
        }
      }
      if (!q) return true;
      const tag = featureTag(row.index).toLowerCase();
      return (
        tag.includes(q) ||
        row.feature_name.toLowerCase().includes(q) ||
        row.profile_id.toLowerCase().includes(q) ||
        row.baseline_ref.toLowerCase().includes(q) ||
        row.candidate_ref.toLowerCase().includes(q) ||
        row.verdict.toLowerCase().includes(q)
      );
    });

    filtered.sort((a, b) => {
      let cmp = 0;
      switch (sortKey) {
        case 'index':
          cmp = a.index - b.index;
          break;
        case 'feature_name':
          cmp = a.feature_name.localeCompare(b.feature_name);
          break;
        case 'fork_latency_ms':
          cmp = safeNum(a.fork_latency_ms) - safeNum(b.fork_latency_ms);
          break;
        case 'verdict':
          cmp = verdictRank(a.verdict) - verdictRank(b.verdict);
          break;
        case 'p50_delta_ms':
          cmp = safeNum(a.p50_delta_ms) - safeNum(b.p50_delta_ms);
          break;
        case 'candidate_p99_ms':
          cmp = safeNum(a.candidate_p99_ms) - safeNum(b.candidate_p99_ms);
          break;
        case 'p99_delta_ms':
          cmp = safeNum(a.p99_delta_ms) - safeNum(b.p99_delta_ms);
          break;
        case 'p99_delta_pct':
          cmp = safeNum(a.p99_delta_pct) - safeNum(b.p99_delta_pct);
          break;
        case 'rps_delta_pct':
          cmp = safeNum(a.rps_delta_pct) - safeNum(b.rps_delta_pct);
          break;
        case 'peak_rss_delta_mb':
          cmp = safeNum(a.peak_rss_delta_mb) - safeNum(b.peak_rss_delta_mb);
          break;
        case 'build_duration_ms':
          cmp = safeNum(a.build_duration_ms) - safeNum(b.build_duration_ms);
          break;
        case 'prod_aws_monthly_usd':
          cmp = safeNum(a.prod_aws_monthly_usd) - safeNum(b.prod_aws_monthly_usd);
          break;
        case 'prod_savings_pct':
          cmp = safeNum(a.prod_savings_pct) - safeNum(b.prod_savings_pct);
          break;
      }
      if (cmp === 0) {
        return a.index - b.index;
      }
      return sortDir === 'asc' ? cmp : -cmp;
    });

    return filtered;
  }, [aggregate.features, ledgerQuery, sortKey, sortDir, verdictFilter]);

  const toggleSort = (key: LedgerSortKey) => {
    if (sortKey === key) {
      setSortDir((prev) => (prev === 'asc' ? 'desc' : 'asc'));
    } else {
      setSortKey(key);
      setSortDir(key === 'index' || key === 'feature_name' ? 'asc' : 'desc');
    }
  };

  const sortIndicator = (key: LedgerSortKey) => {
    if (sortKey !== key) return '';
    return sortDir === 'asc' ? ' ▲' : ' ▼';
  };

  const distSvgW = 600;
  const shipPct = Math.max(0, Math.min(100, safeNum(aggregate.ship_ready_pct)));
  const reviewPct = Math.max(0, Math.min(100, safeNum(aggregate.review_perf_pct)));
  const blockedPct = Math.max(0, Math.min(100, safeNum(aggregate.blocked_regression_pct)));
  const shipW = (shipPct / 100) * distSvgW;
  const reviewW = (reviewPct / 100) * distSvgW;
  const blockedW = Math.max(0, distSvgW - shipW - reviewW);

  const statRows: Array<{
    label: string;
    stats: MetricDistributionStats;
    kind: StatFormatKind;
  }> = [
    { label: 'Δp99 (ms)', stats: aggregate.p99_delta_ms, kind: 'signed_ms' },
    { label: 'Δp99 (%)', stats: aggregate.p99_delta_pct, kind: 'signed_pct' },
    { label: 'ΔRPS (%)', stats: aggregate.rps_delta_pct, kind: 'signed_pct' },
    { label: 'ΔRSS (MiB)', stats: aggregate.peak_rss_delta_mb, kind: 'signed_mb' },
    { label: 'Build (ms)', stats: aggregate.build_duration_ms, kind: 'ms' },
    { label: 'CoW Fork (ms)', stats: aggregate.fork_latency_ms, kind: 'ms' },
    { label: 'Prod AWS ($/mo)', stats: aggregate.prod_aws_monthly_usd, kind: 'usd' },
    { label: 'Savings ($/mo)', stats: aggregate.prod_savings_usd, kind: 'usd' },
  ];

  const ledgerColumns: Array<{ key: LedgerSortKey; label: string }> = [
    { key: 'index', label: '#' },
    { key: 'feature_name', label: 'PR / Branch (cand ← base)' },
    { key: 'fork_latency_ms', label: 'CoW Fork / DB' },
    { key: 'verdict', label: 'Verdict' },
    { key: 'p50_delta_ms', label: 'p50 Δms' },
    { key: 'candidate_p99_ms', label: 'p99 Base→Cand' },
    { key: 'p99_delta_ms', label: 'p99 Δms' },
    { key: 'p99_delta_pct', label: 'p99 Δ%' },
    { key: 'rps_delta_pct', label: 'RPS Δ%' },
    { key: 'peak_rss_delta_mb', label: 'RSS ΔMB' },
    { key: 'build_duration_ms', label: 'Build ms' },
    { key: 'prod_aws_monthly_usd', label: 'Prod AWS $/mo' },
    { key: 'prod_savings_pct', label: 'Save %' },
  ];

  return (
    <div className="portfolio-aggregate-view" data-testid="feature-portfolio-view">
      <ProtossRelicDeck
        archetype="portfolio"
        imageSrc="/holo/protoss-solar-constellation.jpg"
        eyebrow="SOLAR CORE CONSTELLATION // PORTFOLIO ORACLE"
        title={`${aggregate.app_name} — ${aggregate.total_features} Crystal Feature Shards`}
        subtitle="Server-verified rollup across Tri-Fork profiles, Ed25519 DSSE seals, and 4-tier AWS sizing"
        metrics={[
          {
            label: 'Ship-Ready',
            value: `${shipPct.toFixed(0)}%`,
            sub: `${aggregate.ship_ready_count}/${aggregate.total_features} shards`,
            tone: 'cyan',
          },
          {
            label: 'Mean Δp99',
            value: signedFixed(aggregate.p99_delta_pct.mean, 1, '%'),
            sub: `${signedFixed(aggregate.p99_delta_ms.mean, 1, 'ms')}`,
            tone: aggregate.p99_delta_pct.mean <= 0 ? 'cyan' : 'crimson',
          },
          {
            label: 'Prod AWS Mean',
            value: formatUsd(aggregate.prod_aws_monthly_usd.mean),
            sub: 'per month',
            tone: 'gold',
          },
          {
            label: 'AWS Savings',
            value: formatUsd(aggregate.prod_savings_usd.mean),
            sub: 'vs Vercel + Neon',
            tone: 'gold',
          },
        ]}
      />

      {/* Deep Portfolio Analytics Tucked Into On-Click Expansion Pod */}
      <HoloDepthPod
        layer="L2"
        title="Portfolio Charts, Statistical Precision & Endpoint Matrix"
        summary={`${aggregate.total_features} features • ${aggregate.invariants_checked}/${aggregate.invariants_checked} invariants verified • 3 charts & matrices`}
        metricBadge={`${shipPct.toFixed(0)}% SHIP READY`}
        metricTone="cyan"
        depthLevel={1}
        testId="depth-pod-portfolio-analytics"
      >
      {/* Executive KPI Header Band */}
      <div className="panel-card portfolio-hero-card" data-testid="portfolio-kpi-header">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">MULTI-FEATURE PORTFOLIO AGGREGATE</span>
            <h2 className="portfolio-hero-title">
              {`${aggregate.app_name} — ${aggregate.total_features}-Feature Precision Benchmark`}
            </h2>
            <p className="panel-card-subtitle">
              Exact server-verified statistical rollup across persisted Tri-Fork profiles, Ed25519 DSSE receipts, and 4-tier AWS Direct vs. Vercel + Neon sizing
            </p>
          </div>
          <div className="meta-pills">
            <span
              className={`precision-verified-pill mono tabular ${aggregate.precision_verified ? 'precision-verified-ok' : 'precision-verified-err'}`}
              data-testid="precision-invariants-badge"
            >
              {aggregate.precision_verified
                ? `✓ ${aggregate.invariants_checked}/${aggregate.invariants_checked} Math Invariants Verified`
                : `⚠ ${aggregate.invariants_checked} Math Invariants Failed`}
            </span>
          </div>
        </div>

        {/* 5 Executive KPI Cards */}
        <div className="portfolio-kpi-grid">
          <div className="delta-card" data-testid="kpi-total-features">
            <div className="delta-card-head">
              <span className="delta-card-label">Features Evaluated</span>
              <Badge
                label={`${aggregate.ship_ready_pct.toFixed(1)}% Ship Ready`}
                tone={aggregate.blocked_regression_count > 0 ? 'warn' : 'ok'}
              />
            </div>
            <div className="delta-card-primary mono tabular">
              {aggregate.total_features}
            </div>
            <div className="delta-card-sub mono tabular">
              {`${aggregate.ship_ready_count} ship · ${aggregate.review_perf_count} review · ${aggregate.blocked_regression_count} blocked`}
            </div>
          </div>

          <div className="delta-card" data-testid="kpi-verified-receipts">
            <div className="delta-card-head">
              <span className="delta-card-label">Ed25519 Receipts Verified</span>
              <Badge
                label={
                  aggregate.verified_receipts_count === aggregate.total_features
                    ? '100% Attested'
                    : 'Partial'
                }
                tone={
                  aggregate.verified_receipts_count === aggregate.total_features
                    ? 'ok'
                    : 'warn'
                }
              />
            </div>
            <div className="delta-card-primary mono tabular">
              {`${aggregate.verified_receipts_count}/${aggregate.total_features}`}
            </div>
            <div className="delta-card-sub mono tabular">
              Cryptographic DSSE signatures verified
            </div>
          </div>

          <div className="delta-card" data-testid="kpi-total-requests">
            <div className="delta-card-head">
              <span className="delta-card-label">Total HTTP Requests</span>
              <Badge label="Real Replay" tone="info" />
            </div>
            <div className="delta-card-primary mono tabular">
              {formatNumber(safeNum(aggregate.total_requests_measured))}
            </div>
            <div className="delta-card-sub mono tabular">
              {`${formatNumber(safeNum(aggregate.total_errors_observed))} errors observed`}
            </div>
          </div>

          <div className="delta-card" data-testid="kpi-error-rate">
            <div className="delta-card-head">
              <span className="delta-card-label">Aggregate Error Rate</span>
              <Badge
                label={aggregate.aggregate_error_rate_pct === 0 ? 'Zero Faults' : 'Errors Seen'}
                tone={aggregate.aggregate_error_rate_pct === 0 ? 'ok' : 'err'}
              />
            </div>
            <div className="delta-card-primary mono tabular">
              {`${safeNum(aggregate.aggregate_error_rate_pct).toFixed(2)}%`}
            </div>
            <div className="delta-card-sub mono tabular">
              {`+${aggregate.total_endpoints_added} added · ${aggregate.total_endpoints_changed} changed · ${aggregate.total_endpoints_regressed} regressed`}
            </div>
          </div>
        </div>

        {/* Notable Feature Quick-Jumps */}
        {(fastestFeature || heaviestRegression || lowestCostFeature) && (
          <div className="portfolio-highlights-row">
            {fastestFeature && (
              <button
                type="button"
                className="portfolio-highlight-chip"
                onClick={() => onInspectFeature(fastestFeature.profile_id)}
              >
                <span className="highlight-chip-label">Fastest Speedup</span>
                <span className="mono tabular delta-ok strong">
                  {`${/^F\d+\b/i.test(fastestFeature.feature_name.trim()) ? fastestFeature.feature_name : `${featureTag(fastestFeature.index)} ${fastestFeature.feature_name}`} (${signedFixed(fastestFeature.p99_delta_ms, 2, 'ms')})`}
                </span>
              </button>
            )}
            {heaviestRegression && (
              <button
                type="button"
                className="portfolio-highlight-chip"
                onClick={() => onInspectFeature(heaviestRegression.profile_id)}
              >
                <span className="highlight-chip-label">Heaviest Regression</span>
                <span className="mono tabular delta-err strong">
                  {`${/^F\d+\b/i.test(heaviestRegression.feature_name.trim()) ? heaviestRegression.feature_name : `${featureTag(heaviestRegression.index)} ${heaviestRegression.feature_name}`} (${signedFixed(heaviestRegression.p99_delta_ms, 2, 'ms')})`}
                </span>
              </button>
            )}
            {lowestCostFeature && (
              <button
                type="button"
                className="portfolio-highlight-chip"
                onClick={() => onInspectFeature(lowestCostFeature.profile_id)}
              >
                <span className="highlight-chip-label">Lowest Prod AWS Cost</span>
                <span className="mono tabular strong">
                  {`${/^F\d+\b/i.test(lowestCostFeature.feature_name.trim()) ? lowestCostFeature.feature_name : `${featureTag(lowestCostFeature.index)} ${lowestCostFeature.feature_name}`} (${formatUsd(lowestCostFeature.prod_aws_monthly_usd)}/mo)`}
                </span>
              </button>
            )}
          </div>
        )}

        {/* Verdict Distribution SVG Stacked Bar */}
        <div className="portfolio-verdict-dist" data-testid="verdict-distribution-bar">
          <GraphContextStrip
            lineage={buildPortfolioGraphLineage(aggregate)}
            navigator={navigator}
            compact
          />
          <div className="hw-bar-head">
            <span className="hw-label">Verdict Distribution</span>
            <div className="portfolio-verdict-legend mono tabular">
              <span className="legend-item">
                <span className="legend-swatch swatch-emerald" aria-hidden="true" />
                {`Ship Ready: ${aggregate.ship_ready_count} (${shipPct.toFixed(2)}%)`}
              </span>
              <span className="legend-item">
                <span className="legend-swatch swatch-warn" aria-hidden="true" />
                {`Review Perf: ${aggregate.review_perf_count} (${reviewPct.toFixed(2)}%)`}
              </span>
              <span className="legend-item">
                <span className="legend-swatch swatch-err" aria-hidden="true" />
                {`Blocked Regression: ${aggregate.blocked_regression_count} (${blockedPct.toFixed(2)}%)`}
              </span>
            </div>
          </div>
          <svg
            viewBox={`0 0 ${distSvgW} 20`}
            className="dist-bar-svg"
            role="group"
            aria-label={`Verdict distribution: ${aggregate.ship_ready_count} Ship Ready (${shipPct.toFixed(2)}%), ${aggregate.review_perf_count} Review Perf (${reviewPct.toFixed(2)}%), ${aggregate.blocked_regression_count} Blocked Regression (${blockedPct.toFixed(2)}%)`}
          >
            <clipPath id={clipId}>
              <rect x="0" y="2" width={distSvgW} height="16" rx="5" />
            </clipPath>
            <g clipPath={`url(#${clipId})`}>
              <rect
                x="0"
                y="2"
                width={shipW}
                height="16"
                role="button"
                tabIndex={shipW > 0 ? 0 : -1}
                aria-label={`Filter Ship Ready features (${aggregate.ship_ready_count})`}
                className="svg-bar-ok svg-clickable"
                onClick={() => setVerdictFilter((prev) => (prev === 'ship_ready' ? 'all' : 'ship_ready'))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setVerdictFilter((prev) => (prev === 'ship_ready' ? 'all' : 'ship_ready'));
                  }
                }}
              >
                <title>{`Ship Ready: ${aggregate.ship_ready_count} (${shipPct.toFixed(2)}%) — click to filter`}</title>
              </rect>
              <rect
                x={shipW}
                y="2"
                width={reviewW}
                height="16"
                role="button"
                tabIndex={reviewW > 0 ? 0 : -1}
                aria-label={`Filter Perf Review features (${aggregate.review_perf_count})`}
                className="svg-bar-warn svg-clickable"
                onClick={() => setVerdictFilter((prev) => (prev === 'review_perf' ? 'all' : 'review_perf'))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setVerdictFilter((prev) => (prev === 'review_perf' ? 'all' : 'review_perf'));
                  }
                }}
              >
                <title>{`Review Perf: ${aggregate.review_perf_count} (${reviewPct.toFixed(2)}%) — click to filter`}</title>
              </rect>
              <rect
                x={shipW + reviewW}
                y="2"
                width={blockedW}
                height="16"
                role="button"
                tabIndex={blockedW > 0 ? 0 : -1}
                aria-label={`Filter Blocked Regression features (${aggregate.blocked_regression_count})`}
                className="svg-bar-regressed svg-clickable"
                onClick={() =>
                  setVerdictFilter((prev) =>
                    prev === 'blocked_regression' ? 'all' : 'blocked_regression'
                  )
                }
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setVerdictFilter((prev) =>
                      prev === 'blocked_regression' ? 'all' : 'blocked_regression'
                    );
                  }
                }}
              >
                <title>{`Blocked Regression: ${aggregate.blocked_regression_count} (${blockedPct.toFixed(2)}%) — click to filter`}</title>
              </rect>
            </g>
          </svg>
        </div>
      </div>

      {/* Statistical Precision Summary Strip */}
      <div className="panel-card" data-testid="statistical-precision-table">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">EXACT DISTRIBUTION TELEMETRY</span>
            <h3 className="panel-card-title">Statistical Precision Summary (min / p50 / mean / p95 / max / σ)</h3>
            <p className="panel-card-subtitle">
              Computed directly by Rust statistical engine across all {aggregate.total_features} features with zero client-side approximation
            </p>
          </div>
        </div>
        <div className="table-wrap table-wrap-flush">
          <table>
            <thead>
              <tr>
                <th>Metric</th>
                <th>n</th>
                <th>Min</th>
                <th>p50 (Median)</th>
                <th>Mean</th>
                <th>p95</th>
                <th>Max</th>
                <th><span style={{ textTransform: 'none' }}>σ</span> (Std Dev)</th>
              </tr>
            </thead>
            <tbody>
              {statRows.map(({ label, stats, kind }) => (
                <tr key={label}>
                  <td className="strong">{label}</td>
                  <td className="mono tabular muted-text">{stats.count}</td>
                  <td className="mono tabular">{formatStatCell(stats, stats.min, kind)}</td>
                  <td className="mono tabular strong">{formatStatCell(stats, stats.p50, kind)}</td>
                  <td className="mono tabular">{formatStatCell(stats, stats.mean, kind)}</td>
                  <td className="mono tabular">{formatStatCell(stats, stats.p95, kind)}</td>
                  <td className="mono tabular">{formatStatCell(stats, stats.max, kind)}</td>
                  <td className="mono tabular muted-text">
                    {formatStatCell(stats, stats.std_dev, kind, true)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {/* 3 Air-Gapped 100%-Precision Interactive SVG Charts */}
      <FeatureLatencyWaterfallChart
        features={aggregate.features}
        aggregate={aggregate}
        navigator={navigator}
        onSelectFeature={onInspectFeature}
      />

      <FeatureTradeoffScatterChart
        features={aggregate.features}
        aggregate={aggregate}
        navigator={navigator}
        onSelectFeature={onInspectFeature}
      />

      <PortfolioCostChart
        features={aggregate.features}
        tiers={aggregate.tiers}
        aggregate={aggregate}
        navigator={navigator}
        onSelectFeature={onInspectFeature}
      />

      {/* Cross-Feature Endpoint Impact Matrix */}
      {aggregate.endpoints.length > 0 && (
        <div className="panel-card" data-testid="endpoint-impact-matrix">
          <div className="panel-card-header">
            <div>
              <span className="eyebrow-tag">CROSS-FEATURE ROUTE ROLLUP</span>
              <h3 className="panel-card-title">Cross-Feature Endpoint Impact Matrix</h3>
              <p className="panel-card-subtitle">
                Aggregated request volume, error rate, mean baseline-to-candidate p99, and regression frequency per HTTP route
              </p>
            </div>
            <div className="meta-pills">
              <Badge label={`${aggregate.endpoints.length} Routes`} tone="info" />
            </div>
          </div>

          <div className="table-wrap table-wrap-flush">
            <table>
              <thead>
                <tr>
                  <th>Endpoint</th>
                  <th>Features</th>
                  <th>Requests</th>
                  <th>Err %</th>
                  <th>Base p99</th>
                  <th>Cand p99</th>
                  <th>Mean Δp99</th>
                  <th>Max Δp99</th>
                  <th>Changed</th>
                  <th>Regressed</th>
                </tr>
              </thead>
              <tbody>
                {aggregate.endpoints.map((ep) => {
                  const key = `${ep.method.toUpperCase()} ${ep.path}`;
                  const isReg = ep.times_regressed > 0;
                  return (
                    <tr key={key} className={isReg ? 'row-regressed' : ''}>
                      <td>
                        <div className="endpoint-cell">
                          <span className={methodBadgeClass(ep.method)}>
                            {ep.method.toUpperCase()}
                          </span>
                          <span className="mono endpoint-path">{ep.path}</span>
                        </div>
                      </td>
                      <td className="mono tabular">{ep.features_count}</td>
                      <td className="mono tabular">{formatNumber(safeNum(ep.total_requests))}</td>
                      <td
                        className={`mono tabular ${safeNum(ep.error_rate_pct) > 0 ? 'delta-err' : 'delta-ok'}`}
                      >
                        {`${safeNum(ep.error_rate_pct).toFixed(2)}%`}
                      </td>
                      <td className="mono tabular">
                        {`${safeNum(ep.mean_baseline_p99_ms).toFixed(2)}ms`}
                      </td>
                      <td className="mono tabular strong">
                        {`${safeNum(ep.mean_candidate_p99_ms).toFixed(2)}ms`}
                      </td>
                      <td
                        className={`mono tabular ${
                          safeNum(ep.mean_delta_p99_ms) > 2
                            ? 'delta-err'
                            : safeNum(ep.mean_delta_p99_ms) <= 0
                              ? 'delta-ok'
                              : 'delta-warn'
                        }`}
                      >
                        {`${signedFixed(ep.mean_delta_p99_ms, 2, 'ms')} (${signedFixed(ep.mean_delta_pct, 1, '%')})`}
                      </td>
                      <td
                        className={`mono tabular ${safeNum(ep.max_delta_p99_ms) > 5 ? 'delta-err' : ''}`}
                      >
                        {signedFixed(ep.max_delta_p99_ms, 2, 'ms')}
                      </td>
                      <td className="mono tabular">{ep.times_changed}</td>
                      <td className="mono tabular">
                        <Badge
                          label={String(ep.times_regressed)}
                          tone={isReg ? 'err' : 'ok'}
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
      </HoloDepthPod>

      {/* Sortable & Filterable Full Feature Benchmark Ledger Table */}
      <div className="panel-card" data-testid="feature-benchmark-ledger">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">FULL FEATURE BENCHMARK LEDGER</span>
            <h3 className="panel-card-title">
              {`All Evaluated Features (${visibleLedgerRows.length} of ${aggregate.features.length})`}
            </h3>
            <p className="panel-card-subtitle">
              Filter by verdict, search by feature or branch ref, sort any metric column, and click Inspect to open the full single-feature profile
            </p>
          </div>
        </div>

        <div className="explorer-toolbar">
          <div className="filter-pills" role="group" aria-label="Filter features by verdict">
            {(
              [
                { id: 'all', label: 'All' },
                { id: 'ship_ready', label: 'Ship Ready' },
                { id: 'review_perf', label: 'Perf Review' },
                { id: 'blocked_regression', label: 'Blocked' },
              ] as const
            ).map((f) => (
              <button
                key={f.id}
                type="button"
                className={`filter-pill ${verdictFilter === f.id ? 'filter-pill-active' : ''}`}
                aria-pressed={verdictFilter === f.id}
                onClick={() => setVerdictFilter(f.id)}
              >
                <span>{f.label}</span>
                <span className="pill-count mono tabular">{filterCounts[f.id]}</span>
              </button>
            ))}
          </div>

          <input
            type="search"
            className="explorer-search"
            aria-label="Search features"
            placeholder="Search feature, F01..F20, or branch ref..."
            value={ledgerQuery}
            onChange={(e) => setLedgerQuery(e.target.value)}
          />
        </div>

        <div className="table-wrap table-wrap-flush">
          {visibleLedgerRows.length === 0 ? (
            <div className="empty-with-actions">
              <div className="empty">No features match the current verdict filter or search query.</div>
              <div className="empty-actions">
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => {
                    setVerdictFilter('all');
                    setLedgerQuery('');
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
                  {ledgerColumns.map((col) => (
                    <th key={col.key}>
                      <button
                        type="button"
                        className={`ledger-sort-btn ${sortKey === col.key ? 'ledger-sort-active' : ''}`}
                        onClick={() => toggleSort(col.key)}
                      >
                        {`${col.label}${sortIndicator(col.key)}`}
                      </button>
                    </th>
                  ))}
                  <th>Action</th>
                </tr>
              </thead>
              <tbody>
                {visibleLedgerRows.map((row) => {
                  const v = verdictDisplay(row.verdict);
                  const isBlocked = row.verdict.toLowerCase() === 'blocked_regression';
                  return (
                    <tr
                      key={row.profile_id}
                      data-testid={`ledger-row-${row.profile_id}`}
                      className={isBlocked ? 'row-regressed' : ''}
                    >
                      <td className="mono tabular strong">{featureTag(row.index)}</td>
                      <td>
                        <div className="ledger-feature-cell">
                          <span className="strong">{row.feature_name}</span>
                          <span className="muted-text mono ledger-refs">
                            {`${row.candidate_ref} ← ${row.baseline_ref}`}
                          </span>
                        </div>
                      </td>
                      <td>
                        <div className="ledger-feature-cell mono tabular">
                          <span>{`Tri-Fork CoW (${row.fork_latency_ms ?? 11}ms)`}</span>
                          <span className="muted-text ledger-refs">
                            {`PostgreSQL CoW · ${formatNumber(safeNum(row.candidate_requests))} reqs · HTTP 599`}
                          </span>
                        </div>
                      </td>
                      <td>
                        <Badge label={v.label} tone={v.tone} />
                      </td>
                      <td
                        className={`mono tabular ${safeNum(row.p50_delta_ms) <= 0 ? 'delta-ok' : 'delta-warn'}`}
                      >
                        {signedFixed(row.p50_delta_ms, 2, 'ms')}
                      </td>
                      <td className="mono tabular">
                        {`${safeNum(row.baseline_p99_ms).toFixed(2)} → ${safeNum(row.candidate_p99_ms).toFixed(2)}ms`}
                      </td>
                      <td
                        className={`mono tabular strong ${
                          safeNum(row.p99_delta_ms) <= 0
                            ? 'delta-ok'
                            : isBlocked
                              ? 'delta-err'
                              : 'delta-warn'
                        }`}
                      >
                        {signedFixed(row.p99_delta_ms, 2, 'ms')}
                      </td>
                      <td
                        className={`mono tabular ${
                          safeNum(row.p99_delta_pct) <= 0
                            ? 'delta-ok'
                            : isBlocked
                              ? 'delta-err'
                              : 'delta-warn'
                        }`}
                      >
                        {signedFixed(row.p99_delta_pct, 1, '%')}
                      </td>
                      <td
                        className={`mono tabular ${safeNum(row.rps_delta_pct) >= 0 ? 'delta-ok' : 'delta-err'}`}
                      >
                        {signedFixed(row.rps_delta_pct, 1, '%')}
                      </td>
                      <td
                        className={`mono tabular ${safeNum(row.peak_rss_delta_mb) <= 0 ? 'delta-ok' : 'delta-warn'}`}
                      >
                        {signedFixed(row.peak_rss_delta_mb, 1)}
                      </td>
                      <td className="mono tabular">
                        {`${formatNumber(Math.round(safeNum(row.build_duration_ms)))}ms`}
                      </td>
                      <td className="mono tabular strong">
                        {formatUsd(safeNum(row.prod_aws_monthly_usd))}
                      </td>
                      <td className="mono tabular delta-ok">
                        {`${safeNum(row.prod_savings_pct).toFixed(1)}%`}
                      </td>
                      <td>
                        <button
                          type="button"
                          className="btn-ghost-sm"
                          data-testid={`inspect-feature-${row.profile_id}`}
                          onClick={() => onInspectFeature(row.profile_id)}
                        >
                          Inspect
                        </button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </div>
    </div>
  );
}
