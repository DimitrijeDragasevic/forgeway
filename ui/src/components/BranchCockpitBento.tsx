import { useId, useMemo, useState } from 'react';
import {
  formatDeltaMs,
  formatDeltaPct,
  formatDurationMs,
  formatRps,
  verdictDisplay,
} from '../formatters';
import type { ConsoleNavigator } from '../navigation';
import type {
  AwsLiveDeploymentOverview,
  FeatureComparisonProfile,
  ForkHandle,
} from '../types';
import type { MeasureTestCard } from './FeatureProfileView';

export type CockpitLensTarget = 'overview' | 'checks' | 'routes' | 'perf' | 'sizing';

interface BranchCockpitBentoProps {
  profile: FeatureComparisonProfile;
  testCards: MeasureTestCard[];
  activeForks: ForkHandle[];
  awsLive?: AwsLiveDeploymentOverview | null;
  endpointCounts: {
    all: number;
    added: number;
    changed: number;
    regressed: number;
    removed: number;
    identical: number;
  };
  navigator?: ConsoleNavigator;
  onSelectCheck: (card: MeasureTestCard) => void;
  onSwitchLens: (lens: CockpitLensTarget) => void;
  onCopyPrProof: () => void;
}

interface TelemetryPoint {
  label: string;
  value: number;
  detail: string;
}

interface MeshNode {
  id: string;
  x: number;
  y: number;
  r: number;
  tone: 'emerald' | 'cyan' | 'violet';
  label: string;
  meta: string;
}

const MESH_LAYOUT: Array<{ x: number; y: number; r: number; tone: 'emerald' | 'cyan' | 'violet' }> = [
  { x: 162, y: 126, r: 7.5, tone: 'emerald' },
  { x: 112, y: 92, r: 6.2, tone: 'cyan' },
  { x: 214, y: 96, r: 6.4, tone: 'cyan' },
  { x: 124, y: 168, r: 6.5, tone: 'emerald' },
  { x: 204, y: 164, r: 6.0, tone: 'cyan' },
  { x: 164, y: 58, r: 5.5, tone: 'violet' },
  { x: 74, y: 132, r: 5.2, tone: 'cyan' },
  { x: 248, y: 134, r: 5.2, tone: 'violet' },
  { x: 88, y: 58, r: 4.5, tone: 'violet' },
  { x: 236, y: 58, r: 4.6, tone: 'cyan' },
  { x: 164, y: 202, r: 5.4, tone: 'emerald' },
  { x: 76, y: 188, r: 4.6, tone: 'emerald' },
  { x: 244, y: 192, r: 4.5, tone: 'cyan' },
  { x: 46, y: 96, r: 3.8, tone: 'cyan' },
  { x: 274, y: 96, r: 3.8, tone: 'cyan' },
  { x: 118, y: 218, r: 4.0, tone: 'cyan' },
  { x: 210, y: 218, r: 4.0, tone: 'violet' },
];

const MESH_EDGES: Array<[number, number]> = [
  [0, 1],
  [0, 2],
  [0, 3],
  [0, 4],
  [0, 5],
  [1, 5],
  [1, 6],
  [1, 8],
  [1, 3],
  [2, 5],
  [2, 7],
  [2, 9],
  [2, 4],
  [3, 6],
  [3, 10],
  [3, 11],
  [4, 7],
  [4, 10],
  [4, 12],
  [5, 8],
  [5, 9],
  [6, 13],
  [6, 11],
  [7, 14],
  [7, 12],
  [8, 13],
  [9, 14],
  [10, 15],
  [10, 16],
  [11, 15],
  [12, 16],
];

const TOP_PARTICLES = [
  { x: 42, y: 52, r: 2.1, o: 0.72 },
  { x: 56, y: 62, r: 2.5, o: 0.85 },
  { x: 71, y: 50, r: 1.8, o: 0.65 },
  { x: 85, y: 58, r: 2.6, o: 0.88 },
  { x: 98, y: 49, r: 1.9, o: 0.7 },
  { x: 112, y: 63, r: 2.3, o: 0.82 },
  { x: 128, y: 55, r: 2.8, o: 0.92 },
  { x: 145, y: 48, r: 2.0, o: 0.75 },
  { x: 162, y: 61, r: 2.5, o: 0.86 },
  { x: 180, y: 54, r: 2.2, o: 0.8 },
  { x: 202, y: 46, r: 2.7, o: 0.9 },
  { x: 218, y: 64, r: 2.1, o: 0.74 },
  { x: 244, y: 34, r: 3.1, o: 0.92 },
  { x: 266, y: 24, r: 2.3, o: 0.78 },
  { x: 294, y: 27, r: 3.0, o: 0.9 },
  { x: 316, y: 40, r: 2.6, o: 0.85 },
  { x: 248, y: 76, r: 2.7, o: 0.88 },
  { x: 274, y: 88, r: 3.1, o: 0.95 },
  { x: 304, y: 80, r: 2.4, o: 0.8 },
  { x: 280, y: 56, r: 4.0, o: 0.96 },
  { x: 342, y: 52, r: 2.5, o: 0.84 },
  { x: 364, y: 60, r: 2.1, o: 0.75 },
  { x: 386, y: 49, r: 2.6, o: 0.86 },
  { x: 408, y: 62, r: 2.0, o: 0.72 },
  { x: 430, y: 54, r: 2.5, o: 0.85 },
  { x: 454, y: 49, r: 1.9, o: 0.68 },
  { x: 476, y: 61, r: 2.4, o: 0.8 },
  { x: 498, y: 54, r: 2.1, o: 0.75 },
];

const LEFT_FLOW_PARTICLES = [
  { x: 54, y: 170, r: 2.6 },
  { x: 70, y: 184, r: 2.2 },
  { x: 84, y: 162, r: 3.0 },
  { x: 96, y: 176, r: 2.5 },
  { x: 112, y: 192, r: 2.8 },
  { x: 126, y: 168, r: 2.2 },
  { x: 138, y: 182, r: 3.1 },
  { x: 154, y: 172, r: 2.4 },
  { x: 168, y: 188, r: 2.7 },
  { x: 182, y: 166, r: 2.1 },
];

const RIGHT_FLOW_PARTICLES = [
  { x: 376, y: 172, r: 2.6 },
  { x: 392, y: 186, r: 2.2 },
  { x: 408, y: 166, r: 2.9 },
  { x: 422, y: 180, r: 2.4 },
  { x: 438, y: 192, r: 2.8 },
  { x: 452, y: 168, r: 2.3 },
  { x: 468, y: 184, r: 3.0 },
  { x: 484, y: 174, r: 2.2 },
  { x: 498, y: 188, r: 2.5 },
];

function buildSmoothPath(pts: Array<{ x: number; y: number }>): string {
  if (pts.length === 0) return '';
  if (pts.length === 1) return `M ${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
  let d = `M ${pts[0].x.toFixed(1)} ${pts[0].y.toFixed(1)}`;
  for (let i = 1; i < pts.length; i += 1) {
    const prev = pts[i - 1];
    const curr = pts[i];
    const cx = ((prev.x + curr.x) / 2).toFixed(1);
    d += ` C ${cx} ${prev.y.toFixed(1)}, ${cx} ${curr.y.toFixed(1)}, ${curr.x.toFixed(1)} ${curr.y.toFixed(1)}`;
  }
  return d;
}

function formatLogClock(iso: string, offsetSec: number): string {
  const base = new Date(iso);
  const ms = Number.isNaN(base.getTime()) ? Date.now() : base.getTime();
  const d = new Date(ms + offsetSec * 1000);
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mm = String(d.getUTCMinutes()).padStart(2, '0');
  const ss = String(d.getUTCSeconds()).padStart(2, '0');
  return `${hh}:${mm}:${ss}`;
}

export function BranchCockpitBento({
  profile,
  testCards,
  activeForks,
  awsLive = null,
  endpointCounts,
  navigator,
  onSelectCheck,
  onSwitchLens,
  onCopyPrProof,
}: BranchCockpitBentoProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, '');
  const [hoveredIdx, setHoveredIdx] = useState<number | null>(null);
  const [selectedMeshIdx, setSelectedMeshIdx] = useState<number>(0);

  const verdict = verdictDisplay(profile.delta.verdict);
  const passedCount = testCards.filter((t) => t.status === 'pass').length;
  const passPct = testCards.length > 0 ? Math.round((passedCount / testCards.length) * 100) : 100;
  const totalCiMs = profile.ci_steps.reduce((acc, s) => acc + s.duration_ms, 0);
  const hasHttpLatency = profile.candidate_workload.p99_ms > 0;
  const forkLatencyLabel =
    typeof profile.fork_latency_ms === 'number' && Number.isFinite(profile.fork_latency_ms)
      ? `${profile.fork_latency_ms}ms`
      : 'APFS CoW';

  // Build real curve points for the primary luminous emerald area chart
  const telemetryCurve = useMemo<{
    unitLabel: string;
    heroValue: string;
    heroDelta: string;
    yLabels: [string, string, string];
    points: TelemetryPoint[];
  }>(() => {
    if (hasHttpLatency) {
      const w = profile.candidate_workload;
      const epPts: TelemetryPoint[] =
        w.endpoints.length >= 3
          ? w.endpoints.slice(0, 8).map((ep) => ({
              label: ep.path.length > 12 ? `${ep.path.slice(0, 11)}…` : ep.path,
              value: Math.max(0.1, ep.p99_ms),
              detail: `${ep.method} ${ep.path} · p99 ${formatDurationMs(ep.p99_ms)}`,
            }))
          : [
              { label: 'p50 BASE', value: Math.max(0.1, profile.baseline_workload.p50_ms), detail: `Baseline p50 ${formatDurationMs(profile.baseline_workload.p50_ms)}` },
              { label: 'p50 CAND', value: Math.max(0.1, w.p50_ms), detail: `Candidate p50 ${formatDurationMs(w.p50_ms)}` },
              { label: 'p95 BASE', value: Math.max(0.1, profile.baseline_workload.p95_ms), detail: `Baseline p95 ${formatDurationMs(profile.baseline_workload.p95_ms)}` },
              { label: 'p95 CAND', value: Math.max(0.1, w.p95_ms), detail: `Candidate p95 ${formatDurationMs(w.p95_ms)}` },
              { label: 'p99 BASE', value: Math.max(0.1, profile.baseline_workload.p99_ms), detail: `Baseline p99 ${formatDurationMs(profile.baseline_workload.p99_ms)}` },
              { label: 'p99 CAND', value: Math.max(0.1, w.p99_ms), detail: `Candidate p99 ${formatDurationMs(w.p99_ms)}` },
              { label: 'MAX', value: Math.max(0.1, w.max_ms), detail: `Peak max ${formatDurationMs(w.max_ms)}` },
            ];
      const maxVal = Math.max(...epPts.map((p) => p.value), 1);
      return {
        unitLabel: 'p99 (ms)',
        heroValue: w.p99_ms.toFixed(1),
        heroDelta: `${formatDeltaMs(profile.delta.p99_delta_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)})`,
        yLabels: [maxVal.toFixed(0), (maxVal / 2).toFixed(0), '0'],
        points: epPts,
      };
    }

    // CI & verification cumulative duration curve (e.g., Reassistant /demo verification)
    const steps = profile.ci_steps;
    if (steps.length > 0) {
      let runningMs = 0;
      const pts: TelemetryPoint[] = [
        { label: '0.0s', value: 0.08, detail: `CoW fork ready (${forkLatencyLabel})` },
      ];
      steps.forEach((step, idx) => {
        runningMs += step.duration_ms;
        const progressRatio = totalCiMs > 0 ? runningMs / totalCiMs : (idx + 1) / steps.length;
        // Intermediate ramp point for smooth curve fidelity
        pts.push({
          label: `${(runningMs / 1000).toFixed(1)}s`,
          value: Math.max(0.12, progressRatio),
          detail: `${step.name} · ${step.status.toUpperCase()} in ${formatDurationMs(step.duration_ms)}`,
        });
      });
      return {
        unitLabel: 'CI Gate (s)',
        heroValue: (totalCiMs / 1000).toFixed(2),
        heroDelta: `${passedCount}/${testCards.length} pass`,
        yLabels: ['100%', '50%', '0%'],
        points: pts,
      };
    }

    return {
      unitLabel: 'Checks',
      heroValue: `${passedCount}/${testCards.length}`,
      heroDelta: `${passPct}% green`,
      yLabels: ['1.00', '0.50', '0.0'],
      points: [
        { label: 'FORK', value: 0.2, detail: `CoW fork ${forkLatencyLabel}` },
        { label: 'DIFF', value: 0.45, detail: `${profile.candidate_ref} ← ${profile.baseline_ref}` },
        { label: 'GATES', value: 0.78, detail: `${passedCount}/${testCards.length} gates passed` },
        { label: 'DSSE', value: 0.98, detail: profile.receipt_id ?? 'Verified' },
      ],
    };
  }, [hasHttpLatency, profile, totalCiMs, passedCount, testCards.length, passPct]);

  const chartGeom = useMemo(() => {
    const padL = 42;
    const padR = 22;
    const padT = 18;
    const padB = 34;
    const W = 540;
    const H = 205;
    const plotW = W - padL - padR;
    const plotH = H - padT - padB;
    const maxVal = Math.max(...telemetryCurve.points.map((p) => p.value), 1);

    const coords = telemetryCurve.points.map((pt, idx) => {
      const ratioX =
        telemetryCurve.points.length > 1 ? idx / (telemetryCurve.points.length - 1) : 1;
      const ratioY = Math.max(0, Math.min(1, pt.value / maxVal));
      return {
        x: padL + ratioX * plotW,
        y: padT + (1 - ratioY) * plotH,
        pt,
      };
    });

    const linePath = buildSmoothPath(coords);
    const first = coords[0];
    const last = coords[coords.length - 1];
    const areaPath =
      coords.length > 0
        ? `${linePath} L ${last.x.toFixed(1)} ${(padT + plotH).toFixed(1)} L ${first.x.toFixed(1)} ${(padT + plotH).toFixed(1)} Z`
        : '';

    return { W, H, padL, padR, padT, padB, plotW, plotH, coords, linePath, areaPath, last };
  }, [telemetryCurve]);

  // Build real pipeline items (up to 4 cards, matching the reference stack)
  const pipelineItems = useMemo(() => {
    const maxStepMs = Math.max(...profile.ci_steps.map((s) => s.duration_ms), 1);
    const icons: Array<'violet' | 'cyan' | 'emerald' | 'teal'> = [
      'violet',
      'cyan',
      'emerald',
      'teal',
    ];
    return testCards.slice(0, 4).map((card, idx) => {
      const matchingStep = profile.ci_steps.find(
        (s) => card.id === `ci-${s.name}` || card.name === s.name
      );
      const pct =
        card.status === 'pass'
          ? matchingStep
            ? Math.max(24, Math.min(100, Math.round((matchingStep.duration_ms / maxStepMs) * 100)))
            : 100
          : card.status === 'warn'
            ? 68
            : 32;
      const metricLabel = matchingStep
        ? formatDurationMs(matchingStep.duration_ms)
        : card.status === 'pass'
          ? '100%'
          : card.status.toUpperCase();
      return {
        card,
        tone: icons[idx % icons.length],
        pct: card.status === 'pass' && !matchingStep ? 100 : pct,
        statusLabel:
          card.status === 'pass' ? 'Passed' : card.status === 'warn' ? 'Review' : 'Failed',
        metricLabel,
      };
    });
  }, [testCards, profile.ci_steps]);

  // Build real constellation mesh nodes from profile + active forks + routes + CI steps
  const meshNodes = useMemo<MeshNode[]>(() => {
    const dynamicLabels: Array<{ label: string; meta: string }> = [
      {
        label: `${profile.app_name} (Candidate)`,
        meta: `${profile.candidate_ref} · ${verdict.label}`,
      },
      {
        label: `Baseline (${profile.baseline_ref})`,
        meta: `CoW Fork ${forkLatencyLabel}`,
      },
      {
        label: activeForks[0]?.fork_id ?? 'CoW Sandbox Twin',
        meta: activeForks[0]?.db_port
          ? `PostgreSQL :${activeForks[0].db_port} · Sealed`
          : `Zero-Egress APFS CoW`,
      },
      {
        label: awsLive?.region ? `AWS ${awsLive.region}` : profile.hardware.cpu_model,
        meta: `${profile.hardware.physical_cores}c · ${profile.hardware.total_ram_gib.toFixed(0)} GiB`,
      },
      {
        label: profile.receipt_id ?? 'Ed25519 DSSE',
        meta: profile.receipt_verified ? 'Cryptographically Verified' : 'Attestation Ready',
      },
    ];

    for (const step of profile.ci_steps) {
      dynamicLabels.push({
        label: step.name,
        meta: `${step.status.toUpperCase()} · ${formatDurationMs(step.duration_ms)}`,
      });
    }
    for (const ep of profile.candidate_workload.endpoints) {
      dynamicLabels.push({
        label: `${ep.method} ${ep.path}`,
        meta: `p99 ${formatDurationMs(ep.p99_ms)}`,
      });
    }
    for (const rec of profile.recommendations) {
      dynamicLabels.push({
        label: `${rec.tier_name} (${rec.compute_instance})`,
        meta: `${rec.headroom_pct.toFixed(0)}% headroom`,
      });
    }

    return MESH_LAYOUT.map((pos, idx) => {
      const info = dynamicLabels[idx % dynamicLabels.length];
      return {
        id: `mesh-${idx}`,
        ...pos,
        label: info.label,
        meta: info.meta,
      };
    });
  }, [profile, activeForks, awsLive, verdict.label]);

  // Build live monospace terminal trace rows from real profile telemetry
  const logEntries = useMemo(() => {
    const entries: Array<{ time: string; message: string; tag: string; tone: 'ok' | 'info' | 'warn' | 'err' }> = [];
    let sec = 0;

    entries.push({
      time: formatLogClock(profile.created_at_utc, sec),
      message:
        typeof profile.fork_latency_ms === 'number' && Number.isFinite(profile.fork_latency_ms)
          ? `CoW fork cloned (${profile.candidate_ref} ← ${profile.baseline_ref}) in ${profile.fork_latency_ms}ms`
          : `CoW workspace isolated (${profile.candidate_ref} ← ${profile.baseline_ref})`,
      tag: 'OK',
      tone: 'ok',
    });
    sec += 1;

    for (const step of profile.ci_steps) {
      const sNorm = step.status.toLowerCase();
      entries.push({
        time: formatLogClock(profile.created_at_utc, sec),
        message: `${step.name} completed (${formatDurationMs(step.duration_ms)})`,
        tag: sNorm === 'failed' ? 'FAIL' : sNorm === 'skipped' ? 'SKIP' : 'OK',
        tone: sNorm === 'failed' ? 'err' : sNorm === 'skipped' ? 'warn' : 'ok',
      });
      sec += Math.max(1, Math.round(step.duration_ms / 1000));
    }

    if (endpointCounts.all > 0) {
      entries.push({
        time: formatLogClock(profile.created_at_utc, sec),
        message: `Differential route replay: ${endpointCounts.all} routes (${endpointCounts.regressed} regressed)`,
        tag: endpointCounts.regressed > 0 ? 'WARN' : 'NOMINAL',
        tone: endpointCounts.regressed > 0 ? 'warn' : 'ok',
      });
      sec += 2;
    }

    entries.push({
      time: formatLogClock(profile.created_at_utc, sec),
      message: `Latency p99 ${formatDurationMs(profile.candidate_workload.p99_ms)} (${formatDeltaPct(profile.delta.p99_delta_pct)}) · ${formatRps(profile.candidate_workload.throughput_rps)}`,
      tag: profile.delta.p99_delta_ms <= 0 ? 'NOMINAL' : 'REVIEW',
      tone: profile.delta.p99_delta_ms <= 0 ? 'info' : 'warn',
    });
    sec += 1;

    entries.push({
      time: formatLogClock(profile.created_at_utc, sec),
      message: `Host ${profile.hardware.cpu_model} (${profile.hardware.physical_cores}c / ${profile.hardware.total_ram_gib.toFixed(0)} GiB)`,
      tag: 'ACTIVE',
      tone: 'info',
    });
    sec += 1;

    if (profile.receipt_id) {
      entries.push({
        time: formatLogClock(profile.created_at_utc, sec),
        message: `Ed25519 DSSE receipt ${profile.receipt_id}`,
        tag: profile.receipt_verified ? 'VERIFIED' : 'SIGNED',
        tone: 'ok',
      });
      sec += 1;
    }

    entries.push({
      time: formatLogClock(profile.created_at_utc, sec),
      message: `Release gate verdict: ${verdict.label}`,
      tag: verdict.tone === 'ok' ? 'SHIP' : verdict.tone === 'err' ? 'BLOCKED' : 'REVIEW',
      tone: verdict.tone === 'ok' ? 'ok' : verdict.tone === 'err' ? 'err' : 'warn',
    });

    return entries;
  }, [profile, endpointCounts, verdict]);

  const activeMeshNode = meshNodes[selectedMeshIdx] ?? meshNodes[0];
  const hoveredCoord = hoveredIdx !== null ? chartGeom.coords[hoveredIdx] ?? null : null;

  return (
    <div className="obsidian-bento-grid" data-testid="branch-cockpit-bento">
      {/* ROW 1: Wide Telemetry Area Curve + Verification Pipeline */}
      <div className="obsidian-bento-row obsidian-bento-row-1">
        {/* CARD 1: Live Branch Telemetry */}
        <article className="bento-card bento-card-telemetry" data-testid="bento-telemetry-card">
          <div className="bento-watermark bento-watermark-left" aria-hidden="true">
            <svg viewBox="0 0 80 80" width="96" height="96">
              <path
                d="M16 48a24 24 0 1 1 48 0v14H52V48a12 12 0 1 0-24 0v14H16V48Z"
                fill="currentColor"
              />
            </svg>
          </div>

          <div className="bento-card-head">
            <div className="bento-title-col">
              <h3 className="bento-title">Live Branch Telemetry</h3>
              <p className="bento-subtitle">
                {`${profile.candidate_ref} ← ${profile.baseline_ref} · updated live`}
              </p>
            </div>

            <div className="bento-hero-stat">
              <span className="bento-hero-unit mono">{telemetryCurve.unitLabel}</span>
              <span className="bento-hero-num tabular">{telemetryCurve.heroValue}</span>
              <span className="bento-hero-delta mono tabular">{telemetryCurve.heroDelta}</span>
            </div>

            <button
              type="button"
              className={`bento-status-pill bento-pill-${verdict.tone}`}
              onClick={() => onSwitchLens('perf')}
              title="Open Performance & Build lens"
            >
              {verdict.label.toUpperCase()}
            </button>
          </div>

          <div className="bento-chart-wrap">
            <svg
              viewBox={`0 0 ${chartGeom.W} ${chartGeom.H}`}
              className="bento-area-svg"
              role="img"
              aria-label="Live branch telemetry curve"
            >
              <defs>
                <linearGradient id={`areaFill-${uid}`} x1="0" y1="0" x2="0" y2="1">
                  <stop offset="0%" stopColor="#14e0a3" stopOpacity="0.34" />
                  <stop offset="68%" stopColor="#0ea584" stopOpacity="0.09" />
                  <stop offset="100%" stopColor="#091514" stopOpacity="0.0" />
                </linearGradient>
                <linearGradient id={`windowBand-${uid}`} x1="0" y1="0" x2="0" y2="1">
                  <stop offset="0%" stopColor="#14e0a3" stopOpacity="0.11" />
                  <stop offset="100%" stopColor="#14e0a3" stopOpacity="0.01" />
                </linearGradient>
                <filter id={`glowLine-${uid}`} x="-15%" y="-30%" width="130%" height="160%">
                  <feGaussianBlur stdDeviation="2.6" result="blur" />
                  <feMerge>
                    <feMergeNode in="blur" />
                    <feMergeNode in="SourceGraphic" />
                  </feMerge>
                </filter>
              </defs>

              {/* Subtle candidate window column highlight */}
              <rect
                x={chartGeom.padL + chartGeom.plotW * 0.52}
                y={chartGeom.padT}
                width={chartGeom.plotW * 0.24}
                height={chartGeom.plotH}
                fill={`url(#windowBand-${uid})`}
              />

              {/* Horizontal hairline gridlines + Y labels */}
              {[0, 0.5, 1].map((frac, idx) => {
                const y = chartGeom.padT + frac * chartGeom.plotH;
                return (
                  <g key={frac}>
                    <line
                      x1={chartGeom.padL}
                      y1={y}
                      x2={chartGeom.W - chartGeom.padR}
                      y2={y}
                      stroke="rgba(255,255,255,0.06)"
                      strokeWidth="1"
                    />
                    <text
                      x={chartGeom.padL - 8}
                      y={y + 3.5}
                      textAnchor="end"
                      className="bento-axis-label"
                    >
                      {telemetryCurve.yLabels[idx]}
                    </text>
                  </g>
                );
              })}

              {/* Vertical faint column guides + X labels */}
              {chartGeom.coords.map((c, idx) => (
                <g key={`${c.pt.label}-${idx}`}>
                  <line
                    x1={c.x}
                    y1={chartGeom.padT}
                    x2={c.x}
                    y2={chartGeom.padT + chartGeom.plotH}
                    stroke="rgba(255,255,255,0.035)"
                    strokeWidth="1"
                  />
                  <text
                    x={c.x}
                    y={chartGeom.H - 10}
                    textAnchor="middle"
                    className="bento-axis-label"
                  >
                    {c.pt.label}
                  </text>
                </g>
              ))}

              {/* Area fill + glowing stroke */}
              {chartGeom.areaPath && (
                <path d={chartGeom.areaPath} fill={`url(#areaFill-${uid})`} />
              )}
              {chartGeom.linePath && (
                <path
                  d={chartGeom.linePath}
                  fill="none"
                  stroke="#1ce8a9"
                  strokeWidth="2.2"
                  strokeLinecap="round"
                  filter={`url(#glowLine-${uid})`}
                />
              )}

              {/* Interactive hit dots */}
              {chartGeom.coords.map((c, idx) => (
                <g
                  key={`pt-${idx}`}
                  style={{ cursor: 'pointer' }}
                  onMouseEnter={() => setHoveredIdx(idx)}
                  onMouseLeave={() => setHoveredIdx(null)}
                  onClick={() => onSwitchLens('perf')}
                >
                  <circle cx={c.x} cy={c.y} r="10" fill="transparent" />
                  {hoveredIdx === idx && (
                    <circle
                      cx={c.x}
                      cy={c.y}
                      r="4.5"
                      fill="#050506"
                      stroke="#1ce8a9"
                      strokeWidth="2"
                    />
                  )}
                </g>
              ))}

              {/* Terminal glowing orb */}
              {chartGeom.last && (
                <g>
                  <circle
                    cx={chartGeom.last.x}
                    cy={chartGeom.last.y}
                    r="8"
                    fill="rgba(28, 232, 169, 0.24)"
                  />
                  <circle
                    cx={chartGeom.last.x}
                    cy={chartGeom.last.y}
                    r="3.8"
                    fill="#eafff8"
                    stroke="#1ce8a9"
                    strokeWidth="1.8"
                  />
                </g>
              )}
            </svg>

            <div className="bento-chart-caption mono">
              <span>
                {hoveredCoord
                  ? hoveredCoord.pt.detail
                  : profile.delta.summary || `Fork clone ${forkLatencyLabel} · ${passedCount}/${testCards.length} gates green`}
              </span>
              <button
                type="button"
                className="bento-inline-link"
                onClick={() => onSwitchLens('perf')}
              >
                Full charts →
              </button>
            </div>
          </div>
        </article>

        {/* CARD 2: Verification Pipeline (AI Agent Network layout) */}
        <article className="bento-card bento-card-pipeline" data-testid="bento-pipeline-card">
          <div className="bento-watermark bento-watermark-topright" aria-hidden="true">
            <svg viewBox="0 0 64 64" width="64" height="64">
              <rect x="18" y="18" width="28" height="28" rx="4" fill="none" stroke="currentColor" strokeWidth="3" />
              <path d="M24 10v8M32 10v8M40 10v8M24 46v8M32 46v8M40 46v8M10 24h8M10 32h8M10 40h8M46 24h8M46 32h8M46 40h8" stroke="currentColor" strokeWidth="3" strokeLinecap="round" />
            </svg>
          </div>

          <div className="bento-card-head bento-card-head-compact">
            <div className="bento-title-col">
              <h3 className="bento-title">Verification Pipeline</h3>
              <p className="bento-subtitle">
                {`${passedCount}/${testCards.length} gates · click any check to replay`}
              </p>
            </div>
          </div>

          <div className="bento-pipeline-list">
            {pipelineItems.map(({ card, tone, pct, statusLabel, metricLabel }) => (
              <button
                key={card.id}
                type="button"
                className="bento-pipeline-row"
                data-testid={`bento-check-${card.id}`}
                onClick={() => onSelectCheck(card)}
              >
                <span className={`bento-agent-icon bento-agent-${tone}`} aria-hidden="true">
                  <span className="bento-agent-dot" />
                </span>
                <span className="bento-agent-meta">
                  <span className="bento-agent-name">{card.name}</span>
                  <span className="bento-agent-desc">{card.tested}</span>
                </span>
                <span className="bento-agent-progress">
                  <span className="bento-agent-progress-top">
                    <span className="bento-agent-state">{statusLabel}</span>
                    <span className="bento-agent-pct mono tabular">{metricLabel}</span>
                  </span>
                  <span className="bento-progress-track">
                    <span
                      className={`bento-progress-fill bento-fill-${card.status}`}
                      style={{ width: `${pct}%` }}
                    />
                  </span>
                </span>
              </button>
            ))}
          </div>

          <div className="bento-card-foot">
            <button
              type="button"
              className="bento-inline-link mono"
              onClick={() => onSwitchLens('checks')}
            >
              {`Open all ${testCards.length} checks & CI waterfall →`}
            </button>
          </div>
        </article>
      </div>

      {/* ROW 2: System Topology Mesh + Tri-Fork Differential Flow */}
      <div className="obsidian-bento-row obsidian-bento-row-2">
        {/* CARD 3: Fork & Service Mesh (Molecular Mapping layout) */}
        <article className="bento-card bento-card-mesh" data-testid="bento-mesh-card">
          <div className="bento-card-head bento-card-head-compact">
            <div className="bento-title-col">
              <h3 className="bento-title">Fork &amp; Service Mesh</h3>
              <p className="bento-subtitle">
                CoW topology &amp; verified route graph
              </p>
            </div>
          </div>

          <div className="bento-mesh-stage">
            <svg
              viewBox="0 0 320 250"
              className="bento-mesh-svg"
              role="img"
              aria-label="Interactive fork and service topology mesh"
            >
              <defs>
                <radialGradient id={`orbEmerald-${uid}`} cx="35%" cy="30%" r="65%">
                  <stop offset="0%" stopColor="#d2fff0" />
                  <stop offset="45%" stopColor="#19e3a8" />
                  <stop offset="100%" stopColor="#096b53" />
                </radialGradient>
                <radialGradient id={`orbCyan-${uid}`} cx="35%" cy="30%" r="65%">
                  <stop offset="0%" stopColor="#e2f8ff" />
                  <stop offset="45%" stopColor="#4fd1ff" />
                  <stop offset="100%" stopColor="#0d5b7a" />
                </radialGradient>
                <radialGradient id={`orbViolet-${uid}`} cx="35%" cy="30%" r="65%">
                  <stop offset="0%" stopColor="#efe4ff" />
                  <stop offset="45%" stopColor="#9b7bff" />
                  <stop offset="100%" stopColor="#3c287a" />
                </radialGradient>
                <filter id={`orbGlow-${uid}`} x="-60%" y="-60%" width="220%" height="220%">
                  <feGaussianBlur stdDeviation="3.2" result="blur" />
                  <feMerge>
                    <feMergeNode in="blur" />
                    <feMergeNode in="SourceGraphic" />
                  </feMerge>
                </filter>
              </defs>

              {/* Constellation bonds */}
              {MESH_EDGES.map(([aIdx, bIdx]) => {
                const a = meshNodes[aIdx];
                const b = meshNodes[bIdx];
                const isConnected = selectedMeshIdx === aIdx || selectedMeshIdx === bIdx;
                return (
                  <line
                    key={`${aIdx}-${bIdx}`}
                    x1={a.x}
                    y1={a.y}
                    x2={b.x}
                    y2={b.y}
                    stroke={isConnected ? 'rgba(28, 232, 169, 0.55)' : 'rgba(100, 210, 255, 0.2)'}
                    strokeWidth={isConnected ? 1.4 : 0.9}
                  />
                );
              })}

              {/* Glowing constellation orbs */}
              {meshNodes.map((node, idx) => {
                const isSelected = selectedMeshIdx === idx;
                const fillId =
                  node.tone === 'emerald'
                    ? `url(#orbEmerald-${uid})`
                    : node.tone === 'violet'
                      ? `url(#orbViolet-${uid})`
                      : `url(#orbCyan-${uid})`;
                return (
                  <g
                    key={node.id}
                    style={{ cursor: 'pointer' }}
                    onMouseEnter={() => setSelectedMeshIdx(idx)}
                    onClick={() => setSelectedMeshIdx(idx)}
                  >
                    {isSelected && (
                      <circle
                        cx={node.x}
                        cy={node.y}
                        r={node.r + 6}
                        fill="rgba(28, 232, 169, 0.16)"
                        stroke="rgba(28, 232, 169, 0.6)"
                        strokeWidth="1"
                      />
                    )}
                    <circle
                      cx={node.x}
                      cy={node.y}
                      r={node.r}
                      fill={fillId}
                      filter={`url(#orbGlow-${uid})`}
                    />
                  </g>
                );
              })}
            </svg>
          </div>

          <div className="bento-mesh-readout mono">
            <span className="bento-mesh-node-name truncate-text">{activeMeshNode.label}</span>
            <span className="bento-mesh-node-meta">{activeMeshNode.meta}</span>
          </div>
        </article>

        {/* CARD 4: Tri-Fork Flow Control (Synthesis Control microfluidic layout) */}
        <article className="bento-card bento-card-flow" data-testid="bento-flow-card">
          <div className="bento-watermark bento-watermark-bottomleft" aria-hidden="true">
            <svg viewBox="0 0 80 80" width="90" height="90">
              <path
                d="M52 16l12 12-30 30-16 4 4-16 30-30Z"
                fill="currentColor"
              />
            </svg>
          </div>

          <div className="bento-card-head">
            <div className="bento-title-col">
              <h3 className="bento-title">Tri-Fork Flow Control</h3>
              <p className="bento-subtitle">
                End-to-end CoW isolation &amp; baseline vs candidate convergence
              </p>
            </div>
            <div className="bento-flow-pills">
              <button
                type="button"
                className="bento-mini-btn mono"
                onClick={() => onSwitchLens('routes')}
              >
                {endpointCounts.all > 0 ? `${endpointCounts.all} Routes →` : 'Route Diffs →'}
              </button>
              {navigator && (
                <button
                  type="button"
                  className="bento-mini-btn mono"
                  onClick={() =>
                    navigator.navigate({
                      tab: 'forks',
                      reason: `Inspecting CoW forks for ${profile.feature_name}`,
                    })
                  }
                >
                  {`${activeForks.length} Forks →`}
                </button>
              )}
            </div>
          </div>

          <div className="bento-flow-stage">
            <svg
              viewBox="0 0 540 230"
              className="bento-flow-svg"
              role="img"
              aria-label="Tri-Fork CoW isolation and differential convergence flow"
            >
              <defs>
                <radialGradient id={`coreOrb-${uid}`} cx="45%" cy="42%" r="55%">
                  <stop offset="0%" stopColor="#d8eaff" stopOpacity="0.92" />
                  <stop offset="42%" stopColor="#9b7bff" stopOpacity="0.65" />
                  <stop offset="76%" stopColor="#18d4a0" stopOpacity="0.34" />
                  <stop offset="100%" stopColor="#091015" stopOpacity="0" />
                </radialGradient>
                <radialGradient id={`chamberGlow-${uid}`} cx="50%" cy="50%" r="50%">
                  <stop offset="0%" stopColor="#4fd1ff" stopOpacity="0.18" />
                  <stop offset="100%" stopColor="#091015" stopOpacity="0" />
                </radialGradient>
              </defs>

              {/* UPPER MICROFLUIDIC CHANNEL: CoW Isolation Chamber */}
              <path
                d="M 32 42 L 222 42 Q 240 42 252 24 A 46 46 0 0 1 308 24 Q 320 42 338 42 L 508 42"
                fill="none"
                stroke="rgba(255,255,255,0.08)"
                strokeWidth="1.2"
              />
              <path
                d="M 32 70 L 222 70 Q 240 70 252 88 A 46 46 0 0 0 308 88 Q 320 70 338 70 L 508 70"
                fill="none"
                stroke="rgba(255,255,255,0.08)"
                strokeWidth="1.2"
              />
              <circle cx="280" cy="56" r="44" fill={`url(#chamberGlow-${uid})`} />
              <circle
                cx="280"
                cy="56"
                r="26"
                fill="none"
                stroke="rgba(79, 209, 255, 0.25)"
                strokeWidth="1"
                strokeDasharray="4 4"
              />
              <circle
                cx="280"
                cy="56"
                r="10"
                fill="none"
                stroke="rgba(28, 232, 169, 0.65)"
                strokeWidth="1.4"
                strokeDasharray="4 5"
                className="khala-dotted-march"
                style={{ animation: 'kineticMarch 2.4s linear infinite' }}
              />

              {TOP_PARTICLES.map((p, idx) => (
                <circle
                  key={`tp-${idx}`}
                  cx={p.x}
                  cy={p.y}
                  r={p.r}
                  fill={idx % 3 === 0 ? '#1ce8a9' : '#4fd1ff'}
                  fillOpacity={p.o}
                />
              ))}

              <text x="36" y="29" className="bento-axis-label">
                {`COW SNAPSHOT · ${forkLatencyLabel.toUpperCase()}`}
              </text>
              <text x="504" y="29" textAnchor="end" className="bento-axis-label">
                ZERO-EGRESS ISOLATION
              </text>

              {/* LOWER CONVERGENCE CHANNEL: Baseline vs Candidate Differential */}
              <path
                d="M 46 152 L 210 152 Q 226 152 238 138 A 44 44 0 0 1 322 138 Q 334 152 350 152 L 504 152"
                fill="none"
                stroke="rgba(255,255,255,0.07)"
                strokeWidth="1.2"
              />
              <path
                d="M 46 204 L 210 204 Q 226 204 238 218 A 44 44 0 0 0 322 218 Q 334 204 350 204 L 504 204"
                fill="none"
                stroke="rgba(255,255,255,0.07)"
                strokeWidth="1.2"
              />

              {/* Convergence arrows */}
              <path
                d="M 196 178 L 222 178 M 216 173 L 222 178 L 216 183"
                fill="none"
                stroke="rgba(255,255,255,0.28)"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <path
                d="M 364 178 L 338 178 M 344 173 L 338 178 L 344 183"
                fill="none"
                stroke="rgba(255,255,255,0.28)"
                strokeWidth="1.4"
                strokeLinecap="round"
                strokeLinejoin="round"
              />

              {LEFT_FLOW_PARTICLES.map((p, idx) => (
                <circle
                  key={`lp-${idx}`}
                  cx={p.x}
                  cy={p.y}
                  r={p.r}
                  fill="#9b7bff"
                  fillOpacity={0.78}
                />
              ))}
              {RIGHT_FLOW_PARTICLES.map((p, idx) => (
                <circle
                  key={`rp-${idx}`}
                  cx={p.x}
                  cy={p.y}
                  r={p.r}
                  fill="#1ce8a9"
                  fillOpacity={0.82}
                />
              ))}

              {/* Central glowing convergence orb */}
              <circle cx="280" cy="178" r="36" fill={`url(#coreOrb-${uid})`} />
              <circle
                cx="280"
                cy="178"
                r="34"
                fill="none"
                stroke="rgba(255,255,255,0.14)"
                strokeWidth="1"
              />
              <text
                x="280"
                y="175"
                textAnchor="middle"
                fill="#f5f5f7"
                fontSize="11"
                fontWeight="700"
                fontFamily="var(--font-mono)"
              >
                {endpointCounts.regressed > 0
                  ? `${endpointCounts.regressed} REGR`
                  : `${passedCount}/${testCards.length}`}
              </text>
              <text
                x="280"
                y="189"
                textAnchor="middle"
                fill="#c7f9ea"
                fontSize="8.5"
                fontFamily="var(--font-mono)"
              >
                {hasHttpLatency ? formatDeltaPct(profile.delta.p99_delta_pct) : 'VERIFIED'}
              </text>

              <text x="50" y="140" className="bento-axis-label">
                {`BASELINE · ${profile.baseline_ref.slice(0, 12)}`}
              </text>
              <text x="502" y="140" textAnchor="end" className="bento-axis-label">
                {`CANDIDATE · ${profile.candidate_ref.slice(0, 12)}`}
              </text>
            </svg>
          </div>
        </article>
      </div>

      {/* ROW 3: Proof Integrity + Live Verification Log */}
      <div className="obsidian-bento-row obsidian-bento-row-3">
        {/* CARD 5: Proof Integrity (Payload Integrity layout) */}
        <article className="bento-card bento-card-integrity" data-testid="bento-integrity-card">
          <div className="bento-watermark bento-watermark-topright" aria-hidden="true">
            <svg viewBox="0 0 64 64" width="56" height="56">
              <polygon
                points="32,8 52,20 52,44 32,56 12,44 12,20"
                fill="none"
                stroke="currentColor"
                strokeWidth="2.4"
              />
            </svg>
          </div>

          <div className="bento-card-head bento-card-head-compact">
            <div className="bento-title-col">
              <h3 className="bento-title">Proof Integrity</h3>
              <p className="bento-subtitle">
                {profile.receipt_verified
                  ? `Ed25519 DSSE verified · ${passPct}% gate accuracy`
                  : `Cryptographic proof ledger · ${passPct}% checks passed`}
              </p>
            </div>
          </div>

          <div className="bento-integrity-body">
            <div className="bento-integrity-meta">
              <div className="bento-formula mono">
                <span className="bento-formula-accent">Ed25519</span>
                <span className="bento-formula-sub">DSSE</span>
                <span className="bento-formula-accent">SHA</span>
                <span className="bento-formula-sub">256</span>
              </div>

              <div className="bento-weight-block">
                <span className="bento-weight-label">Receipt / Host</span>
                <span className="bento-weight-val mono">
                  {profile.receipt_id ?? `${profile.hardware.cpu_model}`}
                </span>
                <span className="bento-weight-sub mono">
                  {`${profile.hardware.cpu_model} · ${profile.hardware.physical_cores}c · ${profile.hardware.total_ram_gib.toFixed(0)} GiB`}
                </span>
              </div>

              <div className="bento-integrity-actions">
                {profile.receipt_id && navigator && (
                  <button
                    type="button"
                    className="bento-mini-btn mono"
                    onClick={() =>
                      navigator.openReceipt(
                        profile.receipt_id!,
                        `${profile.app_name} / ${profile.feature_name}`
                      )
                    }
                  >
                    Inspect DSSE →
                  </button>
                )}
                <button
                  type="button"
                  className="bento-mini-btn mono"
                  onClick={onCopyPrProof}
                >
                  Copy Proof
                </button>
              </div>
            </div>

            {/* Crisp Hexagonal Merkle / Attestation Wireframe SVG */}
            <div className="bento-lattice-wrap" aria-hidden="true">
              <svg viewBox="0 0 260 175" className="bento-lattice-svg">
                {/* Hex ring 1 (Checks) */}
                <polygon
                  points="76,72 98,60 120,72 120,98 98,110 76,98"
                  fill="none"
                  stroke="rgba(235, 245, 250, 0.65)"
                  strokeWidth="1.2"
                />
                {/* Hex ring 2 (Merkle Root) */}
                <polygon
                  points="138,72 160,60 182,72 182,98 160,110 138,98"
                  fill="none"
                  stroke="rgba(235, 245, 250, 0.65)"
                  strokeWidth="1.2"
                />
                {/* Hex ring 3 (DSSE Sig) */}
                <polygon
                  points="182,38 204,26 226,38 226,64 204,76 182,64"
                  fill="none"
                  stroke="rgba(28, 232, 169, 0.72)"
                  strokeWidth="1.2"
                />
                {/* Connecting bonds & branches */}
                <path
                  d="M120,85 L138,85 M76,72 L56,60 M76,98 L56,112 M98,110 L98,136 L78,148 M160,110 L160,136 L182,148 M182,98 L206,112 L226,100 M226,38 L244,28 M160,60 L160,36 L140,24"
                  fill="none"
                  stroke="rgba(235, 245, 250, 0.48)"
                  strokeWidth="1.15"
                />
                {/* Micro cryptographic labels */}
                <text x="34" y="62" className="bento-chem-label">FORK</text>
                <text x="36" y="116" className="bento-chem-label">DIFF</text>
                <text x="122" y="26" className="bento-chem-label">HASH</text>
                <text x="234" y="24" className="bento-chem-label bento-chem-ok">SIG</text>
                <text x="64" y="156" className="bento-chem-label">GATE</text>
                <text x="184" y="156" className="bento-chem-label bento-chem-ok">DSSE</text>
                <text x="228" y="102" className="bento-chem-label">KEY</text>
                <circle cx="204" cy="51" r="3" fill="#1ce8a9" />
                <circle cx="160" cy="85" r="2.5" fill="#4fd1ff" />
                <circle cx="98" cy="85" r="2.5" fill="#e8f5f0" />
              </svg>
            </div>
          </div>
        </article>

        {/* CARD 6: Live Verification Log (Clinical Tracking terminal layout) */}
        <article className="bento-card bento-card-log" data-testid="bento-log-card">
          <div className="bento-watermark bento-watermark-topright" aria-hidden="true">
            <svg viewBox="0 0 64 64" width="56" height="56">
              <path
                d="M32 8 52 16v14c0 14-8.5 23.5-20 27-11.5-3.5-20-13-20-27V16L32 8Z"
                fill="none"
                stroke="currentColor"
                strokeWidth="2.4"
              />
            </svg>
          </div>

          <div className="bento-card-head bento-card-head-compact">
            <div className="bento-title-col">
              <h3 className="bento-title">Live Verification Log</h3>
              <p className="bento-subtitle">
                Real-time fork, gate &amp; receipt trace
              </p>
            </div>
          </div>

          <div className="bento-terminal-stream mono" role="log" aria-label="Live verification log">
            {logEntries.map((entry, idx) => (
              <div key={`${entry.time}-${idx}`} className="bento-log-line">
                <span className="bento-log-prompt">&gt;</span>
                <span className="bento-log-time">{`[${entry.time}]`}</span>
                <span className="bento-log-msg">{entry.message}</span>
                <span className="bento-log-dots" aria-hidden="true" />
                <span className={`bento-log-tag bento-tag-${entry.tone}`}>
                  {`[${entry.tag}]`}
                </span>
              </div>
            ))}
          </div>
        </article>
      </div>
    </div>
  );
}
