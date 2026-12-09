import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  addProtossLighting,
  createPhasePrismVessel,
  createProtossMaterialSet,
  createProtossPylon,
  isWebGLAvailable,
  prefersReducedMotion,
  PROTOSS_PALETTE,
  type Disposable,
} from './protossPrimitives';

/**
 * Real-time 60fps Three.js WebGL 3D StarCraft Protoss Phase-Prism Fork Matrix:
 * Sculpted golden-armored Protoss Phase-Prism vessel firing three psionic Khala
 * plasma streams into three levitating Protoss Pylon Fork Monoliths
 * (Base-A, Base-B, Candidate).
 */
export function ThreeWarpPrismCanvas() {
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

    const width = Math.max(host.clientWidth, 860);
    const height = Math.max(host.clientHeight, 300);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-prism-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(42, width / height, 0.1, 80);
    camera.position.set(0, 0.65, 13.5);

    addProtossLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);

    // Sculpted 3D Protoss Phase-Prism Vessel on the left
    const prism = createPhasePrismVessel(materials, disposables);
    prism.group.position.set(-5.7, 0, 0);
    prism.group.scale.setScalar(0.95);
    scene.add(prism.group);

    // Three Sculpted Protoss Pylon Fork Monoliths on the right (Base-A, Base-B, Candidate)
    const targetYs = [2.2, 0, -2.2];
    const targetPylons = targetYs.map((y, idx) => {
      const pylon = createProtossPylon(
        {
          height: idx === 2 ? 1.55 : 1.3,
          crystalColor: idx === 2 ? PROTOSS_PALETTE.cyan : PROTOSS_PALETTE.gold,
          baseRadius: 0.34,
          focused: idx === 2,
          finCount: 3,
          materials,
        },
        disposables
      );
      pylon.group.position.set(5.35, y - 0.72, 0);
      scene.add(pylon.group);
      return pylon;
    });

    // 210 Streaming 3D Psionic Warp Particles along 3 curved Bezier arcs
    const perBeam = 70;
    const total = perBeam * 3;
    const pPositions = new Float32Array(total * 3);
    const pColors = new Float32Array(total * 3);
    const pPhases = new Float32Array(total);
    const cGold = new THREE.Color(PROTOSS_PALETTE.gold);
    const cCyan = new THREE.Color(PROTOSS_PALETTE.cyan);

    for (let i = 0; i < total; i++) {
      pPhases[i] = (i % perBeam) / perBeam;
      const beamIdx = Math.floor(i / perBeam);
      const col = beamIdx === 2 ? cCyan : cGold.clone().lerp(cCyan, 0.28);
      pColors[i * 3] = col.r;
      pColors[i * 3 + 1] = col.g;
      pColors[i * 3 + 2] = col.b;
    }

    const pGeom = new THREE.BufferGeometry();
    pGeom.setAttribute('position', new THREE.BufferAttribute(pPositions, 3));
    pGeom.setAttribute('color', new THREE.BufferAttribute(pColors, 3));
    const pMat = new THREE.PointsMaterial({
      size: 0.17,
      vertexColors: true,
      transparent: true,
      opacity: 0.9,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const beamParticles = new THREE.Points(pGeom, pMat);
    scene.add(beamParticles);
    disposables.push(pGeom, pMat);

    const onResize = () => {
      const w = Math.max(host.clientWidth, 400);
      const h = Math.max(host.clientHeight, 260);
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
    };
    window.addEventListener('resize', onResize);

    let rafId = 0;
    const start = performance.now();
    const renderFrame = (now: number) => {
      const t = (now - start) * 0.001;
      prism.crystal.rotation.x = t * 1.1;
      prism.ring.rotation.z = -t * 0.65;
      prism.group.position.y = Math.sin(t * 1.1) * 0.14;

      targetPylons.forEach((pylon, idx) => {
        pylon.crystal.rotation.y = t * (0.85 + idx * 0.22);
        pylon.group.position.y = targetYs[idx] - 0.72 + Math.sin(t * 1.4 + idx * 1.3) * 0.14;
      });

      const posAttr = pGeom.getAttribute('position') as THREE.BufferAttribute;
      for (let i = 0; i < total; i++) {
        const beamIdx = Math.floor(i / perBeam);
        const u = (pPhases[i] + t * (beamIdx === 2 ? 0.42 : 0.31)) % 1;
        const x = -4.9 + u * 10.2;
        const targetY = targetYs[beamIdx];
        const y = targetY * (3 * u * u - 2 * u * u * u) + Math.sin(u * Math.PI * 3 + t * 3 + i) * 0.12;
        const z = Math.cos(u * Math.PI * 2 + t * 2 + i) * 0.28;
        posAttr.setXYZ(i, x, y, z);
      }
      posAttr.needsUpdate = true;

      renderer.render(scene, camera);
      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(renderFrame);
      }
    };
    rafId = window.requestAnimationFrame(renderFrame);

    return () => {
      window.cancelAnimationFrame(rafId);
      window.removeEventListener('resize', onResize);
      disposables.forEach((d) => d.dispose());
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, []);

  return <div ref={hostRef} className="three-prism-host" data-testid="three-warp-prism" />;
}
