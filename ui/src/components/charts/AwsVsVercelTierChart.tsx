import { useState } from 'react';
import { formatNumber, formatUsd } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { TrafficTierRecommendation } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface AwsVsVercelTierChartProps {
  recommendations: TrafficTierRecommendation[];
  selectedTierName: string;
  onSelectTier: (tierName: string) => void;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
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

export function AwsVsVercelTierChart({
  recommendations,
  selectedTierName,
  onSelectTier,
  lineage,
  navigator,
}: AwsVsVercelTierChartProps) {
  const [hoveredTierName, setHoveredTierName] = useState<string | null>(null);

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
  // Dedicated top callout lane (y = 7..25) so savings pills NEVER collide with bar dollar labels
  const padTop = 50;
  const padBottom = 54;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const groupW = plotW / rows.length;
  const barGap = 10;
  const barW = Math.max(14, Math.min(28, Math.floor((groupW - 40) / 2)));

  const yPos = (v: number) => padTop + plotH - (Math.max(0, v) / scaleMax) * plotH;

  const inspected =
    rows.find((r) => r.tier.tier_name === hoveredTierName) ??
    rows.find((r) => r.tier.tier_name === selectedTierName) ??
    rows[0];

  return (
    <div className="aws-tier-chart-card" data-testid="aws-vs-vercel-tier-chart">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">4-TIER CLOUD SIZING · COMPUTE &amp; RDS DATABASE</span>
          <h4 className="panel-card-title">AWS Direct vs. Vercel Pro + Neon (Monthly USD)</h4>
          <p className="panel-card-subtitle">
            Click any traffic tier bar to inspect its AWS compute, RDS, and CI sizing below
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

      {lineage && <GraphContextStrip lineage={lineage} navigator={navigator} compact />}

      <div className="svg-chart-wrap chart-interactive-host">
        <svg
          viewBox={`0 0 ${svgWidth} ${svgHeight}`}
          className="precision-svg"
          role="group"
          aria-label="Four-tier monthly cost comparison between AWS Direct and Vercel Pro plus Neon"
          onMouseLeave={() => setHoveredTierName(null)}
        >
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

          {rows.map((row, idx) => {
            const groupLeft = padLeft + idx * groupW;
            const center = groupLeft + groupW / 2;
            const baseY = padTop + plotH;
            const xAws = center - barGap / 2 - barW;
            const xVercel = center + barGap / 2;
            const cxAws = xAws + barW / 2;
            const cxVercel = xVercel + barW / 2;

            const hAws = Math.max(4, baseY - yPos(row.awsUsd));
            const hVercel = Math.max(4, baseY - yPos(row.vercelUsd));
            const barYAws = baseY - hAws;
            const barYVercel = baseY - hVercel;

            const isSelected = row.tier.tier_name === selectedTierName;
            const isHovered = row.tier.tier_name === hoveredTierName;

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
                <rect
                  x={groupLeft + 8}
                  y={padTop - 46}
                  width={Math.max(16, groupW - 16)}
                  height={plotH + 88}
                  rx={8}
                  className={
                    isSelected
                      ? 'svg-hover-band svg-hover-band-selected'
                      : isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                  }
                />

                {row.hasVercel && row.savingsPct > 0 && (
                  <g>
                    <rect
                      x={center - 39}
                      y={7}
                      width={78}
                      height={18}
                      rx={7}
                      className="svg-savings-pill-bg"
                    />
                    <text
                      x={center}
                      y={19.5}
                      textAnchor="middle"
                      className="svg-savings-pill-text tabular"
                    >
                      {`-${row.savingsPct.toFixed(0)}% AWS`}
                    </text>
                  </g>
                )}

                {/* AWS Direct Rounded Vertical Bar */}
                <rect
                  x={xAws}
                  y={barYAws}
                  width={barW}
                  height={hAws}
                  rx={4}
                  className="svg-bar-candidate"
                >
                  <title>{`${row.tier.tier_name} AWS Direct: ${formatUsd(row.awsUsd)}/mo`}</title>
                </rect>
                <text
                  x={cxAws}
                  y={Math.max(38, barYAws - 7)}
                  textAnchor="middle"
                  className="svg-bar-value-strong tabular"
                >
                  {formatShortUsd(row.awsUsd)}
                </text>

                {/* Vercel Pro + Neon Rounded Vertical Bar */}
                <rect
                  x={xVercel}
                  y={barYVercel}
                  width={barW}
                  height={hVercel}
                  rx={4}
                  className="svg-bar-baseline"
                >
                  <title>{`${row.tier.tier_name} Vercel Pro + Neon: ${formatUsd(row.vercelUsd)}/mo`}</title>
                </rect>
                <text
                  x={cxVercel}
                  y={Math.max(38, barYVercel - 7)}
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
