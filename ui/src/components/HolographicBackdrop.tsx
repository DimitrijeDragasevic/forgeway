import { ThreeGalaxyCanvas } from './three/ThreeGalaxyCanvas';

/**
 * Apple Optical Silk-Caustic Studio Backdrop.
 * Frames pure Space Black / Alabaster surfaces with a whisper-quiet custom GLSL
 * liquid-glass caustic sheen (4–7% peak alpha) and zero background image clutter.
 */
export function HolographicBackdrop() {
  return (
    <div className="holo-galaxy-backdrop" aria-hidden="true" data-testid="holo-galaxy-backdrop">
      <div className="holo-galaxy-vignette" />
      <ThreeGalaxyCanvas />
    </div>
  );
}
