import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { subscribeLiveEvents } from '../api';
import * as audioMod from '../audio';
import { AlarmsView } from '../components/AlarmsView';
import { ApprovalsView } from '../components/ApprovalsView';
import { AwsCloudView } from '../components/AwsCloudView';
import { EndpointLatencyDeltaChart } from '../components/charts/EndpointLatencyDeltaChart';
import { LatencyComparisonChart } from '../components/charts/LatencyComparisonChart';
import { PromqlTimeSeriesChart } from '../components/charts/PromqlTimeSeriesChart';
import { FeatureProfileView } from '../components/FeatureProfileView';
import { ForksView } from '../components/ForksView';
import { extractPersesPanelQuery, ObservabilityView } from '../components/ObservabilityView';
import { OverviewView } from '../components/OverviewView';
import { ProofRunsView } from '../components/ProofRunsView';
import { LiveForkTopologyGraph, TriForkProofGraph } from '../components/TriForkGraph';
import type {
  ActiveAlarm,
  AwsEmulatorStatus,
  AwsLiveDeploymentOverview,
  ConsoleExtendedSnapshot,
  FeatureComparisonProfile,
  ForkHandle,
  IncidentReport,
  PersesDashboardSpec,
  ProofRunSummary,
  SignedChangeLogEntry,
  TelemetryConsoleSummary,
  TrafficTierRecommendation,
  WorkloadProfile,
} from '../types';

function makeTier(name: string, rpm: number): TrafficTierRecommendation {
  return {
    tier_name: name,
    target_rpm: rpm,
    compute_instance: 't4g.small',
    compute_vcpus: 2,
    compute_ram_gib: 2,
    replicas: 2,
    database_instance: 'db.t4g.small',
    ci_runner_class: 'arm64-4vcpu',
    projected_ci_build_secs: 20.5,
    projected_p99_ms: 28.0,
    headroom_pct: 72,
    rationale: `Right-sized for ${rpm} RPM`,
  };
}

function makeWorkload(overrides: Partial<WorkloadProfile> = {}): WorkloadProfile {
  return {
    label: 'workload',
    origin: '127.0.0.1:18080',
    total_requests: 2000,
    total_errors: 0,
    error_rate: 0,
    p50_ms: 8.4,
    p95_ms: 19.2,
    p99_ms: 31.5,
    max_ms: 49.0,
    throughput_rps: 820,
    peak_rss_mb: 196,
    estimated_cpu_cores_used: 1.2,
    sql_queries_total: 4200,
    endpoints: [],
    ...overrides,
  };
}

function makeProfile(overrides: Partial<FeatureComparisonProfile> = {}): FeatureComparisonProfile {
  return {
    profile_id: 'prof-aws-01',
    created_at_utc: '2026-12-08T03:00:00Z',
    app_name: 'edge-storefront',
    feature_name: 'CloudFront Lambda Edge Upgrade',
    baseline_ref: 'main@1111111',
    candidate_ref: 'feat/edge@2222222',
    fork_latency_ms: 9,
    hardware: {
      hostname: 'm3-max.local',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M3 Max',
      physical_cores: 16,
      logical_cores: 16,
      total_ram_gib: 64,
      available_ram_gib: 40,
      disk_total_gib: 1000,
      disk_free_gib: 600,
      load_avg_1m: 1.1,
      load_avg_5m: 1.0,
      load_avg_15m: 0.9,
      compute_power_index: 3.2,
      machine_tier: 'workstation',
    },
    baseline_build: null,
    candidate_build: null,
    baseline_workload: makeWorkload({
      label: 'baseline',
      endpoints: [
        {
          method: 'GET',
          path: '/api/v1/catalog',
          requests: 1000,
          errors: 0,
          status_codes: { '200': 1000 },
          min_ms: 1.2,
          p50_ms: 6.4,
          p90_ms: 11.0,
          p95_ms: 14.2,
          p99_ms: 21.0,
          max_ms: 30.0,
          rps: 400,
          avg_bytes: 2048,
          baseline_status: 200,
          candidate_status: 200,
        },
        {
          method: 'DELETE',
          path: '/api/v1/legacy-session',
          requests: 200,
          errors: 0,
          status_codes: { '200': 200 },
          min_ms: 1.0,
          p50_ms: 4.0,
          p90_ms: 6.5,
          p95_ms: 8.0,
          p99_ms: 11.2,
          max_ms: 15.0,
          rps: 80,
          avg_bytes: 256,
          baseline_status: 200,
        },
      ],
    }),
    candidate_workload: makeWorkload({
      label: 'candidate',
      p50_ms: 6.1,
      p95_ms: 14.0,
      p99_ms: 22.4,
      max_ms: 35.0,
      throughput_rps: 1050,
      endpoints: [
        {
          method: 'GET',
          path: '/api/v1/catalog',
          requests: 1000,
          errors: 0,
          status_codes: { '200': 1000 },
          min_ms: 0.9,
          p50_ms: 4.8,
          p90_ms: 8.5,
          p95_ms: 11.1,
          p99_ms: 15.6,
          max_ms: 22.0,
          rps: 520,
          avg_bytes: 2048,
          baseline_status: 200,
          candidate_status: 200,
        },
      ],
      aws_edge_metrics: {
        cloudfront_detected: true,
        http3_advertised: true,
        edge_pops: ['FRA56-P2', 'AMS58-P1'],
        cache_hits: 840,
        cache_misses: 160,
        cache_hit_rate_pct: 84.0,
        cold_start_ms: 142.5,
        warm_p50_ms: 11.3,
        runtime_platform: 'aws-lambda-arm64',
        runtime_region: 'eu-central-1',
        db_health_latency_ms: 8.4,
      },
    }),
    delta: {
      p50_delta_ms: -2.3,
      p95_delta_ms: -5.2,
      p99_delta_ms: -9.1,
      p99_delta_pct: -28.9,
      rps_delta_pct: 28.0,
      error_rate_delta: 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: -12,
      sql_queries_delta: -800,
      endpoints_added: 0,
      endpoints_changed: 0,
      endpoints_regressed: 0,
      verdict: 'ship_ready',
      summary: 'Edge cache hit ratio 84% with lower p99.',
    },
    recommendations: [
      makeTier('Dev / Preview', 300),
      makeTier('Staging', 1500),
      makeTier('Production 1x', 6000),
      makeTier('Peak 5x', 30000),
    ],
    ci_steps: [],
    receipt_id: 'rcpt-aws-01',
    receipt_verified: true,
    ...overrides,
  };
}

function makeFork(id: string): ForkHandle {
  return {
    fork_id: id,
    created_at_utc: '2026-12-08T03:00:00Z',
    source_dir: '/golden/main',
    fork_dir: `/forks/${id}`,
    backend_used: 'apfs_clone',
    duration_ms: 12,
    physical_delta_bytes: 65536,
    logical_bytes: 1073741824,
    db_port: 15432,
    virtual_time_offset_sec: 0,
    network_sealed: true,
    egress_stub_endpoint: '127.0.0.1:19080',
    masking: null,
  };
}

describe('Enterprise Console Graphs, AWS Cloud & Edge, Live PromQL & Component Integrity', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('connects authenticated SSE via fetch with Authorization Bearer header and parses SSE frames', async () => {
    const encoder = new TextEncoder();
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(
          encoder.encode('event: makefast\ndata: {"event_type":"connected"}\n\n')
        );
        controller.enqueue(
          encoder.encode('event: makefast\ndata: {"event_type":"alarm.fired"}\n\n')
        );
        controller.close();
      },
    });

    const fetchMock = vi.fn(async (_input: RequestInfo | URL, _init?: RequestInit) => {
      return new Response(stream, {
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
      });
    });
    vi.stubGlobal('fetch', fetchMock);

    const onUpdate = vi.fn();
    const states: string[] = [];
    const unsubscribe = subscribeLiveEvents(
      onUpdate,
      (s) => states.push(s),
      'secret-bearer-token'
    );

    await waitFor(() => {
      expect(onUpdate).toHaveBeenCalledTimes(1);
    });

    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/events',
      expect.objectContaining({
        method: 'GET',
        headers: expect.objectContaining({
          Authorization: 'Bearer secret-bearer-token',
          Accept: 'text/event-stream',
        }),
      })
    );
    expect(states).toContain('live');
    unsubscribe();
  });

  it('deduplicates firing alarm chimes across polls and only chimes for newly firing alarm IDs', async () => {
    const chimeSpy = vi.spyOn(audioMod, 'playAlarmChime').mockImplementation(() => {});

    const alarmA: ActiveAlarm = {
      alarm_id: 'alm-dedup-01',
      rule_id: 'rule-1',
      service: 'orders-api',
      severity: 'critical',
      state: 'firing',
      title: 'High 5xx rate',
      summary: '5xx spike',
      error_rate: 0.05,
      p99_ms: 410,
      failing_route: 'POST /orders',
      triggered_at_utc: '2026-12-08T03:00:00Z',
      acknowledged_by: null,
      acknowledged_at_utc: null,
      escalation_level: 1,
      assigned_oncall: 'oncall-1',
    };

    const alarmB: ActiveAlarm = {
      ...alarmA,
      alarm_id: 'alm-dedup-02',
      title: 'Latency spike',
    };

    const snap: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'orders-platform',
        approval_mode: 'ask',
        cloud: 'aws',
        public_key_hex: 'aa'.repeat(32),
        active_forks: [],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      push_subscriptions_count: 0,
      feature_profiles: [],
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(JSON.stringify(snap), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      )
    );

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('orders-platform')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: 'Alarms' }));
    fireEvent.click(screen.getByRole('button', { name: 'Enable WebAudio Alert' }));

    snap.active_alarms = [alarmA];
    fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
    await waitFor(() => {
      expect(chimeSpy).toHaveBeenCalledTimes(1);
    });

    fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
    await waitFor(() => {
      expect(screen.getByText('alm-dedup-01')).toBeInTheDocument();
    });
    expect(chimeSpy).toHaveBeenCalledTimes(1);

    snap.active_alarms = [alarmA, alarmB];
    fireEvent.click(screen.getByRole('button', { name: 'Refresh Now' }));
    await waitFor(() => {
      expect(chimeSpy).toHaveBeenCalledTimes(2);
    });
  });

  it('merges baseline-only removed endpoints, renders Edge Telemetry, EndpointLatencyDeltaChart, and cost-free Machine Sizing table', () => {
    const profile = makeProfile();
    render(<FeatureProfileView profiles={[profile]} />);

    // Performance & Build lens -> Live AWS Edge Telemetry Card
    fireEvent.click(screen.getByTestId('lens-perf'));
    const edgeCard = screen.getByTestId('aws-edge-telemetry-card');
    expect(edgeCard).toHaveTextContent('CloudFront');
    expect(edgeCard).toHaveTextContent('HTTP/3');
    expect(edgeCard).toHaveTextContent('FRA56-P2');
    expect(edgeCard).toHaveTextContent('AMS58-P1');
    expect(edgeCard).toHaveTextContent('84.0%');
    expect(edgeCard).toHaveTextContent('143ms');
    expect(edgeCard).toHaveTextContent('11.3ms');
    expect(edgeCard).toHaveTextContent('8.4ms');

    // Route Diffs lens -> Removed baseline-only endpoint appears with Removed filter
    fireEvent.click(screen.getByTestId('lens-routes'));
    const explorer = screen.getByTestId('endpoint-diff-explorer');
    expect(explorer).toHaveTextContent('/api/v1/legacy-session');
    fireEvent.click(within(explorer).getByRole('button', { name: /Removed/i }));
    expect(explorer).toHaveTextContent('/api/v1/legacy-session');
    expect(explorer).not.toHaveTextContent('/api/v1/catalog');

    // EndpointLatencyDeltaChart hover tooltip
    fireEvent.click(within(explorer).getByRole('button', { name: /All/i }));
    const deltaChart = screen.getByTestId('endpoint-latency-delta-chart');
    fireEvent.mouseEnter(
      within(deltaChart).getByRole('button', { name: /GET \/api\/v1\/catalog/i })
    );
    expect(screen.getByTestId('endpoint-chart-tooltip')).toHaveTextContent('21.0ms');

    // Capacity & Benchmarks lens -> Machine Sizing Table renders tiers cleanly without USD pricing
    fireEvent.click(screen.getByTestId('lens-sizing'));
    const sizingTable = screen.getByTestId('machine-sizing-table');
    expect(sizingTable).toHaveTextContent('Peak 5x');
    expect(sizingTable).toHaveTextContent('30,000 rpm');
    expect(sizingTable.textContent).not.toContain('$');
  });

  it('renders AwsCloudView with live AWS production stack, edge telemetry, capacity sizing, and all 9 local emulator services', () => {
    const awsLive: AwsLiveDeploymentOverview = {
      account_id: '123456789012',
      region: 'eu-central-1',
      architecture: 'Serverless ARM64 Lambda + CloudFront',
      live_url: 'https://demo.makefast.dev',
      cloudfront_distribution_id: 'E3LIVEFRANKFURT',
      cloudfront_domain: 'd111111abcdef8.cloudfront.net',
      lambda_function_name: 'makefast-demo-ssr-arm64',
      s3_assets_bucket: 'makefast-demo-assets-eu-central-1',
      ecr_repository: 'makefast-demo-ssr',
      cloudformation_stack: 'makefast-demo-prod',
      acm_certificate_arn: 'arn:aws:acm:us-east-1:123456789012:certificate/abc-123',
      edge_telemetry: makeProfile().candidate_workload.aws_edge_metrics,
    };

    const awsEmulator: AwsEmulatorStatus = {
      running: true,
      endpoint: '127.0.0.1:4566',
      region: 'eu-central-1',
      updated_at_utc: '2026-12-08T03:00:00Z',
      total_requests: 412,
      total_errors: 0,
      snapshot_count: 6,
      services: [
        { service: 's3', resources: 4, requests: 180, detail: '4 buckets, 92 objects' },
        { service: 'dynamodb', resources: 3, requests: 120, detail: '3 tables' },
        { service: 'sqs', resources: 2, requests: 64, detail: '2 queues' },
        { service: 'kms', resources: 1, requests: 22, detail: '1 symmetric CMK' },
        { service: 'secretsmanager', resources: 3, requests: 26, detail: '3 rotated secrets' },
      ],
    };

    const { container } = render(
      <AwsCloudView
        awsLive={awsLive}
        awsEmulator={awsEmulator}
        latestProfile={makeProfile()}
      />
    );

    const liveCard = screen.getByTestId('aws-live-stack-card');
    expect(liveCard).toHaveTextContent('123456789012');
    expect(liveCard).toHaveTextContent('eu-central-1');
    expect(liveCard).toHaveTextContent('E3LIVEFRANKFURT');
    expect(liveCard).toHaveTextContent('makefast-demo-ssr-arm64');
    expect(liveCard).toHaveTextContent('makefast-demo-assets-eu-central-1');
    expect(liveCard).toHaveTextContent('makefast-demo-prod');
    expect(container.textContent).not.toContain('Vercel');

    const grid = screen.getByTestId('aws-emulator-service-grid');
    for (const svcName of [
      'S3',
      'SQS',
      'DynamoDB',
      'STS',
      'KMS',
      'Secrets Manager',
      'SSM',
      'IAM',
      'EventBridge',
    ]) {
      expect(grid).toHaveTextContent(svcName);
    }

    const chart = screen.getByTestId('aws-emulator-activity-chart');
    const emulatorSvg = chart.querySelector('svg')!;
    expect(emulatorSvg.getAttribute('viewBox')).toBe('0 0 520 234');
    expect(emulatorSvg.classList.contains('emulator-compact-svg')).toBe(true);
    expect(chart.parentElement?.classList.contains('aws-emulator-bento')).toBe(true);
    fireEvent.mouseEnter(within(chart).getByRole('button', { name: /S3: 180 requests/i }));
    expect(screen.getByTestId('aws-emulator-tooltip')).toHaveTextContent('4 buckets, 92 objects');
  });

  it('wires Cloud & Emulator view into Ops menu and Command Palette', async () => {
    const snap: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'edge-console',
        approval_mode: 'ask',
        cloud: 'aws',
        public_key_hex: 'aa'.repeat(32),
        active_forks: [],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      push_subscriptions_count: 0,
      aws_live: {
        account_id: '999888777666',
        region: 'eu-central-1',
        architecture: 'Serverless ARM64 Lambda + CloudFront',
        live_url: 'https://edge.makefast.dev',
        cloudfront_distribution_id: 'E999EDGE',
      },
      aws_emulator: {
        running: true,
        endpoint: '127.0.0.1:4566',
        region: 'eu-central-1',
        updated_at_utc: '2026-12-08T03:00:00Z',
        total_requests: 50,
        total_errors: 0,
        snapshot_count: 2,
        services: [],
      },
    };
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(JSON.stringify(snap), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      )
    );

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('edge-console')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'Cloud & Sizing' },
    });
    fireEvent.click(screen.getByRole('option', { name: /Cloud & Sizing/i }));

    expect(screen.getByTestId('aws-live-stack-card')).toHaveTextContent('999888777666');
    expect(screen.getByTestId('aws-emulator-panel')).toHaveTextContent('EMULATOR RUNNING');
  });

  it('executes live PromQL range & instant queries with Bearer auth, renders PromqlTimeSeriesChart, Service SLO cards, and Perses query reader', async () => {
    const fetchMock = vi.fn(async (input: RequestInfo | URL, _init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.startsWith('/api/v1/labels')) {
        return new Response(
          JSON.stringify({ status: 'success', data: ['__name__', 'service', 'status'] }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }
      if (url.startsWith('/api/v1/query_range')) {
        return new Response(
          JSON.stringify({
            status: 'success',
            data: {
              resultType: 'matrix',
              result: [
                {
                  metric: { __name__: 'http_requests_total', service: 'checkout-api' },
                  values: [
                    [1733620000, '124.5'],
                    [1733620060, '148.2'],
                    [1733620120, '162.8'],
                  ],
                },
              ],
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }
      if (url.startsWith('/api/v1/query?')) {
        return new Response(
          JSON.stringify({
            status: 'success',
            data: {
              resultType: 'vector',
              result: [
                {
                  metric: { service: 'checkout-api' },
                  value: [1733620120, '162.8'],
                },
              ],
            },
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } }
        );
      }
      return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
    });
    vi.stubGlobal('fetch', fetchMock);

    expect(
      extractPersesPanelQuery({
        kind: 'TimeSeriesQuery',
        spec: { kind: 'PrometheusTimeSeriesQuery', spec: { query: 'up{job="api"}' } },
      })
    ).toBe('up{job="api"}');
    expect(
      extractPersesPanelQuery({
        kind: 'SQLQuery',
        spec: { kind: 'DuckDbQuery', spec: { sql: 'SELECT count(*) FROM spans' } },
      })
    ).toBe('SELECT count(*) FROM spans');

    const telemetrySummary: TelemetryConsoleSummary = {
      total_spans: 12450,
      total_metrics: 890,
      total_logs: 3120,
      services: [
        {
          service: 'checkout-api',
          total_spans: 8200,
          error_spans: 41,
          error_rate: 0.005,
          p50_ms: 9.2,
          p95_ms: 28.4,
          p99_ms: 54.1,
          top_failing_route: 'POST /v1/checkout',
        },
      ],
    };

    const dashboards: PersesDashboardSpec[] = [
      {
        kind: 'Dashboard',
        metadata: { name: 'checkout-sql', project: 'makefast', version: 1 },
        spec: {
          display: { name: 'Checkout SQL & RED' },
          duration: '1h',
          datasources: {},
          panels: {
            sql_panel: {
              kind: 'Panel',
              spec: {
                display: { name: 'Span Errors' },
                plugin: { kind: 'TimeSeriesChart', spec: {} },
                queries: [
                  {
                    kind: 'SQLQuery',
                    spec: {
                      kind: 'DuckDbQuery',
                      spec: { sql: 'SELECT service, count(*) FROM spans' },
                    },
                  },
                ],
              },
            },
          },
          layouts: [],
        },
      },
    ];

    render(
      <ObservabilityView
        dashboards={dashboards}
        defaultService="checkout-api"
        telemetrySummary={telemetrySummary}
        bearerToken="prom-token-99"
      />
    );

    expect(screen.getByTestId('telemetry-slo-panel')).toHaveTextContent('12,450 spans');
    expect(screen.getByTestId('service-slo-cards')).toHaveTextContent('POST /v1/checkout');
    expect(screen.getByTestId('perses-dashboards-list')).toHaveTextContent(
      'SELECT service, count(*) FROM spans'
    );

    fireEvent.click(screen.getByRole('button', { name: 'Request Rate RPS' }));

    await waitFor(() => {
      expect(screen.getByTestId('promql-timeseries-chart')).toBeInTheDocument();
    });
    expect(screen.getByTestId('promql-instant-values')).toHaveTextContent('checkout-api: 162.80');
  });

  it('verifies LatencyComparisonChart, TriForkGraph, AlarmsView, ApprovalsView, OverviewView, ForksView, and ProofRunsView', () => {
    const baseSmall = makeWorkload({ p50_ms: 0.4, p95_ms: 1.1, p99_ms: 1.9, max_ms: 2.8 });
    const candSmall = makeWorkload({ p50_ms: 0.3, p95_ms: 0.9, p99_ms: 1.5, max_ms: 2.3 });
    const { container: latContainer } = render(
      <LatencyComparisonChart baseline={baseSmall} candidate={candSmall} />
    );
    const axisLabels = Array.from(latContainer.querySelectorAll('.svg-axis-label')).map(
      (el) => el.textContent
    );
    expect(new Set(axisLabels).size).toBe(axisLabels.length);
    fireEvent.mouseEnter(screen.getByRole('button', { name: /p99:/i }));
    expect(screen.getByTestId('latency-chart-tooltip')).toHaveTextContent('1.9ms');

    vi.useFakeTimers();
    const blockedProfile = makeProfile({
      delta: { ...makeProfile().delta, verdict: 'blocked_regression' },
    });
    const { container: tfContainer } = render(<TriForkProofGraph profile={blockedProfile} />);
    act(() => {
      vi.advanceTimersByTime(2500);
    });
    expect(tfContainer.textContent).not.toContain('σ ±');
    expect(tfContainer.textContent).toContain('Blocked');
    expect(tfContainer.textContent).toContain('Regression');
    vi.useRealTimers();

    const sevenForks = Array.from({ length: 7 }, (_, i) => makeFork(`fork-overflow-${i + 1}`));
    render(<LiveForkTopologyGraph forks={sevenForks} />);
    expect(screen.getByTestId('fork-topology-overflow')).toHaveTextContent('+2 more forks');

    const resolvedAlarm: ActiveAlarm = {
      alarm_id: 'alm-res-01',
      rule_id: 'r1',
      service: 'billing-api',
      severity: 'medium',
      state: 'resolved',
      title: 'Recovered latency',
      summary: 'resolved',
      error_rate: 0.0,
      p99_ms: 22.0,
      failing_route: null,
      triggered_at_utc: '2026-12-08T02:00:00Z',
      acknowledged_by: null,
      acknowledged_at_utc: null,
      escalation_level: 1,
      assigned_oncall: 'sre-1',
    };
    const incident: IncidentReport = {
      incident_id: 'inc-500',
      alert: {
        incident_id: 'inc-500',
        source: 'open_telemetry',
        service: 'billing-api',
        title: 'Null pointer on invoice',
        triggered_at_utc: '2026-12-08T02:00:00Z',
        failing_route: 'POST /invoices',
        error_rate_pct: 8.5,
        metadata: {},
      },
      selected_snapshot_id: 'snap-500',
      repro_fork_id: 'fork-inc-500',
      status: 'fix_proven',
      failing_exchange_ids: ['ex-1', 'ex-2'],
      before_5xx_count: 10,
      after_5xx_count: 0,
      proven_fix_commit: 'fix500abc',
      receipt_id: 'rcpt-inc-500',
      pr_title: 'fix(billing): guard null customer',
      pr_body_markdown: 'Verified 10 -> 0 5xx in CoW fork.',
    };
    const { container: alarmsContainer } = render(
      <AlarmsView
        alarms={[resolvedAlarm]}
        incidents={[incident]}
        audibleEnabled={false}
        onToggleAudible={() => {}}
        onAcknowledge={() => {}}
      />
    );
    expect(alarmsContainer.textContent).not.toContain('Acked by -');
    expect(screen.getByTestId('incident-reduction-chart')).toHaveTextContent('-100% 5xx');

    const submitSpy = vi.fn();
    const changelogEntry: SignedChangeLogEntry = {
      entry_id: 'chg-val-1',
      created_at_utc: '2026-12-08T03:00:00Z',
      repo: 'acme/app',
      pr_number: 42,
      commit_sha: 'abcdef123456',
      what_changed: 'Tighten CSP headers',
      why_changed: 'Security hardening',
      checks_ran: ['tri-fork-replay', 'security-council'],
      ai_council_passed: true,
      approved_by: 'alice',
      approval_source: 'console',
      gate_action: 'auto_merge_allowed',
      receipt_id: 'rcpt-42',
      payload_sha256: 'ab'.repeat(32),
      key_id: 'key-42',
      signature_hex: 'cd'.repeat(64),
    };
    render(
      <ApprovalsView
        changelog={[changelogEntry]}
        actor=""
        onSubmitApproval={submitSpy}
      />
    );
    expect(screen.queryByLabelText('Repository')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR #42' }));
    expect(submitSpy).not.toHaveBeenCalled();
    expect(screen.getByTestId('approval-validation-error')).toHaveTextContent('Operator handle');

    const ovData: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'demo',
        approval_mode: 'ask',
        cloud: 'aws',
        public_key_hex: 'ff'.repeat(32),
        active_forks: [],
        recent_runs: [],
        recent_receipts: [
          {
            receipt_id: 'rcpt-inspect-1',
            created_at_utc: '2026-12-08T03:00:00Z',
            statement_sha256: '1234567890abcdef'.repeat(4),
            compliance_controls: ['SOC2-CC8.1'],
            decision: {
              effective_mode: 'ask',
              computed_risk: 'low',
              checks_passed: true,
              distinct_approver_satisfied: true,
              action: 'auto_merge_allowed',
              reasons: ['Zero 5xx regressions'],
            },
            envelope: {
              payload_type: 'application/vnd.in-toto+json',
              payload_base64: 'e30=',
              signatures: [{ keyid: 'ed25519-key-01', sig_base64: 'c2lnbmF0dXJl' }],
            },
          },
        ],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      push_subscriptions_count: 0,
    };
    render(<OverviewView data={ovData} />);
    expect(screen.getByTestId('fleet-health-distribution')).toBeInTheDocument();

    const destroySpy = vi.fn();
    render(<ForksView forks={[makeFork('fork-safe-01')]} onDestroyFork={destroySpy} />);
    expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Destroy Fork' }));
    expect(destroySpy).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(destroySpy).not.toHaveBeenCalled();

    const runs: ProofRunSummary[] = [
      {
        run_id: 'run-pass-1',
        created_at_utc: '2026-12-08T03:10:00Z',
        repo: 'acme/web',
        pr_number: 55,
        candidate_commit: '112233445566',
        decision: {
          effective_mode: 'auto',
          computed_risk: 'low',
          checks_passed: true,
          distinct_approver_satisfied: true,
          action: 'auto_merge_allowed',
          reasons: ['Green'],
        },
        receipt_id: 'rcpt-55',
        tri_fork_p99_delta_ms: -4.2,
        browser_diff_pixels: 0,
      },
    ];
    render(<ProofRunsView runs={runs} />);
    expect(screen.getByTestId('replay-timeline-editor')).toBeInTheDocument();
    expect(screen.getByText('run-pass-1')).toBeInTheDocument();

    render(
      <EndpointLatencyDeltaChart
        endpoints={[
          {
            key: 'GET /health',
            method: 'GET',
            path: '/health',
            category: 'identical',
            baseline: makeWorkload().endpoints[0] ?? null,
            candidate: null,
          },
        ]}
      />
    );
    render(
      <PromqlTimeSeriesChart
        query="up"
        series={[
          {
            metric: { __name__: 'up', service: 'api' },
            values: [
              [1733620000, '1'],
              [1733620060, '1'],
            ],
          },
        ]}
      />
    );
  });
});
