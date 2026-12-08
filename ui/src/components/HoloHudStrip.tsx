import { useState } from 'react';
import type { ConsoleNavigator } from '../navigation';
import type { ConsoleExtendedSnapshot, SseConnectionState } from '../types';

interface HoloHudStripProps {
  data: ConsoleExtendedSnapshot;
  sseState: SseConnectionState;
  navigator: ConsoleNavigator;
}

function clampPct(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.min(100, Math.round(value)));
}

interface ArcGaugeProps {
  label: string;
  valueText: string;
  sublabel: string;
  pct: number;
  tone: 'cyan' | 'gold' | 'crimson' | 'emerald';
  onClick?: () => void;
}

function HoloArcGauge({ label, valueText, sublabel, pct, tone, onClick }: ArcGaugeProps) {
  const radius = 27;
  const circumference = 2 * Math.PI * radius;
  const clamped = clampPct(pct);
  const dashOffset = circumference * (1 - clamped / 100);

  return (
    <button
      type="button"
      className={`holo-gauge-card holo-gauge-${tone}`}
      onClick={onClick}
      title={`Open ${label}`}
    >
      <svg viewBox="0 0 72 72" width="66" height="66" className="holo-gauge-svg" aria-hidden="true">
        <circle cx="36" cy="36" r="32" className="holo-gauge-ticks" />
        <circle cx="36" cy="36" r={radius} className="holo-gauge-track" />
        <circle
          cx="36"
          cy="36"
          r={radius}
          className="holo-gauge-arc"
          strokeDasharray={circumference}
          strokeDashoffset={dashOffset}
          transform="rotate(-90 36 36)"
        />
        <text x="36" y="39" textAnchor="middle" className="holo-gauge-val tabular">
          {valueText}
        </text>
      </svg>
      <div className="holo-gauge-meta">
        <span className="holo-gauge-label">{label}</span>
        <span className="holo-gauge-sub mono">{sublabel}</span>
      </div>
    </button>
  );
}

export function HoloHudStrip({ data, sseState, navigator }: HoloHudStripProps) {
  const [compact, setCompact] = useState(false);

  const firingAlarms = data.active_alarms.filter((a) => a.state === 'firing').length;
  const activeForks = data.snapshot.active_forks.length;
  const sealedForks = data.snapshot.active_forks.filter((f) => f.network_sealed).length;
  const profiles = data.feature_profiles ?? [];
  const latestProfile = profiles[0] ?? null;

  const verifiedReceipts = data.snapshot.recent_receipts.length;
  const verifiedProfiles = profiles.filter((p) => p.receipt_verified).length;
  const proofTotal = Math.max(verifiedReceipts, profiles.length, 1);
  const proofVerifiedCount = Math.max(verifiedReceipts, verifiedProfiles);
  const proofIntegrityPct =
    profiles.length === 0 && verifiedReceipts === 0
      ? 100
      : clampPct((proofVerifiedCount / proofTotal) * 100);

  const forkSealPct =
    activeForks === 0 ? 100 : clampPct((sealedForks / activeForks) * 100);

  const savingsValues = (latestProfile?.recommendations ?? [])
    .map((r) => r.aws_savings_vs_vercel_pct)
    .filter((v): v is number => typeof v === 'number' && Number.isFinite(v));
  const bestSavingsPct = savingsValues.length > 0 ? Math.max(...savingsValues) : null;
  const p99DeltaPct = latestProfile?.delta.p99_delta_pct ?? null;
  const efficiencyPct =
    bestSavingsPct !== null
      ? clampPct(Math.max(0, bestSavingsPct))
      : p99DeltaPct !== null
        ? clampPct(Math.max(0, -p99DeltaPct + 50))
        : 84;
  const efficiencyVal =
    bestSavingsPct !== null
      ? `${bestSavingsPct >= 0 ? '+' : ''}${Math.round(bestSavingsPct)}%`
      : p99DeltaPct !== null
        ? `${p99DeltaPct <= 0 ? '' : '+'}${Math.round(p99DeltaPct)}%`
        : 'READY';
  const efficiencySub =
    bestSavingsPct !== null
      ? 'AWS vs Vercel'
      : latestProfile
        ? `${latestProfile.app_name} p99`
        : 'Awaiting trace';

  const warpMs =
    latestProfile?.fork_latency_ms ??
    (activeForks > 0 ? data.snapshot.active_forks[0].duration_ms : null);

  const coreStateLabel =
    firingAlarms > 0
      ? `BREACH // ${firingAlarms} FIRING`
      : sseState === 'live'
        ? 'PHASE-LOCKED // LIVE'
        : 'WARP STANDBY // SYNC';

  return (
    <section
      className={`holo-hud-strip ${firingAlarms > 0 ? 'holo-hud-alert' : ''} ${
        compact ? 'holo-hud-compact' : ''
      }`}
      aria-label="Warpgrid 4033 Holographic Telemetry HUD"
      data-testid="holo-hud-strip"
    >
      <div className="holo-hud-scanbeam" aria-hidden="true" />

      {/* Left: Protoss Khaydarin Hologram Core */}
      <div className="holo-core-block">
        <div className="holo-reactor-wrap" aria-hidden="true">
          <svg viewBox="0 0 112 112" width="76" height="76" className="holo-reactor-svg">
            <defs>
              <radialGradient id="holo-core-glow" cx="50%" cy="50%" r="50%">
                <stop
                  offset="0%"
                  stopColor={firingAlarms > 0 ? '#ff3b5c' : '#7df9ff'}
                  stopOpacity="0.88"
                />
                <stop
                  offset="60%"
                  stopColor={firingAlarms > 0 ? '#ff3b5c' : '#00e5ff'}
                  stopOpacity="0.22"
                />
                <stop offset="100%" stopColor="#050506" stopOpacity="0" />
              </radialGradient>
            </defs>
            <circle cx="56" cy="56" r="52" fill="url(#holo-core-glow)" />
            <circle cx="56" cy="56" r="49" className="holo-ring holo-ring-outer" />
            <circle cx="56" cy="56" r="39" className="holo-ring holo-ring-mid" />
            <circle cx="56" cy="56" r="29" className="holo-ring holo-ring-inner" />
            <polygon
              points="56,14 92,35 92,77 56,98 20,77 20,35"
              className="holo-core-hex"
            />
            <polygon
              points="56,28 70,56 56,84 42,56"
              className={`holo-core-crystal ${firingAlarms > 0 ? 'holo-core-crystal-alert' : ''}`}
            />
            <polygon points="56,28 70,56 56,56" fill="#ffffff" opacity="0.48" />
          </svg>
        </div>

        <div className="holo-core-copy">
          <div className="holo-eyebrow-row">
            <span className="holo-era-chip mono">WARPGRID // 4033</span>
            <span
              className={`holo-state-chip mono ${
                firingAlarms > 0 ? 'holo-state-alert' : 'holo-state-ok'
              }`}
            >
              {coreStateLabel}
            </span>
          </div>
          <div className="holo-core-title">
            {latestProfile
              ? `${latestProfile.app_name} :: ${latestProfile.feature_name}`
              : `${data.snapshot.project_name} :: Split-Plane Proof Bridge`}
          </div>
          <div className="holo-core-meta mono">
            <span>{warpMs !== null ? `WARP-IN ${warpMs}ms CoW` : 'WARP MATRIX ARMED'}</span>
            <span aria-hidden="true">•</span>
            <span>{`${activeForks} ACTIVE FORKS`}</span>
            <span aria-hidden="true">•</span>
            <span>{`${profiles.length} PROFILES`}</span>
          </div>
        </div>
      </div>

      {/* Center: Live Moving Dotted-Line Holographic Telemetry Waveform */}
      {!compact && (
        <div className="holo-wave-block" aria-hidden="true">
          <div className="holo-wave-header mono">
            <span>PSIONIC TELEMETRY STREAM // DUAL-PLANE ORACLE</span>
            <span className="holo-wave-freq">
              {latestProfile
                ? `${Math.round(latestProfile.candidate_workload.throughput_rps)} RPS • p99 ${latestProfile.candidate_workload.p99_ms.toFixed(1)}ms`
                : 'SEALED EGRESS 599 • STANDBY'}
            </span>
          </div>
          <svg viewBox="0 0 420 74" className="holo-wave-svg" preserveAspectRatio="none">
            <defs>
              <path
                id="holo-wave-gold"
                d="M 0 44 C 42 44, 58 22, 102 26 C 146 30, 168 54, 212 42 C 256 30, 282 18, 326 30 C 370 42, 392 34, 420 34"
              />
              <path
                id="holo-wave-cyan"
                d="M 0 52 C 36 32, 68 56, 112 36 C 156 16, 184 44, 228 24 C 272 6, 304 46, 348 22 C 384 6, 404 28, 420 20"
              />
            </defs>

            {/* Horizontal Holographic Grid Rails */}
            <line x1="0" y1="18" x2="420" y2="18" className="holo-grid-rail" />
            <line x1="0" y1="37" x2="420" y2="37" className="holo-grid-rail" />
            <line x1="0" y1="56" x2="420" y2="56" className="holo-grid-rail" />

            {/* Moving Dotted Bezier Streams */}
            <use href="#holo-wave-gold" className="holo-wave-line-gold" />
            <use href="#holo-wave-cyan" className="holo-wave-line-cyan" />

            {/* Travelling Photon Packets */}
            <circle r="3.4" className="holo-photon-gold">
              <animateMotion dur="3.4s" repeatCount="indefinite" begin="0s">
                <mpath href="#holo-wave-gold" />
              </animateMotion>
            </circle>
            <circle r="3.8" className="holo-photon-cyan">
              <animateMotion dur="2.5s" repeatCount="indefinite" begin="0.2s">
                <mpath href="#holo-wave-cyan" />
              </animateMotion>
            </circle>
            <circle r="2.6" className="holo-photon-cyan">
              <animateMotion dur="2.5s" repeatCount="indefinite" begin="1.45s">
                <mpath href="#holo-wave-cyan" />
              </animateMotion>
            </circle>
          </svg>
        </div>
      )}

      {/* Right: 3 JARVIS Holographic Arc Gauges + Collapse Control */}
      <div className="holo-gauges-block">
        {!compact && (
          <>
            <HoloArcGauge
              label="Crystal Proof"
              valueText={`${proofIntegrityPct}%`}
              sublabel={`${proofVerifiedCount} DSSE`}
              pct={proofIntegrityPct}
              tone="cyan"
              onClick={() =>
                navigator.navigate({
                  tab: 'runs',
                  reason: 'Holo HUD -> Proof Runs & DSSE Receipts',
                })
              }
            />
            <HoloArcGauge
              label="Warp Matrix"
              valueText={`${activeForks}`}
              sublabel={`${sealedForks}/${activeForks} sealed`}
              pct={forkSealPct}
              tone={firingAlarms > 0 ? 'crimson' : 'gold'}
              onClick={() =>
                navigator.navigate({
                  tab: 'forks',
                  reason: 'Holo HUD -> Live CoW Fork Matrix',
                })
              }
            />
            <HoloArcGauge
              label="Efficiency"
              valueText={efficiencyVal}
              sublabel={efficiencySub}
              pct={efficiencyPct}
              tone="emerald"
              onClick={() =>
                navigator.navigate({
                  tab: 'profiles',
                  reason: 'Holo HUD -> Feature Lab & Cost Delta',
                })
              }
            />
          </>
        )}
        <button
          type="button"
          className="holo-collapse-btn mono"
          aria-label={compact ? 'Expand Holographic HUD' : 'Compact Holographic HUD'}
          onClick={() => setCompact((prev) => !prev)}
        >
          {compact ? 'EXPAND HUD' : 'COMPACT'}
        </button>
      </div>
    </section>
  );
}
