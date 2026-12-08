import type { ConsoleNavigator } from '../navigation';
import type { ConsoleExtendedSnapshot, SseConnectionState } from '../types';
import { WinampHoloSpectrum } from './charts/WinampHoloSpectrum';
import type { ConsoleDepthLevel } from './HoloDepthPod';
import { ThreeNexusCore } from './three/ThreeNexusCore';

interface HoloHudStripProps {
  data: ConsoleExtendedSnapshot;
  sseState: SseConnectionState;
  navigator: ConsoleNavigator;
  depthLevel: ConsoleDepthLevel;
  onChangeDepth: (next: ConsoleDepthLevel) => void;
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
  const radius = 26;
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
      <svg viewBox="0 0 70 70" width="60" height="60" className="holo-gauge-svg" aria-hidden="true">
        <circle cx="35" cy="35" r="31" className="holo-gauge-ticks" />
        <circle cx="35" cy="35" r={radius} className="holo-gauge-track" />
        <circle
          cx="35"
          cy="35"
          r={radius}
          className="holo-gauge-arc"
          strokeDasharray={circumference}
          strokeDashoffset={dashOffset}
          transform="rotate(-90 35 35)"
        />
        <text x="35" y="38" textAnchor="middle" className="holo-gauge-val tabular">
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

const DEPTH_MODES: Array<{ level: ConsoleDepthLevel; label: string; hint: string }> = [
  { level: 1, label: 'L1 · Bridge', hint: 'Concise executive signal — expand pods on demand' },
  { level: 2, label: 'L2 · Analysis', hint: 'Expand cost studio & endpoint behavioral diffs' },
  { level: 3, label: 'L3 · Forensics', hint: 'Expand full hardware, edge, and ledger telemetry' },
];

export function HoloHudStrip({
  data,
  sseState,
  navigator,
  depthLevel,
  onChangeDepth,
}: HoloHudStripProps) {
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
        : 86;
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
        : 'WARP STANDBY';

  return (
    <section
      className={`holo-hud-strip ${firingAlarms > 0 ? 'holo-hud-alert' : ''}`}
      aria-label="Warpgrid 4033 Holographic Command Bridge"
      data-testid="holo-hud-strip"
    >
      <div className="holo-hud-scanbeam" aria-hidden="true" />

      {/* Left: Interactive 3D Three.js Protoss Khaydarin Crystal Nexus Core */}
      <div className="holo-core-block">
        <div className="holo-nexus-stage" aria-hidden="true">
          <ThreeNexusCore alertMode={firingAlarms > 0} />
          <svg viewBox="0 0 120 120" className="holo-nexus-reticle">
            <circle cx="60" cy="60" r="57" className="holo-ring holo-ring-outer" />
            <circle cx="60" cy="60" r="49" className="holo-ring holo-ring-mid" />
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
            <span>{`${activeForks} FORKS`}</span>
            <span aria-hidden="true">•</span>
            <span>{`${profiles.length} PROFILES`}</span>
          </div>
        </div>
      </div>

      {/* Center: Live 32-Band Pixelized Winamp Holographic Spectrum + Progressive Depth Dial */}
      <div className="holo-center-column">
        <WinampHoloSpectrum
          rps={latestProfile?.candidate_workload.throughput_rps ?? 940}
          p99Ms={latestProfile?.candidate_workload.p99_ms ?? 28}
          alertMode={firingAlarms > 0}
          label="WINAMP PSIONIC SPECTRUM // DUAL-PLANE ORACLE"
        />

        {/* Programmatic Progressive Disclosure Depth Dial */}
        <div
          className="holo-depth-dial"
          role="group"
          aria-label="Telemetry Depth Level"
          data-testid="holo-depth-dial"
        >
          <span className="holo-depth-dial-label mono">DEPTH</span>
          {DEPTH_MODES.map((mode) => (
            <button
              key={mode.level}
              type="button"
              title={mode.hint}
              aria-pressed={depthLevel === mode.level}
              className={`holo-depth-dial-btn mono ${
                depthLevel === mode.level ? 'holo-depth-dial-btn-active' : ''
              }`}
              onClick={() => onChangeDepth(mode.level)}
            >
              {mode.label}
            </button>
          ))}
        </div>
      </div>

      {/* Right: 3 Compact JARVIS Arc Gauges */}
      <div className="holo-gauges-block">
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
          onClick={() => {
            onChangeDepth(2);
            navigator.navigate({
              tab: 'profiles',
              focusSection: 'cost',
              reason: 'Holo HUD -> Expand Cost Matrix (L2)',
            });
          }}
        />
      </div>
    </section>
  );
}
