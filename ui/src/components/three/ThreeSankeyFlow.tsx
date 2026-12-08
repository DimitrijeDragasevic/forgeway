import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatRps, formatUsd } from '../../formatters';
import type { FeatureComparisonProfile, TrafficTierRecommendation } from '../../types';

interface ThreeSankeyFlowProps {
  profile: FeatureComparisonProfile;
  selectedTier?: TrafficTierRecommendation | null;
}

interface SankeyNodeSpec {
  id: string;
  label: string;
  valueLabel: string;
  col: 0 | 1 | 2;
  y: number;
  height: number;
  color: number;
}

interface SankeyLinkSpec {
  from: string;
  to: string;
  weight: number;
  color: number;
}

/**
 * Interactive 60fps Three.js 3D Holographic Sankey Ribbon Flow Graph.
 * Renders 3D hexagonal crystal pillars connected by volumetric glowing Bezier
 * tubes with streaming pixelized photon packets. Drag horizontally/vertically
 * to orbit the 3D Sankey in real time.
 */
export function ThreeSankeyFlow({ profile, selectedTier }: ThreeSankeyFlowProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [mode, setMode] = useState<'cost' | 'traffic'>('cost');

  const tier = selectedTier ?? profile.recommendations[2] ?? profile.recommendations[0] ?? null;

  const { nodes, links, headline } = useMemo(() => {
    if (mode === 'cost' && tier) {
      const comp = Math.max(1, tier.monthly_compute_usd);
      const db = Math.max(1, tier.monthly_database_usd);
      const ci = Math.max(0.5, tier.monthly_ci_usd + tier.monthly_storage_egress_usd);
      const total = comp + db + ci;
      const vercel = Math.max(total, tier.vercel_equivalent_monthly_usd ?? total);
      const savings = Math.max(0, vercel - total);
      const norm = (v: number) => Math.max(0.45, Math.min(2.6, (v / Math.max(vercel, 1)) * 4.2));

      const n: SankeyNodeSpec[] = [
        {
          id: 'src-vercel',
          label: 'Vercel + Neon Eq.',
          valueLabel: formatUsd(vercel),
          col: 0,
          y: 0.2,
          height: 2.8,
          color: 0xf5c518,
        },
        {
          id: 'mid-aws',
          label: 'AWS Direct Total',
          valueLabel: formatUsd(total),
          col: 1,
          y: 0.9,
          height: norm(total),
          color: 0x00e5ff,
        },
        {
          id: 'mid-save',
          label: savings > 0 ? 'Net Savings' : 'Parity Delta',
          valueLabel: formatUsd(savings),
          col: 1,
          y: -1.45,
          height: Math.max(0.5, norm(savings)),
          color: 0x34d399,
        },
        {
          id: 'dst-comp',
          label: 'Compute',
          valueLabel: formatUsd(comp),
          col: 2,
          y: 1.75,
          height: norm(comp),
          color: 0x00e5ff,
        },
        {
          id: 'dst-db',
          label: 'Database',
          valueLabel: formatUsd(db),
          col: 2,
          y: 0.2,
          height: norm(db),
          color: 0xa855f7,
        },
        {
          id: 'dst-ci',
          label: 'CI + Egress',
          valueLabel: formatUsd(ci),
          col: 2,
          y: -1.35,
          height: norm(ci),
          color: 0xf5c518,
        },
      ];

      const l: SankeyLinkSpec[] = [
        { from: 'src-vercel', to: 'mid-aws', weight: total / Math.max(vercel, 1), color: 0x00e5ff },
        { from: 'src-vercel', to: 'mid-save', weight: Math.max(0.15, savings / Math.max(vercel, 1)), color: 0x34d399 },
        { from: 'mid-aws', to: 'dst-comp', weight: comp / total, color: 0x00e5ff },
        { from: 'mid-aws', to: 'dst-db', weight: db / total, color: 0xa855f7 },
        { from: 'mid-aws', to: 'dst-ci', weight: ci / total, color: 0xf5c518 },
      ];

      return {
        nodes: n,
        links: l,
        headline: `${tier.tier_name} • ${formatUsd(total)}/mo AWS vs ${formatUsd(vercel)}/mo Vercel`,
      };
    }

    // Traffic & Fork Proof Flow Mode
    const baseRps = Math.max(1, profile.baseline_workload.throughput_rps);
    const candRps = Math.max(1, profile.candidate_workload.throughput_rps);
    const endpoints = profile.candidate_workload.endpoints ?? [];
    const okRoutes = Math.max(1, endpoints.length - profile.delta.endpoints_regressed);
    const changedRoutes = Math.max(0.4, profile.delta.endpoints_changed + profile.delta.endpoints_added);

    const n: SankeyNodeSpec[] = [
      {
        id: 'src-snap',
        label: 'Golden Snapshot',
        valueLabel: `${profile.fork_latency_ms ?? 11}ms CoW`,
        col: 0,
        y: 0.1,
        height: 2.6,
        color: 0xf5c518,
      },
      {
        id: 'mid-base',
        label: 'Control Forks',
        valueLabel: formatRps(baseRps),
        col: 1,
        y: 1.2,
        height: 1.45,
        color: 0xf5c518,
      },
      {
        id: 'mid-cand',
        label: 'Candidate Fork',
        valueLabel: formatRps(candRps),
        col: 1,
        y: -1.1,
        height: 1.85,
        color: 0x00e5ff,
      },
      {
        id: 'dst-pass',
        label: 'Verified Routes',
        valueLabel: `${okRoutes} ok`,
        col: 2,
        y: 1.35,
        height: 1.65,
        color: 0x34d399,
      },
      {
        id: 'dst-diff',
        label: 'Behavioral Diffs',
        valueLabel: `${profile.delta.endpoints_changed} chg`,
        col: 2,
        y: -0.25,
        height: 1.05,
        color: 0x00e5ff,
      },
      {
        id: 'dst-dsse',
        label: 'DSSE Seal',
        valueLabel: profile.receipt_verified ? 'VERIFIED' : 'READY',
        col: 2,
        y: -1.7,
        height: 1.1,
        color: 0xa855f7,
      },
    ];

    const l: SankeyLinkSpec[] = [
      { from: 'src-snap', to: 'mid-base', weight: 0.45, color: 0xf5c518 },
      { from: 'src-snap', to: 'mid-cand', weight: 0.72, color: 0x00e5ff },
      { from: 'mid-base', to: 'dst-pass', weight: 0.42, color: 0xf5c518 },
      { from: 'mid-cand', to: 'dst-pass', weight: 0.65, color: 0x34d399 },
      { from: 'mid-cand', to: 'dst-diff', weight: Math.min(0.8, 0.25 + changedRoutes * 0.12), color: 0x00e5ff },
      { from: 'mid-cand', to: 'dst-dsse', weight: 0.5, color: 0xa855f7 },
    ];

    return {
      nodes: n,
      links: l,
      headline: `${profile.app_name} • ${formatRps(candRps)} sealed replay -> DSSE gate`,
    };
  }, [mode, profile, tier]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || typeof window === 'undefined' || typeof WebGLRenderingContext === 'undefined') {
      return;
    }

    const reducedMotion =
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(prefers-reduced-motion: reduce)').matches;

    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({ alpha: true, antialias: true });
    } catch {
      return;
    }

    const width = Math.max(host.clientWidth, 640);
    const height = Math.max(host.clientHeight, 280);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-sankey-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(40, width / height, 0.1, 100);
    camera.position.set(0, 1.4, 11.4);

    const ambient = new THREE.AmbientLight(0xffffff, 0.8);
    const keyLight = new THREE.PointLight(0x00e5ff, 3.6, 30);
    keyLight.position.set(5, 6, 8);
    const rimLight = new THREE.PointLight(0xf5c518, 3.2, 30);
    rimLight.position.set(-6, -3, 7);
    scene.add(ambient, keyLight, rimLight);

    const sankeyGroup = new THREE.Group();
    scene.add(sankeyGroup);

    // Subtle holographic floor grid underneath the 3D Sankey
    const grid = new THREE.GridHelper(16, 20, 0x00e5ff, 0x1b2638);
    grid.position.set(0, -3.1, 0);
    const gridMat = grid.material as THREE.Material;
    gridMat.transparent = true;
    gridMat.opacity = 0.24;
    sankeyGroup.add(grid);

    const colX = [-4.6, 0, 4.6];
    const nodePosMap = new Map<string, THREE.Vector3>();
    const disposables: Array<{ dispose: () => void }> = [];

    nodes.forEach((node) => {
      const pos = new THREE.Vector3(colX[node.col], node.y, (node.col - 1) * 0.45);
      nodePosMap.set(node.id, pos);

      const geom = new THREE.CylinderGeometry(0.34, 0.34, node.height, 6);
      const mat = new THREE.MeshStandardMaterial({
        color: node.color,
        emissive: node.color,
        emissiveIntensity: 0.42,
        metalness: 0.55,
        roughness: 0.2,
        transparent: true,
        opacity: 0.88,
      });
      const pillar = new THREE.Mesh(geom, mat);
      pillar.position.copy(pos);

      const wireGeom = new THREE.CylinderGeometry(0.41, 0.41, node.height + 0.08, 6);
      const wireMat = new THREE.MeshBasicMaterial({
        color: node.color,
        wireframe: true,
        transparent: true,
        opacity: 0.35,
      });
      const wire = new THREE.Mesh(wireGeom, wireMat);
      wire.position.copy(pos);

      sankeyGroup.add(pillar, wire);
      disposables.push(geom, mat, wireGeom, wireMat);
    });

    // Build 3D Volumetric Curved Sankey Tubes + Pixel Particle Streams
    const curves: Array<{ curve: THREE.CubicBezierCurve3; color: THREE.Color }> = [];
    links.forEach((link, idx) => {
      const p0 = nodePosMap.get(link.from);
      const p3 = nodePosMap.get(link.to);
      if (!p0 || !p3) return;

      const midX = (p0.x + p3.x) * 0.5;
      const arcZ = (idx % 2 === 0 ? 1 : -1) * 0.85;
      const curve = new THREE.CubicBezierCurve3(
        p0.clone(),
        new THREE.Vector3(midX, p0.y, arcZ),
        new THREE.Vector3(midX, p3.y, arcZ),
        p3.clone()
      );
      curves.push({ curve, color: new THREE.Color(link.color) });

      const radius = Math.max(0.06, Math.min(0.28, 0.08 + link.weight * 0.22));
      const tubeGeom = new THREE.TubeGeometry(curve, 36, radius, 12, false);
      const tubeMat = new THREE.MeshStandardMaterial({
        color: link.color,
        emissive: link.color,
        emissiveIntensity: 0.35,
        transparent: true,
        opacity: 0.36,
        metalness: 0.2,
        roughness: 0.15,
      });
      const tube = new THREE.Mesh(tubeGeom, tubeMat);
      sankeyGroup.add(tube);
      disposables.push(tubeGeom, tubeMat);
    });

    // Streaming Pixelized Photon Voxels along every 3D Sankey Ribbon
    const perCurve = 38;
    const totalPts = Math.max(1, curves.length * perCurve);
    const ptPositions = new Float32Array(totalPts * 3);
    const ptColors = new Float32Array(totalPts * 3);
    const ptOffsets = new Float32Array(totalPts);

    curves.forEach((c, cIdx) => {
      for (let j = 0; j < perCurve; j++) {
        const idx = cIdx * perCurve + j;
        ptOffsets[idx] = j / perCurve;
        const bright = c.color.clone().lerp(new THREE.Color(0xffffff), 0.35);
        ptColors[idx * 3] = bright.r;
        ptColors[idx * 3 + 1] = bright.g;
        ptColors[idx * 3 + 2] = bright.b;
      }
    });

    const ptGeom = new THREE.BufferGeometry();
    ptGeom.setAttribute('position', new THREE.BufferAttribute(ptPositions, 3));
    ptGeom.setAttribute('color', new THREE.BufferAttribute(ptColors, 3));
    const ptMat = new THREE.PointsMaterial({
      size: 0.18,
      vertexColors: true,
      transparent: true,
      opacity: 0.95,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const ptCloud = new THREE.Points(ptGeom, ptMat);
    sankeyGroup.add(ptCloud);
    disposables.push(ptGeom, ptMat);

    // Interactive Drag-to-Orbit in 3D
    let dragging = false;
    let lastX = 0;
    let lastY = 0;
    let targetRotY = -0.18;
    let targetRotX = 0.14;

    const onDown = (e: PointerEvent) => {
      dragging = true;
      lastX = e.clientX;
      lastY = e.clientY;
    };
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      targetRotY += (e.clientX - lastX) * 0.008;
      targetRotX = Math.max(-0.55, Math.min(0.65, targetRotX + (e.clientY - lastY) * 0.006));
      lastX = e.clientX;
      lastY = e.clientY;
    };
    const onUp = () => {
      dragging = false;
    };

    host.addEventListener('pointerdown', onDown);
    window.addEventListener('pointermove', onMove, { passive: true });
    window.addEventListener('pointerup', onUp);

    const onResize = () => {
      const w = Math.max(host.clientWidth, 360);
      const h = Math.max(host.clientHeight, 260);
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
    };
    window.addEventListener('resize', onResize);

    let rafId = 0;
    const start = performance.now();
    const tmp = new THREE.Vector3();
    const tick = (now: number) => {
      const t = (now - start) * 0.001;
      const idleSway = dragging ? 0 : Math.sin(t * 0.45) * 0.12;
      sankeyGroup.rotation.y += (targetRotY + idleSway - sankeyGroup.rotation.y) * 0.06;
      sankeyGroup.rotation.x += (targetRotX - sankeyGroup.rotation.x) * 0.06;

      const attr = ptGeom.getAttribute('position') as THREE.BufferAttribute;
      curves.forEach((c, cIdx) => {
        for (let j = 0; j < perCurve; j++) {
          const idx = cIdx * perCurve + j;
          const u = (ptOffsets[idx] + t * 0.28) % 1;
          c.curve.getPoint(u, tmp);
          attr.setXYZ(idx, tmp.x, tmp.y, tmp.z);
        }
      });
      attr.needsUpdate = true;

      renderer.render(scene, camera);
      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(tick);
      }
    };
    rafId = window.requestAnimationFrame(tick);

    return () => {
      window.cancelAnimationFrame(rafId);
      host.removeEventListener('pointerdown', onDown);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('resize', onResize);
      disposables.forEach((d) => d.dispose());
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, [nodes, links]);

  return (
    <div className="holo-3d-card" data-testid="three-sankey-flow">
      <div className="holo-3d-card-header">
        <div>
          <span className="eyebrow-tag">3D VOLUMETRIC SANKEY // DRAG TO ORBIT</span>
          <h4 className="panel-card-title">{headline}</h4>
        </div>
        <div className="holo-depth-dial" role="group" aria-label="3D Sankey Mode">
          <button
            type="button"
            className={`holo-depth-dial-btn mono ${mode === 'cost' ? 'holo-depth-dial-btn-active' : ''}`}
            onClick={() => setMode('cost')}
          >
            Cost Flow $
          </button>
          <button
            type="button"
            className={`holo-depth-dial-btn mono ${mode === 'traffic' ? 'holo-depth-dial-btn-active' : ''}`}
            onClick={() => setMode('traffic')}
          >
            Fork Traffic
          </button>
        </div>
      </div>

      <div ref={hostRef} className="three-sankey-stage" />

      <div className="holo-3d-legend">
        {nodes.map((node) => (
          <div key={node.id} className="holo-3d-pill mono">
            <span
              className="holo-3d-dot"
              style={{ backgroundColor: `#${node.color.toString(16).padStart(6, '0')}` }}
            />
            <span>{node.label}</span>
            <strong className="tabular">{node.valueLabel}</strong>
          </div>
        ))}
      </div>
    </div>
  );
}
