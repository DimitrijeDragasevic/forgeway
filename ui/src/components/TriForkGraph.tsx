import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Badge,
  formatBackend,
  formatBytes,
  formatDeltaPct,
  formatDurationMs,
  formatNumber,
  formatRps,
  verdictDisplay,
} from '../formatters';
import {
  extractPrNumberFromForkId,
  type ConsoleNavigator,
  type EndpointFilterKind,
  type FeatureLabSection,
} from '../navigation';
import type { FeatureComparisonProfile, ForkHandle } from '../types';
import {
  buildForksGraphLineage,
  buildProfileGraphLineage,
  type GraphLineageContext,
} from '../prLineage';
import { GraphContextStrip } from './GraphContextStrip';
import { ThreeWarpPrismCanvas } from './three/ThreeWarpPrismCanvas';

export type TriForkNodeId = 'root' | 'base-a' | 'base-b' | 'cand' | 'prover' | 'gate';

interface TriForkProofGraphProps {
  profile: FeatureComparisonProfile;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
  onJumpSection?: (section: FeatureLabSection, endpointFilter?: EndpointFilterKind) => void;
}

function splitVerdictLines(label: string): string[] {
  if (label.length <= 13) {
    return [label];
  }
  const words = label.split(/\s+/).filter(Boolean);
  if (words.length >= 2) {
    return [words[0], words.slice(1).join(' ')];
  }
  return [label];
}

export function TriForkProofGraph({
  profile,
  lineage,
  navigator,
  onJumpSection,
}: TriForkProofGraphProps) {
  const [stage, setStage] = useState<number>(4);
  const [runSeq, setRunSeq] = useState<number>(1);
  const [selectedNode, setSelectedNode] = useState<TriForkNodeId>('cand');
  const timersRef = useRef<number[]>([]);

  const clearTimers = useCallback(() => {
    for (const id of timersRef.current) {
      window.clearTimeout(id);
    }
    timersRef.current = [];
  }, []);

  const startReplay = useCallback(() => {
    clearTimers();
    setRunSeq((n) => n + 1);
    setStage(1);
    timersRef.current.push(window.setTimeout(() => setStage(2), 620));
    timersRef.current.push(window.setTimeout(() => setStage(3), 1350));
    timersRef.current.push(window.setTimeout(() => setStage(4), 2150));
  }, [clearTimers]);

  useEffect(() => {
    startReplay();
    return clearTimers;
  }, [profile.profile_id, startReplay, clearTimers]);

  const verdict = verdictDisplay(profile.delta.verdict);
  const effectiveLineage = lineage ?? buildProfileGraphLineage(profile);
  const verdictLines = splitVerdictLines(verdict.label);
  const forkMs = profile.fork_latency_ms ?? 11;
  const baseP50 = profile.baseline_workload.p50_ms;
  const baseP99 = profile.baseline_workload.p99_ms;
  const candP99 = profile.candidate_workload.p99_ms;
  const baseRps = profile.baseline_workload.throughput_rps;
  const candRps = profile.candidate_workload.throughput_rps;
  const totalReqs = profile.candidate_workload.total_requests;
  const baseReqs = profile.baseline_workload.total_requests;

  const nodeMeta: Record<TriForkNodeId, { title: string; detail: string; stat: string }> = {
    root: {
      title: `GOLDEN SNAPSHOT // ${profile.app_name}`,
      detail: `Immutable Copy-on-Write baseline (${profile.baseline_ref}) with deterministic PK/FK shadow masking.`,
      stat: `${forkMs}ms CoW`,
    },
    'base-a': {
      title: 'FORK 01 // BASE-A (CONTROL)',
      detail: `Baseline replay control fork at ${profile.baseline_workload.origin} under sealed egress (HTTP 599).`,
      stat: `p99 ${formatDurationMs(baseP99)}`,
    },
    'base-b': {
      title: 'FORK 02 // BASE-B (CONTROL REPLICA)',
      detail: `Identical baseline fork (${formatNumber(baseReqs)} sealed requests, p50 ${formatDurationMs(baseP50)}) used to cancel host scheduling jitter.`,
      stat: `p50 ${formatDurationMs(baseP50)}`,
    },
    cand: {
      title: `FORK 03 // CANDIDATE (${profile.candidate_ref})`,
      detail: `${profile.feature_name}: p99 ${formatDurationMs(candP99)} (${formatDeltaPct(profile.delta.p99_delta_pct)}), ${formatRps(candRps)}.`,
      stat: formatDeltaPct(profile.delta.p99_delta_pct),
    },
    prover: {
      title: 'TRI-FORK NOISE SUBTRACTOR',
      detail: `Isolates net candidate latency delta (${profile.delta.p99_delta_ms.toFixed(1)}ms) across ${formatNumber(totalReqs)} sealed requests.`,
      stat: `${formatNumber(totalReqs)} reqs`,
    },
    gate: {
      title: 'ED25519 DSSE PROOF GATE',
      detail: profile.receipt_id
        ? `Signed in-toto v1 receipt ${profile.receipt_id} (${profile.receipt_verified ? 'verified' : 'recorded'}).`
        : `Asymmetric PR gate verdict: ${verdict.label}.`,
      stat: verdict.label,
    },
  };

  const activeInfo = nodeMeta[selectedNode];

  const renderNodeAction = () => {
    if (selectedNode === 'root' || selectedNode === 'base-a' || selectedNode === 'base-b') {
      if (!navigator) return null;
      return (
        <button
          type="button"
          className="btn-ghost-sm"
          onClick={() =>
            navigator.navigate({
              tab: 'forks',
              reason: `Tri-Fork ${selectedNode.toUpperCase()} → Active CoW Forks`,
            })
          }
        >
          Inspect Active Forks →
        </button>
      );
    }
    if (selectedNode === 'cand') {
      if (!onJumpSection) return null;
      return (
        <button
          type="button"
          className="btn-ghost-sm"
          onClick={() => onJumpSection('endpoints', 'all')}
        >
          Inspect Endpoint Diffs ↓
        </button>
      );
    }
    if (selectedNode === 'prover') {
      if (profile.delta.endpoints_regressed > 0 && onJumpSection) {
        return (
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() => onJumpSection('endpoints', 'regressed')}
          >
            Inspect Regressed Routes ↓
          </button>
        );
      }
      if (navigator) {
        return (
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() =>
              navigator.navigate({
                tab: 'runs',
                reason: `Tri-Fork Prover (${profile.app_name}) → Proof Runs`,
              })
            }
          >
            View Proof Runs →
          </button>
        );
      }
      return null;
    }
    if (selectedNode === 'gate') {
      if (profile.receipt_id && navigator) {
        return (
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() => navigator.openReceipt(profile.receipt_id!, 'Tri-Fork DSSE Gate')}
          >
            Inspect DSSE Receipt →
          </button>
        );
      }
      if (navigator) {
        return (
          <button
            type="button"
            className="btn-ghost-sm"
            onClick={() =>
              navigator.navigate({
                tab: 'approvals',
                reason: `Tri-Fork Gate (${profile.app_name}) → Approvals`,
              })
            }
          >
            Open Approvals →
          </button>
        );
      }
    }
    return null;
  };

  const stepClass = (idx: number) =>
    stage > idx
      ? 'kinetic-step kinetic-step-done'
      : stage === idx
        ? 'kinetic-step kinetic-step-active'
        : 'kinetic-step';

  const nodeClass = (id: TriForkNodeId, litAt: number, isVerified = false) => {
    const classes = ['kinetic-node'];
    if (stage >= litAt) classes.push('kinetic-node-lit');
    if (stage === litAt) classes.push('kinetic-node-ping');
    if (isVerified && stage >= 4) classes.push('kinetic-node-verified');
    if (selectedNode === id) classes.push('kinetic-node-selected');
    return classes.join(' ');
  };

  return (
    <div className="panel-card kinetic-graph-card" data-testid="trifork-kinetic-graph">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">DETERMINISTIC TRI-FORK PIPELINE</span>
          <h3 className="panel-card-title">
            {`${profile.app_name} — Start-to-End CoW Proof Pipeline`}
          </h3>
          <p className="panel-card-subtitle">
            1. CoW Snapshot Fork → 2. Sealed HTTP 599 Replay → 3. Base-A/Base-B Noise Subtraction → 4. Ed25519 DSSE Gate
          </p>
        </div>
        <div className="meta-pills">
          <Badge
            label={stage >= 4 ? verdict.label : 'REPLAYING PROOF...'}
            tone={stage >= 4 ? verdict.tone : 'info'}
          />
          <button
            type="button"
            className="btn-accent"
            onClick={startReplay}
          >
            Replay Start → End
          </button>
        </div>
      </div>

      <GraphContextStrip lineage={effectiveLineage} navigator={navigator} compact />

      <div className="kinetic-stage-grid">
        <div className={stepClass(1)}>
          <div className="kinetic-step-eyebrow">STAGE 01 • COW FORK</div>
          <div className="kinetic-step-row tabular">
            <span>Snapshot Clone</span>
            <span>{`${forkMs}ms`}</span>
          </div>
          <div className="kinetic-step-bar" />
        </div>
        <div className={stepClass(2)}>
          <div className="kinetic-step-eyebrow">STAGE 02 • SEALED 599</div>
          <div className="kinetic-step-row tabular">
            <span>L7 Replay</span>
            <span>{stage >= 2 ? `${formatNumber(totalReqs)} reqs` : 'pending'}</span>
          </div>
          <div className="kinetic-step-bar" />
        </div>
        <div className={stepClass(3)}>
          <div className="kinetic-step-eyebrow">STAGE 03 • BASE-A − BASE-B</div>
          <div className="kinetic-step-row tabular">
            <span>Noise Subtract</span>
            <span>{stage >= 3 ? formatDeltaPct(profile.delta.p99_delta_pct) : 'pending'}</span>
          </div>
          <div className="kinetic-step-bar" />
        </div>
        <div className={stepClass(4)}>
          <div className="kinetic-step-eyebrow">STAGE 04 • IN-TOTO V1</div>
          <div className="kinetic-step-row tabular">
            <span>DSSE Gate</span>
            <span>{stage >= 4 ? (profile.receipt_verified ? 'VERIFIED' : 'PROVEN') : 'running'}</span>
          </div>
          <div className="kinetic-step-bar" />
        </div>
      </div>

      <div className="kinetic-svg-stage holo-graph-stage">
        <ThreeWarpPrismCanvas />
        <svg
          key={runSeq}
          viewBox="0 0 1136 340"
          className="kinetic-svg"
          role="group"
          aria-label={`Animated Tri-Fork CoW execution graph for ${profile.app_name}`}
        >
          <defs>
            <pattern
              id={`tf-dot-grid-${runSeq}`}
              width="20"
              height="20"
              patternUnits="userSpaceOnUse"
            >
              <circle cx="10" cy="10" r="0.85" fill="rgba(161, 161, 170, 0.16)" />
            </pattern>
            <path id={`tf-snap-a-${runSeq}`} d="M 218 170 C 275 170, 290 62, 355 62" />
            <path id={`tf-snap-b-${runSeq}`} d="M 218 170 L 355 170" />
            <path id={`tf-snap-c-${runSeq}`} d="M 218 170 C 275 170, 290 278, 355 278" />
            <path id={`tf-a-sub-${runSeq}`} d="M 595 62 C 655 62, 660 150, 718 159" />
            <path id={`tf-b-sub-${runSeq}`} d="M 595 170 L 718 170" />
            <path id={`tf-c-sub-${runSeq}`} d="M 595 278 C 655 278, 660 190, 718 181" />
            <path id={`tf-sub-gate-${runSeq}`} d="M 884 170 L 936 170" />
          </defs>

          {/* Hairline Dot-Matrix Schematic Background */}
          <rect x="0" y="0" width="1136" height="340" fill={`url(#tf-dot-grid-${runSeq})`} />

          {/* Animated Dotted Flow Lines */}
          <use href={`#tf-snap-a-${runSeq}`} className="kinetic-edge-base" />
          <use href={`#tf-snap-b-${runSeq}`} className="kinetic-edge-base" />
          <use href={`#tf-snap-c-${runSeq}`} className="kinetic-edge-accent" />

          <use
            href={`#tf-snap-a-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 1 ? 'kinetic-edge-beam-firing' : ''}`}
          />
          <use
            href={`#tf-snap-b-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 1 ? 'kinetic-edge-beam-firing' : ''}`}
          />
          <use
            href={`#tf-snap-c-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 1 ? 'kinetic-edge-beam-firing' : ''}`}
          />

          <use href={`#tf-a-sub-${runSeq}`} className="kinetic-edge-base" />
          <use href={`#tf-b-sub-${runSeq}`} className="kinetic-edge-base" />
          <use href={`#tf-c-sub-${runSeq}`} className="kinetic-edge-accent" />

          <use
            href={`#tf-a-sub-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 3 ? 'kinetic-edge-beam-firing' : ''}`}
          />
          <use
            href={`#tf-b-sub-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 3 ? 'kinetic-edge-beam-firing' : ''}`}
          />
          <use
            href={`#tf-c-sub-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 3 ? 'kinetic-edge-beam-firing' : ''}`}
          />

          <use href={`#tf-sub-gate-${runSeq}`} className="kinetic-edge-accent" />
          <use
            href={`#tf-sub-gate-${runSeq}`}
            className={`kinetic-edge-beam ${stage >= 4 ? 'kinetic-edge-beam-firing' : ''}`}
          />

          {/* Travelling Optical Flow Packets Along Schematic Curves */}
          <circle r="3.2" className="kinetic-packet-muted">
            <animateMotion dur="2.1s" repeatCount="indefinite" begin="0s">
              <mpath href={`#tf-snap-a-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="3.2" className="kinetic-packet-muted">
            <animateMotion dur="2.1s" repeatCount="indefinite" begin="0.35s">
              <mpath href={`#tf-snap-b-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="4.2" fill="#64d2ff" className="kinetic-packet">
            <animateMotion dur="1.55s" repeatCount="indefinite" begin="0.1s">
              <mpath href={`#tf-snap-c-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="2.6" fill="#64d2ff" className="kinetic-packet">
            <animateMotion dur="1.55s" repeatCount="indefinite" begin="0.88s">
              <mpath href={`#tf-snap-c-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="3.2" className="kinetic-packet-muted">
            <animateMotion dur="2.0s" repeatCount="indefinite" begin="0.5s">
              <mpath href={`#tf-a-sub-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="4.2" fill="#64d2ff" className="kinetic-packet">
            <animateMotion dur="1.45s" repeatCount="indefinite" begin="0.2s">
              <mpath href={`#tf-c-sub-${runSeq}`} />
            </animateMotion>
          </circle>
          <circle r="4.0" fill="#30d158" className="kinetic-packet">
            <animateMotion dur="1.1s" repeatCount="indefinite" begin="0s">
              <mpath href={`#tf-sub-gate-${runSeq}`} />
            </animateMotion>
          </circle>

          {/* Root Snapshot Node */}
          <g
            className={nodeClass('root', 1)}
            role="button"
            tabIndex={0}
            aria-label="Inspect Golden Snapshot node"
            aria-pressed={selectedNode === 'root'}
            onClick={() => setSelectedNode('root')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('root');
              }
            }}
          >
            <rect x="18" y="114" width="200" height="112" rx="12" className="kinetic-sonar" />
            <rect
              x="18"
              y="114"
              width="200"
              height="112"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={selectedNode === 'root' ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="34" y="139" className="kinetic-node-accent-label">GOLDEN SNAPSHOT</text>
            <text x="34" y="165" className="kinetic-node-title">{profile.app_name.slice(0, 18)}</text>
            <text x="34" y="186" className="kinetic-node-sub">{profile.baseline_ref.slice(0, 22)}</text>
            <text x="34" y="207" className="kinetic-node-label">{`CoW Clone • ${forkMs}ms`}</text>
          </g>

          {/* Base-A Fork */}
          <g
            className={nodeClass('base-a', 2)}
            role="button"
            tabIndex={0}
            aria-label="Inspect Base-A fork node"
            aria-pressed={selectedNode === 'base-a'}
            onClick={() => setSelectedNode('base-a')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('base-a');
              }
            }}
          >
            <rect x="355" y="20" width="240" height="84" rx="12" className="kinetic-sonar" />
            <rect
              x="355"
              y="20"
              width="240"
              height="84"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={selectedNode === 'base-a' ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="373" y="43" className="kinetic-node-label">FORK 01 // BASE-A (CONTROL)</text>
            <text x="373" y="67" className="kinetic-node-title">
              {`p99 ${formatDurationMs(baseP99)} • ${Math.round(baseRps)} RPS`}
            </text>
            <text x="373" y="88" className="kinetic-node-sub">
              {`${profile.baseline_ref.slice(0, 20)} • sealed`}
            </text>
          </g>

          {/* Base-B Fork (Honest dual-baseline control metrics — zero fabricated jitter) */}
          <g
            className={nodeClass('base-b', 2)}
            role="button"
            tabIndex={0}
            aria-label="Inspect Base-B noise floor node"
            aria-pressed={selectedNode === 'base-b'}
            onClick={() => setSelectedNode('base-b')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('base-b');
              }
            }}
          >
            <rect x="355" y="128" width="240" height="84" rx="12" className="kinetic-sonar" />
            <rect
              x="355"
              y="128"
              width="240"
              height="84"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={selectedNode === 'base-b' ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="373" y="151" className="kinetic-node-label">FORK 02 // BASE-B (CALIBRATION)</text>
            <text x="373" y="175" className="kinetic-node-title">
              {`p50 ${formatDurationMs(baseP50)} • p99 ${formatDurationMs(baseP99)}`}
            </text>
            <text x="373" y="196" className="kinetic-node-sub">
              {`Dual-baseline control • ${formatNumber(baseReqs)} reqs`}
            </text>
          </g>

          {/* Candidate Fork */}
          <g
            className={nodeClass('cand', 2)}
            role="button"
            tabIndex={0}
            aria-label="Inspect Candidate fork node"
            aria-pressed={selectedNode === 'cand'}
            onClick={() => setSelectedNode('cand')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('cand');
              }
            }}
          >
            <rect x="355" y="236" width="240" height="84" rx="12" className="kinetic-sonar" />
            <rect
              x="355"
              y="236"
              width="240"
              height="84"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={selectedNode === 'cand' ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="373" y="259" className="kinetic-node-accent-label">FORK 03 // CANDIDATE</text>
            <text x="373" y="283" className="kinetic-node-title">
              {`p99 ${formatDurationMs(candP99)} • ${Math.round(candRps)} RPS`}
            </text>
            <text x="373" y="304" className="kinetic-node-accent-label">
              {`Δ ${formatDeltaPct(profile.delta.p99_delta_pct)} • ${profile.candidate_ref.slice(0, 18)}`}
            </text>
          </g>

          {/* Tri-Fork Prover */}
          <g
            className={nodeClass('prover', 3)}
            role="button"
            tabIndex={0}
            aria-label="Inspect Tri-Fork Prover node"
            aria-pressed={selectedNode === 'prover'}
            onClick={() => setSelectedNode('prover')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('prover');
              }
            }}
          >
            <rect x="718" y="119" width="166" height="102" rx="12" className="kinetic-sonar" />
            <rect
              x="718"
              y="119"
              width="166"
              height="102"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={selectedNode === 'prover' ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="734" y="143" className="kinetic-node-label">TRI-FORK PROVER</text>
            <text x="734" y="167" className="kinetic-node-title">
              {`${formatNumber(totalReqs)} reqs`}
            </text>
            <text x="734" y="188" className="kinetic-node-sub">Egress: HTTP 599</text>
            <text x="734" y="206" className="kinetic-node-accent-label">
              {`${profile.delta.endpoints_regressed} regressed`}
            </text>
          </g>

          {/* DSSE Proof Gate (clean wrapping, never truncates "Blocked Regression") */}
          <g
            className={nodeClass('gate', 4, verdict.tone === 'ok')}
            role="button"
            tabIndex={0}
            aria-label="Inspect Ed25519 DSSE Gate node"
            aria-pressed={selectedNode === 'gate'}
            onClick={() => setSelectedNode('gate')}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setSelectedNode('gate');
              }
            }}
          >
            <rect x="936" y="102" width="182" height="136" rx="12" className="kinetic-sonar" />
            <rect
              x="936"
              y="102"
              width="182"
              height="136"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={
                selectedNode === 'gate'
                  ? '#64d2ff'
                  : stage >= 4 && verdict.tone === 'ok'
                    ? '#30d158'
                    : '#3f3f46'
              }
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="952" y="128" className="kinetic-node-ok-label">ED25519 DSSE GATE</text>
            {stage < 4 ? (
              <text x="952" y="158" className="kinetic-node-title">RUNNING...</text>
            ) : verdictLines.length === 1 ? (
              <text x="952" y="158" className="kinetic-node-title">{verdictLines[0]}</text>
            ) : (
              <text x="952" y="151" className="kinetic-node-title">
                <tspan x="952" dy="0">{verdictLines[0]}</tspan>
                <tspan x="952" dy="16">{verdictLines[1]}</tspan>
              </text>
            )}
            <text x="952" y="196" className="kinetic-node-sub">
              {profile.receipt_id ? profile.receipt_id.slice(0, 18) : 'in-toto v1'}
            </text>
            <text x="952" y="218" className="kinetic-node-accent-label">
              {profile.receipt_verified ? 'DSSE Verified' : 'Proof Ready'}
            </text>
          </g>
        </svg>
      </div>

      <div className="kinetic-inspector" data-testid="trifork-node-inspector">
        <div>
          <span className="kinetic-inspector-key">NODE:</span>
          <span>{activeInfo.title}</span>
          <span className="muted-text">{` — ${activeInfo.detail}`}</span>
        </div>
        <div className="meta-pills">
          <Badge label={activeInfo.stat} tone="info" />
          {renderNodeAction()}
        </div>
      </div>
    </div>
  );
}

interface LiveForkTopologyGraphProps {
  forks: ForkHandle[];
  selectedForkId?: string | null;
  onSelectFork?: (forkId: string) => void;
  onFocusForkTable?: (forkId: string) => void;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
}

export function LiveForkTopologyGraph({
  forks,
  selectedForkId,
  onSelectFork,
  onFocusForkTable,
  lineage,
  navigator,
}: LiveForkTopologyGraphProps) {
  const [internalSelectedId, setInternalSelectedId] = useState<string | null>(
    forks[0]?.fork_id ?? null
  );
  const [inspectingRoot, setInspectingRoot] = useState(false);
  const [pulseSeq, setPulseSeq] = useState<number>(1);

  const visibleForks = forks.slice(0, 5);
  const overflowCount = Math.max(0, forks.length - visibleForks.length);
  const resolvedId = selectedForkId ?? internalSelectedId;
  const selectedFork =
    forks.find((f) => f.fork_id === resolvedId) ?? visibleForks[0] ?? null;

  const handleSelect = (forkId: string) => {
    setInspectingRoot(false);
    setInternalSelectedId(forkId);
    onSelectFork?.(forkId);
  };

  if (visibleForks.length === 0) {
    return null;
  }

  const rowHeight = 76;
  const svgHeight = Math.max(200, visibleForks.length * rowHeight + 44);
  const rootY = Math.round(svgHeight / 2);
  const prNum = selectedFork ? extractPrNumberFromForkId(selectedFork.fork_id) : null;
  const inspectedFork = inspectingRoot ? (visibleForks[0] ?? null) : selectedFork;
  const forkLineage = lineage ?? buildForksGraphLineage(forks, inspectedFork);

  return (
    <div className="panel-card kinetic-graph-card" data-testid="live-fork-topology-graph">
      <div className="panel-card-header">
        <div>
          <span className="eyebrow-tag">1 · FORK · LIVE COW TOPOLOGY</span>
          <h3 className="panel-card-title">Active Copy-on-Write Fork Branches</h3>
          <p className="panel-card-subtitle">
            Sub-second snapshot fan-out with physical delta footprint and HTTP 599 egress isolation
          </p>
        </div>
        <div className="meta-pills">
          <Badge label={`${forks.length} active ${forks.length === 1 ? 'fork' : 'forks'}`} tone="info" />
          {overflowCount > 0 && (
            <Badge
              label={`+${overflowCount} more ${overflowCount === 1 ? 'fork' : 'forks'}`}
              tone="warn"
            />
          )}
          <button
            type="button"
            className="btn-accent"
            onClick={() => setPulseSeq((n) => n + 1)}
          >
            Replay Fork Pulse
          </button>
        </div>
      </div>

      <GraphContextStrip lineage={forkLineage} navigator={navigator} compact />

      <div className="kinetic-svg-stage">
        <svg
          key={pulseSeq}
          viewBox={`0 0 980 ${svgHeight}`}
          className="kinetic-svg"
          role="group"
          aria-label="Animated Copy-on-Write active system forks topology graph"
        >
          <defs>
            <pattern
              id={`lf-dot-grid-${pulseSeq}`}
              width="20"
              height="20"
              patternUnits="userSpaceOnUse"
            >
              <circle cx="10" cy="10" r="0.85" fill="rgba(161, 161, 170, 0.16)" />
            </pattern>
            {visibleForks.map((fork, idx) => {
              const targetY = 54 + idx * rowHeight;
              return (
                <path
                  key={`path-${fork.fork_id}`}
                  id={`lf-edge-${pulseSeq}-${idx}`}
                  d={`M 230 ${rootY} C 310 ${rootY}, 320 ${targetY}, 410 ${targetY}`}
                />
              );
            })}
          </defs>

          <rect x="0" y="0" width="980" height={svgHeight} fill={`url(#lf-dot-grid-${pulseSeq})`} />

          {visibleForks.map((fork, idx) => {
            const targetY = 54 + idx * rowHeight;
            const isSelected = selectedFork?.fork_id === fork.fork_id;
            const pathHref = `#lf-edge-${pulseSeq}-${idx}`;
            return (
              <g key={fork.fork_id}>
                <use
                  href={pathHref}
                  className={isSelected ? 'kinetic-edge-accent' : 'kinetic-edge-base'}
                />
                <use href={pathHref} className="kinetic-edge-beam kinetic-edge-beam-firing" />
                <circle
                  r={isSelected ? 4 : 3.2}
                  className={isSelected ? 'kinetic-packet' : 'kinetic-packet-muted'}
                >
                  <animateMotion
                    dur={`${(1.55 + idx * 0.2).toFixed(2)}s`}
                    repeatCount="indefinite"
                    begin={`${(idx * 0.18).toFixed(2)}s`}
                  >
                    <mpath href={pathHref} />
                  </animateMotion>
                </circle>

                <g
                  className={`kinetic-node kinetic-node-lit kinetic-node-ping ${!inspectingRoot && isSelected ? 'kinetic-node-selected' : ''}`}
                  role="button"
                  tabIndex={0}
                  aria-label={`Inspect fork ${fork.fork_id}`}
                  aria-pressed={!inspectingRoot && isSelected}
                  onClick={() => handleSelect(fork.fork_id)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      handleSelect(fork.fork_id);
                    }
                  }}
                >
                  <rect
                    x="410"
                    y={targetY - 30}
                    width="540"
                    height="60"
                    rx="12"
                    className="kinetic-sonar"
                  />
                  <rect
                    x="410"
                    y={targetY - 30}
                    width="540"
                    height="60"
                    rx="12"
                    fill="rgba(20, 22, 28, 0.92)"
                    stroke={!inspectingRoot && isSelected ? '#64d2ff' : fork.network_sealed ? '#30d158' : '#3f3f46'}
                    strokeWidth="1"
                    className="kinetic-node-rect"
                  />
                  <text x="428" y={targetY - 7} className="kinetic-node-title">
                    {`BRANCH // ${fork.fork_id}`}
                  </text>
                  <text x="428" y={targetY + 14} className="kinetic-node-sub">
                    {`${formatBackend(fork.backend_used)} • ${fork.duration_ms}ms clone • Δ ${formatBytes(fork.physical_delta_bytes)} / ${formatBytes(fork.logical_bytes)}`}
                  </text>
                  <text
                    x="932"
                    y={targetY + 4}
                    textAnchor="end"
                    className={fork.network_sealed ? 'kinetic-node-ok-label' : 'kinetic-node-accent-label'}
                  >
                    {fork.network_sealed ? 'SEALED 599' : 'UNSEALED'}
                  </text>
                </g>
              </g>
            );
          })}

          {/* Root Golden Snapshot Node */}
          <g
            className={`kinetic-node kinetic-node-lit kinetic-node-ping ${inspectingRoot ? 'kinetic-node-selected' : ''}`}
            role="button"
            tabIndex={0}
            aria-label="Inspect Golden Snapshot source volume"
            aria-pressed={inspectingRoot}
            onClick={() => setInspectingRoot(true)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' || e.key === ' ') {
                e.preventDefault();
                setInspectingRoot(true);
              }
            }}
          >
            <rect x="20" y={rootY - 48} width="210" height="96" rx="12" className="kinetic-sonar" />
            <rect
              x="20"
              y={rootY - 48}
              width="210"
              height="96"
              rx="12"
              fill="rgba(20, 22, 28, 0.92)"
              stroke={inspectingRoot ? '#64d2ff' : '#3f3f46'}
              strokeWidth="1"
              className="kinetic-node-rect"
            />
            <text x="38" y={rootY - 22} className="kinetic-node-accent-label">GOLDEN SNAPSHOT</text>
            <text x="38" y={rootY + 2} className="kinetic-node-title">Source Volume</text>
            <text x="38" y={rootY + 24} className="kinetic-node-sub">
              {visibleForks[0].source_dir.slice(0, 22)}
            </text>
          </g>
        </svg>
      </div>

      {overflowCount > 0 && (
        <div className="topology-overflow-note mono inline-callout-flex" data-testid="fork-topology-overflow">
          <span>
            {`Showing 5 of ${forks.length} active forks (+${overflowCount} more ${overflowCount === 1 ? 'fork' : 'forks'} listed in the table below).`}
          </span>
          {onFocusForkTable && forks[5] && (
            <button
              type="button"
              className="btn-ghost-sm"
              onClick={() => onFocusForkTable(forks[5].fork_id)}
            >
              Jump to Table ↓
            </button>
          )}
        </div>
      )}

      {inspectingRoot ? (
        <div className="kinetic-inspector" data-testid="live-fork-inspector">
          <div>
            <span className="kinetic-inspector-key">SOURCE:</span>
            <span className="muted-text">
              {`${visibleForks[0].source_dir} — Golden Copy-on-Write parent for ${forks.length} active ${forks.length === 1 ? 'fork' : 'forks'}`}
            </span>
          </div>
          <div className="meta-pills">
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => navigator.copyText(visibleForks[0].source_dir, 'Source Volume Path')}
              >
                Copy Source Path
              </button>
            )}
          </div>
        </div>
      ) : selectedFork && (
        <div className="kinetic-inspector" data-testid="live-fork-inspector">
          <div>
            <span className="kinetic-inspector-key">FORK:</span>
            <span className="muted-text">
              {`${selectedFork.fork_id} — ${selectedFork.fork_dir} • DB port ${selectedFork.db_port ?? 'n/a'} • Egress ${selectedFork.egress_stub_endpoint ?? 'sealed'}`}
            </span>
          </div>
          <div className="meta-pills">
            <Badge label={`${selectedFork.duration_ms}ms CoW`} tone="info" />
            {onFocusForkTable && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() => onFocusForkTable(selectedFork.fork_id)}
              >
                Inspect in Table ↓
              </button>
            )}
            {navigator && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.copyText(selectedFork.fork_dir, `Fork Path (${selectedFork.fork_id})`)
                }
              >
                Copy Path
              </button>
            )}
            {navigator && prNum !== null && (
              <button
                type="button"
                className="btn-ghost-sm"
                onClick={() =>
                  navigator.navigate({
                    tab: 'runs',
                    prNumber: prNum,
                    reason: `Fork ${selectedFork.fork_id} → PR #${prNum} Proof Runs`,
                  })
                }
              >
                {`PR #${prNum} Runs →`}
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
