import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatRps, formatUsd } from '../../formatters';
import type { FeatureComparisonProfile, TrafficTierRecommendation } from '../../types';
import {
  addProtossLighting,
  createKhalaConduit,
  createProtossHolotable,
  createProtossMaterialSet,
  createProtossPylon,
  isWebGLAvailable,
  prefersReducedMotion,
  PROTOSS_PALETTE,
  type Disposable,
  type ProtossPylonHandle,
} from './protossPrimitives';

interface ThreeSankeyFlowProps {
  profile: FeatureComparisonProfile;
  selectedTier?: TrafficTierRecommendation | null;
}

interface SankeyNodeSpec {
  id: string;
  label: string;
  valueLabel: string;
  col: 0 | 1 | 2;
  z: number;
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
 * Interactive 60fps Three.js StarCraft Protoss 3D Khala Conduit Sankey.
 * Renders sculpted Khalai-gold & obsidian-bronze Protoss Pylon Obelisks mounted
 * on a Spear-of-Adun circular holographic astrolabe table, linked by faceted
 * Khala psionic energy ribbons with gilded anchor collars and streaming packets.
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
      const norm = (v: number) => Math.max(0.85, Math.min(2.75, 0.75 + (v / Math.max(vercel, 1)) * 2.4));

      const n: SankeyNodeSpec[] = [
        {
          id: 'src-vercel',
          label: 'Vercel + Neon Eq.',
          valueLabel: formatUsd(vercel),
          col: 0,
          z: 0,
          height: 2.7,
          color: PROTOSS_PALETTE.gold,
        },
        {
          id: 'mid-aws',
          label: 'AWS Direct Total',
          valueLabel: formatUsd(total),
          col: 1,
          z: -1.55,
          height: norm(total),
          color: PROTOSS_PALETTE.cyan,
        },
        {
          id: 'mid-save',
          label: savings > 0 ? 'Khala Savings' : 'Parity Delta',
          valueLabel: formatUsd(savings),
          col: 1,
          z: 1.75,
          height: Math.max(0.95, norm(savings)),
          color: PROTOSS_PALETTE.goldBright,
        },
        {
          id: 'dst-comp',
          label: 'Compute',
          valueLabel: formatUsd(comp),
          col: 2,
          z: -2.25,
          height: norm(comp),
          color: PROTOSS_PALETTE.cyan,
        },
        {
          id: 'dst-db',
          label: 'Database',
          valueLabel: formatUsd(db),
          col: 2,
          z: 0,
          height: norm(db),
          color: PROTOSS_PALETTE.voidViolet,
        },
        {
          id: 'dst-ci',
          label: 'CI + Egress',
          valueLabel: formatUsd(ci),
          col: 2,
          z: 2.25,
          height: norm(ci),
          color: PROTOSS_PALETTE.solarAmber,
        },
      ];

      const l: SankeyLinkSpec[] = [
        { from: 'src-vercel', to: 'mid-aws', weight: total / Math.max(vercel, 1), color: PROTOSS_PALETTE.cyan },
        {
          from: 'src-vercel',
          to: 'mid-save',
          weight: Math.max(0.18, savings / Math.max(vercel, 1)),
          color: PROTOSS_PALETTE.gold,
        },
        { from: 'mid-aws', to: 'dst-comp', weight: comp / total, color: PROTOSS_PALETTE.cyan },
        { from: 'mid-aws', to: 'dst-db', weight: db / total, color: PROTOSS_PALETTE.voidViolet },
        { from: 'mid-aws', to: 'dst-ci', weight: ci / total, color: PROTOSS_PALETTE.solarAmber },
      ];

      return {
        nodes: n,
        links: l,
        headline: `${tier.tier_name} • ${formatUsd(total)}/mo AWS vs ${formatUsd(vercel)}/mo Vercel`,
      };
    }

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
        z: 0,
        height: 2.6,
        color: PROTOSS_PALETTE.gold,
      },
      {
        id: 'mid-base',
        label: 'Control Forks',
        valueLabel: formatRps(baseRps),
        col: 1,
        z: -1.65,
        height: 1.75,
        color: PROTOSS_PALETTE.solarAmber,
      },
      {
        id: 'mid-cand',
        label: 'Candidate Fork',
        valueLabel: formatRps(candRps),
        col: 1,
        z: 1.65,
        height: 2.25,
        color: PROTOSS_PALETTE.cyan,
      },
      {
        id: 'dst-pass',
        label: 'Verified Routes',
        valueLabel: `${okRoutes} ok`,
        col: 2,
        z: -2.2,
        height: 2.0,
        color: PROTOSS_PALETTE.psionicIce,
      },
      {
        id: 'dst-diff',
        label: 'Behavioral Diffs',
        valueLabel: `${profile.delta.endpoints_changed} chg`,
        col: 2,
        z: 0,
        height: 1.45,
        color: PROTOSS_PALETTE.cyan,
      },
      {
        id: 'dst-dsse',
        label: 'DSSE Seal',
        valueLabel: profile.receipt_verified ? 'VERIFIED' : 'READY',
        col: 2,
        z: 2.2,
        height: 1.85,
        color: PROTOSS_PALETTE.gold,
      },
    ];

    const l: SankeyLinkSpec[] = [
      { from: 'src-snap', to: 'mid-base', weight: 0.45, color: PROTOSS_PALETTE.solarAmber },
      { from: 'src-snap', to: 'mid-cand', weight: 0.78, color: PROTOSS_PALETTE.cyan },
      { from: 'mid-base', to: 'dst-pass', weight: 0.42, color: PROTOSS_PALETTE.solarAmber },
      { from: 'mid-cand', to: 'dst-pass', weight: 0.68, color: PROTOSS_PALETTE.psionicIce },
      {
        from: 'mid-cand',
        to: 'dst-diff',
        weight: Math.min(0.8, 0.25 + changedRoutes * 0.12),
        color: PROTOSS_PALETTE.cyan,
      },
      { from: 'mid-cand', to: 'dst-dsse', weight: 0.56, color: PROTOSS_PALETTE.gold },
    ];

    return {
      nodes: n,
      links: l,
      headline: `${profile.app_name} • ${formatRps(candRps)} sealed replay → DSSE gate`,
    };
  }, [mode, profile, tier]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !isWebGLAvailable()) {
      return;
    }

    const reducedMotion = prefersReducedMotion();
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
    const camera = new THREE.PerspectiveCamera(38, width / height, 0.1, 100);
    camera.position.set(0, 6.2, 11.4);
    camera.lookAt(0, 0.6, 0);

    addProtossLighting(scene);

    const sankeyGroup = new THREE.Group();
    scene.add(sankeyGroup);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);

    // Spear-of-Adun Circular Tactical Holotable Base (textured with Nano Banana star-map)
    const holotable = createProtossHolotable(6.2, materials, disposables);
    holotable.group.position.y = -0.35;
    sankeyGroup.add(holotable.group);

    // Sculpted 3D Protoss Pylon Monolith Nodes
    const colX = [-4.2, 0, 4.2];
    const anchorPosMap = new Map<string, THREE.Vector3>();
    const pylonHandles: ProtossPylonHandle[] = [];

    nodes.forEach((node) => {
      const pylon = createProtossPylon(
        {
          height: node.height,
          crystalColor: node.color,
          baseRadius: 0.44,
          finCount: 3,
          materials,
        },
        disposables
      );
      pylon.group.position.set(colX[node.col], -0.35, node.z);
      sankeyGroup.add(pylon.group);
      pylonHandles.push(pylon);

      // Anchor Khala conduits cleanly into each Pylon's floating crystal core
      anchorPosMap.set(
        node.id,
        new THREE.Vector3(colX[node.col], -0.35 + pylon.baseCrystalY, node.z)
      );
    });

    // Build Faceted Protoss Khala Energy Conduits + Streaming Psionic Packets
    const curves: Array<{ curve: THREE.CubicBezierCurve3; color: THREE.Color }> = [];
    links.forEach((link, idx) => {
      const p0 = anchorPosMap.get(link.from);
      const p3 = anchorPosMap.get(link.to);
      if (!p0 || !p3) return;

      const midX = (p0.x + p3.x) * 0.5;
      const liftY = Math.max(p0.y, p3.y) + 0.55 + (idx % 2) * 0.35;
      const curve = new THREE.CubicBezierCurve3(
        p0.clone(),
        new THREE.Vector3(midX, liftY, p0.z),
        new THREE.Vector3(midX, liftY, p3.z),
        p3.clone()
      );
      curves.push({ curve, color: new THREE.Color(link.color) });

      const radius = Math.max(0.055, Math.min(0.2, 0.06 + link.weight * 0.16));
      const conduit = createKhalaConduit(curve, radius, link.color, materials, disposables);
      sankeyGroup.add(conduit);
    });

    // Streaming Psionic Photon Packets along every Khala Conduit
    const perCurve = 26;
    const totalPts = Math.max(1, curves.length * perCurve);
    const ptPositions = new Float32Array(totalPts * 3);
    const ptColors = new Float32Array(totalPts * 3);
    const ptOffsets = new Float32Array(totalPts);

    curves.forEach((c, cIdx) => {
      for (let j = 0; j < perCurve; j++) {
        const idx = cIdx * perCurve + j;
        ptOffsets[idx] = j / perCurve;
        const bright = c.color.clone().lerp(new THREE.Color(0xffffff), 0.45);
        ptColors[idx * 3] = bright.r;
        ptColors[idx * 3 + 1] = bright.g;
        ptColors[idx * 3 + 2] = bright.b;
      }
    });

    const ptGeom = new THREE.BufferGeometry();
    ptGeom.setAttribute('position', new THREE.BufferAttribute(ptPositions, 3));
    ptGeom.setAttribute('color', new THREE.BufferAttribute(ptColors, 3));
    const ptMat = new THREE.PointsMaterial({
      size: 0.2,
      vertexColors: true,
      transparent: true,
      opacity: 0.96,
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
    let targetRotY = -0.22;
    let targetRotX = 0.08;

    const onDown = (e: PointerEvent) => {
      dragging = true;
      lastX = e.clientX;
      lastY = e.clientY;
    };
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      targetRotY += (e.clientX - lastX) * 0.008;
      targetRotX = Math.max(-0.4, Math.min(0.45, targetRotX + (e.clientY - lastY) * 0.005));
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
      const idleSway = dragging ? 0 : Math.sin(t * 0.42) * 0.14;
      sankeyGroup.rotation.y += (targetRotY + idleSway - sankeyGroup.rotation.y) * 0.06;
      sankeyGroup.rotation.x += (targetRotX - sankeyGroup.rotation.x) * 0.06;

      holotable.outerArcGroup.rotation.y = t * 0.12;
      holotable.innerArcGroup.rotation.y = -t * 0.22;

      pylonHandles.forEach((p, idx) => {
        p.crystal.rotation.y = t * 0.9 + idx * 0.8;
        p.crystal.position.y = p.baseCrystalY + Math.sin(t * 2.1 + idx) * 0.07;
      });

      const attr = ptGeom.getAttribute('position') as THREE.BufferAttribute;
      curves.forEach((c, cIdx) => {
        for (let j = 0; j < perCurve; j++) {
          const idx = cIdx * perCurve + j;
          const u = (ptOffsets[idx] + t * 0.3) % 1;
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
          <span className="eyebrow-tag">KHALA 3D PYLON SANKEY // DRAG TO ORBIT</span>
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
