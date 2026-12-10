import { useState } from 'react';
import { formatDeltaMs, formatDeltaPct, formatDurationMs } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { EndpointLatencyStats } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

export interface EndpointComparisonDatum {
  key: string;
  method: string;
  path: string;
  category: 'added' | 'changed' | 'regressed' | 'removed' | 'identical';
  baseline: EndpointLatencyStats | null;
  candidate: EndpointLatencyStats | null;
}

interface EndpointLatencyDeltaChartProps {
  endpoints: EndpointComparisonDatum[];
  baselineLabel?: string;
  candidateLabel?: string;
  selectedKey?: string | null;
  onSelectEndpoint?: (key: string) => void;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

function truncateRoute(method: string, path: string, maxLen = 28): string {
  const full = `${method.toUpperCase()} ${path}`;
  if (full.length <= maxLen) return full;
  return `${full.slice(0, maxLen - 1)}…`;
}

export function EndpointLatencyDeltaChart({
  endpoints,
  baselineLabel = 'Baseline',
  candidateLabel = 'Candidate',
  selectedKey = null,
  onSelectEndpoint,
  lineage,
  navigator,
}: EndpointLatencyDeltaChartProps) {
  const [percentile, setPercentile] = useState<'p99' | 'p50'>('p99');
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);
  const [showAll, setShowAll] = useState(false);

  if (endpoints.length === 0) {
    return null;
  }

  const visible = showAll ? endpoints : endpoints.slice(0, 12);
  const hiddenCount = Math.max(0, endpoints.length - visible.length);
  const valOf = (ep: EndpointLatencyStats | null) =>
    ep ? (percentile === 'p99' ? ep.p99_ms : ep.p50_ms) : 0;

  const maxVal = Math.max(
    1,
    ...visible.flatMap((e) => [valOf(e.baseline), valOf(e.candidate)])
  );
  const scaleMax = maxVal * 1.15;

  const rowH = 38;
  const padLeft = 188;
  const padRight = 84;
  const padTop = 14;
  const padBottom = 26;
  const svgWidth = 760;
  const plotW = svgWidth - padLeft - padRight;
  const svgHeight = padTop + visible.length * rowH + padBottom;

  const xWidth = (v: number) => Math.max(2, (Math.max(0, v) / scaleMax) * plotW);
  const gridTicks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const hovered = visible.find((e) => e.key === (hoveredKey ?? pinnedKey)) ?? null;

  return (
    <div className="panel-card endpoint-delta-chart" data-testid="endpoint-latency-delta-chart">
      <div className="endpoint-delta-chart-head">
        <div className="chart-legend">
          <span className="eyebrow-tag">PER-ROUTE LATENCY DELTA</span>
          <span className="legend-item">
            <span className="legend-swatch swatch-baseline" aria-hidden="true" />
            {`${baselineLabel} ${percentile}`}
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-candidate" aria-hidden="true" />
            {`${candidateLabel} ${percentile}`}
          </span>
        </div>
        <div className="meta-pills">
          {endpoints.length > 12 && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => setShowAll((prev) => !prev)}
            >
              {showAll ? 'Show Top 12' : `Show All ${endpoints.length} (+${hiddenCount})`}
            </button>
          )}
          <div className="filter-pills" role="group" aria-label="Select latency percentile">
            <button
              type="button"
              className={`filter-pill ${percentile === 'p99' ? 'filter-pill-active' : ''}`}
              aria-pressed={percentile === 'p99'}
              onClick={() => setPercentile('p99')}
            >
              p99 Latency
            </button>
            <button
              type="button"
              className={`filter-pill ${percentile === 'p50' ? 'filter-pill-active' : ''}`}
              aria-pressed={percentile === 'p50'}
              onClick={() => setPercentile('p50')}
            >
              p50 Median
            </button>
          </div>
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="group"
          aria-label={`Horizontal endpoint ${percentile} latency comparison between ${baselineLabel} and ${candidateLabel}`}
          onMouseLeave={() => setHoveredKey(null)}
        >
          {gridTicks.map((tick, idx) => {
            const x = padLeft + (tick / scaleMax) * plotW;
            return (
              <g key={idx}>
                <line
                  x1={x}
                  y1={padTop}
                  x2={x}
                  y2={svgHeight - padBottom}
                  className={idx === 0 ? 'svg-axis-line' : 'svg-grid-line'}
                />
                <text
                  x={x}
                  y={svgHeight - 8}
                  textAnchor="middle"
                  className="svg-axis-label tabular"
                >
                  {tick < 10 ? `${tick.toFixed(1)}ms` : `${Math.round(tick)}ms`}
                </text>
              </g>
            );
          })}

          {visible.map((item, idx) => {
            const rowTop = padTop + idx * rowH;
            const baseV = valOf(item.baseline);
            const candV = valOf(item.candidate);
            const hasBase = item.baseline !== null;
            const hasCand = item.candidate !== null;
            const deltaMs = hasBase && hasCand ? candV - baseV : null;
            const isHovered = hoveredKey === item.key;
            const isSelected = selectedKey === item.key || (!onSelectEndpoint && pinnedKey === item.key);

            const candBarClass =
              item.category === 'regressed'
                ? 'svg-bar-regressed'
                : item.category === 'changed'
                  ? 'svg-bar-warn'
                  : 'svg-bar-candidate';

            const rightLabel =
              item.category === 'removed'
                ? 'REMOVED'
                : item.category === 'added'
                  ? `NEW ${formatDurationMs(candV)}`
                  : deltaMs !== null
                    ? formatDeltaMs(deltaMs)
                    : '—';

            const rightCls =
              item.category === 'removed' || item.category === 'regressed'
                ? 'svg-delta-err'
                : item.category === 'added'
                  ? 'svg-delta-info'
                  : (deltaMs ?? 0) <= 0
                    ? 'svg-delta-ok'
                    : 'svg-delta-warn';

            return (
              <g
                key={item.key}
                className="svg-interactive-group"
                tabIndex={0}
                role="button"
                aria-label={`${item.method} ${item.path} ${percentile} comparison`}
                aria-pressed={isSelected}
                onMouseEnter={() => setHoveredKey(item.key)}
                onFocus={() => setHoveredKey(item.key)}
                onBlur={() => setHoveredKey((prev) => (prev === item.key ? null : prev))}
                onClick={() => {
                  if (onSelectEndpoint) {
                    onSelectEndpoint(item.key);
                  } else {
                    setPinnedKey((prev) => (prev === item.key ? null : item.key));
                  }
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    if (onSelectEndpoint) {
                      onSelectEndpoint(item.key);
                    } else {
                      setPinnedKey((prev) => (prev === item.key ? null : item.key));
                    }
                  }
                }}
              >
                <rect
                  x={2}
                  y={rowTop + 2}
                  width={svgWidth - 4}
                  height={rowH - 4}
                  rx={6}
                  className={
                    isSelected
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                <text
                  x={padLeft - 10}
                  y={rowTop + rowH / 2 + 4}
                  textAnchor="end"
                  className="svg-route-label"
                >
                  {truncateRoute(item.method, item.path)}
                </text>

                {hasBase && (
                  <rect
                    x={padLeft}
                    y={rowTop + 7}
                    width={xWidth(baseV)}
                    height={10}
                    rx={3}
                    className="svg-bar-baseline"
                  >
                    <title>{`${item.key} ${baselineLabel} ${percentile}: ${formatDurationMs(baseV)}`}</title>
                  </rect>
                )}

                {hasCand && (
                  <rect
                    x={padLeft}
                    y={rowTop + 20}
                    width={xWidth(candV)}
                    height={10}
                    rx={3}
                    className={candBarClass}
                  >
                    <title>{`${item.key} ${candidateLabel} ${percentile}: ${formatDurationMs(candV)}`}</title>
                  </rect>
                )}

                <text
                  x={svgWidth - 8}
                  y={rowTop + rowH / 2 + 4}
                  textAnchor="end"
                  className={`svg-delta-label tabular ${rightCls}`}
                >
                  {rightLabel}
                </text>
              </g>
            );
          })}
        </svg>

        <div className="chart-tooltip-slot">
          {hovered ? (
            <div className="chart-tooltip-bar mono tabular" data-testid="endpoint-chart-tooltip">
              <span className="chart-tooltip-title">{`${hovered.method.toUpperCase()} ${hovered.path}`}</span>
              <span>
                Base p50/p99:{' '}
                <strong>
                  {hovered.baseline
                    ? `${formatDurationMs(hovered.baseline.p50_ms)} / ${formatDurationMs(hovered.baseline.p99_ms)}`
                    : '—'}
                </strong>
              </span>
              <span>
                Cand p50/p99:{' '}
                <strong>
                  {hovered.candidate
                    ? `${formatDurationMs(hovered.candidate.p50_ms)} / ${formatDurationMs(hovered.candidate.p99_ms)}`
                    : 'Removed'}
                </strong>
              </span>
              {hovered.baseline && hovered.candidate && hovered.baseline.p99_ms > 0 && (
                <span
                  className={
                    hovered.candidate.p99_ms > hovered.baseline.p99_ms * 1.15
                      ? 'delta-err'
                      : hovered.candidate.p99_ms <= hovered.baseline.p99_ms
                        ? 'delta-ok'
                        : 'delta-warn'
                  }
                >
                  {`p99 ${formatDeltaPct(((hovered.candidate.p99_ms - hovered.baseline.p99_ms) / hovered.baseline.p99_ms) * 100)}`}
                </span>
              )}
              {onSelectEndpoint && <span className="muted-text">Click to inspect row ↓</span>}
            </div>
          ) : (
            <div className="chart-tooltip-idle mono">
              Hover or click any route bar to inspect p50 / p99 deltas
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
