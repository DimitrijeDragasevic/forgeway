import { formatDeltaPct, formatDurationMs } from '../../formatters';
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

export function LatencyComparisonChart({
  baseline,
  candidate,
  baselineLabel = 'Baseline',
  candidateLabel = 'Feature X',
}: LatencyComparisonChartProps) {
  const pairs: MetricPair[] = [
    { key: 'p50', label: 'p50', baseVal: baseline.p50_ms, candVal: candidate.p50_ms },
    { key: 'p95', label: 'p95', baseVal: baseline.p95_ms, candVal: candidate.p95_ms },
    { key: 'p99', label: 'p99', baseVal: baseline.p99_ms, candVal: candidate.p99_ms },
    { key: 'max', label: 'max', baseVal: baseline.max_ms, candVal: candidate.max_ms },
  ];

  const rawMax = Math.max(
    1,
    ...pairs.flatMap((p) => [p.baseVal, p.candVal])
  );
  // Nice rounded upper bound for crisp Y-axis ticks.
  const scaleMax = Math.ceil((rawMax * 1.18) / 5) * 5;
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const svgWidth = 540;
  const svgHeight = 236;
  const padLeft = 52;
  const padRight = 18;
  const padTop = 26;
  const padBottom = 50;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / pairs.length;
  const barW = Math.min(34, Math.floor((groupW - 28) / 2));
  const barGap = 8;

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

  return (
    <div className="panel-card" data-testid="latency-comparison-chart">
      <div className="panel-card-header">
        <div>
          <h3 className="panel-card-title">Latency Distribution Comparison</h3>
          <p className="panel-card-subtitle">
            End-to-end HTTP percentile profile (lower is faster)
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

      <div className="svg-chart-wrap">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="img"
          aria-label={`Latency distribution comparison between ${baselineLabel} and ${candidateLabel}`}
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
                  {tickVal >= 100 ? `${Math.round(tickVal)}` : tickVal.toFixed(0)}ms
                </text>
              </g>
            );
          })}

          {pairs.map((pair, idx) => {
            const groupCenter = padLeft + idx * groupW + groupW / 2;
            const xBase = groupCenter - barGap / 2 - barW;
            const xCand = groupCenter + barGap / 2;
            const yBase = yPos(pair.baseVal);
            const yCand = yPos(pair.candVal);
            const hBase = Math.max(2, padTop + plotH - yBase);
            const hCand = Math.max(2, padTop + plotH - yCand);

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
              <g key={pair.key}>
                <rect
                  x={xBase}
                  y={yBase}
                  width={barW}
                  height={hBase}
                  rx={4}
                  className="svg-bar-baseline"
                >
                  <title>{`${pair.label} ${baselineLabel}: ${formatDurationMs(pair.baseVal)}`}</title>
                </rect>
                <text
                  x={xBase + barW / 2}
                  y={Math.max(12, yBase - 6)}
                  textAnchor="middle"
                  className="svg-bar-value tabular"
                >
                  {pair.baseVal.toFixed(1)}
                </text>

                <rect
                  x={xCand}
                  y={yCand}
                  width={barW}
                  height={hCand}
                  rx={4}
                  className={candClass}
                >
                  <title>{`${pair.label} ${candidateLabel}: ${formatDurationMs(pair.candVal)} (${formatDeltaPct(deltaPct)})`}</title>
                </rect>
                <text
                  x={xCand + barW / 2}
                  y={Math.max(12, yCand - 6)}
                  textAnchor="middle"
                  className="svg-bar-value-strong tabular"
                >
                  {pair.candVal.toFixed(1)}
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
      </div>
    </div>
  );
}
