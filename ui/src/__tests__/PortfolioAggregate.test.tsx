import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { FeatureProfileView } from '../components/FeatureProfileView';
import type {
  ConsoleExtendedSnapshot,
  FeatureAggregateRow,
  FeatureComparisonProfile,
  FeaturePortfolioAggregate,
  MetricDistributionStats,
} from '../types';

function computeExactStats(values: number[]): MetricDistributionStats {
  if (values.length === 0) {
    return { count: 0, min: 0, p50: 0, mean: 0, p95: 0, max: 0, std_dev: 0, sum: 0 };
  }
  const sorted = [...values].sort((a, b) => a - b);
  const sum = sorted.reduce((acc, v) => acc + v, 0);
  const mean = sum / sorted.length;
  const variance =
    sorted.reduce((acc, v) => acc + (v - mean) * (v - mean), 0) / sorted.length;
  const percentile = (p: number) => {
    const idx = (p / 100) * (sorted.length - 1);
    const lo = Math.floor(idx);
    const hi = Math.ceil(idx);
    if (lo === hi) return sorted[lo];
    return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
  };
  return {
    count: sorted.length,
    min: sorted[0],
    p50: percentile(50),
    mean,
    p95: percentile(95),
    max: sorted[sorted.length - 1],
    std_dev: Math.sqrt(variance),
    sum,
  };
}

function build20FeatureFixture(): {
  profiles: FeatureComparisonProfile[];
  aggregate: FeaturePortfolioAggregate;
} {
  const specs: Array<{
    slug: string;
    name: string;
    verdict: 'ship_ready' | 'review_perf' | 'blocked_regression';
    baseP99: number;
    candP99: number;
    baseP50: number;
    candP50: number;
    baseRps: number;
    candRps: number;
    baseRss: number;
    candRss: number;
    buildMs: number;
    buildDeltaMs: number;
    forkMs: number;
  }> = [
    { slug: 'zero-copy-cache', name: 'Zero-Copy Ledger Cache', verdict: 'ship_ready', baseP99: 38.4, candP99: 29.1, baseP50: 11.2, candP50: 8.4, baseRps: 940, candRps: 1185, baseRss: 248, candRss: 232, buildMs: 16900, buildDeltaMs: -1500, forkMs: 11 },
    { slug: 'simd-json', name: 'SIMD JSON Serializer', verdict: 'ship_ready', baseP99: 36.0, candP99: 28.2, baseP50: 10.5, candP50: 8.1, baseRps: 980, candRps: 1210, baseRss: 240, candRss: 229, buildMs: 17200, buildDeltaMs: -800, forkMs: 10 },
    { slug: 'pg-pool-mux', name: 'PG Pool Multiplexer', verdict: 'ship_ready', baseP99: 42.1, candP99: 31.8, baseP50: 12.1, candP50: 9.2, baseRps: 910, candRps: 1140, baseRss: 256, candRss: 244, buildMs: 17450, buildDeltaMs: -600, forkMs: 12 },
    { slug: 'edge-brotli', name: 'Edge Brotli Compression', verdict: 'ship_ready', baseP99: 34.5, candP99: 30.29, baseP50: 9.8, candP50: 8.6, baseRps: 1020, candRps: 1125, baseRss: 235, candRss: 231, buildMs: 16800, buildDeltaMs: -400, forkMs: 9 },
    { slug: 'async-webhooks', name: 'Async Webhook Dispatcher', verdict: 'ship_ready', baseP99: 40.0, candP99: 33.4, baseP50: 11.4, candP50: 9.5, baseRps: 950, candRps: 1080, baseRss: 242, candRss: 248, buildMs: 18100, buildDeltaMs: 200, forkMs: 11 },
    { slug: 'prepared-stmts', name: 'Prepared SQL Cache', verdict: 'ship_ready', baseP99: 39.2, candP99: 32.1, baseP50: 10.9, candP50: 8.9, baseRps: 960, candRps: 1110, baseRss: 250, candRss: 246, buildMs: 17300, buildDeltaMs: -350, forkMs: 10 },
    { slug: 'http3-quic', name: 'HTTP/3 QUIC Termination', verdict: 'ship_ready', baseP99: 37.8, candP99: 33.5, baseP50: 10.2, candP50: 9.1, baseRps: 990, candRps: 1075, baseRss: 238, candRss: 235, buildMs: 17900, buildDeltaMs: 150, forkMs: 13 },
    { slug: 'batch-audit', name: 'Batched Audit Writer', verdict: 'ship_ready', baseP99: 41.5, candP99: 35.1, baseP50: 11.8, candP50: 9.8, baseRps: 930, candRps: 1045, baseRss: 246, candRss: 241, buildMs: 17600, buildDeltaMs: -120, forkMs: 11 },
    { slug: 'jwt-eddsa', name: 'EdDSA Token Verifier', verdict: 'ship_ready', baseP99: 35.2, candP99: 31.4, baseP50: 9.6, candP50: 8.7, baseRps: 1010, candRps: 1095, baseRss: 230, candRss: 226, buildMs: 16600, buildDeltaMs: -900, forkMs: 9 },
    { slug: 'arena-alloc', name: 'Request Arena Allocator', verdict: 'ship_ready', baseP99: 38.9, candP99: 30.7, baseP50: 11.0, candP50: 8.5, baseRps: 945, candRps: 1160, baseRss: 252, candRss: 218, buildMs: 17100, buildDeltaMs: -500, forkMs: 10 },
    { slug: 'cursor-paging', name: 'Keyset Cursor Paging', verdict: 'ship_ready', baseP99: 44.0, candP99: 36.2, baseP50: 12.6, candP50: 10.1, baseRps: 890, candRps: 1030, baseRss: 244, candRss: 239, buildMs: 17500, buildDeltaMs: -250, forkMs: 12 },
    { slug: 'bloom-dedup', name: 'Bloom Filter Idempotency', verdict: 'ship_ready', baseP99: 37.0, candP99: 32.8, baseP50: 10.4, candP50: 9.3, baseRps: 970, candRps: 1060, baseRss: 241, candRss: 249, buildMs: 17850, buildDeltaMs: 100, forkMs: 11 },
    { slug: 'tiered-cache', name: 'L2 NVMe Read Cache', verdict: 'ship_ready', baseP99: 43.2, candP99: 34.0, baseP50: 12.0, candP50: 9.4, baseRps: 905, candRps: 1115, baseRss: 255, candRss: 264, buildMs: 18250, buildDeltaMs: 320, forkMs: 14 },
    { slug: 'rate-token', name: 'Token Bucket Limiter', verdict: 'ship_ready', baseP99: 36.4, candP99: 34.1, baseP50: 10.1, candP50: 9.6, baseRps: 985, candRps: 1020, baseRss: 236, candRss: 234, buildMs: 17050, buildDeltaMs: -180, forkMs: 10 },
    { slug: 'graphql-plan', name: 'GraphQL Query Planner', verdict: 'review_perf', baseP99: 38.0, candP99: 42.6, baseP50: 11.1, candP50: 12.2, baseRps: 950, candRps: 912, baseRss: 245, candRss: 268, buildMs: 19100, buildDeltaMs: 950, forkMs: 12 },
    { slug: 'bm25-search', name: 'BM25 Full-Text Index', verdict: 'review_perf', baseP99: 39.5, candP99: 44.8, baseP50: 11.3, candP50: 12.6, baseRps: 940, candRps: 958, baseRss: 249, candRss: 279, buildMs: 19400, buildDeltaMs: 1150, forkMs: 13 },
    { slug: 'audit-enrich', name: 'PII GeoIP Enricher', verdict: 'review_perf', baseP99: 37.2, candP99: 41.9, baseP50: 10.6, candP50: 11.8, baseRps: 965, candRps: 930, baseRss: 240, candRss: 258, buildMs: 18900, buildDeltaMs: 740, forkMs: 11 },
    { slug: 'pdf-invoice', name: 'Inline PDF Invoice Gen', verdict: 'review_perf', baseP99: 40.4, candP99: 46.1, baseP50: 11.7, candP50: 13.0, baseRps: 925, candRps: 895, baseRss: 251, candRss: 285, buildMs: 19800, buildDeltaMs: 1400, forkMs: 15 },
    { slug: 'nplus1-orm', name: 'ORM Eager Join Refactor', verdict: 'blocked_regression', baseP99: 35.0, candP99: 71.4, baseP50: 10.0, candP50: 21.5, baseRps: 960, candRps: 590, baseRss: 242, candRss: 334, buildMs: 20500, buildDeltaMs: 2200, forkMs: 12 },
    { slug: 'sync-crypto', name: 'Sync Scrypt Password KDF', verdict: 'blocked_regression', baseP99: 22.48, candP99: 70.6, baseP50: 8.2, candP50: 24.4, baseRps: 1000, candRps: 480, baseRss: 238, candRss: 362, buildMs: 21200, buildDeltaMs: 2800, forkMs: 14 },
  ];

  const rows: FeatureAggregateRow[] = [];
  const profiles: FeatureComparisonProfile[] = [];

  specs.forEach((s, i) => {
    const idx = i + 1;
    const profileId = `prof-f${String(idx).padStart(2, '0')}-${s.slug}`;
    const p50Delta = Number((s.candP50 - s.baseP50).toFixed(2));
    const baseP95 = Number((s.baseP99 * 0.72).toFixed(2));
    const candP95 = Number((s.candP99 * 0.72).toFixed(2));
    const p95Delta = Number((candP95 - baseP95).toFixed(2));
    const p99Delta = Number((s.candP99 - s.baseP99).toFixed(2));
    const p99DeltaPct = Number((((s.candP99 - s.baseP99) / s.baseP99) * 100).toFixed(2));
    const rpsDeltaPct = Number((((s.candRps - s.baseRps) / s.baseRps) * 100).toFixed(2));
    const rssDelta = Number((s.candRss - s.baseRss).toFixed(1));
    const endpointsRegressed = s.verdict === 'blocked_regression' ? 2 : 0;

    rows.push({
      index: idx,
      profile_id: profileId,
      feature_name: s.name,
      baseline_ref: 'main@a1b2c3d',
      candidate_ref: `feat/${s.slug}@${String(idx).padStart(4, '0')}ef`,
      verdict: s.verdict,
      receipt_verified: true,
      baseline_requests: 5000,
      candidate_requests: 5000,
      baseline_p50_ms: s.baseP50,
      candidate_p50_ms: s.candP50,
      p50_delta_ms: p50Delta,
      baseline_p95_ms: baseP95,
      candidate_p95_ms: candP95,
      p95_delta_ms: p95Delta,
      baseline_p99_ms: s.baseP99,
      candidate_p99_ms: s.candP99,
      p99_delta_ms: p99Delta,
      p99_delta_pct: p99DeltaPct,
      baseline_rps: s.baseRps,
      candidate_rps: s.candRps,
      rps_delta_pct: rpsDeltaPct,
      baseline_rss_mb: s.baseRss,
      candidate_rss_mb: s.candRss,
      peak_rss_delta_mb: rssDelta,
      build_duration_ms: s.buildMs,
      build_duration_delta_ms: s.buildDeltaMs,
      fork_latency_ms: s.forkMs,
      candidate_error_rate_pct: 0,
      endpoints_added: 1,
      endpoints_changed: 1,
      endpoints_regressed: endpointsRegressed,
    });

    profiles.push({
      profile_id: profileId,
      created_at_utc: `2026-12-08T12:${String(idx).padStart(2, '0')}:00Z`,
      app_name: 'checkout-platform',
      feature_name: s.name,
      baseline_ref: 'main@a1b2c3d',
      candidate_ref: `feat/${s.slug}@${String(idx).padStart(4, '0')}ef`,
      fork_latency_ms: s.forkMs,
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
        disk_free_gib: 620,
        load_avg_1m: 1.2,
        load_avg_5m: 1.1,
        load_avg_15m: 1.0,
        compute_power_index: 3.25,
        machine_tier: 'workstation',
      },
      baseline_build: {
        label: 'baseline',
        command: 'cargo build --release',
        duration_ms: s.buildMs - s.buildDeltaMs,
        peak_rss_mb: 1400,
        cpu_user_ms: 40000,
        cpu_sys_ms: 3000,
        exit_code: 0,
        succeeded: true,
      },
      candidate_build: {
        label: 'candidate',
        command: 'cargo build --release',
        duration_ms: s.buildMs,
        peak_rss_mb: 1380,
        cpu_user_ms: 38000,
        cpu_sys_ms: 2800,
        exit_code: 0,
        succeeded: true,
      },
      baseline_workload: {
        label: 'baseline',
        origin: 'http://127.0.0.1:18080',
        total_requests: 5000,
        total_errors: 0,
        error_rate: 0,
        p50_ms: s.baseP50,
        p95_ms: baseP95,
        p99_ms: s.baseP99,
        max_ms: s.baseP99 * 1.4,
        throughput_rps: s.baseRps,
        peak_rss_mb: s.baseRss,
        estimated_cpu_cores_used: 1.5,
        sql_queries_total: 10000,
        endpoints: [],
      },
      candidate_workload: {
        label: 'candidate',
        origin: 'http://127.0.0.1:18081',
        total_requests: 5000,
        total_errors: 0,
        error_rate: 0,
        p50_ms: s.candP50,
        p95_ms: candP95,
        p99_ms: s.candP99,
        max_ms: s.candP99 * 1.4,
        throughput_rps: s.candRps,
        peak_rss_mb: s.candRss,
        estimated_cpu_cores_used: 1.3,
        sql_queries_total: 8000,
        endpoints: [],
      },
      delta: {
        p50_delta_ms: p50Delta,
        p95_delta_ms: p95Delta,
        p99_delta_ms: p99Delta,
        p99_delta_pct: p99DeltaPct,
        rps_delta_pct: rpsDeltaPct,
        error_rate_delta: 0,
        build_duration_delta_ms: s.buildDeltaMs,
        build_duration_delta_pct: Number(
          ((s.buildDeltaMs / Math.max(1, s.buildMs - s.buildDeltaMs)) * 100).toFixed(1)
        ),
        peak_rss_delta_mb: rssDelta,
        sql_queries_delta: -2000,
        endpoints_added: 1,
        endpoints_changed: 1,
        endpoints_regressed: endpointsRegressed,
        verdict: s.verdict,
        summary: `Profile summary for ${s.name}`,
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
          projected_ci_build_secs: 21.4,
          projected_p99_ms: s.candP99,
          headroom_pct: 74,
          rationale: 'Right-sized Graviton fleet.',
        },
      ],
      ci_steps: [],
      receipt_id: `rcpt-f${String(idx).padStart(2, '0')}`,
      receipt_verified: true,
    });
  });

  const aggregate: FeaturePortfolioAggregate = {
    app_name: 'checkout-platform',
    total_features: 20,
    verified_receipts_count: 20,
    ship_ready_count: 14,
    review_perf_count: 4,
    blocked_regression_count: 2,
    ship_ready_pct: 70.0,
    review_perf_pct: 20.0,
    blocked_regression_pct: 10.0,
    total_requests_measured: 200_000,
    total_errors_observed: 0,
    aggregate_error_rate_pct: 0.0,
    total_endpoints_added: 20,
    total_endpoints_changed: 20,
    total_endpoints_regressed: 4,
    p50_delta_ms: computeExactStats(rows.map((r) => r.p50_delta_ms)),
    p95_delta_ms: computeExactStats(rows.map((r) => r.p95_delta_ms)),
    p99_delta_ms: computeExactStats(rows.map((r) => r.p99_delta_ms)),
    p99_delta_pct: computeExactStats(rows.map((r) => r.p99_delta_pct)),
    rps_delta_pct: computeExactStats(rows.map((r) => r.rps_delta_pct)),
    candidate_p50_ms: computeExactStats(rows.map((r) => r.candidate_p50_ms)),
    candidate_p95_ms: computeExactStats(rows.map((r) => r.candidate_p95_ms)),
    candidate_p99_ms: computeExactStats(rows.map((r) => r.candidate_p99_ms)),
    candidate_rps: computeExactStats(rows.map((r) => r.candidate_rps)),
    candidate_rss_mb: computeExactStats(rows.map((r) => r.candidate_rss_mb)),
    peak_rss_delta_mb: computeExactStats(rows.map((r) => r.peak_rss_delta_mb)),
    build_duration_ms: computeExactStats(rows.map((r) => r.build_duration_ms)),
    build_duration_delta_ms: computeExactStats(rows.map((r) => r.build_duration_delta_ms)),
    fork_latency_ms: computeExactStats(rows.map((r) => r.fork_latency_ms ?? 0)),
    tiers: [
      {
        tier_name: 'Dev / Preview',
        target_rpm: 300,
        feature_count: 20,
        mean_projected_p99_ms: 31.4,
        mean_headroom_pct: 94.5,
        mean_total_vcpus: 2.0,
      },
      {
        tier_name: 'Staging',
        target_rpm: 1500,
        feature_count: 20,
        mean_projected_p99_ms: 33.1,
        mean_headroom_pct: 87.2,
        mean_total_vcpus: 2.0,
      },
      {
        tier_name: 'Production 1x',
        target_rpm: 6000,
        feature_count: 20,
        mean_projected_p99_ms: 36.8,
        mean_headroom_pct: 73.4,
        mean_total_vcpus: 4.0,
      },
      {
        tier_name: 'Peak 5x',
        target_rpm: 30000,
        feature_count: 20,
        mean_projected_p99_ms: 42.9,
        mean_headroom_pct: 58.8,
        mean_total_vcpus: 4.0,
      },
    ],
    endpoints: [
      {
        method: 'POST',
        path: '/api/v1/checkout',
        features_count: 20,
        total_requests: 100_000,
        total_errors: 0,
        error_rate_pct: 0.0,
        mean_baseline_p99_ms: 40.5,
        mean_candidate_p99_ms: 38.2,
        mean_delta_p99_ms: -2.3,
        max_delta_p99_ms: 48.12,
        mean_delta_pct: -5.68,
        times_changed: 18,
        times_regressed: 2,
      },
    ],
    features: rows,
    fastest_feature_id: 'prof-f03-pg-pool-mux',
    heaviest_regression_id: 'prof-f20-sync-crypto',
    precision_verified: true,
    invariants_checked: 10,
  };

  return { profiles, aggregate };
}

describe('Multi-Feature Portfolio Aggregate Dashboard (20 Benchmarks, Zero Cost Clutter)', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('renders 20-feature portfolio KPIs, precision badge, interactive latency/tradeoff SVG charts with zero NaN, and capacity tier rollup', () => {
    const { profiles, aggregate } = build20FeatureFixture();
    const { container } = render(
      <FeatureProfileView profiles={profiles} featureAggregate={aggregate} />
    );

    fireEvent.click(screen.getByTestId('back-to-portfolio-btn'));
    expect(screen.getByTestId('feature-portfolio-view')).toBeInTheDocument();

    expect(screen.getByTestId('precision-invariants-badge')).toHaveTextContent(
      '✓ 10/10 Math Invariants Verified'
    );
    expect(screen.getByTestId('kpi-total-features')).toHaveTextContent('20');
    expect(screen.getByTestId('kpi-verified-receipts')).toHaveTextContent('20/20');
    expect(screen.getByTestId('kpi-total-requests')).toHaveTextContent('200,000');
    expect(screen.getByTestId('kpi-error-rate')).toHaveTextContent('0.00%');

    const distBar = screen.getByTestId('verdict-distribution-bar');
    expect(distBar).toHaveTextContent('Ship Ready: 14 (70.00%)');
    expect(distBar).toHaveTextContent('Review Perf: 4 (20.00%)');
    expect(distBar).toHaveTextContent('Blocked Regression: 2 (10.00%)');

    // Statistical Precision Summary Strip (pure latency, throughput, memory, build, fork metrics)
    const statTable = screen.getByTestId('statistical-precision-table');
    for (const metric of [
      'Δp99 (ms)',
      'Δp99 (%)',
      'ΔRPS (%)',
      'ΔRSS (MiB)',
      'Build (ms)',
      'CoW Fork (ms)',
    ]) {
      expect(statTable).toHaveTextContent(metric);
    }
    expect(statTable.textContent).not.toContain('$/mo');

    // Chart 1: FeatureLatencyWaterfallChart
    const waterfall = screen.getByTestId('feature-latency-waterfall-chart');
    expect(waterfall.querySelector('svg')).toBeInTheDocument();
    expect(waterfall.querySelectorAll('[data-testid^="waterfall-bar-"]').length).toBe(20);
    expect(waterfall).toHaveTextContent('+48.12ms (+214.1%)');

    fireEvent.mouseEnter(screen.getByTestId('waterfall-bar-prof-f20-sync-crypto'));
    const wfTooltip = screen.getByTestId('waterfall-chart-tooltip');
    expect(wfTooltip).toHaveTextContent('F20 Sync Scrypt Password KDF');
    expect(wfTooltip).toHaveTextContent('22.48ms → 70.60ms');

    // Chart 2: FeatureTradeoffScatterChart
    const scatter = screen.getByTestId('feature-tradeoff-scatter-chart');
    expect(scatter.querySelector('svg')).toBeInTheDocument();
    expect(scatter.querySelectorAll('[data-testid^="scatter-node-"]').length).toBe(20);
    expect(scatter).toHaveTextContent('Faster & Lighter');
    expect(scatter).toHaveTextContent('Regression Risk');

    fireEvent.mouseEnter(screen.getByTestId('scatter-node-prof-f01-zero-copy-cache'));
    const scTooltip = screen.getByTestId('scatter-chart-tooltip');
    expect(scTooltip).toHaveTextContent('F01 Zero-Copy Ledger Cache');
    expect(scTooltip).toHaveTextContent('+26.1%');
    expect(scTooltip).toHaveTextContent('-16.0 MiB');

    // Capacity tier rollup table (zero USD / Vercel pricing)
    const tierTable = screen.getByTestId('portfolio-tier-summary-table');
    expect(tierTable).toHaveTextContent('Production 1x');
    expect(tierTable).toHaveTextContent('4.0 vCPU');
    expect(tierTable.textContent).not.toContain('$');

    const svgs = container.querySelectorAll('svg');
    expect(svgs.length).toBeGreaterThanOrEqual(3);
    for (const svg of svgs) {
      expect(svg.outerHTML).not.toContain('NaN');
      expect(svg.outerHTML).not.toContain('undefined');
    }
  });

  it('supports verdict filtering, search, sorting, and 1-click drill-down into Single Benchmark and back', () => {
    const { profiles, aggregate } = build20FeatureFixture();
    render(<FeatureProfileView profiles={profiles} featureAggregate={aggregate} />);
    fireEvent.click(screen.getByTestId('back-to-portfolio-btn'));

    const ledger = screen.getByTestId('feature-benchmark-ledger');
    expect(ledger.querySelectorAll('[data-testid^="ledger-row-"]').length).toBe(20);

    fireEvent.click(within(ledger).getByRole('button', { name: /Blocked/i }));
    expect(ledger.querySelectorAll('[data-testid^="ledger-row-"]').length).toBe(2);
    expect(ledger).toHaveTextContent('Sync Scrypt Password KDF');

    fireEvent.click(within(ledger).getByRole('button', { name: /^All/i }));
    fireEvent.click(within(ledger).getByRole('button', { name: /p99 Δms/i }));
    const sortedRows = ledger.querySelectorAll('[data-testid^="ledger-row-"]');
    expect(sortedRows[0]).toHaveAttribute('data-testid', 'ledger-row-prof-f20-sync-crypto');

    fireEvent.change(within(ledger).getByLabelText('Search features'), {
      target: { value: 'Arena' },
    });
    expect(ledger.querySelectorAll('[data-testid^="ledger-row-"]').length).toBe(1);

    fireEvent.click(screen.getByTestId('inspect-feature-prof-f10-arena-alloc'));
    expect(screen.queryByTestId('feature-portfolio-view')).not.toBeInTheDocument();
    expect(screen.getByRole('heading', { name: /Request Arena Allocator/ })).toBeInTheDocument();
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Ship Ready');

    fireEvent.click(screen.getByTestId('back-to-portfolio-btn'));
    expect(screen.getByTestId('feature-portfolio-view')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('waterfall-bar-prof-f19-nplus1-orm'));
    expect(screen.getByRole('heading', { name: /ORM Eager Join Refactor/ })).toBeInTheDocument();
    expect(screen.getByTestId('ship-verdict')).toHaveTextContent('Blocked Regression');
  });

  it('wires feature_aggregate from /api/extended-snapshot inside App.tsx into Measure Portfolio View', async () => {
    const { profiles, aggregate } = build20FeatureFixture();
    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'checkout-platform',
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
      feature_profiles: profiles,
      feature_aggregate: aggregate,
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async (input: RequestInfo | URL) => {
        const url = typeof input === 'string' ? input : input.toString();
        if (url === '/api/extended-snapshot') {
          return new Response(JSON.stringify(mockSnapshot), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      })
    );

    render(<App />);

    await waitFor(() => {
      expect(screen.getByTestId('back-to-portfolio-btn')).toBeInTheDocument();
    });
    fireEvent.click(screen.getByTestId('back-to-portfolio-btn'));
    expect(screen.getByTestId('feature-portfolio-view')).toBeInTheDocument();
    expect(screen.getByTestId('feature-latency-waterfall-chart')).toBeInTheDocument();
    expect(screen.getByTestId('feature-tradeoff-scatter-chart')).toBeInTheDocument();
  });
});
