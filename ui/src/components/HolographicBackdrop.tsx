import { ThreeGalaxyCanvas } from './three/ThreeGalaxyCanvas';

/**
 * StarCraft Protoss (Khalai Golden Armada) Bridge Vista + Real-Time 60fps Three.js 3D Backdrop.
 * Combines Nano Banana Spear-of-Adun bridge architecture art (`/holo/protoss-bridge-bg.jpg`)
 * with live interactive 3D Three.js spiral starfield, gilded warp astrolabe rings, and
 * levitating sculpted Protoss Pylon Monoliths with pointer parallax.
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
      <div className="holo-nebula holo-nebula-gold" />
      <div className="holo-nebula holo-nebula-cyan" />
      <div className="holo-nebula holo-nebula-void" />
    </div>
  );
}
