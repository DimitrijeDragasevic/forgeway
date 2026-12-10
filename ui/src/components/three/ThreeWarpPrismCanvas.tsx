import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  APPLE_OPTICAL_PALETTE,
  createAppleMaterialSet,
  createAppleStudioLighting,
  createOpticalWaveguide,
  isWebGLAvailable,
  prefersStaticMotion,
  type Disposable,
} from './appleOpticalPrimitives';

/**
 * 3D Tri-Fork Optical Beam-Splitting Prism Stage.
 *
 * Visualizes Makefast's core empirical physics with Apple hardware restraint:
 * 1 incoming warm frosted-white CoW snapshot beam enters a translucent clearcoat
 * triangular optical prism (`CylinderGeometry(0.85, 0.85, 0.9, 3)`), refracting
 * into 3 coherent parallel fiber-optic waveguides (`Base-A` & `Base-B` in
 * silver-cyan, `Candidate` in empirical emerald) that converge into a precision
 * biconvex verification lens.
 */
export function ThreeWarpPrismCanvas() {
  const hostRef = useRef<HTMLDivElement | null>(null);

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

    const width = Math.max(host.clientWidth, 860);
    const height = Math.max(host.clientHeight, 300);
    renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-prism-webgl';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.PerspectiveCamera(38, width / height, 0.1, 80);
    camera.position.set(0, 0.45, 13.6);
    camera.lookAt(0, 0, 0);

    createAppleStudioLighting(scene);

    const disposables: Disposable[] = [];
    const materials = createAppleMaterialSet(disposables);

    // 1. Left Snapshot Collimator Aperture + Incoming Golden-White Beam
    const collimatorGroup = new THREE.Group();
    collimatorGroup.position.set(-6.15, 0, 0);

    const barrelGeom = new THREE.CylinderGeometry(0.32, 0.36, 0.56, 32);
    barrelGeom.rotateZ(Math.PI / 2);
    const barrel = new THREE.Mesh(barrelGeom, materials.anodizedTitanium);

    const apertureGeom = new THREE.TorusGeometry(0.34, 0.036, 14, 48);
    apertureGeom.rotateY(Math.PI / 2);
    const aperture = new THREE.Mesh(apertureGeom, materials.machinedAluminum);
    aperture.position.x = 0.28;

    collimatorGroup.add(barrel, aperture);
    scene.add(collimatorGroup);
    disposables.push(barrelGeom, apertureGeom);

    const incomingBeamColor = 0xfff3d6;
    const incomingCurve = new THREE.LineCurve3(
      new THREE.Vector3(-5.85, 0, 0),
      new THREE.Vector3(-3.02, 0, 0)
    );
    const incomingWaveguide = createOpticalWaveguide(
      incomingCurve,
      0.085,
      incomingBeamColor,
      disposables,
      materials
    );
    scene.add(incomingWaveguide);

    // 2. Translucent Frosted-Glass Triangular Optical Prism + Specular Edge Lines
    const prismStage = new THREE.Group();
    prismStage.position.set(-2.45, 0, 0);

    const prismGeom = new THREE.CylinderGeometry(0.85, 0.85, 0.9, 3);
    // Orient triangle apex along +X so flat left face receives incoming beam
    prismGeom.rotateY(Math.PI / 6);

    const prismGlassMat = materials.opticalGlass.clone();
    prismGlassMat.opacity = 0.66;
    prismGlassMat.ior = 1.56;
    disposables.push(prismGlassMat);

    const prismMesh = new THREE.Mesh(prismGeom, prismGlassMat);
    prismMesh.rotation.x = 0.16;

    const prismEdgesGeom = new THREE.EdgesGeometry(prismGeom);
    const prismEdgesMat = new THREE.LineBasicMaterial({
      color: APPLE_OPTICAL_PALETTE.frostedWhite,
      transparent: true,
      opacity: 0.44,
    });
    const prismEdges = new THREE.LineSegments(prismEdgesGeom, prismEdgesMat);
    prismMesh.add(prismEdges);

    // Internal caustic dispersion core inside prism
    const dispersionGeom = new THREE.SphereGeometry(0.24, 24, 18);
    const dispersionMat = new THREE.MeshBasicMaterial({
      color: APPLE_OPTICAL_PALETTE.frostedWhite,
      transparent: true,
      opacity: 0.52,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const dispersionCore = new THREE.Mesh(dispersionGeom, dispersionMat);

    // Anodized-titanium precision optical mount ring below prism
    const mountRingGeom = new THREE.TorusGeometry(0.92, 0.045, 14, 64);
    mountRingGeom.rotateX(Math.PI / 2);
    const mountRing = new THREE.Mesh(mountRingGeom, materials.anodizedTitanium);
    mountRing.position.y = -0.54;

    const mountBezelGeom = new THREE.TorusGeometry(0.86, 0.018, 10, 64);
    mountBezelGeom.rotateX(Math.PI / 2);
    const mountBezel = new THREE.Mesh(mountBezelGeom, materials.machinedAluminum);
    mountBezel.position.y = -0.5;

    prismStage.add(prismMesh, dispersionCore, mountRing, mountBezel);
    scene.add(prismStage);
    disposables.push(
      prismGeom,
      prismEdgesGeom,
      prismEdgesMat,
      dispersionGeom,
      dispersionMat,
      mountRingGeom,
      mountBezelGeom
    );

    // 3. Three Coherent Parallel Optical Waveguides (Base-A, Base-B, Candidate)
    //    Splitting from the prism, running horizontally across the twin lanes,
    //    and converging into the right-hand Verification Singlet Lens.
    const silverCyanHex = new THREE.Color(APPLE_OPTICAL_PALETTE.opticalCyan)
      .lerp(new THREE.Color(APPLE_OPTICAL_PALETTE.brushedSilver), 0.35)
      .getHex();

    const laneSpecs = [
      { y: 1.85, color: silverCyanHex, radius: 0.064 }, // Base-A (Control)
      { y: 0.0, color: silverCyanHex, radius: 0.064 }, // Base-B (Control)
      { y: -1.85, color: APPLE_OPTICAL_PALETTE.empiricalEmerald, radius: 0.082 }, // Candidate
    ];

    const splitCurves: Array<{ curve: THREE.CurvePath<THREE.Vector3>; color: THREE.Color }> = [];
    const relayFerrules: THREE.Mesh[] = [];
    const relayGeom = new THREE.TorusGeometry(0.24, 0.032, 14, 36);
    relayGeom.rotateY(Math.PI / 2);
    disposables.push(relayGeom);

    laneSpecs.forEach((lane) => {
      const path = new THREE.CurvePath<THREE.Vector3>();

      // Segment A: Prism egress -> parallel twin lane
      const segSplit = new THREE.CubicBezierCurve3(
        new THREE.Vector3(-1.82, 0, 0),
        new THREE.Vector3(-0.95, 0, 0),
        new THREE.Vector3(-0.75, lane.y, 0),
        new THREE.Vector3(0.2, lane.y, 0)
      );

      // Segment B: Coherent horizontal twin measurement run
      const segParallel = new THREE.LineCurve3(
        new THREE.Vector3(0.2, lane.y, 0),
        new THREE.Vector3(2.45, lane.y, 0)
      );

      // Segment C: Converge into Verification Lens
      const segConverge = new THREE.CubicBezierCurve3(
        new THREE.Vector3(2.45, lane.y, 0),
        new THREE.Vector3(3.55, lane.y, 0),
        new THREE.Vector3(3.85, 0, 0),
        new THREE.Vector3(4.92, 0, 0)
      );

      path.add(segSplit);
      path.add(segParallel);
      path.add(segConverge);

      const waveguide = createOpticalWaveguide(
        path,
        lane.radius,
        lane.color,
        disposables,
        materials
      );
      scene.add(waveguide);
      splitCurves.push({ curve: path, color: new THREE.Color(lane.color) });

      // Precision mid-lane machined-aluminum optical relay collar
      const relay = new THREE.Mesh(relayGeom, materials.machinedAluminum);
      relay.position.set(1.32, lane.y, 0);
      scene.add(relay);
      relayFerrules.push(relay);
    });

    // 4. Right Optical Verification Singlet Lens & DSSE Focal Detector
    const lensGroup = new THREE.Group();
    lensGroup.position.set(5.12, 0, 0);

    const lensSphereGeom = new THREE.SphereGeometry(0.92, 32, 24);
    const verificationLens = new THREE.Mesh(lensSphereGeom, materials.opticalGlass);
    verificationLens.scale.set(0.32, 1.0, 1.0);

    const lensHousingGeom = new THREE.TorusGeometry(0.95, 0.068, 18, 64);
    lensHousingGeom.rotateY(Math.PI / 2);
    const lensHousing = new THREE.Mesh(lensHousingGeom, materials.anodizedTitanium);

    const lensTrimGeom = new THREE.TorusGeometry(0.88, 0.022, 12, 64);
    lensTrimGeom.rotateY(Math.PI / 2);
    const lensTrim = new THREE.Mesh(lensTrimGeom, materials.machinedAluminum);

    const focalJewelGeom = new THREE.SphereGeometry(0.18, 20, 16);
    const focalJewelMat = new THREE.MeshStandardMaterial({
      color: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      emissive: APPLE_OPTICAL_PALETTE.empiricalEmerald,
      emissiveIntensity: 1.05,
      metalness: 0.1,
      roughness: 0.15,
    });
    const focalJewel = new THREE.Mesh(focalJewelGeom, focalJewelMat);
    focalJewel.position.x = 0.72;

    const focalBeamCurve = new THREE.LineCurve3(
      new THREE.Vector3(5.26, 0, 0),
      new THREE.Vector3(5.82, 0, 0)
    );
    const focalWaveguide = createOpticalWaveguide(
      focalBeamCurve,
      0.06,
      APPLE_OPTICAL_PALETTE.empiricalEmerald,
      disposables,
      materials
    );
    scene.add(focalWaveguide);

    lensGroup.add(verificationLens, lensHousing, lensTrim, focalJewel);
    scene.add(lensGroup);
    disposables.push(
      lensSphereGeom,
      lensHousingGeom,
      lensTrimGeom,
      focalJewelGeom,
      focalJewelMat
    );

    // 5. Deterministic Coherent Photon Pulses along Incoming & Tri-Fork Waveguides
    const incomingPulseCount = 12;
    const perLanePulses = 28;
    const totalPulses = incomingPulseCount + perLanePulses * splitCurves.length;
    const pPositions = new Float32Array(totalPulses * 3);
    const pColors = new Float32Array(totalPulses * 3);
    const pPhases = new Float32Array(totalPulses);

    const warmWhite = new THREE.Color(incomingBeamColor);
    for (let i = 0; i < incomingPulseCount; i++) {
      pPhases[i] = i / incomingPulseCount;
      pColors[i * 3] = warmWhite.r;
      pColors[i * 3 + 1] = warmWhite.g;
      pColors[i * 3 + 2] = warmWhite.b;
    }

    splitCurves.forEach((lane, laneIdx) => {
      const bright = lane.color
        .clone()
        .lerp(new THREE.Color(APPLE_OPTICAL_PALETTE.frostedWhite), 0.38);
      for (let j = 0; j < perLanePulses; j++) {
        const idx = incomingPulseCount + laneIdx * perLanePulses + j;
        pPhases[idx] = j / perLanePulses;
        pColors[idx * 3] = bright.r;
        pColors[idx * 3 + 1] = bright.g;
        pColors[idx * 3 + 2] = bright.b;
      }
    });

    const pulseGeom = new THREE.BufferGeometry();
    pulseGeom.setAttribute('position', new THREE.BufferAttribute(pPositions, 3));
    pulseGeom.setAttribute('color', new THREE.BufferAttribute(pColors, 3));
    const pulseMat = new THREE.PointsMaterial({
      size: 0.14,
      vertexColors: true,
      transparent: true,
      opacity: 0.92,
      blending: THREE.AdditiveBlending,
      depthWrite: false,
    });
    const pulsePoints = new THREE.Points(pulseGeom, pulseMat);
    scene.add(pulsePoints);
    disposables.push(pulseGeom, pulseMat);

    const tmp = new THREE.Vector3();
    const applyFrame = (t: number) => {
      // Gentle studio optical breathing on the prism
      prismMesh.rotation.y = Math.sin(t * 0.55) * 0.08;
      prismStage.position.y = Math.sin(t * 0.8) * 0.04;
      relayFerrules.forEach((r, idx) => {
        r.rotation.x = t * 0.25 * (idx === 2 ? 1.2 : 0.8);
      });

      const posAttr = pulseGeom.getAttribute('position') as THREE.BufferAttribute;
      for (let i = 0; i < incomingPulseCount; i++) {
        const u = (pPhases[i] + t * 0.36) % 1;
        incomingCurve.getPoint(u, tmp);
        posAttr.setXYZ(i, tmp.x, tmp.y, tmp.z);
      }

      splitCurves.forEach((lane, laneIdx) => {
        const speed = laneIdx === 2 ? 0.28 : 0.24;
        for (let j = 0; j < perLanePulses; j++) {
          const idx = incomingPulseCount + laneIdx * perLanePulses + j;
          const u = (pPhases[idx] + t * speed) % 1;
          lane.curve.getPoint(u, tmp);
          posAttr.setXYZ(idx, tmp.x, tmp.y, tmp.z);
        }
      });
      posAttr.needsUpdate = true;
    };

    const onResize = () => {
      const w = Math.max(host.clientWidth, 400);
      const h = Math.max(host.clientHeight, 260);
      camera.aspect = w / h;
      camera.updateProjectionMatrix();
      renderer.setSize(w, h);
      if (staticMotion) {
        renderer.render(scene, camera);
      }
    };
    window.addEventListener('resize', onResize);

    // Deterministic initial render
    applyFrame(0.65);
    renderer.render(scene, camera);

    let rafId = 0;
    if (!staticMotion) {
      const start = performance.now();
      const renderFrame = (now: number) => {
        const t = 0.65 + (now - start) * 0.001;
        applyFrame(t);
        renderer.render(scene, camera);
        rafId = window.requestAnimationFrame(renderFrame);
      };
      rafId = window.requestAnimationFrame(renderFrame);
    }

    return () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
      }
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
