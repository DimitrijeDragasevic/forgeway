import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatDurationMs, formatRps } from '../../formatters';
import type { FeatureComparisonProfile } from '../../types';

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
 * Interactive 60fps Three.js 3D Tactical Flow Map.
 * Projects an undulating holographic star-grid terrain with glowing 3D towers
 * for Edge POP, CoW Forks, top API routes, Database, and DSSE Gate linked by
 * elevated 3D parabolic plasma arcs and pixelized data packets. Drag to orbit.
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
        label: 'Edge Ingress',
        metric: formatRps(profile.candidate_workload.throughput_rps),
        x: -4.8,
        z: 0,
        height: 1.9,
        color: 0xf5c518,
      },
      {
        id: 'fork-base',
        label: 'Base Twin',
        metric: `p99 ${formatDurationMs(profile.baseline_workload.p99_ms)}`,
        x: -1.6,
        z: -2.2,
        height: 1.45,
        color: 0xf5c518,
      },
      {
        id: 'fork-cand',
        label: 'Feature Fork',
        metric: `p99 ${formatDurationMs(profile.candidate_workload.p99_ms)}`,
        x: -1.4,
        z: 2.1,
        height: 2.15,
        color: 0x00e5ff,
      },
      {
        id: 'db-cow',
        label: 'CoW Postgres',
        metric: `${profile.candidate_workload.sql_queries_total} SQL`,
        x: 4.7,
        z: -1.5,
        height: 1.85,
        color: 0xa855f7,
      },
      {
        id: 'dsse',
        label: 'DSSE Gate',
        metric: profile.receipt_verified ? 'VERIFIED' : 'PROVEN',
        x: 4.8,
        z: 1.8,
        height: 2.0,
        color: 0x34d399,
      },
    ];

    endpoints.forEach((ep, idx) => {
      const zSpread = (idx - (endpoints.length - 1) / 2) * 1.55;
      nodes.push({
        id: `ep-${idx}`,
        label: `${ep.method} ${ep.path.slice(0, 16)}`,
        metric: `${formatDurationMs(ep.p99_ms)}`,
        x: 1.7,
        z: zSpread,
        height: Math.max(0.7, Math.min(2.4, 0.7 + (ep.rps / maxRps) * 1.9)),
        color: ep.errors > 0 ? 0xff3b5c : 0x00e5ff,
      });
    });

    return nodes;
  }, [profile]);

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
    renderer.domElement.className = 'three-flowmap-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(44, width / height, 0.1, 100);
    camera.position.set(0, 7.6, 11.2);
    camera.lookAt(0, 0.3, 0);

    const ambient = new THREE.AmbientLight(0xffffff, 0.75);
    const cyanSpot = new THREE.PointLight(0x00e5ff, 3.8, 30);
    cyanSpot.position.set(4, 7, 5);
    const goldSpot = new THREE.PointLight(0xf5c518, 3.2, 30);
    goldSpot.position.set(-5, 6, -4);
    scene.add(ambient, cyanSpot, goldSpot);

    const mapGroup = new THREE.Group();
    scene.add(mapGroup);

    const disposables: Array<{ dispose: () => void }> = [];

    // Undulating 3D Holographic Terrain Wireframe Plane
    const planeGeom = new THREE.PlaneGeometry(14, 9.5, 28, 18);
    const pos = planeGeom.attributes.position as THREE.BufferAttribute;
    for (let i = 0; i < pos.count; i++) {
      const px = pos.getX(i);
      const py = pos.getY(i);
      const elev = Math.sin(px * 0.55) * Math.cos(py * 0.65) * 0.24;
      pos.setZ(i, elev);
    }
    planeGeom.computeVertexNormals();
    const planeMat = new THREE.MeshBasicMaterial({
      color: 0x00e5ff,
      wireframe: true,
      transparent: true,
      opacity: 0.14,
    });
    const terrain = new THREE.Mesh(planeGeom, planeMat);
    terrain.rotation.x = -Math.PI / 2;
    terrain.position.y = -0.35;
    mapGroup.add(terrain);
    disposables.push(planeGeom, planeMat);

    // 3D Crystal Node Towers + Glowing Base Rings
    const nodeMap = new Map<string, THREE.Vector3>();
    flowNodes.forEach((node) => {
      const basePos = new THREE.Vector3(node.x, -0.25, node.z);
      const topPos = new THREE.Vector3(node.x, node.height, node.z);
      nodeMap.set(node.id, topPos);

      const towerGeom = new THREE.CylinderGeometry(0.18, 0.32, node.height, 6);
      const towerMat = new THREE.MeshStandardMaterial({
        color: node.color,
        emissive: node.color,
        emissiveIntensity: focusedId === node.id ? 0.9 : 0.42,
        metalness: 0.6,
        roughness: 0.18,
        transparent: true,
        opacity: 0.9,
      });
      const tower = new THREE.Mesh(towerGeom, towerMat);
      tower.position.set(node.x, node.height / 2 - 0.25, node.z);

      const ringGeom = new THREE.RingGeometry(0.38, 0.5, 24);
      const ringMat = new THREE.MeshBasicMaterial({
        color: node.color,
        side: THREE.DoubleSide,
        transparent: true,
        opacity: focusedId === node.id ? 0.95 : 0.45,
        blending: THREE.AdditiveBlending,
      });
      const ring = new THREE.Mesh(ringGeom, ringMat);
      ring.rotation.x = -Math.PI / 2;
      ring.position.copy(basePos);

      mapGroup.add(tower, ring);
      disposables.push(towerGeom, towerMat, ringGeom, ringMat);
    });

    // Elevated 3D Parabolic Plasma Flow Arcs between nodes
    const edges: Array<[string, string, number]> = [
      ['edge', 'fork-base', 0xf5c518],
      ['edge', 'fork-cand', 0x00e5ff],
      ['fork-base', 'db-cow', 0xf5c518],
      ['fork-cand', 'dsse', 0x34d399],
    ];
    flowNodes
      .filter((n) => n.id.startsWith('ep-'))
      .forEach((ep) => {
        edges.push(['fork-cand', ep.id, ep.color]);
        edges.push([ep.id, 'db-cow', 0xa855f7]);
        edges.push([ep.id, 'dsse', 0x00e5ff]);
      });

    const arcCurves: Array<{ curve: THREE.QuadraticBezierCurve3; color: THREE.Color }> = [];
    edges.forEach(([fromId, toId, colorHex], idx) => {
      const a = nodeMap.get(fromId);
      const b = nodeMap.get(toId);
      if (!a || !b) return;

      const mid = a.clone().add(b).multiplyScalar(0.5);
      mid.y = Math.max(a.y, b.y) + 1.35 + (idx % 3) * 0.45;
      const curve = new THREE.QuadraticBezierCurve3(a.clone(), mid, b.clone());
      arcCurves.push({ curve, color: new THREE.Color(colorHex) });

      const tubeGeom = new THREE.TubeGeometry(curve, 28, 0.036, 8, false);
      const tubeMat = new THREE.MeshBasicMaterial({
        color: colorHex,
        transparent: true,
        opacity: 0.48,
        blending: THREE.AdditiveBlending,
      });
      const mesh = new THREE.Mesh(tubeGeom, tubeMat);
      mapGroup.add(mesh);
      disposables.push(tubeGeom, tubeMat);
    });

    // Blazing Pixel Packets leaping along every 3D Flow Arc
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
      size: 0.2,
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
        rotY += 0.0022;
      }
      mapGroup.rotation.y += (rotY - mapGroup.rotation.y) * 0.08;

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
          <span className="eyebrow-tag">3D TACTICAL FLOW MAP // DRAG TO ORBIT 360°</span>
          <h4 className="panel-card-title">
            {`${profile.app_name} — Live Edge → Fork → Route → Postgres Arc Topology`}
          </h4>
        </div>
        <span className="holo-depth-badge holo-depth-badge-cyan mono">
          {`${flowNodes.length} 3D NODES`}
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
