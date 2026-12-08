import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ForksView } from '../components/ForksView';
import { TriForkProofGraph } from '../components/TriForkGraph';
import type { ConsoleExtendedSnapshot, FeatureComparisonProfile, ForkHandle } from '../types';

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
    baseline_build: null,
    candidate_build: null,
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
      prod_monthly_cost_delta_usd: -96.4,
      verdict: 'ship_ready',
      summary: 'P99 dropped 24.2% with zero regressions.',
    },
    recommendations: [],
    ci_steps: [],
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

describe('Makefast Kinetic Design System Enforcement', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('enforces zero legacy blue tokens across styles, manifest, icon, index.html, and App.tsx', async () => {
    const relPaths = [
      'src/styles.css',
      'src/App.tsx',
      'index.html',
      'public/icon.svg',
      'public/manifest.webmanifest',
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

    const stylesCssRaw = contentsByPath.get('src/styles.css') ?? '';
    expect(stylesCssRaw).toContain('--surface-0: #050506;');
    expect(stylesCssRaw).toContain('--accent: #f5c518;');
    expect(stylesCssRaw).toContain('--psionic: #00e5ff;');
    expect(stylesCssRaw).toContain('--clip-chamfer-md:');
    expect(stylesCssRaw).toContain("[data-accent='gold']");
    expect(stylesCssRaw).toContain("[data-accent='psionic']");
    expect(stylesCssRaw).toContain("[data-accent='void']");
    expect(stylesCssRaw).toContain("[data-accent='mono']");
    expect(stylesCssRaw).toContain("[data-accent='ember']");
    expect(stylesCssRaw).toContain("[data-accent='crimson']");
    expect(stylesCssRaw).toContain('@keyframes kineticMarch');
    expect(stylesCssRaw).toContain('@keyframes kineticShoot');
    expect(stylesCssRaw).toContain('@keyframes kineticSonar');
  });

  it('defaults to Noir & Gold accent and switches cleanly across Gold, Noir, Ember, and Crimson', async () => {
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
      expect(screen.getByTestId('trifork-kinetic-graph')).toBeInTheDocument();
    });

    expect(screen.getByTestId('holo-galaxy-backdrop')).toBeInTheDocument();
    expect(screen.getByTestId('three-galaxy-canvas')).toBeInTheDocument();
    expect(screen.getByTestId('three-nexus-core')).toBeInTheDocument();
    expect(screen.getByTestId('three-warp-prism')).toBeInTheDocument();
    expect(screen.getByTestId('winamp-holo-spectrum')).toBeInTheDocument();
    expect(screen.getByTestId('three-sankey-flow')).toBeInTheDocument();
    expect(screen.getByTestId('three-flow-map')).toBeInTheDocument();
    expect(screen.getByTestId('holo-hud-strip')).toBeInTheDocument();
    expect(screen.getByTestId('holo-hud-strip')).toHaveTextContent('WARPGRID // 4033');

    // Progressive disclosure: starts condensed in L1 Bridge, expands programmatically via Depth Dial
    expect(screen.getByTestId('depth-pod-cost')).toHaveAttribute('data-expanded', 'false');
    expect(screen.getByTestId('depth-pod-hardware')).toHaveAttribute('data-expanded', 'false');
    fireEvent.click(screen.getByRole('button', { name: 'L2 · Analysis' }));
    expect(screen.getByTestId('depth-pod-cost')).toHaveAttribute('data-expanded', 'true');
    expect(screen.getByTestId('depth-pod-hardware')).toHaveAttribute('data-expanded', 'false');
    fireEvent.click(screen.getByRole('button', { name: 'L3 · Forensics' }));
    expect(screen.getByTestId('depth-pod-hardware')).toHaveAttribute('data-expanded', 'true');
    fireEvent.click(screen.getByRole('button', { name: 'L1 · Bridge' }));
    expect(screen.getByTestId('depth-pod-cost')).toHaveAttribute('data-expanded', 'false');

    const shell = container.querySelector('.console-shell');
    expect(shell).toHaveAttribute('data-theme', 'dark');
    expect(shell).toHaveAttribute('data-accent', 'gold');

    fireEvent.click(screen.getByRole('button', { name: 'Psionic' }));
    expect(shell).toHaveAttribute('data-accent', 'psionic');

    fireEvent.click(screen.getByRole('button', { name: 'Void' }));
    expect(shell).toHaveAttribute('data-accent', 'void');

    fireEvent.click(screen.getByRole('button', { name: 'Noir' }));
    expect(shell).toHaveAttribute('data-accent', 'mono');

    fireEvent.click(screen.getByRole('button', { name: 'Ember' }));
    expect(shell).toHaveAttribute('data-accent', 'ember');

    fireEvent.click(screen.getByRole('button', { name: 'Crimson' }));
    expect(shell).toHaveAttribute('data-accent', 'crimson');

    fireEvent.click(screen.getByRole('button', { name: 'Gold' }));
    expect(shell).toHaveAttribute('data-accent', 'gold');
  });

  it('animates the Tri-Fork execution graph start-to-end and supports node inspection', () => {
    vi.useFakeTimers();
    const profile = makeProfile();
    render(<TriForkProofGraph profile={profile} />);

    expect(screen.getByTestId('trifork-kinetic-graph')).toBeInTheDocument();
    expect(screen.getByTestId('trifork-node-inspector')).toHaveTextContent(
      'FORK 03 // CANDIDATE'
    );

    // Click Golden Snapshot node -> updates inspector
    fireEvent.click(screen.getByRole('button', { name: 'Inspect Golden Snapshot node' }));
    expect(screen.getByTestId('trifork-node-inspector')).toHaveTextContent(
      'GOLDEN SNAPSHOT // checkout-service'
    );

    // Advance choreography to completion
    act(() => {
      vi.advanceTimersByTime(2500);
    });
    expect(screen.getByText('VERIFIED')).toBeInTheDocument();

    // Replay resets choreography and completes again
    fireEvent.click(screen.getByRole('button', { name: 'Replay Start → End' }));
    expect(screen.getByText('REPLAYING PROOF...')).toBeInTheDocument();
    act(() => {
      vi.advanceTimersByTime(2500);
    });
    expect(screen.getByText('VERIFIED')).toBeInTheDocument();
  });

  it('renders the animated dotted-line Live Fork Topology graph when active forks exist', () => {
    const forks = [makeFork('fork-apfs-alpha'), makeFork('fork-apfs-beta')];
    render(<ForksView forks={forks} onDestroyFork={() => {}} />);

    expect(screen.getByTestId('live-fork-topology-graph')).toBeInTheDocument();
    expect(screen.getByTestId('live-fork-inspector')).toHaveTextContent('fork-apfs-alpha');

    fireEvent.click(screen.getByRole('button', { name: 'Inspect fork fork-apfs-beta' }));
    expect(screen.getByTestId('live-fork-inspector')).toHaveTextContent('fork-apfs-beta');
  });
});
