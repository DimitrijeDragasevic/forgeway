import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  isWebGLAvailable,
  prefersReducedMotion,
  PROTOSS_PALETTE,
  type Disposable,
} from './protossPrimitives';

/**
 * Calm, minimalist 60fps Three.js deep-space starfield dust in Khalai Gold &
 * Khaydarin Cyan. Zero distracting background 3D pylons or rings behind UI text.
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
        antialias: false,
        powerPreference: 'high-performance',
      });
    } catch {
      return;
    }

    const width = Math.max(host.clientWidth, window.innerWidth || 1280);
    const height = Math.max(host.clientHeight, window.innerHeight || 720);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 1.5));
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-canvas-layer';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(55, width / height, 0.1, 200);
    camera.position.set(0, 4, 36);

    const disposables: Disposable[] = [];
    const starCount = 420;
    const positions = new Float32Array(starCount * 3);
    const colors = new Float32Array(starCount * 3);
    const gold = new THREE.Color(PROTOSS_PALETTE.gold);
    const cyan = new THREE.Color(PROTOSS_PALETTE.cyan);

    for (let i = 0; i < starCount; i++) {
      positions[i * 3] = (Math.random() - 0.5) * 95;
      positions[i * 3 + 1] = (Math.random() - 0.5) * 55;
      positions[i * 3 + 2] = -10 - Math.random() * 40;

      const c = i % 3 === 0 ? gold : cyan;
      colors[i * 3] = c.r;
      colors[i * 3 + 1] = c.g;
      colors[i * 3 + 2] = c.b;
    }

    const starGeom = new THREE.BufferGeometry();
    starGeom.setAttribute('position', new THREE.BufferAttribute(positions, 3));
    starGeom.setAttribute('color', new THREE.BufferAttribute(colors, 3));
    const starMat = new THREE.PointsMaterial({
      size: 0.22,
      vertexColors: true,
      transparent: true,
      opacity: 0.32,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const stars = new THREE.Points(starGeom, starMat);
    scene.add(stars);
    disposables.push(starGeom, starMat);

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
      stars.rotation.y = t * 0.012;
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

  return <div ref={hostRef} className="three-galaxy-host" data-testid="three-galaxy-canvas" />;
}
