import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { escapePromqlLabelValue, insertPromqlLabelMatcher } from '../navigation';
import type { ConsoleExtendedSnapshot } from '../types';

function createRichJourneySnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'payments-core',
      approval_mode: 'ask',
      cloud: 'aws',
      public_key_hex: 'a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90',
      active_forks: [
        {
          fork_id: 'fork-pr-108',
          created_at_utc: '2026-12-08T10:00:00Z',
          source_dir: '/golden/main',
          fork_dir: '/forks/fork-pr-108',
          backend_used: 'apfs_clone',
          duration_ms: 11,
          physical_delta_bytes: 32768,
          logical_bytes: 1073741824,
          db_port: 15432,
          virtual_time_offset_sec: 0,
          network_sealed: true,
          egress_stub_endpoint: '127.0.0.1:19080',
          masking: {
            files_scanned: 8,
            fields_masked: 24,
            secrets_scrubbed: 2,
            seeded_accounts: ['alice@example.test'],
          },
        },
        {
          fork_id: 'fork-inc-500',
          created_at_utc: '2026-12-08T10:02:00Z',
          source_dir: '/golden/main',
          fork_dir: '/forks/fork-inc-500',
          backend_used: 'apfs_clone',
          duration_ms: 9,
          physical_delta_bytes: 16384,
          logical_bytes: 1073741824,
          db_port: 15433,
          virtual_time_offset_sec: 0,
          network_sealed: true,
          egress_stub_endpoint: '127.0.0.1:19081',
          masking: null,
        },
      ],
      recent_runs: [
        {
          run_id: 'run-501',
          created_at_utc: '2026-12-08T10:05:00Z',
          repo: 'acme/payments',
          pr_number: 108,
          candidate_commit: '99887766554433221100ff',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: ['All Tri-Fork and browser checks passed'],
          },
          receipt_id: 'rcpt-501',
          tri_fork_p99_delta_ms: -4.2,
          browser_diff_pixels: 0,
        },
        {
          run_id: 'run-502',
          created_at_utc: '2026-12-08T10:06:00Z',
          repo: 'acme/payments',
          pr_number: 109,
          candidate_commit: 'deadbeef00001111',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'high',
            checks_passed: false,
            distinct_approver_satisfied: false,
            action: 'blocked_failed_checks',
            reasons: ['P99 regression +42ms on /v1/charges'],
          },
          receipt_id: null,
          tri_fork_p99_delta_ms: 42.0,
          browser_diff_pixels: 120,
        },
      ],
      recent_receipts: [
        {
          receipt_id: 'rcpt-501',
          created_at_utc: '2026-12-08T10:05:02Z',
          statement_sha256:
            'deadbeefcafebabe00112233445566778899aabbccddeeff0011223344556677',
          compliance_controls: ['SOC2-CC8.1'],
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: true,
            action: 'auto_merge_allowed',
            reasons: ['Verified in Tri-Fork'],
          },
          envelope: {
            payload_type: 'application/vnd.in-toto+json',
            payload_base64: 'e30=',
            signatures: [{ keyid: 'a1b2c3d4', sig_base64: 'c2lnbmF0dXJl' }],
          },
        },
      ],
      recent_incidents: [
        {
          incident_id: 'inc-500',
          alert: {
            incident_id: 'inc-500',
            source: 'open_telemetry',
            service: 'payments-api',
            title: '5xx spike on POST /v1/charges',
            triggered_at_utc: '2026-12-08T10:01:00Z',
            failing_route: 'POST /v1/charges',
            error_rate_pct: 4.2,
            metadata: {},
          },
          selected_snapshot_id: 'snap-500',
          repro_fork_id: 'fork-inc-500',
          status: 'fix_proven',
          failing_exchange_ids: ['ex-1'],
          before_5xx_count: 14,
          after_5xx_count: 0,
          proven_fix_commit: '998877665544',
          receipt_id: 'rcpt-501',
          pr_title: 'fix(payments): guard null idempotency key',
          pr_body_markdown: 'Verified 14 -> 0 5xx in fork-inc-500.',
        },
      ],
      queued_jobs: [
        {
          job_id: 'job-108',
          kind: 'pr_proof',
          status: 'running',
          repo: 'acme/payments',
          pr_number: 108,
          commit_sha: '99887766554433221100ff',
          payload_json: '{}',
          worker_id: 'vpc-worker-01',
          created_at_utc: '2026-12-08T10:04:00Z',
          updated_at_utc: '2026-12-08T10:04:02Z',
          attempts: 1,
          last_error: null,
        },
      ],
    },
    active_alarms: [
      {
        alarm_id: 'alm-burn-01',
        rule_id: 'payments-slo-burn',
        service: 'payments-api',
        severity: 'critical',
        state: 'firing',
        title: '5xx error rate above 0.10% SLO budget',
        summary: 'error_rate=4.20%, p99=390ms',
        error_rate: 0.042,
        p99_ms: 390.0,
        failing_route: 'POST /v1/charges',
        triggered_at_utc: '2026-12-08T10:06:00Z',
        acknowledged_by: null,
        acknowledged_at_utc: null,
        escalation_level: 1,
        assigned_oncall: 'sre-primary',
      },
    ],
    dashboards: [],
    changelog: [
      {
        entry_id: 'chg-001',
        created_at_utc: '2026-12-08T10:05:10Z',
        repo: 'acme/payments',
        pr_number: 108,
        commit_sha: '99887766554433221100ff',
        what_changed: 'Add idempotency index on charges',
        why_changed: 'Eliminate duplicate retries',
        checks_ran: ['tri-fork-replay', 'browser-proof'],
        ai_council_passed: true,
        approved_by: 'staff-sre',
        approval_source: 'console',
        gate_action: 'auto_merge_allowed',
        receipt_id: 'rcpt-501',
        payload_sha256: 'aa'.repeat(32),
        key_id: 'a1b2c3d4',
        signature_hex: 'bb'.repeat(64),
      },
      {
        entry_id: 'chg-002',
        created_at_utc: '2026-12-08T10:06:10Z',
        repo: 'acme/payments',
        pr_number: 109,
        commit_sha: 'deadbeef00001111',
        what_changed: 'Wildcard IAM policy attempt',
        why_changed: 'Blocked by AI council',
        checks_ran: ['ai-council'],
        ai_council_passed: false,
        approved_by: 'none',
        approval_source: 'gate',
        gate_action: 'blocked_self_approval',
        receipt_id: null,
        payload_sha256: 'cc'.repeat(32),
        key_id: 'a1b2c3d4',
        signature_hex: 'dd'.repeat(64),
      },
    ],
    push_subscriptions_count: 1,
    feature_profiles: [
      {
        profile_id: 'prof-pay-01',
        created_at_utc: '2026-12-08T10:05:00Z',
        app_name: 'payments-api',
        feature_name: 'Zero-Copy Ledger Cache',
        baseline_ref: 'main@1111111',
        candidate_ref: 'feat/cache@2222222',
        fork_latency_ms: 11,
        hardware: {
          hostname: 'm3-max.local',
          os: 'macos',
          arch: 'aarch64',
          cpu_model: 'Apple M3 Max',
          physical_cores: 16,
          logical_cores: 16,
          total_ram_gib: 64,
          available_ram_gib: 42,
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
        baseline_workload: {
          label: 'baseline',
          origin: 'http://127.0.0.1:18080',
          total_requests: 2000,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 8.2,
          p95_ms: 19.0,
          p99_ms: 32.0,
          max_ms: 48.0,
          throughput_rps: 900,
          peak_rss_mb: 210,
          estimated_cpu_cores_used: 1.2,
          sql_queries_total: 4000,
          endpoints: [
            {
              method: 'POST',
              path: '/v1/charges',
              requests: 1000,
              errors: 0,
              min_ms: 2.0,
              p50_ms: 9.0,
              p90_ms: 18.0,
              p95_ms: 22.0,
              p99_ms: 30.0,
              max_ms: 45.0,
              rps: 450,
              avg_bytes: 1024,
              baseline_status: 200,
              candidate_status: 200,
            },
          ],
        },
        candidate_workload: {
          label: 'candidate',
          origin: 'http://127.0.0.1:18081',
          total_requests: 2200,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 6.1,
          p95_ms: 15.0,
          p99_ms: 24.0,
          max_ms: 36.0,
          throughput_rps: 1120,
          peak_rss_mb: 196,
          estimated_cpu_cores_used: 1.0,
          sql_queries_total: 2400,
          endpoints: [
            {
              method: 'POST',
              path: '/v1/charges',
              requests: 1000,
              errors: 0,
              min_ms: 1.5,
              p50_ms: 6.5,
              p90_ms: 13.0,
              p95_ms: 16.0,
              p99_ms: 22.0,
              max_ms: 34.0,
              rps: 560,
              avg_bytes: 1080,
              baseline_status: 200,
              candidate_status: 200,
              body_changed: true,
              json_diff_summary: '+$.cache_hit: true',
            },
          ],
        },
        delta: {
          p50_delta_ms: -2.1,
          p95_delta_ms: -4.0,
          p99_delta_ms: -8.0,
          p99_delta_pct: -25.0,
          rps_delta_pct: 24.4,
          error_rate_delta: 0,
          build_duration_delta_ms: 0,
          build_duration_delta_pct: 0,
          peak_rss_delta_mb: -14,
          sql_queries_delta: -1600,
          endpoints_added: 0,
          endpoints_changed: 1,
          endpoints_regressed: 0,
          prod_monthly_cost_delta_usd: -18.0,
          verdict: 'ship_ready',
          summary: 'P99 dropped 25% with zero regressions.',
        },
        recommendations: [
          {
            tier_name: 'Production 1x',
            target_rpm: 6000,
            compute_instance: 't4g.small',
            compute_vcpus: 2,
            compute_ram_gib: 2,
            replicas: 2,
            database_instance: 'db.t4g.small',
            ci_runner_class: 'arm64-4vcpu',
            projected_ci_build_secs: 21.0,
            projected_p99_ms: 25.0,
            monthly_compute_usd: 27.0,
            monthly_database_usd: 24.0,
            monthly_ci_usd: 2.0,
            monthly_storage_egress_usd: 10.0,
            monthly_total_usd: 63.0,
            baseline_monthly_total_usd: 81.0,
            monthly_delta_usd: -18.0,
            vercel_equivalent_monthly_usd: 192.0,
            aws_savings_vs_vercel_usd: 129.0,
            aws_savings_vs_vercel_pct: 67.2,
            headroom_pct: 74,
            rationale: 'Right-sized Graviton fleet.',
          },
          {
            tier_name: 'Peak 5x',
            target_rpm: 30000,
            compute_instance: 'c7g.medium',
            compute_vcpus: 1,
            compute_ram_gib: 2,
            replicas: 4,
            database_instance: 'db.t4g.medium',
            ci_runner_class: 'arm64-8vcpu',
            projected_ci_build_secs: 14.0,
            projected_p99_ms: 34.0,
            monthly_compute_usd: 118.0,
            monthly_database_usd: 49.0,
            monthly_ci_usd: 3.0,
            monthly_storage_egress_usd: 36.0,
            monthly_total_usd: 206.0,
            baseline_monthly_total_usd: 230.0,
            monthly_delta_usd: -24.0,
            vercel_equivalent_monthly_usd: 620.0,
            aws_savings_vs_vercel_usd: 414.0,
            aws_savings_vs_vercel_pct: 66.8,
            headroom_pct: 58,
            rationale: 'Peak burst capacity.',
          },
        ],
        ci_steps: [],
        receipt_id: 'rcpt-501',
        receipt_verified: true,
      },
    ],
    telemetry_summary: {
      total_spans: 8400,
      total_metrics: 420,
      total_logs: 1200,
      services: [
        {
          service: 'payments-api',
          total_spans: 8400,
          error_spans: 35,
          error_rate: 0.0042,
          p50_ms: 8.5,
          p95_ms: 21.0,
          p99_ms: 48.0,
          top_failing_route: 'POST /v1/charges',
        },
      ],
    },
    aws_live: {
      account_id: '123456789012',
      region: 'eu-central-1',
      architecture: 'Serverless ARM64 Lambda + CloudFront',
      live_url: 'https://payments.makefast.dev',
      cloudfront_distribution_id: 'E3LIVEPAY',
      lambda_function_name: 'payments-api-arm64',
    },
    aws_emulator: {
      running: true,
      endpoint: '127.0.0.1:4566',
      region: 'eu-central-1',
      updated_at_utc: '2026-12-08T10:00:00Z',
      total_requests: 250,
      total_errors: 0,
      snapshot_count: 4,
      services: [
        { service: 's3', resources: 3, requests: 140, detail: '3 buckets, 44 objects' },
        { service: 'sqs', resources: 2, requests: 110, detail: '2 queues' },
      ],
    },
  };
}

function stubConsoleFetch(snapshot: ConsoleExtendedSnapshot) {
  const calls: Array<{ url: string; method: string; body: unknown }> = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input.toString();
    const method = init?.method ?? 'GET';
    const body = typeof init?.body === 'string' ? JSON.parse(init.body) : null;
    calls.push({ url, method, body });

    if (url === '/api/extended-snapshot') {
      return new Response(JSON.stringify(snapshot), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    if (url.startsWith('/api/v1/labels')) {
      return new Response(
        JSON.stringify({ status: 'success', data: ['__name__', 'service', 'route', 'status'] }),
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
                metric: { service: 'payments-api' },
                values: [
                  [1733620000, '4.2'],
                  [1733620060, '3.9'],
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
                metric: { service: 'payments-api' },
                value: [1733620060, '3.9'],
              },
            ],
          },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } }
      );
    }
    if (url === '/api/actions/approve-pr') {
      return new Response(
        JSON.stringify({ recorded: true, ...(body as object), detail: {} }),
        { status: 200, headers: { 'Content-Type': 'application/json' } }
      );
    }
    return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
  });
  vi.stubGlobal('fetch', fetchMock);
  return { calls, fetchMock };
}

describe('Makefast Console Connected UI/UX User Journeys', () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('connects Firing Alarm Banner -> Live PromQL -> Back Trail -> Alarms -> Incident Repro -> Repro Fork', async () => {
    const snap = createRichJourneySnapshot();
    const { calls } = stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // 1. From global Firing Alarm Banner, jump directly into Live PromQL (auto-executes query!)
    const banner = screen.getByRole('alert');
    fireEvent.click(within(banner).getByRole('button', { name: 'Query in PromQL →' }));

    await waitFor(() => {
      expect(screen.getByTestId('promql-timeseries-chart')).toBeInTheDocument();
    });
    expect(calls.some((c) => c.url.startsWith('/api/v1/query_range'))).toBe(true);
    expect(screen.getByTestId('journey-context-bar')).toHaveTextContent('← Back to Feature Lab');
    expect(screen.getByTestId('journey-reason')).toHaveTextContent('alm-burn-01');

    // 2. Open metric labels tray and insert a label, then change window to 24h (auto-reruns query!)
    await waitFor(() => {
      expect(screen.getByText('4 metric labels')).toBeInTheDocument();
    });
    fireEvent.click(screen.getByText('4 metric labels'));
    expect(screen.getByTestId('promql-labels-tray')).toBeInTheDocument();
    fireEvent.click(within(screen.getByTestId('promql-labels-tray')).getByRole('button', { name: 'route' }));
    expect((screen.getByLabelText('PromQL Expression') as HTMLInputElement).value).toContain('route=~".+"');

    const rangeCallsBefore = calls.filter((c) => c.url.startsWith('/api/v1/query_range')).length;
    fireEvent.change(screen.getByLabelText('Chart Time Range'), { target: { value: '24h' } });
    await waitFor(() => {
      expect(calls.filter((c) => c.url.startsWith('/api/v1/query_range')).length).toBeGreaterThan(
        rangeCallsBefore
      );
    });

    // 3. Jump from Service SLO Card -> Alarms filtered by service
    const sloCards = screen.getByTestId('service-slo-cards');
    fireEvent.click(within(sloCards).getByRole('button', { name: /Alarms \(1\) →/i }));
    expect(screen.getByText('Active SLO Alarms & On-Call Escalation')).toBeInTheDocument();

    // 4. Jump from Alarm row -> Incident Repro drawer -> Repro Fork in System Forks
    fireEvent.click(screen.getByRole('button', { name: 'Repro ↓' }));
    const incidentDrawer = screen.getByTestId('incident-drawer-inc-500');
    expect(incidentDrawer).toBeInTheDocument();

    fireEvent.click(
      within(incidentDrawer).getByRole('button', { name: /Inspect Repro Fork \(fork-inc-500\) →/i })
    );

    // Lands in System Forks with fork-inc-500 drawer auto-expanded!
    expect(screen.getByTestId('fork-drawer-fork-inc-500')).toBeInTheDocument();
    expect(screen.getByTestId('journey-context-bar')).toHaveTextContent('← Back to Alarms & On-Call');
  });

  it('connects Feature Lab DSSE Receipt -> Proof Run -> Pre-Filled PR Approval -> Signed Change Log -> Receipt Modal', async () => {
    const snap = createRichJourneySnapshot();
    const { calls } = stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // 1. Click DSSE Verified pill directly in Feature Lab hero -> opens global Receipt Inspector Modal
    fireEvent.click(screen.getByRole('button', { name: /Ed25519 DSSE Verified \(rcpt-501\)/i }));
    const receiptModal = screen.getByTestId('dsse-receipt-modal');
    expect(receiptModal).toHaveTextContent('deadbeefcafebabe');

    // 2. From inside the DSSE Receipt modal, continue directly to the linked Proof Run!
    fireEvent.click(within(receiptModal).getByRole('button', { name: /Open Proof Run run-501 →/i }));
    expect(screen.queryByTestId('dsse-receipt-modal')).not.toBeInTheDocument();
    expect(screen.getByTestId('proof-run-drawer-run-501')).toBeInTheDocument();

    // 3. From Proof Run row, click Review PR -> lands in Approvals with PR #108 pre-filled!
    fireEvent.click(screen.getByRole('button', { name: 'Review PR →' }));
    expect(screen.getByTestId('approval-prefill-context')).toHaveTextContent('acme/payments#108');
    expect((screen.getByLabelText('Repository') as HTMLInputElement).value).toBe('acme/payments');
    expect((screen.getByLabelText('PR Number') as HTMLInputElement).value).toBe('108');
    expect((screen.getByLabelText('Commit SHA') as HTMLInputElement).value).toBe(
      '99887766554433221100ff'
    );

    // 4. Submit approval -> renders next-step bar
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR' }));
    await waitFor(() => {
      expect(calls.some((c) => c.url === '/api/actions/approve-pr')).toBe(true);
    });
    expect(screen.getByTestId('approval-next-steps')).toHaveTextContent(
      'Submitted Approval for acme/payments#108'
    );

    // 5. Filter Change Log by Council Block via interactive SVG segment, then reset filter, expand chg-001, and open DSSE receipt
    fireEvent.click(screen.getByRole('button', { name: 'Filter Council Block entries (1)' }));
    expect(screen.getByText('Wildcard IAM policy attempt')).toBeInTheDocument();
    expect(screen.queryByText('Add idempotency index on charges')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: /All Entries/i }));
    const inspectButtons = screen.getAllByRole('button', { name: 'Inspect' });
    fireEvent.click(inspectButtons[0]);
    const detail = screen.getByTestId('changelog-detail-chg-001');
    fireEvent.click(within(detail).getByRole('button', { name: 'Inspect DSSE Receipt' }));
    expect(screen.getByTestId('dsse-receipt-modal')).toHaveTextContent('rcpt-501');
  });

  it('connects Feature Lab Cost Studio -> AWS Cloud & Edge -> 9-Service Emulator Inspector -> CoW Forks', async () => {
    const snap = createRichJourneySnapshot();
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // Select Peak 5x tier in Feature Lab Cost Studio and continue to AWS Cloud & Edge
    const studio = screen.getByTestId('aws-cost-studio');
    fireEvent.click(within(studio).getByRole('tab', { name: /Peak 5x/i }));
    fireEvent.click(within(studio).getByRole('button', { name: 'Compare Live AWS Stack →' }));

    expect(screen.getByTestId('aws-prod-savings-card')).toHaveTextContent(
      'COMPARING FEATURE LAB TIER • PEAK 5X'
    );

    // Click S3 card in 9-service emulator grid -> opens inline Emulator Service Inspector
    const grid = screen.getByTestId('aws-emulator-service-grid');
    fireEvent.click(within(grid).getByRole('button', { name: /S3/i }));

    const inspector = screen.getByTestId('aws-emulator-service-inspector');
    expect(inspector).toHaveTextContent('aws --endpoint-url=http://127.0.0.1:4566 --region eu-central-1 s3 ls');

    // Continue from Emulator Inspector -> Active CoW Forks
    fireEvent.click(within(inspector).getByRole('button', { name: 'Inspect CoW Forks →' }));
    expect(screen.getByTestId('live-fork-topology-graph')).toBeInTheDocument();
  });

  it('makes Fleet Overview KPI cards, topbar meta pills, and Command Palette live entities interactive with zero dead-end empty filters', async () => {
    const snap = createRichJourneySnapshot();
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // Click Brand Home button -> Fleet Overview
    fireEvent.click(screen.getByRole('button', { name: 'Go to Fleet Overview' }));
    expect(screen.getByTestId('fleet-health-distribution')).toBeInTheDocument();

    // Click Active Forks KPI card -> System Forks
    fireEvent.click(screen.getByRole('button', { name: /Active Forks/i }));
    expect(screen.getByTestId('live-fork-topology-graph')).toBeInTheDocument();

    // Click Back -> Fleet Overview, then click Topbar CLOUD: AWS pill -> AWS Cloud & Edge
    fireEvent.click(screen.getByRole('button', { name: '← Back to Fleet Overview' }));
    fireEvent.click(screen.getByTitle('Open AWS Cloud & Edge topology'));
    expect(screen.getByTestId('aws-live-stack-card')).toBeInTheDocument();

    // Command Palette jumps directly to DSSE Receipt entity!
    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'rcpt-501' },
    });
    fireEvent.click(screen.getByRole('option', { name: /Inspect DSSE Receipt rcpt-501/i }));
    expect(screen.getByTestId('dsse-receipt-modal')).toBeInTheDocument();
    fireEvent.click(within(screen.getByTestId('dsse-receipt-modal')).getByRole('button', { name: 'Close' }));

    // Filter empty-state recovery in Proof Runs (never stuck!)
    fireEvent.click(screen.getByRole('tab', { name: 'Proof Runs & Replays' }));
    fireEvent.change(screen.getByLabelText('Search proof runs'), {
      target: { value: 'nonexistent-xyz' },
    });
    expect(screen.getByText('No proof runs match the current filter.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Reset Filters' }));
    expect(screen.getByText('run-501')).toBeInTheDocument();
  });

  // =========================================================================
  // Adversarial Regression Suite
  // =========================================================================

  it('adversarial: failed PR approval surfaces real error and never renders false Submitted Approval banner', async () => {
    const snap = createRichJourneySnapshot();
    let failApprove = true;
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url === '/api/extended-snapshot') {
          return new Response(JSON.stringify(snap), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === '/api/actions/approve-pr') {
          if (failApprove) {
            return new Response(JSON.stringify({ error: 'OIDC token expired' }), {
              status: 401,
              headers: { 'Content-Type': 'application/json' },
            });
          }
          const body = typeof init?.body === 'string' ? JSON.parse(init.body) : {};
          return new Response(JSON.stringify({ recorded: true, ...body, detail: {} }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ status: 'success', data: [] }), { status: 200 });
      })
    );

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: /Approvals/i }));
    fireEvent.change(screen.getByLabelText('Repository'), { target: { value: 'acme/payments' } });
    fireEvent.change(screen.getByLabelText('PR Number'), { target: { value: '108' } });
    fireEvent.change(screen.getByLabelText('Commit SHA'), { target: { value: '998877665544' } });
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR' }));

    await waitFor(() => {
      expect(screen.getByTestId('approval-submit-error')).toHaveTextContent('OIDC token expired');
    });
    expect(screen.queryByTestId('approval-next-steps')).not.toBeInTheDocument();

    // Retry succeeds -> clears error and shows genuine confirmation
    failApprove = false;
    fireEvent.click(screen.getByRole('button', { name: 'Approve PR' }));
    await waitFor(() => {
      expect(screen.getByTestId('approval-next-steps')).toBeInTheDocument();
    });
    expect(screen.queryByTestId('approval-submit-error')).not.toBeInTheDocument();
  });

  it('adversarial: stale navigation intent does not replay after switching tabs via sidebar', async () => {
    const snap = createRichJourneySnapshot();
    const { calls } = stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // Jump from alarm banner into Live PromQL (executes query once)
    const banner = screen.getByRole('alert');
    fireEvent.click(within(banner).getByRole('button', { name: 'Query in PromQL →' }));
    await waitFor(() => {
      expect(screen.getByTestId('promql-timeseries-chart')).toBeInTheDocument();
    });
    const rangeCallsAfterJump = calls.filter((c) => c.url.startsWith('/api/v1/query_range')).length;
    expect(rangeCallsAfterJump).toBe(1);

    // Switch away via sidebar and return via sidebar — should NOT replay stale alarm intent
    fireEvent.click(screen.getByRole('tab', { name: 'Fleet Overview' }));
    expect(screen.queryByTestId('journey-context-bar')).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole('tab', { name: /Observability/i }));
    await waitFor(() => {
      expect(screen.getByLabelText('PromQL Expression')).toBeInTheDocument();
    });
    // Zero extra query_range calls on plain tab switch AND old alarm journey banner does not reappear
    expect(calls.filter((c) => c.url.startsWith('/api/v1/query_range')).length).toBe(
      rangeCallsAfterJump
    );
    expect(screen.queryByTestId('journey-reason')).not.toBeInTheDocument();
  });

  it('adversarial: background snapshot refresh does not collapse expanded endpoint JSON diff in Feature Lab', async () => {
    const snap = createRichJourneySnapshot();
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    const explorer = screen.getByTestId('endpoint-diff-explorer');
    fireEvent.click(within(explorer).getByRole('button', { name: 'Inspect Diff' }));
    expect(screen.getByText('+$.cache_hit: true')).toBeInTheDocument();

    // Trigger manual snapshot sync (simulates 5s background poll returning fresh object references)
    fireEvent.click(screen.getByTitle('Click to sync live snapshot now'));
    await waitFor(() => {
      expect(screen.getByText('+$.cache_hit: true')).toBeInTheDocument();
    });
  });

  it('adversarial: Feature Lab Approve & Ship PR does not prefill an unrelated PR when receipt does not match', async () => {
    const snap = createRichJourneySnapshot();
    // Break receipt link and commit SHA match so profile has no matching Proof Run
    const profiles = snap.feature_profiles ?? [];
    profiles[0].receipt_id = 'rcpt-unmatched-999';
    profiles[0].candidate_ref = 'feat/isolated@abcdef999999';
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Approve & Ship PR →' }));
    await waitFor(() => {
      expect(screen.getByLabelText('Repository')).toBeInTheDocument();
    });
    // Must NOT have fabricated PR #108 or #109 from unrelated runs
    expect(screen.queryByTestId('approval-prefill-context')).not.toBeInTheDocument();
    expect((screen.getByLabelText('PR Number') as HTMLInputElement).value).toBe('');
  });

  it('adversarial: hiding all series in PromqlTimeSeriesChart keeps legend mounted with Show All Series recovery', async () => {
    const snap = createRichJourneySnapshot();
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: /Observability/i }));
    fireEvent.click(screen.getByRole('button', { name: 'Run Query' }));
    await waitFor(() => {
      expect(screen.getByTestId('promql-timeseries-chart')).toBeInTheDocument();
    });

    // Click the only series pill to hide it
    const chart = screen.getByTestId('promql-timeseries-chart');
    const seriesPill = within(chart).getByRole('button', { name: /payments-api/i });
    fireEvent.click(seriesPill);

    // Chart shows recovery prompt AND keeps legend mounted so user is never trapped
    expect(screen.getByTestId('promql-all-hidden')).toBeInTheDocument();
    fireEvent.click(within(chart).getByRole('button', { name: 'Show All Series' }));
    expect(screen.queryByTestId('promql-all-hidden')).not.toBeInTheDocument();
    expect(chart.querySelector('path.prom-line')).not.toBeNull();
  });

  it('adversarial: destroyed repro fork shows Reclaimed badge in Alarms and missing-fork notice if navigated', async () => {
    const snap = createRichJourneySnapshot();
    // Reclaim fork-inc-500 while incident still references it
    snap.snapshot.active_forks = snap.snapshot.active_forks.filter((f) => f.fork_id !== 'fork-inc-500');
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: 'Alarms & On-Call' }));
    fireEvent.click(screen.getByRole('button', { name: 'Repro ↓' }));
    const incidentDrawer = screen.getByTestId('incident-drawer-inc-500');
    expect(incidentDrawer).toHaveTextContent('Repro Fork Reclaimed (fork-inc-500)');
    expect(
      within(incidentDrawer).queryByRole('button', { name: /Inspect Repro Fork/i })
    ).not.toBeInTheDocument();
  });

  it('adversarial: Command Palette profile jump exits Portfolio mode and Receipt Modal shows visible inline copy feedback + toast', async () => {
    const snap = createRichJourneySnapshot();
    // Add a second profile + portfolio aggregate so Portfolio mode toggle is active
    const profiles = snap.feature_profiles ?? [];
    const secondProfile = structuredClone(profiles[0]);
    secondProfile.profile_id = 'prof-pay-02';
    secondProfile.feature_name = 'Adaptive Batch Compressor';
    secondProfile.created_at_utc = '2026-12-08T11:00:00Z';
    profiles.push(secondProfile);
    const dist = (val: number) => ({
      count: 2,
      min: val,
      p50: val,
      mean: val,
      p95: val,
      max: val,
      std_dev: 0,
      sum: val * 2,
    });
    snap.feature_aggregate = {
      app_name: 'payments-api',
      total_features: 2,
      verified_receipts_count: 2,
      ship_ready_count: 2,
      review_perf_count: 0,
      blocked_regression_count: 0,
      ship_ready_pct: 100,
      review_perf_pct: 0,
      blocked_regression_pct: 0,
      total_requests_measured: 4400,
      total_errors_observed: 0,
      aggregate_error_rate_pct: 0,
      total_endpoints_added: 0,
      total_endpoints_changed: 2,
      total_endpoints_regressed: 0,
      p50_delta_ms: dist(-2.1),
      p95_delta_ms: dist(-4.0),
      p99_delta_ms: dist(-8.0),
      p99_delta_pct: dist(-25.0),
      rps_delta_pct: dist(24.4),
      candidate_p50_ms: dist(6.1),
      candidate_p95_ms: dist(15.0),
      candidate_p99_ms: dist(24.0),
      candidate_rps: dist(1120),
      candidate_rss_mb: dist(196),
      peak_rss_delta_mb: dist(-14),
      build_duration_ms: dist(0),
      build_duration_delta_ms: dist(0),
      fork_latency_ms: dist(11),
      prod_aws_monthly_usd: dist(63),
      prod_vercel_monthly_usd: dist(192),
      prod_savings_usd: dist(129),
      prod_cost_delta_usd: dist(-18),
      tiers: [],
      endpoints: [],
      features: [
        {
          index: 1,
          profile_id: 'prof-pay-01',
          feature_name: 'Zero-Copy Ledger Cache',
          baseline_ref: 'main@1111111',
          candidate_ref: 'feat/cache@2222222',
          verdict: 'ship_ready',
          receipt_verified: true,
          baseline_requests: 2000,
          candidate_requests: 2200,
          baseline_p50_ms: 8.2,
          candidate_p50_ms: 6.1,
          p50_delta_ms: -2.1,
          baseline_p95_ms: 19,
          candidate_p95_ms: 15,
          p95_delta_ms: -4,
          baseline_p99_ms: 32,
          candidate_p99_ms: 24,
          p99_delta_ms: -8,
          p99_delta_pct: -25,
          baseline_rps: 900,
          candidate_rps: 1120,
          rps_delta_pct: 24.4,
          baseline_rss_mb: 210,
          candidate_rss_mb: 196,
          peak_rss_delta_mb: -14,
          build_duration_ms: 0,
          build_duration_delta_ms: 0,
          fork_latency_ms: 11,
          candidate_error_rate_pct: 0,
          prod_aws_monthly_usd: 63,
          prod_vercel_monthly_usd: 192,
          prod_savings_usd: 129,
          prod_savings_pct: 67.2,
          prod_cost_delta_usd: -18,
          endpoints_added: 0,
          endpoints_changed: 1,
          endpoints_regressed: 0,
        },
        {
          index: 2,
          profile_id: 'prof-pay-02',
          feature_name: 'Adaptive Batch Compressor',
          baseline_ref: 'main@1111111',
          candidate_ref: 'feat/cache@2222222',
          verdict: 'ship_ready',
          receipt_verified: true,
          baseline_requests: 2000,
          candidate_requests: 2200,
          baseline_p50_ms: 8.2,
          candidate_p50_ms: 6.1,
          p50_delta_ms: -2.1,
          baseline_p95_ms: 19,
          candidate_p95_ms: 15,
          p95_delta_ms: -4,
          baseline_p99_ms: 32,
          candidate_p99_ms: 24,
          p99_delta_ms: -8,
          p99_delta_pct: -25,
          baseline_rps: 900,
          candidate_rps: 1120,
          rps_delta_pct: 24.4,
          baseline_rss_mb: 210,
          candidate_rss_mb: 196,
          peak_rss_delta_mb: -14,
          build_duration_ms: 0,
          build_duration_delta_ms: 0,
          fork_latency_ms: 11,
          candidate_error_rate_pct: 0,
          prod_aws_monthly_usd: 63,
          prod_vercel_monthly_usd: 192,
          prod_savings_usd: 129,
          prod_savings_pct: 67.2,
          prod_cost_delta_usd: -18,
          endpoints_added: 0,
          endpoints_changed: 1,
          endpoints_regressed: 0,
        },
      ],
      fastest_feature_id: 'prof-pay-01',
      heaviest_regression_id: null,
      lowest_cost_feature_id: 'prof-pay-01',
      precision_verified: true,
      invariants_checked: 12,
    };
    stubConsoleFetch(snap);
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText: vi.fn(async () => {}) },
    });

    render(<App />);
    await waitFor(() => {
      // Defaults to focused Single Feature Compare; switch to Portfolio view to test Command Palette exit!
      expect(screen.getByTestId('back-to-portfolio-btn')).toBeInTheDocument();
    });
    fireEvent.click(screen.getByTestId('back-to-portfolio-btn'));
    expect(screen.getByTestId('feature-portfolio-view')).toBeInTheDocument();

    // Open Command Palette and jump to Zero-Copy Ledger Cache -> MUST exit Portfolio mode into Single Feature Inspector!
    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'Zero-Copy Ledger Cache' },
    });
    fireEvent.click(screen.getByRole('option', { name: /Zero-Copy Ledger Cache/i }));

    await waitFor(() => {
      expect(screen.queryByTestId('feature-portfolio-view')).not.toBeInTheDocument();
      expect(screen.getByTestId('endpoint-diff-explorer')).toBeInTheDocument();
    });

    // Open DSSE Receipt Modal and click Copy SHA-256 -> inline button confirmation + floating toast!
    fireEvent.click(screen.getByRole('button', { name: /Ed25519 DSSE Verified \(rcpt-501\)/i }));
    const receiptModal = screen.getByTestId('dsse-receipt-modal');
    fireEvent.click(within(receiptModal).getByRole('button', { name: 'Copy SHA-256' }));
    await waitFor(() => {
      expect(within(receiptModal).getByRole('button', { name: 'Copied SHA-256 ✓' })).toBeInTheDocument();
      expect(screen.getByTestId('console-toast')).toHaveTextContent('Copied SHA-256');
    });
  });

  it('adversarial: LatencyComparisonChart click pins tooltip and LiveForkTopologyGraph GOLDEN SNAPSHOT node is inspectable', async () => {
    const snap = createRichJourneySnapshot();
    stubConsoleFetch(snap);

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    // Click P99 bar group in LatencyComparisonChart -> pins tooltip & marks aria-pressed="true"
    const latencyChart = screen.getByTestId('latency-comparison-chart');
    const p99Group = within(latencyChart).getByRole('button', { name: /P99:/i });
    fireEvent.click(p99Group);
    expect(p99Group).toHaveAttribute('aria-pressed', 'true');
    expect(within(latencyChart).getByTestId('latency-chart-tooltip')).toHaveTextContent('P99');
    expect(within(latencyChart).getByTestId('latency-chart-tooltip')).toHaveTextContent('32.0ms');

    // Go to System Forks and click GOLDEN SNAPSHOT root node -> updates inspector with SOURCE path
    fireEvent.click(screen.getByRole('tab', { name: 'System Forks' }));
    const topology = screen.getByTestId('live-fork-topology-graph');
    const goldenNode = within(topology).getByRole('button', { name: /Golden Snapshot/i });
    fireEvent.click(goldenNode);
    expect(goldenNode).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('live-fork-inspector')).toHaveTextContent(/SOURCE:\s*\/golden\/main/);
  });

  it('adversarial: PromQL helpers safely escape label values and insert valid label matchers', () => {
    expect(escapePromqlLabelValue('api"injected\\n\nline')).toBe('api\\"injected\\\\n\\nline');

    // Existing selector with matcher -> inserts inside braces
    expect(
      insertPromqlLabelMatcher('sum(rate(http_requests_total{service="pay"}[5m]))', 'route')
    ).toBe('sum(rate(http_requests_total{service="pay",route=~".+"}[5m]))');

    // Idempotent if label already present
    expect(
      insertPromqlLabelMatcher('http_requests_total{service="pay",route=~".+"}', 'route')
    ).toBe('http_requests_total{service="pay",route=~".+"}');

    // Bare metric without braces -> wraps cleanly
    expect(insertPromqlLabelMatcher('http_requests_total', 'status')).toBe(
      'http_requests_total{status=~".+"}'
    );
  });
});
