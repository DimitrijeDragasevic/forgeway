import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  APPLE_OPTICAL_PALETTE,
  createAppleMaterialSet,
  createAppleStudioLighting,
  isWebGLAvailable,
  prefersStaticMotion,
  type Disposable,
} from './appleOpticalPrimitives';

interface ThreeNexusCoreProps {
  alertMode?: boolean;
}

/**
 * Compact 56x56 Apple Optical Lens & Precision Gimbal Jewel.
 * An anodized-titanium outer precision bezel ring cradling an articulating
 * brushed-aluminum gimbal and refractive MeshPhysicalMaterial rounded torus-prism
 * core. Glows calm Optical Cyan / Empirical Emerald normally and shifts cleanly
 * to Apple System Red when `alertMode` is active, with smooth hover parallax tilt.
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

    const staticMotion = prefersStaticMotion();
    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({ alpha: true, antialias: true });
    } catch {
      return;
    }

    const measureSize = () => {
      const w = host.clientWidth;
      return w > 0 ? Math.min(112, Math.max(44, w)) : 56;
    };
    const initialSize = measureSize();
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(initialSize, initialSize);
    renderer.domElement.className = 'three-nexus-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(38, 1, 0.1, 30);
    camera.position.set(0, 0, 5.5);

    createAppleStudioLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createAppleMaterialSet(disposables);

    const root = new THREE.Group();
    scene.add(root);

    // 1. Anodized-Titanium Outer Precision Bezel Ring + Brushed Aluminum Lip
    const outerBezelGroup = new THREE.Group();
    const bezelGeom = new THREE.TorusGeometry(1.66, 0.125, 22, 72);
    const bezelMesh = new THREE.Mesh(bezelGeom, materials.anodizedTitanium);
    outerBezelGroup.add(bezelMesh);

    const retainingLipGeom = new THREE.TorusGeometry(1.52, 0.032, 14, 72);
    const retainingLip = new THREE.Mesh(retainingLipGeom, materials.machinedAluminum);
    outerBezelGroup.add(retainingLip);

    // 4 Cardinal Micro-Gimbal Pivot Pins
    const pinGeom = new THREE.CylinderGeometry(0.038, 0.038, 0.22, 14);
    for (let i = 0; i < 4; i++) {
      const angle = (i * Math.PI) / 2;
      const pin = new THREE.Mesh(pinGeom, materials.machinedAluminum);
      pin.position.set(Math.cos(angle) * 1.42, Math.sin(angle) * 1.42, 0);
      pin.rotation.z = angle + Math.PI / 2;
      outerBezelGroup.add(pin);
    }
    outerBezelGroup.rotation.x = 0.22;
    outerBezelGroup.rotation.y = -0.18;
    root.add(outerBezelGroup);

    // 2. Articulating Inner Brushed-Silver Precision Gimbal Ring
    const gimbalGeom = new THREE.TorusGeometry(1.24, 0.042, 16, 64);
    const gimbalRing = new THREE.Mesh(gimbalGeom, materials.machinedAluminum);
    root.add(gimbalRing);

    // 3. Refractive Rounded Torus-Prism Core + Biconvex Singlet Optical Lens
    const prismGroup = new THREE.Group();
    const torusPrismGeom = new THREE.TorusGeometry(0.72, 0.25, 28, 64);
    const torusPrismMat = new THREE.MeshPhysicalMaterial({
      color: APPLE_OPTICAL_PALETTE.opticalCyan,
      emissive: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      emissiveIntensity: 0.34,
      metalness: 0.05,
      roughness: 0.06,
      clearcoat: 1.0,
      clearcoatRoughness: 0.04,
      reflectivity: 0.98,
      ior: 1.54,
      transparent: true,
      opacity: 0.78,
    });
    const torusPrism = new THREE.Mesh(torusPrismGeom, torusPrismMat);
    prismGroup.add(torusPrism);

    // Central Biconvex Optical Lens
    const singletGeom = new THREE.SphereGeometry(0.46, 28, 22);
    const singletLens = new THREE.Mesh(singletGeom, materials.opticalGlass);
    singletLens.scale.set(1.0, 1.0, 0.46);
    prismGroup.add(singletLens);

    // Coherent Inner Optical Filament Ring & Core Jewel
    const coreJewelGeom = new THREE.SphereGeometry(0.24, 24, 20);
    const coreJewelMat = new THREE.MeshStandardMaterial({
      color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      emissive: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      emissiveIntensity: 0.92,
      metalness: 0.1,
      roughness: 0.14,
    });
    const coreJewel = new THREE.Mesh(coreJewelGeom, coreJewelMat);
    prismGroup.add(coreJewel);

    const filamentRingGeom = new THREE.TorusGeometry(0.72, 0.036, 12, 64);
    const filamentRingMat = new THREE.MeshBasicMaterial({
      color: APPLE_OPTICAL_PALETTE.opticalCyan,
      transparent: true,
      opacity: 0.76,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const filamentRing = new THREE.Mesh(filamentRingGeom, filamentRingMat);
    prismGroup.add(filamentRing);

    root.add(prismGroup);

    disposables.push(
      bezelGeom,
      retainingLipGeom,
      pinGeom,
      gimbalGeom,
      torusPrismGeom,
      torusPrismMat,
      singletGeom,
      coreJewelGeom,
      coreJewelMat,
      filamentRingGeom,
      filamentRingMat
    );

    let tiltX = 0;
    let tiltY = 0;
    let hoverEnergy = 0;

    const applyPose = (t: number) => {
      const isAlert = alertRef.current;
      const primaryHex = isAlert
        ? APPLE_OPTICAL_PALETTE.systemRed
        : APPLE_OPTICAL_PALETTE.opticalCyan;
      const coreHex = isAlert
        ? APPLE_OPTICAL_PALETTE.systemRed
        : APPLE_OPTICAL_PALETTE.empiricalEmerald;

      torusPrismMat.color.setHex(primaryHex);
      torusPrismMat.emissive.setHex(coreHex);
      torusPrismMat.emissiveIntensity = (isAlert ? 0.52 : 0.32) + hoverEnergy * 0.16;

      coreJewelMat.color.setHex(coreHex);
      coreJewelMat.emissive.setHex(coreHex);
      filamentRingMat.color.setHex(primaryHex);

      const rate = isAlert ? 1.45 : 1.0;
      gimbalRing.rotation.x = 0.58 + Math.sin(t * 0.75 * rate) * 0.34;
      gimbalRing.rotation.y = t * 0.42 * rate;

      prismGroup.rotation.x = -0.32 + Math.cos(t * 0.65 * rate) * 0.22;
      prismGroup.rotation.y = t * 0.62 * rate;
      outerBezelGroup.rotation.z = t * 0.14 * rate;

      root.rotation.x += (tiltX - root.rotation.x) * 0.1;
      root.rotation.y += (tiltY - root.rotation.y) * 0.1;
    };

    const onMove = (e: PointerEvent) => {
      const rect = host.getBoundingClientRect();
      tiltY = ((e.clientX - rect.left) / Math.max(rect.width, 1) - 0.5) * 0.72;
      tiltX = ((e.clientY - rect.top) / Math.max(rect.height, 1) - 0.5) * 0.72;
      hoverEnergy = 1;
      if (staticMotion) {
        root.rotation.x = tiltX;
        root.rotation.y = tiltY;
        applyPose(0.8);
        renderer.render(scene, camera);
      }
    };

    const onLeave = () => {
      tiltX = 0;
      tiltY = 0;
      hoverEnergy = 0;
      if (staticMotion) {
        root.rotation.x = 0;
        root.rotation.y = 0;
        applyPose(0.8);
        renderer.render(scene, camera);
      }
    };

    const onResize = () => {
      const next = measureSize();
      renderer.setSize(next, next);
      if (staticMotion) {
        renderer.render(scene, camera);
      }
    };

    host.addEventListener('pointermove', onMove);
    host.addEventListener('pointerleave', onLeave);
    window.addEventListener('resize', onResize);

    // Render deterministic initial keyframe immediately
    applyPose(0.8);
    renderer.render(scene, camera);

    let rafId = 0;
    if (!staticMotion) {
      const start = performance.now();
      const renderFrame = (now: number) => {
        const t = 0.8 + (now - start) * 0.001;
        applyPose(t);
        renderer.render(scene, camera);
        rafId = window.requestAnimationFrame(renderFrame);
      };
      rafId = window.requestAnimationFrame(renderFrame);
    }

    return () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
      }
      host.removeEventListener('pointermove', onMove);
      host.removeEventListener('pointerleave', onLeave);
      window.removeEventListener('resize', onResize);
      disposables.forEach((d) => d.dispose());
      renderer.dispose();
      if (renderer.domElement.parentNode === host) {
        host.removeChild(renderer.domElement);
      }
    };
  }, [alertMode]);

  return <div ref={hostRef} className="three-nexus-host" data-testid="three-nexus-core" />;
}
