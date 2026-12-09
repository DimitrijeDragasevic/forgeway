import {
  ThreeScreenRelicCanvas,
  type ProtossScreenArchetype,
} from './three/ThreeScreenRelicCanvas';

export interface ProtossRelicMetric {
  label: string;
  value: string;
  sub?: string;
  tone?: 'gold' | 'cyan' | 'crimson';
}

interface ProtossRelicDeckProps {
  archetype: ProtossScreenArchetype;
  imageSrc: string;
  eyebrow: string;
  title: string;
  subtitle: string;
  metrics: ProtossRelicMetric[];
  alertMode?: boolean;
}

/**
 * Non-Rectangular Sculpted StarCraft Protoss Command Sanctuary Deck.
 * Pairs a hexagonal gilded crystal socket (fusing each screen's high-resolution
 * Nano Banana 3D isometric model with its interactive Three.js 3D WebGL mechanism),
 * precision SVG Khalai corner filigree, and centered octagonal Khaydarin stat cells.
 */
export function ProtossRelicDeck({
  archetype,
  imageSrc,
  eyebrow,
  title,
  subtitle,
  metrics,
  alertMode = false,
}: ProtossRelicDeckProps) {
  return (
    <div
      className={`protoss-relic-deck ${alertMode ? 'protoss-relic-deck-alert' : ''}`}
      data-testid={`protoss-relic-deck-${archetype}`}
    >
      {/* Precision SVG Khalai Golden Filigree Bezel & Glowing Khaydarin Corner Rivets */}
      <svg
        viewBox="0 0 1000 180"
        preserveAspectRatio="none"
        className="protoss-filigree-svg"
        aria-hidden="true"
      >
        <polyline
          points="2,44 2,18 18,2 84,2"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
        />
        <polyline
          points="916,2 982,2 998,18 998,44"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
        />
        <polyline
          points="2,136 2,162 18,178 84,178"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
        />
        <polyline
          points="916,178 982,178 998,162 998,136"
          fill="none"
          stroke="currentColor"
          strokeWidth="2.2"
        />
        {/* Centered Top & Bottom Golden Keystone Chevrons */}
        <polygon points="468,0 532,0 520,7 480,7" fill="currentColor" opacity="0.85" />
        <polygon points="480,173 520,173 532,180 468,180" fill="currentColor" opacity="0.55" />
      </svg>

      {/* Left: Hexagonal Gilded Protoss Relic Socket (High-Res Nano Banana Model + Live 3D WebGL) */}
      <div className="protoss-relic-socket">
        <div className="protoss-relic-hex-frame">
          <img
            src={imageSrc}
            alt=""
            aria-hidden="true"
            className="protoss-relic-model-img"
            decoding="async"
          />
          <ThreeScreenRelicCanvas archetype={archetype} alertMode={alertMode} />
        </div>
      </div>

      {/* Center: Balanced Command Designation & Khala Dotted Filament */}
      <div className="protoss-relic-copy">
        <span className="protoss-relic-eyebrow mono">{eyebrow}</span>
        <h2 className="protoss-relic-title">{title}</h2>
        <p className="protoss-relic-subtitle">{subtitle}</p>
        <div className="protoss-khala-divider" aria-hidden="true">
          <span className="protoss-khala-diamond" />
          <span className="protoss-khala-dotted-track" />
          <span className="protoss-khala-diamond" />
        </div>
      </div>

      {/* Right: Non-Rectangular Octagonal Khaydarin Telemetry Crystal Cells */}
      <div className="protoss-relic-stats">
        {metrics.map((m, idx) => (
          <div
            key={idx}
            className={`protoss-crystal-cell protoss-crystal-cell-${m.tone ?? 'cyan'}`}
          >
            <span className="protoss-crystal-label mono">{m.label}</span>
            <strong className="protoss-crystal-value mono tabular">{m.value}</strong>
            {m.sub && <span className="protoss-crystal-sub mono">{m.sub}</span>}
          </div>
        ))}
      </div>
    </div>
  );
}
