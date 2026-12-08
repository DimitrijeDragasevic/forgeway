/**
 * Year-4033 Galaxy Warp-Field & JARVIS/Protoss Orbital Hologram Backdrop.
 * 100% air-gapped inline SVG + CSS — zero external assets, zero legacy blue.
 */
const STAR_NODES: Array<{ x: number; y: number; r: number; tone: 'gold' | 'cyan' | 'white'; delay: string }> = [
  { x: 68, y: 84, r: 1.4, tone: 'cyan', delay: '0s' },
  { x: 185, y: 42, r: 1.1, tone: 'gold', delay: '0.8s' },
  { x: 312, y: 126, r: 1.7, tone: 'white', delay: '1.4s' },
  { x: 448, y: 66, r: 1.2, tone: 'cyan', delay: '2.1s' },
  { x: 590, y: 148, r: 1.5, tone: 'gold', delay: '0.4s' },
  { x: 742, y: 52, r: 1.8, tone: 'cyan', delay: '1.9s' },
  { x: 896, y: 118, r: 1.2, tone: 'white', delay: '2.6s' },
  { x: 1064, y: 74, r: 1.6, tone: 'gold', delay: '0.9s' },
  { x: 1230, y: 142, r: 1.3, tone: 'cyan', delay: '1.7s' },
  { x: 1378, y: 58, r: 1.5, tone: 'white', delay: '2.3s' },
  { x: 124, y: 294, r: 1.3, tone: 'gold', delay: '1.2s' },
  { x: 278, y: 372, r: 1.6, tone: 'cyan', delay: '0.3s' },
  { x: 512, y: 310, r: 1.1, tone: 'white', delay: '2.0s' },
  { x: 690, y: 416, r: 1.5, tone: 'cyan', delay: '0.7s' },
  { x: 848, y: 344, r: 1.4, tone: 'gold', delay: '1.6s' },
  { x: 1036, y: 398, r: 1.7, tone: 'cyan', delay: '2.4s' },
  { x: 1184, y: 312, r: 1.2, tone: 'gold', delay: '0.5s' },
  { x: 1344, y: 422, r: 1.5, tone: 'white', delay: '1.1s' },
  { x: 96, y: 612, r: 1.5, tone: 'cyan', delay: '0.6s' },
  { x: 242, y: 734, r: 1.2, tone: 'gold', delay: '1.8s' },
  { x: 426, y: 648, r: 1.6, tone: 'white', delay: '2.5s' },
  { x: 628, y: 786, r: 1.3, tone: 'cyan', delay: '1.0s' },
  { x: 814, y: 672, r: 1.7, tone: 'gold', delay: '0.2s' },
  { x: 978, y: 758, r: 1.2, tone: 'cyan', delay: '2.2s' },
  { x: 1148, y: 632, r: 1.5, tone: 'white', delay: '1.3s' },
  { x: 1326, y: 744, r: 1.8, tone: 'gold', delay: '0.4s' },
];

export function HolographicBackdrop() {
  return (
    <div className="holo-galaxy-backdrop" aria-hidden="true" data-testid="holo-galaxy-backdrop">
      <div className="holo-nebula holo-nebula-gold" />
      <div className="holo-nebula holo-nebula-cyan" />
      <div className="holo-nebula holo-nebula-void" />
      <div className="holo-hex-grid" />
      <div className="holo-scanlines" />

      <svg
        className="holo-cosmos-svg"
        viewBox="0 0 1440 900"
        preserveAspectRatio="xMidYMid slice"
      >
        <defs>
          <radialGradient id="holo-star-cyan" cx="50%" cy="50%" r="50%">
            <stop offset="0%" stopColor="#7df9ff" stopOpacity="1" />
            <stop offset="100%" stopColor="#00e5ff" stopOpacity="0" />
          </radialGradient>
          <radialGradient id="holo-star-gold" cx="50%" cy="50%" r="50%">
            <stop offset="0%" stopColor="#fde047" stopOpacity="1" />
            <stop offset="100%" stopColor="#f5c518" stopOpacity="0" />
          </radialGradient>
        </defs>

        {/* Perspective Warp Star-Streams */}
        <g className="holo-warp-streams" opacity="0.32">
          <line x1="720" y1="450" x2="40" y2="40" className="holo-warp-ray holo-warp-ray-cyan" />
          <line x1="720" y1="450" x2="1400" y2="90" className="holo-warp-ray holo-warp-ray-gold" />
          <line x1="720" y1="450" x2="1390" y2="830" className="holo-warp-ray holo-warp-ray-cyan" />
          <line x1="720" y1="450" x2="80" y2="850" className="holo-warp-ray holo-warp-ray-gold" />
          <line x1="720" y1="450" x2="720" y2="0" className="holo-warp-ray holo-warp-ray-void" />
          <line x1="720" y1="450" x2="1440" y2="450" className="holo-warp-ray holo-warp-ray-void" />
        </g>

        {/* Twinkling Deep-Space Starfield */}
        <g>
          {STAR_NODES.map((star, idx) => (
            <circle
              key={idx}
              cx={star.x}
              cy={star.y}
              r={star.r}
              className={`holo-star holo-star-${star.tone}`}
              style={{ animationDelay: star.delay }}
            />
          ))}
        </g>

        {/* Upper-Right JARVIS × Protoss Orbital Astrolabe */}
        <g transform="translate(1285, 145)" className="holo-astrolabe">
          <circle r="210" className="holo-orbit holo-orbit-outer" />
          <circle r="172" className="holo-orbit holo-orbit-dotted-cyan" />
          <circle r="134" className="holo-orbit holo-orbit-seg-gold" />
          <circle r="92" className="holo-orbit holo-orbit-inner" />
          <polygon
            points="0,-112 97,-56 97,56 0,112 -97,56 -97,-56"
            className="holo-astrolabe-hex"
          />
          <line x1="-225" y1="0" x2="-185" y2="0" className="holo-crosshair" />
          <line x1="185" y1="0" x2="225" y2="0" className="holo-crosshair" />
          <line x1="0" y1="-225" x2="0" y2="-185" className="holo-crosshair" />
          <line x1="0" y1="185" x2="0" y2="225" className="holo-crosshair" />
        </g>

        {/* Lower-Left Secondary Protoss Warp Ring */}
        <g transform="translate(135, 795)" className="holo-astrolabe-secondary">
          <circle r="165" className="holo-orbit holo-orbit-seg-gold" />
          <circle r="120" className="holo-orbit holo-orbit-dotted-cyan" />
          <circle r="76" className="holo-orbit holo-orbit-inner" />
          <polygon
            points="0,-64 55,0 0,64 -55,0"
            className="holo-astrolabe-diamond"
          />
        </g>
      </svg>
    </div>
  );
}
