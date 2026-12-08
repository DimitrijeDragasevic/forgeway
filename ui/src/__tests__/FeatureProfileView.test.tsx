import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ApprovalsView } from '../components/ApprovalsView';
import { FeatureProfileView } from '../components/FeatureProfileView';
import { ObservabilityView } from '../components/ObservabilityView';
import { ProofRunsView } from '../components/ProofRunsView';
import type {
  ConsoleExtendedSnapshot,
  FeatureComparisonProfile,
  ProofRunSummary,
} from '../types';

function makeSampleProfile(
  overrides: Partial<FeatureComparisonProfile> = {}
): FeatureComparisonProfile {
  return {
    profile_id: 'prof-checkout-v2-001',
    created_at_utc: '2026-12-07T19:45:00Z',
    app_name: 'checkout-service',
    feature_name: 'Feature X: Zero-Copy Ledger Cache',
    baseline_ref: 'main@a1b2c3d',
    candidate_ref: 'feat/ledger-cache@e4f5a6b',
    fork_latency_ms: 11,
    hardware: {
      hostname: 'm3-max-workstation.local',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M3 Max',
      physical_cores: 16,
      logical_cores: 16,
      total_ram_gib: 64.0,
      available_ram_gib: 42.5,
      disk_total_gib: 1000.0,
      disk_free_gib: 620.0,
      load_avg_1m: 1.42,
      load_avg_5m: 1.28,
      load_avg_15m: 1.15,
      compute_power_index: 3.25,
      machine_tier: 'workstation',
    },
    baseline_build: {
      label: 'baseline',
      command: 'cargo build --release -p checkout-service',
      duration_ms: 18400,
      peak_rss_mb: 1420.5,
      cpu_user_ms: 42100,
      cpu_sys_ms: 3100,
      exit_code: 0,
      succeeded: true,
      artifact_size_bytes: 28_311_552,
    },
    candidate_build: {
      label: 'candidate',
      command: 'cargo build --release -p checkout-service',
      duration_ms: 16900,
      peak_rss_mb: 1380.0,
      cpu_user_ms: 39200,
      cpu_sys_ms: 2850,
      exit_code: 0,
      succeeded: true,
      artifact_size_bytes: 27_900_000,
    },
    baseline_workload: {
      label: 'baseline',
      origin: 'http://127.0.0.1:18080',
      total_requests: 5000,
      total_errors: 0,
      error_rate: 0.0,
      p50_ms: 11.2,
      p95_ms: 24.8,
      p99_ms: 38.4,
      max_ms: 62.0,
      throughput_rps: 940.0,
      peak_rss_mb: 248.0,
      estimated_cpu_cores_used: 1.65,
      sql_queries_total: 12000,
      endpoints: [
        {
          method: 'GET',
          path: '/api/v1/health',
          requests: 1000,
          errors: 0,
          status_codes: { '200': 1000 },
          min_ms: 0.8,
          p50_ms: 1.4,
          p90_ms: 2.1,
          p95_ms: 2.6,
          p99_ms: 3.4,
          max_ms: 6.1,
          rps: 250.0,
          avg_bytes: 128,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: false,
          json_diff_summary: null,
        },
        {
          method: 'POST',
          path: '/api/v1/checkout',
          requests: 2500,
          errors: 0,
          status_codes: { '200': 2500 },
          min_ms: 4.5,
          p50_ms: 12.6,
          p90_ms: 22.0,
          p95_ms: 27.5,
          p99_ms: 41.2,
          max_ms: 62.0,
          rps: 490.0,
          avg_bytes: 1480,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: false,
          json_diff_summary: null,
        },
        {
          method: 'GET',
          path: '/api/v1/ledger/export',
          requests: 1500,
          errors: 0,
          status_codes: { '200': 1500 },
          min_ms: 6.0,
          p50_ms: 14.0,
          p90_ms: 21.0,
          p95_ms: 25.0,
          p99_ms: 32.0,
          max_ms: 48.0,
          rps: 200.0,
          avg_bytes: 4096,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: false,
          json_diff_summary: null,
        },
      ],
    },
    candidate_workload: {
      label: 'candidate',
      origin: 'http://127.0.0.1:18081',
      total_requests: 5600,
      total_errors: 0,
      error_rate: 0.0,
      p50_ms: 8.9,
      p95_ms: 19.6,
      p99_ms: 29.1,
      max_ms: 49.5,
      throughput_rps: 1185.0,
      peak_rss_mb: 232.0,
      estimated_cpu_cores_used: 1.32,
      sql_queries_total: 6400,
      endpoints: [
        {
          method: 'GET',
          path: '/api/v1/health',
          requests: 1000,
          errors: 0,
          status_codes: { '200': 1000 },
          min_ms: 0.7,
          p50_ms: 1.3,
          p90_ms: 2.0,
          p95_ms: 2.4,
          p99_ms: 3.2,
          max_ms: 5.8,
          rps: 255.0,
          avg_bytes: 128,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: false,
          json_diff_summary: null,
        },
        {
          method: 'POST',
          path: '/api/v1/checkout',
          requests: 2500,
          errors: 0,
          status_codes: { '200': 2500 },
          min_ms: 3.1,
          p50_ms: 9.2,
          p90_ms: 16.4,
          p95_ms: 19.8,
          p99_ms: 28.4,
          max_ms: 44.0,
          rps: 590.0,
          avg_bytes: 1560,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: true,
          json_diff_summary: '+$.cache_hit: true; ~$.ledger_version: 1 -> 2',
        },
        {
          method: 'GET',
          path: '/api/v1/ledger/export',
          requests: 1500,
          errors: 0,
          status_codes: { '200': 1500 },
          min_ms: 9.0,
          p50_ms: 22.0,
          p90_ms: 38.0,
          p95_ms: 44.0,
          p99_ms: 54.0,
          max_ms: 78.0,
          rps: 180.0,
          avg_bytes: 4096,
          baseline_status: 200,
          candidate_status: 200,
          body_changed: false,
          json_diff_summary: null,
        },
        {
          method: 'GET',
          path: '/api/v1/ledger/cache-stats',
          requests: 600,
          errors: 0,
          status_codes: { '200': 600 },
          min_ms: 0.9,
          p50_ms: 1.8,
          p90_ms: 2.9,
          p95_ms: 3.4,
          p99_ms: 4.2,
          max_ms: 7.0,
          rps: 160.0,
          avg_bytes: 512,
          baseline_status: 404,
          candidate_status: 200,
          body_changed: true,
          json_diff_summary: 'New route returning hit_ratio, entries, and rss_bytes',
        },
      ],
    },
    delta: {
      p50_delta_ms: -2.3,
      p95_delta_ms: -5.2,
      p99_delta_ms: -9.3,
      p99_delta_pct: -24.2,
      rps_delta_pct: 26.1,
      error_rate_delta: 0.0,
      build_duration_delta_ms: -1500,
      build_duration_delta_pct: -8.2,
      peak_rss_delta_mb: -16.0,
      sql_queries_delta: -5600,
      endpoints_added: 1,
      endpoints_changed: 1,
      endpoints_regressed: 1,
      prod_monthly_cost_delta_usd: -96.4,
      verdict: 'ship_ready',
      summary:
        'P99 dropped 24.2% (-9.3ms) and RPS rose 26.1% while halving SQL read volume; saves $96.40/mo in Production 1x.',
    },
    recommendations: [
      {
        tier_name: 'Dev / Preview',
        target_rpm: 300,
        compute_instance: 't4g.nano',
        compute_vcpus: 2,
        compute_ram_gib: 0.5,
        replicas: 1,
        database_instance: 'pg-micro-ebs',
        ci_runner_class: 'arm64-2vcpu',
        projected_ci_build_secs: 54.9,
        projected_p99_ms: 31.2,
        monthly_compute_usd: 3.4,
        monthly_database_usd: 4.5,
        monthly_ci_usd: 0.32,
        monthly_storage_egress_usd: 0.85,
        monthly_total_usd: 9.07,
        baseline_monthly_total_usd: 9.07,
        monthly_delta_usd: 0.0,
        vercel_equivalent_monthly_usd: 22.14,
        aws_savings_vs_vercel_usd: 13.07,
        aws_savings_vs_vercel_pct: 59.03,
        headroom_pct: 95,
        rationale: 'Single Graviton t4g.nano + pg-micro-ebs saves 59% vs Vercel Pro.',
      },
      {
        tier_name: 'Staging',
        target_rpm: 1500,
        compute_instance: 't4g.micro',
        compute_vcpus: 2,
        compute_ram_gib: 1,
        replicas: 1,
        database_instance: 'db.t4g.micro',
        ci_runner_class: 'arm64-4vcpu',
        projected_ci_build_secs: 32.1,
        projected_p99_ms: 29.8,
        monthly_compute_usd: 6.8,
        monthly_database_usd: 12.4,
        monthly_ci_usd: 0.95,
        monthly_storage_egress_usd: 2.55,
        monthly_total_usd: 22.7,
        baseline_monthly_total_usd: 26.2,
        monthly_delta_usd: -3.5,
        vercel_equivalent_monthly_usd: 58.27,
        aws_savings_vs_vercel_usd: 35.57,
        aws_savings_vs_vercel_pct: 61.04,
        headroom_pct: 88,
        rationale: 'Right-sized t4g.micro + db.t4g.micro handles pre-release soak tests at 61% lower cost than Vercel + Neon Launch.',
      },
      {
        tier_name: 'Production 1x',
        target_rpm: 6000,
        compute_instance: 't4g.small',
        compute_vcpus: 2,
        compute_ram_gib: 2,
        replicas: 2,
        database_instance: 'db.t4g.small',
        ci_runner_class: 'arm64-4vcpu',
        projected_ci_build_secs: 21.4,
        projected_p99_ms: 28.9,
        monthly_compute_usd: 27.2,
        monthly_database_usd: 24.8,
        monthly_ci_usd: 2.1,
        monthly_storage_egress_usd: 10.25,
        monthly_total_usd: 64.35,
        baseline_monthly_total_usd: 77.95,
        monthly_delta_usd: -13.6,
        vercel_equivalent_monthly_usd: 192.56,
        aws_savings_vs_vercel_usd: 128.21,
        aws_savings_vs_vercel_pct: 66.58,
        headroom_pct: 74,
        rationale:
          '2x t4g.small + db.t4g.small sized from 232 MB runtime RSS — saves $128.21/mo (67%) vs Vercel Pro + Neon Scale.',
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
        projected_ci_build_secs: 14.2,
        projected_p99_ms: 36.4,
        monthly_compute_usd: 118.0,
        monthly_database_usd: 49.6,
        monthly_ci_usd: 3.4,
        monthly_storage_egress_usd: 36.5,
        monthly_total_usd: 207.5,
        baseline_monthly_total_usd: 237.0,
        monthly_delta_usd: -29.5,
        vercel_equivalent_monthly_usd: 626.69,
        aws_savings_vs_vercel_usd: 419.19,
        aws_savings_vs_vercel_pct: 66.89,
        headroom_pct: 58,
        rationale: 'Dedicated Graviton c7g.medium fleet sustains 30k RPM bursts at 67% lower cost than Vercel Team + Neon Business.',
      },
    ],
    ci_steps: [
      {
        name: 'CoW Fork Provision',
        status: 'passed',
        duration_ms: 11,
        detail: 'APFS clone of 2.4 GiB golden snapshot',
      },
      {
        name: 'Cargo Release Build',
        status: 'passed',
        duration_ms: 16900,
        detail: '0 warnings, artifact 26.6 MiB',
      },
      {
        name: 'Tri-Fork HTTP Replay',
        status: 'passed',
        duration_ms: 4820,
        detail: '5,600 requests replayed with 0 5xx errors',
      },
      {
        name: 'DSSE Ed25519 Attestation',
        status: 'passed',
        duration_ms: 14,
        detail: 'Signed receipt rcpt-prof-001 verified',
      },
    ],
    receipt_id: 'rcpt-prof-001',
    receipt_verified: true,
    emulated_target: {
      preset_name: 'aws-fargate-nano',
      target_vcpus: 0.5,
      target_ram_mb: 512,
      enforcement_mode: 'process-heap-and-thread-cap',
      enforced: true,
      oom_safe: true,
      memory_utilization_pct: 45.3,
      notes: 'Runtime heap and worker-thread caps applied for 0.50 vCPU / 512 MiB target.',
    },
    ...overrides,
  };
}

describe('FeatureProfileView & Frontend Audit Fixes', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('renders full FeatureComparisonProfile with hardware specs, SVG charts, CI waterfall, endpoint diff filtering, and interactive 4-tier AWS studio', () => {
    const profileA = makeSampleProfile();
    const profileB = makeSampleProfile({
      profile_id: 'prof-search-002',
      created_at_utc: '2026-12-06T12:00:00Z',
      app_name: 'search-indexer',
      feature_name: 'Feature Y: BM25 SIMD',
      delta: {
        ...profileA.delta,
        verdict: 'review_perf',
        summary: 'Throughput improved but p99 tail rose slightly on wildcard queries.',
      },
    });

    render(<FeatureProfileView profiles={[profileB, profileA]} />);

    // Defaults to newest profile (profileA)
    expect(screen.getByText('Feature X: Zero-Copy Ledger Cache')).toBeInTheDocument();
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Ship Ready');
    expect(screen.getByText(/Ed25519 DSSE Verified \(rcpt-prof-001\)/)).toBeInTheDocument();

    // 4 Headline Delta Metric Cards
    expect(screen.getByTestId('metric-p99')).toHaveTextContent('29.1ms');
    expect(screen.getByTestId('metric-rps')).toHaveTextContent('1,185 req/s');
    expect(screen.getByTestId('metric-build')).toHaveTextContent('16.90s');
    const metricCost = screen.getByTestId('metric-cost');
    expect(metricCost).toHaveTextContent('$64.35');
    expect(metricCost).toHaveTextContent('t4g.small ×2 + db.t4g.small');
    expect(screen.getByTestId('vercel-savings-badge')).toHaveTextContent(
      'Save 66.6% vs Vercel ($192.56/mo)'
    );

    // Host Hardware Telemetry Card + Target Sandbox Emulation Banner
    const hwCard = screen.getByTestId('hardware-telemetry-card');
    expect(hwCard).toHaveTextContent('Apple M3 Max');
    expect(hwCard).toHaveTextContent('16P / 16L cores');
    expect(hwCard).toHaveTextContent('3.25x vs AWS m7g.xlarge');
    expect(hwCard).toHaveTextContent('21.5 / 64.0 GiB');
    expect(hwCard).toHaveTextContent('620.0 / 1000.0 GiB');

    const sandboxBanner = screen.getByTestId('emulated-target-banner');
    expect(sandboxBanner).toHaveTextContent('aws-fargate-nano');
    expect(sandboxBanner).toHaveTextContent('0.5 vCPU / 512 MiB');
    expect(sandboxBanner).toHaveTextContent('process-heap-and-thread-cap');
    expect(sandboxBanner).toHaveTextContent('45.3% of 512 MiB');
    expect(sandboxBanner).toHaveTextContent('OOM Safe');

    // Precision SVG Charts & CI Waterfall
    const latencyChart = screen.getByTestId('latency-comparison-chart');
    expect(latencyChart.querySelector('svg')).toBeInTheDocument();
    expect(screen.getByTestId('build-profile-chart')).toHaveTextContent('16.90s');
    const waterfall = screen.getByTestId('ci-waterfall-chart');
    expect(waterfall).toHaveTextContent('4/4 passed');
    expect(waterfall).toHaveTextContent('Tri-Fork HTTP Replay');

    // Endpoint Diff Explorer: filter Added, Changed, Regressed, Identical + inspect JSON diff
    const explorer = screen.getByTestId('endpoint-diff-explorer');
    expect(explorer).toHaveTextContent('/api/v1/ledger/cache-stats');
    expect(explorer).toHaveTextContent('404 → 200');

    fireEvent.click(within(explorer).getByRole('button', { name: /Added/i }));
    expect(explorer).toHaveTextContent('/api/v1/ledger/cache-stats');
    expect(explorer).not.toHaveTextContent('/api/v1/health');

    fireEvent.click(within(explorer).getByRole('button', { name: /Changed/i }));
    expect(explorer).toHaveTextContent('/api/v1/checkout');
    fireEvent.click(within(explorer).getByRole('button', { name: 'Inspect Diff' }));
    expect(explorer).toHaveTextContent('+$.cache_hit: true; ~$.ledger_version: 1 -> 2');

    fireEvent.click(within(explorer).getByRole('button', { name: /Regressed/i }));
    expect(explorer).toHaveTextContent('/api/v1/ledger/export');
    expect(explorer).not.toHaveTextContent('/api/v1/checkout');

    fireEvent.click(within(explorer).getByRole('button', { name: /All/i }));
    fireEvent.change(within(explorer).getByLabelText('Search endpoints'), {
      target: { value: 'health' },
    });
    expect(explorer).toHaveTextContent('/api/v1/health');
    expect(explorer).not.toHaveTextContent('/api/v1/checkout');

    // Interactive 4-Tier AWS Machine & Cost Studio + AWS vs. Vercel comparison
    const studio = screen.getByTestId('aws-cost-studio');
    const deepdive = screen.getByTestId('selected-tier-deepdive');
    expect(deepdive).toHaveTextContent('t4g.small');
    expect(deepdive).toHaveTextContent('db.t4g.small');
    expect(deepdive).toHaveTextContent('21.4s');
    expect(screen.getByTestId('cost-breakdown-bar')).toHaveTextContent('$64.35 / mo');
    const vercelStrip = screen.getByTestId('aws-vs-vercel-strip');
    expect(vercelStrip).toHaveTextContent('AWS $64.35/mo');
    expect(vercelStrip).toHaveTextContent('Vercel $192.56/mo');
    expect(vercelStrip).toHaveTextContent('Save $128.21/mo (66.6% cheaper)');
    expect(studio).toHaveTextContent('vs. Vercel');
    expect(studio).toHaveTextContent('Save $13.07 (59.0%)');

    // Switch to Peak 5x tier
    fireEvent.click(within(studio).getByRole('tab', { name: /Peak 5x/i }));
    expect(deepdive).toHaveTextContent('c7g.medium');
    expect(deepdive).toHaveTextContent('db.t4g.medium');
    expect(deepdive).toHaveTextContent('$207.50');
    expect(deepdive).toHaveTextContent('30,000 RPM');
    expect(screen.getByTestId('aws-vs-vercel-strip')).toHaveTextContent('Save $419.19/mo (66.9% cheaper)');

    // Switch between multiple feature profiles
    fireEvent.change(screen.getByLabelText('Select feature profile'), {
      target: { value: 'prof-search-002' },
    });
    expect(screen.getByText('Feature Y: BM25 SIMD')).toBeInTheDocument();
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Review Perf');
  });

  it('renders Near OOM badge when emulated target memory utilization exceeds safety threshold', () => {
    const tightProfile = makeSampleProfile({
      emulated_target: {
        preset_name: 'vercel-fn-512',
        target_vcpus: 0.5,
        target_ram_mb: 512,
        enforcement_mode: 'lima-vm-cgroup-v2',
        enforced: true,
        oom_safe: false,
        memory_utilization_pct: 91.8,
        notes: 'Hard Linux cgroup v2 CPUQuota (50%) and MemoryMax (512M) enforced inside Lima VM.',
      },
    });
    render(<FeatureProfileView profiles={[tightProfile]} />);

    const banner = screen.getByTestId('emulated-target-banner');
    expect(banner).toHaveTextContent('vercel-fn-512');
    expect(banner).toHaveTextContent('lima-vm-cgroup-v2');
    expect(banner).toHaveTextContent('91.8% of 512 MiB');
    expect(banner).toHaveTextContent('Near OOM');
  });

  it('renders honest em-dash and Not run in ProofRunsView when telemetry metrics are omitted', () => {
    const runs: ProofRunSummary[] = [
      {
        run_id: 'run-minimal-01',
        created_at_utc: '2026-12-07T20:00:00Z',
        repo: 'org/service',
        pr_number: 12,
        candidate_commit: '1234567890abcdef',
        decision: {
          effective_mode: 'ask',
          computed_risk: 'low',
          checks_passed: true,
          distinct_approver_satisfied: true,
          action: 'auto_merge_allowed',
          reasons: [],
        },
        receipt_id: null,
        tri_fork_p99_delta_ms: undefined,
        browser_diff_pixels: undefined,
      },
    ];

    render(<ProofRunsView runs={runs} />);

    expect(screen.getByText('run-minimal-01')).toBeInTheDocument();
    expect(screen.getByText('Not run')).toBeInTheDocument();
    expect(screen.queryByText('0.0ms')).not.toBeInTheDocument();
    expect(screen.queryByText('0 px (deterministic)')).not.toBeInTheDocument();
    // Both p99 delta and empty reasons render honest em-dash
    expect(screen.getAllByText('—').length).toBeGreaterThanOrEqual(2);
  });

  it('refuses fake local-pwa-push:// fallback when browser PushManager is unavailable', async () => {
    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'edge-gateway',
        approval_mode: 'ask',
        cloud: 'aws',
        public_key_hex: 'aabbccdd'.repeat(8),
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

    const postedUrls: string[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (init?.method === 'POST') {
          postedUrls.push(url);
        }
        if (url === '/api/extended-snapshot') {
          return new Response(JSON.stringify(mockSnapshot), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === '/api/push/vapid-public-key') {
          return new Response(
            JSON.stringify({
              public_key:
                'BNcRdreALRFXTkOOUHK1EtK2wtaz5Ry4YfYCA_0QTpQtUbVlUls0VJXg7A8u-Ts1XbjhazAkj7I99e8QcYP7DkM',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('edge-gateway')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Enable Push Alerts' }));

    await waitFor(() => {
      expect(screen.getByTestId('console-status')).toHaveTextContent(
        /Web Push unavailable: browser PushManager/i
      );
    });
    expect(postedUrls).not.toContain('/api/push/subscribe');
    expect(screen.getByText('PUSH SUBS: 0')).toBeInTheDocument();
  });

  it('debounces Bearer token keystrokes to avoid network storms and supports theme toggle + Command Palette', async () => {
    const profile = makeSampleProfile();
    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'checkout-service',
        approval_mode: 'auto',
        cloud: 'aws',
        public_key_hex: 'ffeeddcc'.repeat(8),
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
      feature_profiles: [profile],
    };

    let snapshotFetchCount = 0;
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url === '/api/extended-snapshot') {
          snapshotFetchCount += 1;
          return new Response(JSON.stringify(mockSnapshot), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    const { container } = render(<App />);

    // Auto-focuses Feature Lab when feature_profiles exist!
    await waitFor(() => {
      expect(screen.getByText('Feature X: Zero-Copy Ledger Cache')).toBeInTheDocument();
    });

    const initialCount = snapshotFetchCount;
    const tokenInput = screen.getByLabelText('Bearer token');
    // Rapid typing should NOT immediately trigger a fetch per keystroke
    fireEvent.change(tokenInput, { target: { value: 't' } });
    fireEvent.change(tokenInput, { target: { value: 'to' } });
    fireEvent.change(tokenInput, { target: { value: 'tok' } });
    fireEvent.change(tokenInput, { target: { value: 'token-final' } });
    expect(snapshotFetchCount).toBe(initialCount);

    // Wait for debounce to settle -> only 1 additional fetch
    await waitFor(
      () => {
        expect(snapshotFetchCount).toBe(initialCount + 1);
      },
      { timeout: 1500 }
    );

    // Theme toggle switches Obsidian Dark -> Alabaster Light
    const shell = container.querySelector('.console-shell');
    expect(shell).toHaveAttribute('data-theme', 'dark');
    fireEvent.click(screen.getByRole('button', { name: 'Switch to Light Theme' }));
    expect(shell).toHaveAttribute('data-theme', 'light');

    // Command Palette opens via button and jumps to System Forks
    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    expect(screen.getByRole('dialog', { name: 'Command Palette' })).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'System Forks' },
    });
    fireEvent.click(screen.getByRole('option', { name: /System Forks/i }));
    expect(screen.getByText('No active CoW system forks.')).toBeInTheDocument();
  });

  it('keeps ApprovalsView free of hardcoded fake PR defaults and makes ObservabilityView reactive to snapshot service updates', () => {
    render(<ApprovalsView changelog={[]} onSubmitApproval={() => {}} />);
    const repoInput = screen.getByLabelText('Repository') as HTMLInputElement;
    expect(repoInput.value).toBe('');
    expect(repoInput.placeholder).toBe('org/repo');

    const { rerender } = render(
      <ObservabilityView dashboards={[]} defaultService="orders-api" />
    );
    expect(screen.getByTestId('promql-preview')).toHaveTextContent('service="orders-api"');

    rerender(<ObservabilityView dashboards={[]} defaultService="billing-api" />);
    expect(screen.getByTestId('promql-preview')).toHaveTextContent('service="billing-api"');
  });
});
