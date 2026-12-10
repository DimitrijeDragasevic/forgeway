import { useState } from 'react';
import { Badge, formatNumber, verdictDisplay } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import { buildPortfolioGraphLineage, type GraphLineageContext } from '../../prLineage';
import type { FeatureAggregateRow, FeaturePortfolioAggregate } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface FeatureTradeoffScatterChartProps {
  features: FeatureAggregateRow[];
  aggregate?: FeaturePortfolioAggregate;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onSelectFeature?: (profileId: string) => void;
}

function safeNum(v: number | null | undefined): number {
  return typeof v === 'number' && Number.isFinite(v) ? v : 0;
}

function featureTag(index: number): string {
  return `F${String(Math.max(1, Math.round(safeNum(index)))).padStart(2, '0')}`;
}

function dotClassForVerdict(verdict: string): string {
  const norm = verdict.toLowerCase();
  if (norm === 'ship_ready') return 'scatter-dot-ok';
  if (norm === 'blocked_regression') return 'scatter-dot-err';
  return 'scatter-dot-warn';
}

function buildTicks(minV: number, maxV: number): number[] {
  const candidates = [minV, minV / 2, 0, maxV / 2, maxV];
  const unique: number[] = [];
  const span = Math.max(0.0001, maxV - minV);
  for (const val of candidates) {
    const isZero = Math.abs(val) < 0.0001;
    const tooClose = unique.some((u) => Math.abs(u - val) / span < 0.14);
    if (isZero) {
      const kept = unique.filter((u) => Math.abs(u - val) / span >= 0.12);
      unique.length = 0;
      unique.push(...kept, 0);
    } else if (!tooClose) {
      unique.push(val);
    }
  }
  unique.sort((a, b) => a - b);
  return unique;
}

function formatPctTick(val: number): string {
  if (Math.abs(val) < 0.05) return '0%';
  const sign = val > 0 ? '+' : '';
  return `${sign}${val.toFixed(0)}%`;
}

function formatMbTick(val: number): string {
  if (Math.abs(val) < 0.05) return '0';
  const sign = val > 0 ? '+' : '';
  return `${sign}${val.toFixed(0)}`;
}

function buildStandaloneScatterLineage(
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

export function FeatureTradeoffScatterChart({
  features,
  aggregate,
  lineage,
  navigator,
  onSelectFeature,
}: FeatureTradeoffScatterChartProps) {
  const [hoveredProfileId, setHoveredProfileId] = useState<string | null>(null);

  if (features.length === 0) {
    return null;
  }

  const xValues = features.map((f) => safeNum(f.rps_delta_pct));
  const yValues = features.map((f) => safeNum(f.peak_rss_delta_mb));

  const xMinRaw = Math.min(0, ...xValues);
  const xMaxRaw = Math.max(0, ...xValues);
  const yMinRaw = Math.min(0, ...yValues);
  const yMaxRaw = Math.max(0, ...yValues);

  const xPadMin = Math.min(xMinRaw * 1.18, -10);
  const xPadMax = Math.max(xMaxRaw * 1.18, 10);
  const yPadMin = Math.min(yMinRaw * 1.18, -6);
  const yPadMax = Math.max(yMaxRaw * 1.18, 6);

  const xSpan = Math.max(0.0001, xPadMax - xPadMin);
  const ySpan = Math.max(0.0001, yPadMax - yPadMin);

  const svgWidth = 780;
  const svgHeight = 356;
  const padLeft = 70;
  const padRight = 32;
  const padTop = 26;
  const padBottom = 50;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;

  const xOf = (v: number) => padLeft + ((v - xPadMin) / xSpan) * plotW;
  // Standard Y orientation: lower peak RSS (negative MiB = lighter) near bottom, higher RAM near top
  const yOf = (v: number) => padTop + plotH - ((v - yPadMin) / ySpan) * plotH;

  const zeroX = xOf(0);
  const zeroY = yOf(0);

  const xTicks = buildTicks(xPadMin, xPadMax);
  const yTicks = buildTicks(yPadMin, yPadMax);

  const hovered =
    features.find((row) => row.profile_id === hoveredProfileId) ?? null;
  const portfolioLineage =
    lineage ??
    (aggregate
      ? buildPortfolioGraphLineage(aggregate, hovered)
      : buildStandaloneScatterLineage(features, hovered));

  return (
    <div
      className="panel-card portfolio-chart-card"
      data-testid="feature-tradeoff-scatter-chart"
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">THROUGHPUT VS. MEMORY QUADRANT</span>
          <h3 className="panel-card-title">
            Throughput Gain (ΔRPS %) vs. Memory Footprint (ΔPeak RSS MiB)
          </h3>
          <p className="panel-card-subtitle">
            Right is higher throughput (ΔRPS &gt; 0%); lower is lighter memory footprint (ΔRSS &lt; 0 MiB). Click any node to inspect its full profile.
          </p>
        </div>
        <div className="chart-legend">
          <span className="legend-item">
            <span className="legend-swatch swatch-emerald" aria-hidden="true" />
            Ship Ready
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-warn" aria-hidden="true" />
            Review Perf
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-err" aria-hidden="true" />
            Blocked Regression
          </span>
        </div>
      </div>

      <GraphContextStrip lineage={portfolioLineage} navigator={navigator} compact />

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="img"
          aria-label={`2D quadrant scatter plot of RPS delta percent versus Peak RSS delta MiB across ${features.length} features`}
          onMouseLeave={() => setHoveredProfileId(null)}
        >
          {/* Subtle quadrant shading: bottom-right (Faster & Lighter) and top-left (Regression Risk) */}
          <rect
            x={zeroX}
            y={zeroY}
            width={Math.max(0, padLeft + plotW - zeroX)}
            height={Math.max(0, padTop + plotH - zeroY)}
            className="scatter-quad-ideal"
          />
          <rect
            x={padLeft}
            y={padTop}
            width={Math.max(0, zeroX - padLeft)}
            height={Math.max(0, zeroY - padTop)}
            className="scatter-quad-risk"
          />

          {/* Plot frame */}
          <rect
            x={padLeft}
            y={padTop}
            width={plotW}
            height={plotH}
            className="scatter-frame"
          />

          {/* Horizontal grid lines + Y ticks */}
          {yTicks.map((tick, idx) => {
            const y = yOf(tick);
            const isZero = Math.abs(tick) < 0.0001;
            return (
              <g key={`y-${idx}`}>
                <line
                  x1={padLeft}
                  y1={y}
                  x2={padLeft + plotW}
                  y2={y}
                  className={isZero ? 'scatter-crosshair' : 'svg-grid-line'}
                />
                <text
                  x={padLeft - 8}
                  y={y + 4}
                  textAnchor="end"
                  className={isZero ? 'svg-axis-label svg-axis-label-strong tabular' : 'svg-axis-label tabular'}
                >
                  {formatMbTick(tick)}
                </text>
              </g>
            );
          })}

          {/* Vertical grid lines + X ticks with edge-safe textAnchor */}
          {xTicks.map((tick, idx) => {
            const x = xOf(tick);
            const isZero = Math.abs(tick) < 0.0001;
            const anchor =
              idx === 0
                ? 'start'
                : idx === xTicks.length - 1
                  ? 'end'
                  : 'middle';
            return (
              <g key={`x-${idx}`}>
                <line
                  x1={x}
                  y1={padTop}
                  x2={x}
                  y2={padTop + plotH}
                  className={isZero ? 'scatter-crosshair' : 'svg-grid-line'}
                />
                <text
                  x={x}
                  y={padTop + plotH + 18}
                  textAnchor={anchor}
                  className={isZero ? 'svg-axis-label svg-axis-label-strong tabular' : 'svg-axis-label tabular'}
                >
                  {formatPctTick(tick)}
                </text>
              </g>
            );
          })}

          {/* Axis captions */}
          <text
            x={padLeft + plotW / 2}
            y={svgHeight - 8}
            textAnchor="middle"
            className="svg-axis-caption"
          >
            Throughput Delta ΔRPS (%) — higher is faster →
          </text>
          <text
            x={16}
            y={padTop + plotH / 2}
            textAnchor="middle"
            transform={`rotate(-90 16 ${padTop + plotH / 2})`}
            className="svg-axis-caption"
          >
            ΔPeak RSS (MiB) — lower is lighter ↓
          </text>

          {/* 4 crisp quadrant labels */}
          <text
            x={padLeft + 10}
            y={padTop + 16}
            textAnchor="start"
            className="scatter-quad-label scatter-quad-label-risk"
          >
            Regression Risk
          </text>
          <text
            x={padLeft + plotW - 10}
            y={padTop + 16}
            textAnchor="end"
            className="scatter-quad-label"
          >
            Faster / More RAM
          </text>
          <text
            x={padLeft + 10}
            y={padTop + plotH - 8}
            textAnchor="start"
            className="scatter-quad-label"
          >
            Slower &amp; Lighter
          </text>
          <text
            x={padLeft + plotW - 10}
            y={padTop + plotH - 8}
            textAnchor="end"
            className="scatter-quad-label scatter-quad-label-ideal"
          >
            Faster &amp; Lighter
          </text>

          {/* Interactive feature nodes */}
          {features.map((row, idx) => {
            const cx = xOf(safeNum(row.rps_delta_pct));
            const cy = yOf(safeNum(row.peak_rss_delta_mb));
            const isHovered = hoveredProfileId === row.profile_id;
            const tag = featureTag(row.index);
            const verdict = verdictDisplay(row.verdict);
            // Alternate label offset slightly to minimize overlap on dense clusters while clamping inside frame
            const placeLeft = cx > padLeft + plotW - 44;
            const rawLabelX = placeLeft ? cx - 10 : cx + 10;
            const labelX = Math.max(padLeft + 16, Math.min(padLeft + plotW - 16, rawLabelX));
            const labelY = Math.max(
              padTop + 12,
              Math.min(padTop + plotH - 6, cy + (idx % 2 === 0 ? -9 : 14))
            );

            return (
              <g
                key={row.profile_id}
                className="svg-interactive-group"
                role="button"
                tabIndex={0}
                data-testid={`scatter-node-${row.profile_id}`}
                aria-label={`Inspect ${tag} ${row.feature_name}: RPS ${safeNum(row.rps_delta_pct).toFixed(1)}%, RSS ${safeNum(row.peak_rss_delta_mb).toFixed(1)} MiB, ${verdict.label}`}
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
                {isHovered && (
                  <circle cx={cx} cy={cy} r={13} className="scatter-halo" />
                )}
                <circle
                  cx={cx}
                  cy={cy}
                  r={isHovered ? 8.5 : 6.2}
                  className={`scatter-dot ${dotClassForVerdict(row.verdict)}`}
                >
                  <title>
                    {`${tag} ${row.feature_name} — ΔRPS ${safeNum(row.rps_delta_pct) > 0 ? '+' : ''}${safeNum(row.rps_delta_pct).toFixed(1)}%, ΔRSS ${safeNum(row.peak_rss_delta_mb) > 0 ? '+' : ''}${safeNum(row.peak_rss_delta_mb).toFixed(1)} MiB, Δp99 ${safeNum(row.p99_delta_ms) > 0 ? '+' : ''}${safeNum(row.p99_delta_ms).toFixed(2)}ms`}
                  </title>
                </circle>
                <text
                  x={labelX}
                  y={labelY}
                  textAnchor={placeLeft ? 'end' : 'start'}
                  className={isHovered ? 'scatter-tag scatter-tag-active tabular' : 'scatter-tag tabular'}
                >
                  {tag}
                </text>
              </g>
            );
          })}
        </svg>

        <div className="chart-tooltip-slot">
          {hovered ? (
            <div className="chart-tooltip-bar mono tabular" data-testid="scatter-chart-tooltip">
              <span className="chart-tooltip-title">
                {`${featureTag(hovered.index)} ${hovered.feature_name}`}
              </span>
              <span>
                Branch: <strong>{`${hovered.candidate_ref} ← ${hovered.baseline_ref}`}</strong>
              </span>
              <span>
                ΔRPS:{' '}
                <strong>
                  {`${safeNum(hovered.rps_delta_pct) > 0 ? '+' : ''}${safeNum(hovered.rps_delta_pct).toFixed(1)}%`}
                </strong>
              </span>
              <span>
                ΔRSS:{' '}
                <strong>
                  {`${safeNum(hovered.peak_rss_delta_mb) > 0 ? '+' : ''}${safeNum(hovered.peak_rss_delta_mb).toFixed(1)} MiB`}
                </strong>
              </span>
              <span>
                p99:{' '}
                <strong>
                  {`${safeNum(hovered.baseline_p99_ms).toFixed(2)}ms → ${safeNum(hovered.candidate_p99_ms).toFixed(2)}ms`}
                </strong>
              </span>
              <Badge
                label={verdictDisplay(hovered.verdict).label}
                tone={verdictDisplay(hovered.verdict).tone}
              />
            </div>
          ) : (
            <div className="chart-tooltip-idle mono">
              Hover or click any feature dot to inspect throughput vs. memory trade-offs
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
