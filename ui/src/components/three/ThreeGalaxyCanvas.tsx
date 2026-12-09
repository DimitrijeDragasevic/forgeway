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
  type ProtossPylonHandle,
} from './protossPrimitives';

/**
 * Real-time 60fps Three.js WebGL 3D Deep-Space Protoss Fleet Vista:
 * Logarithmic Khalai gold & Khaydarin cyan spiral starfield, gilded orbital
 * astrolabe warp rings, and levitating sculpted Protoss Pylon Monoliths along
 * the viewport periphery with subtle pointer parallax.
 */
export function ThreeGalaxyCanvas() {
  const hostRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !isWebGLAvailable()) {
      return;
    }

    const reducedMotion = prefersReducedMotion();
    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({
        alpha: true,
        antialias: true,
        powerPreference: 'high-performance',
      });
    } catch {
      return;
    }

    const width = Math.max(host.clientWidth, window.innerWidth || 1280);
    const height = Math.max(host.clientHeight, window.innerHeight || 720);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-canvas-layer';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(58, width / height, 0.1, 240);
    camera.position.set(0, 6.5, 34);

    addProtossLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createProtossMaterialSet(disposables);

    // 1. 1,400-star logarithmic spiral galaxy in Khalai Gold & Khaydarin Cyan
    const starCount = 1400;
    const positions = new Float32Array(starCount * 3);
    const colors = new Float32Array(starCount * 3);
    const gold = new THREE.Color(PROTOSS_PALETTE.gold);
    const cyan = new THREE.Color(PROTOSS_PALETTE.cyan);
    const ice = new THREE.Color(PROTOSS_PALETTE.psionicIce);

    for (let i = 0; i < starCount; i++) {
      const arm = i % 3;
      const t = Math.pow(Math.random(), 0.72);
      const radius = 6 + t * 44;
      const angle = (arm * Math.PI * 2) / 3 + radius * 0.19 + (Math.random() - 0.5) * 0.9;
      const spreadY = (Math.random() - 0.5) * (2.4 + radius * 0.08);
      positions[i * 3] = Math.cos(angle) * radius;
      positions[i * 3 + 1] = spreadY;
      positions[i * 3 + 2] = Math.sin(angle) * radius - 16;

      const c = arm === 0 ? cyan : arm === 1 ? gold : ice;
      const mixed = c.clone().lerp(new THREE.Color(0xffffff), Math.random() * 0.3);
      colors[i * 3] = mixed.r;
      colors[i * 3 + 1] = mixed.g;
      colors[i * 3 + 2] = mixed.b;
    }

    const starGeom = new THREE.BufferGeometry();
    starGeom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    starGeom.setAttribute('color', new THREE.BufferAttribute(colors, 3));
    const starMat = new THREE.PointsMaterial({
      size: 0.3,
      vertexColors: true,
      transparent: true,
      opacity: 0.72,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const galaxyPoints = new THREE.Points(starGeom, starMat);
    galaxyPoints.rotation.x = 0.28;
    scene.add(galaxyPoints);
    disposables.push(starGeom, starMat);

    // 2. Sculptural Giant Gilded Warp Astrolabe Rings in Deep Space
    const ringGroup = new THREE.Group();
    const outerRingGeom = new THREE.TorusGeometry(21, 0.11, 10, 120);
    const outerRing = new THREE.Mesh(outerRingGeom, materials.goldFiligree);
    outerRing.rotation.set(1.15, 0.25, 0);
    ringGroup.add(outerRing);

    const innerRingGeom = new THREE.TorusGeometry(15.5, 0.075, 10, 100);
    const innerRingMat = new THREE.MeshBasicMaterial({
      color: PROTOSS_PALETTE.cyan,
      transparent: true,
      opacity: 0.28,
      blending: THREE.AdditiveBlending,
    });
    const innerRing = new THREE.Mesh(innerRingGeom, innerRingMat);
    innerRing.rotation.set(0.85, -0.45, 0.3);
    ringGroup.add(innerRing);
    ringGroup.position.set(11, 4, -20);
    scene.add(ringGroup);
    disposables.push(outerRingGeom, innerRingGeom, innerRingMat);

    // 3. Levitating Sculpted Protoss Pylon Monoliths along the far viewport edges
    const pylonCoords: Array<[number, number, number, number]> = [
      [-24, 6, -12, 1.55],
      [-21, -10, -16, 1.2],
      [25, 6, -14, 1.6],
      [21, -9, -11, 1.25],
    ];
    const pylons: Array<{ handle: ProtossPylonHandle; baseY: number; phase: number }> = [];
    pylonCoords.forEach(([x, y, z, scale], idx) => {
      const handle = createProtossPylon(
        {
          height: 2.2,
          crystalColor: idx % 2 === 0 ? PROTOSS_PALETTE.cyan : PROTOSS_PALETTE.gold,
          baseRadius: 0.55,
          finCount: 3,
          materials,
        },
        disposables
      );
      handle.group.position.set(x, y, z);
      handle.group.scale.setScalar(scale);
      scene.add(handle.group);
      pylons.push({ handle, baseY: y, phase: idx * 1.35 });
    });

    let pointerX = 0;
    let pointerY = 0;
    const onPointerMove = (e: PointerEvent) => {
      pointerX = (e.clientX / Math.max(window.innerWidth, 1) - 0.5) * 2;
      pointerY = (e.clientY / Math.max(window.innerHeight, 1) - 0.5) * 2;
    };
    window.addEventListener('pointermove', onPointerMove, { passive: true });

    const onResize = () => {
      const w = Math.max(host.clientWidth, window.innerWidth || 1280);
      const h = Math.max(host.clientHeight, window.innerHeight || 720);
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
    };
    window.addEventListener('resize', onResize);

    let rafId = 0;
    const start = performance.now();
    const renderFrame = (now: number) => {
      const t = (now - start) * 0.001;
      galaxyPoints.rotation.y = t * 0.04;
      outerRing.rotation.z = t * 0.08;
      innerRing.rotation.z = -t * 0.13;
      innerRing.rotation.x = 0.85 + Math.sin(t * 0.35) * 0.11;

      for (const p of pylons) {
        p.handle.group.rotation.y = t * 0.3 + p.phase;
        p.handle.crystal.rotation.y = -t * 0.85 + p.phase;
        p.handle.group.position.y = p.baseY + Math.sin(t * 0.85 + p.phase) * 0.75;
      }

      camera.position.x += (pointerX * 2.4 - camera.position.x) * 0.03;
      camera.position.y += (6.5 - pointerY * 1.5 - camera.position.y) * 0.03;
      camera.lookAt(0, 0, -10);

      renderer.render(scene, camera);
      if (!reducedMotion) {
        rafId = window.requestAnimationFrame(renderFrame);
      }
    };
    rafId = window.requestAnimationFrame(renderFrame);

    return () => {
      window.cancelAnimationFrame(rafId);
      window.removeEventListener('pointermove', onPointerMove);
      window.removeEventListener('resize', onResize);
      disposables.forEach((d) => d.dispose());
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, []);

  return <div ref={hostRef} className="three-galaxy-host" data-testid="three-galaxy-canvas" />;
}
