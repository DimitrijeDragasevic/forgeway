import { useState } from 'react';
import { Badge, formatNumber, formatUsd } from '../formatters';
import type {
  AwsEdgeTelemetry,
  AwsEmulatorServiceStatus,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
} from '../types';
import { AwsEdgeTelemetryCard } from './FeatureProfileView';

interface AwsCloudViewProps {
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  latestProfile?: FeatureComparisonProfile | null;
  onOpenFeatureLab?: (profileId: string) => void;
}

interface CanonicalServiceDef {
  id: string;
  label: string;
  aliases: string[];
  role: string;
}

const CANONICAL_EMULATOR_SERVICES: CanonicalServiceDef[] = [
  { id: 's3', label: 'S3', aliases: ['s3', 'object-storage'], role: 'Object buckets & static assets' },
  { id: 'sqs', label: 'SQS', aliases: ['sqs', 'queues'], role: 'Async job queues & DLQs' },
  { id: 'dynamodb', label: 'DynamoDB', aliases: ['dynamodb', 'ddb'], role: 'Key-value tables & GSIs' },
  { id: 'sts', label: 'STS', aliases: ['sts'], role: 'Short-lived OIDC / IAM credentials' },
  { id: 'kms', label: 'KMS', aliases: ['kms'], role: 'Envelope encryption keys' },
  {
    id: 'secretsmanager',
    label: 'Secrets Manager',
    aliases: ['secretsmanager', 'secrets-manager', 'secrets_manager', 'secrets manager'],
    role: 'Rotated DB & API secrets',
  },
  { id: 'ssm', label: 'SSM', aliases: ['ssm', 'parameter-store'], role: 'Hierarchical parameter store' },
  { id: 'iam', label: 'IAM', aliases: ['iam'], role: 'Roles, policies & least-privilege eval' },
  {
    id: 'eventbridge',
    label: 'EventBridge',
    aliases: ['eventbridge', 'events', 'event-bridge'],
    role: 'Event buses & routing rules',
  },
];

function normalizeServiceKey(name: string): string {
  return name.toLowerCase().replace(/[^a-z0-9]/g, '');
}

function mergeEmulatorServices(
  reported: AwsEmulatorServiceStatus[] | undefined
): Array<CanonicalServiceDef & { resources: number; requests: number; detail: string; active: boolean }> {
  const map = new Map<string, AwsEmulatorServiceStatus>();
  for (const svc of reported ?? []) {
    map.set(normalizeServiceKey(svc.service), svc);
  }
  return CANONICAL_EMULATOR_SERVICES.map((def) => {
    let matched: AwsEmulatorServiceStatus | undefined;
    for (const alias of def.aliases) {
      const hit = map.get(normalizeServiceKey(alias));
      if (hit) {
        matched = hit;
        break;
      }
    }
    return {
      ...def,
      resources: matched?.resources ?? 0,
      requests: matched?.requests ?? 0,
      detail: matched?.detail || def.role,
      active: Boolean(matched && (matched.resources > 0 || matched.requests > 0)),
    };
  });
}

function isSafeHttpsUrl(raw: string | null | undefined): boolean {
  if (!raw) return false;
  try {
    return new URL(raw).protocol === 'https:';
  } catch {
    return false;
  }
}

export function AwsCloudView({
  awsLive,
  awsEmulator,
  latestProfile,
  onOpenFeatureLab,
}: AwsCloudViewProps) {
  const [hoveredSvcId, setHoveredSvcId] = useState<string | null>(null);

  const isCloudEdge = (e?: AwsEdgeTelemetry | null): boolean =>
    Boolean(
      e &&
        (e.cloudfront_detected ||
          e.http3_advertised ||
          (e.edge_pops?.length ?? 0) > 0 ||
          Boolean(e.runtime_region) ||
          /aws|lambda|cloudfront/i.test(e.runtime_platform ?? ''))
    );

  const edgeCandidates = [
    awsLive?.edge_telemetry ?? null,
    latestProfile?.baseline_workload.aws_edge_metrics ?? null,
    latestProfile?.candidate_workload.aws_edge_metrics ?? null,
  ];
  const edgeTelemetry =
    edgeCandidates.find((e) => isCloudEdge(e)) ??
    edgeCandidates.find((e) => Boolean(e)) ??
    null;

  const prodTier =
    latestProfile?.recommendations.find((r) =>
      r.tier_name.toLowerCase().includes('production')
    ) ??
    latestProfile?.recommendations[0] ??
    null;

  const prodVercelUsd = prodTier?.vercel_equivalent_monthly_usd ?? null;
  const prodSavingsUsd =
    prodTier && prodVercelUsd && prodVercelUsd > 0
      ? prodTier.aws_savings_vs_vercel_usd ?? Math.max(0, prodVercelUsd - prodTier.monthly_total_usd)
      : null;
  const prodSavingsPct =
    prodTier && prodVercelUsd && prodVercelUsd > 0
      ? prodTier.aws_savings_vs_vercel_pct ?? ((prodSavingsUsd ?? 0) / prodVercelUsd) * 100
      : null;

  const mergedServices = mergeEmulatorServices(awsEmulator?.services);
  const maxRequests = Math.max(1, ...mergedServices.map((s) => s.requests));
  const maxResources = Math.max(1, ...mergedServices.map((s) => s.resources));

  const svgWidth = 760;
  const rowH = 34;
  const padLeft = 136;
  const padRight = 132;
  const padTop = 12;
  const padBottom = 16;
  const plotW = svgWidth - padLeft - padRight;
  const svgHeight = padTop + mergedServices.length * rowH + padBottom;

  const hoveredSvc = mergedServices.find((s) => s.id === hoveredSvcId) ?? null;

  return (
    <section aria-label="AWS Cloud and Edge" className="aws-cloud-view">
      {/* 1. Live AWS Production Stack Card */}
      <div className="panel-card aws-live-card" data-testid="aws-live-stack-card">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">LIVE AWS PRODUCTION STACK</span>
            <h2 className="panel-card-title">
              {awsLive
                ? `${awsLive.architecture} — ${awsLive.region}`
                : 'AWS Serverless & Edge Production Topology'}
            </h2>
            <p className="panel-card-subtitle">
              Live CloudFront distribution, ARM64 Lambda compute, S3 assets, ECR registry, CloudFormation stack, and ACM TLS
            </p>
          </div>
          <div className="meta-pills">
            {awsLive ? (
              <>
                <Badge label={`REGION: ${awsLive.region}`} tone="info" />
                {awsLive.account_id && (
                  <Badge label={`ACCOUNT: ${awsLive.account_id}`} tone="neutral" />
                )}
                {awsLive.live_url && isSafeHttpsUrl(awsLive.live_url) && (
                  <a
                    href={awsLive.live_url}
                    target="_blank"
                    rel="noopener noreferrer"
                    className="btn-accent aws-live-link"
                  >
                    Open Live URL ↗
                  </a>
                )}
              </>
            ) : (
              <Badge label="Awaiting AWS Live Discovery" tone="neutral" />
            )}
          </div>
        </div>

        {!awsLive ? (
          <div className="inline-callout">
            No live AWS deployment metadata attached to this snapshot yet. Deploy with{' '}
            <code className="mono">makefast deploy --cloud aws --region eu-central-1</code> or attach a live stack profile.
          </div>
        ) : (
          <div className="aws-stack-grid">
            <div className="tier-spec-cell">
              <span className="tier-spec-label">Account &amp; Region</span>
              <span className="tier-spec-value mono">{awsLive.account_id ?? '—'}</span>
              <span className="tier-spec-meta mono">{awsLive.region}</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">Architecture</span>
              <span className="tier-spec-value">{awsLive.architecture}</span>
              <span className="tier-spec-meta mono">{awsLive.live_url ?? 'Internal endpoint'}</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">CloudFront Distribution</span>
              <span className="tier-spec-value mono">
                {awsLive.cloudfront_distribution_id ?? '—'}
              </span>
              <span className="tier-spec-meta mono">{awsLive.cloudfront_domain ?? '—'}</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">Lambda Function</span>
              <span className="tier-spec-value mono">
                {awsLive.lambda_function_name ?? '—'}
              </span>
              <span className="tier-spec-meta mono">ARM64 Graviton runtime</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">S3 Assets Bucket</span>
              <span className="tier-spec-value mono">{awsLive.s3_assets_bucket ?? '—'}</span>
              <span className="tier-spec-meta mono">Origin Access Control (OAC)</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">ECR Repository</span>
              <span className="tier-spec-value mono">{awsLive.ecr_repository ?? '—'}</span>
              <span className="tier-spec-meta mono">Immutable OCI digest</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">CloudFormation Stack</span>
              <span className="tier-spec-value mono">
                {awsLive.cloudformation_stack ?? '—'}
              </span>
              <span className="tier-spec-meta mono">Drift-audited IaC</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">ACM Wildcard SSL</span>
              <span className="tier-spec-value mono aws-arn-truncate" title={awsLive.acm_certificate_arn ?? ''}>
                {awsLive.acm_certificate_arn ?? '—'}
              </span>
              <span className="tier-spec-meta mono">TLS 1.3 + HTTP/3</span>
            </div>
          </div>
        )}

        {prodTier && (
          <div className="aws-prod-savings-banner" data-testid="aws-prod-savings-card">
            <div className="aws-prod-savings-left">
              <span className="eyebrow-tag">PRODUCTION AWS VS. VERCEL SAVINGS</span>
              <div className="aws-vs-vercel-figures mono tabular">
                <span className="aws-direct-price">
                  {`AWS Direct ${formatUsd(prodTier.monthly_total_usd)}/mo`}
                </span>
                {prodVercelUsd != null && prodVercelUsd > 0 && (
                  <>
                    <span className="aws-vs-sep" aria-hidden="true">vs.</span>
                    <span className="vercel-equiv-price">
                      {`Vercel + Neon ${formatUsd(prodVercelUsd)}/mo`}
                    </span>
                  </>
                )}
              </div>
              <div className="hw-secondary mono">
                {`${prodTier.tier_name}: ${prodTier.compute_instance} ×${prodTier.replicas} + ${prodTier.database_instance}`}
              </div>
            </div>
            <div className="meta-pills">
              {prodSavingsUsd != null && prodSavingsPct != null && prodSavingsUsd > 0 && (
                <span className="vercel-savings-pill mono tabular">
                  {`Save ${formatUsd(prodSavingsUsd)}/mo (${prodSavingsPct.toFixed(0)}%)`}
                </span>
              )}
              {latestProfile && onOpenFeatureLab && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => onOpenFeatureLab(latestProfile.profile_id)}
                >
                  Open Cost Studio
                </button>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Live CloudFront Edge Telemetry Card (when available) */}
      {edgeTelemetry && <AwsEdgeTelemetryCard edge={edgeTelemetry} sourceLabel={awsLive?.region} />}

      {/* 2. 9-Service Local AWS Emulator Live Matrix & SVG Activity Chart */}
      <div className="panel-card" data-testid="aws-emulator-panel">
        <div className="panel-card-header">
          <div>
            <span className="eyebrow-tag">LOCAL AWS EMULATOR • 9 CORE SERVICES</span>
            <h3 className="panel-card-title">Zero-Cloud-Spend Local AWS Sandbox Matrix</h3>
            <p className="panel-card-subtitle">
              In-process deterministic AWS emulator with Copy-on-Write snapshots across S3, SQS, DynamoDB, STS, KMS, Secrets Manager, SSM, IAM, and EventBridge
            </p>
          </div>
          <div className="meta-pills">
            <Badge
              label={awsEmulator?.running ? 'EMULATOR RUNNING' : 'EMULATOR STOPPED'}
              tone={awsEmulator?.running ? 'ok' : 'warn'}
            />
            {awsEmulator && (
              <>
                <Badge label={awsEmulator.region} tone="info" />
                <Badge label={`${formatNumber(awsEmulator.snapshot_count)} CoW snapshots`} tone="neutral" />
              </>
            )}
          </div>
        </div>

        <div className="kpi-grid">
          <div className="card">
            <div className="kpi-label">Emulator Endpoint</div>
            <div className="kv-val mono">{awsEmulator?.endpoint ?? 'Not started'}</div>
          </div>
          <div className="card">
            <div className="kpi-label">Total Emulated Requests</div>
            <div className="kpi-value tabular">
              {formatNumber(awsEmulator?.total_requests ?? 0)}
            </div>
          </div>
          <div className="card">
            <div className="kpi-label">Emulator Errors</div>
            <div
              className={`kpi-value tabular ${(awsEmulator?.total_errors ?? 0) > 0 ? 'kpi-danger' : ''}`}
            >
              {formatNumber(awsEmulator?.total_errors ?? 0)}
            </div>
          </div>
          <div className="card">
            <div className="kpi-label">CoW Snapshots</div>
            <div className="kpi-value tabular">
              {formatNumber(awsEmulator?.snapshot_count ?? 0)}
            </div>
          </div>
        </div>

        {/* Horizontal SVG Activity Chart across all 9 services */}
        <div className="svg-chart-wrap chart-interactive-host" data-testid="aws-emulator-activity-chart">
          <div className="endpoint-delta-chart-head">
            <span className="eyebrow-tag">REQUESTS &amp; RESOURCES PER EMULATED SERVICE</span>
            <div className="chart-legend">
              <span className="legend-item">
                <span className="legend-swatch swatch-candidate" aria-hidden="true" />
                Requests
              </span>
              <span className="legend-item">
                <span className="legend-swatch swatch-emerald" aria-hidden="true" />
                Resources
              </span>
            </div>
          </div>

          <svg
            viewBox={`0 0 ${svgWidth} ${svgHeight}`}
            className="precision-svg"
            role="img"
            aria-label="Local AWS emulator requests and provisioned resources across 9 services"
            onMouseLeave={() => setHoveredSvcId(null)}
          >
            {mergedServices.map((svc, idx) => {
              const rowTop = padTop + idx * rowH;
              const reqW = svc.requests > 0 ? Math.max(4, (svc.requests / maxRequests) * plotW) : 2;
              const resW = svc.resources > 0 ? Math.max(4, (svc.resources / maxResources) * plotW) : 2;
              const isHovered = hoveredSvcId === svc.id;

              return (
                <g
                  key={svc.id}
                  className="svg-interactive-group"
                  tabIndex={0}
                  role="button"
                  aria-label={`${svc.label}: ${svc.requests} requests, ${svc.resources} resources`}
                  onMouseEnter={() => setHoveredSvcId(svc.id)}
                  onFocus={() => setHoveredSvcId(svc.id)}
                  onBlur={() => setHoveredSvcId((prev) => (prev === svc.id ? null : prev))}
                >
                  <rect
                    x={2}
                    y={rowTop + 1}
                    width={svgWidth - 4}
                    height={rowH - 2}
                    rx={6}
                    className={isHovered ? 'svg-hover-band svg-hover-band-active' : 'svg-hover-band'}
                  />
                  <text
                    x={padLeft - 10}
                    y={rowTop + rowH / 2 + 4}
                    textAnchor="end"
                    className="svg-route-label"
                  >
                    {svc.label}
                  </text>
                  <rect x={padLeft} y={rowTop + 6} width={plotW} height={9} rx={3} className="svg-track-bg" />
                  <rect x={padLeft} y={rowTop + 6} width={reqW} height={9} rx={3} className="svg-bar-candidate">
                    <title>{`${svc.label} Requests: ${svc.requests}`}</title>
                  </rect>
                  <rect x={padLeft} y={rowTop + 18} width={plotW} height={9} rx={3} className="svg-track-bg" />
                  <rect x={padLeft} y={rowTop + 18} width={resW} height={9} rx={3} className="svg-bar-ok">
                    <title>{`${svc.label} Resources: ${svc.resources}`}</title>
                  </rect>
                  <text
                    x={svgWidth - 8}
                    y={rowTop + rowH / 2 + 4}
                    textAnchor="end"
                    className="svg-axis-label tabular"
                  >
                    {`${formatNumber(svc.requests)} req • ${formatNumber(svc.resources)} res`}
                  </text>
                </g>
              );
            })}
          </svg>

          {hoveredSvc && (
            <div className="chart-tooltip-bar mono tabular" data-testid="aws-emulator-tooltip">
              <span className="chart-tooltip-title">{hoveredSvc.label}</span>
              <span>
                Requests: <strong>{formatNumber(hoveredSvc.requests)}</strong>
              </span>
              <span>
                Resources: <strong>{formatNumber(hoveredSvc.resources)}</strong>
              </span>
              <span className="muted-text">{hoveredSvc.detail}</span>
            </div>
          )}
        </div>

        {/* 9-Service Card Grid */}
        <div className="emulator-service-grid" data-testid="aws-emulator-service-grid">
          {mergedServices.map((svc) => (
            <div
              key={svc.id}
              className={`emulator-service-card ${svc.active ? 'emulator-service-active' : ''}`}
            >
              <div className="emulator-service-head">
                <span className="strong">{svc.label}</span>
                <Badge
                  label={svc.active ? 'ACTIVE' : 'IDLE'}
                  tone={svc.active ? 'ok' : 'neutral'}
                />
              </div>
              <div className="emulator-service-stats mono tabular">
                <span>{`${formatNumber(svc.resources)} resources`}</span>
                <span>•</span>
                <span>{`${formatNumber(svc.requests)} reqs`}</span>
              </div>
              <div className="emulator-service-detail">{svc.detail}</div>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}
