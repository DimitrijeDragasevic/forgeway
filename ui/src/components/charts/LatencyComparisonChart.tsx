import { useId, useState } from 'react';
import { formatDeltaMs, formatDeltaPct, formatDurationMs } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { WorkloadProfile } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface LatencyComparisonChartProps {
  baseline: WorkloadProfile;
  candidate: WorkloadProfile;
  baselineLabel?: string;
  candidateLabel?: string;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

interface MetricPair {
  key: string;
  label: string;
  baseVal: number;
  candVal: number;
}

function computeNiceUpperBound(rawMax: number): { scaleMax: number; decimals: number } {
  const safeMax = Math.max(0.05, rawMax * 1.24);
  const exponent = Math.floor(Math.log10(safeMax));
  const magnitude = Math.pow(10, exponent);
  const normalized = safeMax / magnitude;

  let niceNorm: number;
  if (normalized <= 1) niceNorm = 1;
  else if (normalized <= 1.2) niceNorm = 1.2;
  else if (normalized <= 1.6) niceNorm = 1.6;
  else if (normalized <= 2) niceNorm = 2;
  else if (normalized <= 2.4) niceNorm = 2.4;
  else if (normalized <= 3) niceNorm = 3;
  else if (normalized <= 4) niceNorm = 4;
  else if (normalized <= 5) niceNorm = 5;
  else if (normalized <= 6) niceNorm = 6;
  else if (normalized <= 8) niceNorm = 8;
  else niceNorm = 10;

  const scaleMax = niceNorm * magnitude;
  const step = scaleMax / 4;
  const decimals = step < 0.1 ? 2 : step < 1 ? 1 : 0;
  return { scaleMax, decimals };
}

function formatAxisTick(value: number, decimals: number): string {
  if (Math.abs(value) < 1e-9) return '0ms';
  if (decimals === 0) return `${Math.round(value)}ms`;
  return `${value.toFixed(decimals)}ms`;
}

function formatNodeLabel(value: number): string {
  if (value < 1) return `${value.toFixed(2)}ms`;
  if (value < 100) return `${value.toFixed(1)}ms`;
  return `${value.toFixed(0)}ms`;
}

function buildSmoothCurvePath(pts: Array<{ x: number; y: number }>): string {
  if (pts.length === 0) return '';
  if (pts.length === 1) return `M ${pts[0].x} ${pts[0].y}`;
  let d = `M ${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
  for (let i = 0; i < pts.length - 1; i++) {
    const p0 = pts[i];
    const p1 = pts[i + 1];
    const midX = ((p0.x + p1.x) / 2).toFixed(1);
    d += ` C ${midX} ${p0.y.toFixed(1)}, ${midX} ${p1.y.toFixed(1)}, ${p1.x.toFixed(1)} ${p1.y.toFixed(1)}`;
  }
  return d;
}

export function LatencyComparisonChart({
  baseline,
  candidate,
  baselineLabel = 'Baseline',
  candidateLabel = 'Feature X',
  lineage,
  navigator,
}: LatencyComparisonChartProps) {
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  const pairs: MetricPair[] = [
    { key: 'p50', label: 'p50', baseVal: baseline.p50_ms, candVal: candidate.p50_ms },
    { key: 'p95', label: 'p95', baseVal: baseline.p95_ms, candVal: candidate.p95_ms },
    { key: 'p99', label: 'p99', baseVal: baseline.p99_ms, candVal: candidate.p99_ms },
    { key: 'max', label: 'max', baseVal: baseline.max_ms, candVal: candidate.max_ms },
  ];

  const rawMax = Math.max(0.1, ...pairs.flatMap((p) => [p.baseVal, p.candVal]));
  const { scaleMax, decimals } = computeNiceUpperBound(rawMax);
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const svgWidth = 560;
  const svgHeight = 266;
  const padLeft = 60;
  const padRight = 24;
  const padTop = 36;
  const padBottom = 56;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / pairs.length;

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

  const basePts = pairs.map((p, idx) => ({
    x: padLeft + idx * groupW + groupW / 2,
    y: yPos(p.baseVal),
  }));
  const candPts = pairs.map((p, idx) => ({
    x: padLeft + idx * groupW + groupW / 2,
    y: yPos(p.candVal),
  }));

  const baseCurveD = buildSmoothCurvePath(basePts);
  const candCurveD = buildSmoothCurvePath(candPts);
  const areaD =
    candPts.length > 1
      ? `${candCurveD} L ${candPts[candPts.length - 1].x.toFixed(1)} ${(padTop + plotH).toFixed(1)} L ${candPts[0].x.toFixed(1)} ${(padTop + plotH).toFixed(1)} Z`
      : '';

  const p99DeltaPct =
    baseline.p99_ms > 0.0001
      ? ((candidate.p99_ms - baseline.p99_ms) / baseline.p99_ms) * 100
      : 0;
  const curveColor =
    p99DeltaPct > 15 ? '#ff453a' : p99DeltaPct > 5 ? '#ffd60a' : '#30d158';

  const inspectedKey = hoveredKey ?? pinnedKey;
  const hoveredPair = pairs.find((p) => p.key === inspectedKey) ?? null;
  const hoveredDeltaMs = hoveredPair ? hoveredPair.candVal - hoveredPair.baseVal : 0;
  const hoveredDeltaPct =
    hoveredPair && hoveredPair.baseVal > 0.0001
      ? ((hoveredPair.candVal - hoveredPair.baseVal) / hoveredPair.baseVal) * 100
      : 0;

  return (
    <div className="panel-card" data-testid="latency-comparison-chart">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">EMPIRICAL LATENCY PERCENTILES</span>
          <h3 className="panel-card-title">Latency Distribution Comparison</h3>
          <p className="panel-card-subtitle">
            Baseline vs. candidate HTTP response distribution (click any percentile to pin)
          </p>
        </div>
        <div className="chart-legend" aria-label="Chart legend">
          <span className="legend-item">
            <span className="legend-swatch swatch-baseline" aria-hidden="true" />
            {baselineLabel}
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-candidate" aria-hidden="true" />
            {candidateLabel}
          </span>
        </div>
      </div>

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} />}

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="group"
          aria-label={`Latency distribution comparison between ${baselineLabel} and ${candidateLabel}`}
          onMouseLeave={() => setHoveredKey(null)}
        >
          <defs>
            <linearGradient id={`instruments-lat-area-${uid}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor={curveColor} stopOpacity="0.16" />
              <stop offset="100%" stopColor={curveColor} stopOpacity="0.0" />
            </linearGradient>
          </defs>

          {ticks.map((tickVal, idx) => {
            const y = yPos(tickVal);
            return (
              <g key={idx}>
                <line
                  x1={padLeft}
                  y1={y}
                  x2={svgWidth - padRight}
                  y2={y}
                  className={idx === 0 ? 'svg-axis-line' : 'svg-grid-line'}
                  stroke={idx === 0 ? 'rgba(255,255,255,0.14)' : 'rgba(255,255,255,0.07)'}
                  strokeWidth={1}
                />
                <text
                  x={padLeft - 8}
                  y={y + 4}
                  textAnchor="end"
                  className="svg-axis-label tabular"
                >
                  {formatAxisTick(tickVal, decimals)}
                </text>
              </g>
            );
          })}

          {/* Subtle Instruments Area Fill */}
          {areaD && <path d={areaD} fill={`url(#instruments-lat-area-${uid})`} />}

          {/* Baseline Machined-Silver Dashed Reference Curve */}
          <path
            d={baseCurveD}
            fill="none"
            stroke="#8e8e93"
            strokeWidth={1.8}
            strokeDasharray="4 4"
            strokeLinecap="round"
            opacity={0.9}
          />

          {/* Candidate Continuous Optical Precision Curve */}
          <path
            d={candCurveD}
            fill="none"
            stroke={curveColor}
            strokeWidth={2.3}
            strokeLinecap="round"
          />
          <path
            d={candCurveD}
            fill="none"
            stroke={curveColor}
            strokeWidth={2.6}
            strokeLinecap="round"
            opacity={0.85}
            className="khala-force-surge-beam"
          />

          {pairs.map((pair, idx) => {
            const groupLeft = padLeft + idx * groupW;
            const cx = basePts[idx].x;
            const yBase = basePts[idx].y;
            const yCand = candPts[idx].y;
            const isHovered = hoveredKey === pair.key;
            const isPinned = pinnedKey === pair.key;

            const deltaPct =
              pair.baseVal > 0.0001
                ? ((pair.candVal - pair.baseVal) / pair.baseVal) * 100
                : 0;
            const nodeColor =
              deltaPct > 15 ? '#ff453a' : deltaPct > 5 ? '#ffd60a' : '#30d158';
            const deltaClass =
              deltaPct > 15
                ? 'svg-delta-err'
                : deltaPct > 5
                  ? 'svg-delta-warn'
                  : 'svg-delta-ok';

            // Guaranteed 2D collision-free label placement (even when nodes sit near bottom axis!)
            const vGap = Math.abs(yCand - yBase);
            const bottomLimit = padTop + plotH - 5;
            let baseLabelX = cx;
            let candLabelX = cx;
            let baseAnchor: 'middle' | 'end' | 'start' = 'middle';
            let candAnchor: 'middle' | 'end' | 'start' = 'middle';
            let baseLabelY: number;
            let candLabelY: number;

            if (vGap >= 24) {
              // Plenty of vertical separation: place each label cleanly above its own diamond
              baseLabelY = Math.max(15, yBase - 12);
              candLabelY = Math.max(15, yCand - 13);
            } else {
              const candHigherOnScreen = yCand <= yBase;
              const lowerY = Math.max(yBase, yCand);
              if (lowerY + 21 <= bottomLimit) {
                baseLabelY = candHigherOnScreen ? lowerY + 21 : Math.max(15, yBase - 12);
                candLabelY = candHigherOnScreen ? Math.max(15, yCand - 13) : lowerY + 21;
              } else {
                // Both points near bottom axis: split horizontally left/right above diamonds
                baseLabelX = cx - 8;
                candLabelX = cx + 8;
                baseAnchor = 'end';
                candAnchor = 'start';
                baseLabelY = Math.max(15, yBase - 11);
                candLabelY = Math.max(15, yCand - 11);
              }
            }

            return (
              <g
                key={pair.key}
                className="svg-interactive-group"
                tabIndex={0}
                role="button"
                aria-label={`${pair.label}: ${baselineLabel} ${formatDurationMs(pair.baseVal)} vs ${candidateLabel} ${formatDurationMs(pair.candVal)} (${formatDeltaPct(deltaPct)})`}
                aria-pressed={isPinned}
                onMouseEnter={() => setHoveredKey(pair.key)}
                onFocus={() => setHoveredKey(pair.key)}
                onBlur={() => setHoveredKey((prev) => (prev === pair.key ? null : prev))}
                onClick={() => setPinnedKey((prev) => (prev === pair.key ? null : pair.key))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setPinnedKey((prev) => (prev === pair.key ? null : pair.key));
                  }
                }}
              >
                <rect
                  x={groupLeft + 6}
                  y={padTop - 12}
                  width={groupW - 12}
                  height={plotH + 50}
                  rx={4}
                  className={
                    isPinned
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                {/* Subtle vertical delta connector between baseline and candidate */}
                <line
                  x1={cx}
                  y1={yBase}
                  x2={cx}
                  y2={yCand}
                  stroke="rgba(161, 161, 170, 0.36)"
                  strokeWidth={1.3}
                  strokeDasharray="2 2"
                />

                {/* Baseline Machined-Silver Ring Marker */}
                <circle
                  cx={cx}
                  cy={yBase}
                  r={4.2}
                  fill="#111216"
                  stroke="#a1a1aa"
                  strokeWidth={1.8}
                />
                <text
                  x={baseLabelX}
                  y={baseLabelY}
                  textAnchor={baseAnchor}
                  className="svg-bar-value tabular"
                >
                  {formatNodeLabel(pair.baseVal)}
                </text>

                {/* Candidate White-Rimmed Precision Marker */}
                <circle
                  cx={cx}
                  cy={yCand}
                  r={5}
                  fill={nodeColor}
                  stroke="#ffffff"
                  strokeWidth={1.5}
                />
                <text
                  x={candLabelX}
                  y={candLabelY}
                  textAnchor={candAnchor}
                  className="svg-bar-value-strong tabular"
                >
                  {formatNodeLabel(pair.candVal)}
                </text>

                <text
                  x={cx}
                  y={padTop + plotH + 19}
                  textAnchor="middle"
                  className="svg-group-label"
                >
                  {pair.label}
                </text>
                <text
                  x={cx}
                  y={padTop + plotH + 35}
                  textAnchor="middle"
                  className={`svg-delta-label tabular ${deltaClass}`}
                >
                  {formatDeltaPct(deltaPct)}
                </text>
              </g>
            );
          })}
        </svg>

        <div className="chart-tooltip-slot">
          {hoveredPair ? (
            <div className="chart-tooltip-bar mono tabular" data-testid="latency-chart-tooltip">
              <span className="chart-tooltip-title">{hoveredPair.label.toUpperCase()}</span>
              <span>
                {`${baselineLabel}: `}
                <strong>{formatDurationMs(hoveredPair.baseVal)}</strong>
              </span>
              <span>
                {`${candidateLabel}: `}
                <strong>{formatDurationMs(hoveredPair.candVal)}</strong>
              </span>
              <span
                className={
                  hoveredDeltaPct > 15
                    ? 'delta-err'
                    : hoveredDeltaPct > 5
                      ? 'delta-warn'
                      : 'delta-ok'
                }
              >
                {`${formatDeltaMs(hoveredDeltaMs)} (${formatDeltaPct(hoveredDeltaPct)})`}
              </span>
            </div>
          ) : (
            <div className="chart-tooltip-idle mono">
              Hover or click any percentile marker to inspect baseline vs. candidate values
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
