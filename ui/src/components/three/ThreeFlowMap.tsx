import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatDurationMs, formatRps } from '../../formatters';
import type { FeatureComparisonProfile } from '../../types';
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

interface ThreeFlowMapProps {
  profile: FeatureComparisonProfile;
}

interface FlowNode {
  id: string;
  label: string;
  metric: string;
  x: number;
  z: number;
  height: number;
  color: number;
}

/**
 * Interactive 60fps Three.js Spear-of-Adun 3D Tactical Star-Map.
 * Projects a gilded circular Protoss holotable textured with Nano Banana star-chart
 * projection art, topped with sculpted golden-armored Khaydarin Pylon Nodes for Edge
 * Ingress, CoW Twins, API Route Relays, Postgres, and DSSE Seal linked by faceted
 * Khala parabolic warp arcs and blazing psionic packets. Drag to orbit 360°.
 */
export function ThreeFlowMap({ profile }: ThreeFlowMapProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);

  const flowNodes = useMemo<FlowNode[]>(() => {
    const endpoints = (profile.candidate_workload.endpoints ?? []).slice(0, 4);
    const maxRps = Math.max(
      1,
      profile.candidate_workload.throughput_rps,
      ...endpoints.map((e) => e.rps)
    );

    const nodes: FlowNode[] = [
      {
        id: 'edge',
        label: 'Edge Warp Gate',
        metric: formatRps(profile.candidate_workload.throughput_rps),
        x: -4.2,
        z: 0,
        height: 2.15,
        color: PROTOSS_PALETTE.gold,
      },
      {
        id: 'fork-base',
        label: 'Base Twin',
        metric: `p99 ${formatDurationMs(profile.baseline_workload.p99_ms)}`,
        x: -1.45,
        z: -2.15,
        height: 1.65,
        color: PROTOSS_PALETTE.solarAmber,
      },
      {
        id: 'fork-cand',
        label: 'Feature Fork',
        metric: `p99 ${formatDurationMs(profile.candidate_workload.p99_ms)}`,
        x: -1.35,
        z: 2.05,
        height: 2.35,
        color: PROTOSS_PALETTE.cyan,
      },
      {
        id: 'db-cow',
        label: 'CoW Postgres',
        metric: `${profile.candidate_workload.sql_queries_total} SQL`,
        x: 4.15,
        z: -1.55,
        height: 2.0,
        color: PROTOSS_PALETTE.voidViolet,
      },
      {
        id: 'dsse',
        label: 'DSSE Khala Seal',
        metric: profile.receipt_verified ? 'VERIFIED' : 'PROVEN',
        x: 4.2,
        z: 1.65,
        height: 2.2,
        color: PROTOSS_PALETTE.goldBright,
      },
    ];

    endpoints.forEach((ep, idx) => {
      const zSpread = (idx - (endpoints.length - 1) / 2) * 1.48;
      nodes.push({
        id: `ep-${idx}`,
        label: `${ep.method} ${ep.path.slice(0, 16)}`,
        metric: `${formatDurationMs(ep.p99_ms)}`,
        x: 1.5,
        z: zSpread,
        height: Math.max(1.0, Math.min(2.4, 0.95 + (ep.rps / maxRps) * 1.6)),
        color: ep.errors > 0 ? PROTOSS_PALETTE.crimson : PROTOSS_PALETTE.cyan,
      });
    });

    return nodes;
  }, [profile]);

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
    renderer.domElement.className = 'three-flowmap-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(42, width / height, 0.1, 100);
    camera.position.set(0, 7.2, 10.8);
    camera.lookAt(0, 0.45, 0);

    addProtossLighting(scene);

    const mapGroup = new THREE.Group();
    scene.add(mapGroup);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);

    // Circular Spear-of-Adun Tactical Star-Map Holotable
    const holotable = createProtossHolotable(6.1, materials, disposables);
    holotable.group.position.y = -0.35;
    mapGroup.add(holotable.group);

    // Sculpted 3D Protoss Pylon Towers + Focus Reticles
    const nodeAnchorMap = new Map<string, THREE.Vector3>();
    const pylonHandles: ProtossPylonHandle[] = [];

    flowNodes.forEach((node) => {
      const isFocused = focusedId === node.id;
      const pylon = createProtossPylon(
        {
          height: node.height,
          crystalColor: node.color,
          baseRadius: isFocused ? 0.46 : 0.38,
          focused: isFocused,
          finCount: node.id === 'edge' || node.id === 'dsse' ? 4 : 3,
          materials,
        },
        disposables
      );
      pylon.group.position.set(node.x, -0.35, node.z);
      mapGroup.add(pylon.group);
      pylonHandles.push(pylon);

      nodeAnchorMap.set(
        node.id,
        new THREE.Vector3(node.x, -0.35 + pylon.baseCrystalY + 0.2, node.z)
      );

      // Vertical golden targeting spire beam when user clicks a node pill
      if (isFocused) {
        const beamGeom = new THREE.CylinderGeometry(0.03, 0.08, 3.6, 6);
        const beamMat = new THREE.MeshBasicMaterial({
          color: PROTOSS_PALETTE.goldBright,
          transparent: true,
          opacity: 0.48,
          blending: THREE.AdditiveBlending,
          depthWrite: false,
        });
        const beam = new THREE.Mesh(beamGeom, beamMat);
        beam.position.set(node.x, 1.5, node.z);
        mapGroup.add(beam);
        disposables.push(beamGeom, beamMat);
      }
    });

    // Elevated Faceted Parabolic Khala Warp Arcs between Pylon Nodes
    const edges: Array<[string, string, number]> = [
      ['edge', 'fork-base', PROTOSS_PALETTE.solarAmber],
      ['edge', 'fork-cand', PROTOSS_PALETTE.cyan],
      ['fork-base', 'db-cow', PROTOSS_PALETTE.solarAmber],
      ['fork-cand', 'dsse', PROTOSS_PALETTE.gold],
    ];
    flowNodes
      .filter((n) => n.id.startsWith('ep-'))
      .forEach((ep) => {
        edges.push(['fork-cand', ep.id, ep.color]);
        edges.push([ep.id, 'db-cow', PROTOSS_PALETTE.voidViolet]);
        edges.push([ep.id, 'dsse', PROTOSS_PALETTE.cyan]);
      });

    const arcCurves: Array<{ curve: THREE.QuadraticBezierCurve3; color: THREE.Color }> = [];
    edges.forEach(([fromId, toId, colorHex], idx) => {
      const a = nodeAnchorMap.get(fromId);
      const b = nodeAnchorMap.get(toId);
      if (!a || !b) return;

      const mid = a.clone().add(b).multiplyScalar(0.5);
      mid.y = Math.max(a.y, b.y) + 1.25 + (idx % 3) * 0.4;
      const curve = new THREE.QuadraticBezierCurve3(a.clone(), mid, b.clone());
      arcCurves.push({ curve, color: new THREE.Color(colorHex) });

      const conduit = createKhalaConduit(curve, 0.055, colorHex, materials, disposables);
      mapGroup.add(conduit);
    });

    // Blazing Psionic Energy Packets leaping along every 3D Warp Arc
    const perArc = 16;
    const total = Math.max(1, arcCurves.length * perArc);
    const pPos = new Float32Array(total * 3);
    const pCol = new Float32Array(total * 3);
    const pPhase = new Float32Array(total);
    arcCurves.forEach((arc, aIdx) => {
      for (let j = 0; j < perArc; j++) {
        const idx = aIdx * perArc + j;
        pPhase[idx] = j / perArc;
        const c = arc.color.clone().lerp(new THREE.Color(0xffffff), 0.45);
        pCol[idx * 3] = c.r;
        pCol[idx * 3 + 1] = c.g;
        pCol[idx * 3 + 2] = c.b;
      }
    });
    const pGeom = new THREE.BufferGeometry();
    pGeom.setAttribute('position', new THREE.BufferAttribute(pPos, 3));
    pGeom.setAttribute('color', new THREE.BufferAttribute(pCol, 3));
    const pMat = new THREE.PointsMaterial({
      size: 0.21,
      vertexColors: true,
      transparent: true,
      opacity: 0.96,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const arcPackets = new THREE.Points(pGeom, pMat);
    mapGroup.add(arcPackets);
    disposables.push(pGeom, pMat);

    // Interactive Drag Orbit
    let dragging = false;
    let lastX = 0;
    let rotY = 0.22;
    const onDown = (e: PointerEvent) => {
      dragging = true;
      lastX = e.clientX;
    };
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      rotY += (e.clientX - lastX) * 0.009;
      lastX = e.clientX;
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
      if (!dragging) {
        rotY += 0.002;
      }
      mapGroup.rotation.y += (rotY - mapGroup.rotation.y) * 0.08;

      holotable.outerArcGroup.rotation.y = -t * 0.14;
      holotable.innerArcGroup.rotation.y = t * 0.26;

      pylonHandles.forEach((p, idx) => {
        p.crystal.rotation.y = t * 1.0 + idx * 0.9;
        p.crystal.position.y = p.baseCrystalY + Math.sin(t * 2.2 + idx) * 0.065;
      });

      const attr = pGeom.getAttribute('position') as THREE.BufferAttribute;
      arcCurves.forEach((arc, aIdx) => {
        for (let j = 0; j < perArc; j++) {
          const idx = aIdx * perArc + j;
          const u = (pPhase[idx] + t * 0.36) % 1;
          arc.curve.getPoint(u, tmp);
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
  }, [flowNodes, focusedId]);

  return (
    <div className="holo-3d-card" data-testid="three-flow-map">
      <div className="holo-3d-card-header">
        <div>
          <span className="eyebrow-tag">SPEAR OF ADUN 3D HOLOTABLE // DRAG TO ORBIT 360°</span>
          <h4 className="panel-card-title">
            {`${profile.app_name} — Live Edge → Fork → Route → Postgres Warp Topology`}
          </h4>
        </div>
        <span className="holo-depth-badge holo-depth-badge-cyan mono">
          {`${flowNodes.length} PYLON NODES`}
        </span>
      </div>

      <div ref={hostRef} className="three-flowmap-stage" />

      <div className="holo-3d-legend">
        {flowNodes.map((node) => (
          <button
            key={node.id}
            type="button"
            className={`holo-3d-pill holo-3d-pill-btn mono ${
              focusedId === node.id ? 'holo-3d-pill-active' : ''
            }`}
            onClick={() => setFocusedId((prev) => (prev === node.id ? null : node.id))}
          >
            <span
              className="holo-3d-dot"
              style={{ backgroundColor: `#${node.color.toString(16).padStart(6, '0')}` }}
            />
            <span>{node.label}</span>
            <strong className="tabular">{node.metric}</strong>
          </button>
        ))}
      </div>
    </div>
  );
}
