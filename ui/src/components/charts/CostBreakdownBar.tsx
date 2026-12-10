import { useId } from 'react';
import { formatUsd } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import type { GraphLineageContext } from '../../prLineage';
import type { TrafficTierRecommendation } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';

interface CostBreakdownBarProps {
  tier: TrafficTierRecommendation;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

export function CostBreakdownBar({ tier, lineage, navigator }: CostBreakdownBarProps) {
  const uniqueClipId = useId();
  const clipId = `cost-clip-${uniqueClipId.replace(/[^a-zA-Z0-9_-]/g, '')}`;

  const segments = [
    { key: 'compute', label: 'Compute', value: tier.monthly_compute_usd, cls: 'cost-seg-compute' },
    { key: 'database', label: 'Database', value: tier.monthly_database_usd, cls: 'cost-seg-db' },
    { key: 'ci', label: 'CI Runner', value: tier.monthly_ci_usd, cls: 'cost-seg-ci' },
    {
      key: 'storage',
      label: 'Storage & Egress',
      value: tier.monthly_storage_egress_usd,
      cls: 'cost-seg-storage',
    },
  ];

  const sum = Math.max(
    0.01,
    segments.reduce((acc, s) => acc + Math.max(0, s.value), 0)
  );
  const svgW = 480;
  const svgH = 26;
  let cursor = 0;

  return (
    <div className="cost-breakdown-wrap" data-testid="cost-breakdown-bar">
      <div className="cost-breakdown-head">
        <span className="cost-breakdown-title">Monthly AWS Cost Composition</span>
        <span className="cost-breakdown-total mono tabular">
          {formatUsd(tier.monthly_total_usd)} / mo
        </span>
      </div>

      {lineage ? (
        <GraphContextStrip lineage={lineage} navigator={navigator} compact />
      ) : (
        <div
          className="graph-context-strip graph-context-strip-compact"
          style={{ gridTemplateColumns: 'repeat(2, minmax(0, 1fr))' }}
          aria-label="Tier Environment and Database Context"
        >
          <div className="graph-ctx-cell">
            <span className="graph-ctx-tag graph-ctx-tag-env mono">ENV</span>
            <span className="graph-ctx-val mono tabular">
              {`${tier.compute_instance} ×${tier.replicas}`}
            </span>
          </div>
          <div className="graph-ctx-cell">
            <span className="graph-ctx-tag graph-ctx-tag-db mono">DB</span>
            <span className="graph-ctx-val mono tabular">
              {`RDS ${tier.database_instance}`}
            </span>
          </div>
        </div>
      )}

      <svg
        viewBox={`0 0 ${svgW} ${svgH}`}
        className="cost-stack-svg"
        role="img"
        aria-label={`Monthly AWS cost breakdown totaling ${formatUsd(tier.monthly_total_usd)}`}
      >
        <clipPath id={clipId}>
          <rect x="0" y="3" width={svgW} height="20" rx="6" />
        </clipPath>
        <g clipPath={`url(#${clipId})`}>
          {segments.map((seg) => {
            const width = (Math.max(0, seg.value) / sum) * svgW;
            const x = cursor;
            cursor += width;
            return (
              <rect
                key={seg.key}
                x={x}
                y={3}
                width={Math.max(0, width)}
                height={20}
                className={seg.cls}
              >
                <title>{`${seg.label}: ${formatUsd(seg.value)} (${((seg.value / sum) * 100).toFixed(1)}%)`}</title>
              </rect>
            );
          })}
        </g>
      </svg>

      <div className="cost-legend-grid">
        {segments.map((seg) => {
          const share = (Math.max(0, seg.value) / sum) * 100;
          return (
            <div key={seg.key} className="cost-legend-item">
              <span className={`legend-swatch ${seg.cls}`} aria-hidden="true" />
              <span className="cost-legend-name">{seg.label}</span>
              <span className="cost-legend-val mono tabular">{formatUsd(seg.value)}</span>
              <span className="cost-legend-pct mono tabular">{share.toFixed(0)}%</span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

interface HeadroomGaugeProps {
  headroomPct: number;
}

export function HeadroomGauge({ headroomPct }: HeadroomGaugeProps) {
  const clamped = Math.max(0, Math.min(100, headroomPct));
  const radius = 34;
  const circumference = 2 * Math.PI * radius;
  const dashOffset = circumference * (1 - clamped / 100);
  const strokeClass =
    clamped >= 35 ? 'gauge-ok' : clamped >= 20 ? 'gauge-warn' : 'gauge-err';

  return (
    <div
      className="headroom-gauge"
      role="meter"
      aria-valuenow={Math.round(clamped)}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-label={`Capacity headroom ${clamped.toFixed(0)} percent`}
    >
      <svg viewBox="0 0 88 88" className="gauge-svg" role="img" aria-hidden="true">
        <circle cx="44" cy="44" r={radius} className="gauge-track" />
        <circle
          cx="44"
          cy="44"
          r={radius}
          className={`gauge-arc ${strokeClass}`}
          strokeDasharray={circumference}
          strokeDashoffset={dashOffset}
          transform="rotate(-90 44 44)"
        />
        <text x="44" y="42" textAnchor="middle" className="gauge-value tabular">
          {clamped.toFixed(0)}%
        </text>
        <text x="44" y="56" textAnchor="middle" className="gauge-caption">
          headroom
        </text>
      </svg>
    </div>
  );
}
