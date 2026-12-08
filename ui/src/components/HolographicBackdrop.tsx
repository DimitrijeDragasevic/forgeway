import { ThreeGalaxyCanvas } from './three/ThreeGalaxyCanvas';

/**
 * Year-4033 Organic Cosmic Vortex + Real-Time 60fps Three.js 3D Galaxy Backdrop.
 * Combines bespoke flowing golden-cyan spiral aurora art (`/holo/cosmic-vortex.jpg`)
 * with live interactive 3D Three.js spiral starfield, orbiting warp rings, and
 * floating alien Protoss crystal monoliths with pointer parallax.
 */
export function HolographicBackdrop() {
  return (
    <div className="holo-galaxy-backdrop" aria-hidden="true" data-testid="holo-galaxy-backdrop">
      <img
        src="/holo/cosmic-vortex.jpg"
        alt=""
        className="holo-galaxy-art"
        decoding="async"
      />
      <div className="holo-galaxy-vignette" />
      <ThreeGalaxyCanvas />
      <div className="holo-nebula holo-nebula-gold" />
      <div className="holo-nebula holo-nebula-cyan" />
      <div className="holo-nebula holo-nebula-void" />
    </div>
  );
}
