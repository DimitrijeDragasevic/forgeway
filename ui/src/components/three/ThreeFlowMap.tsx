import { useEffect, useMemo, useRef, useState } from 'react';
import * as THREE from 'three';
import { formatDurationMs, formatRps } from '../../formatters';
import type { ConsoleNavigator } from '../../navigation';
import { buildProfileGraphLineage, type GraphLineageContext } from '../../prLineage';
import type { FeatureComparisonProfile } from '../../types';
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

interface ThreeFlowMapProps {
  profile: FeatureComparisonProfile;
  lineage?: GraphLineageContext;
  navigator?: ConsoleNavigator;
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
 * 3D Twin & Endpoint Percentile Stage ("Fork → Replay → Measure").
 *
 * Mounts anodized-titanium squircle pedestals scaled by RPS and p99 latency on
 * a frosted-glass Apple studio calibration platen, linked by parabolic optical
 * waveguides with coherent light pulses and interactive node focus highlighting.
 */
export function ThreeFlowMap({ profile, lineage, navigator }: ThreeFlowMapProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const effectiveLineage = useMemo(
    () => lineage ?? buildProfileGraphLineage(profile),
    [lineage, profile]
  );

  const flowNodes = useMemo<FlowNode[]>(() => {
    const endpoints = (profile.candidate_workload.endpoints ?? []).slice(0, 4);
    const maxRps = Math.max(
      1,
      profile.candidate_workload.throughput_rps,
      ...endpoints.map((e) => e.rps)
    );
    const maxP99 = Math.max(
      1,
      profile.baseline_workload.p99_ms,
      profile.candidate_workload.p99_ms,
      ...endpoints.map((e) => e.p99_ms)
    );

    const scaleTwinHeight = (rps: number, p99: number) => {
      const rpsFactor = (rps / maxRps) * 1.05;
      const latFactor = (p99 / maxP99) * 0.45;
      return Math.max(1.15, Math.min(2.45, 1.05 + rpsFactor + latFactor));
    };

    const nodes: FlowNode[] = [
      {
        id: 'edge',
        label: 'Replay Ingress',
        metric: formatRps(profile.candidate_workload.throughput_rps),
        x: -4.2,
        z: 0,
        height: 2.1,
        color: APPLE_OPTICAL_PALETTE.opticalCyan,
      },
      {
        id: 'fork-base',
        label: 'Baseline Twin',
        metric: `p99 ${formatDurationMs(profile.baseline_workload.p99_ms)}`,
        x: -1.45,
        z: -2.15,
        height: scaleTwinHeight(
          profile.baseline_workload.throughput_rps,
          profile.baseline_workload.p99_ms
        ),
        color: APPLE_OPTICAL_PALETTE.brushedSilver,
      },
      {
        id: 'fork-cand',
        label: 'Candidate Twin',
        metric: `p99 ${formatDurationMs(profile.candidate_workload.p99_ms)}`,
        x: -1.35,
        z: 2.05,
        height: scaleTwinHeight(
          profile.candidate_workload.throughput_rps,
          profile.candidate_workload.p99_ms
        ),
        color:
          profile.candidate_workload.total_errors > 0
            ? APPLE_OPTICAL_PALETTE.systemRed
            : APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
      {
        id: 'db-cow',
        label: 'CoW Postgres',
        metric: `${profile.candidate_workload.sql_queries_total} SQL`,
        x: 4.15,
        z: -1.55,
        height: 1.95,
        color: APPLE_OPTICAL_PALETTE.opticalCyan,
      },
      {
        id: 'dsse',
        label: 'DSSE Receipt',
        metric: profile.receipt_verified ? 'VERIFIED' : 'PROVEN',
        x: 4.2,
        z: 1.65,
        height: 2.15,
        color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      },
    ];

    endpoints.forEach((ep, idx) => {
      const zSpread = (idx - (endpoints.length - 1) / 2) * 1.48;
      const rpsNorm = ep.rps / maxRps;
      const latNorm = ep.p99_ms / maxP99;
      const epHeight = Math.max(1.0, Math.min(2.4, 0.95 + rpsNorm * 1.15 + latNorm * 0.45));
      const epColor =
        ep.errors > 0
          ? APPLE_OPTICAL_PALETTE.systemRed
          : ep.body_changed
            ? APPLE_OPTICAL_PALETTE.opticalCyan
            : APPLE_OPTICAL_PALETTE.empiricalEmerald;

      nodes.push({
        id: `ep-${idx}`,
        label: `${ep.method} ${ep.path.slice(0, 16)}`,
        metric: formatDurationMs(ep.p99_ms),
        x: 1.5,
        z: zSpread,
        height: epHeight,
        color: epColor,
      });
    });

    return nodes;
  }, [profile]);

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
    renderer.domElement.className = 'three-flowmap-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(40, width / height, 0.1, 100);
    camera.position.set(0, 7.1, 10.9);
    camera.lookAt(0, 0.45, 0);

    createAppleStudioLighting(scene);

    const mapGroup = new THREE.Group();
    scene.add(mapGroup);

    const disposables: Disposable[] = [];
    const materials = createAppleMaterialSet(disposables);

    // Minimalist Frosted-Glass Apple Studio Calibration Platen
    const platen = createStudioCalibrationPlaten(6.1, disposables, materials);
    platen.group.position.y = -0.35;
    mapGroup.add(platen.group);

    // Anodized-Titanium Squircle Pedestals + Interactive Focus Column
    const nodeAnchorMap = new Map<string, THREE.Vector3>();
    const pedestalHandles: ApplePedestalHandle[] = [];

    flowNodes.forEach((node) => {
      const isFocused = focusedId === node.id;
      const pedestal = createApplePedestalNode(
        {
          height: node.height,
          accentColor: node.color,
          baseRadius: isFocused ? 0.46 : 0.39,
          focused: isFocused,
          materials,
        },
        disposables
      );
      pedestal.group.position.set(node.x, -0.35, node.z);
      mapGroup.add(pedestal.group);
      pedestalHandles.push(pedestal);

      nodeAnchorMap.set(
        node.id,
        new THREE.Vector3(node.x, -0.35 + pedestal.anchorY + 0.14, node.z)
      );

      // Coherent optical focus column + precision target ring when focused
      if (isFocused) {
        const focusColGeom = new THREE.CylinderGeometry(0.035, 0.09, 3.2, 24);
        const focusColMat = new THREE.MeshBasicMaterial({
          color: node.color,
          transparent: true,
          opacity: 0.34,
          blending: THREE.AdditiveBlending,
          depthWrite: false,
        });
        const focusCol = new THREE.Mesh(focusColGeom, focusColMat);
        focusCol.position.set(node.x, 1.35, node.z);

        const targetRingGeom = new THREE.RingGeometry(0.66, 0.72, 48);
        const targetRingMat = new THREE.MeshBasicMaterial({
          color: APPLE_OPTICAL_PALETTE.frostedWhite,
          side: THREE.DoubleSide,
          transparent: true,
          opacity: 0.55,
          depthWrite: false,
        });
        const targetRing = new THREE.Mesh(targetRingGeom, targetRingMat);
        targetRing.rotation.x = -Math.PI / 2;
        targetRing.position.set(node.x, -0.33, node.z);

        mapGroup.add(focusCol, targetRing);
        disposables.push(focusColGeom, focusColMat, targetRingGeom, targetRingMat);
      }
    });

    // Parabolic Fiber-Optic Waveguides Between Stage Nodes
    const edges: Array<[string, string, number]> = [
      ['edge', 'fork-base', APPLE_OPTICAL_PALETTE.brushedSilver],
      ['edge', 'fork-cand', APPLE_OPTICAL_PALETTE.opticalCyan],
      ['fork-base', 'db-cow', APPLE_OPTICAL_PALETTE.brushedSilver],
      ['fork-cand', 'dsse', APPLE_OPTICAL_PALETTE.empiricalEmerald],
    ];
    flowNodes
      .filter((n) => n.id.startsWith('ep-'))
      .forEach((ep) => {
        edges.push(['fork-cand', ep.id, ep.color]);
        edges.push([ep.id, 'db-cow', APPLE_OPTICAL_PALETTE.opticalCyan]);
        edges.push([ep.id, 'dsse', APPLE_OPTICAL_PALETTE.empiricalEmerald]);
      });

    const arcCurves: Array<{ curve: THREE.QuadraticBezierCurve3; color: THREE.Color }> = [];
    edges.forEach(([fromId, toId, colorHex], idx) => {
      const a = nodeAnchorMap.get(fromId);
      const b = nodeAnchorMap.get(toId);
      if (!a || !b) return;

      const isEdgeFocused = focusedId !== null && (focusedId === fromId || focusedId === toId);
      const mid = a.clone().add(b).multiplyScalar(0.5);
      mid.y = Math.max(a.y, b.y) + 1.05 + (idx % 3) * 0.32;
      const curve = new THREE.QuadraticBezierCurve3(a.clone(), mid, b.clone());
      arcCurves.push({ curve, color: new THREE.Color(colorHex) });

      const waveguide = createOpticalWaveguide(
        curve,
        isEdgeFocused ? 0.068 : 0.048,
        colorHex,
        disposables,
        materials
      );
      mapGroup.add(waveguide);
    });

    // Deterministic Coherent Photon Packets Along Optical Waveguides
    const perArc = 14;
    const total = Math.max(1, arcCurves.length * perArc);
    const pPos = new Float32Array(total * 3);
    const pCol = new Float32Array(total * 3);
    const pPhase = new Float32Array(total);
    arcCurves.forEach((arc, aIdx) => {
      const c = arc.color
        .clone()
        .lerp(new THREE.Color(APPLE_OPTICAL_PALETTE.frostedWhite), 0.42);
      for (let j = 0; j < perArc; j++) {
        const idx = aIdx * perArc + j;
        pPhase[idx] = j / perArc;
        pCol[idx * 3] = c.r;
        pCol[idx * 3 + 1] = c.g;
        pCol[idx * 3 + 2] = c.b;
      }
    });

    const pGeom = new THREE.BufferGeometry();
    pGeom.setAttribute('position', new THREE.BufferAttribute(pPos, 3));
    pGeom.setAttribute('color', new THREE.BufferAttribute(pCol, 3));
    const pMat = new THREE.PointsMaterial({
      size: 0.16,
      vertexColors: true,
      transparent: true,
      opacity: 0.92,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const arcPackets = new THREE.Points(pGeom, pMat);
    mapGroup.add(arcPackets);
    disposables.push(pGeom, pMat);

    // Interactive Drag-to-Orbit with Smooth Inertia
    let dragging = false;
    let lastX = 0;
    let rotY = 0.2;
    let velY = 0;

    const tmp = new THREE.Vector3();
    const applyFrame = (t: number) => {
      if (!dragging) {
        rotY += velY + (staticMotion ? 0 : 0.0012);
        velY *= 0.92;
      }
      mapGroup.rotation.y += (rotY - mapGroup.rotation.y) * 0.08;

      platen.vernierGroup.rotation.y = -t * 0.03;

      pedestalHandles.forEach((p, idx) => {
        p.glassCap.position.y = p.baseCapY + Math.sin(t * 1.7 + idx * 0.85) * 0.035;
      });

      const attr = pGeom.getAttribute('position') as THREE.BufferAttribute;
      arcCurves.forEach((arc, aIdx) => {
        for (let j = 0; j < perArc; j++) {
          const idx = aIdx * perArc + j;
          const u = (pPhase[idx] + t * 0.28) % 1;
          arc.curve.getPoint(u, tmp);
          attr.setXYZ(idx, tmp.x, tmp.y, tmp.z);
        }
      });
      attr.needsUpdate = true;
    };

    const onDown = (e: PointerEvent) => {
      dragging = true;
      lastX = e.clientX;
      velY = 0;
    };
    const onMove = (e: PointerEvent) => {
      if (!dragging) return;
      const dx = (e.clientX - lastX) * 0.009;
      rotY += dx;
      velY = dx * 0.45;
      lastX = e.clientX;
      if (staticMotion) {
        mapGroup.rotation.y = rotY;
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
    mapGroup.rotation.y = rotY;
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
  }, [flowNodes, focusedId]);

  return (
    <div className="holo-3d-card" data-testid="three-flow-map">
      <div className="holo-3d-card-header">
        <div>
          <span className="eyebrow-tag">3D TOPOLOGY · FORK → REPLAY → MEASURE</span>
          <h4 className="panel-card-title">
            {`${profile.app_name} — Replay Ingress, CoW Twins, Route Latency & Postgres`}
          </h4>
        </div>
        <span className="holo-depth-badge holo-depth-badge-cyan mono">
          {`${flowNodes.length} NODES`}
        </span>
      </div>

      <GraphContextStrip lineage={effectiveLineage} navigator={navigator} compact />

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
