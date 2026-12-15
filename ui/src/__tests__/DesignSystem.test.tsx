import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ForksView } from '../components/ForksView';
import { ProofRunsView } from '../components/ProofRunsView';
import { TriForkProofGraph } from '../components/TriForkGraph';
import type {
  ConsoleExtendedSnapshot,
  FeatureComparisonProfile,
  ForkHandle,
  ReplayTimelineSession,
} from '../types';

async function readUiTextFile(relFromUiRoot: string): Promise<string> {
  const fsSpecifier = 'node:fs';
  const pathSpecifier = 'node:path';
  const fsMod = (await import(/* @vite-ignore */ fsSpecifier)) as {
    readFileSync: (path: string, enc: 'utf8') => string;
  };
  const pathMod = (await import(/* @vite-ignore */ pathSpecifier)) as {
    resolve: (...segments: string[]) => string;
  };
  const cwd = (globalThis as { process?: { cwd: () => string } }).process?.cwd() ?? '.';
  return fsMod.readFileSync(pathMod.resolve(cwd, relFromUiRoot), 'utf8');
}

const LEGACY_BLUE_TOKENS = [
  '#090d16',
  '#0b1220',
  '#0f1523',
  '#151e30',
  '#1c2840',
  '#5b8cff',
  '#38bdf8',
  '#2563eb',
  '#0284c7',
  '91, 140, 255',
  '56, 189, 248',
];

function makeProfile(): FeatureComparisonProfile {
  return {
    profile_id: 'prof-kinetic-001',
    created_at_utc: '2026-12-08T02:00:00Z',
    app_name: 'checkout-service',
    feature_name: 'Zero-Copy Ledger Cache',
    baseline_ref: 'main@a1b2c3d',
    candidate_ref: 'feat/ledger-cache@e4f5a6b',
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
      duration_ms: 18400,
      peak_rss_mb: 1410,
      cpu_user_ms: 40000,
      cpu_sys_ms: 3000,
      exit_code: 0,
      succeeded: true,
    },
    candidate_build: {
      label: 'candidate',
      command: 'cargo build --release',
      duration_ms: 16900,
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
      p50_ms: 11.2,
      p95_ms: 24.8,
      p99_ms: 38.4,
      max_ms: 62.0,
      throughput_rps: 940,
      peak_rss_mb: 248,
      estimated_cpu_cores_used: 1.65,
      sql_queries_total: 12000,
      endpoints: [],
    },
    candidate_workload: {
      label: 'candidate',
      origin: 'http://127.0.0.1:18081',
      total_requests: 5600,
      total_errors: 0,
      error_rate: 0,
      p50_ms: 8.9,
      p95_ms: 19.6,
      p99_ms: 29.1,
      max_ms: 49.5,
      throughput_rps: 1185,
      peak_rss_mb: 232,
      estimated_cpu_cores_used: 1.32,
      sql_queries_total: 6400,
      endpoints: [],
    },
    delta: {
      p50_delta_ms: -2.3,
      p95_delta_ms: -5.2,
      p99_delta_ms: -9.3,
      p99_delta_pct: -24.2,
      rps_delta_pct: 26.1,
      error_rate_delta: 0,
      build_duration_delta_ms: -1500,
      build_duration_delta_pct: -8.2,
      peak_rss_delta_mb: -16,
      sql_queries_delta: -5600,
      endpoints_added: 1,
      endpoints_changed: 1,
      endpoints_regressed: 0,
      verdict: 'ship_ready',
      summary: 'P99 dropped 24.2% with zero regressions.',
    },
    recommendations: [],
    ci_steps: [
      {
        name: 'Tri-Fork Replay',
        status: 'passed',
        duration_ms: 4800,
        detail: '5,600 requests replayed cleanly',
      },
    ],
    receipt_id: 'rcpt-kinetic-001',
    receipt_verified: true,
  };
}

function makeFork(id: string): ForkHandle {
  return {
    fork_id: id,
    created_at_utc: '2026-12-08T02:00:00Z',
    source_dir: '/golden/main',
    fork_dir: `/forks/${id}`,
    backend_used: 'apfs_clone',
    duration_ms: 11,
    physical_delta_bytes: 16384,
    logical_bytes: 1073741824,
    db_port: 15432,
    virtual_time_offset_sec: 0,
    network_sealed: true,
    egress_stub_endpoint: 'http://127.0.0.1:19100',
    masking: null,
  };
}

describe('Makefast Precision Lightweight Design System Enforcement', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('enforces zero legacy blue tokens, zero Protoss/Three.js clutter, and flat navigation tokens', async () => {
    const relPaths = [
      'src/styles.css',
      'src/App.tsx',
      'index.html',
      'public/icon.svg',
      'public/manifest.webmanifest',
      'package.json',
    ];

    const contentsByPath = new Map<string, string>();
    for (const rel of relPaths) {
      const raw = await readUiTextFile(rel);
      contentsByPath.set(rel, raw);
      const contents = raw.toLowerCase();
      for (const banned of LEGACY_BLUE_TOKENS) {
        expect(contents, `${rel} must not contain legacy blue token ${banned}`).not.toContain(
          banned.toLowerCase()
        );
      }
    }

    const pkgJson = contentsByPath.get('package.json') ?? '';
    expect(pkgJson).not.toContain('"three"');

    const stylesCssRaw = contentsByPath.get('src/styles.css') ?? '';
    expect(stylesCssRaw).toContain('--surface-0: #050506;');
    expect(stylesCssRaw).toContain('--accent: #f5c518;');
    expect(stylesCssRaw).toContain('.flat-primary-nav');
    expect(stylesCssRaw).toContain('.visualizer-split-grid');
    expect(stylesCssRaw).toContain('.object-inspector-scroll');
    expect(stylesCssRaw).toContain('.chart-tooltip-slot');
    expect(stylesCssRaw).toContain('.charts-two-col > :only-child');
    expect(stylesCssRaw).toContain('scrollbar-gutter: stable');
    expect(stylesCssRaw).toContain('.replay-editor-shell');
    expect(stylesCssRaw).toContain('.measure-tests-grid');
    expect(stylesCssRaw).not.toContain('[data-skin=\'protoss\']');
    expect(stylesCssRaw).not.toContain('.pillar-inline-tabs');
    expect(stylesCssRaw).not.toContain('.pipeline-overview-strip');
    expect(stylesCssRaw).toContain('@keyframes kineticMarch');
  });

  it('renders a single flat primary navigation bar (Fork, Replay, Measure) without nested sliders', async () => {
    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'checkout-service',
        approval_mode: 'auto',
        cloud: 'aws',
        public_key_hex: 'aabbccdd'.repeat(8),
        active_forks: [makeFork('fork-apfs-01')],
        recent_runs: [],
        recent_receipts: [],
        recent_incidents: [],
        queued_jobs: [],
      },
      active_alarms: [],
      dashboards: [],
      changelog: [],
      push_subscriptions_count: 0,
      feature_profiles: [makeProfile()],
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(JSON.stringify(mockSnapshot), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      )
    );

    const { container } = render(<App />);

    await waitFor(() => {
      expect(screen.getByTestId('verdict-hero')).toBeInTheDocument();
    });

    // Zero nested sliders or heavy 3D canvases
    expect(container.querySelector('.pillar-inline-tabs')).toBeNull();
    expect(container.querySelector('.pipeline-overview-strip')).toBeNull();
    expect(container.querySelector('canvas')).toBeNull();

    const primaryNav = container.querySelector('.flat-primary-nav')!;
    const primaryTabs = within(primaryNav as HTMLElement).getAllByRole('tab');
    expect(primaryTabs.map((t) => t.getAttribute('aria-label'))).toEqual([
      'Pull Requests',
      'Replay Traces',
      'Sandboxes',
      'Review Queue',
      'Cloud & Emulator',
      'SLO Alarms',
      'PromQL Metrics',
      'Fleet Overview',
    ]);
    const infraToggle = within(primaryNav as HTMLElement).getByTestId('ops-nav-toggle');
    expect(infraToggle).toBeInTheDocument();
    expect(infraToggle).toHaveAttribute('aria-expanded', 'false');
    fireEvent.click(infraToggle);
    expect(infraToggle).toHaveAttribute('aria-expanded', 'true');

    const rightControls = container.querySelector('.topbar .controls')!;
    expect(within(rightControls as HTMLElement).queryByTestId('ops-nav-toggle')).toBeNull();
    expect(
      within(rightControls as HTMLElement).getByRole('button', { name: 'Open Command Palette' })
    ).toBeInTheDocument();
    expect(
      within(rightControls as HTMLElement).getByRole('button', { name: 'Toggle Settings' })
    ).toBeInTheDocument();

    const shell = container.querySelector('.console-shell');
    expect(shell).toHaveAttribute('data-theme', 'dark');
    expect(shell).toHaveAttribute('data-accent', 'gold');

    // Switch accent via Command Palette
    fireEvent.click(screen.getByRole('button', { name: 'Open Command Palette' }));
    fireEvent.change(screen.getByLabelText('Jump to view or action'), {
      target: { value: 'Psionic' },
    });
    fireEvent.click(screen.getByRole('option', { name: /Psionic/i }));
    expect(shell).toHaveAttribute('data-accent', 'psionic');
  });

  it('animates the Tri-Fork execution graph start-to-end and supports node inspection', () => {
    vi.useFakeTimers();
    const profile = makeProfile();
    render(<TriForkProofGraph profile={profile} />);

    expect(screen.getByTestId('trifork-kinetic-graph')).toBeInTheDocument();
    expect(screen.getByTestId('trifork-node-inspector')).toHaveTextContent(
      'FORK 03 // CANDIDATE'
    );

    fireEvent.click(screen.getByRole('button', { name: 'Inspect Golden Snapshot node' }));
    expect(screen.getByTestId('trifork-node-inspector')).toHaveTextContent(
      'GOLDEN SNAPSHOT // checkout-service'
    );

    act(() => {
      vi.advanceTimersByTime(2500);
    });
    expect(screen.getByText('VERIFIED')).toBeInTheDocument();
  });

  it('renders interactive Fork object visualizer and Replay timeline scrubber with frame inspection', () => {
    const forks = [makeFork('fork-apfs-alpha'), makeFork('fork-apfs-beta')];
    render(<ForksView forks={forks} onDestroyFork={() => {}} />);

    expect(screen.getByTestId('fork-object-visualizer')).toBeInTheDocument();
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('fork-apfs-alpha');

    // Click Postgres database object node -> inspector displays live DB metadata
    const dbNode = screen.getByTestId('fork-object-node-db:fork-apfs-beta');
    expect(dbNode.getAttribute('style') ?? '').not.toContain('opacity');
    fireEvent.click(dbNode);
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('postgres:15432');
    expect(screen.getByTestId('fork-object-inspector')).toHaveTextContent('PostgreSQL (CoW Twin)');

    // Replay timeline editor scrubs hops across the service diagram
    const session: ReplayTimelineSession = {
      session_id: 'sess-checkout-01',
      title: 'checkout-service · PR #108',
      source: 'replay_corpus',
      created_at_utc: '2026-12-10T12:00:00Z',
      pii_scrubbed: true,
      total_duration_ms: 30,
      linked_run_id: 'run-108',
      linked_fork_id: 'fork-apfs-alpha',
      nodes: [
        { node_id: 'client', label: 'Ingress Proxy', role: 'client' },
        { node_id: 'checkout-api', label: 'checkout-api', role: 'service' },
        { node_id: 'postgres', label: 'Postgres :15432', role: 'database' },
      ],
      hops: [
        {
          hop_id: 'hop-1',
          seq: 1,
          offset_ms: 0,
          duration_ms: 18,
          recorded_at_utc: '2026-12-10T12:00:00Z',
          from_node: 'client',
          to_node: 'checkout-api',
          protocol: 'HTTP',
          method: 'POST',
          route: '/v1/charges',
          status: 200,
          sql_queries: 0,
          request_preview: '{"amount":4200,"currency":"EUR"}',
          response_preview: null,
          request_headers: { 'idempotency-key': 'idem-108', 'content-type': 'application/json' },
          response_headers: { 'x-makefast-fork': 'fork-apfs-alpha' },
          payload_sha256: 'deadbeefcafebabe00112233445566778899aabbccddeeff0011223344556677',
          trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
          span_id: '00f067aa0ba902b7',
          parent_span_id: null,
          depth: 0,
          span_kind: 'SERVER',
          service_name: 'checkout-api',
          child_count: 2,
          self_duration_ms: 4.5,
        },
        {
          hop_id: 'hop-stage',
          seq: 2,
          offset_ms: 2,
          duration_ms: 14,
          recorded_at_utc: '2026-12-10T12:00:00Z',
          from_node: 'service:checkout-api',
          to_node: 'service:checkout-api',
          protocol: 'INTERNAL',
          method: 'STAGE',
          route: 'validateAndScoreCharge',
          status: 200,
          sql_queries: 0,
          trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
          span_id: '11a067aa0ba902c8',
          parent_span_id: '00f067aa0ba902b7',
          depth: 1,
          span_kind: 'INTERNAL',
          service_name: 'checkout-api',
          child_count: 1,
          self_duration_ms: 2.0,
        },
        {
          hop_id: 'hop-2',
          seq: 3,
          offset_ms: 4,
          duration_ms: 12,
          recorded_at_utc: '2026-12-10T12:00:00Z',
          from_node: 'checkout-api',
          to_node: 'database:postgresql',
          protocol: 'SQL',
          method: 'INSERT',
          route: 'INSERT INTO charges',
          status: 200,
          sql_queries: 1,
          trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
          span_id: '22b067aa0ba902d9',
          parent_span_id: '11a067aa0ba902c8',
          depth: 2,
          span_kind: 'CLIENT',
          service_name: 'checkout-api',
          child_count: 0,
          self_duration_ms: 12,
          sql_statement: 'INSERT INTO charges (id, amount_cents) VALUES ($1, $2) RETURNING id;',
          request_preview: 'INSERT INTO charges VALUES ($1, $2)',
          response_preview: '1 row inserted',
        },
        {
          hop_id: 'hop-3',
          seq: 4,
          offset_ms: 16,
          duration_ms: 5,
          recorded_at_utc: '2026-12-10T12:00:00Z',
          from_node: 'service:checkout-api',
          to_node: 'service:ledger-svc',
          protocol: 'HTTP',
          method: 'POST',
          route: '/internal/ledger/post',
          status: 200,
          sql_queries: 0,
          trace_id: '4bf92f3577b34da6a3ce929d0e0e4736',
          span_id: '33c067aa0ba902ea',
          parent_span_id: '00f067aa0ba902b7',
          depth: 1,
          span_kind: 'SERVER',
          service_name: 'ledger-svc',
          child_count: 0,
          self_duration_ms: 5,
          request_preview: null,
          response_preview: '{"charge_id":"ch_108"}',
        },
      ],
      cpu_profile: {
        sampler: 'v8-cpuprof',
        sample_rate_hz: 1000,
        total_samples: 42,
        total_cpu_ms: 42.0,
        gc_ms: 2.5,
        hot_functions: [
          {
            symbol: 'rankListings',
            module: 'src',
            file: 'src/lib/listingData.ts',
            line: 89,
            category: 'app',
            self_ms: 18.4,
            total_ms: 24.0,
            self_pct: 43.8,
            total_pct: 57.1,
            samples: 18,
          },
        ],
      },
    };

    render(<ProofRunsView runs={[]} replaySessions={[session]} />);
    const waterfallList = screen.getByTestId('replay-waterfall-list');
    expect(waterfallList).toBeInTheDocument();
    expect(screen.getByTestId('replay-hop-row-hop-1')).toHaveAttribute('data-depth', '0');
    expect(screen.getByTestId('replay-hop-row-hop-stage')).toHaveAttribute('data-depth', '1');
    expect(screen.getByTestId('replay-hop-row-hop-2')).toHaveAttribute('data-depth', '2');
    expect(screen.getByTestId('replay-hop-row-hop-3')).toHaveTextContent('ledger-svc');

    // Rich L7 headers, self_duration_ms, SHA-256 digest, OTLP trace/span in inspector
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('POST');
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('/v1/charges');
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('Self 4.5ms');
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('"amount": 4200');
    expect(screen.getByTestId('replay-headers-strip')).toHaveTextContent('idempotency-key:');
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('sha256:deadbeefcafe');
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('trace:4bf92f3577b3');

    // Low-overhead CPU sampling Hot Functions table is visible
    expect(screen.getByTestId('replay-cpu-profile')).toHaveTextContent('rankListings');
    expect(screen.getByTestId('replay-cpu-profile')).toHaveTextContent('src/lib/listingData.ts:89');

    // Collapsing root span hides nested child spans, expanding restores them
    fireEvent.click(screen.getByTestId('trace-toggle-00f067aa0ba902b7'));
    expect(screen.queryByTestId('replay-hop-row-hop-stage')).toBeNull();
    expect(screen.queryByTestId('replay-hop-row-hop-2')).toBeNull();
    fireEvent.click(screen.getByTestId('trace-toggle-00f067aa0ba902b7'));
    expect(screen.getByTestId('replay-hop-row-hop-2')).toBeInTheDocument();

    // Step forward twice via Next button -> inspects SQL statement at depth 2
    fireEvent.click(screen.getByRole('button', { name: 'Next hop' }));
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('validateAndScoreCharge');
    fireEvent.click(screen.getByRole('button', { name: 'Next hop' }));
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('INSERT INTO charges');
    expect(screen.getByTestId('replay-sql-statement')).toHaveTextContent(
      'INSERT INTO charges (id, amount_cents) VALUES ($1, $2) RETURNING id;'
    );
    expect(screen.getByTestId('replay-hop-inspector')).toHaveTextContent('1 row inserted');

    // Filter by SQL protocol cleanly narrows the waterfall list
    fireEvent.click(screen.getByRole('button', { name: /^SQL/i }));
    expect(screen.queryByTestId('replay-hop-row-hop-1')).toBeNull();
    expect(screen.getByTestId('replay-hop-row-hop-2')).toBeInTheDocument();
  });

  it('embeds PR × Environment × System Fork × Database lineage in Measure graphs and Overview PR Test Matrix', async () => {
    const profile = makeProfile();
    profile.recommendations = [
      {
        tier_name: 'Production 1x',
        target_rpm: 6000,
        compute_instance: 't4g.small',
        compute_vcpus: 2,
        compute_ram_gib: 2,
        replicas: 2,
        database_instance: 'db.t4g.small',
        ci_runner_class: 'arm64-4vcpu',
        projected_ci_build_secs: 18,
        projected_p99_ms: 29.1,
        headroom_pct: 74,
        rationale: 'Right-sized Graviton + RDS Postgres',
      },
    ];
    profile.candidate_workload.endpoints = [
      {
        method: 'POST',
        path: '/v1/ledger',
        requests: 2800,
        errors: 0,
        min_ms: 1.4,
        p50_ms: 7.2,
        p90_ms: 15.1,
        p95_ms: 18.4,
        p99_ms: 26.5,
        max_ms: 41.0,
        rps: 590,
        avg_bytes: 512,
        baseline_status: 200,
        candidate_status: 200,
      },
    ];

    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'checkout-service',
        approval_mode: 'ask',
        cloud: 'aws',
        public_key_hex: '11223344'.repeat(8),
        active_forks: [makeFork('fork-pr-108')],
        recent_runs: [
          {
            run_id: 'run-108',
            created_at_utc: '2026-12-10T10:00:00Z',
            repo: 'acme/checkout-service',
            pr_number: 108,
            candidate_commit: 'e4f5a6b998877',
            decision: {
              effective_mode: 'ask',
              computed_risk: 'low',
              checks_passed: true,
              distinct_approver_satisfied: true,
              action: 'auto_merge_allowed',
              reasons: ['Zero regressions'],
            },
            receipt_id: 'rcpt-kinetic-001',
            tri_fork_p99_delta_ms: -9.3,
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
      push_subscriptions_count: 0,
      feature_profiles: [profile],
      aws_live: {
        region: 'eu-central-1',
        architecture: 'Graviton ECS + RDS',
      },
    };

    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(JSON.stringify(mockSnapshot), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        })
      )
    );

    render(<App />);

    await waitFor(() => {
      expect(screen.getByTestId('verdict-hero')).toBeInTheDocument();
    });

    // Default Tests & Checks tab renders CI Waterfall with full PR x Env x Fork x DB lineage
    const ciCard = screen.getByTestId('ci-waterfall-chart');
    const ciStrip = ciCard.querySelector('[data-testid="graph-context-strip"]');
    expect(ciStrip, 'ci-waterfall-chart must contain graph-context-strip').not.toBeNull();
    expect(ciStrip?.textContent).toContain('PR #108');
    expect(ciStrip?.textContent).toContain('eu-central-1');
    expect(ciStrip?.textContent).toContain('fork-pr-108');
    expect(ciStrip?.textContent).toContain('PostgreSQL :15432');

    // Metrics tab: Latency Comparison chart carries full lineage + clean comparison table (no redundant BuildProfileChart)
    fireEvent.click(screen.getByTestId('lens-perf'));
    expect(screen.getByTestId('metrics-comparison-table')).toBeInTheDocument();
    const latCard = screen.getByTestId('latency-comparison-chart');
    const latStrip = latCard.querySelector('[data-testid="graph-context-strip"]');
    expect(latStrip, 'latency-comparison-chart must contain graph-context-strip').not.toBeNull();
    expect(latStrip?.textContent).toContain('PR #108');
    expect(latStrip?.textContent).toContain('eu-central-1');
    expect(latStrip?.textContent).toContain('fork-pr-108');
    expect(latStrip?.textContent).toContain('PostgreSQL :15432');

    fireEvent.click(screen.getByRole('tab', { name: 'Fleet Overview' }));
    const matrix = screen.getByTestId('pr-test-matrix');
    expect(matrix).toHaveTextContent('PR #108');
    expect(matrix).toHaveTextContent('AWS eu-central-1');
    expect(matrix).toHaveTextContent('fork-pr-108');
    expect(matrix).toHaveTextContent('PostgreSQL :15432');
  });
});
