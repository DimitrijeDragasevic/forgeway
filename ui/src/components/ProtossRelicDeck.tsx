import { createContext, useContext } from 'react';
import type { ConsoleDesignSkin } from '../types';
import {
  ThreeScreenRelicCanvas,
  type ProtossScreenArchetype,
} from './three/ThreeScreenRelicCanvas';

export const DesignSkinContext = createContext<ConsoleDesignSkin>('apple');

export function useDesignSkin(): ConsoleDesignSkin {
  return useContext(DesignSkinContext);
}

export interface ProtossRelicMetric {
  label: string;
  value: string;
  sub?: string;
  tone?: 'gold' | 'cyan' | 'crimson';
}

export interface ProtossRelicDeckProps {
  archetype: ProtossScreenArchetype;
  imageSrc: string;
  eyebrow: string;
  title: string;
  subtitle: string;
  metrics: ProtossRelicMetric[];
  alertMode?: boolean;
}

/**
 * Dual-Skin Stage Header:
 * - Default ('apple'): Condensed ~64px Apple Bento Stage Header with frosted-glass
 *   tabular stat pills, SF Pro Display typography, and zero decorative WebGL/JPEG clutter.
 * - Optional ('protoss'): Preserves the archived StarCraft Protoss Relic Sanctuary Deck
 *   with Three.js WebGL mechanism, Nano Banana 3D isometric model, and golden filigree.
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
  const skin = useDesignSkin();

  if (skin === 'apple') {
    return (
      <div
        className={`apple-stage-header ${alertMode ? 'apple-stage-header-alert' : ''}`}
        data-testid={`protoss-relic-deck-${archetype}`}
      >
        <div className="apple-stage-copy">
          <div className="apple-stage-eyebrow-row">
            <span
              className={`apple-stage-eyebrow mono ${
                alertMode ? 'apple-stage-eyebrow-alert' : ''
              }`}
            >
              {eyebrow}
            </span>
          </div>
          <h2 className="apple-stage-title">{title}</h2>
          <p className="apple-stage-subtitle">{subtitle}</p>
        </div>

        <div className="apple-stage-stats">
          {metrics.map((m, idx) => (
            <div
              key={idx}
              className={`apple-stat-pill apple-stat-pill-${m.tone ?? 'cyan'}`}
            >
              <span className="apple-stat-label">{m.label}</span>
              <strong className="apple-stat-value mono tabular">{m.value}</strong>
              {m.sub && <span className="apple-stat-sub mono tabular">{m.sub}</span>}
            </div>
          ))}
        </div>
      </div>
    );
  }

  return (
    <div
      className={`protoss-relic-deck ${alertMode ? 'protoss-relic-deck-alert' : ''}`}
      data-testid={`protoss-relic-deck-${archetype}`}
    >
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
        <polygon points="468,0 532,0 520,7 480,7" fill="currentColor" opacity="0.85" />
        <polygon points="480,173 520,173 532,180 468,180" fill="currentColor" opacity="0.55" />
      </svg>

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
