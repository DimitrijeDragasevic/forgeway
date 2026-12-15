import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ApprovalsView } from '../components/ApprovalsView';
import { FeatureProfileView } from '../components/FeatureProfileView';
import { ObservabilityView } from '../components/ObservabilityView';
import { ProofRunsView } from '../components/ProofRunsView';
import type {
  AutoMeasureDiscoveryReport,
  AutoMeasureResponse,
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

    // Default Cockpit bento renders all 6 visual telemetry & integrity modules
    expect(screen.getByTestId('branch-cockpit-bento')).toBeInTheDocument();
    expect(screen.getByTestId('bento-telemetry-card')).toHaveTextContent('29.1');
    expect(screen.getByTestId('bento-log-card')).toHaveTextContent('rcpt-prof-001');

    // Switch to Checks & Tests lens -> Concise Test & Proof Matrix + Headline Delta Strip
    fireEvent.click(screen.getByTestId('lens-checks'));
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
    expect(deltaStrip).toHaveTextContent('4 routes');
    expect(deltaStrip).toHaveTextContent('232 MB RSS');
    expect(deltaStrip).toHaveTextContent('16.90s');

    // Hardware & Emulated Target Context
    expect(screen.getByTestId('hardware-telemetry-card')).toHaveTextContent('Apple M3 Max');
    const sandboxBanner = screen.getByTestId('emulated-target-banner');
    expect(sandboxBanner).toHaveTextContent('aws-fargate-nano');
    expect(sandboxBanner).toHaveTextContent('0.5 vCPU / 512 MiB');
    expect(sandboxBanner).toHaveTextContent('process-heap-and-thread-cap');
    expect(sandboxBanner).toHaveTextContent('45.3%');
    expect(sandboxBanner).toHaveTextContent('OOM Safe');

    // Checks & Tests lens (default): CI Waterfall renders cleanly
    const waterfall = screen.getByTestId('ci-waterfall-chart');
    expect(waterfall).toHaveTextContent('4/4 passed');
    expect(waterfall).toHaveTextContent('Tri-Fork HTTP Replay');

    // Performance & Build lens: Precision SVG Charts
    fireEvent.click(screen.getByTestId('lens-perf'));
    expect(screen.getByTestId('latency-comparison-chart').querySelector('svg')).toBeInTheDocument();
    expect(screen.getByTestId('build-profile-chart')).toHaveTextContent('16.90s');

    // Route Diffs lens: Endpoint Diff Explorer (filter Added, Changed, Regressed + search)
    fireEvent.click(screen.getByTestId('lens-routes'));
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

    // Capacity & Benchmarks lens: Machine & Database Capacity Sizing Table (zero dollar/Vercel pricing columns)
    fireEvent.click(screen.getByTestId('lens-sizing'));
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
      fork_latency_ms: null,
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
    expect(screen.getByTestId('branch-cockpit-bento').textContent).not.toContain('null');
    fireEvent.click(screen.getByTestId('lens-checks'));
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

    // Auto-focuses Branch & PR when feature_profiles exist
    await waitFor(() => {
      expect(screen.getByRole('heading', { name: /Feature X: Zero-Copy Ledger Cache/ })).toBeInTheDocument();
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

    // Checks & Tests lens: Build speed card & CI Waterfall
    fireEvent.click(screen.getByTestId('lens-checks'));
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

    // Performance & Build lens: Compact LatencyComparisonChart & BuildProfileChart
    fireEvent.click(screen.getByTestId('lens-perf'));
    const latSvg = screen.getByTestId('latency-comparison-chart').querySelector('svg')!;
    expect(latSvg.getAttribute('viewBox')).toBe('0 0 760 172');
    expect(latSvg.classList.contains('latency-compact-svg')).toBe(true);

    // BuildProfileChart omits fake 0.00ms CPU row and duplicate external Compiler Peak RSS, and formats '(external)' cleanly
    const buildCard = screen.getByTestId('build-profile-chart');
    expect(buildCard).not.toHaveTextContent('CPU Time (User + Sys)');
    expect(buildCard).not.toHaveTextContent('Compiler Peak RSS');
    expect(buildCard).toHaveTextContent('Recorded build timing');
  });

  it('opens Auto-Measure workbench from empty state, posts omitted-empty payload to /api/v1/profiles/auto-measure, and immediately renders the profile and Codebase & Diff Discovery report', async () => {
    const sampleDiscovery: AutoMeasureDiscoveryReport = {
      mode: 'full_hybrid_agent',
      baseline_ref: 'main@a1b2c3d',
      candidate_ref: 'WORKTREE@e4f5a6b',
      changed_files: [
        {
          path: 'src/ledger/cache.rs',
          status: 'modified',
          added_lines: 84,
          deleted_lines: 19,
          changed_symbols: ['LedgerCache::lookup', 'checkout_handler'],
        },
        {
          path: 'src/routes/cache_stats.rs',
          status: 'added',
          added_lines: 42,
          deleted_lines: 0,
          changed_symbols: ['get_cache_stats'],
        },
      ],
      discovered_routes: [
        {
          method: 'POST',
          path: '/api/v1/checkout',
          source_file: 'src/routes/checkout.rs',
          line: 48,
          framework: 'axum',
          touched_by_diff: true,
        },
        {
          method: 'GET',
          path: '/api/v1/ledger/cache-stats',
          source_file: 'agent_synthesized/probes.json',
          line: 1,
          framework: 'agent_synthesized',
          touched_by_diff: false,
        },
      ],
      measured_test_targets: [
        {
          name: 'ledger::tests::zero_copy_hit',
          language: 'rust',
          source_file: 'src/ledger/cache.rs',
          command: ['cargo', 'test', 'ledger::tests::zero_copy_hit'],
          origin: 'tia_impacted',
          baseline_duration_ms: 14.2,
          candidate_duration_ms: 8.6,
          baseline_peak_rss_mb: 42.0,
          candidate_peak_rss_mb: 38.5,
          delta_ms: -5.6,
          passed: true,
        },
        {
          name: 'synth_bench_concurrent_cache_eviction',
          language: 'rust',
          source_file: '.makefast/synthesized/cache_bench.rs',
          command: ['cargo', 'test', 'synth_bench_concurrent_cache_eviction'],
          origin: 'agent_generated',
          baseline_duration_ms: 31.0,
          candidate_duration_ms: 21.5,
          baseline_peak_rss_mb: 54.2,
          candidate_peak_rss_mb: 49.0,
          delta_ms: -9.5,
          passed: true,
        },
      ],
      detected_build_cmd: 'cargo build --release -p checkout-service',
      detected_start_cmd: './target/release/checkout-service --port $PORT',
      generated_corpus_path: '.makefast/auto-corpus/checkout-v2.jsonl',
      exported_tests_dir: '.makefast/synthesized',
      agent: {
        invoked: true,
        provider: 'anthropic',
        model: 'claude-sonnet-4-5',
        turns_used: 2,
        synthesized_endpoints: 1,
        synthesized_tests: 1,
        rationale:
          'Synthesized cache-stats probe and concurrent eviction microbenchmark covering modified LedgerCache symbols.',
      },
      coverage_notes: ['2/2 modified symbols covered by HTTP replay + TIA targets'],
    };

    const createdProfile = makeSampleProfile({
      profile_id: 'prof-auto-001',
      feature_name: 'Auto: Zero-Copy Ledger Cache',
      candidate_ref: 'WORKTREE@e4f5a6b',
      // Omit discovery directly on profile to verify FeatureProfileView attaches resp.discovery cleanly
      discovery: undefined,
    });

    let capturedUrl = '';
    let capturedHeaders: Record<string, string> = {};
    let capturedBody: Record<string, unknown> | null = null;
    let resolveAutoMeasure!: (resp: Response) => void;

    vi.stubGlobal(
      'fetch',
      vi.fn(
        (input: RequestInfo | URL, init?: RequestInit) =>
          new Promise<Response>((resolve) => {
            capturedUrl = typeof input === 'string' ? input : input.toString();
            capturedHeaders = (init?.headers ?? {}) as Record<string, string>;
            capturedBody =
              typeof init?.body === 'string'
                ? (JSON.parse(init.body) as Record<string, unknown>)
                : null;
            resolveAutoMeasure = resolve;
          })
      )
    );

    const onProfileCreated = vi.fn();
    render(
      <FeatureProfileView
        profiles={[]}
        bearerToken="tok-auto-measure-99"
        onProfileCreated={onProfileCreated}
      />
    );

    expect(
      screen.getByText('No benchmarks or test profiles recorded yet.')
    ).toBeInTheDocument();
    expect(screen.getByText('makefast profile auto')).toBeInTheDocument();

    // Open Auto-Measure workbench from empty state
    fireEvent.click(screen.getByTestId('toggle-auto-measure-btn'));
    const workbench = screen.getByTestId('auto-measure-workbench');
    expect(workbench).toBeInTheDocument();

    // Fill subset of inputs while leaving Baseline ref & Candidate ref blank ("") to test clean omission
    fireEvent.change(within(workbench).getByLabelText('Feature name'), {
      target: { value: '  Auto: Zero-Copy Ledger Cache  ' },
    });
    fireEvent.change(within(workbench).getByLabelText('Target machine preset'), {
      target: { value: 'aws-fargate-nano' },
    });
    fireEvent.change(within(workbench).getByLabelText('Benchmark rounds'), {
      target: { value: '7' },
    });

    fireEvent.click(screen.getByTestId('run-auto-measure-btn'));

    // Verify in-flight loading state
    expect(screen.getByTestId('run-auto-measure-btn')).toBeDisabled();
    expect(screen.getByTestId('run-auto-measure-btn')).toHaveTextContent(
      'Exploring Diff & Measuring Forks…'
    );

    expect(capturedUrl).toBe('/api/v1/profiles/auto-measure');
    expect(capturedHeaders['Authorization']).toBe('Bearer tok-auto-measure-99');
    expect(capturedHeaders['Content-Type']).toBe('application/json');
    expect(capturedBody).toEqual({
      feature_name: 'Auto: Zero-Copy Ledger Cache',
      emulate_target: 'aws-fargate-nano',
      rounds: 7,
    });
    expect('baseline_ref' in (capturedBody ?? {})).toBe(false);
    expect('candidate_ref' in (capturedBody ?? {})).toBe(false);

    const autoResponse: AutoMeasureResponse = {
      profile: createdProfile,
      discovery: sampleDiscovery,
    };
    resolveAutoMeasure(
      new Response(JSON.stringify(autoResponse), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    );

    // Newly created profile and Codebase & Diff Discovery section render immediately without waiting for parent snapshot refresh
    await waitFor(() => {
      expect(screen.getByTestId('auto-measure-discovery-section')).toBeInTheDocument();
    });

    expect(onProfileCreated).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Ship Ready');
    expect(screen.getByTestId('toggle-auto-measure-btn')).toBeInTheDocument();

    const discoveryCard = screen.getByTestId('auto-measure-discovery-section');
    expect(discoveryCard).toHaveTextContent('Codebase & Diff Discovery');
    expect(discoveryCard).toHaveTextContent('FULL HYBRID + AGENT');
    expect(discoveryCard).toHaveTextContent('main@a1b2c3d → WORKTREE@e4f5a6b');

    const agentBanner = screen.getByTestId('discovery-agent-summary');
    expect(agentBanner).toHaveTextContent('anthropic / claude-sonnet-4-5');
    expect(agentBanner).toHaveTextContent('2 turns');
    expect(agentBanner).toHaveTextContent('+1 endpoints');
    expect(agentBanner).toHaveTextContent('+1 tests');
    expect(agentBanner).toHaveTextContent(
      'Synthesized cache-stats probe and concurrent eviction microbenchmark'
    );

    const filesPane = screen.getByTestId('discovery-changed-files');
    expect(filesPane).toHaveTextContent('src/ledger/cache.rs');
    expect(filesPane).toHaveTextContent('+84 / -19');
    expect(filesPane).toHaveTextContent('LedgerCache::lookup');
    expect(filesPane).toHaveTextContent('checkout_handler');

    const routesPane = screen.getByTestId('discovery-routes');
    expect(routesPane).toHaveTextContent('POST');
    expect(routesPane).toHaveTextContent('/api/v1/checkout');
    expect(routesPane).toHaveTextContent('src/routes/checkout.rs:48');
    expect(routesPane).toHaveTextContent('axum');
    expect(routesPane).toHaveTextContent('DIFF');
    expect(routesPane).toHaveTextContent('/api/v1/ledger/cache-stats');
    expect(routesPane).toHaveTextContent('AGENT');

    const targetsPane = screen.getByTestId('discovery-test-targets');
    expect(targetsPane).toHaveTextContent('ledger::tests::zero_copy_hit');
    expect(targetsPane).toHaveTextContent('tia_impacted');
    expect(targetsPane).toHaveTextContent('RUST');
    expect(targetsPane).toHaveTextContent('14.2ms → 8.6ms');
    expect(targetsPane).toHaveTextContent('-5.6ms');
    expect(targetsPane).toHaveTextContent('42.0 → 38.5 MB');
    expect(targetsPane).toHaveTextContent('PASS');
    expect(targetsPane).toHaveTextContent('synth_bench_concurrent_cache_eviction');
    expect(targetsPane).toHaveTextContent('agent_generated');

    const cmdStrip = screen.getByTestId('discovery-commands-strip');
    expect(cmdStrip).toHaveTextContent('cargo build --release -p checkout-service');
    expect(cmdStrip).toHaveTextContent('./target/release/checkout-service --port $PORT');
    expect(cmdStrip).toHaveTextContent('.makefast/auto-corpus/checkout-v2.jsonl');
  });

  it('surfaces inline error banner when /api/v1/profiles/auto-measure fails and renders STATIC + TIA badge when agent is not invoked', async () => {
    let postedBody: Record<string, unknown> | null = null;
    vi.stubGlobal(
      'fetch',
      vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
        postedBody =
          typeof init?.body === 'string'
            ? (JSON.parse(init.body) as Record<string, unknown>)
            : null;
        return new Response(
          JSON.stringify({
            error: 'Candidate build failed: cargo build exited with status 101',
          }),
          { status: 422, headers: { 'Content-Type': 'application/json' } }
        );
      })
    );

    const { unmount } = render(<FeatureProfileView profiles={[]} />);

    fireEvent.click(screen.getByTestId('toggle-auto-measure-btn'));
    fireEvent.click(screen.getByTestId('run-auto-measure-btn'));

    const alertBanner = await screen.findByTestId('auto-measure-error');
    expect(alertBanner).toHaveAttribute('role', 'alert');
    expect(alertBanner).toHaveTextContent(
      'Candidate build failed: cargo build exited with status 101'
    );
    expect(postedBody).toEqual({ rounds: 5 });
    expect(screen.getByTestId('run-auto-measure-btn')).not.toBeDisabled();
    expect(screen.getByTestId('run-auto-measure-btn')).toHaveTextContent(
      '▶ Run Auto-Measure'
    );

    unmount();

    // Verify STATIC + TIA discovery badge when agent.invoked is false
    const staticProfile = makeSampleProfile({
      discovery: {
        mode: 'static_and_tia',
        baseline_ref: 'main',
        candidate_ref: 'HEAD',
        changed_files: [
          {
            path: 'src/lib.rs',
            status: 'modified',
            added_lines: 5,
            deleted_lines: 2,
            changed_symbols: ['parse_header'],
          },
        ],
        discovered_routes: [],
        measured_test_targets: [
          {
            name: 'tests::parse_header_regression',
            language: 'rust',
            source_file: 'src/lib.rs',
            command: ['cargo', 'test', 'parse_header_regression'],
            origin: 'diff_symbol_match',
            baseline_duration_ms: 4.0,
            candidate_duration_ms: 6.5,
            delta_ms: 2.5,
            passed: false,
          },
        ],
        agent: {
          invoked: false,
          turns_used: 0,
          synthesized_endpoints: 0,
          synthesized_tests: 0,
          rationale: 'No LLM credentials configured; ran deterministic static AST + TIA.',
        },
        coverage_notes: [],
      },
    });

    render(<FeatureProfileView profiles={[staticProfile]} />);
    const staticCard = screen.getByTestId('auto-measure-discovery-section');
    expect(staticCard).toHaveTextContent('STATIC + TIA');
    expect(screen.queryByTestId('discovery-agent-summary')).toBeNull();
    expect(screen.getByTestId('discovery-test-targets')).toHaveTextContent('FAIL');
  });

  it('wires onProfileCreated in App.tsx to focus the newly created profile and refresh extended snapshot', async () => {
    const createdProfile = makeSampleProfile({
      profile_id: 'prof-app-auto-77',
      feature_name: 'App Auto-Measured Feature',
      discovery: {
        mode: 'static_and_tia',
        baseline_ref: 'main',
        candidate_ref: 'WORKTREE',
        changed_files: [
          {
            path: 'src/handler.rs',
            status: 'modified',
            added_lines: 12,
            deleted_lines: 3,
            changed_symbols: ['handle_charge'],
          },
        ],
        discovered_routes: [
          {
            method: 'POST',
            path: '/api/v1/checkout',
            source_file: 'src/handler.rs',
            line: 22,
            framework: 'axum',
            touched_by_diff: true,
          },
        ],
        measured_test_targets: [],
        agent: {
          invoked: false,
          turns_used: 0,
          synthesized_endpoints: 0,
          synthesized_tests: 0,
          rationale: '',
        },
        coverage_notes: [],
      },
    });

    let snapshotCalls = 0;
    let hasCreated = false;
    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url === '/api/extended-snapshot') {
          snapshotCalls += 1;
          const snap: ConsoleExtendedSnapshot = {
            snapshot: {
              project_name: 'checkout-service',
              approval_mode: 'ask',
              cloud: 'aws',
              public_key_hex: '11223344'.repeat(8),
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
            feature_profiles: hasCreated ? [createdProfile] : [],
          };
          return new Response(JSON.stringify(snap), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        if (url === '/api/v1/profiles/auto-measure' && init?.method === 'POST') {
          hasCreated = true;
          const resp: AutoMeasureResponse = {
            profile: createdProfile,
            discovery: createdProfile.discovery!,
          };
          return new Response(JSON.stringify(resp), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    render(<App />);
    await waitFor(() => {
      expect(screen.getByText('checkout-service')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('tab', { name: 'Branch & PR' }));
    const callsBeforeAuto = snapshotCalls;

    fireEvent.click(screen.getByTestId('toggle-auto-measure-btn'));
    fireEvent.click(screen.getByTestId('run-auto-measure-btn'));

    await waitFor(() => {
      expect(screen.getByTestId('auto-measure-discovery-section')).toHaveTextContent(
        'src/handler.rs'
      );
    });
    expect(snapshotCalls).toBeGreaterThan(callsBeforeAuto);
    expect(screen.getByTestId('console-toast')).toHaveTextContent(
      'Auto-measured checkout-service / App Auto-Measured Feature'
    );
  });

  it('supports exporting synthesized tests to repo, live sandboxed fork test execution badges, and empirical CI pipeline optimization', async () => {
    const profileWithAgentTests = makeSampleProfile({
      profile_id: 'prof-ci-opt-777',
      ci_steps: [
        {
          name: 'candidate-build',
          status: 'passed',
          duration_ms: 820,
          detail: 'cargo build --quiet (RSS 142.0 MB)',
        },
        {
          name: 'tests/test_catalog.py',
          status: 'passed',
          duration_ms: 48,
          detail: 'baseline 52ms -> candidate 48ms (tia_impacted)',
        },
      ],
      discovery: {
        mode: 'full_hybrid_agent',
        baseline_ref: 'main',
        candidate_ref: 'HEAD',
        changed_files: [
          {
            path: 'server.py',
            status: 'modified',
            added_lines: 18,
            deleted_lines: 2,
            changed_symbols: ['compute_catalog'],
          },
        ],
        discovered_routes: [],
        measured_test_targets: [
          {
            name: 'agent:vip_perf_loop',
            language: 'python',
            source_file: 'tests/test_perf_vip.py',
            command: ['python3', '-m', 'unittest', 'tests/test_perf_vip.py'],
            origin: 'agent_generated',
            baseline_duration_ms: 35,
            candidate_duration_ms: 28,
            baseline_peak_rss_mb: 24.5,
            candidate_peak_rss_mb: 24.1,
            delta_ms: -7,
            passed: true,
          },
        ],
        generated_corpus_path: '.makefast/replays/auto-prof-ci-opt-777.json',
        agent: {
          invoked: true,
          provider: 'openai',
          model: 'gpt-4o',
          turns_used: 2,
          synthesized_endpoints: 1,
          synthesized_tests: 1,
          rationale: 'Synthesized VIP perf benchmark test',
          synthesized_files: ['tests/test_perf_vip.py'],
        },
        coverage_notes: ['Measured 1 agent-synthesized test across CoW forks.'],
      },
    });

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url === '/api/v1/profiles/export-tests' && init?.method === 'POST') {
          return new Response(
            JSON.stringify({
              profile_id: 'prof-ci-opt-777',
              target_dir: 'tests/makefast',
              exported_files: ['tests/makefast/test_perf_vip.py'],
              exported_corpus_path: 'tests/makefast/auto-prof-ci-opt-777.json',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        if (url.startsWith('/api/v1/tests/source')) {
          return new Response(
            JSON.stringify({
              test_id: 'ci-tests/test_catalog.py',
              test_name: 'tests/test_catalog.py',
              file_path: 'tests/test_catalog.py',
              start_line: 1,
              language: 'python',
              source_code: 'def test_catalog_len(self):\n    assert True',
              cli_command: 'python3 -m unittest tests/test_catalog.py',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        if (url === '/api/v1/tests/replay' && init?.method === 'POST') {
          return new Response(
            JSON.stringify({
              test_id: 'ci-tests/test_catalog.py',
              test_name: 'tests/test_catalog.py',
              fork_id: 'replay-fork-99-1',
              session_id: null,
              passed: true,
              duration_ms: 34.2,
              executed_at_utc: '2026-12-13T18:00:00Z',
              cli_command: 'python3 -m unittest tests/test_catalog.py',
              executed_command: ['python3', '-m', 'unittest', 'tests/test_catalog.py'],
              exit_code: 0,
              peak_rss_mb: 23.4,
              stdout_utf8: '',
              stderr_utf8: 'OK',
              sandbox_backend: 'macos_seatbelt',
              assertions: [
                {
                  check: 'live_fork_test_execution',
                  passed: true,
                  detail: 'Executed inside MacosSeatbelt CoW sandbox in 34 ms',
                },
              ],
              output_log: 'verdict: PASSED',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        if (url === '/api/v1/ci/optimize' && init?.method === 'POST') {
          return new Response(
            JSON.stringify({
              report_id: 'ciopt-1234567890ab',
              generated_at_utc: '2026-12-13T18:00:00Z',
              source_workflow_path: '.github/workflows/ci.yml',
              hardware_profile: profileWithAgentTests.hardware,
              findings: [
                {
                  id: 'CI-OPT-001',
                  kind: 'serial_critical_path',
                  job_id: 'build-and-test',
                  estimated_savings_ms: 9000,
                  recommendation: 'Split lint and test into parallel DAG lanes.',
                },
              ],
              baseline_critical_path_ms: 32000,
              optimized_critical_path_ms: 17500,
              speedup_factor: 1.83,
              savings_pct: 45.3,
              baseline_steps: [],
              optimized_steps: [],
              verified_empirically: true,
              preserved_test_count: 2,
              runner_sizing: [
                {
                  current_runs_on: 'ubuntu-latest',
                  recommended_tier: 'standard-2vcpu-8gb',
                  recommended_vcpus: 2,
                  recommended_ram_gb: 8,
                  measured_peak_rss_mb: 142.0,
                  measured_cpu_saturation_cores: 1.6,
                  rationale: 'Fits 2 vCPU / 8 GB runner with 35% headroom.',
                },
              ],
              original_yaml: 'name: CI\n',
              optimized_yaml: 'name: CI (Makefast Accelerated)\n',
              unified_diff: '--- a/.github/workflows/ci.yml\n+++ b/.github/workflows/ci.yml\n-name: CI\n+name: CI (Makefast Accelerated)',
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } }
          );
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    render(<FeatureProfileView profiles={[profileWithAgentTests]} />);

    // 1. Export synthesized tests to repo
    fireEvent.click(screen.getByTestId('export-profile-tests-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('export-tests-confirmation')).toHaveTextContent(
        'Saved to tests/makefast (1 test file(s) + corpus)'
      );
    });

    // 2. Switch to Checks & Tests lens, open CI stage Code & Replay and verify live sandbox execution metadata
    fireEvent.click(screen.getByTestId('lens-checks'));
    fireEvent.click(
      screen.getByRole('button', { name: 'Code & Replay for tests/test_catalog.py' })
    );
    fireEvent.click(screen.getByTestId('run-test-replay-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('live-fork-executed-command')).toHaveTextContent(
        'python3 -m unittest tests/test_catalog.py'
      );
    });
    expect(screen.getByTestId('test-replay-result')).toHaveTextContent('MACOS_SEATBELT');
    expect(screen.getByTestId('test-replay-result')).toHaveTextContent('exit 0');

    // 3. Open CI Pipeline Optimizer from CiWaterfallChart and run empirical optimization
    fireEvent.click(screen.getByTestId('open-ci-optimizer-btn'));
    expect(screen.getByTestId('ci-optimizer-workbench')).toBeInTheDocument();
    fireEvent.click(screen.getByTestId('run-ci-optimize-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('ci-optimization-report')).toHaveTextContent('1.83× faster');
    });
    expect(screen.getByTestId('ci-optimization-report')).toHaveTextContent('Dual CoW Forks');
    expect(screen.getByTestId('ci-optimization-report')).toHaveTextContent(
      '2 test step(s) preserved'
    );
    expect(screen.getByTestId('ci-optimization-report')).toHaveTextContent(
      'standard-2vcpu-8gb'
    );
  });
});
