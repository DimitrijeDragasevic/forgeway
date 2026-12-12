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
      verdict: 'ship_ready',
      summary:
        'P99 dropped 24.2% (-9.3ms) and RPS rose 26.1% while halving SQL read volume.',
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
        headroom_pct: 95,
        rationale: 'Single Graviton t4g.nano + pg-micro-ebs.',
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
        headroom_pct: 88,
        rationale: 'Right-sized t4g.micro + db.t4g.micro.',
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
        headroom_pct: 74,
        rationale: '2x t4g.small + db.t4g.small sized from 232 MB runtime RSS.',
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
        headroom_pct: 58,
        rationale: 'Dedicated Graviton c7g.medium fleet sustains 30k RPM bursts.',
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

describe('Measure View (FeatureProfileView) & Frontend Verification', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('renders Measure test-breakdown cards (Tested, Why, Benefit), SVG diff charts, endpoint filters, and cost-free capacity sizing table', () => {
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

    const { container } = render(<FeatureProfileView profiles={[profileB, profileA]} />);

    // Defaults to profileB (first in array passed directly to FeatureProfileView); switch or check
    fireEvent.change(screen.getByLabelText('Select feature profile'), {
      target: { value: 'prof-checkout-v2-001' },
    });

    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Ship Ready');
    expect(screen.getByText(/Ed25519 DSSE Verified \(rcpt-prof-001\)/)).toBeInTheDocument();

    // Concise Test & Proof Matrix: Tested / Why / Benefit
    const matrix = screen.getByTestId('measure-tests-matrix');
    expect(within(matrix).getByTestId('measure-test-http-latency')).toHaveTextContent(
      'Prevents tail-latency & 5xx regressions'
    );
    expect(within(matrix).getByTestId('measure-test-sql-guard')).toHaveTextContent(
      'Detects N+1 query growth early'
    );
    expect(within(matrix).getByTestId('measure-test-sandbox-oom')).toHaveTextContent(
      'Proves container fits memory without OOM'
    );

    // Headline Delta Strip
    const deltaStrip = screen.getByTestId('measure-delta-strip');
    expect(deltaStrip).toHaveTextContent('29.1ms');
    expect(deltaStrip).toHaveTextContent('1,185 req/s');
    expect(deltaStrip).toHaveTextContent('232.0 MB');
    expect(deltaStrip).toHaveTextContent('16.90s');

    // Hardware & Emulated Target Context
    expect(screen.getByTestId('hardware-telemetry-card')).toHaveTextContent('Apple M3 Max');
    const sandboxBanner = screen.getByTestId('emulated-target-banner');
    expect(sandboxBanner).toHaveTextContent('aws-fargate-nano');
    expect(sandboxBanner).toHaveTextContent('0.5 vCPU / 512 MiB');
    expect(sandboxBanner).toHaveTextContent('process-heap-and-thread-cap');
    expect(sandboxBanner).toHaveTextContent('45.3%');
    expect(sandboxBanner).toHaveTextContent('OOM Safe');

    // Precision SVG Charts & CI Waterfall
    expect(screen.getByTestId('latency-comparison-chart').querySelector('svg')).toBeInTheDocument();
    expect(screen.getByTestId('build-profile-chart')).toHaveTextContent('16.90s');
    const waterfall = screen.getByTestId('ci-waterfall-chart');
    expect(waterfall).toHaveTextContent('4/4 passed');
    expect(waterfall).toHaveTextContent('Tri-Fork HTTP Replay');

    // Endpoint Diff Explorer: filter Added, Changed, Regressed + search
    const explorer = screen.getByTestId('endpoint-diff-explorer');
    expect(explorer).toHaveTextContent('/api/v1/ledger/cache-stats');
    expect(explorer).toHaveTextContent('404 → 200');

    fireEvent.click(within(explorer).getByRole('button', { name: /Added/i }));
    expect(explorer).toHaveTextContent('/api/v1/ledger/cache-stats');
    expect(explorer).not.toHaveTextContent('/api/v1/health');

    fireEvent.click(within(explorer).getByRole('button', { name: /Changed/i }));
    expect(explorer).toHaveTextContent('/api/v1/checkout');
    fireEvent.click(within(explorer).getByRole('button', { name: 'Diff' }));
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

    // Machine & Database Capacity Sizing Table (zero dollar/Vercel pricing columns)
    const sizingTable = screen.getByTestId('machine-sizing-table');
    expect(sizingTable).toHaveTextContent('t4g.small ×2');
    expect(sizingTable).toHaveTextContent('4 vCPU · 4 GiB');
    expect(sizingTable).toHaveTextContent('db.t4g.small');
    expect(sizingTable).toHaveTextContent('c7g.medium ×4');
    expect(sizingTable).toHaveTextContent('30,000 rpm');
    expect(container.textContent).not.toContain('Vercel');
    expect(sizingTable.textContent).not.toContain('$');

    // Switch to second profile
    fireEvent.change(screen.getByLabelText('Select feature profile'), {
      target: { value: 'prof-search-002' },
    });
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Review Perf');
  });

  it('renders Near OOM badge when emulated target memory utilization exceeds safety threshold', () => {
    const tightProfile = makeSampleProfile({
      emulated_target: {
        preset_name: 'edge-fn-512',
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
    expect(banner).toHaveTextContent('edge-fn-512');
    expect(banner).toHaveTextContent('lima-vm-cgroup-v2');
    expect(banner).toHaveTextContent('91.8%');
    expect(banner).toHaveTextContent('Near OOM');
    expect(screen.getByTestId('measure-test-sandbox-oom')).toHaveTextContent('FAIL');
  });

  it('renders honest em-dash in ProofRunsView when telemetry metrics are omitted', () => {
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
    expect(screen.queryByText('0.0ms')).not.toBeInTheDocument();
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

    // Auto-focuses Measure when feature_profiles exist and active_forks is empty
    await waitFor(() => {
      expect(screen.getByText(/Feature X: Zero-Copy Ledger Cache/)).toBeInTheDocument();
    });

    const initialCount = snapshotFetchCount;
    const tokenInput = screen.getByLabelText('Bearer token');
    fireEvent.change(tokenInput, { target: { value: 't' } });
    fireEvent.change(tokenInput, { target: { value: 'to' } });
    fireEvent.change(tokenInput, { target: { value: 'tok' } });
    fireEvent.change(tokenInput, { target: { value: 'token-final' } });
    expect(snapshotFetchCount).toBe(initialCount);

    await waitFor(
      () => {
        expect(snapshotFetchCount).toBe(initialCount + 1);
      },
      { timeout: 1500 }
    );

    const shell = container.querySelector('.console-shell');
    expect(shell).toHaveAttribute('data-theme', 'dark');
    fireEvent.click(screen.getByRole('button', { name: 'Switch to Light Theme' }));
    expect(shell).toHaveAttribute('data-theme', 'light');

    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    expect(screen.getByRole('dialog', { name: 'Command Palette' })).toBeInTheDocument();
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'Fork' },
    });
    fireEvent.click(screen.getByRole('option', { name: /Navigation.*Fork/i }));
    expect(screen.getByText('No active CoW system forks.')).toBeInTheDocument();
  });

  it('keeps ApprovalsView free of org/repo inputs, auto-discovers PRs from active CoW forks, and makes ObservabilityView reactive to snapshot service updates', () => {
    render(
      <ApprovalsView
        projectName="orders-api"
        changelog={[]}
        activeForks={[
          {
            fork_id: 'fork-pr-142',
            created_at_utc: '2026-12-10T12:00:00Z',
            source_dir: '/golden/main',
            fork_dir: '/forks/fork-pr-142',
            backend_used: 'apfs_clone',
            duration_ms: 9,
            physical_delta_bytes: 16384,
            logical_bytes: 536870912,
            db_port: 15432,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: null,
            masking: null,
          },
          {
            fork_id: 'fork-pr-143',
            created_at_utc: '2026-12-10T12:01:00Z',
            source_dir: '/golden/main',
            fork_dir: '/forks/fork-pr-143',
            backend_used: 'apfs_clone',
            duration_ms: 10,
            physical_delta_bytes: 16384,
            logical_bytes: 536870912,
            db_port: 15433,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: null,
            masking: null,
          },
        ]}
        onSubmitApproval={() => {}}
      />
    );
    expect(screen.queryByLabelText('Repository')).toBeNull();
    expect(screen.getByTestId('project-pr-list')).toHaveTextContent('PR #142');
    expect(screen.getByTestId('project-pr-list')).toHaveTextContent('PR #143');
    expect(screen.getByTestId('selected-pr-inspector')).toHaveTextContent('Awaiting Sign-Off');

    fireEvent.click(screen.getByTestId('toggle-custom-pr-btn'));
    expect(screen.queryByLabelText('Repository')).toBeNull();
    expect((screen.getByLabelText('PR Number') as HTMLInputElement).value).toBe('');
    expect((screen.getByLabelText('Commit SHA') as HTMLInputElement).value).toBe('');

    const { rerender } = render(
      <ObservabilityView dashboards={[]} defaultService="orders-api" />
    );
    expect(screen.getByTestId('promql-preview')).toHaveTextContent('service="orders-api"');

    rerender(<ObservabilityView dashboards={[]} defaultService="billing-api" />);
    expect(screen.getByTestId('promql-preview')).toHaveTextContent('service="billing-api"');
  });

  it('opens Test Source & Fork Replay Workbench on test card or CI stage click, replays on fork, and omits fake 0.00ms/external build rows', async () => {
    const replayRequests: unknown[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url.startsWith('/api/v1/tests/source?')) {
          return new Response(
            JSON.stringify({
              test_id: 'http-latency',
              test_name: 'HTTP Workload',
              file_path: 'harness/suites/checkout_latency.rs',
              start_line: 42,
              language: 'rust',
              source_code: '#[test]\nfn check_p99_budget() {\n    assert!(p99_ms < 35.0);\n}',
              cli_command: 'cargo test -p harness check_p99_budget',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        if (url === '/api/v1/tests/replay' && init?.method === 'POST') {
          const body = typeof init.body === 'string' ? JSON.parse(init.body) : {};
          replayRequests.push(body);
          return new Response(
            JSON.stringify({
              test_id: body.test_id,
              test_name: body.test_name,
              fork_id: body.fork_id,
              session_id: body.session_id,
              passed: true,
              duration_ms: 38.4,
              executed_at_utc: '2026-12-12T02:10:00Z',
              cli_command: 'makefast replay --fork fork-pr-142',
              assertions: [
                {
                  check: 'p99 tail latency <= 35ms',
                  passed: true,
                  detail: 'measured 29.1ms (-24.2%)',
                },
              ],
              output_log: 'Replayed 5,600 requests against fork-pr-142 (:15432) -> 0 errors',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    const externalBuildProfile = makeSampleProfile({
      baseline_build: {
        label: 'baseline',
        command: '(external)',
        duration_ms: 1840,
        peak_rss_mb: 248.0,
        cpu_user_ms: 0,
        cpu_sys_ms: 0,
        exit_code: 0,
        succeeded: true,
      },
      candidate_build: {
        label: 'candidate',
        command: '(external)',
        duration_ms: 1290,
        peak_rss_mb: 232.0,
        cpu_user_ms: 0,
        cpu_sys_ms: 0,
        exit_code: 0,
        succeeded: true,
      },
    });

    render(
      <FeatureProfileView
        profiles={[externalBuildProfile]}
        activeForks={[
          {
            fork_id: 'fork-pr-142',
            created_at_utc: '2026-12-12T02:00:00Z',
            source_dir: '/golden/main',
            fork_dir: '/forks/fork-pr-142',
            backend_used: 'apfs_clone',
            duration_ms: 10,
            physical_delta_bytes: 16384,
            logical_bytes: 536870912,
            db_port: 15432,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: null,
            masking: null,
          },
        ]}
        bearerToken="tok-replay-1"
      />
    );

    // Compact LatencyComparisonChart viewBox (760x172)
    const latSvg = screen.getByTestId('latency-comparison-chart').querySelector('svg')!;
    expect(latSvg.getAttribute('viewBox')).toBe('0 0 760 172');
    expect(latSvg.classList.contains('latency-compact-svg')).toBe(true);

    // BuildProfileChart omits fake 0.00ms CPU row and duplicate external Compiler Peak RSS, and formats '(external)' cleanly
    const buildCard = screen.getByTestId('build-profile-chart');
    expect(buildCard).not.toHaveTextContent('CPU Time (User + Sys)');
    expect(buildCard).not.toHaveTextContent('Compiler Peak RSS');
    expect(buildCard).toHaveTextContent('Recorded build timing');
    expect(screen.getByTestId('measure-test-build-speed')).toHaveTextContent(
      'Recorded build timing'
    );

    // CiWaterfallChart shows Pipeline Critical-Path & Gate Breakdown + Bottleneck badge
    const waterfall = screen.getByTestId('ci-waterfall-chart');
    expect(waterfall).toHaveTextContent('Pipeline Critical-Path & Gate Breakdown');
    expect(waterfall).toHaveTextContent('Bottleneck · 78%');
    expect(waterfall).toHaveTextContent('CoW Clone');
    expect(waterfall).toHaveTextContent('L7 Tri-Fork Replay');

    // Click HTTP Workload test card -> opens Test Source & Fork Replay Workbench
    fireEvent.click(screen.getByTestId('measure-test-http-latency'));
    expect(screen.getByTestId('test-code-replay-workbench')).toBeInTheDocument();

    await waitFor(() => {
      expect(screen.getByTestId('test-source-viewer')).toHaveTextContent(
        'harness/suites/checkout_latency.rs:42'
      );
    });
    expect(screen.getByTestId('test-source-viewer')).toHaveTextContent('check_p99_budget');
    expect(screen.getByLabelText('Target fork')).toHaveTextContent(
      'fork-pr-142 (PostgreSQL :15432)'
    );

    // Execute live replay on fork
    fireEvent.click(screen.getByTestId('run-test-replay-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('test-replay-result')).toHaveTextContent('PASSED');
    });
    expect(screen.getByTestId('test-replay-result')).toHaveTextContent(
      'p99 tail latency <= 35ms'
    );
    expect(screen.getByTestId('test-replay-result')).toHaveTextContent(
      'Replayed 5,600 requests against fork-pr-142'
    );
    expect(replayRequests).toHaveLength(1);
    expect(replayRequests[0]).toMatchObject({
      test_id: 'http-latency',
      fork_id: 'fork-pr-142',
    });

    // Clicking Code & Replay on a CI stage switches workbench to that CI gate
    fireEvent.click(
      within(waterfall).getByRole('button', { name: 'Code & Replay for Tri-Fork HTTP Replay' })
    );
    expect(screen.getByTestId('test-fork-replay-panel')).toHaveTextContent(
      'Replay "Tri-Fork HTTP Replay" on CoW Fork'
    );
  });
});
