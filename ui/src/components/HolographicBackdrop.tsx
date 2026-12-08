/**
 * Year-4033 Galaxy Warp-Field & JARVIS/Protoss Orbital Hologram Backdrop.
 * Composites the bespoke rendered deep-space Protoss monolith bridge art
 * (`/holo/galaxy-bridge.jpg`) with subtle counter-rotating JARVIS astrolabes.
 * 100% air-gapped local assets — zero external CDN, zero legacy blue.
 */
export function HolographicBackdrop() {
  return (
    <div className="holo-galaxy-backdrop" aria-hidden="true" data-testid="holo-galaxy-backdrop">
      <img
        src="/holo/galaxy-bridge.jpg"
        alt=""
        className="holo-galaxy-art"
        decoding="async"
      />
      <div className="holo-galaxy-vignette" />
      <div className="holo-nebula holo-nebula-gold" />
      <div className="holo-nebula holo-nebula-cyan" />
      <div className="holo-nebula holo-nebula-void" />
      <div className="holo-scanlines" />

      <svg
        className="holo-cosmos-svg"
        viewBox="0 0 1440 900"
        preserveAspectRatio="xMidYMid slice"
      >
        {/* Perspective Dotted Warp Star-Streams */}
        <g className="holo-warp-streams" opacity="0.28">
          <line x1="720" y1="450" x2="40" y2="40" className="holo-warp-ray holo-warp-ray-cyan" />
          <line x1="720" y1="450" x2="1400" y2="90" className="holo-warp-ray holo-warp-ray-gold" />
          <line x1="720" y1="450" x2="1390" y2="830" className="holo-warp-ray holo-warp-ray-cyan" />
          <line x1="720" y1="450" x2="80" y2="850" className="holo-warp-ray holo-warp-ray-gold" />
        </g>

        {/* Upper-Right JARVIS × Protoss Orbital Astrolabe */}
        <g transform="translate(1290, 145)" className="holo-astrolabe">
          <circle r="215" className="holo-orbit holo-orbit-outer" />
          <circle r="174" className="holo-orbit holo-orbit-dotted-cyan" />
          <circle r="134" className="holo-orbit holo-orbit-seg-gold" />
          <circle r="92" className="holo-orbit holo-orbit-inner" />
          <polygon
            points="0,-112 97,-56 97,56 0,112 -97,56 -97,-56"
            className="holo-astrolabe-hex"
          />
        </g>

        {/* Lower-Left Secondary Protoss Warp Ring */}
        <g transform="translate(135, 800)" className="holo-astrolabe-secondary">
          <circle r="165" className="holo-orbit holo-orbit-seg-gold" />
          <circle r="120" className="holo-orbit holo-orbit-dotted-cyan" />
          <circle r="76" className="holo-orbit holo-orbit-inner" />
        </g>
      </svg>
    </div>
  );
}
