import { useState } from 'react';
import { formatDeltaUsd, formatNumber, formatUsd } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import { buildPortfolioGraphLineage, type GraphLineageContext } from '../../prLineage';
import type {
  FeatureAggregateRow,
  FeaturePortfolioAggregate,
  TierAggregateSummary,
} from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface PortfolioCostChartProps {
  features: FeatureAggregateRow[];
  tiers: TierAggregateSummary[];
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

function niceUsdUpperBound(rawMax: number): number {
  const safe = Math.max(10, rawMax * 1.18);
  const exp = Math.floor(Math.log10(safe));
  const mag = Math.pow(10, exp);
  const norm = safe / mag;
  const mult =
    norm <= 1.2
      ? 1.2
      : norm <= 2
        ? 2
        : norm <= 3
          ? 3
          : norm <= 5
            ? 5
            : norm <= 8
              ? 8
              : 10;
  return mult * mag;
}

function formatAxisUsd(val: number): string {
  if (val === 0) return '$0';
  if (val >= 1000) return `$${(val / 1000).toFixed(1)}k`;
  return `$${Math.round(val)}`;
}

function buildStandaloneCostLineage(
  features: FeatureAggregateRow[],
  tierCount: number,
  hovered: FeatureAggregateRow | null
): GraphLineageContext {
  const effectiveTiers = tierCount || 4;
  if (hovered) {
    const forkMs = hovered.fork_latency_ms ?? 11;
    return {
      pr: `${featureTag(hovered.index)} (${hovered.candidate_ref} ← ${hovered.baseline_ref})`,
      environment: `AWS Sizing (${effectiveTiers} tiers) · Sealed HTTP 599 Replay`,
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
    environment: `Hardware-Normalized Sandbox + ${effectiveTiers} AWS Traffic Tiers · Sealed HTTP 599`,
    fork: `${features.length} Tri-Fork CoW Suites (Base-A / Base-B / Candidate)`,
    database: `Isolated PostgreSQL CoW Clones + RDS Sizing (${formatNumber(totalReqs)} total replay reqs)`,
  };
}

export function PortfolioCostChart({
  features,
  tiers,
  aggregate,
  lineage,
  navigator,
  onSelectFeature,
}: PortfolioCostChartProps) {
  const [hoveredProfileId, setHoveredProfileId] = useState<string | null>(null);

  if (features.length === 0 && tiers.length === 0) {
    return null;
  }

  const ordered = [...features].sort((a, b) => a.index - b.index);
  const maxUsd = Math.max(
    10,
    ...ordered.flatMap((row) => [
      safeNum(row.prod_aws_monthly_usd),
      safeNum(row.prod_vercel_monthly_usd),
    ])
  );
  const scaleMax = niceUsdUpperBound(maxUsd);
  const ticks = [0, 0.25, 0.5, 0.75, 1].map((t) => scaleMax * t);

  const svgWidth = 860;
  const svgHeight = 272;
  const padLeft = 64;
  const padRight = 22;
  const padTop = 26;
  const padBottom = 46;
  const plotW = svgWidth - padLeft - padRight;
  const plotH = svgHeight - padTop - padBottom;
  const slotW = ordered.length > 0 ? plotW / ordered.length : plotW;
  const barGap = slotW >= 32 ? 3 : 2;
  const barW = Math.max(4, Math.min(22, Math.floor((slotW - 10 - barGap) / 2)));

  const yPos = (val: number) =>
    padTop + plotH - (Math.max(0, safeNum(val)) / scaleMax) * plotH;

  const hovered =
    ordered.find((row) => row.profile_id === hoveredProfileId) ?? null;
  const portfolioLineage =
    lineage ??
    (aggregate
      ? buildPortfolioGraphLineage(aggregate, hovered)
      : buildStandaloneCostLineage(ordered, tiers.length, hovered));

  return (
    <div
      className="panel-card portfolio-chart-card"
      data-testid="portfolio-cost-chart"
    >
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">PORTFOLIO CLOUD ECONOMICS</span>
          <h3 className="panel-card-title">
            {`Production AWS Direct vs. Vercel Pro + Neon (${ordered.length} Features)`}
          </h3>
          <p className="panel-card-subtitle">
            Exact monthly AWS Direct vs. Vercel + Neon comparison per feature and 4-tier portfolio cost summary
          </p>
        </div>
        <div className="chart-legend">
          <span className="legend-item">
            <span className="legend-swatch swatch-candidate" aria-hidden="true" />
            Prod AWS Direct ($/mo)
          </span>
          <span className="legend-item">
            <span className="legend-swatch swatch-baseline" aria-hidden="true" />
            Vercel Pro + Neon ($/mo)
          </span>
        </div>
      </div>

      <GraphContextStrip lineage={portfolioLineage} navigator={navigator} compact />

      {ordered.length > 0 && (
        <div className="svg-chart-wrap chart-interactive-host">
          <svg
            viewBox={`0 0 ${svgWidth} ${svgHeight}`}
            className="precision-svg"
            role="img"
            aria-label={`Grouped bar chart comparing monthly Production AWS Direct versus Vercel Pro plus Neon cost across ${ordered.length} features`}
            onMouseLeave={() => setHoveredProfileId(null)}
          >
            {ticks.map((tick, idx) => {
              const y = yPos(tick);
              return (
                <g key={`cost-tick-${idx}`}>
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

            {ordered.map((row, idx) => {
              const slotLeft = padLeft + idx * slotW;
              const center = slotLeft + slotW / 2;
              const xAws = center - barGap / 2 - barW;
              const xVercel = center + barGap / 2;

              const awsVal = safeNum(row.prod_aws_monthly_usd);
              const vercelVal = safeNum(row.prod_vercel_monthly_usd);
              const savingsVal = safeNum(row.prod_savings_usd);
              const savingsPct = safeNum(row.prod_savings_pct);

              const yAws = yPos(awsVal);
              const yVercel = yPos(vercelVal);
              const hAws = Math.max(2, padTop + plotH - yAws);
              const hVercel = Math.max(2, padTop + plotH - yVercel);
              const isHovered = hoveredProfileId === row.profile_id;
              const tag = featureTag(row.index);

              return (
                <g
                  key={row.profile_id}
                  className="svg-interactive-group"
                  role="button"
                  tabIndex={0}
                  data-testid={`cost-bar-${row.profile_id}`}
                  aria-label={`Inspect ${tag} ${row.feature_name}: AWS ${formatUsd(awsVal)}/mo vs Vercel ${formatUsd(vercelVal)}/mo, Save ${formatUsd(savingsVal)}/mo (${savingsPct.toFixed(1)}%)`}
                  onClick={() => onSelectFeature?.(row.profile_id)}
                  onMouseEnter={() => setHoveredProfileId(row.profile_id)}
                  onFocus={() => setHoveredProfileId(row.profile_id)}
                  onBlur={() =>
                    setHoveredProfileId((prev) =>
                      prev === row.profile_id ? null : prev
                    )
                  }
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      onSelectFeature?.(row.profile_id);
                    }
                  }}
                >
                  <rect
                    x={slotLeft + 2}
                    y={padTop - 8}
                    width={Math.max(4, slotW - 4)}
                    height={plotH + 34}
                    rx={6}
                    className={
                      isHovered
                        ? 'svg-hover-band svg-hover-band-active'
                        : 'svg-hover-band'
                    }
                  />

                  <rect
                    x={xAws}
                    y={yAws}
                    width={barW}
                    height={hAws}
                    rx={2.5}
                    className="svg-bar-candidate"
                  >
                    <title>{`${tag} ${row.feature_name} AWS Direct: ${formatUsd(awsVal)}/mo`}</title>
                  </rect>

                  <rect
                    x={xVercel}
                    y={yVercel}
                    width={barW}
                    height={hVercel}
                    rx={2.5}
                    className="svg-bar-baseline"
                  >
                    <title>{`${tag} ${row.feature_name} Vercel Pro + Neon: ${formatUsd(vercelVal)}/mo`}</title>
                  </rect>

                  <text
                    x={center}
                    y={padTop + plotH + 16}
                    textAnchor="middle"
                    className={
                      isHovered
                        ? 'svg-axis-label svg-axis-label-strong tabular'
                        : 'svg-axis-label tabular'
                    }
                  >
                    {tag}
                  </text>
                </g>
              );
            })}
          </svg>

          {hovered && (
            <div
              className="chart-tooltip-bar mono tabular"
              data-testid="portfolio-cost-tooltip"
            >
              <span className="chart-tooltip-title">
                {`${featureTag(hovered.index)} ${hovered.feature_name}`}
              </span>
              <span>
                Branch: <strong>{`${hovered.candidate_ref} ← ${hovered.baseline_ref}`}</strong>
              </span>
              <span>
                AWS: <strong>{`${formatUsd(safeNum(hovered.prod_aws_monthly_usd))}/mo`}</strong>
              </span>
              <span>
                Vercel + Neon:{' '}
                <strong>{`${formatUsd(safeNum(hovered.prod_vercel_monthly_usd))}/mo`}</strong>
              </span>
              <span className="delta-ok">
                {`Save ${formatUsd(safeNum(hovered.prod_savings_usd))}/mo (${safeNum(hovered.prod_savings_pct).toFixed(1)}%)`}
              </span>
              <span className="delta-ok">
                {`Annual: ${formatUsd(safeNum(hovered.prod_savings_usd) * 12)}/yr`}
              </span>
              <span
                className={
                  safeNum(hovered.prod_cost_delta_usd) > 0.005
                    ? 'delta-warn'
                    : 'delta-ok'
                }
              >
                {`Δ vs Base: ${formatDeltaUsd(safeNum(hovered.prod_cost_delta_usd))}`}
              </span>
            </div>
          )}
        </div>
      )}

      {tiers.length > 0 && (
        <div
          className="table-wrap table-wrap-flush portfolio-tier-table-wrap"
          data-testid="portfolio-tier-summary-table"
        >
          <div className="portfolio-subhead">
            <span className="eyebrow-tag">4-TIER PORTFOLIO AGGREGATE SAVINGS</span>
            <span className="muted-text mono">
              Exact mean, min..max, monthly &amp; annual AWS Direct savings vs. Vercel Pro + Neon
            </span>
          </div>
          <table>
            <thead>
              <tr>
                <th>Traffic Tier</th>
                <th>Target RPM</th>
                <th>Features</th>
                <th>Mean AWS / mo</th>
                <th>AWS Min..Max</th>
                <th>Mean Vercel / mo</th>
                <th>Mean Savings / mo</th>
                <th>Annual Savings</th>
                <th>Mean Proj. p99</th>
                <th>Headroom</th>
              </tr>
            </thead>
            <tbody>
              {tiers.map((tier) => (
                <tr key={tier.tier_name}>
                  <td className="strong">{tier.tier_name}</td>
                  <td className="mono tabular">{formatNumber(safeNum(tier.target_rpm))}</td>
                  <td className="mono tabular">{tier.feature_count}</td>
                  <td className="mono tabular strong">
                    {formatUsd(safeNum(tier.mean_aws_monthly_usd))}
                  </td>
                  <td className="mono tabular muted-text">
                    {`${formatUsd(safeNum(tier.min_aws_monthly_usd))} .. ${formatUsd(safeNum(tier.max_aws_monthly_usd))}`}
                  </td>
                  <td className="mono tabular">
                    {formatUsd(safeNum(tier.mean_vercel_monthly_usd))}
                  </td>
                  <td className="mono tabular delta-ok strong">
                    {`${formatUsd(safeNum(tier.mean_savings_usd))} (${safeNum(tier.mean_savings_pct).toFixed(1)}%)`}
                  </td>
                  <td className="mono tabular delta-ok">
                    {`${formatUsd(safeNum(tier.annual_savings_usd))}/yr`}
                  </td>
                  <td className="mono tabular">
                    {`${safeNum(tier.mean_projected_p99_ms).toFixed(2)}ms`}
                  </td>
                  <td className="mono tabular">
                    {`${safeNum(tier.mean_headroom_pct).toFixed(1)}%`}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
