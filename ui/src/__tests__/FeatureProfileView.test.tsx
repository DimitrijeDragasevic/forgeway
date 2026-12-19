import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { FeatureProfileView } from '../components/FeatureProfileView';
import type { FeatureComparisonProfile } from '../types';

function makeProfile(overrides?: Partial<FeatureComparisonProfile>): FeatureComparisonProfile {
  return {
    profile_id: 'prof-1',
    created_at_utc: '2026-12-17T12:00:00Z',
    app_name: 'shop',
    feature_name: 'PR #42 · Faster Search',
    baseline_ref: 'main',
    candidate_ref: 'feat/search@abc1234',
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
      total_requests: 50,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 10,
      p95_ms: 20,
      p99_ms: 30,
      max_ms: 40,
      throughput_rps: 100,
      peak_rss_mb: 120,
      estimated_cpu_cores_used: 0.5,
      sql_queries_total: 10,
      endpoints: [
        {
          method: 'GET',
          path: '/api/search',
          requests: 50,
          errors: 0,
          min_ms: 3,
          p50_ms: 10,
          p90_ms: 18,
          p95_ms: 20,
          p99_ms: 30,
          max_ms: 40,
          rps: 100,
          avg_bytes: 512,
          status_codes: { '200': 50 },
          baseline_status: 200,
          candidate_status: 200,
        },
      ],
    },
    candidate_workload: {
      label: 'feat/search',
      origin: 'http://127.0.0.1:4102',
      total_requests: 50,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 6,
      p95_ms: 12,
      p99_ms: 18,
      max_ms: 25,
      throughput_rps: 160,
      peak_rss_mb: 124,
      estimated_cpu_cores_used: 0.5,
      sql_queries_total: 8,
      endpoints: [
        {
          method: 'GET',
          path: '/api/search',
          requests: 50,
          errors: 0,
          min_ms: 2,
          p50_ms: 6,
          p90_ms: 10,
          p95_ms: 12,
          p99_ms: 18,
          max_ms: 25,
          rps: 160,
          avg_bytes: 520,
          status_codes: { '200': 50 },
          baseline_status: 200,
          candidate_status: 200,
          body_changed: true,
          json_diff_summary: 'Added field `rank_score`',
        },
        {
          method: 'GET',
          path: '/api/suggest',
          requests: 50,
          errors: 0,
          min_ms: 1,
          p50_ms: 4,
          p90_ms: 7,
          p95_ms: 8,
          p99_ms: 11,
          max_ms: 15,
          rps: 160,
          avg_bytes: 200,
          status_codes: { '200': 50 },
          baseline_status: 404,
          candidate_status: 200,
        },
      ],
    },
    delta: {
      p50_delta_ms: -4,
      p95_delta_ms: -8,
      p99_delta_ms: -12,
      p99_delta_pct: -40,
      rps_delta_pct: 60,
      error_rate_delta: 0,
      build_duration_delta_ms: 0,
      build_duration_delta_pct: 0,
      peak_rss_delta_mb: 4,
      sql_queries_delta: -2,
      endpoints_added: 1,
      endpoints_changed: 1,
      endpoints_regressed: 0,
      verdict: 'ship_ready',
      summary: 'Faster p99.',
    },
    ci_steps: [
      { name: 'cargo-test', status: 'passed', duration_ms: 850 },
      { name: 'sql-lint', status: 'passed', duration_ms: 95 },
    ],
    recommendations: [
      {
        tier_name: 'Production',
        target_rpm: 10000,
        compute_instance: 'c7g.large',
        compute_vcpus: 2,
        compute_ram_gib: 4,
        replicas: 2,
        database_instance: 'db.r6g.large',
        ci_runner_class: '4-core',
        projected_ci_build_secs: 20,
        projected_p99_ms: 21,
        headroom_pct: 58,
        rationale: 'Balanced headroom.',
      },
    ],
    receipt_id: 'rcpt-42',
    receipt_verified: true,
    fork_latency_ms: 95,
    ...overrides,
  };
}

describe('FeatureProfileView (Changes tab)', () => {
  const originalFetch = globalThis.fetch;

  afterEach(() => {
    globalThis.fetch = originalFetch;
    vi.restoreAllMocks();
  });

  it('switches cleanly across Checks, Metrics, Routes, and Sizing tabs', () => {
    render(<FeatureProfileView profiles={[makeProfile()]} />);

    expect(screen.getByText('PR #42 · Faster Search')).toBeInTheDocument();
    expect(screen.getByTestId('ci-waterfall-chart')).toBeInTheDocument();

    // Metrics tab
    fireEvent.click(screen.getByRole('tab', { name: 'Metrics' }));
    expect(screen.getByTestId('metrics-comparison-table')).toBeInTheDocument();
    expect(screen.getByTestId('latency-comparison-chart')).toBeInTheDocument();

    // Routes tab + expand JSON diff
    fireEvent.click(screen.getByRole('tab', { name: /Routes/ }));
    expect(screen.getByTestId('endpoint-diff-explorer')).toBeInTheDocument();
    fireEvent.click(screen.getByText('/api/search'));
    expect(screen.getByText('Added field `rank_score`')).toBeInTheDocument();

    // Sizing tab
    fireEvent.click(screen.getByRole('tab', { name: /Sizing/ }));
    expect(screen.getByTestId('machine-sizing-table')).toHaveTextContent('c7g.large');
  });

  it('opens check source & replays test on a sandbox', async () => {
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.includes('/api/v1/tests/source')) {
        return new Response(
          JSON.stringify({
            test_id: 'ci-cargo-test',
            test_name: 'cargo-test',
            file_path: 'tests/search.rs',
            start_line: 12,
            language: 'rust',
            source_code: 'fn test_search() { assert!(true); }',
            cli_command: 'cargo test search',
          }),
          { status: 200 }
        );
      }
      if (url.includes('/api/v1/tests/replay')) {
        return new Response(
          JSON.stringify({
            test_id: 'ci-cargo-test',
            test_name: 'cargo-test',
            fork_id: 'fork-pr-42',
            passed: true,
            duration_ms: 88,
            exit_code: 0,
            executed_command: 'cargo test search',
            assertions: [],
            output_log: 'test result: ok. 1 passed',
          }),
          { status: 200 }
        );
      }
      return new Response('{}', { status: 200 });
    }) as typeof fetch;

    render(<FeatureProfileView profiles={[makeProfile()]} />);
    fireEvent.click(screen.getByRole('button', { name: 'Inspect cargo-test' }));

    await waitFor(() => {
      expect(screen.getByTestId('test-source-code')).toHaveTextContent('fn test_search()');
    });

    fireEvent.click(screen.getByTestId('run-test-replay-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('test-replay-result')).toHaveTextContent('test result: ok');
    });
  });

  it('runs Measure Check from empty state and invokes onProfileCreated', async () => {
    const created = makeProfile({ profile_id: 'prof-new', feature_name: 'feat/new-check' });
    const onCreated = vi.fn();

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      if (String(input).includes('/api/v1/profiles/auto-measure')) {
        return new Response(
          JSON.stringify({
            profile: created,
            discovery: {
              baseline_ref: 'main',
              candidate_ref: 'HEAD',
              changed_files: [],
              discovered_routes: [],
              measured_test_targets: [],
              sql_migration_files: [],
              coverage_notes: [],
            },
          }),
          { status: 200 }
        );
      }
      return new Response('{}', { status: 200 });
    }) as typeof fetch;

    render(<FeatureProfileView profiles={[]} onProfileCreated={onCreated} />);
    fireEvent.click(screen.getByRole('button', { name: 'Run Check' }));
    fireEvent.click(screen.getByTestId('run-auto-measure-btn'));

    await waitFor(() => {
      expect(onCreated).toHaveBeenCalledTimes(1);
    });
  });

  it('surfaces failed test details in PR failure report, opens inline inspector, and copies Markdown report', () => {
    const navigate = vi.fn();
    const copyText = vi.fn();
    const failingProfile = makeProfile({
      delta: {
        ...makeProfile().delta,
        verdict: 'blocked_regression',
        summary: 'Test failed: test_discount_overflow',
        failure_reasons: [
          'Test `test_discount_overflow` failed (exit 1, 21ms). Why: Check negative discount edge case. Measured: Total never drops below zero.',
        ],
      },
      discovery: {
        mode: 'deterministic',
        baseline_ref: 'main',
        candidate_ref: 'feat/discount',
        changed_files: [
          {
            path: 'src/checkout.py',
            status: 'modified',
            added_lines: 10,
            deleted_lines: 3,
          },
        ],
        discovered_routes: [],
        measured_test_targets: [
          {
            name: 'test_discount_overflow',
            language: 'python',
            source_file: 'tests/test_discount_overflow.py',
            command: ['python3', 'tests/test_discount_overflow.py'],
            origin: 'workspace_test',
            rationale: 'Check negative discount edge case.',
            measures: 'Total never drops below zero.',
            source_code: 'assert apply_discount(100, 150) == 0\n',
            passed: false,
            exit_code: 1,
            failure_output: 'AssertionError: got -50 expected 0',
            baseline_duration_ms: 18,
            candidate_duration_ms: 21,
            delta_ms: 3,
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

    globalThis.fetch = vi.fn(async () => new Response('{}', { status: 404 })) as typeof fetch;

    render(
      <FeatureProfileView
        profiles={[failingProfile]}
        navigator={{
          navigate,
          consumeIntent: vi.fn(),
          copyText,
          goBack: vi.fn(),
        }}
      />
    );

    const failureReport = screen.getByTestId('pr-failure-report');
    expect(failureReport).toHaveTextContent('Why this PR failed');
    expect(failureReport).toHaveTextContent('test_discount_overflow');
    expect(failureReport).toHaveTextContent('Check negative discount edge case.');
    expect(failureReport).toHaveTextContent('Total never drops below zero.');
    expect(failureReport).toHaveTextContent('AssertionError: got -50 expected 0');

    // Clicking Inspect opens the inline code & sandbox replay workbench right on Changes
    fireEvent.click(screen.getByRole('button', { name: 'Inspect →' }));
    expect(screen.getByTestId('test-source-code')).toHaveTextContent(
      'assert apply_discount(100, 150) == 0'
    );

    // Copy Report produces Markdown including failure reasons and tests table
    fireEvent.click(screen.getByRole('button', { name: 'Copy Report' }));
    expect(copyText).toHaveBeenCalledTimes(1);
    const copiedMarkdown = copyText.mock.calls[0][0] as string;
    expect(copiedMarkdown).toContain('## Why This PR Failed');
    expect(copiedMarkdown).toContain('### Tests');
    expect(copiedMarkdown).toContain('test_discount_overflow');
  });

  it('shows compact AI card only when genai delta is present', () => {
    const { rerender } = render(<FeatureProfileView profiles={[makeProfile()]} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Metrics' }));
    expect(screen.queryByTestId('genai-delta-card')).toBeNull();

    const aiProfile = makeProfile({
      genai: {
        base: {
          calls: 10,
          input_tokens: 10000,
          output_tokens: 2000,
          cache_read_tokens: 4000,
          tokens_per_req: 1200,
          cache_hit_rate: 0.4,
          total_cost_usd: 0.04,
          cost_per_req_usd: 0.004,
          llm_p95_ms: 48,
          handoffs: 10,
          handoff_p95_ms: 12,
          handoff_success_rate: 1.0,
          guardrail_violations: 0,
          guardrail_rate: 0,
          eval_scores: { TaskCompletion: 0.95 },
        },
        candidate: {
          calls: 10,
          input_tokens: 12000,
          output_tokens: 2400,
          cache_read_tokens: 4000,
          tokens_per_req: 1440,
          cache_hit_rate: 0.33,
          total_cost_usd: 0.05,
          cost_per_req_usd: 0.005,
          llm_p95_ms: 52,
          handoffs: 10,
          handoff_p95_ms: 14,
          handoff_success_rate: 0.9,
          guardrail_violations: 1,
          guardrail_rate: 0.1,
          eval_scores: { TaskCompletion: 0.9 },
        },
        cost_delta_pct: 25,
        tokens_delta_pct: 20,
        llm_p95_delta_ms: 4,
        handoff_p95_delta_ms: 2,
        handoff_success_delta: -0.1,
        guardrail_rate_delta: 0.1,
        eval_deltas: { TaskCompletion: -0.05 },
      },
    });
    rerender(<FeatureProfileView profiles={[aiProfile]} />);
    const card = screen.getByTestId('genai-delta-card');
    expect(card).toHaveTextContent('AI');
    expect(card).toHaveTextContent('Cost/req');
    expect(card).toHaveTextContent('$0.0050');
    expect(card).toHaveTextContent('Tokens/req');
    expect(card).toHaveTextContent('Handoff OK');
    expect(card).toHaveTextContent('Guardrails');
    expect(card).toHaveTextContent('TaskCompletion');
  });
});
