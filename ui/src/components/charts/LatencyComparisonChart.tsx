import { useState } from 'react';
import { formatDeltaMs, formatDeltaPct, formatDurationMs } from '../../formatters';
import type { WorkloadProfile } from '../../types';
import { WinampPixelBar } from './WinampHoloSpectrum';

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

function computeNiceUpperBound(rawMax: number): { scaleMax: number; decimals: number } {
  const safeMax = Math.max(0.05, rawMax * 1.18);
  const exponent = Math.floor(Math.log10(safeMax));
  const magnitude = Math.pow(10, exponent);
  const normalized = safeMax / magnitude;

  let niceNorm: number;
  if (normalized <= 1) {
    niceNorm = 1;
  } else if (normalized <= 1.2) {
    niceNorm = 1.2;
  } else if (normalized <= 1.6) {
    niceNorm = 1.6;
  } else if (normalized <= 2) {
    niceNorm = 2;
  } else if (normalized <= 2.4) {
    niceNorm = 2.4;
  } else if (normalized <= 3) {
    niceNorm = 3;
  } else if (normalized <= 4) {
    niceNorm = 4;
  } else if (normalized <= 5) {
    niceNorm = 5;
  } else if (normalized <= 6) {
    niceNorm = 6;
  } else if (normalized <= 8) {
    niceNorm = 8;
  } else {
    niceNorm = 10;
  }

  const scaleMax = niceNorm * magnitude;
  const step = scaleMax / 4;
  const decimals = step < 0.1 ? 2 : step < 1 ? 1 : 0;
  return { scaleMax, decimals };
}

function formatAxisTick(value: number, decimals: number): string {
  if (Math.abs(value) < 1e-9) {
    return '0ms';
  }
  if (decimals === 0) {
    return `${Math.round(value)}ms`;
  }
  return `${value.toFixed(decimals)}ms`;
}

function formatBarLabel(value: number): string {
  if (value < 1) return value.toFixed(2);
  if (value < 100) return value.toFixed(1);
  return value.toFixed(0);
}

export function LatencyComparisonChart({
  baseline,
  candidate,
  baselineLabel = 'Baseline',
  candidateLabel = 'Feature X',
}: LatencyComparisonChartProps) {
  const [hoveredKey, setHoveredKey] = useState<string | null>(null);
  const [pinnedKey, setPinnedKey] = useState<string | null>(null);

  const pairs: MetricPair[] = [
    { key: 'p50', label: 'p50', baseVal: baseline.p50_ms, candVal: candidate.p50_ms },
    { key: 'p95', label: 'p95', baseVal: baseline.p95_ms, candVal: candidate.p95_ms },
    { key: 'p99', label: 'p99', baseVal: baseline.p99_ms, candVal: candidate.p99_ms },
    { key: 'max', label: 'max', baseVal: baseline.max_ms, candVal: candidate.max_ms },
  ];

  const rawMax = Math.max(0.1, ...pairs.flatMap((p) => [p.baseVal, p.candVal]));
  const { scaleMax, decimals } = computeNiceUpperBound(rawMax);
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const svgWidth = 540;
  const svgHeight = 244;
  const padLeft = 58;
  const padRight = 18;
  const padTop = 28;
  const padBottom = 52;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / pairs.length;
  const barW = Math.min(34, Math.floor((groupW - 28) / 2));
  const barGap = 8;

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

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
          <h3 className="panel-card-title">Latency Distribution Comparison</h3>
          <p className="panel-card-subtitle">
            End-to-end HTTP percentile profile (hover any percentile group for exact delta)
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

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="group"
          aria-label={`Latency distribution comparison between ${baselineLabel} and ${candidateLabel}`}
          onMouseLeave={() => setHoveredKey(null)}
        >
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

          {pairs.map((pair, idx) => {
            const groupLeft = padLeft + idx * groupW;
            const groupCenter = groupLeft + groupW / 2;
            const xBase = groupCenter - barGap / 2 - barW;
            const xCand = groupCenter + barGap / 2;
            const yBase = yPos(pair.baseVal);
            const yCand = yPos(pair.candVal);
            const hBase = Math.max(2, padTop + plotH - yBase);
            const hCand = Math.max(2, padTop + plotH - yCand);
            const isHovered = hoveredKey === pair.key;
            const isPinned = pinnedKey === pair.key;

            const deltaPct =
              pair.baseVal > 0.0001
                ? ((pair.candVal - pair.baseVal) / pair.baseVal) * 100
                : 0;
            const candClass =
              deltaPct > 15
                ? 'svg-bar-regressed'
                : deltaPct > 5
                  ? 'svg-bar-warn'
                  : 'svg-bar-candidate';
            const deltaClass =
              deltaPct > 15
                ? 'svg-delta-err'
                : deltaPct > 5
                  ? 'svg-delta-warn'
                  : 'svg-delta-ok';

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
                  y={padTop - 8}
                  width={groupW - 12}
                  height={plotH + 46}
                  rx={8}
                  className={
                    isPinned
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                <WinampPixelBar
                  x={xBase}
                  y={yBase}
                  width={barW}
                  height={hBase}
                  palette="baseline"
                  title={`${pair.label} ${baselineLabel}: ${formatDurationMs(pair.baseVal)}`}
                />
                <text
                  x={xBase + barW / 2}
                  y={Math.max(13, yBase - 8)}
                  textAnchor="middle"
                  className="svg-bar-value tabular"
                >
                  {formatBarLabel(pair.baseVal)}
                </text>

                <WinampPixelBar
                  x={xCand}
                  y={yCand}
                  width={barW}
                  height={hCand}
                  palette={
                    candClass === 'svg-bar-regressed'
                      ? 'regressed'
                      : candClass === 'svg-bar-warn'
                        ? 'warn'
                        : 'candidate'
                  }
                  title={`${pair.label} ${candidateLabel}: ${formatDurationMs(pair.candVal)} (${formatDeltaPct(deltaPct)})`}
                />
                <text
                  x={xCand + barW / 2}
                  y={Math.max(13, yCand - 8)}
                  textAnchor="middle"
                  className="svg-bar-value-strong tabular"
                >
                  {formatBarLabel(pair.candVal)}
                </text>

                <text
                  x={groupCenter}
                  y={padTop + plotH + 18}
                  textAnchor="middle"
                  className="svg-group-label"
                >
                  {pair.label}
                </text>
                <text
                  x={groupCenter}
                  y={padTop + plotH + 34}
                  textAnchor="middle"
                  className={`svg-delta-label tabular ${deltaClass}`}
                >
                  {formatDeltaPct(deltaPct)}
                </text>
              </g>
            );
          })}
        </svg>

        {hoveredPair && (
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
        )}
      </div>
    </div>
  );
}
