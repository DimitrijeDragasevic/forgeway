import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import * as THREE from 'three';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../App';
import { ForksView } from '../components/ForksView';
import { TriForkProofGraph } from '../components/TriForkGraph';
import {
  APPLE_OPTICAL_PALETTE,
  createAppleMaterialSet,
  createApplePedestalNode,
  createMulberry32,
  createOpticalWaveguide,
  createStudioCalibrationPlaten,
} from '../components/three/appleOpticalPrimitives';
import {
  createKhalaConduit,
  createPhasePrismVessel,
  createProtossHolotable,
  createProtossMaterialSet,
  createProtossPylon,
  PROTOSS_PALETTE,
  type Disposable,
} from '../components/three/protossPrimitives';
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
    expect(screen.getByTestId('three-sankey-flow')).toBeInTheDocument();
    expect(screen.getByTestId('three-flow-map')).toBeInTheDocument();
    expect(screen.getByTestId('latency-comparison-chart')).toBeInTheDocument();
    expect(screen.getByTestId('advanced-nav-toggle')).toBeInTheDocument();

    // Progressive disclosure: Tri-Fork/3D topology, cost, and hardware start collapsed in L1
    expect(screen.getByTestId('depth-pod-topology')).toHaveAttribute('data-expanded', 'false');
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

  it('ships all 14 Nano Banana Protoss assets, the saved Design System Studio, and valid Three.js Protoss 3D primitives', async () => {
    const fsSpecifier = 'node:fs';
    const pathSpecifier = 'node:path';
    const fsMod = (await import(/* @vite-ignore */ fsSpecifier)) as {
      readFileSync: (path: string) => Uint8Array;
      existsSync: (path: string) => boolean;
    };
    const pathMod = (await import(/* @vite-ignore */ pathSpecifier)) as {
      resolve: (...segments: string[]) => string;
    };
    const cwd = (globalThis as { process?: { cwd: () => string } }).process?.cwd() ?? '.';

    const requiredAssets = [
      'public/holo/protoss-bridge-bg.jpg',
      'public/holo/protoss-star-map-plate.jpg',
      'public/holo/protoss-armor-filigree.jpg',
      'public/holo/protoss-warp-matrix.jpg',
      'public/holo/protoss-sovereign-seal.jpg',
      'public/holo/protoss-pylon-monolith.jpg',
      'public/holo/protoss-solar-constellation.jpg',
      'public/holo/protoss-aws-warp-relay.jpg',
      'public/holo/protoss-fleet-holosphere.jpg',
      'public/holo/protoss-cow-stasis-cell.jpg',
      'public/holo/protoss-replay-conduit.jpg',
      'public/holo/protoss-psionic-shield.jpg',
      'public/holo/protoss-council-tribunal.jpg',
      'public/holo/protoss-argus-astrolabe.jpg',
    ];
    for (const rel of requiredAssets) {
      const full = pathMod.resolve(cwd, rel);
      expect(fsMod.existsSync(full), `Missing Protoss asset ${rel}`).toBe(true);
      const bytes = fsMod.readFileSync(full);
      expect(bytes[0]).toBe(0xff);
      expect(bytes[1]).toBe(0xd8);
      expect(bytes[2]).toBe(0xff);
    }

    const css = await readUiTextFile('src/styles.css');
    expect(css).toContain('--clip-protoss-octagon');
    expect(css).toContain('--clip-protoss-crystal');
    expect(css).toContain('--clip-protoss-hex-pill');
    expect(css).toContain('.khala-force-surge-beam');
    for (const bad of LEGACY_BLUE_TOKENS) {
      expect(css.toLowerCase()).not.toContain(bad.toLowerCase());
    }

    const studioPath = pathMod.resolve(cwd, '../docs/design/warpgrid-design-system-studio.html');
    expect(fsMod.existsSync(studioPath)).toBe(true);

    const appleStudioPath = pathMod.resolve(
      cwd,
      '../docs/design/apple-precision-design-system.html'
    );
    expect(fsMod.existsSync(appleStudioPath)).toBe(true);
    const appleStudioText = await readUiTextFile('../docs/design/apple-precision-design-system.html');
    expect(appleStudioText).not.toContain('https://');
    expect(appleStudioText).not.toContain('http://');
    for (const bad of LEGACY_BLUE_TOKENS) {
      expect(appleStudioText.toLowerCase()).not.toContain(bad.toLowerCase());
    }

    // Exercise real Three.js Protoss geometry & material builders and verify clean disposal
    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);
    const pylon = createProtossPylon(
      { height: 2.2, crystalColor: PROTOSS_PALETTE.cyan, materials },
      disposables
    );
    expect(pylon.group.children.length).toBeGreaterThanOrEqual(7);

    const holotable = createProtossHolotable(6.0, materials, disposables);
    expect(holotable.group.children.length).toBeGreaterThanOrEqual(4);

    const curve = new THREE.QuadraticBezierCurve3(
      new THREE.Vector3(-2, 0, 0),
      new THREE.Vector3(0, 2, 0),
      new THREE.Vector3(2, 0, 0)
    );
    const conduit = createKhalaConduit(curve, 0.1, PROTOSS_PALETTE.gold, materials, disposables);
    expect(conduit.children.length).toBe(4);

    const prism = createPhasePrismVessel(materials, disposables);
    expect(prism.group.children.length).toBeGreaterThanOrEqual(5);

    expect(disposables.length).toBeGreaterThan(15);
    disposables.forEach((d) => d.dispose());
  });

  it('defaults to Apple Precision Design System with concise 1 · Fork → 2 · Replay → 3 · Measure pipeline, deterministic Apple Optical Three.js primitives, and switchable saved Protoss skin', async () => {
    const mockSnapshot: ConsoleExtendedSnapshot = {
      snapshot: {
        project_name: 'apple-optical-service',
        approval_mode: 'auto',
        cloud: 'aws',
        public_key_hex: '11223344'.repeat(8),
        active_forks: [makeFork('fork-apfs-01')],
        recent_runs: [
          {
            run_id: 'run-apple-01',
            created_at_utc: '2026-12-10T10:00:00Z',
            repo: 'acme/apple-optical',
            pr_number: 42,
            candidate_commit: 'e4f5a6b112233',
            decision: {
              effective_mode: 'auto',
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
      expect(screen.getByTestId('pipeline-overview-strip')).toBeInTheDocument();
    });

    const shell = container.querySelector('.console-shell');
    expect(shell).toHaveAttribute('data-skin', 'apple');
    expect(screen.getByTestId('empirical-pipeline-card')).toHaveTextContent(
      '1 · FORK → 2 · REPLAY → 3 · MEASURE'
    );

    // Default Apple skin loads zero decorative Protoss JPEGs
    expect(container.querySelectorAll('img[src*="/holo/protoss-"]').length).toBe(0);

    // 1-click navigation across the 3-step pipeline ribbon: 1 · Fork -> 2 · Replay -> 3 · Measure
    const strip = screen.getByTestId('pipeline-overview-strip');
    const stripButtons = strip.querySelectorAll('button');
    expect(stripButtons.length).toBe(3);

    fireEvent.click(stripButtons[0]);
    expect(screen.getByText('Active Copy-on-Write System Forks')).toBeInTheDocument();
    expect(container.querySelectorAll('img[src*="/holo/protoss-"]').length).toBe(0);

    // Toggling Saved Protoss skin restores the archived Protoss Relic Deck
    fireEvent.click(screen.getByRole('button', { name: 'Protoss (Saved)' }));
    expect(shell).toHaveAttribute('data-skin', 'protoss');
    expect(container.querySelectorAll('img[src*="/holo/protoss-"]').length).toBeGreaterThan(0);

    // Switching back to Apple Precision removes Protoss JPEGs immediately
    fireEvent.click(screen.getByRole('button', { name: 'Apple Precision' }));
    expect(shell).toHaveAttribute('data-skin', 'apple');
    expect(container.querySelectorAll('img[src*="/holo/protoss-"]').length).toBe(0);

    fireEvent.click(stripButtons[1]);
    expect(
      screen.getByText('Tri-Fork Replay & Deterministic Browser Proof Runs')
    ).toBeInTheDocument();

    fireEvent.click(stripButtons[2]);
    expect(screen.getByTestId('empirical-pipeline-card')).toBeInTheDocument();

    // Verify deterministic Apple Optical Three.js primitives & clean GPU resource disposal
    const prngA = createMulberry32(42);
    const prngB = createMulberry32(42);
    for (let i = 0; i < 16; i++) {
      expect(prngA()).toBe(prngB());
    }

    const appleDisposables: Disposable[] = [];
    const appleMats = createAppleMaterialSet(appleDisposables);
    expect(appleMats.opticalGlass.clearcoat).toBe(1.0);

    const pedestal = createApplePedestalNode(
      {
        height: 2.1,
        accentColor: APPLE_OPTICAL_PALETTE.empiricalEmerald,
        baseRadius: 0.42,
        focused: true,
        materials: appleMats,
      },
      appleDisposables
    );
    expect(pedestal.group.children.length).toBeGreaterThanOrEqual(4);

    const platen = createStudioCalibrationPlaten(5.8, appleDisposables, appleMats);
    expect(platen.group.children.length).toBeGreaterThanOrEqual(3);

    const waveguideCurve = new THREE.CubicBezierCurve3(
      new THREE.Vector3(-3, 0, 0),
      new THREE.Vector3(-1, 1.5, 0),
      new THREE.Vector3(1, 1.5, 0),
      new THREE.Vector3(3, 0, 0)
    );
    const waveguide = createOpticalWaveguide(
      waveguideCurve,
      0.08,
      APPLE_OPTICAL_PALETTE.opticalCyan,
      appleDisposables,
      appleMats
    );
    expect(waveguide.children.length).toBeGreaterThanOrEqual(2);
    expect(appleDisposables.length).toBeGreaterThan(10);
    appleDisposables.forEach((d) => d.dispose());
  });

  it('embeds PR × Environment × System Fork × Database lineage in every graph and renders the Developer PR Test Matrix', async () => {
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
        monthly_compute_usd: 27,
        monthly_database_usd: 24,
        monthly_ci_usd: 2,
        monthly_storage_egress_usd: 10,
        monthly_total_usd: 63,
        baseline_monthly_total_usd: 81,
        monthly_delta_usd: -18,
        vercel_equivalent_monthly_usd: 192,
        aws_savings_vs_vercel_usd: 129,
        aws_savings_vs_vercel_pct: 67.2,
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
      expect(screen.getByTestId('latency-comparison-chart')).toBeInTheDocument();
    });

    // Every single mounted graph in 3 · Measure embeds PR · ENV · FORK · DB context
    const graphIdsOnMeasure = [
      'latency-comparison-chart',
      'endpoint-latency-delta-chart',
      'aws-vs-vercel-tier-chart',
      'trifork-kinetic-graph',
      'three-sankey-flow',
      'three-flow-map',
      'build-profile-chart',
      'ci-waterfall-chart',
    ];
    for (const gid of graphIdsOnMeasure) {
      const card = screen.getByTestId(gid);
      const strip = card.querySelector('[data-testid="graph-context-strip"]');
      expect(strip, `${gid} must contain graph-context-strip`).not.toBeNull();
      expect(strip?.textContent).toContain('PR #108');
      expect(strip?.textContent).toContain('eu-central-1');
      expect(strip?.textContent).toContain('fork-pr-108');
      expect(strip?.textContent).toContain('PostgreSQL :15432');
    }

    // Navigate to Fleet Overview -> Developer PR Test Matrix joins PR #108, Env, Fork, and Postgres :15432
    fireEvent.click(screen.getByRole('button', { name: 'Go to Fleet Overview' }));
    const matrix = screen.getByTestId('pr-test-matrix');
    expect(matrix).toHaveTextContent('PR #108');
    expect(matrix).toHaveTextContent('AWS eu-central-1');
    expect(matrix).toHaveTextContent('fork-pr-108');
    expect(matrix).toHaveTextContent('PostgreSQL :15432');

    // Proof Runs trend chart & Forks CoW savings chart also embed PR · ENV · FORK · DB
    fireEvent.click(screen.getByRole('tab', { name: 'Proof Runs & Replays' }));
    expect(
      screen
        .getByTestId('proof-runs-trend-chart')
        .querySelector('[data-testid="graph-context-strip"]')?.textContent
    ).toContain('PR #108');

    fireEvent.click(screen.getByRole('tab', { name: 'System Forks' }));
    expect(
      screen
        .getByTestId('cow-savings-chart')
        .querySelector('[data-testid="graph-context-strip"]')?.textContent
    ).toContain('PostgreSQL :15432');
  });
});
