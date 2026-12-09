import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  addProtossLighting,
  createProtossMaterialSet,
  createProtossPylon,
  isWebGLAvailable,
  prefersReducedMotion,
  PROTOSS_PALETTE,
  type Disposable,
} from './protossPrimitives';

export type ProtossScreenArchetype =
  | 'portfolio'
  | 'aws'
  | 'overview'
  | 'forks'
  | 'runs'
  | 'alarms'
  | 'approvals'
  | 'observability';

interface ThreeScreenRelicCanvasProps {
  archetype: ProtossScreenArchetype;
  alertMode?: boolean;
}

/**
 * Real-time 60fps Three.js Interactive 3D Protoss Domain Relic for every screen.
 * Pairs with each screen's high-resolution Nano Banana isometric model inside a
 * hexagonal Khalai crystal socket so every tab has its own living 3D mechanism.
 */
export function ThreeScreenRelicCanvas({
  archetype,
  alertMode = false,
}: ThreeScreenRelicCanvasProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);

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

    const size = 132;
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(size, size);
    renderer.domElement.className = 'three-relic-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(40, 1, 0.1, 50);
    camera.position.set(0, 1.8, 6.2);
    camera.lookAt(0, 0.1, 0);

    addProtossLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);
    const root = new THREE.Group();
    scene.add(root);

    const primaryHex = alertMode ? PROTOSS_PALETTE.crimson : PROTOSS_PALETTE.cyan;
    const crystalMat = new THREE.MeshStandardMaterial({
      color: primaryHex,
      emissive: primaryHex,
      emissiveIntensity: 0.95,
      metalness: 0.2,
      roughness: 0.1,
      transparent: true,
      opacity: 0.9,
    });
    const wireMat = new THREE.MeshBasicMaterial({
      color: alertMode ? 0xff9eb0 : PROTOSS_PALETTE.psionicIce,
      wireframe: true,
      transparent: true,
      opacity: 0.42,
      blending: THREE.AdditiveBlending,
    });
    disposables.push(crystalMat, wireMat);

    const spinners: Array<{ obj: THREE.Object3D; speedX: number; speedY: number; speedZ: number }> =
      [];

    if (archetype === 'portfolio') {
      // Solar Core Astrolabe: Central Khaydarin prism + 10 orbiting feature shards
      const coreGeom = new THREE.OctahedronGeometry(0.68, 0);
      const core = new THREE.Mesh(coreGeom, crystalMat);
      core.scale.set(0.75, 1.35, 0.75);
      root.add(core);
      spinners.push({ obj: core, speedX: 0, speedY: 0.9, speedZ: 0 });

      const ringGeom = new THREE.TorusGeometry(1.75, 0.055, 10, 64);
      const ring = new THREE.Mesh(ringGeom, materials.goldArmor);
      ring.rotation.x = Math.PI / 2.2;
      root.add(ring);

      const orbitGroup = new THREE.Group();
      const shardGeom = new THREE.OctahedronGeometry(0.18, 0);
      const goldShardMat = new THREE.MeshStandardMaterial({
        color: PROTOSS_PALETTE.gold,
        emissive: PROTOSS_PALETTE.gold,
        emissiveIntensity: 0.6,
      });
      for (let i = 0; i < 10; i++) {
        const ang = (i * Math.PI * 2) / 10;
        const m = new THREE.Mesh(shardGeom, i % 3 === 0 ? goldShardMat : crystalMat);
        m.scale.set(0.7, 1.5, 0.7);
        m.position.set(Math.cos(ang) * 1.75, Math.sin(ang * 2) * 0.18, Math.sin(ang) * 1.75);
        orbitGroup.add(m);
      }
      root.add(orbitGroup);
      spinners.push({ obj: orbitGroup, speedX: 0, speedY: 0.45, speedZ: 0 });
      disposables.push(coreGeom, ringGeom, shardGeom, goldShardMat);
    } else if (archetype === 'aws') {
      // Orbital Warp-Relay + 9 Hexagonal Emulator Service Nodes
      const hub = createProtossPylon(
        { height: 1.7, crystalColor: primaryHex, baseRadius: 0.42, materials },
        disposables
      );
      hub.group.position.y = -0.8;
      root.add(hub.group);
      spinners.push({ obj: hub.crystal, speedX: 0, speedY: 1.1, speedZ: 0 });

      const podGroup = new THREE.Group();
      const podGeom = new THREE.CylinderGeometry(0.2, 0.24, 0.14, 6);
      for (let i = 0; i < 9; i++) {
        const ang = (i * Math.PI * 2) / 9;
        const pod = new THREE.Mesh(podGeom, materials.goldArmor);
        pod.position.set(Math.cos(ang) * 1.82, -0.25, Math.sin(ang) * 1.82);
        podGroup.add(pod);
      }
      root.add(podGroup);
      spinners.push({ obj: podGroup, speedX: 0, speedY: -0.35, speedZ: 0 });
      disposables.push(podGeom);
    } else if (archetype === 'overview') {
      // Strategic Command Geodesic Holosphere in Golden Chalice Ring
      const sphereGeom = new THREE.IcosahedronGeometry(1.18, 1);
      const sphere = new THREE.Mesh(sphereGeom, wireMat);
      const innerGeom = new THREE.OctahedronGeometry(0.55, 0);
      const inner = new THREE.Mesh(innerGeom, crystalMat);
      const cradleGeom = new THREE.TorusGeometry(1.48, 0.08, 10, 48, Math.PI * 1.35);
      const cradle = new THREE.Mesh(cradleGeom, materials.goldArmor);
      cradle.rotation.z = -Math.PI * 0.18;
      root.add(sphere, inner, cradle);
      spinners.push(
        { obj: sphere, speedX: 0.18, speedY: 0.45, speedZ: 0 },
        { obj: inner, speedX: 0, speedY: -0.95, speedZ: 0 }
      );
      disposables.push(sphereGeom, innerGeom, cradleGeom);
    } else if (archetype === 'forks') {
      // CoW Twin-Crystal Bifurcation Chamber
      const cGeom = new THREE.OctahedronGeometry(0.55, 0);
      const twinA = new THREE.Mesh(cGeom, crystalMat);
      twinA.scale.set(0.72, 1.45, 0.72);
      twinA.position.set(-1.15, 0.1, 0);

      const twinB = new THREE.Mesh(cGeom, crystalMat);
      twinB.scale.set(0.72, 1.45, 0.72);
      twinB.position.set(1.15, 0.1, 0);

      const gateGeom = new THREE.TorusGeometry(0.46, 0.05, 6, 6);
      const gate1 = new THREE.Mesh(gateGeom, materials.goldArmor);
      gate1.rotation.y = Math.PI / 2;
      gate1.position.set(-0.36, 0.1, 0);
      const gate2 = new THREE.Mesh(gateGeom, materials.goldArmor);
      gate2.rotation.y = Math.PI / 2;
      gate2.position.set(0.36, 0.1, 0);

      root.add(twinA, twinB, gate1, gate2);
      spinners.push(
        { obj: twinA, speedX: 0, speedY: 0.9, speedZ: 0 },
        { obj: twinB, speedX: 0, speedY: -0.9, speedZ: 0 },
        { obj: gate1, speedX: 0.6, speedY: 0, speedZ: 0 },
        { obj: gate2, speedX: -0.6, speedY: 0, speedZ: 0 }
      );
      disposables.push(cGeom, gateGeom);
    } else if (archetype === 'runs') {
      // Chrono-Replay 3 Coaxial Hexagonal Portal Gates + Seal Crystal
      const hexGeom = new THREE.TorusGeometry(1.15, 0.08, 6, 6);
      [-1.1, 0, 1.1].forEach((z, idx) => {
        const portal = new THREE.Mesh(hexGeom, materials.goldArmor);
        portal.position.set(z * 0.75, 0, z * 0.55);
        portal.rotation.y = 0.65;
        root.add(portal);
        spinners.push({ obj: portal, speedX: 0, speedY: 0, speedZ: (idx % 2 === 0 ? 1 : -1) * 0.35 });
      });
      const sealGeom = new THREE.OctahedronGeometry(0.45, 0);
      const seal = new THREE.Mesh(sealGeom, crystalMat);
      seal.position.set(1.1, 0, 0.8);
      root.add(seal);
      spinners.push({ obj: seal, speedX: 0, speedY: 1.2, speedZ: 0 });
      disposables.push(hexGeom, sealGeom);
    } else if (archetype === 'alarms') {
      // Hexagonal Psionic Shield Dome Sentinel
      const domeGeom = new THREE.IcosahedronGeometry(1.42, 1);
      const dome = new THREE.Mesh(domeGeom, wireMat);
      const emitter = createProtossPylon(
        { height: 1.4, crystalColor: primaryHex, baseRadius: 0.48, finCount: 4, materials },
        disposables
      );
      emitter.group.position.y = -0.85;
      root.add(dome, emitter.group);
      spinners.push(
        { obj: dome, speedX: 0.12, speedY: alertMode ? 1.1 : 0.38, speedZ: 0 },
        { obj: emitter.crystal, speedX: 0, speedY: 1.2, speedZ: 0 }
      );
      disposables.push(domeGeom);
    } else if (archetype === 'approvals') {
      // High Council Tri-Crystal Tribunal
      const triGroup = new THREE.Group();
      for (let i = 0; i < 3; i++) {
        const ang = (i * Math.PI * 2) / 3;
        const spire = createProtossPylon(
          { height: 1.35, crystalColor: primaryHex, baseRadius: 0.32, materials },
          disposables
        );
        spire.group.position.set(Math.cos(ang) * 1.28, -0.8, Math.sin(ang) * 1.28);
        triGroup.add(spire.group);
      }
      const apexGeom = new THREE.OctahedronGeometry(0.46, 0);
      const apex = new THREE.Mesh(apexGeom, crystalMat);
      apex.position.y = 0.72;
      root.add(triGroup, apex);
      spinners.push(
        { obj: triGroup, speedX: 0, speedY: 0.32, speedZ: 0 },
        { obj: apex, speedX: 0, speedY: -1.1, speedZ: 0 }
      );
      disposables.push(apexGeom);
    } else {
      // Observability Argus 3-Axis Gyroscope Lens
      const lensGeom = new THREE.IcosahedronGeometry(0.62, 0);
      const lens = new THREE.Mesh(lensGeom, crystalMat);
      const r1Geom = new THREE.TorusGeometry(1.15, 0.065, 10, 56);
      const r2Geom = new THREE.TorusGeometry(1.48, 0.06, 10, 56);
      const r3Geom = new THREE.TorusGeometry(1.78, 0.05, 10, 56);
      const r1 = new THREE.Mesh(r1Geom, materials.goldArmor);
      const r2 = new THREE.Mesh(r2Geom, materials.goldArmor);
      const r3 = new THREE.Mesh(r3Geom, materials.goldFiligree);
      root.add(lens, r1, r2, r3);
      spinners.push(
        { obj: lens, speedX: 0.4, speedY: 0.9, speedZ: 0 },
        { obj: r1, speedX: 0.75, speedY: 0.35, speedZ: 0 },
        { obj: r2, speedX: -0.45, speedY: 0.65, speedZ: 0.25 },
        { obj: r3, speedX: 0.25, speedY: -0.5, speedZ: -0.4 }
      );
      disposables.push(lensGeom, r1Geom, r2Geom, r3Geom);
    }

    let hoverTiltX = 0;
    let hoverTiltY = 0;
    const onMove = (e: PointerEvent) => {
      const rect = host.getBoundingClientRect();
      hoverTiltY = ((e.clientX - rect.left) / Math.max(rect.width, 1) - 0.5) * 0.85;
      hoverTiltX = ((e.clientY - rect.top) / Math.max(rect.height, 1) - 0.5) * 0.65;
    };
    const onLeave = () => {
      hoverTiltX = 0;
      hoverTiltY = 0;
    };
    host.addEventListener('pointermove', onMove);
    host.addEventListener('pointerleave', onLeave);

    let rafId = 0;
    const start = performance.now();
    const tick = (now: number) => {
      const t = (now - start) * 0.001;
      for (const s of spinners) {
        s.obj.rotation.x = t * s.speedX;
        s.obj.rotation.y = t * s.speedY;
        s.obj.rotation.z = t * s.speedZ;
      }
      root.rotation.x += (hoverTiltX - root.rotation.x) * 0.08;
      root.rotation.y += (hoverTiltY - root.rotation.y) * 0.08;

      renderer.render(scene, camera);
      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(tick);
      }
    };
    rafId = window.requestAnimationFrame(tick);

    return () => {
      window.cancelAnimationFrame(rafId);
      host.removeEventListener('pointermove', onMove);
      host.removeEventListener('pointerleave', onLeave);
      disposables.forEach((d) => d.dispose());
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, [archetype, alertMode]);

  return (
    <div
      ref={hostRef}
      className="three-relic-host"
      data-testid={`three-screen-relic-${archetype}`}
      aria-hidden="true"
    />
  );
}
