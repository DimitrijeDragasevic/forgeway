import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import {
  formatBackend,
  formatBytes,
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
  formatGateAction,
  formatNumber,
  formatRps,
  verdictDisplay,
} from '../formatters';
import {
  extractPrNumberFromForkId,
  sortProfilesNewestFirst,
  tabLabel,
} from '../navigation';
import type { ConsoleExtendedSnapshot, ConsoleTabId } from '../types';

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe('UI State Machine & Formatters Property Suite', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('maintains tab and focus invariants across randomized 3-tab navigation sequences', async () => {
    const snap: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'mbt-app',
        approval_mode: 'ask',
        cloud: null,
        public_key_hex: 'aa',
        active_forks: [
          {
            fork_id: 'fork-pr-7',
            created_at_utc: '2026-12-17T10:00:00Z',
            source_dir: '/src',
            fork_dir: '/forks/7',
            backend_used: 'apfs_clone',
            duration_ms: 80,
            physical_delta_bytes: 128,
            logical_bytes: 4096,
            db_port: null,
            virtual_time_offset_sec: 0,
            network_sealed: true,
            egress_stub_endpoint: null,
            masking: null,
          },
        ],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      pr_approvals: [],
      push_subscriptions_count: 0,
      feature_profiles: [],
      replay_sessions: [],
    };

    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(snap), { status: 200 })) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument());

    const rng = mulberry32(4242);
    const tabs: ConsoleTabId[] = ['profiles', 'forks', 'runs'];

    for (let step = 0; step < 18; step += 1) {
      const next = tabs[Math.floor(rng() * tabs.length)];
      const label = tabLabel(next);
      fireEvent.click(screen.getByRole('tab', { name: label }));
      expect(screen.getByRole('tab', { name: label })).toHaveAttribute('aria-selected', 'true');
      expect(screen.queryByRole('tab', { name: 'AI' })).not.toBeInTheDocument();
    }
  });

  it('maintains PR failure report, inline test inspector, and detail-tab invariants across randomized multi-profile sequences', async () => {
    const makeProfile = (id: string, name: string, failing: boolean) => ({
      profile_id: id,
      created_at_utc: failing ? '2026-12-18T12:05:00Z' : '2026-12-18T12:01:00Z',
      app_name: 'mbt-app',
      feature_name: name,
      baseline_ref: 'main',
      candidate_ref: `feat/${id}`,
      hardware: {
        hostname: 'local',
        os: 'macos',
        arch: 'aarch64',
        cpu_model: 'Apple M3',
        physical_cores: 8,
        logical_cores: 8,
        total_ram_gib: 32,
        available_ram_gib: 24,
        disk_total_gib: 512,
        disk_free_gib: 200,
        load_avg_1m: 0.5,
        load_avg_5m: 0.5,
        load_avg_15m: 0.5,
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
        peak_rss_mb: 48,
        estimated_cpu_cores_used: 0.3,
        sql_queries_total: 2,
        endpoints: [],
      },
      candidate_workload: {
        label: `feat/${id}`,
        origin: 'http://127.0.0.1:4102',
        total_requests: 20,
        total_errors: failing ? 2 : 0,
        error_rate: failing ? 0.1 : 0,
        p50_ms: 4,
        p95_ms: 8,
        p99_ms: failing ? 35 : 9,
        max_ms: 40,
        throughput_rps: 200,
        peak_rss_mb: 50,
        estimated_cpu_cores_used: 0.3,
        sql_queries_total: 2,
        endpoints: [],
      },
      delta: {
        p50_delta_ms: 0,
        p95_delta_ms: 0,
        p99_delta_ms: failing ? 25 : -1,
        p99_delta_pct: failing ? 250 : -10,
        rps_delta_pct: 0,
        error_rate_delta: failing ? 0.1 : 0,
        build_duration_delta_ms: 0,
        build_duration_delta_pct: 0,
        peak_rss_delta_mb: 2,
        sql_queries_delta: 0,
        endpoints_added: 0,
        endpoints_changed: 0,
        endpoints_regressed: failing ? 1 : 0,
        verdict: failing ? 'blocked_regression' : 'ship_ready',
        summary: failing ? 'Regression detected.' : 'Clean.',
        failure_reasons: failing
          ? [`Test \`test_${id}\` failed (exit 1) | Output: AssertionError: broken_${id}`]
          : [],
      },
      ci_steps: [{ name: `test_${id}`, status: failing ? 'failed' : 'passed', duration_ms: 42 }],
      recommendations: [],
      receipt_verified: true,
      discovery: {
        mode: 'deterministic',
        baseline_ref: 'main',
        candidate_ref: `feat/${id}`,
        changed_files: [],
        discovered_routes: [],
        measured_test_targets: [
          {
            name: `test_${id}`,
            language: 'python',
            source_file: `tests/test_${id}.py`,
            command: ['python3', `tests/test_${id}.py`],
            origin: 'workspace_test',
            rationale: `Verify invariant for ${id}`,
            measures: 'Correctness & latency',
            source_code: `assert check_${id}() == True\n`,
            passed: !failing,
            exit_code: failing ? 1 : 0,
            failure_output: failing ? `AssertionError: broken_${id}` : null,
            baseline_duration_ms: 10,
            candidate_duration_ms: 14,
            delta_ms: 4,
          },
        ],
        coverage_notes: [],
        agent: {
          invoked: false,
          provider: null,
          model: null,
          turns_used: 0,
          synthesized_endpoints: 0,
          synthesized_tests: 0,
          synthesized_files: [],
          rationale: '',
        },
      },
    });

    const failingProf = makeProfile('p-fail', 'PR #201 · Broken Clamp', true);
    const passingProf = makeProfile('p-pass', 'PR #200 · Clean Cache', false);

    const snap: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'mbt-app',
        approval_mode: 'ask',
        cloud: null,
        public_key_hex: 'aa',
        active_forks: [],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      pr_approvals: [],
      push_subscriptions_count: 0,
      feature_profiles: [failingProf, passingProf],
      replay_sessions: [],
    };

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input).includes('/api/extended-snapshot')) {
        return new Response(JSON.stringify(snap), { status: 200 });
      }
      return new Response('{}', { status: 404 });
    }) as typeof fetch;

    render(<App />);
    await waitFor(() =>
      expect(screen.getAllByText('PR #201 · Broken Clamp').length).toBeGreaterThan(0)
    );

    const rng = mulberry32(9001);
    let selectedIsFailing = true;

    for (let step = 0; step < 20; step += 1) {
      const action = Math.floor(rng() * 4);
      if (action === 0) {
        // Select failing profile
        fireEvent.click(screen.getByRole('option', { name: /PR #201 · Broken Clamp/ }));
        selectedIsFailing = true;
      } else if (action === 1) {
        // Select passing profile
        fireEvent.click(screen.getByRole('option', { name: /PR #200 · Clean Cache/ }));
        selectedIsFailing = false;
      } else if (action === 2 && selectedIsFailing) {
        // Open inline source inspector from PR failure report and assert embedded source renders
        fireEvent.click(screen.getByRole('button', { name: 'Inspect →' }));
        expect(screen.getByTestId('test-source-code')).toHaveTextContent('assert check_p-fail()');
      } else {
        // Bounce to Sandboxes/Traces and back to Changes, verifying selected profile & failure report invariant persist
        fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
        fireEvent.click(screen.getByRole('tab', { name: 'Changes' }));
      }

      if (selectedIsFailing) {
        expect(screen.getByTestId('pr-failure-report')).toHaveTextContent('Why this PR failed');
        expect(screen.getByTestId('pr-failure-report')).toHaveTextContent('AssertionError: broken_p-fail');
      } else {
        expect(screen.queryByTestId('pr-failure-report')).not.toBeInTheDocument();
      }
    }
  });

  it('satisfies formatter and navigation invariants across edge inputs', () => {
    expect(formatBytes(-1)).toBe('—');
    expect(formatBytes(0)).toBe('0 B');
    expect(formatBytes(2048)).toBe('2.0 KiB');
    expect(formatDurationMs(-5)).toBe('—');
    expect(formatDurationMs(1500)).toBe('1.50s');
    expect(formatDeltaMs(Number.NaN)).toBe('—');
    expect(formatDeltaPct(0)).toBe('0.0%');
    expect(formatRps(1200)).toContain('req/s');
    expect(formatNumber(12345)).toBe('12,345');
    expect(formatBackend('apfs_clone')).toBe('APFS');
    expect(formatGateAction('await_human_approval')).toBe('Ready');
    expect(verdictDisplay('ship_ready')).toEqual({ label: 'Passed', tone: 'ok' });
    expect(verdictDisplay('blocked_regression')).toEqual({ label: 'Blocked', tone: 'err' });

    expect(extractPrNumberFromForkId('fork-pr-101')).toBe(101);
    expect(extractPrNumberFromForkId('dev-twin')).toBeNull();
    expect(sortProfilesNewestFirst(undefined)).toEqual([]);
  });
});
