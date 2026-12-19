import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { subscribeLiveEvents } from '../api';
import type { ConsoleExtendedSnapshot } from '../types';

function makeSnapshot(overrides?: Partial<ConsoleExtendedSnapshot>): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'makefast',
      approval_mode: 'ask',
      cloud: null,
      public_key_hex: 'aabbccddeeff001122334455',
      active_forks: [
        {
          fork_id: 'fork-pr-101',
          created_at_utc: '2026-12-17T12:00:00Z',
          source_dir: '/repo/.makefast/golden',
          fork_dir: '/repo/.makefast/forks/fork-pr-101',
          backend_used: 'apfs_clone',
          duration_ms: 120,
          physical_delta_bytes: 4096,
          logical_bytes: 1024 * 1024,
          db_port: 55432,
          virtual_time_offset_sec: 0,
          network_sealed: true,
          egress_stub_endpoint: 'http://127.0.0.1:49001',
          masking: {
            files_scanned: 4,
            fields_masked: 2,
            secrets_scrubbed: 1,
            seeded_accounts: [],
          },
        },
      ],
      recent_runs: [
        {
          run_id: 'run-101',
          created_at_utc: '2026-12-17T12:01:00Z',
          repo: 'acme/app',
          pr_number: 101,
          candidate_commit: 'fe4eab812345',
          decision: {
            effective_mode: 'ask',
            computed_risk: 'low',
            checks_passed: true,
            distinct_approver_satisfied: false,
            action: 'await_human_approval',
            reasons: ['All checks passed'],
          },
          receipt_id: 'rcpt-101',
          tri_fork_p99_delta_ms: -2.5,
          browser_diff_pixels: 0,
        },
      ],
      recent_receipts: [],
      recent_incidents: [],
      queued_jobs: [],
    },
    active_alarms: [],
    dashboards: [],
    changelog: [],
    pr_approvals: [],
    push_subscriptions_count: 0,
    feature_profiles: [
      {
        profile_id: 'prof-101',
        created_at_utc: '2026-12-17T12:02:00Z',
        app_name: 'app',
        feature_name: 'PR #101 · Fast Checkout',
        baseline_ref: 'main',
        candidate_ref: 'feat/fast-checkout@fe4eab8',
        hardware: {
          hostname: 'macbook-local',
          os: 'macos',
          arch: 'aarch64',
          cpu_model: 'Apple M3',
          physical_cores: 8,
          logical_cores: 8,
          total_ram_gib: 32,
          available_ram_gib: 24,
          disk_total_gib: 512,
          disk_free_gib: 220,
          load_avg_1m: 1.2,
          load_avg_5m: 1.0,
          load_avg_15m: 0.9,
          compute_power_index: 2.1,
          machine_tier: 'workstation',
        },
        baseline_workload: {
          label: 'main',
          origin: 'http://127.0.0.1:4101',
          total_requests: 100,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 4.0,
          p95_ms: 9.0,
          p99_ms: 12.0,
          max_ms: 18.0,
          throughput_rps: 250,
          peak_rss_mb: 64,
          estimated_cpu_cores_used: 0.4,
          sql_queries_total: 10,
          endpoints: [
            {
              method: 'GET',
              path: '/api/health',
              requests: 100,
              errors: 0,
              min_ms: 1.0,
              p50_ms: 4.0,
              p90_ms: 8.0,
              p95_ms: 9.0,
              p99_ms: 12.0,
              max_ms: 18.0,
              rps: 250,
              avg_bytes: 128,
              status_codes: { '200': 100 },
              baseline_status: 200,
              candidate_status: 200,
            },
          ],
        },
        candidate_workload: {
          label: 'feat/fast-checkout',
          origin: 'http://127.0.0.1:4102',
          total_requests: 100,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 3.0,
          p95_ms: 7.0,
          p99_ms: 9.5,
          max_ms: 14.0,
          throughput_rps: 310,
          peak_rss_mb: 66,
          estimated_cpu_cores_used: 0.4,
          sql_queries_total: 8,
          endpoints: [
            {
              method: 'GET',
              path: '/api/health',
              requests: 100,
              errors: 0,
              min_ms: 0.8,
              p50_ms: 3.0,
              p90_ms: 6.0,
              p95_ms: 7.0,
              p99_ms: 9.5,
              max_ms: 14.0,
              rps: 310,
              avg_bytes: 128,
              status_codes: { '200': 100 },
              baseline_status: 200,
              candidate_status: 200,
            },
          ],
        },
        delta: {
          p50_delta_ms: -1.0,
          p95_delta_ms: -2.0,
          p99_delta_ms: -2.5,
          p99_delta_pct: -20.8,
          rps_delta_pct: 24.0,
          error_rate_delta: 0,
          build_duration_delta_ms: 0,
          build_duration_delta_pct: 0,
          peak_rss_delta_mb: 2.0,
          sql_queries_delta: -2,
          endpoints_added: 0,
          endpoints_changed: 0,
          endpoints_regressed: 0,
          verdict: 'ship_ready',
          summary: 'Faster p99 latency with zero errors.',
        },
        ci_steps: [{ name: 'unit-tests', status: 'passed', duration_ms: 420 }],
        recommendations: [
          {
            tier_name: 'Staging',
            target_rpm: 1000,
            compute_instance: 't4g.small',
            compute_vcpus: 2,
            compute_ram_gib: 2,
            replicas: 1,
            database_instance: 'db.t4g.micro',
            ci_runner_class: '2-core',
            projected_ci_build_secs: 15,
            projected_p99_ms: 11.2,
            headroom_pct: 68,
            rationale: 'Fits within 2 GiB RAM.',
          },
        ],
        receipt_id: 'rcpt-101',
        receipt_verified: true,
        fork_latency_ms: 120,
      },
    ],
    replay_sessions: [],
    ...overrides,
  };
}

describe('App (3-tab local console)', () => {
  const originalFetch = globalThis.fetch;

  beforeEach(() => {
    window.localStorage.clear();
  });

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('renders Changes, Sandboxes, and Traces tabs and switches cleanly', async () => {
    const snap = makeSnapshot();
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/extended-snapshot')) {
        return new Response(JSON.stringify(snap), { status: 200 });
      }
      return new Response('{}', { status: 200 });
    }) as typeof fetch;

    render(<App />);

    await waitFor(() => {
      expect(screen.getByText('PR #101 · Fast Checkout')).toBeInTheDocument();
    });

    const tabs = screen.getAllByRole('tab', { name: /^(Changes|Sandboxes|Traces)$/ });
    expect(tabs).toHaveLength(3);
    expect(screen.queryByRole('tab', { name: 'AI' })).not.toBeInTheDocument();
    expect(screen.queryByTestId('ops-nav-toggle')).not.toBeInTheDocument();

    // Switch to Sandboxes
    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    await waitFor(() => {
      expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
      expect(screen.getAllByText('fork-pr-101').length).toBeGreaterThan(0);
    });

    // Switch to Traces
    fireEvent.click(screen.getByRole('tab', { name: 'Traces' }));
    await waitFor(() => {
      expect(screen.getByTestId('replay-waterfall-list')).toBeInTheDocument();
      expect(screen.getByText('run-101')).toBeInTheDocument();
    });
  });

  it('destroys a sandbox with inline confirmation and refreshes snapshot', async () => {
    let forksActive = true;
    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.includes('/api/actions/destroy-fork')) {
        expect(init?.method).toBe('POST');
        forksActive = false;
        return new Response(JSON.stringify({ fork_id: 'fork-pr-101', removed: true }), {
          status: 200,
        });
      }
      if (url.includes('/api/extended-snapshot')) {
        const s = makeSnapshot();
        if (!forksActive) s.snapshot.active_forks = [];
        return new Response(JSON.stringify(s), { status: 200 });
      }
      return new Response('{}', { status: 200 });
    });
    globalThis.fetch = fetchMock as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Sandboxes' })).toBeInTheDocument());

    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'Destroy' })).toBeInTheDocument());

    fireEvent.click(screen.getByRole('button', { name: 'Destroy' }));
    fireEvent.click(screen.getByRole('button', { name: 'Confirm' }));

    await waitFor(() => {
      expect(screen.getByText('No active sandboxes.')).toBeInTheDocument();
    });
  });

  it('falls back to /api/snapshot when /api/extended-snapshot returns 404 and supports theme toggle', async () => {
    const snap = makeSnapshot();
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/extended-snapshot')) {
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      }
      if (url.includes('/api/snapshot')) {
        return new Response(JSON.stringify(snap.snapshot), { status: 200 });
      }
      return new Response('{}', { status: 200 });
    }) as typeof fetch;

    const { container } = render(<App />);

    // With no profiles in /api/snapshot fallback, auto-focuses Sandboxes since active_forks > 0
    await waitFor(() => {
      expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole('button', { name: 'Toggle Settings' }));
    fireEvent.click(screen.getByRole('button', { name: 'Switch to Light Theme' }));
    expect(container.querySelector('.console-shell')?.getAttribute('data-theme')).toBe('light');
  });

  it('streams authenticated SSE with Authorization Bearer header', async () => {
    let sawAuth = false;
    globalThis.fetch = vi.fn(async (_input: RequestInfo | URL, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      if (headers['Authorization'] === 'Bearer secret-token') sawAuth = true;
      return new Response('event: makefast\ndata: {"event_type":"refresh"}\n\n', { status: 200 });
    }) as typeof fetch;

    const onUpdate = vi.fn();
    const stop = subscribeLiveEvents(onUpdate, undefined, 'secret-token');
    await waitFor(() => {
      expect(sawAuth).toBe(true);
      expect(onUpdate).toHaveBeenCalled();
    });
    stop();
  });
});
