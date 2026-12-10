import { useEffect, useId, useMemo, useState } from 'react';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { PromqlMatrixSeries } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface PromqlTimeSeriesChartProps {
  series: PromqlMatrixSeries[];
  query: string;
  loading?: boolean;
  error?: string | null;
  unitHint?: string;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onRetry?: () => void;
  onResetPreset?: () => void;
}

const SERIES_STROKE_CLASSES = [
  'prom-series-0',
  'prom-series-1',
  'prom-series-2',
  'prom-series-3',
  'prom-series-4',
];

function formatSeriesLabel(metric: Record<string, string>, idx: number): string {
  const name = metric.__name__ ?? '';
  const labels = Object.entries(metric)
    .filter(([k]) => k !== '__name__')
    .map(([k, v]) => `${k}="${v}"`)
    .join(', ');
  if (name && labels) return `${name}{${labels}}`;
  if (labels) return `{${labels}}`;
  if (name) return name;
  return `series_${idx + 1}`;
}

function formatTs(epochSec: number): string {
  const date = new Date(epochSec * 1000);
  const hh = String(date.getUTCHours()).padStart(2, '0');
  const mm = String(date.getUTCMinutes()).padStart(2, '0');
  const ss = String(date.getUTCSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

function formatMetricVal(v: number, unitHint?: string): string {
  if (!Number.isFinite(v)) return 'NaN';
  const abs = Math.abs(v);
  let num: string;
  if (abs === 0) num = '0';
  else if (abs < 0.01) num = v.toFixed(4);
  else if (abs < 1) num = v.toFixed(3);
  else if (abs < 100) num = v.toFixed(2);
  else num = v.toFixed(1);
  return unitHint ? `${num}${unitHint}` : num;
}

export function PromqlTimeSeriesChart({
  series,
  query,
  loading = false,
  error = null,
  unitHint = '',
  lineage,
  navigator,
  onRetry,
  onResetPreset,
}: PromqlTimeSeriesChartProps) {
  const [hoverIdx, setHoverIdx] = useState<number | null>(null);
  const [hiddenSeries, setHiddenSeries] = useState<Record<number, boolean>>({});
  const gradBaseId = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  // Reset hidden series & crosshair only when the active query or series count changes
  useEffect(() => {
    setHiddenSeries({});
    setHoverIdx(null);
  }, [query, series.length]);

  const parsedSeries = useMemo(() => {
    return series.map((s, idx) => {
      const points = (s.values ?? [])
        .map(([ts, rawVal]) => ({ ts: Number(ts), val: Number.parseFloat(rawVal) }))
        .filter((p) => Number.isFinite(p.ts) && Number.isFinite(p.val))
        .sort((a, b) => a.ts - b.ts);
      const latest = points.length > 0 ? points[points.length - 1].val : null;
      const max = points.length > 0 ? Math.max(...points.map((p) => p.val)) : null;
      return {
        idx,
        label: formatSeriesLabel(s.metric ?? {}, idx),
        strokeCls: SERIES_STROKE_CLASSES[idx % SERIES_STROKE_CLASSES.length],
        points,
        latest,
        max,
      };
    });
  }, [series]);

  const hasRawPoints = parsedSeries.some((s) => s.points.length > 0);
  const visibleSeries = parsedSeries.filter((s) => !hiddenSeries[s.idx] && s.points.length > 0);
  const allPoints = visibleSeries.flatMap((s) => s.points);

  const uniqueTimestamps = useMemo(() => {
    const set = new Set<number>();
    for (const s of visibleSeries) {
      for (const p of s.points) {
        set.add(p.ts);
      }
    }
    return [...set].sort((a, b) => a - b);
  }, [visibleSeries]);

  if (error) {
    return (
      <div className="prom-chart-empty prom-chart-error" data-testid="promql-chart-error">
        <div>{`PromQL query error: ${error}`}</div>
        {(onRetry || onResetPreset) && (
          <div className="empty-actions" style={{ justifyContent: 'center', marginTop: '0.6rem' }}>
            {onRetry && (
              <button type="button" className="btn-ghost-sm" onClick={onRetry}>
                Retry Query
              </button>
            )}
            {onResetPreset && (
              <button type="button" className="btn-ghost-sm" onClick={onResetPreset}>
                Reset to RPS Preset
              </button>
            )}
          </div>
        )}
      </div>
    );
  }

  if (loading) {
    return (
      <div className="prom-chart-empty" data-testid="promql-chart-loading">
        Executing live PromQL range query...
      </div>
    );
  }

  if (!hasRawPoints) {
    return (
      <div className="prom-chart-empty" data-testid="promql-chart-empty">
        {lineage && (
          <div style={{ marginBottom: '0.65rem', textAlign: 'left' }}>
            <GraphContextStrip lineage={lineage} navigator={navigator} compact />
          </div>
        )}
        <div>
          No time-series samples returned for this query window yet. Trigger telemetry traffic or pick another preset.
        </div>
      </div>
    );
  }

  const renderLegend = () => (
    <div className="prom-legend-row" role="group" aria-label="Time series legend">
      {parsedSeries.map((s) => {
        const isHidden = Boolean(hiddenSeries[s.idx]);
        return (
          <button
            key={s.idx}
            type="button"
            className={`prom-legend-pill mono tabular ${isHidden ? 'prom-legend-hidden' : ''}`}
            aria-pressed={!isHidden}
            onClick={() =>
              setHiddenSeries((prev) => ({ ...prev, [s.idx]: !prev[s.idx] }))
            }
          >
            <span className={`prom-swatch ${s.strokeCls}`} aria-hidden="true" />
            <span className="prom-legend-name">{s.label}</span>
            {s.latest !== null && (
              <span className="prom-legend-val">
                {`now ${formatMetricVal(s.latest, unitHint)}`}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );

  // User hid every series via legend toggles: keep legend mounted + provide Show All Series recovery
  if (allPoints.length === 0) {
    return (
      <div className="prom-chart-shell" data-testid="promql-timeseries-chart">
        {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}
        <div className="prom-chart-empty" data-testid="promql-all-hidden">
          <div>All series are currently hidden.</div>
          <div className="empty-actions" style={{ justifyContent: 'center', marginTop: '0.55rem' }}>
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => setHiddenSeries({})}
            >
              Show All Series
            </button>
          </div>
        </div>
        {renderLegend()}
      </div>
    );
  }

  const minTs = Math.min(...allPoints.map((p) => p.ts));
  const maxTs = Math.max(...allPoints.map((p) => p.ts));
  const spanTs = Math.max(1, maxTs - minTs);

  const rawMinVal = Math.min(0, ...allPoints.map((p) => p.val));
  const rawMaxVal = Math.max(...allPoints.map((p) => p.val));
  const valSpan = Math.max(rawMaxVal - rawMinVal, rawMaxVal === 0 ? 1 : Math.abs(rawMaxVal) * 0.2);
  const minVal = rawMinVal;
  const maxVal = rawMinVal + valSpan * 1.12;

  const svgWidth = 820;
  const svgHeight = 256;
  const padLeft = 66;
  const padRight = 28;
  const padTop = 18;
  const padBottom = 34;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;

  const xPos = (ts: number) =>
    minTs === maxTs ? padLeft + plotW / 2 : padLeft + ((ts - minTs) / spanTs) * plotW;
  const yPos = (v: number) =>
    padTop + plotH - ((v - minVal) / Math.max(1e-9, maxVal - minVal)) * plotH;

  const yTicks = [0, 0.25, 0.5, 0.75, 1].map((t) => minVal + (maxVal - minVal) * t);
  const xTicks: number[] = [];
  if (minTs === maxTs) {
    xTicks.push(minTs);
  } else {
    const xTickCount = Math.min(5, Math.max(2, uniqueTimestamps.length));
    for (let i = 0; i < xTickCount; i += 1) {
      const ratio = xTickCount === 1 ? 0 : i / (xTickCount - 1);
      xTicks.push(minTs + spanTs * ratio);
    }
  }

  const activeTs =
    hoverIdx !== null && uniqueTimestamps[hoverIdx] !== undefined
      ? uniqueTimestamps[hoverIdx]
      : null;

  const hoveredReadings =
    activeTs !== null
      ? visibleSeries.map((s) => {
          let best = s.points[0];
          let bestDist = Math.abs(best.ts - activeTs);
          for (const pt of s.points) {
            const d = Math.abs(pt.ts - activeTs);
            if (d < bestDist) {
              best = pt;
              bestDist = d;
            }
          }
          return { series: s, point: best };
        })
      : [];

  return (
    <div className="prom-chart-shell" data-testid="promql-timeseries-chart">
      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}
      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="img"
          tabIndex={0}
          aria-label={`Live PromQL time-series chart for ${query}. Use left and right arrow keys to inspect timestamps.`}
          onMouseLeave={() => setHoverIdx(null)}
          onBlur={() => setHoverIdx(null)}
          onKeyDown={(e) => {
            if (uniqueTimestamps.length === 0) return;
            if (e.key === 'ArrowRight') {
              e.preventDefault();
              setHoverIdx((prev) =>
                prev === null ? 0 : Math.min(uniqueTimestamps.length - 1, prev + 1)
              );
            } else if (e.key === 'ArrowLeft') {
              e.preventDefault();
              setHoverIdx((prev) =>
                prev === null ? uniqueTimestamps.length - 1 : Math.max(0, prev - 1)
              );
            } else if (e.key === 'Escape') {
              setHoverIdx(null);
            }
          }}
          onMouseMove={(e) => {
            if (uniqueTimestamps.length === 0) return;
            const rect = e.currentTarget.getBoundingClientRect();
            if (rect.width <= 0) return;
            const relX = ((e.clientX - rect.left) / rect.width) * svgWidth;
            const clamped = Math.max(padLeft, Math.min(svgWidth - padRight, relX));
            const targetTs = minTs + ((clamped - padLeft) / plotW) * spanTs;
            let nearest = 0;
            let bestDist = Infinity;
            for (let i = 0; i < uniqueTimestamps.length; i += 1) {
              const dist = Math.abs(uniqueTimestamps[i] - targetTs);
              if (dist < bestDist) {
                bestDist = dist;
                nearest = i;
              }
            }
            setHoverIdx(nearest);
          }}
        >
          <defs>
            <linearGradient id={`prom-area-${gradBaseId}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--apple-cyan, var(--accent))" stopOpacity="0.20" />
              <stop offset="100%" stopColor="var(--apple-cyan, var(--accent))" stopOpacity="0.01" />
            </linearGradient>
          </defs>

          {yTicks.map((tick, idx) => {
            const y = yPos(tick);
            return (
              <g key={idx}>
                <line
                  x1={padLeft}
                  y1={y}
                  x2={svgWidth - padRight}
                  y2={y}
                  className={idx === 0 ? 'svg-axis-line' : 'svg-grid-line'}
                />
                <text
                  x={padLeft - 8}
                  y={y + 4}
                  textAnchor="end"
                  className="svg-axis-label tabular"
                >
                  {formatMetricVal(tick, unitHint)}
                </text>
              </g>
            );
          })}

          {xTicks.map((ts, idx) => {
            const x = xPos(ts);
            const anchor =
              xTicks.length > 1 && idx === 0
                ? 'start'
                : xTicks.length > 1 && idx === xTicks.length - 1
                  ? 'end'
                  : 'middle';
            return (
              <text
                key={idx}
                x={x}
                y={svgHeight - 10}
                textAnchor={anchor}
                className="svg-axis-label tabular"
              >
                {formatTs(ts)}
              </text>
            );
          })}

          {visibleSeries.map((s, visIdx) => {
            const linePath = s.points
              .map((p, i) => `${i === 0 ? 'M' : 'L'} ${xPos(p.ts).toFixed(1)} ${yPos(p.val).toFixed(1)}`)
              .join(' ');
            const areaPath =
              visIdx === 0 && s.points.length > 1
                ? `${linePath} L ${xPos(s.points[s.points.length - 1].ts).toFixed(1)} ${(padTop + plotH).toFixed(1)} L ${xPos(s.points[0].ts).toFixed(1)} ${(padTop + plotH).toFixed(1)} Z`
                : null;

            return (
              <g key={s.idx}>
                {areaPath && (
                  <path d={areaPath} fill={`url(#prom-area-${gradBaseId})`} />
                )}
                <path
                  d={linePath}
                  className={`prom-line-aura ${s.strokeCls}`}
                  fill="none"
                  strokeWidth={5}
                  opacity={0.14}
                />
                <path
                  d={linePath}
                  className={`prom-line ${s.strokeCls}`}
                />
                {s.points.length <= 28 &&
                  s.points.map((p, ptIdx) => (
                    <circle
                      key={ptIdx}
                      cx={xPos(p.ts)}
                      cy={yPos(p.val)}
                      r={3.4}
                      className={`prom-dot ${s.strokeCls}`}
                    />
                  ))}
              </g>
            );
          })}

          {activeTs !== null && (
            <g>
              <line
                x1={xPos(activeTs)}
                y1={padTop}
                x2={xPos(activeTs)}
                y2={padTop + plotH}
                className="prom-crosshair"
              />
              {hoveredReadings.map(({ series: s, point }) => (
                <circle
                  key={s.idx}
                  cx={xPos(point.ts)}
                  cy={yPos(point.val)}
                  r={4.5}
                  className={`prom-dot-active ${s.strokeCls}`}
                />
              ))}
            </g>
          )}
        </svg>

        <div className="chart-tooltip-slot">
          {activeTs !== null && hoveredReadings.length > 0 ? (
            <div className="chart-tooltip-bar mono tabular" data-testid="promql-chart-tooltip">
              <span className="chart-tooltip-title">{`${formatTs(activeTs)} UTC`}</span>
              {hoveredReadings.map(({ series: s, point }) => (
                <span key={s.idx} className="prom-tooltip-entry">
                  <span className={`prom-swatch ${s.strokeCls}`} aria-hidden="true" />
                  <span>{`${s.label}: `}</span>
                  <strong>{formatMetricVal(point.val, unitHint)}</strong>
                </span>
              ))}
            </div>
          ) : (
            <div className="chart-tooltip-idle mono">
              Move cursor across series to inspect exact timestamped readings
            </div>
          )}
        </div>
      </div>

      {renderLegend()}
    </div>
  );
}
