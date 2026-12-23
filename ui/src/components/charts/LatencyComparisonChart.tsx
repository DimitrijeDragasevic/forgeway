import { useId, useState } from 'react';
import { formatDeltaMs, formatDeltaPct, formatDurationMs } from '../../formatters';
import type { WorkloadProfile } from '../../types';

interface LatencyComparisonChartProps {
  baseline: WorkloadProfile;
  candidate: WorkloadProfile;
  baselineLabel?: string;
  candidateLabel?: string;
}

interface MetricPair {
  key: string;
  label: string;
  baseVal: number;
  candVal: number;
}

export interface LatencyPointLayout {
  key: string;
  label: string;
  baseVal: number;
  candVal: number;
  groupLeft: number;
  groupW: number;
  cx: number;
  yBase: number;
  yCand: number;
  deltaPct: number;
  nodeColor: string;
  deltaClass: 'svg-delta-err' | 'svg-delta-warn' | 'svg-delta-ok';
  baseLabelText: string;
  candLabelText: string;
  baseLabelX: number;
  baseLabelY: number;
  baseAnchor: 'middle' | 'end' | 'start';
  candLabelX: number;
  candLabelY: number;
  candAnchor: 'middle' | 'end' | 'start';
  groupLabelY: number;
  deltaLabelY: number;
  deltaLabelText: string;
}

export interface LatencyChartGeometry {
  svgWidth: number;
  svgHeight: number;
  padLeft: number;
  padRight: number;
  padTop: number;
  padBottom: number;
  plotW: number;
  plotH: number;
  scaleMax: number;
  decimals: number;
  ticks: Array<{ value: number; y: number; label: string }>;
  points: LatencyPointLayout[];
  baseCurveD: string;
  candCurveD: string;
  areaD: string;
  curveColor: string;
}

function sanitizeLatencyMs(raw: number): number {
  if (!Number.isFinite(raw) || raw < 0) return 0;
  return Math.min(raw, 3_600_000);
}

export function computeNiceUpperBound(rawMax: number): { scaleMax: number; decimals: number } {
  const cleanMax = sanitizeLatencyMs(rawMax);
  const safeMax = Math.max(0.05, cleanMax * 1.24);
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

export function formatAxisTick(value: number, decimals: number): string {
  const v = sanitizeLatencyMs(value);
  if (Math.abs(v) < 1e-9) return '0ms';
  if (v >= 100_000) return `${Math.round(v / 1000)}s`;
  if (v >= 10_000) return `${(v / 1000).toFixed(1)}s`;
  if (decimals === 0) return `${Math.round(v)}ms`;
  return `${v.toFixed(decimals)}ms`;
}

export function formatNodeLabel(value: number): string {
  const v = sanitizeLatencyMs(value);
  if (v >= 100_000) return `${Math.round(v / 1000)}s`;
  if (v >= 10_000) return `${(v / 1000).toFixed(1)}s`;
  if (v < 1) return `${v.toFixed(2)}ms`;
  if (v < 100) return `${v.toFixed(1)}ms`;
  return `${v.toFixed(0)}ms`;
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

export function solveLatencyChartGeometry(
  baseline: Pick<WorkloadProfile, 'p50_ms' | 'p95_ms' | 'p99_ms' | 'max_ms'>,
  candidate: Pick<WorkloadProfile, 'p50_ms' | 'p95_ms' | 'p99_ms' | 'max_ms'>
): LatencyChartGeometry {
  const pairs: MetricPair[] = [
    {
      key: 'p50',
      label: 'p50',
      baseVal: sanitizeLatencyMs(baseline.p50_ms),
      candVal: sanitizeLatencyMs(candidate.p50_ms),
    },
    {
      key: 'p95',
      label: 'p95',
      baseVal: sanitizeLatencyMs(baseline.p95_ms),
      candVal: sanitizeLatencyMs(candidate.p95_ms),
    },
    {
      key: 'p99',
      label: 'p99',
      baseVal: sanitizeLatencyMs(baseline.p99_ms),
      candVal: sanitizeLatencyMs(candidate.p99_ms),
    },
    {
      key: 'max',
      label: 'max',
      baseVal: sanitizeLatencyMs(baseline.max_ms),
      candVal: sanitizeLatencyMs(candidate.max_ms),
    },
  ];

  const rawMax = Math.max(0.1, ...pairs.flatMap((p) => [p.baseVal, p.candVal]));
  const { scaleMax, decimals } = computeNiceUpperBound(rawMax);

  const svgWidth = 760;
  const svgHeight = 196;
  const padLeft = 56;
  const padRight = 28;
  const padTop = 28;
  const padBottom = 40;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / pairs.length;

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => {
    const val = scaleMax * t;
    return {
      value: val,
      y: yPos(val),
      label: formatAxisTick(val, decimals),
    };
  });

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

  const baseP99 = sanitizeLatencyMs(baseline.p99_ms);
  const candP99 = sanitizeLatencyMs(candidate.p99_ms);
  const p99DeltaPct = baseP99 > 0.0001 ? ((candP99 - baseP99) / baseP99) * 100 : 0;
  const curveColor =
    p99DeltaPct > 15 ? '#ff453a' : p99DeltaPct > 5 ? '#ffd60a' : '#30d158';

  const bottomLimit = padTop + plotH - 4;
  const points: LatencyPointLayout[] = pairs.map((pair, idx) => {
    const groupLeft = padLeft + idx * groupW;
    const cx = basePts[idx].x;
    const yBase = basePts[idx].y;
    const yCand = candPts[idx].y;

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

    const vGap = Math.abs(yCand - yBase);
    const candHigherOnScreen = yCand <= yBase;
    const upperY = Math.min(yBase, yCand);
    const lowerY = Math.max(yBase, yCand);
    let baseLabelX = cx;
    let candLabelX = cx;
    let baseAnchor: 'middle' | 'end' | 'start' = 'middle';
    let candAnchor: 'middle' | 'end' | 'start' = 'middle';
    let baseLabelY: number;
    let candLabelY: number;

    // Require vGap >= 26 so the lower label's top edge (lowerY - 17.5) stays strictly
    // below the upper node circle's outer bottom (upperY + 4.9) with >= 3.6px margin.
    if (vGap >= 26 && upperY >= 24) {
      baseLabelY = Math.max(14, yBase - 8);
      candLabelY = Math.max(14, yCand - 9);
    } else if (upperY >= 24 && lowerY + 16 <= bottomLimit) {
      baseLabelY = candHigherOnScreen ? lowerY + 16 : Math.max(14, yBase - 9);
      candLabelY = candHigherOnScreen ? Math.max(14, yCand - 9) : lowerY + 16;
    } else {
      baseLabelX = cx - 8;
      candLabelX = cx + 8;
      baseAnchor = 'end';
      candAnchor = 'start';
      const clampedY = Math.min(bottomLimit - 2, Math.max(15, (yBase + yCand) / 2 - 6));
      baseLabelY = clampedY;
      candLabelY = clampedY;
    }

    return {
      key: pair.key,
      label: pair.label,
      baseVal: pair.baseVal,
      candVal: pair.candVal,
      groupLeft,
      groupW,
      cx,
      yBase,
      yCand,
      deltaPct,
      nodeColor,
      deltaClass,
      baseLabelText: formatNodeLabel(pair.baseVal),
      candLabelText: formatNodeLabel(pair.candVal),
      baseLabelX,
      baseLabelY,
      baseAnchor,
      candLabelX,
      candLabelY,
      candAnchor,
      groupLabelY: padTop + plotH + 15,
      deltaLabelY: padTop + plotH + 29,
      deltaLabelText: formatDeltaPct(deltaPct),
    };
  });

  return {
    svgWidth,
    svgHeight,
    padLeft,
    padRight,
    padTop,
    padBottom,
    plotW,
    plotH,
    scaleMax,
    decimals,
    ticks,
    points,
    baseCurveD,
    candCurveD,
    areaD,
    curveColor,
  };
}

export function LatencyComparisonChart({
  baseline,
  candidate,
  baselineLabel = 'Base',
  candidateLabel = 'Change',
}: LatencyComparisonChartProps) {
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  const geometry = solveLatencyChartGeometry(baseline, candidate);
  const {
    svgWidth,
    svgHeight,
    padLeft,
    padRight,
    padTop,
    plotH,
    ticks,
    points,
    baseCurveD,
    candCurveD,
    areaD,
    curveColor,
  } = geometry;

  const inspectedKey = hoveredKey ?? pinnedKey;
  const hoveredPair = points.find((p) => p.key === inspectedKey) ?? null;
  const hoveredDeltaMs = hoveredPair ? hoveredPair.candVal - hoveredPair.baseVal : 0;
  const hoveredDeltaPct = hoveredPair ? hoveredPair.deltaPct : 0;

  return (
    <div className="panel-card" data-testid="latency-comparison-chart">
      <div className="panel-card-header">
        <h3 className="panel-card-title">Latency</h3>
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

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg latency-compact-svg"
          role="group"
          aria-label={`Latency comparison between ${baselineLabel} and ${candidateLabel}`}
          onMouseLeave={() => setHoveredKey(null)}
        >
          <defs>
            <linearGradient id={`lat-area-${uid}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor={curveColor} stopOpacity="0.16" />
              <stop offset="100%" stopColor={curveColor} stopOpacity="0.0" />
            </linearGradient>
          </defs>

          {ticks.map((tick, idx) => (
            <g key={idx}>
              <line
                x1={padLeft}
                y1={tick.y}
                x2={svgWidth - padRight}
                y2={tick.y}
                className={idx === 0 ? 'svg-axis-line' : 'svg-grid-line'}
                stroke={idx === 0 ? 'rgba(255,255,255,0.14)' : 'rgba(255,255,255,0.07)'}
                strokeWidth={1}
              />
              <text
                x={padLeft - 8}
                y={tick.y + 4}
                textAnchor="end"
                className="svg-axis-label tabular"
              >
                {tick.label}
              </text>
            </g>
          ))}

          {areaD && <path d={areaD} fill={`url(#lat-area-${uid})`} />}

          <path
            d={baseCurveD}
            fill="none"
            stroke="#8e8e93"
            strokeWidth={1.8}
            strokeDasharray="4 4"
            strokeLinecap="round"
            opacity={0.9}
          />

          <path
            d={candCurveD}
            fill="none"
            stroke={curveColor}
            strokeWidth={2.3}
            strokeLinecap="round"
          />

          {points.map((pt) => {
            const isHovered = hoveredKey === pt.key;
            const isPinned = pinnedKey === pt.key;

            return (
              <g
                key={pt.key}
                className="svg-interactive-group"
                tabIndex={0}
                role="button"
                aria-label={`${pt.label}: ${baselineLabel} ${formatDurationMs(pt.baseVal)} vs ${candidateLabel} ${formatDurationMs(pt.candVal)}`}
                aria-pressed={isPinned}
                onMouseEnter={() => setHoveredKey(pt.key)}
                onFocus={() => setHoveredKey(pt.key)}
                onBlur={() => setHoveredKey((prev) => (prev === pt.key ? null : prev))}
                onClick={() => setPinnedKey((prev) => (prev === pt.key ? null : pt.key))}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setPinnedKey((prev) => (prev === pt.key ? null : pt.key));
                  }
                }}
              >
                <rect
                  x={pt.groupLeft + 6}
                  y={Math.max(2, padTop - 10)}
                  width={pt.groupW - 12}
                  height={plotH + 44}
                  rx={4}
                  className={
                    isPinned
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                <line
                  x1={pt.cx}
                  y1={pt.yBase}
                  x2={pt.cx}
                  y2={pt.yCand}
                  stroke="rgba(161, 161, 170, 0.36)"
                  strokeWidth={1.2}
                  strokeDasharray="2 2"
                />

                <circle
                  cx={pt.cx}
                  cy={pt.yBase}
                  r={3.5}
                  fill="#111216"
                  stroke="#a1a1aa"
                  strokeWidth={1.6}
                />
                <text
                  x={pt.baseLabelX}
                  y={pt.baseLabelY}
                  textAnchor={pt.baseAnchor}
                  className="svg-bar-value tabular"
                >
                  {pt.baseLabelText}
                </text>

                <circle
                  cx={pt.cx}
                  cy={pt.yCand}
                  r={4.2}
                  fill={pt.nodeColor}
                  stroke="#ffffff"
                  strokeWidth={1.4}
                />
                <text
                  x={pt.candLabelX}
                  y={pt.candLabelY}
                  textAnchor={pt.candAnchor}
                  className="svg-bar-value-strong tabular"
                >
                  {pt.candLabelText}
                </text>

                <text
                  x={pt.cx}
                  y={pt.groupLabelY}
                  textAnchor="middle"
                  className="svg-group-label"
                >
                  {pt.label}
                </text>
                <text
                  x={pt.cx}
                  y={pt.deltaLabelY}
                  textAnchor="middle"
                  className={`svg-delta-label tabular ${pt.deltaClass}`}
                >
                  {pt.deltaLabelText}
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
            <div className="chart-tooltip-idle mono">Hover or click a point to compare</div>
          )}
        </div>
      </div>
    </div>
  );
}
