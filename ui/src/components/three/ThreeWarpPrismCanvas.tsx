import { useEffect, useRef } from 'react';
import * as THREE from 'three';

/**
 * Real-time 60fps Three.js WebGL 3D Alien Phase-Prism Fork Matrix:
 * Left spinning golden-cyan Phase-Prism firing three curved streams of glowing
 * plasma particles into three hovering crystal fork monoliths (Base-A, Base-B, Candidate).
 */
export function ThreeWarpPrismCanvas() {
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
    camera.position.set(0, 0.6, 13.5);

    // Phase-Prism on the left
    const prismGroup = new THREE.Group();
    const prismGeom = new THREE.CylinderGeometry(0.15, 1.35, 1.9, 3, 1);
    const prismMat = new THREE.MeshBasicMaterial({
      color: 0x00e5ff,
      wireframe: true,
      transparent: true,
      opacity: 0.42,
      blending: THREE.AdditiveBlending,
    });
    const prismMesh = new THREE.Mesh(prismGeom, prismMat);
    prismMesh.rotation.z = -Math.PI / 2;

    const prismRingGeom = new THREE.TorusGeometry(1.75, 0.04, 12, 72);
    const prismRingMat = new THREE.MeshBasicMaterial({
      color: 0xf5c518,
      transparent: true,
      opacity: 0.48,
      blending: THREE.AdditiveBlending,
    });
    const prismRing = new THREE.Mesh(prismRingGeom, prismRingMat);
    prismRing.rotation.y = Math.PI / 2.2;
    prismGroup.add(prismMesh, prismRing);
    prismGroup.position.set(-5.8, 0, 0);
    scene.add(prismGroup);

    // Three floating 3D crystal monoliths on the right (Base-A, Base-B, Candidate)
    const targetYs = [2.45, 0, -2.45];
    const nodeGeom = new THREE.OctahedronGeometry(0.72, 0);
    const nodeGoldMat = new THREE.MeshBasicMaterial({
      color: 0xf5c518,
      wireframe: true,
      transparent: true,
      opacity: 0.45,
      blending: THREE.AdditiveBlending,
    });
    const nodeCyanMat = new THREE.MeshBasicMaterial({
      color: 0x00e5ff,
      wireframe: true,
      transparent: true,
      opacity: 0.65,
      blending: THREE.AdditiveBlending,
    });

    const targetNodes: THREE.Mesh[] = targetYs.map((y, idx) => {
      const m = new THREE.Mesh(nodeGeom, idx === 2 ? nodeCyanMat : nodeGoldMat);
      m.scale.set(0.72, 1.45, 0.72);
      m.position.set(5.4, y, 0);
      scene.add(m);
      return m;
    });

    // 210 Streaming 3D Plasma Particles along 3 curved Bezier arcs
    const perBeam = 70;
    const total = perBeam * 3;
    const pPositions = new Float32Array(total * 3);
    const pColors = new Float32Array(total * 3);
    const pPhases = new Float32Array(total);
    const cGold = new THREE.Color(0xf5c518);
    const cCyan = new THREE.Color(0x00e5ff);

    for (let i = 0; i < total; i++) {
      pPhases[i] = (i % perBeam) / perBeam;
      const beamIdx = Math.floor(i / perBeam);
      const col = beamIdx === 2 ? cCyan : cGold.clone().lerp(cCyan, 0.35);
      pColors[i * 3] = col.r;
      pColors[i * 3 + 1] = col.g;
      pColors[i * 3 + 2] = col.b;
    }

    const pGeom = new THREE.BufferGeometry();
    pGeom.setAttribute('position', new THREE.BufferAttribute(pPositions, 3));
    pGeom.setAttribute('color', new THREE.BufferAttribute(pColors, 3));
    const pMat = new THREE.PointsMaterial({
      size: 0.16,
      vertexColors: true,
      transparent: true,
      opacity: 0.85,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const beamParticles = new THREE.Points(pGeom, pMat);
    scene.add(beamParticles);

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
      prismMesh.rotation.x = t * 0.7;
      prismRing.rotation.z = -t * 0.65;

      targetNodes.forEach((node, idx) => {
        node.rotation.y = t * (0.6 + idx * 0.18);
        node.position.y = targetYs[idx] + Math.sin(t * 1.4 + idx * 1.3) * 0.18;
      });

      const posAttr = pGeom.getAttribute('position') as THREE.BufferAttribute;
      for (let i = 0; i < total; i++) {
        const beamIdx = Math.floor(i / perBeam);
        const u = (pPhases[i] + t * (beamIdx === 2 ? 0.42 : 0.31)) % 1;
        const x = -5.2 + u * 10.6;
        const targetY = targetYs[beamIdx];
        const y = targetY * (3 * u * u - 2 * u * u * u) + Math.sin(u * Math.PI * 3 + t * 3 + i) * 0.14;
        const z = Math.cos(u * Math.PI * 2 + t * 2 + i) * 0.32;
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
      prismGeom.dispose();
      prismMat.dispose();
      prismRingGeom.dispose();
      prismRingMat.dispose();
      nodeGeom.dispose();
      nodeGoldMat.dispose();
      nodeCyanMat.dispose();
      pGeom.dispose();
      pMat.dispose();
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, []);

  return <div ref={hostRef} className="three-prism-host" data-testid="three-warp-prism" />;
}
