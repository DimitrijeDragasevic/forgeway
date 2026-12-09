import { useEffect, useRef } from 'react';

interface WinampHoloSpectrumProps {
  rps?: number;
  p99Ms?: number;
  alertMode?: boolean;
  label?: string;
}

/**
 * Live 60fps Protoss Khala Force Dotted-Line Telemetry Conduit.
 * Replaces music-player equalizer bars with a precision dotted trajectory spline
 * and braided Khala psionic energy currents surging continuously through glowing
 * Khaydarin crystal nodes. Safely no-ops in headless/JSDOM test runs.
 */
export function WinampHoloSpectrum({
  rps = 940,
  p99Ms = 28,
  alertMode = false,
  label = 'KHALA FORCE CONDUIT // DUAL-PLANE TELEMETRY',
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

    const ampScale = Math.min(1.0, Math.max(0.38, Math.log10(Math.max(12, rps)) / 4.0));
    const tempo = Math.min(2.2, Math.max(0.75, 26 / Math.max(8, p99Ms)));
    const primaryColor = alertMode ? '#ff3b5c' : '#00e5ff';
    const brightColor = alertMode ? '#ffd1dc' : '#a5f9ff';
    const goldColor = '#f5c518';

    let rafId = 0;
    const start = performance.now();

    const sampleY = (normX: number, t: number, offsetPhase: number, scale: number, h: number) => {
      const mid = h * 0.52;
      const env = Math.sin(normX * Math.PI) * 0.72 + 0.28;
      const w1 = Math.sin(normX * 8.5 - t * 2.4 * tempo + offsetPhase);
      const w2 = Math.cos(normX * 15.0 - t * 3.6 * tempo - offsetPhase * 0.7) * 0.45;
      const w3 = Math.sin(normX * 4.2 + t * 1.1) * 0.3;
      return mid - (w1 + w2 + w3) * 0.52 * env * scale * (h * 0.36);
    };

    const draw = (now: number) => {
      if (!ctx) return;
      const t = (now - start) * 0.001;
      const w = canvas.width;
      const h = canvas.height;
      ctx.clearRect(0, 0, w, h);

      // 1. Subtle horizontal dotted Protoss calibration rails
      ctx.save();
      ctx.strokeStyle = 'rgba(245, 197, 24, 0.14)';
      ctx.lineWidth = 1;
      ctx.setLineDash([2, 7]);
      for (const frac of [0.22, 0.52, 0.82]) {
        const gy = Math.round(h * frac) + 0.5;
        ctx.beginPath();
        ctx.moveTo(8, gy);
        ctx.lineTo(w - 8, gy);
        ctx.stroke();
      }
      ctx.restore();

      const steps = 64;
      const padX = 10;
      const usableW = w - padX * 2;

      // 2. Secondary Khalai Gold Dotted Baseline Reference Trajectory
      ctx.save();
      ctx.strokeStyle = 'rgba(245, 197, 24, 0.58)';
      ctx.lineWidth = 1.4;
      ctx.setLineDash([2.5, 6]);
      ctx.lineDashOffset = -t * 22;
      ctx.beginPath();
      for (let i = 0; i <= steps; i++) {
        const u = i / steps;
        const x = padX + u * usableW;
        const y = sampleY(u, t * 0.65, 1.9, ampScale * 0.72, h);
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();
      ctx.restore();

      // Precompute primary Khala curve coordinates
      const ptsX = new Float32Array(steps + 1);
      const ptsY = new Float32Array(steps + 1);
      for (let i = 0; i <= steps; i++) {
        const u = i / steps;
        ptsX[i] = padX + u * usableW;
        ptsY[i] = sampleY(u, t, 0, ampScale, h);
      }

      // 3. Volumetric Outer Khala Psionic Force Glow Sheath
      ctx.save();
      ctx.strokeStyle = alertMode ? 'rgba(255, 59, 92, 0.28)' : 'rgba(0, 229, 255, 0.28)';
      ctx.shadowColor = primaryColor;
      ctx.shadowBlur = 14;
      ctx.lineWidth = 6.5;
      ctx.lineCap = 'round';
      ctx.beginPath();
      for (let i = 0; i <= steps; i++) {
        if (i === 0) ctx.moveTo(ptsX[i], ptsY[i]);
        else ctx.lineTo(ptsX[i], ptsY[i]);
      }
      ctx.stroke();
      ctx.restore();

      // 4. Braided Golden Khala Harmonic Tendril weaving around the primary stream
      ctx.save();
      ctx.strokeStyle = 'rgba(253, 224, 71, 0.52)';
      ctx.lineWidth = 1.25;
      ctx.beginPath();
      for (let i = 0; i <= steps; i++) {
        const u = i / steps;
        const braidOffset = Math.sin(u * 22 - t * 6.2) * 3.6;
        const x = ptsX[i];
        const y = ptsY[i] + braidOffset;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();
      ctx.restore();

      // 5. Crisp Dotted Telemetry Spine
      ctx.save();
      ctx.strokeStyle = primaryColor;
      ctx.lineWidth = 2.1;
      ctx.setLineDash([2.5, 5.5]);
      ctx.lineDashOffset = -t * 38;
      ctx.beginPath();
      for (let i = 0; i <= steps; i++) {
        if (i === 0) ctx.moveTo(ptsX[i], ptsY[i]);
        else ctx.lineTo(ptsX[i], ptsY[i]);
      }
      ctx.stroke();
      ctx.restore();

      // 6. Living Khala Force Surge Pulses traveling through the dotted curve
      const pulse1 = (t * 0.52) % 1;
      const pulse2 = (t * 0.52 + 0.5) % 1;
      for (const pCenter of [pulse1, pulse2]) {
        const startIdx = Math.max(0, Math.floor((pCenter - 0.14) * steps));
        const endIdx = Math.min(steps, Math.ceil((pCenter + 0.04) * steps));
        if (endIdx > startIdx) {
          const grad = ctx.createLinearGradient(
            ptsX[startIdx],
            ptsY[startIdx],
            ptsX[endIdx],
            ptsY[endIdx]
          );
          grad.addColorStop(0, 'rgba(0, 229, 255, 0)');
          grad.addColorStop(0.65, primaryColor);
          grad.addColorStop(1, brightColor);
          ctx.save();
          ctx.strokeStyle = grad;
          ctx.shadowColor = brightColor;
          ctx.shadowBlur = 12;
          ctx.lineWidth = 3.2;
          ctx.lineCap = 'round';
          ctx.beginPath();
          for (let i = startIdx; i <= endIdx; i++) {
            if (i === startIdx) ctx.moveTo(ptsX[i], ptsY[i]);
            else ctx.lineTo(ptsX[i], ptsY[i]);
          }
          ctx.stroke();
          ctx.restore();
        }
      }

      // 7. Faceted Khaydarin Diamond Nodes along the dotted graph
      for (let i = 4; i <= steps - 4; i += 6) {
        const u = i / steps;
        const distToPulse = Math.min(
          Math.abs(u - pulse1),
          Math.abs(u - pulse2),
          Math.abs(u + 1 - pulse1),
          Math.abs(u + 1 - pulse2)
        );
        const energized = distToPulse < 0.09;
        const r = energized ? 3.8 : 2.3;
        const cx = ptsX[i];
        const cy = ptsY[i];

        ctx.save();
        ctx.fillStyle = energized ? '#ffffff' : i % 12 === 4 ? goldColor : brightColor;
        if (energized) {
          ctx.shadowColor = primaryColor;
          ctx.shadowBlur = 10;
        }
        ctx.beginPath();
        ctx.moveTo(cx, cy - r);
        ctx.lineTo(cx + r, cy);
        ctx.lineTo(cx, cy + r);
        ctx.lineTo(cx - r, cy);
        ctx.closePath();
        ctx.fill();
        ctx.restore();
      }

      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(draw);
      }
    };

    rafId = window.requestAnimationFrame(draw);
    return () => window.cancelAnimationFrame(rafId);
  }, [rps, p99Ms, alertMode]);

  return (
    <div className="khala-force-shell" data-testid="winamp-holo-spectrum">
      <div className="holo-wave-header mono">
        <span className="truncate-text">{label}</span>
        <span className="holo-wave-freq tabular">{`${Math.round(rps)} RPS • p99 ${p99Ms.toFixed(1)}ms`}</span>
      </div>
      <canvas
        ref={canvasRef}
        width={440}
        height={64}
        className="khala-force-canvas"
        aria-hidden="true"
      />
    </div>
  );
}
