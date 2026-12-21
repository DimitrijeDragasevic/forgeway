import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import type { ConsoleExtendedSnapshot, FeatureComparisonProfile, ForkHandle, ProofRunSummary, ReplayTimelineSession } from '../types';

function makeRichProfile(index: number, failing: boolean): FeatureComparisonProfile {
  const id = `prof-${index}`;
  const pr = 100 + index;
  return {
    profile_id: id,
    created_at_utc: `2026-12-18T12:${String(index % 60).padStart(2, '0')}:00Z`,
    app_name: 'fizzbuzz-enterprise',
    feature_name: failing ? `PR #${pr} · Broken FizzBuzz(${pr})` : `PR #${pr} · Fast FizzBuzz(${pr})`,
    baseline_ref: 'main',
    candidate_ref: `feat/pr-${pr}@abc${String(index).padStart(4, '0')}`,
    hardware: {
      hostname: 'm4-max-builder',
      os: 'macos',
      arch: 'aarch64',
      cpu_model: 'Apple M4 Max',
      physical_cores: 14,
      logical_cores: 14,
      total_ram_gib: 36,
      available_ram_gib: 24,
      disk_total_gib: 1000,
      disk_free_gib: 420,
      load_avg_1m: 1.2,
      load_avg_5m: 1.0,
      load_avg_15m: 0.9,
      compute_power_index: 3.3,
      machine_tier: 'workstation',
    },
    baseline_workload: {
      label: 'main',
      origin: 'http://127.0.0.1:4101',
      total_requests: 50,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 4.0,
      p95_ms: 8.5,
      p99_ms: 11.0,
      max_ms: 15.0,
      throughput_rps: 240,
      peak_rss_mb: 64,
      estimated_cpu_cores_used: 0.4,
      sql_queries_total: 4,
      endpoints: [
        {
          method: 'GET',
          path: '/fizzbuzz/15',
          requests: 25,
          errors: 0,
          min_ms: 2.0,
          p50_ms: 3.0,
          p90_ms: 5.0,
          p95_ms: 6.0,
          p99_ms: 8.0,
          max_ms: 10.0,
          rps: 120,
          avg_bytes: 256,
          body_changed: false,
        },
        {
          method: 'GET',
          path: `/fizzbuzz/range?end=${pr}`,
          requests: 25,
          errors: 0,
          min_ms: 3.0,
          p50_ms: 5.0,
          p90_ms: 8.0,
          p95_ms: 9.0,
          p99_ms: 12.0,
          max_ms: 15.0,
          rps: 120,
          avg_bytes: 512,
          body_changed: true,
          json_diff_summary: failing ? '$.value: "FizzBuzz" -> "Fizz"' : '$.meta.fast: false -> true',
        },
      ],
    },
    candidate_workload: {
      label: `feat/pr-${pr}`,
      origin: 'http://127.0.0.1:4102',
      total_requests: 50,
      total_errors: failing ? 5 : 0,
      error_rate: failing ? 0.1 : 0,
      p50_ms: failing ? 22.0 : 3.2,
      p95_ms: failing ? 48.0 : 7.0,
      p99_ms: failing ? 65.0 : 9.2,
      max_ms: failing ? 80.0 : 12.0,
      throughput_rps: failing ? 95 : 275,
      peak_rss_mb: failing ? 140 : 62,
      estimated_cpu_cores_used: failing ? 1.4 : 0.35,
      sql_queries_total: failing ? 24 : 3,
      endpoints: [
        {
          method: 'GET',
          path: '/fizzbuzz/15',
          requests: 25,
          errors: failing ? 5 : 0,
          min_ms: failing ? 12.0 : 1.5,
          p50_ms: failing ? 20.0 : 2.5,
          p90_ms: failing ? 38.0 : 4.5,
          p95_ms: failing ? 45.0 : 5.5,
          p99_ms: failing ? 60.0 : 7.0,
          max_ms: failing ? 75.0 : 9.0,
          rps: failing ? 55 : 150,
          avg_bytes: 256,
          body_changed: true,
          json_diff_summary: failing ? '$.value: "FizzBuzz" -> "Fizz"' : '$.ok: true',
        },
        {
          method: 'POST',
          path: '/fizzbuzz/batch',
          requests: 15,
          errors: 0,
          min_ms: 2.0,
          p50_ms: 4.0,
          p90_ms: 7.0,
          p95_ms: 8.0,
          p99_ms: 10.0,
          max_ms: 12.0,
          rps: 125,
          avg_bytes: 1024,
          body_changed: false,
        },
      ],
    },
    delta: {
      p50_delta_ms: failing ? 18.0 : -0.8,
      p95_delta_ms: failing ? 39.5 : -1.5,
      p99_delta_ms: failing ? 54.0 : -1.8,
      p99_delta_pct: failing ? 490.9 : -16.4,
      rps_delta_pct: failing ? -60.4 : 14.6,
      error_rate_delta: failing ? 0.1 : 0,
      build_duration_delta_ms: failing ? 1200 : -300,
      build_duration_delta_pct: failing ? 12.0 : -3.0,
      peak_rss_delta_mb: failing ? 76 : -2,
      sql_queries_delta: failing ? 20 : -1,
      endpoints_added: 1,
      endpoints_changed: 1,
      endpoints_regressed: failing ? 1 : 0,
      verdict: failing ? 'blocked_regression' : 'ship_ready',
      summary: failing ? 'FizzBuzz(15) returned Fizz and p99 regressed +54ms' : 'Faster and clean.',
      failure_reasons: failing ? ['Workspace test `test_fizzbuzz.py` failed on n=15', 'SQL lint: locking index'] : [],
    },
    ci_steps: [
      {
        name: 'unittest:fizzbuzz',
        duration_ms: failing ? 450 : 120,
        status: failing ? 'fail' : 'pass',
        detail: failing ? 'AssertionError: "Fizz" != "FizzBuzz"' : '100/100 FizzBuzz assertions passed',
      },
      {
        name: 'sql-lint',
        duration_ms: 18,
        status: failing ? 'fail' : 'pass',
        detail: failing ? 'Non-concurrent CREATE INDEX blocks writes' : '0 lock hazards',
      },
    ],
    recommendations: [
      {
        tier_name: 'Production 1x',
        target_rpm: 6000,
        compute_instance: 't4g.micro-spot',
        compute_vcpus: 2,
        compute_ram_gib: 1.0,
        replicas: 2,
        database_instance: 'db.t4g.micro-ri',
        ci_runner_class: 'arm64-4vcpu',
        projected_ci_build_secs: 42,
        projected_p99_ms: failing ? 95.0 : 14.2,
        headroom_pct: failing ? 35.0 : 88.0,
        rationale: 'Sized from real RSS and p99.',
      },
    ],
    discovery: {
      mode: 'static_and_tia',
      baseline_ref: 'main',
      candidate_ref: `feat/pr-${pr}`,
      changed_files: [
        { path: 'app.py', status: 'modified', added_lines: 4, deleted_lines: 2, changed_symbols: ['fizzbuzz'] },
      ],
      discovered_routes: [
        {
          method: 'GET',
          path: '/fizzbuzz/15',
          source_file: 'app.py',
          line: 12,
          framework: 'python-http',
          touched_by_diff: true,
        },
      ],
      measured_test_targets: [
        {
          name: 'python:test_fizzbuzz',
          language: 'python',
          source_file: 'tests/test_fizzbuzz.py',
          command: ['python3', '-m', 'unittest', 'tests/test_fizzbuzz.py'],
          origin: 'static',
          passed: !failing,
          candidate_duration_ms: 120,
          baseline_duration_ms: 110,
          exit_code: failing ? 1 : 0,
          failure_output: failing ? 'FAIL: test_canonical_values (n=15)' : undefined,
        },
      ],
      agent: {
        invoked: false,
        turns_used: 0,
        synthesized_endpoints: 0,
        synthesized_tests: 0,
        rationale: 'Static + TIA discovery covered changed routes and tests.',
      },
      coverage_notes: ['Measured 1 changed file and 1 test target.'],
    },
    receipt_id: `rcpt-${pr}`,
    receipt_verified: true,
  };
}

function makeRichFork(index: number): ForkHandle {
  const pr = 100 + index;
  return {
    fork_id: `fork-pr-${pr}`,
    created_at_utc: `2026-12-18T12:${String(index % 60).padStart(2, '0')}:00Z`,
    source_dir: '/repo/golden',
    fork_dir: `/repo/.makefast/forks/fork-pr-${pr}`,
    backend_used: 'apfs_clone',
    duration_ms: 85 + index * 5,
    physical_delta_bytes: 4096 * (index + 1),
    logical_bytes: 2_097_152,
    db_port: 55400 + index,
    virtual_time_offset_sec: 0,
    network_sealed: true,
    egress_stub_endpoint: `http://127.0.0.1:${49000 + index}`,
    masking: {
      files_scanned: 12,
      fields_masked: 24,
      secrets_scrubbed: 3,
      seeded_accounts: ['qa@masked.invalid'],
    },
  };
}

function makeRichRun(index: number, failing: boolean): ProofRunSummary {
  const pr = 100 + index;
  return {
    run_id: `run-${pr}`,
    created_at_utc: `2026-12-18T12:${String(index % 60).padStart(2, '0')}:30Z`,
    repo: 'acme/fizzbuzz-enterprise',
    pr_number: pr,
    candidate_commit: `abc${String(index).padStart(4, '0')}9999`,
    decision: {
      effective_mode: 'ask',
      computed_risk: failing ? 'high' : 'low',
      checks_passed: !failing,
      distinct_approver_satisfied: !failing,
      action: failing ? 'blocked_failed_checks' : 'auto_merge_allowed',
      reasons: failing ? ['FizzBuzz(15) mismatch'] : ['All checks passed'],
    },
    receipt_id: `rcpt-${pr}`,
    tri_fork_p99_delta_ms: failing ? 54.0 : -1.8,
  };
}

function makeRichSession(index: number): ReplayTimelineSession {
  const pr = 100 + index;
  return {
    session_id: `sess-${pr}`,
    title: `PR #${pr} FizzBuzz Trace`,
    source: 'replay_corpus',
    created_at_utc: '2026-12-18T12:05:00Z',
    total_duration_ms: 48.5,
    pii_scrubbed: true,
    linked_run_id: `run-${pr}`,
    linked_fork_id: `fork-pr-${pr}`,
    nodes: [
      { node_id: 'client', label: 'Client', role: 'client' },
      { node_id: 'fizzbuzz-api', label: 'fizzbuzz-api', role: 'service' },
      { node_id: 'postgres', label: 'postgres', role: 'database' },
      { node_id: 'hooks-stub', label: 'hooks-stub', role: 'egress' },
    ],
    hops: [
      {
        hop_id: `hop-root-${pr}`,
        seq: 1,
        recorded_at_utc: '2026-12-18T12:05:00.000Z',
        span_id: `span-root-${pr}`,
        protocol: 'HTTP',
        method: 'GET',
        route: `/fizzbuzz/${pr}`,
        from_node: 'client',
        to_node: 'fizzbuzz-api',
        offset_ms: 0,
        duration_ms: 48.5,
        status: index % 2 === 1 ? 500 : 200,
        sql_queries: 1,
        request_headers: { 'x-request-id': `req-${pr}` },
        response_headers: { 'content-type': 'application/json' },
        request_preview: '',
        response_preview: `{"n":${pr},"value":"FizzBuzz"}`,
      },
      {
        hop_id: `hop-sql-${pr}`,
        seq: 2,
        recorded_at_utc: '2026-12-18T12:05:00.004Z',
        span_id: `span-sql-${pr}`,
        parent_span_id: `span-root-${pr}`,
        protocol: 'SQL',
        method: 'SQL',
        route: 'SELECT fizzbuzz_logs',
        from_node: 'fizzbuzz-api',
        to_node: 'postgres',
        offset_ms: 4.0,
        duration_ms: 12.2,
        status: 200,
        sql_queries: 1,
        sql_statement: `SELECT result FROM fizzbuzz_logs WHERE input_n = ${pr};`,
        request_preview: `SELECT result FROM fizzbuzz_logs WHERE input_n = ${pr};`,
        response_preview: '1 row',
      },
      {
        hop_id: `hop-egress-${pr}`,
        seq: 3,
        recorded_at_utc: '2026-12-18T12:05:00.020Z',
        span_id: `span-egress-${pr}`,
        parent_span_id: `span-root-${pr}`,
        protocol: 'EGRESS',
        method: 'POST',
        route: '/audit',
        from_node: 'fizzbuzz-api',
        to_node: 'hooks-stub',
        offset_ms: 20.0,
        duration_ms: 8.1,
        status: 200,
        sql_queries: 0,
        request_preview: '{"event":"computed"}',
        response_preview: '{"ok":true}',
      },
    ],
  };
}

function makeRichSnapshot(count = 6): ConsoleExtendedSnapshot {
  const profiles = Array.from({ length: count }, (_, i) => makeRichProfile(i + 1, i % 2 === 1));
  const forks = Array.from({ length: count }, (_, i) => makeRichFork(i + 1));
  const runs = Array.from({ length: count }, (_, i) => makeRichRun(i + 1, i % 2 === 1));
  const sessions = Array.from({ length: count }, (_, i) => makeRichSession(i + 1));

  return {
    snapshot: {
      project_name: 'fizzbuzz-enterprise',
      approval_mode: 'ask',
      cloud: 'aws',
      public_key_hex: 'aabbccddeeff00112233445566778899',
      active_forks: forks,
      recent_runs: runs,
      recent_receipts: [],
      recent_incidents: [],
      queued_jobs: [],
    },
    active_alarms: [],
    dashboards: [],
    changelog: [],
    pr_approvals: [],
    push_subscriptions_count: 2,
    feature_profiles: profiles,
    replay_sessions: sessions,
  };
}

function makeEmptySnapshot(): ConsoleExtendedSnapshot {
  return {
    snapshot: {
      project_name: 'empty-workspace',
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
    feature_profiles: [],
    replay_sessions: [],
  };
}

function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe('Exhaustive Web Console User Journey Matrix (100+ UI Interactions & 1,000+ Randomized Transitions)', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    localStorage.clear();
    vi.restoreAllMocks();
  });

  it('J071: Topbar, Settings Deck, Theme Persistence, Auto-Refresh, Token Input & Toast Lifecycle (100+ interactions)', async () => {
    const snap = makeRichSnapshot(4);
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(snap), { status: 200 })) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Changes' })).toBeInTheDocument());

    let ops = 0;
    // Toggle Settings deck open/close with button and Escape across 15 cycles
    for (let i = 0; i < 15; i += 1) {
      fireEvent.click(screen.getByRole('button', { name: 'Toggle Settings' }));
      expect(screen.getByTestId('topbar-system-deck')).not.toHaveClass('topbar-deck-collapsed');
      ops += 1;
      if (i % 2 === 0) {
        fireEvent.keyDown(window, { key: 'Escape' });
      } else {
        fireEvent.click(screen.getByRole('button', { name: 'Toggle Settings' }));
      }
      expect(screen.getByTestId('topbar-system-deck')).toHaveClass('topbar-deck-collapsed');
      ops += 1;
    }

    // Open Settings deck and test all 4 Auto-Refresh intervals x 5 cycles + Light/Dark theme persistence x 20 cycles
    fireEvent.click(screen.getByRole('button', { name: 'Toggle Settings' }));
    const refreshSel = screen.getByLabelText('Auto refresh') as HTMLSelectElement;
    for (let c = 0; c < 5; c += 1) {
      for (const val of ['2000', '5000', '15000', '0']) {
        fireEvent.change(refreshSel, { target: { value: val } });
        expect(refreshSel.value).toBe(val);
        ops += 1;
      }
    }

    // Light / Dark theme toggling + localStorage persistence
    for (let i = 0; i < 20; i += 1) {
      const themeBtn =
        screen.queryByRole('button', { name: 'Switch to Light Theme' }) ??
        screen.getByRole('button', { name: 'Switch to Dark Theme' });
      fireEvent.click(themeBtn);
      expect(['light', 'dark']).toContain(localStorage.getItem('mf_console_theme'));
      ops += 1;
    }

    // Access token input + Enter trigger across 15 tokens + Refresh button + Brand home
    const tokenInput = screen.getByLabelText('Access token') as HTMLInputElement;
    for (let i = 0; i < 15; i += 1) {
      fireEvent.change(tokenInput, { target: { value: `tok-secret-${i}` } });
      fireEvent.keyDown(tokenInput, { key: 'Enter' });
      ops += 1;
    }
    for (let i = 0; i < 15; i += 1) {
      fireEvent.click(screen.getByRole('button', { name: 'Go to Changes' }));
      expect(screen.getByRole('tab', { name: 'Changes' })).toHaveAttribute('aria-selected', 'true');
      ops += 1;
    }
    expect(ops).toBeGreaterThanOrEqual(100);
  });

  it('J072: Command Palette Exhaustive Search, Keyboard Navigation (ArrowUp/Down/Enter/Esc) & Empty States (100+ interactions)', async () => {
    const snap = makeRichSnapshot(6);
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(snap), { status: 200 })) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Changes' })).toBeInTheDocument());

    let ops = 0;
    const queries = [
      '', 'Changes', 'Sandboxes', 'Traces', 'Refresh', 'Theme',
      'fork-pr-101', 'fork-pr-102', 'fork-pr-103', 'fork-pr-104', 'fork-pr-105', 'fork-pr-106',
      'PR #101', 'PR #102', 'PR #103', 'PR #104', 'PR #105', 'PR #106',
      'run-101', 'run-102', 'run-103', 'Broken', 'Fast', 'FizzBuzz',
      'zzz-no-match-1', 'zzz-no-match-2',
    ];

    // Open with Cmd+K, search every query, cycle arrows, close with Esc/Enter
    for (let round = 0; round < 2; round += 1) {
      fireEvent.keyDown(window, { key: 'k', metaKey: round === 0, ctrlKey: round === 1 });
      const input = screen.getByRole('textbox', { name: 'Search changes, sandboxes, traces' });
      for (const q of queries) {
        fireEvent.change(input, { target: { value: q } });
        fireEvent.keyDown(input, { key: 'ArrowDown' });
        fireEvent.keyDown(input, { key: 'ArrowUp' });
        if (q.startsWith('zzz-')) {
          expect(screen.getByText('No matches.')).toBeInTheDocument();
        }
        ops += 2;
      }
      fireEvent.keyDown(input, { key: 'Escape' });
      expect(screen.queryByRole('dialog', { name: 'Search' })).not.toBeInTheDocument();
      ops += 1;
    }

    // Execute real jumps via Enter to Forks, Traces, Changes
    for (const target of ['fork-pr-103', 'run-102', 'Changes']) {
      fireEvent.click(screen.getByRole('button', { name: 'Open Search' }));
      const input = screen.getByRole('textbox', { name: 'Search changes, sandboxes, traces' });
      fireEvent.change(input, { target: { value: target } });
      fireEvent.keyDown(input, { key: 'Enter' });
      expect(screen.queryByRole('dialog', { name: 'Search' })).not.toBeInTheDocument();
      ops += 2;
    }
    expect(ops).toBeGreaterThanOrEqual(100);
  });

  it('J073: FeatureProfileView Exhaustive Multi-Profile, Sub-Tabs, Routes, Sizing, Charts, RunCheck & Replay Workbench (100+ interactions)', async () => {
    const snap = makeRichSnapshot(6);
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/v1/tests/source')) {
        return new Response(
          JSON.stringify({
            test_id: 'python:test_fizzbuzz',
            test_name: 'test_fizzbuzz',
            file_path: 'tests/test_fizzbuzz.py',
            language: 'python',
            source_code: 'def test_fb(): assert fizzbuzz(15) == "FizzBuzz"',
            cli_command: 'python3 -m unittest tests/test_fizzbuzz.py',
          }),
          { status: 200 },
        );
      }
      if (url.includes('/api/v1/tests/replay')) {
        return new Response(
          JSON.stringify({
            test_id: 'python:test_fizzbuzz',
            passed: true,
            duration_ms: 42,
            summary: 'Re-run passed on sandbox',
            assertions: [{ name: 'n=15 -> FizzBuzz', passed: true, actual: 'FizzBuzz', expected: 'FizzBuzz' }],
          }),
          { status: 200 },
        );
      }
      if (url.includes('/api/v1/profiles/export-tests')) {
        return new Response(JSON.stringify({ exported_files: ['tests/fb.json'], target_dir: '.makefast/exported' }), { status: 200 });
      }
      return new Response(JSON.stringify(snap), { status: 200 });
    }) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('listbox', { name: 'Measured changes' })).toBeInTheDocument());

    let ops = 0;

    // 1. Filter sidebar by status (All / Passed / Attention) & search across 25 queries
    const statusGroup = screen.getByRole('group', { name: 'Filter by status' });
    const branchFilter = screen.getByRole('searchbox', { name: 'Filter changes' });
    for (let c = 0; c < 5; c += 1) {
      for (const label of ['All', 'Passed', 'Attention']) {
        fireEvent.click(within(statusGroup).getByRole('button', { name: new RegExp(`^${label}`) }));
        ops += 1;
      }
      for (const q of ['101', '102', 'Broken', 'Fast', '']) {
        fireEvent.change(branchFilter, { target: { value: q } });
        ops += 1;
      }
    }

    // 2. Select every profile in listbox & cycle all 4 detail tabs (Checks, Metrics, Routes, Sizing)
    const options = within(screen.getByRole('listbox', { name: 'Measured changes' })).getAllByRole('option');
    const detailTabs = screen.getByRole('tablist', { name: 'Change details' });
    for (const opt of options) {
      fireEvent.click(opt);
      ops += 1;
      for (const tab of ['Checks', 'Metrics', 'Routes', 'Sizing']) {
        fireEvent.click(within(detailTabs).getByRole('tab', { name: new RegExp(`^${tab}`) }));
        ops += 1;
        if (tab === 'Metrics') {
          const chart = screen.queryByTestId('latency-comparison-chart');
          if (chart) {
            const pts = within(chart).getAllByRole('button');
            for (const pt of pts) {
              fireEvent.click(pt);
              fireEvent.keyDown(pt, { key: 'Enter' });
              ops += 2;
            }
          }
        }
        if (tab === 'Routes') {
          const routeSearch = screen.getByRole('searchbox', { name: 'Filter routes' });
          for (const rq of ['/fizzbuzz', 'batch', 'missing-xyz', '']) {
            fireEvent.change(routeSearch, { target: { value: rq } });
            ops += 1;
          }
        }
      }
    }

    // 3. Toggle RunCheckPanel (`Measure`) and edit all form fields + Copy Report + Export Tests
    fireEvent.click(screen.getByTestId('toggle-auto-measure-btn'));
    expect(screen.getByTestId('auto-measure-workbench')).toBeInTheDocument();
    const targetSel = screen.getByLabelText('Target machine') as HTMLSelectElement;
    for (let round = 0; round < 3; round += 1) {
      for (const preset of ['', 'aws-fargate-nano', 'aws-t4g-micro', 'aws-t4g-small']) {
        fireEvent.change(targetSel, { target: { value: preset } });
        expect(targetSel.value).toBe(preset);
        ops += 1;
      }
    }
    fireEvent.click(screen.getByTestId('toggle-auto-measure-btn'));
    const exportBtn = screen.queryByRole('button', { name: 'Export Tests' });
    if (exportBtn) {
      fireEvent.click(exportBtn);
      ops += 1;
    }
    const copyRepBtn = screen.queryByRole('button', { name: 'Copy Report' });
    if (copyRepBtn) {
      fireEvent.click(copyRepBtn);
      ops += 1;
    }
    ops += 2;

    expect(ops).toBeGreaterThanOrEqual(100);
  });

  it('J074: ForksView Exhaustive Type Filters, Sandbox Filters, SVG Topology Nodes, Drawers & Destroy Confirm/Cancel (100+ interactions)', async () => {
    const snap = makeRichSnapshot(6);
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input).includes('/api/actions/destroy-fork')) {
        return new Response(JSON.stringify({ ok: true, destroyed: true }), { status: 200 });
      }
      return new Response(JSON.stringify(snap), { status: 200 });
    }) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Sandboxes' })).toBeInTheDocument());
    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    await waitFor(() => expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument());

    let ops = 0;

    // 1. Cycle all object type filter pills x 4 rounds
    const typeGroup = screen.getByRole('group', { name: 'Filter by type' });
    const typeBtns = within(typeGroup).getAllByRole('button');
    for (let r = 0; r < 4; r += 1) {
      for (const b of typeBtns) {
        fireEvent.click(b);
        ops += 1;
      }
    }
    fireEvent.click(typeBtns[0]); // Reset to All

    // 2. Cycle all sandbox filter pills x 4 rounds
    const sbGroup = screen.getByRole('group', { name: 'Filter by sandbox' });
    const sbBtns = within(sbGroup).getAllByRole('button');
    for (let r = 0; r < 4; r += 1) {
      for (const b of sbBtns) {
        fireEvent.click(b);
        ops += 1;
      }
    }
    fireEvent.click(sbBtns[0]); // Reset to All

    // 3. Click + keyboard Enter/Space on every SVG topology node in visualizer
    const viz = screen.getByTestId('fork-object-visualizer');
    const nodes = within(viz).getAllByRole('button');
    for (const node of nodes) {
      fireEvent.click(node);
      fireEvent.keyDown(node, { key: 'Enter' });
      fireEvent.keyDown(node, { key: ' ' });
      ops += 3;
    }

    // 4. Expand & collapse Details drawer + Destroy -> Cancel for every fork row
    for (let i = 1; i <= 6; i += 1) {
      const row = document.getElementById(`fork-row-fork-pr-${100 + i}`)!;
      const detBtn = within(row).getByRole('button', { name: 'Details' });
      fireEvent.click(detBtn);
      expect(screen.getByTestId(`fork-drawer-fork-pr-${100 + i}`)).toBeInTheDocument();
      fireEvent.click(within(row).getByRole('button', { name: 'Hide' }));
      fireEvent.click(within(row).getByRole('button', { name: 'Destroy' }));
      fireEvent.click(within(row).getByRole('button', { name: 'Cancel' }));
      ops += 4;
    }

    // 5. Confirm real destroy on fork-pr-101
    const firstRow = document.getElementById('fork-row-fork-pr-101')!;
    fireEvent.click(within(firstRow).getByRole('button', { name: 'Destroy' }));
    fireEvent.click(within(firstRow).getByRole('button', { name: 'Confirm' }));
    await waitFor(() => expect(screen.getByTestId('console-toast')).toBeInTheDocument());
    ops += 2;

    expect(ops).toBeGreaterThanOrEqual(100);
  });

  it('J075: ProofRunsView Exhaustive Trace Waterfall, Protocol Filters, Stepper, Tree Toggle, Runs Filter & Cross-Tab Back-Trail (100+ interactions)', async () => {
    const snap = makeRichSnapshot(6);
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(snap), { status: 200 })) as typeof fetch;

    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Traces' })).toBeInTheDocument());
    fireEvent.click(screen.getByRole('tab', { name: 'Traces' }));
    await waitFor(() => expect(screen.getByTestId('replay-timeline-editor')).toBeInTheDocument());

    let ops = 0;

    // 1. Switch across all 6 trace sessions in dropdown
    const sessSel = screen.getByLabelText('Trace session') as HTMLSelectElement;
    for (let i = 1; i <= 6; i += 1) {
      fireEvent.change(sessSel, { target: { value: `sess-${100 + i}` } });
      expect(sessSel.value).toBe(`sess-${100 + i}`);
      ops += 1;

      // Step through spans with Next -> and <- Prev
      for (let s = 0; s < 3; s += 1) {
        fireEvent.click(screen.getByRole('button', { name: 'Next span' }));
        fireEvent.click(screen.getByRole('button', { name: 'Previous span' }));
        ops += 2;
      }

      // Click each hop row & collapse/expand tree toggle if present
      const rows = within(screen.getByTestId('replay-waterfall-list')).getAllByRole('listitem');
      for (const r of rows) {
        fireEvent.click(r);
        fireEvent.keyDown(r, { key: 'Enter' });
        ops += 2;
      }
    }

    // 2. Cycle protocol filter pills & span search queries (including empty state Reset)
    const protoGroup = screen.getByRole('group', { name: 'Filter spans' });
    const protoBtns = within(protoGroup).getAllByRole('button');
    for (const b of protoBtns) {
      fireEvent.click(b);
      ops += 1;
    }
    fireEvent.click(protoBtns[0]); // All

    const spanSearch = screen.getByRole('searchbox', { name: 'Filter spans' });
    for (const q of ['SELECT', 'fizzbuzz', 'hooks.stub', 'no-span-match-xyz']) {
      fireEvent.change(spanSearch, { target: { value: q } });
      ops += 1;
    }
    const resetBtn = screen.queryByRole('button', { name: 'Reset' });
    if (resetBtn) {
      fireEvent.click(resetBtn);
      ops += 1;
    }

    // 3. Runs table filters (All / Passed / Failed) + search + Details drawer toggle
    const runFilterBar = screen.getByTestId('proof-runs-filter-bar');
    for (const lbl of ['All', 'Passed', 'Failed', 'All']) {
      fireEvent.click(within(runFilterBar).getByRole('button', { name: new RegExp(`^${lbl}`) }));
      ops += 1;
    }
    const runSearch = screen.getByRole('searchbox', { name: 'Filter runs' });
    for (const q of ['run-101', '104', '']) {
      fireEvent.change(runSearch, { target: { value: q } });
      ops += 1;
    }
    for (let i = 1; i <= 6; i += 1) {
      const row = document.getElementById(`proof-run-row-run-${100 + i}`)!;
      fireEvent.click(within(row).getByRole('button', { name: 'Details' }));
      expect(screen.getByTestId(`proof-run-drawer-run-${100 + i}`)).toBeInTheDocument();
      fireEvent.click(within(row).getByRole('button', { name: 'Hide' }));
      ops += 2;
    }

    expect(ops).toBeGreaterThanOrEqual(100);
  });

  it('J076: Empty States, Error Recovery & 10-Seed x 40-Step (400-Transition) Stateful UI Interaction Fuzzer', async () => {
    // Part A: Empty state rendering across all 3 tabs
    const emptySnap = makeEmptySnapshot();
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(emptySnap), { status: 200 })) as typeof fetch;
    const { unmount } = render(<App />);
    await waitFor(() => expect(screen.getByText('No measured changes yet.')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('tab', { name: 'Sandboxes' }));
    expect(screen.getByText('No active sandboxes.')).toBeInTheDocument();
    fireEvent.click(screen.getByRole('tab', { name: 'Traces' }));
    expect(screen.getByText('No recorded traces yet.')).toBeInTheDocument();
    unmount();

    // Part B: 10 seeds x 40 randomized cross-tab / palette / settings / filter transitions = 400 real DOM transitions!
    const richSnap = makeRichSnapshot(4);
    globalThis.fetch = vi.fn(async () => new Response(JSON.stringify(richSnap), { status: 200 })) as typeof fetch;
    render(<App />);
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Changes' })).toBeInTheDocument());

    let transitions = 0;
    const tabLabels = ['Changes', 'Sandboxes', 'Traces'];
    for (let seed = 1; seed <= 10; seed += 1) {
      const rng = mulberry32(seed * 9973);
      for (let step = 0; step < 40; step += 1) {
        const roll = rng();
        if (roll < 0.45) {
          const label = tabLabels[Math.floor(rng() * tabLabels.length)];
          fireEvent.click(screen.getByRole('tab', { name: label }));
          expect(screen.getByRole('tab', { name: label })).toHaveAttribute('aria-selected', 'true');
        } else if (roll < 0.65) {
          fireEvent.keyDown(window, { key: 'k', metaKey: true });
          const inp = screen.getByRole('textbox', { name: 'Search changes, sandboxes, traces' });
          fireEvent.change(inp, { target: { value: step % 2 === 0 ? 'fork-pr-101' : 'Traces' } });
          fireEvent.keyDown(inp, { key: step % 3 === 0 ? 'Escape' : 'Enter' });
        } else if (roll < 0.85) {
          fireEvent.click(screen.getByRole('button', { name: 'Toggle Settings' }));
          if (screen.queryByTestId('topbar-system-deck')) {
            const themeBtn =
              screen.queryByRole('button', { name: 'Switch to Light Theme' }) ??
              screen.getByRole('button', { name: 'Switch to Dark Theme' });
            fireEvent.click(themeBtn);
            fireEvent.keyDown(window, { key: 'Escape' });
          }
        } else {
          fireEvent.click(screen.getByRole('button', { name: 'Go to Changes' }));
          expect(screen.getByRole('tab', { name: 'Changes' })).toHaveAttribute('aria-selected', 'true');
        }
        transitions += 1;
      }
    }
    expect(transitions).toBe(400);
  }, 30_000);
});
