import { ThreeGalaxyCanvas } from './three/ThreeGalaxyCanvas';

/**
 * Calm Deep-Obsidian StarCraft Protoss Backdrop.
 * Subtle Spear-of-Adun gilded bridge perimeter framing pure dark space (#050506)
 * so foreground Protoss crystal components and Khala graphs stand out cleanly
 * without competing background clutter.
 */
export function HolographicBackdrop() {
  return (
    <div className="holo-galaxy-backdrop" aria-hidden="true" data-testid="holo-galaxy-backdrop">
      <img
        src="/holo/protoss-bridge-bg.jpg"
        alt=""
        className="holo-galaxy-art"
        decoding="async"
      />
      <div className="holo-galaxy-vignette" />
      <ThreeGalaxyCanvas />
    </div>
  );
}
