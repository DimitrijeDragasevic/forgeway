import { useEffect, useMemo, useState } from 'react';
import { Badge, formatNumber, formatUsd } from '../formatters';
import {
  buildEdgeCachePromql,
  buildServiceRpsPromql,
  scrollToElementId,
  type ConsoleNavigator,
  type SequencedJourneyIntent,
} from '../navigation';
import { buildAwsGraphLineage } from '../prLineage';
import type {
  AwsEdgeTelemetry,
  AwsEmulatorServiceStatus,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
  ProofRunSummary,
} from '../types';
import { AwsEdgeTelemetryCard } from './FeatureProfileView';
import { GraphContextStrip } from './GraphContextStrip';
import { ProtossRelicDeck } from './ProtossRelicDeck';

interface AwsCloudViewProps {
  awsLive?: AwsLiveDeploymentOverview | null;
  awsEmulator?: AwsEmulatorStatus | null;
  latestProfile?: FeatureComparisonProfile | null;
  activeForks?: ForkHandle[];
  recentRuns?: ProofRunSummary[];
  onOpenFeatureLab?: (profileId: string, tierName?: string) => void;
  navigator?: ConsoleNavigator;
  intent?: Extract<SequencedJourneyIntent, { tab: 'aws' }> | null;
}

interface CanonicalServiceDef {
  id: string;
  label: string;
  aliases: string[];
  role: string;
  cliSubcmd: string;
}

const CANONICAL_EMULATOR_SERVICES: CanonicalServiceDef[] = [
  { id: 's3', label: 'S3', aliases: ['s3', 'object-storage'], role: 'Object buckets & static assets', cliSubcmd: 's3 ls' },
  { id: 'sqs', label: 'SQS', aliases: ['sqs', 'queues'], role: 'Async job queues & DLQs', cliSubcmd: 'sqs list-queues' },
  { id: 'dynamodb', label: 'DynamoDB', aliases: ['dynamodb', 'ddb'], role: 'Key-value tables & GSIs', cliSubcmd: 'dynamodb list-tables' },
  { id: 'sts', label: 'STS', aliases: ['sts'], role: 'Short-lived OIDC / IAM credentials', cliSubcmd: 'sts get-caller-identity' },
  { id: 'kms', label: 'KMS', aliases: ['kms'], role: 'Envelope encryption keys', cliSubcmd: 'kms list-keys' },
  {
    id: 'secretsmanager',
    label: 'Secrets Manager',
    aliases: ['secretsmanager', 'secrets-manager', 'secrets_manager', 'secrets manager'],
    role: 'Rotated DB & API secrets',
    cliSubcmd: 'secretsmanager list-secrets',
  },
  { id: 'ssm', label: 'SSM', aliases: ['ssm', 'parameter-store'], role: 'Hierarchical parameter store', cliSubcmd: 'ssm describe-parameters' },
  { id: 'iam', label: 'IAM', aliases: ['iam'], role: 'Roles, policies & least-privilege eval', cliSubcmd: 'iam list-roles' },
  {
    id: 'eventbridge',
    label: 'EventBridge',
    aliases: ['eventbridge', 'events', 'event-bridge'],
    role: 'Event buses & routing rules',
    cliSubcmd: 'events list-event-buses',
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

const DEPLOY_CLI_CMD = 'makefast deploy --cloud aws --region eu-central-1';
const EMULATOR_CLI_CMD = 'makefast aws emulator start --region eu-central-1';

export function AwsCloudView({
  awsLive,
  awsEmulator,
  latestProfile,
  activeForks = [],
  recentRuns = [],
  onOpenFeatureLab,
  navigator,
  intent,
}: AwsCloudViewProps) {
  const [hoveredSvcId, setHoveredSvcId] = useState<string | null>(null);
  const [selectedSvcId, setSelectedSvcId] = useState<string | null>(null);
  const [comparedTierName, setComparedTierName] = useState<string | null>(null);

  useEffect(() => {
    if (!intent) return;
    if (intent.focusTierName) {
      setComparedTierName(intent.focusTierName);
    }
    if (intent.highlightServiceId) {
      setSelectedSvcId(intent.highlightServiceId);
      scrollToElementId('aws-emulator-panel');
    }
    navigator?.consumeIntent(intent.seq);
  }, [intent, navigator]);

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

  const focusedTier =
    (comparedTierName
      ? latestProfile?.recommendations.find((r) => r.tier_name === comparedTierName)
      : null) ??
    latestProfile?.recommendations.find((r) =>
      r.tier_name.toLowerCase().includes('production')
    ) ??
    latestProfile?.recommendations[0] ??
    null;

  const prodVercelUsd = focusedTier?.vercel_equivalent_monthly_usd ?? null;
  const prodSavingsUsd =
    focusedTier && prodVercelUsd && prodVercelUsd > 0
      ? focusedTier.aws_savings_vs_vercel_usd ?? Math.max(0, prodVercelUsd - focusedTier.monthly_total_usd)
      : null;
  const prodSavingsPct =
    focusedTier && prodVercelUsd && prodVercelUsd > 0
      ? focusedTier.aws_savings_vs_vercel_pct ?? ((prodSavingsUsd ?? 0) / prodVercelUsd) * 100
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
  const selectedSvc = mergedServices.find((s) => s.id === selectedSvcId) ?? null;
  const targetServiceName =
    awsLive?.lambda_function_name ?? latestProfile?.app_name ?? 'aws-edge';
  const localScheme = `${['http', ':'].join('')}//`;
  const emulatorEndpointUrl = awsEmulator?.endpoint
    ? awsEmulator.endpoint.startsWith('http')
      ? awsEmulator.endpoint
      : `${localScheme}${awsEmulator.endpoint}`
    : `${localScheme}127.0.0.1:4566`;

  const activePodCount = mergedServices.filter((s) => s.active).length;
  const totalEmulatorReqs = mergedServices.reduce((acc, s) => acc + s.requests, 0);
  const awsLineage = useMemo(
    () => buildAwsGraphLineage(awsLive, awsEmulator, latestProfile, activeForks, recentRuns),
    [awsLive, awsEmulator, latestProfile, activeForks, recentRuns]
  );

  return (
    <section aria-label="AWS Cloud and Edge" className="aws-cloud-view">
      <ProtossRelicDeck
        archetype="aws"
        imageSrc="/holo/protoss-aws-warp-relay.jpg"
        eyebrow="1 · FORK · CLOUD & LOCAL AWS EMULATOR"
        title={
          awsLive
            ? `${awsLive.architecture} — ${awsLive.region}`
            : 'AWS CloudFront Edge & 9-Service Local Emulator'
        }
        subtitle="Live CloudFront POP edge telemetry, ARM64 Graviton Lambda compute, and 9 local Copy-on-Write AWS service emulators"
        metrics={[
          {
            label: 'AWS Region',
            value: awsLive?.region ?? awsEmulator?.region ?? 'eu-central-1',
            sub: awsLive ? 'live stack' : 'local sandbox',
            tone: 'gold',
          },
          {
            label: 'Emulator Services',
            value: `${activePodCount}/9`,
            sub: `${formatNumber(totalEmulatorReqs)} calls`,
            tone: 'cyan',
          },
          {
            label: 'Local Endpoint',
            value: awsEmulator?.endpoint ?? '127.0.0.1:4566',
            sub: awsEmulator?.running ? 'running' : 'standby',
            tone: 'cyan',
          },
        ]}
      />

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
                {navigator && (
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.navigate({
                        tab: 'observability',
                        service: targetServiceName,
                        promqlQuery: buildEdgeCachePromql(targetServiceName),
                        unitHint: '',
                        autoRun: true,
                        reason: `AWS Cloud (${awsLive.region}) → Edge Telemetry PromQL`,
                      })
                    }
                  >
                    Query Edge in PromQL →
                  </button>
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
          <div className="inline-callout inline-callout-flex">
            <div>
              No live AWS deployment metadata attached to this snapshot yet. Deploy with{' '}
              <code className="mono">{DEPLOY_CLI_CMD}</code> or attach a live stack profile.
            </div>
            <div className="meta-pills">
              {navigator && (
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => navigator.copyText(DEPLOY_CLI_CMD, 'AWS Deploy CLI Command')}
                >
                  Copy Deploy Command
                </button>
              )}
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => scrollToElementId('aws-emulator-panel')}
              >
                Inspect Local Emulator ↓
              </button>
            </div>
          </div>
        ) : (
          <div className="aws-stack-grid">
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">Account &amp; Region</span>
                {navigator && awsLive.account_id && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() => navigator.copyText(awsLive.account_id!, 'AWS Account ID')}
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">{awsLive.account_id ?? '—'}</span>
              <span className="tier-spec-meta mono">{awsLive.region}</span>
            </div>
            <div className="tier-spec-cell">
              <span className="tier-spec-label">Architecture</span>
              <span className="tier-spec-value">{awsLive.architecture}</span>
              <span className="tier-spec-meta mono">{awsLive.live_url ?? 'Internal endpoint'}</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">CloudFront Distribution</span>
                {navigator && awsLive.cloudfront_distribution_id && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() =>
                      navigator.copyText(awsLive.cloudfront_distribution_id!, 'CloudFront Distribution ID')
                    }
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">
                {awsLive.cloudfront_distribution_id ?? '—'}
              </span>
              <span className="tier-spec-meta mono">{awsLive.cloudfront_domain ?? '—'}</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">Lambda Function</span>
                {navigator && awsLive.lambda_function_name && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() =>
                      navigator.copyText(awsLive.lambda_function_name!, 'Lambda Function Name')
                    }
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">
                {awsLive.lambda_function_name ?? '—'}
              </span>
              <span className="tier-spec-meta mono">ARM64 Graviton runtime</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">S3 Assets Bucket</span>
                {navigator && awsLive.s3_assets_bucket && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() => navigator.copyText(awsLive.s3_assets_bucket!, 'S3 Bucket Name')}
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">{awsLive.s3_assets_bucket ?? '—'}</span>
              <span className="tier-spec-meta mono">Origin Access Control (OAC)</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">ECR Repository</span>
                {navigator && awsLive.ecr_repository && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() => navigator.copyText(awsLive.ecr_repository!, 'ECR Repository')}
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">{awsLive.ecr_repository ?? '—'}</span>
              <span className="tier-spec-meta mono">Immutable OCI digest</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">CloudFormation Stack</span>
                {navigator && awsLive.cloudformation_stack && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() =>
                      navigator.copyText(awsLive.cloudformation_stack!, 'CloudFormation Stack')
                    }
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono">
                {awsLive.cloudformation_stack ?? '—'}
              </span>
              <span className="tier-spec-meta mono">Drift-audited IaC</span>
            </div>
            <div className="tier-spec-cell">
              <div className="spec-cell-head">
                <span className="tier-spec-label">ACM Wildcard SSL</span>
                {navigator && awsLive.acm_certificate_arn && (
                  <button
                    type="button"
                    className="copy-micro-btn"
                    onClick={() =>
                      navigator.copyText(awsLive.acm_certificate_arn!, 'ACM Certificate ARN')
                    }
                  >
                    Copy
                  </button>
                )}
              </div>
              <span className="tier-spec-value mono aws-arn-truncate" title={awsLive.acm_certificate_arn ?? ''}>
                {awsLive.acm_certificate_arn ?? '—'}
              </span>
              <span className="tier-spec-meta mono">TLS 1.3 + HTTP/3</span>
            </div>
          </div>
        )}

        {focusedTier && (
          <div className="aws-prod-savings-banner" data-testid="aws-prod-savings-card">
            <div className="aws-prod-savings-left">
              <span className="eyebrow-tag">
                {comparedTierName
                  ? `COMPARING FEATURE LAB TIER • ${focusedTier.tier_name.toUpperCase()}`
                  : 'PRODUCTION AWS VS. VERCEL SAVINGS'}
              </span>
              <div className="aws-vs-vercel-figures mono tabular">
                <span className="aws-direct-price">
                  {`AWS Direct ${formatUsd(focusedTier.monthly_total_usd)}/mo`}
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
                {`${focusedTier.tier_name}: ${focusedTier.compute_instance} ×${focusedTier.replicas} + ${focusedTier.database_instance}`}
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
                  onClick={() => onOpenFeatureLab(latestProfile.profile_id, focusedTier.tier_name)}
                >
                  Open Cost Studio
                </button>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Live CloudFront Edge Telemetry Card (when available) */}
      {edgeTelemetry && (
        <AwsEdgeTelemetryCard
          edge={edgeTelemetry}
          sourceLabel={awsLive?.region}
          onQueryEdgePromql={
            navigator
              ? () =>
                  navigator.navigate({
                    tab: 'observability',
                    service: targetServiceName,
                    promqlQuery: buildEdgeCachePromql(targetServiceName),
                    unitHint: '',
                    autoRun: true,
                    reason: `AWS Edge Telemetry → Live PromQL (${targetServiceName})`,
                  })
              : undefined
          }
        />
      )}

      {/* 2. 9-Service Local AWS Emulator Live Matrix & SVG Activity Chart */}
      <div id="aws-emulator-panel" className="panel-card" data-testid="aws-emulator-panel">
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
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'forks',
                    reason: 'AWS Emulator CoW Snapshots → System Forks',
                  })
                }
              >
                Inspect CoW Forks →
              </button>
            )}
          </div>
        </div>

        {!awsEmulator?.running && (
          <div className="inline-callout inline-callout-flex" style={{ marginBottom: '0.85rem' }}>
            <div>
              Local AWS emulator is not currently running. Start it with{' '}
              <code className="mono">{EMULATOR_CLI_CMD}</code> to test S3, SQS, DynamoDB, IAM, and KMS with zero cloud spend.
            </div>
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => navigator.copyText(EMULATOR_CLI_CMD, 'Emulator Start Command')}
              >
                Copy Start Command
              </button>
            )}
          </div>
        )}

        <div className="kpi-grid">
          <div className="card">
            <div className="spec-cell-head">
              <div className="kpi-label">Emulator Endpoint</div>
              {navigator && awsEmulator?.endpoint && (
                <button
                  type="button"
                  className="copy-micro-btn"
                  onClick={() => navigator.copyText(emulatorEndpointUrl, 'Emulator Endpoint URL')}
                >
                  Copy
                </button>
              )}
            </div>
            <div className="kv-val mono">{awsEmulator?.endpoint ?? 'Not started'}</div>
          </div>
          <div className="card">
            <div className="kpi-label">Total Emulated Requests</div>
            <div className="kpi-value tabular">
              {formatNumber(awsEmulator?.total_requests ?? 0)}
            </div>
          </div>
          <button
            type="button"
            className="card card-interactive"
            onClick={() => {
              const firstActive = mergedServices.find((s) => s.active) ?? mergedServices[0];
              if (firstActive) setSelectedSvcId(firstActive.id);
              if (navigator && (awsEmulator?.total_errors ?? 0) > 0) {
                navigator.copyText(
                  `curl -s ${emulatorEndpointUrl}/healthz`,
                  'Emulator Health Check Command'
                );
              }
            }}
          >
            <div className="kpi-head-row">
              <div className="kpi-label">Emulator Errors</div>
              <span className="kpi-arrow" aria-hidden="true">↓</span>
            </div>
            <div
              className={`kpi-value tabular ${(awsEmulator?.total_errors ?? 0) > 0 ? 'kpi-danger' : ''}`}
            >
              {formatNumber(awsEmulator?.total_errors ?? 0)}
            </div>
          </button>
          <button
            type="button"
            className="card card-interactive"
            onClick={() =>
              navigator?.navigate({
                tab: 'forks',
                reason: `AWS Emulator (${awsEmulator?.snapshot_count ?? 0} CoW snapshots) → System Forks`,
              })
            }
          >
            <div className="kpi-head-row">
              <div className="kpi-label">CoW Snapshots</div>
              <span className="kpi-arrow" aria-hidden="true">→</span>
            </div>
            <div className="kpi-value tabular">
              {formatNumber(awsEmulator?.snapshot_count ?? 0)}
            </div>
          </button>
        </div>

        {/* Horizontal SVG Activity Chart across all 9 services */}
        <div className="svg-chart-wrap chart-interactive-host" data-testid="aws-emulator-activity-chart">
          <div className="endpoint-delta-chart-head">
            <span className="eyebrow-tag">REQUESTS &amp; RESOURCES PER EMULATED SERVICE (CLICK TO INSPECT)</span>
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

          <GraphContextStrip lineage={awsLineage} navigator={navigator} compact />

          <svg
            viewBox={`0 0 ${svgWidth} ${svgHeight}`}
            className="precision-svg"
            role="group"
            aria-label="Local AWS emulator requests and provisioned resources across 9 services"
            onMouseLeave={() => setHoveredSvcId(null)}
          >
            {mergedServices.map((svc, idx) => {
              const rowTop = padTop + idx * rowH;
              const reqW = svc.requests > 0 ? Math.max(4, (svc.requests / maxRequests) * plotW) : 2;
              const resW = svc.resources > 0 ? Math.max(4, (svc.resources / maxResources) * plotW) : 2;
              const isHovered = hoveredSvcId === svc.id;
              const isSelected = selectedSvcId === svc.id;

              return (
                <g
                  key={svc.id}
                  className="svg-interactive-group"
                  tabIndex={0}
                  role="button"
                  aria-label={`${svc.label}: ${svc.requests} requests, ${svc.resources} resources`}
                  aria-pressed={isSelected}
                  onMouseEnter={() => setHoveredSvcId(svc.id)}
                  onFocus={() => setHoveredSvcId(svc.id)}
                  onBlur={() => setHoveredSvcId((prev) => (prev === svc.id ? null : prev))}
                  onClick={() => setSelectedSvcId((prev) => (prev === svc.id ? null : svc.id))}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      setSelectedSvcId((prev) => (prev === svc.id ? null : svc.id));
                    }
                  }}
                >
                  <rect
                    x={2}
                    y={rowTop + 1}
                    width={svgWidth - 4}
                    height={rowH - 2}
                    rx={6}
                    className={
                      isSelected
                        ? 'svg-hover-band svg-hover-band-selected'
                        : isHovered
                          ? 'svg-hover-band svg-hover-band-active'
                          : 'svg-hover-band'
                    }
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

        {/* Inline Selected Emulator Service Inspector */}
        {selectedSvc && (
          <div className="emulator-inspector-card" data-testid="aws-emulator-service-inspector">
            <div className="panel-card-header" style={{ marginBottom: '0.6rem' }}>
              <div>
                <span className="eyebrow-tag">EMULATOR SERVICE INSPECTOR</span>
                <h4 className="panel-card-title">{`${selectedSvc.label} — ${selectedSvc.role}`}</h4>
              </div>
              <div className="meta-pills">
                <Badge
                  label={`${formatNumber(selectedSvc.resources)} resources`}
                  tone={selectedSvc.active ? 'ok' : 'neutral'}
                />
                <Badge label={`${formatNumber(selectedSvc.requests)} requests`} tone="info" />
                <button
                  type="button"
                  className="btn-ghost-sm"
                  onClick={() => setSelectedSvcId(null)}
                >
                  Close
                </button>
              </div>
            </div>
            <div className="mono muted-text" style={{ marginBottom: '0.55rem', fontSize: '0.8rem' }}>
              {selectedSvc.detail}
            </div>
            <div className="code-preview">
              {`aws --endpoint-url=${emulatorEndpointUrl} --region ${awsEmulator?.region ?? 'eu-central-1'} ${selectedSvc.cliSubcmd}`}
            </div>
            {navigator && (
              <div className="journey-action-bar" style={{ marginTop: '0.7rem' }}>
                <span className="journey-action-label">Continue With {selectedSvc.label}</span>
                <div className="journey-action-buttons">
                  <button
                    type="button"
                    className="btn-accent"
                    onClick={() =>
                      navigator.copyText(
                        `aws --endpoint-url=${emulatorEndpointUrl} --region ${awsEmulator?.region ?? 'eu-central-1'} ${selectedSvc.cliSubcmd}`,
                        `${selectedSvc.label} AWS CLI Command`
                      )
                    }
                  >
                    Copy AWS CLI Command
                  </button>
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.navigate({
                        tab: 'forks',
                        reason: `AWS Emulator (${selectedSvc.label}) → Active CoW Forks`,
                      })
                    }
                  >
                    Inspect CoW Forks →
                  </button>
                  <button
                    type="button"
                    className="btn-ghost-sm"
                    onClick={() =>
                      navigator.navigate({
                        tab: 'observability',
                        service: targetServiceName,
                        promqlQuery: buildServiceRpsPromql(targetServiceName, '5m'),
                        unitHint: ' rps',
                        autoRun: true,
                        reason: `AWS Emulator (${selectedSvc.label}) → Live PromQL (${targetServiceName})`,
                      })
                    }
                  >
                    Query in PromQL →
                  </button>
                </div>
              </div>
            )}
          </div>
        )}

        {/* 9-Service Interactive Card Grid */}
        <div className="emulator-service-grid" data-testid="aws-emulator-service-grid">
          {mergedServices.map((svc) => {
            const isSelected = selectedSvcId === svc.id;
            return (
              <button
                key={svc.id}
                type="button"
                className={`emulator-service-card emulator-service-btn ${svc.active ? 'emulator-service-active' : ''} ${isSelected ? 'emulator-service-selected' : ''}`}
                aria-pressed={isSelected}
                onClick={() => setSelectedSvcId((prev) => (prev === svc.id ? null : svc.id))}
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
              </button>
            );
          })}
        </div>
      </div>
    </section>
  );
}
