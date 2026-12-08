import { useEffect, useRef } from 'react';
import * as THREE from 'three';

/**
 * Real-time 60fps Three.js WebGL 3D Deep-Space Galaxy Spiral, Floating Alien
 * Protoss Crystal Pylons, and Orbital Warp Rings with subtle pointer parallax.
 * Safely no-ops in headless / JSDOM environments without WebGL.
 */
export function ThreeGalaxyCanvas() {
  const hostRef = useRef<HTMLDivElement | null>(null);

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

    // 1. 1,600-star logarithmic spiral galaxy in Khalai Gold, Psionic Cyan & Void Violet
    const starCount = 1600;
    const positions = new Float32Array(starCount * 3);
    const colors = new Float32Array(starCount * 3);
    const gold = new THREE.Color(0xf5c518);
    const cyan = new THREE.Color(0x00e5ff);
    const violet = new THREE.Color(0xa855f7);

    for (let i = 0; i < starCount; i++) {
      const arm = i % 3;
      const t = Math.pow(Math.random(), 0.72);
      const radius = 6 + t * 44;
      const angle = (arm * Math.PI * 2) / 3 + radius * 0.19 + (Math.random() - 0.5) * 0.9;
      const spreadY = (Math.random() - 0.5) * (2.6 + radius * 0.08);
      positions[i * 3] = Math.cos(angle) * radius;
      positions[i * 3 + 1] = spreadY;
      positions[i * 3 + 2] = Math.sin(angle) * radius - 14;

      const c = arm === 0 ? cyan : arm === 1 ? gold : violet;
      const mixed = c.clone().lerp(new THREE.Color(0xffffff), Math.random() * 0.35);
      colors[i * 3] = mixed.r;
      colors[i * 3 + 1] = mixed.g;
      colors[i * 3 + 2] = mixed.b;
    }

    const starGeom = new THREE.BufferGeometry();
    starGeom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    starGeom.setAttribute('color', new THREE.BufferAttribute(colors, 3));
    const starMat = new THREE.PointsMaterial({
      size: 0.32,
      vertexColors: true,
      transparent: true,
      opacity: 0.78,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const galaxyPoints = new THREE.Points(starGeom, starMat);
    galaxyPoints.rotation.x = 0.28;
    scene.add(galaxyPoints);

    // 2. Sculptural Giant Curved Warp Rings in Deep Space
    const ringGroup = new THREE.Group();
    const outerRingGeom = new THREE.TorusGeometry(21, 0.09, 12, 120);
    const outerRingMat = new THREE.MeshBasicMaterial({
      color: 0xf5c518,
      transparent: true,
      opacity: 0.28,
      blending: THREE.AdditiveBlending,
    });
    const outerRing = new THREE.Mesh(outerRingGeom, outerRingMat);
    outerRing.rotation.set(1.15, 0.25, 0);
    ringGroup.add(outerRing);

    const innerRingGeom = new THREE.TorusGeometry(15.5, 0.07, 12, 100);
    const innerRingMat = new THREE.MeshBasicMaterial({
      color: 0x00e5ff,
      transparent: true,
      opacity: 0.32,
      blending: THREE.AdditiveBlending,
    });
    const innerRing = new THREE.Mesh(innerRingGeom, innerRingMat);
    innerRing.rotation.set(0.85, -0.45, 0.3);
    ringGroup.add(innerRing);
    ringGroup.position.set(11, 4, -18);
    scene.add(ringGroup);

    // 3. Levitating 3D Alien Protoss Crystal Monolith Shards along the periphery
    const pylonGroup = new THREE.Group();
    const pylonCoords: Array<[number, number, number, number]> = [
      [-22, 8, -12, 1.35],
      [-18, -9, -16, 1.05],
      [23, 7, -14, 1.45],
      [19, -8, -10, 1.1],
      [-11, 13, -24, 0.9],
      [12, -12, -22, 0.95],
    ];
    const pylonGeom = new THREE.OctahedronGeometry(1.1, 0);
    const pylonCoreMat = new THREE.MeshBasicMaterial({
      color: 0x00e5ff,
      transparent: true,
      opacity: 0.24,
      blending: THREE.AdditiveBlending,
    });
    const pylonWireMat = new THREE.MeshBasicMaterial({
      color: 0xf5c518,
      wireframe: true,
      transparent: true,
      opacity: 0.48,
    });

    const pylons: Array<{ mesh: THREE.Group; baseY: number; phase: number }> = [];
    pylonCoords.forEach(([x, y, z, scale], idx) => {
      const g = new THREE.Group();
      const core = new THREE.Mesh(pylonGeom, pylonCoreMat);
      core.scale.set(0.7, 1.9, 0.7);
      const wire = new THREE.Mesh(pylonGeom, pylonWireMat);
      wire.scale.set(0.82, 2.08, 0.82);
      g.add(core, wire);
      g.position.set(x, y, z);
      g.scale.setScalar(scale);
      pylonGroup.add(g);
      pylons.push({ mesh: g, baseY: y, phase: idx * 1.15 });
    });
    scene.add(pylonGroup);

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
      galaxyPoints.rotation.y = t * 0.045;
      outerRing.rotation.z = t * 0.09;
      innerRing.rotation.z = -t * 0.14;
      innerRing.rotation.x = 0.85 + Math.sin(t * 0.35) * 0.12;

      for (const p of pylons) {
        p.mesh.rotation.y = t * 0.45 + p.phase;
        p.mesh.position.y = p.baseY + Math.sin(t * 0.9 + p.phase) * 0.85;
      }

      camera.position.x += (pointerX * 2.8 - camera.position.x) * 0.03;
      camera.position.y += (6.5 - pointerY * 1.8 - camera.position.y) * 0.03;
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
      starGeom.dispose();
      starMat.dispose();
      outerRingGeom.dispose();
      outerRingMat.dispose();
      innerRingGeom.dispose();
      innerRingMat.dispose();
      pylonGeom.dispose();
      pylonCoreMat.dispose();
      pylonWireMat.dispose();
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, []);

  return <div ref={hostRef} className="three-galaxy-host" data-testid="three-galaxy-canvas" />;
}
