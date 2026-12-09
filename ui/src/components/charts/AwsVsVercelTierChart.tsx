import { useId, useState } from 'react';
import { formatNumber, formatUsd } from '../../formatters';
import type { TrafficTierRecommendation } from '../../types';

interface AwsVsVercelTierChartProps {
  recommendations: TrafficTierRecommendation[];
  selectedTierName: string;
  onSelectTier: (tierName: string) => void;
}

function niceUsdUpperBound(rawMax: number): number {
  const safe = Math.max(10, rawMax * 1.24);
  const exp = Math.floor(Math.log10(safe));
  const mag = Math.pow(10, exp);
  const norm = safe / mag;
  const mult = norm <= 1.2 ? 1.2 : norm <= 2 ? 2 : norm <= 3 ? 3 : norm <= 5 ? 5 : norm <= 8 ? 8 : 10;
  return mult * mag;
}

function formatAxisUsd(val: number): string {
  if (val === 0) return '$0';
  if (val >= 1000) return `$${(val / 1000).toFixed(1)}k`;
  return `$${Math.round(val)}`;
}

function formatShortUsd(val: number): string {
  if (val >= 100) return `$${Math.round(val)}`;
  return `$${val.toFixed(0)}`;
}

function buildSmoothPath(pts: Array<{ x: number; y: number }>): string {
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

export function AwsVsVercelTierChart({
  recommendations,
  selectedTierName,
  onSelectTier,
}: AwsVsVercelTierChartProps) {
  const [hoveredTierName, setHoveredTierName] = useState<string | null>(null);
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '');

  if (recommendations.length === 0) {
    return null;
  }

  const rows = recommendations.map((tier) => {
    const awsUsd = Math.max(0, tier.monthly_total_usd);
    const vercelUsd = Math.max(
      0,
      tier.vercel_equivalent_monthly_usd ?? tier.baseline_monthly_total_usd
    );
    const hasVercel = (tier.vercel_equivalent_monthly_usd ?? 0) > 0;
    const savingsUsd =
      tier.aws_savings_vs_vercel_usd != null
        ? tier.aws_savings_vs_vercel_usd
        : hasVercel
          ? Math.max(0, vercelUsd - awsUsd)
          : 0;
    const savingsPct =
      tier.aws_savings_vs_vercel_pct != null
        ? tier.aws_savings_vs_vercel_pct
        : vercelUsd > 0 && hasVercel
          ? (savingsUsd / vercelUsd) * 100
          : 0;
    return { tier, awsUsd, vercelUsd, hasVercel, savingsUsd, savingsPct };
  });

  const maxVal = Math.max(10, ...rows.flatMap((r) => [r.awsUsd, r.vercelUsd]));
  const scaleMax = niceUsdUpperBound(maxVal);
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const svgWidth = 760;
  const svgHeight = 274;
  const padLeft = 60;
  const padRight = 24;
  // Dedicated top callout lane (y = 6..26) so savings badges NEVER collide with bar dollar labels!
  const padTop = 50;
  const padBottom = 54;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / rows.length;
  const spireHalfW = Math.min(14, Math.floor((groupW - 44) / 4));
  const pairOffset = Math.max(18, spireHalfW + 8);

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

  const awsPts = rows.map((r, idx) => ({
    x: padLeft + idx * groupW + groupW / 2 - pairOffset,
    y: yPos(r.awsUsd),
  }));
  const vercelPts = rows.map((r, idx) => ({
    x: padLeft + idx * groupW + groupW / 2 + pairOffset,
    y: yPos(r.vercelUsd),
  }));

  const awsCurveD = buildSmoothPath(awsPts);
  const vercelCurveD = buildSmoothPath(vercelPts);

  const inspected =
    rows.find((r) => r.tier.tier_name === hoveredTierName) ??
    rows.find((r) => r.tier.tier_name === selectedTierName) ??
    rows[0];

  return (
    <div className="aws-tier-chart-card" data-testid="aws-vs-vercel-tier-chart">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">4-TIER CLOUD ECONOMICS // KHALA COST CONDUIT</span>
          <h4 className="panel-card-title">AWS Direct vs. Vercel Pro + Neon (Monthly USD)</h4>
          <p className="panel-card-subtitle">
            Click any traffic tier spire to inspect its AWS compute, RDS, and CI sizing below
          </p>
        </div>
        <div className="chart-legend" aria-label="Cost comparison legend">
          <span className="legend-item">
            <span className="legend-swatch swatch-candidate" aria-hidden="true" />
            AWS Direct
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-baseline" aria-hidden="true" />
            Vercel Pro + Neon
          </span>
        </div>
      </div>

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="group"
          aria-label="Four-tier monthly cost comparison between AWS Direct and Vercel Pro plus Neon"
          onMouseLeave={() => setHoveredTierName(null)}
        >
          <defs>
            <linearGradient id={`aws-spire-cyan-${uid}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="#7df9ff" stopOpacity="0.92" />
              <stop offset="100%" stopColor="#00e5ff" stopOpacity="0.22" />
            </linearGradient>
            <linearGradient id={`vercel-spire-gold-${uid}`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="#fde047" stopOpacity="0.88" />
              <stop offset="100%" stopColor="#f5c518" stopOpacity="0.2" />
            </linearGradient>
          </defs>

          {ticks.map((tick, idx) => {
            const y = yPos(tick);
            return (
              <g key={idx}>
                <line
                  x1={padLeft}
                  y1={y}
                  x2={svgWidth - padRight}
                  y2={y}
                  className={idx === 0 ? 'svg-axis-line' : 'svg-grid-line'}
                  strokeDasharray={idx === 0 ? undefined : '2 6'}
                />
                <text
                  x={padLeft - 8}
                  y={y + 4}
                  textAnchor="end"
                  className="svg-axis-label tabular"
                >
                  {formatAxisUsd(tick)}
                </text>
              </g>
            );
          })}

          {/* Vercel Pro + Neon Dotted Golden Reference Trajectory */}
          <path
            d={vercelCurveD}
            fill="none"
            stroke="#f5c518"
            strokeWidth={1.9}
            strokeDasharray="3 6"
            opacity={0.76}
          />

          {/* AWS Direct Khala Force Dotted Trajectory + Surging Plasma Filament */}
          <path
            d={awsCurveD}
            fill="none"
            stroke="#00e5ff"
            strokeWidth={6}
            strokeLinecap="round"
            opacity={0.18}
          />
          <path
            d={awsCurveD}
            fill="none"
            stroke="#00e5ff"
            strokeWidth={2.2}
            strokeDasharray="2.5 5.5"
            className="khala-dotted-march"
          />
          <path
            d={awsCurveD}
            fill="none"
            stroke="#a5f9ff"
            strokeWidth={2.6}
            strokeLinecap="round"
            className="khala-force-surge-beam"
          />

          {rows.map((row, idx) => {
            const groupLeft = padLeft + idx * groupW;
            const center = groupLeft + groupW / 2;
            const cxAws = awsPts[idx].x;
            const cxVercel = vercelPts[idx].x;
            const yAws = awsPts[idx].y;
            const yVercel = vercelPts[idx].y;
            const baseY = padTop + plotH;
            const isSelected = row.tier.tier_name === selectedTierName;
            const isHovered = row.tier.tier_name === hoveredTierName;

            // Tapered Protoss crystal obelisk spire polygons (non-rectangular!)
            const awsTipY = Math.min(baseY - 4, yAws);
            const vercelTipY = Math.min(baseY - 4, yVercel);
            const awsSpirePts = `${cxAws},${awsTipY} ${cxAws + spireHalfW},${Math.min(baseY, awsTipY + 10)} ${cxAws + spireHalfW * 0.82},${baseY} ${cxAws - spireHalfW * 0.82},${baseY} ${cxAws - spireHalfW},${Math.min(baseY, awsTipY + 10)}`;
            const vercelSpirePts = `${cxVercel},${vercelTipY} ${cxVercel + spireHalfW},${Math.min(baseY, vercelTipY + 10)} ${cxVercel + spireHalfW * 0.82},${baseY} ${cxVercel - spireHalfW * 0.82},${baseY} ${cxVercel - spireHalfW},${Math.min(baseY, vercelTipY + 10)}`;

            return (
              <g
                key={row.tier.tier_name}
                className="svg-interactive-group"
                role="button"
                tabIndex={0}
                aria-label={`Select ${row.tier.tier_name}: AWS ${formatUsd(row.awsUsd)}/mo vs Vercel ${formatUsd(row.vercelUsd)}/mo`}
                aria-pressed={isSelected}
                onClick={() => onSelectTier(row.tier.tier_name)}
                onMouseEnter={() => setHoveredTierName(row.tier.tier_name)}
                onFocus={() => setHoveredTierName(row.tier.tier_name)}
                onBlur={() =>
                  setHoveredTierName((prev) => (prev === row.tier.tier_name ? null : prev))
                }
                onKeyDown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    onSelectTier(row.tier.tier_name);
                  }
                }}
              >
                <polygon
                  points={`${groupLeft + 14},${padTop - 42} ${groupLeft + groupW - 14},${padTop - 42} ${groupLeft + groupW - 8},${padTop - 36} ${groupLeft + groupW - 8},${baseY + 42} ${groupLeft + 8},${baseY + 42} ${groupLeft + 8},${padTop - 36}`}
                  className={
                    isSelected
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                {/* Dedicated Top Hexagonal Crystal Savings Badge (never overlaps bar values!) */}
                {row.hasVercel && row.savingsPct > 0 && (
                  <g>
                    <polygon
                      points={`${center - 34},7 ${center + 34},7 ${center + 40},15.5 ${center + 34},24 ${center - 34},24 ${center - 40},15.5`}
                      className="svg-savings-pill-bg"
                    />
                    <text
                      x={center}
                      y={19}
                      textAnchor="middle"
                      className="svg-savings-pill-text tabular"
                    >
                      {`-${row.savingsPct.toFixed(0)}% AWS`}
                    </text>
                  </g>
                )}

                {/* Tapered Protoss Khaydarin Crystal Spire (AWS Direct) */}
                <polygon
                  points={awsSpirePts}
                  fill={`url(#aws-spire-cyan-${uid})`}
                  stroke="#00e5ff"
                  strokeWidth={1.2}
                />
                <polygon
                  points={`${cxAws},${awsTipY - 4} ${cxAws + 4},${awsTipY} ${cxAws},${awsTipY + 4} ${cxAws - 4},${awsTipY}`}
                  fill="#a5f9ff"
                />
                <text
                  x={cxAws}
                  y={Math.max(36, awsTipY - 8)}
                  textAnchor="middle"
                  className="svg-bar-value-strong tabular"
                >
                  {formatShortUsd(row.awsUsd)}
                </text>

                {/* Tapered Khalai Gold Spire (Vercel Pro + Neon) */}
                <polygon
                  points={vercelSpirePts}
                  fill={`url(#vercel-spire-gold-${uid})`}
                  stroke="#f5c518"
                  strokeWidth={1.2}
                />
                <polygon
                  points={`${cxVercel},${vercelTipY - 4} ${cxVercel + 4},${vercelTipY} ${cxVercel},${vercelTipY + 4} ${cxVercel - 4},${vercelTipY}`}
                  fill="#fde047"
                />
                <text
                  x={cxVercel}
                  y={Math.max(36, vercelTipY - 8)}
                  textAnchor="middle"
                  className="svg-bar-value tabular"
                >
                  {formatShortUsd(row.vercelUsd)}
                </text>

                <text
                  x={center}
                  y={baseY + 19}
                  textAnchor="middle"
                  className={isSelected ? 'svg-group-label svg-group-label-active' : 'svg-group-label'}
                >
                  {row.tier.tier_name}
                </text>
                <text
                  x={center}
                  y={baseY + 35}
                  textAnchor="middle"
                  className="svg-axis-label tabular"
                >
                  {`${formatNumber(row.tier.target_rpm)} RPM`}
                </text>
              </g>
            );
          })}
        </svg>

        {inspected && (
          <div className="chart-tooltip-bar mono tabular" data-testid="aws-tier-chart-tooltip">
            <span className="chart-tooltip-title">{inspected.tier.tier_name}</span>
            <span>
              AWS: <strong>{formatUsd(inspected.awsUsd)}/mo</strong>
            </span>
            {inspected.hasVercel && (
              <>
                <span>
                  Vercel + Neon: <strong>{formatUsd(inspected.vercelUsd)}/mo</strong>
                </span>
                <span className="delta-ok">
                  {`Save ${formatUsd(inspected.savingsUsd)}/mo (${inspected.savingsPct.toFixed(1)}%)`}
                </span>
              </>
            )}
            <span className="muted-text">
              {`${inspected.tier.compute_instance} ×${inspected.tier.replicas} + ${inspected.tier.database_instance}`}
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
