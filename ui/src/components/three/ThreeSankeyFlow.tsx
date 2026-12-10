import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatRps, formatUsd } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import { buildProfileGraphLineage, type GraphLineageContext } from '../../prLineage';
import type { FeatureComparisonProfile, TrafficTierRecommendation } from '../../types';
import { GraphContextStrip } from '../GraphContextStrip';
import {
  APPLE_OPTICAL_PALETTE,
  createAppleMaterialSet,
  createApplePedestalNode,
  createAppleStudioLighting,
  createOpticalWaveguide,
  createStudioCalibrationPlaten,
  isWebGLAvailable,
  prefersStaticMotion,
  type ApplePedestalHandle,
  type Disposable,
} from './appleOpticalPrimitives';

interface ThreeSankeyFlowProps {
  profile: FeatureComparisonProfile;
  selectedTier?: TrafficTierRecommendation | null;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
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
 * 3D Empirical Traffic & Cloud Cost Ribbon Studio.
 *
 * Renders anodized machined-titanium squircle pedestals with floating clearcoat
 * optical-glass metric caps atop a hairline calibration platen, connected by
 * smooth fiber-optic waveguides with coherent photon pulses and drag-to-orbit inertia.
 */
export function ThreeSankeyFlow({
  profile,
  selectedTier,
  lineage,
  navigator,
}: ThreeSankeyFlowProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [mode, setMode] = useState<'cost' | 'traffic'>('cost');

  const tier = selectedTier ?? profile.recommendations[2] ?? profile.recommendations[0] ?? null;
  const effectiveLineage = useMemo(
    () => lineage ?? buildProfileGraphLineage(profile, { selectedTier: tier }),
    [lineage, profile, tier]
  );

  const { nodes, links, headline } = useMemo(() => {
    if (mode === 'cost' && tier) {
      const comp = Math.max(1, tier.monthly_compute_usd);
      const db = Math.max(1, tier.monthly_database_usd);
      const ci = Math.max(0.5, tier.monthly_ci_usd + tier.monthly_storage_egress_usd);
      const total = comp + db + ci;
      const vercel = Math.max(total, tier.vercel_equivalent_monthly_usd ?? total);
      const savings = Math.max(0, vercel - total);
      const norm = (v: number) =>
        Math.max(0.85, Math.min(2.65, 0.75 + (v / Math.max(vercel, 1)) * 2.3));

      const n: SankeyNodeSpec[] = [
        {
          id: 'src-vercel',
          label: 'Vercel + Neon Eq.',
          valueLabel: formatUsd(vercel),
          col: 0,
          z: 0,
          height: 2.55,
          color: APPLE_OPTICAL_PALETTE.brushedSilver,
        },
        {
          id: 'mid-aws',
          label: 'AWS Direct Total',
          valueLabel: formatUsd(total),
          col: 1,
          z: -1.55,
          height: norm(total),
          color: APPLE_OPTICAL_PALETTE.opticalCyan,
        },
        {
          id: 'mid-save',
          label: 'Net AWS Savings',
          valueLabel: formatUsd(savings),
          col: 1,
          z: 1.75,
          height: Math.max(0.95, norm(savings)),
          color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
        },
        {
          id: 'dst-comp',
          label: 'Compute',
          valueLabel: formatUsd(comp),
          col: 2,
          z: -2.25,
          height: norm(comp),
          color: APPLE_OPTICAL_PALETTE.opticalCyan,
        },
        {
          id: 'dst-db',
          label: 'Database',
          valueLabel: formatUsd(db),
          col: 2,
          z: 0,
          height: norm(db),
          color: APPLE_OPTICAL_PALETTE.indigo,
        },
        {
          id: 'dst-ci',
          label: 'CI + Egress',
          valueLabel: formatUsd(ci),
          col: 2,
          z: 2.25,
          height: norm(ci),
          color: APPLE_OPTICAL_PALETTE.systemAmber,
        },
      ];

      const l: SankeyLinkSpec[] = [
        {
          from: 'src-vercel',
          to: 'mid-aws',
          weight: total / Math.max(vercel, 1),
          color: APPLE_OPTICAL_PALETTE.opticalCyan,
        },
        {
          from: 'src-vercel',
          to: 'mid-save',
          weight: Math.max(0.18, savings / Math.max(vercel, 1)),
          color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
        },
        {
          from: 'mid-aws',
          to: 'dst-comp',
          weight: comp / total,
          color: APPLE_OPTICAL_PALETTE.opticalCyan,
        },
        {
          from: 'mid-aws',
          to: 'dst-db',
          weight: db / total,
          color: APPLE_OPTICAL_PALETTE.indigo,
        },
        {
          from: 'mid-aws',
          to: 'dst-ci',
          weight: ci / total,
          color: APPLE_OPTICAL_PALETTE.systemAmber,
        },
      ];

      return {
        nodes: n,
        links: l,
        headline: `${tier.tier_name} · ${formatUsd(total)}/mo AWS vs ${formatUsd(vercel)}/mo Vercel`,
      };
    }

    const baseRps = Math.max(1, profile.baseline_workload.throughput_rps);
    const candRps = Math.max(1, profile.candidate_workload.throughput_rps);
    const endpoints = profile.candidate_workload.endpoints ?? [];
    const okRoutes = Math.max(1, endpoints.length - profile.delta.endpoints_regressed);
    const changedRoutes = Math.max(
      0.4,
      profile.delta.endpoints_changed + profile.delta.endpoints_added
    );

    const n: SankeyNodeSpec[] = [
      {
        id: 'src-snap',
        label: 'CoW Snapshot',
        valueLabel: `${profile.fork_latency_ms ?? 11}ms CoW`,
        col: 0,
        z: 0,
        height: 2.45,
        color: APPLE_OPTICAL_PALETTE.frostedWhite,
      },
      {
        id: 'mid-base',
        label: 'Control Twins (A/B)',
        valueLabel: formatRps(baseRps),
        col: 1,
        z: -1.65,
        height: 1.7,
        color: APPLE_OPTICAL_PALETTE.brushedSilver,
      },
      {
        id: 'mid-cand',
        label: 'Candidate Twin',
        valueLabel: formatRps(candRps),
        col: 1,
        z: 1.65,
        height: 2.2,
        color: APPLE_OPTICAL_PALETTE.opticalCyan,
      },
      {
        id: 'dst-pass',
        label: 'Verified Routes',
        valueLabel: `${okRoutes} ok`,
        col: 2,
        z: -2.2,
        height: 1.95,
        color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
      {
        id: 'dst-diff',
        label: 'Behavioral Diffs',
        valueLabel: `${profile.delta.endpoints_changed} chg`,
        col: 2,
        z: 0,
        height: 1.45,
        color: APPLE_OPTICAL_PALETTE.systemAmber,
      },
      {
        id: 'dst-dsse',
        label: 'DSSE Receipt',
        valueLabel: profile.receipt_verified ? 'VERIFIED' : 'READY',
        col: 2,
        z: 2.2,
        height: 1.85,
        color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
    ];

    const l: SankeyLinkSpec[] = [
      {
        from: 'src-snap',
        to: 'mid-base',
        weight: 0.45,
        color: APPLE_OPTICAL_PALETTE.brushedSilver,
      },
      {
        from: 'src-snap',
        to: 'mid-cand',
        weight: 0.78,
        color: APPLE_OPTICAL_PALETTE.opticalCyan,
      },
      {
        from: 'mid-base',
        to: 'dst-pass',
        weight: 0.42,
        color: APPLE_OPTICAL_PALETTE.brushedSilver,
      },
      {
        from: 'mid-cand',
        to: 'dst-pass',
        weight: 0.68,
        color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
      {
        from: 'mid-cand',
        to: 'dst-diff',
        weight: Math.min(0.8, 0.25 + changedRoutes * 0.12),
        color: APPLE_OPTICAL_PALETTE.systemAmber,
      },
      {
        from: 'mid-cand',
        to: 'dst-dsse',
        weight: 0.56,
        color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
    ];

    return {
      nodes: n,
      links: l,
      headline: `${profile.app_name} · ${formatRps(candRps)} sealed replay → DSSE receipt`,
    };
  }, [mode, profile, tier]);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !isWebGLAvailable()) {
      return;
    }

    const staticMotion = prefersStaticMotion();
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
    const camera = new THREE.PerspectiveCamera(37, width / height, 0.1, 100);
    camera.position.set(0, 6.1, 11.5);
    camera.lookAt(0, 0.55, 0);

    createAppleStudioLighting(scene);

    const sankeyGroup = new THREE.Group();
    scene.add(sankeyGroup);

    const disposables: Disposable[] = [];
    const materials = createAppleMaterialSet(disposables);

    // Minimalist Frosted-Glass Apple Studio Calibration Platen
    const platen = createStudioCalibrationPlaten(6.15, disposables, materials);
    platen.group.position.y = -0.35;
    sankeyGroup.add(platen.group);

    // Machined-Titanium Squircle Pedestal Nodes
    const colX = [-4.2, 0, 4.2];
    const anchorPosMap = new Map<string, THREE.Vector3>();
    const pedestalHandles: ApplePedestalHandle[] = [];

    nodes.forEach((node) => {
      const pedestal = createApplePedestalNode(
        {
          height: node.height,
          accentColor: node.color,
          baseRadius: 0.44,
          materials,
        },
        disposables
      );
      pedestal.group.position.set(colX[node.col], -0.35, node.z);
      sankeyGroup.add(pedestal.group);
      pedestalHandles.push(pedestal);

      anchorPosMap.set(
        node.id,
        new THREE.Vector3(colX[node.col], -0.35 + pedestal.anchorY, node.z)
      );
    });

    // Smooth Optical Waveguides Connecting Pedestal Lenses
    const curves: Array<{ curve: THREE.CubicBezierCurve3; color: THREE.Color }> = [];
    links.forEach((link, idx) => {
      const p0 = anchorPosMap.get(link.from);
      const p3 = anchorPosMap.get(link.to);
      if (!p0 || !p3) return;

      const midX = (p0.x + p3.x) * 0.5;
      const liftY = Math.max(p0.y, p3.y) + 0.48 + (idx % 2) * 0.28;
      const curve = new THREE.CubicBezierCurve3(
        p0.clone(),
        new THREE.Vector3(midX, liftY, p0.z),
        new THREE.Vector3(midX, liftY, p3.z),
        p3.clone()
      );
      curves.push({ curve, color: new THREE.Color(link.color) });

      const radius = Math.max(0.048, Math.min(0.17, 0.05 + link.weight * 0.14));
      const waveguide = createOpticalWaveguide(
        curve,
        radius,
        link.color,
        disposables,
        materials
      );
      sankeyGroup.add(waveguide);
    });

    // Coherent Photon Pulses Streaming Deterministically Along Waveguides
    const perCurve = 22;
    const totalPts = Math.max(1, curves.length * perCurve);
    const ptPositions = new Float32Array(totalPts * 3);
    const ptColors = new Float32Array(totalPts * 3);
    const ptOffsets = new Float32Array(totalPts);

    curves.forEach((c, cIdx) => {
      const bright = c.color
        .clone()
        .lerp(new THREE.Color(APPLE_OPTICAL_PALETTE.frostedWhite), 0.45);
      for (let j = 0; j < perCurve; j++) {
        const idx = cIdx * perCurve + j;
        ptOffsets[idx] = j / perCurve;
        ptColors[idx * 3] = bright.r;
        ptColors[idx * 3 + 1] = bright.g;
        ptColors[idx * 3 + 2] = bright.b;
      }
    });

    const ptGeom = new THREE.BufferGeometry();
    ptGeom.setAttribute('position', new THREE.BufferAttribute(ptPositions, 3));
    ptGeom.setAttribute('color', new THREE.BufferAttribute(ptColors, 3));
    const ptMat = new THREE.PointsMaterial({
      size: 0.15,
      vertexColors: true,
      transparent: true,
      opacity: 0.92,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const ptCloud = new THREE.Points(ptGeom, ptMat);
    sankeyGroup.add(ptCloud);
    disposables.push(ptGeom, ptMat);

    // Interactive Drag-to-Orbit with Smooth Rotational Inertia
    let dragging = false;
    let lastX = 0;
    let lastY = 0;
    let targetRotY = -0.2;
    let targetRotX = 0.07;
    let velY = 0;
    let velX = 0;

    const tmp = new THREE.Vector3();
    const applyFrame = (t: number) => {
      if (!dragging) {
        targetRotY += velY;
        targetRotX = Math.max(-0.36, Math.min(0.42, targetRotX + velX));
        velY *= 0.92;
        velX *= 0.92;
      }

      const idleSway = dragging || staticMotion ? 0 : Math.sin(t * 0.34) * 0.08;
      sankeyGroup.rotation.y += (targetRotY + idleSway - sankeyGroup.rotation.y) * 0.08;
      sankeyGroup.rotation.x += (targetRotX - sankeyGroup.rotation.x) * 0.08;

      platen.vernierGroup.rotation.y = t * 0.025;

      pedestalHandles.forEach((p, idx) => {
        p.glassCap.position.y = p.baseCapY + Math.sin(t * 1.6 + idx * 0.9) * 0.035;
      });

      const attr = ptGeom.getAttribute('position') as THREE.BufferAttribute;
      curves.forEach((c, cIdx) => {
        for (let j = 0; j < perCurve; j++) {
          const idx = cIdx * perCurve + j;
          const u = (ptOffsets[idx] + t * 0.24) % 1;
          c.curve.getPoint(u, tmp);
          attr.setXYZ(idx, tmp.x, tmp.y, tmp.z);
        }
      });
      attr.needsUpdate = true;
    };

    const onDown = (e: PointerEvent) => {
      dragging = true;
      lastX = e.clientX;
      lastY = e.clientY;
      velX = 0;
      velY = 0;
    };
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      const dx = (e.clientX - lastX) * 0.008;
      const dy = (e.clientY - lastY) * 0.005;
      targetRotY += dx;
      targetRotX = Math.max(-0.36, Math.min(0.42, targetRotX + dy));
      velY = dx * 0.45;
      velX = dy * 0.45;
      lastX = e.clientX;
      lastY = e.clientY;
      if (staticMotion) {
        sankeyGroup.rotation.y = targetRotY;
        sankeyGroup.rotation.x = targetRotX;
        renderer.render(scene, camera);
      }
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
      if (staticMotion) {
        renderer.render(scene, camera);
      }
    };
    window.addEventListener('resize', onResize);

    // Deterministic initial keyframe
    sankeyGroup.rotation.y = targetRotY;
    sankeyGroup.rotation.x = targetRotX;
    applyFrame(0.5);
    renderer.render(scene, camera);

    let rafId = 0;
    if (!staticMotion) {
      const start = performance.now();
      const tick = (now: number) => {
        const t = 0.5 + (now - start) * 0.001;
        applyFrame(t);
        renderer.render(scene, camera);
        rafId = window.requestAnimationFrame(tick);
      };
      rafId = window.requestAnimationFrame(tick);
    }

    return () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
      }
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
          <span className="eyebrow-tag">3D TELEMETRY FLOW · DRAG TO ORBIT</span>
          <h4 className="panel-card-title">{headline}</h4>
        </div>
        <div className="holo-depth-dial" role="group" aria-label="3D Sankey Mode">
          <button
            type="button"
            className={`holo-depth-dial-btn mono ${mode === 'cost' ? 'holo-depth-dial-btn-active' : ''}`}
            onClick={() => setMode('cost')}
          >
            Cost Flow ($)
          </button>
          <button
            type="button"
            className={`holo-depth-dial-btn mono ${mode === 'traffic' ? 'holo-depth-dial-btn-active' : ''}`}
            onClick={() => setMode('traffic')}
          >
            Replay Traffic
          </button>
        </div>
      </div>

      <GraphContextStrip lineage={effectiveLineage} navigator={navigator} compact />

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
