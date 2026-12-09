import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  addProtossLighting,
  createProtossMaterialSet,
  isWebGLAvailable,
  prefersReducedMotion,
  PROTOSS_PALETTE,
  type Disposable,
} from './protossPrimitives';

interface ThreeNexusCoreProps {
  alertMode?: boolean;
}

/**
 * Interactive real-time 60fps Three.js 3D StarCraft Protoss Khaydarin Nexus Core
 * with textured brushed-gold armor gyroscope rings, faceted plasma crystal,
 * and Nano Banana Sovereign Seal aura. Hovering tilts and energizes the core.
 */
export function ThreeNexusCore({ alertMode = false }: ThreeNexusCoreProps) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const alertRef = useRef(alertMode);
  alertRef.current = alertMode;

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

    const size = 112;
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(size, size);
    renderer.domElement.className = 'three-nexus-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(42, 1, 0.1, 40);
    camera.position.set(0, 0, 5.4);

    addProtossLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);

    const root = new THREE.Group();
    scene.add(root);

    // Core Khaydarin Crystal (faceted diamond octahedron)
    const coreGeom = new THREE.OctahedronGeometry(0.92, 0);
    const coreMat = new THREE.MeshStandardMaterial({
      color: PROTOSS_PALETTE.cyan,
      emissive: 0x00b8d4,
      emissiveIntensity: 0.95,
      metalness: 0.22,
      roughness: 0.1,
      transparent: true,
      opacity: 0.92,
    });
    const coreMesh = new THREE.Mesh(coreGeom, coreMat);
    coreMesh.scale.set(0.82, 1.32, 0.82);
    root.add(coreMesh);

    // Faceted outer holographic plasma cage
    const cageGeom = new THREE.OctahedronGeometry(1.18, 0);
    const cageMat = new THREE.MeshBasicMaterial({
      color: PROTOSS_PALETTE.psionicIce,
      wireframe: true,
      transparent: true,
      opacity: 0.4,
      blending: THREE.AdditiveBlending,
    });
    const cageMesh = new THREE.Mesh(cageGeom, cageMat);
    cageMesh.scale.set(0.88, 1.38, 0.88);
    root.add(cageMesh);

    // Sculpted Brushed-Gold Armor Gyroscope Rings (textured with Protoss filigree)
    const ring1Geom = new THREE.TorusGeometry(1.52, 0.085, 12, 64);
    const ring1 = new THREE.Mesh(ring1Geom, materials.goldArmor);
    root.add(ring1);

    const ring2Geom = new THREE.TorusGeometry(1.82, 0.042, 10, 72);
    const ring2Mat = new THREE.MeshBasicMaterial({
      color: PROTOSS_PALETTE.cyan,
      transparent: true,
      opacity: 0.72,
      blending: THREE.AdditiveBlending,
    });
    const ring2 = new THREE.Mesh(ring2Geom, ring2Mat);
    root.add(ring2);

    const ring3Geom = new THREE.TorusGeometry(2.04, 0.048, 8, 6);
    const ring3 = new THREE.Mesh(ring3Geom, materials.goldArmor);
    root.add(ring3);

    // Orbiting Quantum Spark Motes
    const moteCount = 96;
    const motePos = new Float32Array(moteCount * 3);
    for (let i = 0; i < moteCount; i++) {
      const phi = Math.acos(1 - (2 * (i + 0.5)) / moteCount);
      const theta = Math.PI * (1 + Math.sqrt(5)) * i;
      const r = 1.45 + (i % 5) * 0.16;
      motePos[i * 3] = Math.sin(phi) * Math.cos(theta) * r;
      motePos[i * 3 + 1] = Math.cos(phi) * r;
      motePos[i * 3 + 2] = Math.sin(phi) * Math.sin(theta) * r;
    }
    const moteGeom = new THREE.BufferGeometry();
    moteGeom.setAttribute('position', new THREE.BufferAttribute(motePos, 3));
    const moteMat = new THREE.PointsMaterial({
      color: PROTOSS_PALETTE.psionicIce,
      size: 0.075,
      transparent: true,
      opacity: 0.85,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const motes = new THREE.Points(moteGeom, moteMat);
    root.add(motes);

    disposables.push(
      coreGeom,
      coreMat,
      cageGeom,
      cageMat,
      ring1Geom,
      ring2Geom,
      ring2Mat,
      ring3Geom,
      moteGeom,
      moteMat
    );

    let hoverBoost = 0;
    let tiltX = 0;
    let tiltY = 0;
    const onMove = (e: PointerEvent) => {
      const rect = host.getBoundingClientRect();
      tiltY = ((e.clientX - rect.left) / Math.max(rect.width, 1) - 0.5) * 0.9;
      tiltX = ((e.clientY - rect.top) / Math.max(rect.height, 1) - 0.5) * 0.9;
      hoverBoost = 1;
    };
    const onLeave = () => {
      hoverBoost = 0;
      tiltX = 0;
      tiltY = 0;
    };
    host.addEventListener('pointermove', onMove);
    host.addEventListener('pointerleave', onLeave);

    let rafId = 0;
    const start = performance.now();
    const renderFrame = (now: number) => {
      const t = (now - start) * 0.001;
      const isAlert = alertRef.current;
      const speed = (isAlert ? 2.1 : 1.0) + hoverBoost * 0.85;

      const targetHex = isAlert ? PROTOSS_PALETTE.crimson : PROTOSS_PALETTE.cyan;
      coreMat.color.setHex(targetHex);
      coreMat.emissive.setHex(isAlert ? 0xc8102e : 0x00b8d4);
      ring2Mat.color.setHex(targetHex);
      moteMat.color.setHex(isAlert ? 0xff7b94 : PROTOSS_PALETTE.psionicIce);

      coreMesh.rotation.y = t * 0.85 * speed;
      coreMesh.rotation.x = Math.sin(t * 0.9) * 0.18;
      cageMesh.rotation.y = -t * 0.55 * speed;

      ring1.rotation.x = 0.72 + t * 0.52 * speed;
      ring1.rotation.y = t * 0.35 * speed;
      ring2.rotation.x = -0.65 - t * 0.68 * speed;
      ring2.rotation.z = t * 0.45 * speed;
      ring3.rotation.y = -t * 0.65 * speed;
      ring3.rotation.x = 1.1 + Math.cos(t * 0.7) * 0.25;

      motes.rotation.y = t * 0.42 * speed;
      motes.rotation.x = t * 0.18;

      root.rotation.x += (tiltX - root.rotation.x) * 0.08;
      root.rotation.y += (tiltY - root.rotation.y) * 0.08;

      renderer.render(scene, camera);
      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(renderFrame);
      }
    };
    rafId = window.requestAnimationFrame(renderFrame);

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
  }, []);

  return (
    <div ref={hostRef} className="three-nexus-host" data-testid="three-nexus-core">
      <img
        src="/holo/protoss-sovereign-seal.jpg"
        alt=""
        className="three-nexus-aura"
        aria-hidden="true"
        decoding="async"
      />
    </div>
  );
}
