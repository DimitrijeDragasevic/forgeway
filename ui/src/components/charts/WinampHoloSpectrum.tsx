import { useEffect, useRef } from 'react';

interface WinampHoloSpectrumProps {
  rps?: number;
  p99Ms?: number;
  alertMode?: boolean;
  label?: string;
}

/**
 * Live 32-Band Pixelized Holographic Winamp / MilkDrop Spectrum Analyzer.
 * Renders stacked crisp glowing LED pixel blocks with gravity-falling peak-hold
 * caps on a pixelated HTML5 canvas (with graceful no-op fallback in JSDOM).
 */
export function WinampHoloSpectrum({
  rps = 940,
  p99Ms = 28,
  alertMode = false,
  label = 'PSIONIC SPECTRUM // LIVE TELEMETRY',
}: WinampHoloSpectrumProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (
      !canvas ||
      typeof window === 'undefined' ||
      /jsdom/i.test(window.navigator?.userAgent ?? '')
    ) {
      return;
    }
    let ctx: CanvasRenderingContext2D | null = null;
    try {
      ctx = canvas.getContext('2d');
    } catch {
      return;
    }
    if (!ctx) return;

    const reducedMotion =
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;

    const bands = 32;
    const rows = 10;
    const peaks = new Float32Array(bands).fill(2);
    const levels = new Float32Array(bands).fill(1);
    const energyScale = Math.min(1.0, Math.max(0.35, Math.log10(Math.max(10, rps)) / 4.2));
    const jitterFreq = Math.min(2.6, Math.max(0.7, p99Ms / 30));

    let rafId = 0;
    const start = performance.now();

    const draw = (now: number) => {
      if (!ctx) return;
      const t = (now - start) * 0.001;
      const w = canvas.width;
      const h = canvas.height;
      ctx.clearRect(0, 0, w, h);

      const gapX = 3;
      const gapY = 2;
      const cellW = Math.floor((w - gapX * (bands - 1)) / bands);
      const cellH = Math.floor((h - gapY * (rows - 1)) / rows);

      for (let b = 0; b < bands; b++) {
        const normPos = b / (bands - 1);
        const envelope = Math.sin(normPos * Math.PI) * 0.65 + 0.35;
        const wave1 = Math.sin(t * 3.8 * jitterFreq + b * 0.42) * 0.5 + 0.5;
        const wave2 = Math.cos(t * 2.1 - b * 0.27) * 0.5 + 0.5;
        const wave3 = Math.sin(t * 6.2 + b * 0.91) * 0.5 + 0.5;
        const target =
          (wave1 * 0.45 + wave2 * 0.35 + wave3 * 0.2) * envelope * energyScale * (rows - 0.5) +
          1.1;

        levels[b] = levels[b] * 0.72 + target * 0.28;
        if (levels[b] > peaks[b]) {
          peaks[b] = levels[b];
        } else {
          peaks[b] = Math.max(levels[b], peaks[b] - 0.065);
        }

        const activeRows = Math.min(rows, Math.max(1, Math.round(levels[b])));
        const peakRow = Math.min(rows - 1, Math.max(0, Math.floor(peaks[b])));
        const x = b * (cellW + gapX);

        for (let r = 0; r < rows; r++) {
          const y = h - (r + 1) * cellH - r * gapY;
          const ratio = r / (rows - 1);

          if (r < activeRows) {
            if (alertMode) {
              ctx.fillStyle = ratio > 0.65 ? '#ff3b5c' : ratio > 0.35 ? '#f5c518' : '#a855f7';
            } else if (ratio > 0.78) {
              ctx.fillStyle = '#fde047';
            } else if (ratio > 0.48) {
              ctx.fillStyle = '#f5c518';
            } else if (ratio > 0.18) {
              ctx.fillStyle = '#00e5ff';
            } else {
              ctx.fillStyle = '#34d399';
            }
            ctx.fillRect(x, y, cellW, cellH);
          } else {
            ctx.fillStyle = 'rgba(0, 229, 255, 0.065)';
            ctx.fillRect(x, y, cellW, cellH);
          }
        }

        // Floating Winamp Peak-Hold Pixel Cap
        const peakY = h - (peakRow + 1) * cellH - peakRow * gapY;
        ctx.fillStyle = alertMode ? '#ff3b5c' : '#7df9ff';
        ctx.fillRect(x, peakY, cellW, Math.max(2, cellH - 1));
      }

      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(draw);
      }
    };

    rafId = window.requestAnimationFrame(draw);
    return () => window.cancelAnimationFrame(rafId);
  }, [rps, p99Ms, alertMode]);

  return (
    <div className="winamp-spectrum-shell" data-testid="winamp-holo-spectrum">
      <div className="holo-wave-header mono">
        <span>{label}</span>
        <span className="holo-wave-freq">{`${Math.round(rps)} RPS • p99 ${p99Ms.toFixed(1)}ms`}</span>
      </div>
      <canvas
        ref={canvasRef}
        width={384}
        height={64}
        className="winamp-spectrum-canvas"
        aria-hidden="true"
      />
    </div>
  );
}

/**
 * Helper for SVG charts: renders a crisp Winamp-style stack of glowing pixelized
 * LED segments + floating peak-hold cap instead of a generic flat rectangle bar.
 */
export function WinampPixelBar({
  x,
  y,
  width,
  height,
  palette,
  title,
}: {
  x: number;
  y: number;
  width: number;
  height: number;
  palette: 'baseline' | 'candidate' | 'warn' | 'regressed';
  title: string;
}) {
  const segH = 4.5;
  const segGap = 2.2;
  const step = segH + segGap;
  const bottomY = y + height;
  const count = Math.max(1, Math.floor((height + segGap) / step));

  const segmentColor = (ratio: number): string => {
    if (palette === 'regressed') {
      return ratio > 0.6 ? '#ff3b5c' : ratio > 0.3 ? '#fb7185' : '#f5c518';
    }
    if (palette === 'warn') {
      return ratio > 0.65 ? '#fde047' : '#f5c518';
    }
    if (palette === 'baseline') {
      return ratio > 0.72 ? '#fde047' : ratio > 0.35 ? '#f5c518' : '#b4830b';
    }
    // candidate (psionic cyan -> emerald -> gold tip)
    return ratio > 0.82 ? '#fde047' : ratio > 0.45 ? '#00e5ff' : '#34d399';
  };

  const capColor =
    palette === 'regressed'
      ? '#ff3b5c'
      : palette === 'baseline' || palette === 'warn'
        ? '#fde047'
        : '#7df9ff';

  return (
    <g className="winamp-svg-bar-group">
      <title>{title}</title>
      {Array.from({ length: count }).map((_, idx) => {
        const segY = bottomY - (idx + 1) * segH - idx * segGap;
        const ratio = count <= 1 ? 1 : idx / (count - 1);
        return (
          <rect
            key={idx}
            x={x}
            y={segY}
            width={width}
            height={segH}
            rx={1}
            fill={segmentColor(ratio)}
            opacity={0.74 + ratio * 0.26}
          />
        );
      })}
      {/* Floating Winamp Peak-Hold LED Cap */}
      <rect
        x={x}
        y={Math.max(4, y - 4)}
        width={width}
        height={2.6}
        rx={0.8}
        fill={capColor}
        className="winamp-peak-cap"
      />
    </g>
  );
}
