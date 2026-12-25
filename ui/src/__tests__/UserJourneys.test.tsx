import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import type { ConsoleExtendedSnapshot } from '../types';

function makeCrossTabSnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'forgeway',
      approval_mode: 'ask',
      cloud: null,
      public_key_hex: 'aabbcc',
      active_forks: [
        {
          fork_id: 'fork-pr-101',
          created_at_utc: '2026-12-17T12:00:00Z',
          source_dir: '/repo/golden',
          fork_dir: '/repo/forks/fork-pr-101',
          backend_used: 'apfs_clone',
          duration_ms: 110,
          physical_delta_bytes: 512,
          logical_bytes: 100000,
          db_port: 55432,
          virtual_time_offset_sec: 0,
          network_sealed: true,
          egress_stub_endpoint: 'http://127.0.0.1:49001',
          masking: null,
        },
      ],
      recent_runs: [
        {
          run_id: 'run-101',
          created_at_utc: '2026-12-17T12:01:00Z',
          repo: 'acme/forgeway',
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
          tri_fork_p99_delta_ms: -1.5,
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
        app_name: 'forgeway',
        feature_name: 'PR #101 · Trace Waterfall',
        baseline_ref: 'main',
        candidate_ref: 'feat/waterfall@fe4eab8',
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
          load_avg_1m: 1.0,
          load_avg_5m: 0.9,
          load_avg_15m: 0.8,
          compute_power_index: 2.0,
          machine_tier: 'workstation',
        },
        baseline_workload: {
          label: 'main',
          origin: 'http://127.0.0.1:4101',
          total_requests: 20,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 4,
          p95_ms: 8,
          p99_ms: 10,
          max_ms: 14,
          throughput_rps: 200,
          peak_rss_mb: 50,
          estimated_cpu_cores_used: 0.3,
          sql_queries_total: 2,
          endpoints: [],
        },
        candidate_workload: {
          label: 'feat/waterfall',
          origin: 'http://127.0.0.1:4102',
          total_requests: 20,
          total_errors: 0,
          error_rate: 0,
          p50_ms: 3,
          p95_ms: 7,
          p99_ms: 8.5,
          max_ms: 12,
          throughput_rps: 220,
          peak_rss_mb: 52,
          estimated_cpu_cores_used: 0.3,
          sql_queries_total: 2,
          endpoints: [],
        },
        delta: {
          p50_delta_ms: -1,
          p95_delta_ms: -1,
          p99_delta_ms: -1.5,
          p99_delta_pct: -15,
          rps_delta_pct: 10,
          error_rate_delta: 0,
          build_duration_delta_ms: 0,
          build_duration_delta_pct: 0,
          peak_rss_delta_mb: 2,
          sql_queries_delta: 0,
          endpoints_added: 0,
          endpoints_changed: 0,
          endpoints_regressed: 0,
          verdict: 'ship_ready',
          summary: 'Clean.',
        },
        ci_steps: [],
        recommendations: [],
        receipt_id: 'rcpt-101',
        receipt_verified: true,
      },
    ],
    replay_sessions: [],
  };
}

describe('Cross-tab user journeys', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('navigates Changes → Traces → Sandboxes with back-trail and Command Palette', async () => {
    const snap = makeCrossTabSnapshot();
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(snap), { status: 200 })) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByText('PR #101 · Trace Waterfall')).toBeInTheDocument());

    // Jump Changes → Traces via Trace button
    fireEvent.click(screen.getByRole('button', { name: 'Trace →' }));
    await waitFor(() => {
      expect(screen.getByTestId('replay-waterfall-list')).toBeInTheDocument();
      expect(screen.getByTestId('journey-context-bar')).toHaveTextContent('Back to Changes');
    });

    // Jump Traces → Sandboxes via sandbox chip
    fireEvent.click(screen.getByRole('button', { name: 'fork-pr-101' }));
    await waitFor(() => {
      expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
      expect(screen.getByTestId('journey-context-bar')).toHaveTextContent('Back to Traces');
    });

    // Go back to Traces
    fireEvent.click(screen.getByRole('button', { name: /Back to Traces/ }));
    await waitFor(() => {
      expect(screen.getByTestId('replay-waterfall-list')).toBeInTheDocument();
    });

    // Command Palette search jump
    fireEvent.keyDown(window, { key: 'k', metaKey: true });
    const searchInput = screen.getByRole('textbox', { name: 'Search changes, sandboxes, traces' });
    fireEvent.change(searchInput, { target: { value: 'fork-pr-101' } });
    fireEvent.keyDown(searchInput, { key: 'Enter' });

    await waitFor(() => {
      expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    });
  });
});
