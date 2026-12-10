import { useMemo, useState } from 'react';
import { Badge, formatNumber, verdictDisplay } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import { buildPortfolioGraphLineage, type GraphLineageContext } from '../../prLineage';
import type { FeatureAggregateRow, FeaturePortfolioAggregate } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface FeatureLatencyWaterfallChartProps {
  features: FeatureAggregateRow[];
  aggregate?: FeaturePortfolioAggregate;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onSelectFeature?: (profileId: string) => void;
}

type WaterfallUnit = 'ms' | 'pct';
type WaterfallSort = 'order' | 'impact';

function safeNum(v: number | null | undefined): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

function signedMs(v: number): string {
  const n = safeNum(v);
  const sign = n > 0 ? '+' : '';
  return `${sign}${n.toFixed(2)}ms`;
}

function signedPct(v: number): string {
  const n = safeNum(v);
  const sign = n > 0 ? '+' : '';
  return `${sign}${n.toFixed(1)}%`;
}

function featureTag(index: number): string {
  return `F${String(Math.max(1, Math.round(safeNum(index)))).padStart(2, '0')}`;
}

function featureDisplayName(index: number, name: string): string {
  const tag = featureTag(index);
  if (/^F\d+\b/i.test(name.trim())) {
    return name.trim();
  }
  return `${tag} ${name.trim()}`;
}

function truncateFeature(index: number, name: string, maxLen = 28): string {
  const full = featureDisplayName(index, name);
  if (full.length <= maxLen) return full;
  return `${full.slice(0, maxLen - 1)}…`;
}

function barClassForFeature(row: FeatureAggregateRow): string {
  if (safeNum(row.p99_delta_ms) <= 0) {
    return 'svg-bar-ok';
  }
  const verdict = row.verdict.toLowerCase();
  if (verdict === 'blocked_regression') {
    return 'svg-bar-regressed';
  }
  return 'svg-bar-warn';
}

function deltaTextClass(row: FeatureAggregateRow): string {
  if (safeNum(row.p99_delta_ms) <= 0) {
    return 'svg-delta-ok';
  }
  const verdict = row.verdict.toLowerCase();
  if (verdict === 'blocked_regression') {
    return 'svg-delta-err';
  }
  return 'svg-delta-warn';
}

function formatAxisTick(value: number, unit: WaterfallUnit): string {
  if (Math.abs(value) < 0.005) {
    return unit === 'ms' ? '0.0ms' : '0.0%';
  }
  const sign = value > 0 ? '+' : '';
  if (unit === 'pct') {
    return `${sign}${value.toFixed(0)}%`;
  }
  return Math.abs(value) >= 100
    ? `${sign}${Math.round(value)}ms`
    : `${sign}${value.toFixed(1)}ms`;
}

function buildStandaloneFeaturesLineage(
  features: FeatureAggregateRow[],
  hovered: FeatureAggregateRow | null
): GraphLineageContext {
  if (hovered) {
    const forkMs = hovered.fork_latency_ms ?? 11;
    return {
      pr: `${featureTag(hovered.index)} (${hovered.candidate_ref} ← ${hovered.baseline_ref})`,
      environment: 'AWS 4-Tier Sizing · Sealed HTTP 599 Replay',
      fork: `Tri-Fork CoW (${forkMs}ms clone) · Base-A / Base-B / Candidate`,
      database: `PostgreSQL CoW Twin + RDS Sizing (${formatNumber(safeNum(hovered.candidate_requests))} replay reqs)`,
      profileId: hovered.profile_id,
    };
  }
  const shipCount = features.filter((f) => f.verdict.toLowerCase() === 'ship_ready').length;
  const blockedCount = features.filter(
    (f) => f.verdict.toLowerCase() === 'blocked_regression'
  ).length;
  const totalReqs = features.reduce(
    (acc, f) => acc + safeNum(f.baseline_requests) + safeNum(f.candidate_requests),
    0
  );
  return {
    pr: `${features.length} PR Branches Tested (${shipCount} pass · ${blockedCount} blocked)`,
    environment: 'Hardware-Normalized Sandbox + AWS Sizing · Sealed HTTP 599',
    fork: `${features.length} Tri-Fork CoW Suites (Base-A / Base-B / Candidate)`,
    database: `Isolated PostgreSQL CoW Clones + RDS Sizing (${formatNumber(totalReqs)} total replay reqs)`,
  };
}

export function FeatureLatencyWaterfallChart({
  features,
  aggregate,
  lineage,
  navigator,
  onSelectFeature,
}: FeatureLatencyWaterfallChartProps) {
  const [unit, setUnit] = useState<WaterfallUnit>('ms');
  const [sortMode, setSortMode] = useState<WaterfallSort>('order');
  const [hoveredProfileId, setHoveredProfileId] = useState<string | null>(null);

  const sorted = useMemo(() => {
    const copy = [...features];
    if (sortMode === 'impact') {
      copy.sort((a, b) => {
        const va = unit === 'ms' ? safeNum(a.p99_delta_ms) : safeNum(a.p99_delta_pct);
        const vb = unit === 'ms' ? safeNum(b.p99_delta_ms) : safeNum(b.p99_delta_pct);
        if (vb !== va) return vb - va;
        return a.index - b.index;
      });
    } else {
      copy.sort((a, b) => a.index - b.index);
    }
    return copy;
  }, [features, sortMode, unit]);

  if (sorted.length === 0) {
    return null;
  }

  const values = sorted.map((row) =>
    unit === 'ms' ? safeNum(row.p99_delta_ms) : safeNum(row.p99_delta_pct)
  );
  const rawMin = Math.min(0, ...values);
  const rawMax = Math.max(0, ...values);
  const maxSpan = Math.max(Math.abs(rawMin), Math.abs(rawMax), 1);

  const domainMin = rawMin < 0 ? rawMin * 1.14 : -maxSpan * 0.12;
  const domainMax = rawMax > 0 ? rawMax * 1.14 : maxSpan * 0.12;
  const domainSpan = Math.max(0.0001, domainMax - domainMin);

  const svgWidth = 860;
  const padLeft = 228;
  const padRight = 166;
  const padTop = 22;
  const padBottom = 34;
  const rowH = 30;
  const plotW = svgWidth - padLeft - padRight;
  const svgHeight = padTop + sorted.length * rowH + padBottom;

  const xOf = (val: number) => padLeft + ((val - domainMin) / domainSpan) * plotW;
  const zeroX = xOf(0);

  // Build crisp non-overlapping axis ticks always anchored on exact 0.0
  const candidateTicks: number[] = [domainMin];
  if (rawMin < 0 && zeroX - padLeft > 95) {
    candidateTicks.push(domainMin / 2);
  }
  candidateTicks.push(0);
  if (rawMax > 0 && padLeft + plotW - zeroX > 95) {
    candidateTicks.push(domainMax / 2);
  }
  candidateTicks.push(domainMax);

  const ticks: number[] = [];
  for (const t of candidateTicks) {
    const x = xOf(t);
    const tooClose = ticks.some((existing) => Math.abs(xOf(existing) - x) < 76);
    if (!tooClose || Math.abs(t) < 0.0001) {
      if (Math.abs(t) < 0.0001) {
        // Ensure exact 0.0 always wins over nearby ticks without overlapping
        const filtered = ticks.filter((existing) => Math.abs(xOf(existing) - x) >= 72);
        ticks.length = 0;
        ticks.push(...filtered, 0);
      } else {
        ticks.push(t);
      }
    }
  }
  ticks.sort((a, b) => a - b);

  const hovered =
    sorted.find((row) => row.profile_id === hoveredProfileId) ?? null;
  const portfolioLineage =
    lineage ??
    (aggregate
      ? buildPortfolioGraphLineage(aggregate, hovered)
      : buildStandaloneFeaturesLineage(features, hovered));

  return (
    <div
      className="panel-card portfolio-chart-card"
      data-testid="feature-latency-waterfall-chart"
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">PORTFOLIO LATENCY WATERFALL</span>
          <h3 className="panel-card-title">
            {`Per-Feature p99 Latency Delta (${sorted.length} Features)`}
          </h3>
          <p className="panel-card-subtitle">
            Diverging delta from exact 0.0ms baseline — emerald left is faster, amber requires perf review, crimson blocks merge. Click any bar to inspect.
          </p>
        </div>

        <div className="portfolio-chart-controls">
          <div className="filter-pills" role="group" aria-label="Waterfall latency unit">
            <button
              type="button"
              className={`filter-pill ${unit === 'ms' ? 'filter-pill-active' : ''}`}
              aria-pressed={unit === 'ms'}
              onClick={() => setUnit('ms')}
            >
              Δp99 (ms)
            </button>
            <button
              type="button"
              className={`filter-pill ${unit === 'pct' ? 'filter-pill-active' : ''}`}
              aria-pressed={unit === 'pct'}
              onClick={() => setUnit('pct')}
            >
              Δp99 (%)
            </button>
          </div>

          <div className="filter-pills" role="group" aria-label="Waterfall sort order">
            <button
              type="button"
              className={`filter-pill ${sortMode === 'order' ? 'filter-pill-active' : ''}`}
              aria-pressed={sortMode === 'order'}
              onClick={() => setSortMode('order')}
            >
              Feature Order
            </button>
            <button
              type="button"
              className={`filter-pill ${sortMode === 'impact' ? 'filter-pill-active' : ''}`}
              aria-pressed={sortMode === 'impact'}
              onClick={() => setSortMode('impact')}
            >
              Δp99 Impact
            </button>
          </div>
        </div>
      </div>

      <GraphContextStrip lineage={portfolioLineage} navigator={navigator} compact />

      <div className="chart-legend portfolio-legend-strip">
        <span className="legend-item">
          <span className="legend-swatch swatch-emerald" aria-hidden="true" />
          Faster (≤ 0.0ms)
        </span>
        <span className="legend-item">
          <span className="legend-swatch swatch-warn" aria-hidden="true" />
          Perf Review
        </span>
        <span className="legend-item">
          <span className="legend-swatch swatch-err" aria-hidden="true" />
          Blocked Regression
        </span>
      </div>

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="img"
          aria-label={`Diverging horizontal p99 latency delta waterfall across ${sorted.length} features`}
          onMouseLeave={() => setHoveredProfileId(null)}
        >
          {ticks.map((tick, idx) => {
            const x = xOf(tick);
            const isZero = Math.abs(tick) < 0.0001;
            const anchor =
              idx === 0
                ? 'start'
                : idx === ticks.length - 1
                  ? 'end'
                  : 'middle';
            return (
              <g key={`${tick.toFixed(4)}-${idx}`}>
                <line
                  x1={x}
                  y1={padTop - 4}
                  x2={x}
                  y2={svgHeight - padBottom}
                  className={isZero ? 'svg-zero-axis-line' : 'svg-grid-line'}
                />
                <text
                  x={x}
                  y={svgHeight - 10}
                  textAnchor={anchor}
                  className={isZero ? 'svg-axis-label svg-axis-label-strong tabular' : 'svg-axis-label tabular'}
                >
                  {formatAxisTick(tick, unit)}
                </text>
              </g>
            );
          })}

          {sorted.map((row, idx) => {
            const val = unit === 'ms' ? safeNum(row.p99_delta_ms) : safeNum(row.p99_delta_pct);
            const rowTop = padTop + idx * rowH;
            const xVal = xOf(val);
            const barX = Math.min(zeroX, xVal);
            const barW = Math.max(2, Math.abs(xVal - zeroX));
            const isHovered = hoveredProfileId === row.profile_id;
            const verdict = verdictDisplay(row.verdict);
            const rightLabel =
              unit === 'ms'
                ? `${signedMs(row.p99_delta_ms)} (${signedPct(row.p99_delta_pct)})`
                : `${signedPct(row.p99_delta_pct)} (${signedMs(row.p99_delta_ms)})`;

            return (
              <g
                key={row.profile_id}
                className="svg-interactive-group"
                role="button"
                tabIndex={0}
                data-testid={`waterfall-bar-${row.profile_id}`}
                aria-label={`Inspect ${featureTag(row.index)} ${row.feature_name}: ${rightLabel}, ${verdict.label}`}
                onClick={() => onSelectFeature?.(row.profile_id)}
                onMouseEnter={() => setHoveredProfileId(row.profile_id)}
                onFocus={() => setHoveredProfileId(row.profile_id)}
                onBlur={() =>
                  setHoveredProfileId((prev) => (prev === row.profile_id ? null : prev))
                }
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onSelectFeature?.(row.profile_id);
                  }
                }}
              >
                <rect
                  x={2}
                  y={rowTop + 2}
                  width={svgWidth - 4}
                  height={rowH - 4}
                  rx={5}
                  className={isHovered ? 'svg-hover-band svg-hover-band-active' : 'svg-hover-band'}
                />

                <text
                  x={padLeft - 10}
                  y={rowTop + rowH / 2 + 4}
                  textAnchor="end"
                  className="svg-route-label"
                >
                  {truncateFeature(row.index, row.feature_name)}
                </text>

                <rect
                  x={barX}
                  y={rowTop + 7}
                  width={barW}
                  height={rowH - 14}
                  rx={3}
                  className={barClassForFeature(row)}
                >
                  <title>
                    {`${featureTag(row.index)} ${row.feature_name}: ${safeNum(row.baseline_p99_ms).toFixed(2)}ms → ${safeNum(row.candidate_p99_ms).toFixed(2)}ms (${signedMs(row.p99_delta_ms)}, ${signedPct(row.p99_delta_pct)})`}
                  </title>
                </rect>

                <text
                  x={svgWidth - 8}
                  y={rowTop + rowH / 2 + 4}
                  textAnchor="end"
                  className={`svg-delta-label tabular ${deltaTextClass(row)}`}
                >
                  {rightLabel}
                </text>
              </g>
            );
          })}
        </svg>

        <div className="chart-tooltip-slot">
          {hovered ? (
            <div className="chart-tooltip-bar mono tabular" data-testid="waterfall-chart-tooltip">
              <span className="chart-tooltip-title">
                {`${featureTag(hovered.index)} ${hovered.feature_name}`}
              </span>
              <span>
                Branch: <strong>{`${hovered.candidate_ref} ← ${hovered.baseline_ref}`}</strong>
              </span>
              <span>
                p99:{' '}
                <strong>
                  {`${safeNum(hovered.baseline_p99_ms).toFixed(2)}ms → ${safeNum(hovered.candidate_p99_ms).toFixed(2)}ms`}
                </strong>
              </span>
              <span>
                Δp50: <strong>{signedMs(hovered.p50_delta_ms)}</strong>
              </span>
              <span>
                ΔRPS: <strong>{signedPct(hovered.rps_delta_pct)}</strong>
              </span>
              <span>
                ΔRSS:{' '}
                <strong>
                  {`${safeNum(hovered.peak_rss_delta_mb) > 0 ? '+' : ''}${safeNum(hovered.peak_rss_delta_mb).toFixed(1)} MiB`}
                </strong>
              </span>
              <Badge
                label={verdictDisplay(hovered.verdict).label}
                tone={verdictDisplay(hovered.verdict).tone}
              />
            </div>
          ) : (
            <div className="chart-tooltip-idle mono">
              Hover or click any feature bar to inspect p99, p50, RPS, and memory deltas
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
