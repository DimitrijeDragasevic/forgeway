import * as THREE from 'three';

/**
 * Apple-Keynote / visionOS / Xcode Instruments Optical 3D Studio Primitives.
 *
 * Provides anodized machined-titanium & brushed-aluminum PBR materials,
 * refractive clearcoat optical glass, deterministic radial brushed-metal
 * DataTextures, fiber-optic waveguides, Mac Studio-inspired squircle pedestals,
 * and hairline calibration platens.
 *
 * Strictly air-gapped, CSP-compliant (no external URLs, inline URI schemes,
 * or dynamic code evaluation), and 100% deterministic (pure seeded PRNG).
 */

export const APPLE_OPTICAL_PALETTE = {
  spaceBlack: 0x050506,
  anodizedTitanium: 0x1c1e24,
  brushedSilver: 0xd4d4d8,
  frostedWhite: 0xf5f5f7,
  opticalCyan: 0x64d2ff,
  empiricalEmerald: 0x30d158,
  systemAmber: 0xffd60a,
  systemRed: 0xff453a,
  indigo: 0x5e5ce6,
} as const;

export interface Disposable {
  dispose: () => void;
}

export function isWebGLAvailable(): boolean {
  if (typeof window === 'undefined' || typeof WebGLRenderingContext === 'undefined') {
    return false;
  }
  if (/jsdom/i.test(window.navigator?.userAgent ?? '')) {
    return false;
  }
  return true;
}

export function prefersReducedMotion(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(prefers-reduced-motion: reduce)').matches
  );
}

/**
 * Detects Makefast's deterministic headless browser visual-proof harness
 * (`mf_browser::prove_routes_with_live_browser`) so animations lock to a
 * canonical 0-pixel-diff keyframe during Twin-Fork visual verification.
 */
export function isDeterministicCapture(): boolean {
  return (
    typeof globalThis !== 'undefined' &&
    Boolean(
      (globalThis as { __MF_DETERMINISTIC_PRELOAD_APPLIED__?: boolean })
        .__MF_DETERMINISTIC_PRELOAD_APPLIED__
    )
  );
}

export function prefersStaticMotion(): boolean {
  return prefersReducedMotion() || isDeterministicCapture();
}

/**
 * Deterministic Mulberry32 PRNG returning values in [0, 1).
 * Pure seeded 32-bit state transition with no non-deterministic entropy.
 */
export function createMulberry32(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) | 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

/**
 * Deterministic golden-angle Fibonacci sphere lattice point.
 */
export function fibonacciSpherePoint(
  index: number,
  total: number,
  radius: number
): THREE.Vector3 {
  const safeTotal = Math.max(1, total);
  const y = 1 - ((index + 0.5) / safeTotal) * 2;
  const radial = Math.sqrt(Math.max(0, 1 - y * y));
  const theta = GOLDEN_ANGLE * index;
  return new THREE.Vector3(
    Math.cos(theta) * radial * radius,
    y * radius,
    Math.sin(theta) * radial * radius
  );
}

/**
 * Observes `[data-theme='light' | 'dark']` on `.console-shell` (or document root)
 * and invokes `onChange(isLight)` immediately and on subsequent theme switches.
 */
export function observeConsoleTheme(onChange: (isLight: boolean) => void): () => void {
  if (typeof document === 'undefined') {
    return () => {};
  }

  const readIsLight = (): boolean => {
    const shell = document.querySelector('.console-shell');
    const themeAttr =
      shell?.getAttribute('data-theme') ?? document.documentElement.getAttribute('data-theme');
    return themeAttr === 'light';
  };

  onChange(readIsLight());

  if (typeof MutationObserver === 'undefined') {
    return () => {};
  }

  const target = document.querySelector('.console-shell') ?? document.documentElement;
  const observer = new MutationObserver(() => {
    onChange(readIsLight());
  });
  observer.observe(target, {
    attributes: true,
    attributeFilter: ['data-theme'],
  });

  return () => observer.disconnect();
}

/**
 * Generates an in-memory, deterministic radial brushed-metal bump/roughness
 * THREE.DataTexture (anisotropic micro-lathe turning grooves + fine grain).
 */
export function createBrushedMetalDataTexture(
  disposables: Disposable[],
  size = 128,
  seed = 0x4150504c
): THREE.DataTexture {
  const prng = createMulberry32(seed);
  const data = new Uint8Array(size * size * 4);
  const half = size * 0.5;
  const maxR = Math.SQRT2 * half;

  for (let y = 0; y < size; y++) {
    const dy = y + 0.5 - half;
    for (let x = 0; x < size; x++) {
      const dx = x + 0.5 - half;
      const r = Math.sqrt(dx * dx + dy * dy);
      const normR = r / maxR;
      const theta = Math.atan2(dy, dx);

      // Concentric CNC lathe micro-grooves + fine angular brushed sheen
      const latheGroove = Math.sin(normR * Math.PI * 84) * 0.35 + Math.sin(normR * Math.PI * 196) * 0.2;
      const angularBrush = Math.sin(theta * 48 + normR * 8) * 0.22 + Math.cos(theta * 96) * 0.12;
      const microGrain = (prng() - 0.5) * 0.14;

      const sample = Math.max(0, Math.min(1, 0.52 + latheGroove * 0.22 + angularBrush * 0.18 + microGrain));
      const byteVal = Math.round(sample * 255);
      const offset = (y * size + x) * 4;
      data[offset] = byteVal;
      data[offset + 1] = byteVal;
      data[offset + 2] = byteVal;
      data[offset + 3] = 255;
    }
  }

  const texture = new THREE.DataTexture(data, size, size, THREE.RGBAFormat);
  texture.wrapS = THREE.RepeatWrapping;
  texture.wrapT = THREE.RepeatWrapping;
  texture.magFilter = THREE.LinearFilter;
  texture.minFilter = THREE.LinearMipmapLinearFilter;
  texture.generateMipmaps = true;
  texture.needsUpdate = true;
  disposables.push(texture);
  return texture;
}

/**
 * Soft multi-point Apple hardware product-photography studio lighting:
 * - Cool top softbox rim light for crisp machined bevel speculars
 * - Warm key side fill for natural titanium & silver physical realism
 * - Subtle Optical Cyan & Empirical Emerald bounce lights for glass refraction
 */
export function createAppleStudioLighting(scene: THREE.Scene): void {
  const ambient = new THREE.AmbientLight(APPLE_OPTICAL_PALETTE.frostedWhite, 0.78);
  const hemi = new THREE.HemisphereLight(
    APPLE_OPTICAL_PALETTE.frostedWhite,
    APPLE_OPTICAL_PALETTE.spaceBlack,
    0.92
  );

  // Overhead cool studio softbox rim
  const topRim = new THREE.DirectionalLight(APPLE_OPTICAL_PALETTE.frostedWhite, 2.45);
  topRim.position.set(2.5, 12.0, 5.5);

  // Warm key specular fill
  const warmKey = new THREE.DirectionalLight(0xfff3e2, 1.55);
  warmKey.position.set(-8.5, 6.5, 8.5);

  // Cool brushed-silver back edge kicker
  const backEdge = new THREE.DirectionalLight(0xdbeafe, 1.15);
  backEdge.position.set(0, 4.5, -10.0);

  // Subtle Optical Cyan & Empirical Emerald floor/side bounce
  const cyanBounce = new THREE.PointLight(APPLE_OPTICAL_PALETTE.opticalCyan, 2.1, 32);
  cyanBounce.position.set(7.5, 3.2, 4.5);

  const emeraldBounce = new THREE.PointLight(APPLE_OPTICAL_PALETTE.empiricalEmerald, 1.65, 30);
  emeraldBounce.position.set(-6.5, 2.6, -4.0);

  scene.add(ambient, hemi, topRim, warmKey, backEdge, cyanBounce, emeraldBounce);
}

export interface AppleMaterialSet {
  brushedTexture: THREE.DataTexture;
  anodizedTitanium: THREE.MeshStandardMaterial;
  machinedAluminum: THREE.MeshStandardMaterial;
  opticalGlass: THREE.MeshPhysicalMaterial;
  satinObsidianPlaten: THREE.MeshStandardMaterial;
  hairlineTick: THREE.MeshBasicMaterial;
}

export function createAppleMaterialSet(disposables: Disposable[]): AppleMaterialSet {
  const brushedTexture = createBrushedMetalDataTexture(disposables, 128, 0x4d465354);

  const anodizedTitanium = new THREE.MeshStandardMaterial({
    color: APPLE_OPTICAL_PALETTE.anodizedTitanium,
    metalness: 0.86,
    roughness: 0.24,
    bumpMap: brushedTexture,
    bumpScale: 0.012,
    roughnessMap: brushedTexture,
  });

  const machinedAluminum = new THREE.MeshStandardMaterial({
    color: APPLE_OPTICAL_PALETTE.brushedSilver,
    metalness: 0.78,
    roughness: 0.18,
    bumpMap: brushedTexture,
    bumpScale: 0.008,
  });

  const opticalGlass = new THREE.MeshPhysicalMaterial({
    color: APPLE_OPTICAL_PALETTE.frostedWhite,
    metalness: 0.06,
    roughness: 0.08,
    clearcoat: 1.0,
    clearcoatRoughness: 0.06,
    reflectivity: 0.95,
    ior: 1.52,
    transparent: true,
    opacity: 0.62,
    depthWrite: false,
  });

  const satinObsidianPlaten = new THREE.MeshStandardMaterial({
    color: 0x0b0c10,
    metalness: 0.62,
    roughness: 0.36,
    bumpMap: brushedTexture,
    bumpScale: 0.005,
    transparent: true,
    opacity: 0.86,
  });

  const hairlineTick = new THREE.MeshBasicMaterial({
    color: APPLE_OPTICAL_PALETTE.brushedSilver,
    transparent: true,
    opacity: 0.12,
    side: THREE.DoubleSide,
    depthWrite: false,
  });

  disposables.push(
    anodizedTitanium,
    machinedAluminum,
    opticalGlass,
    satinObsidianPlaten,
    hairlineTick
  );

  return {
    brushedTexture,
    anodizedTitanium,
    machinedAluminum,
    opticalGlass,
    satinObsidianPlaten,
    hairlineTick,
  };
}

/**
 * Builds a Mac Studio / Apple Silicon rounded squircle extrusion oriented vertically
 * along the Y axis with centered XZ coordinates and base sitting at y = 0.
 */
function createSquircleColumnGeometry(
  radius: number,
  height: number,
  bevel = 0.028
): THREE.ExtrudeGeometry {
  const half = radius * 0.88;
  const corner = half * 0.56;
  const inner = half - corner;

  const shape = new THREE.Shape();
  shape.moveTo(-inner, -half);
  shape.lineTo(inner, -half);
  shape.absarc(inner, -inner, corner, -Math.PI / 2, 0, false);
  shape.lineTo(half, inner);
  shape.absarc(inner, inner, corner, 0, Math.PI / 2, false);
  shape.lineTo(-inner, half);
  shape.absarc(-inner, inner, corner, Math.PI / 2, Math.PI, false);
  shape.lineTo(-half, -inner);
  shape.absarc(-inner, -inner, corner, Math.PI, Math.PI * 1.5, false);
  shape.closePath();

  const safeDepth = Math.max(0.08, height - bevel * 2);
  const geom = new THREE.ExtrudeGeometry(shape, {
    depth: safeDepth,
    bevelEnabled: true,
    bevelThickness: bevel,
    bevelSize: bevel * 0.85,
    bevelSegments: 3,
    curveSegments: 10,
  });

  // Rotate from XY extrusion into vertical Y column with base at y = 0
  geom.rotateX(-Math.PI / 2);
  geom.computeBoundingBox();
  const minY = geom.boundingBox?.min.y ?? 0;
  geom.translate(0, -minY, 0);
  return geom;
}

export interface ApplePedestalOptions {
  height: number;
  accentColor: number;
  baseRadius?: number;
  focused?: boolean;
  materials: AppleMaterialSet;
}

export interface ApplePedestalHandle {
  group: THREE.Group;
  glassCap: THREE.Group;
  statusRing: THREE.Mesh;
  baseCapY: number;
  anchorY: number;
}

/**
 * Sleek Apple Mac Studio / Apple Silicon rounded squircle anodized-titanium pedestal
 * topped with a machined-aluminum chamfer collar, floating clearcoat optical-glass
 * metric lens cap, coherent inner telemetry filament, and hairline status ring.
 */
export function createApplePedestalNode(
  opts: ApplePedestalOptions,
  disposables: Disposable[]
): ApplePedestalHandle {
  const {
    height,
    accentColor,
    baseRadius = 0.44,
    focused = false,
    materials,
  } = opts;

  const group = new THREE.Group();

  // 1. Anodized machined-titanium squircle chassis (72% of total metric height)
  const bodyH = Math.max(0.36, height * 0.68);
  const bodyGeom = createSquircleColumnGeometry(baseRadius, bodyH, 0.026);
  const bodyMesh = new THREE.Mesh(bodyGeom, materials.anodizedTitanium);
  group.add(bodyMesh);
  disposables.push(bodyGeom);

  // 2. Precision brushed-aluminum upper bezel collar seated atop the chassis
  const collarGeom = new THREE.CylinderGeometry(
    baseRadius * 0.78,
    baseRadius * 0.82,
    0.045,
    36
  );
  const collarMesh = new THREE.Mesh(collarGeom, materials.machinedAluminum);
  collarMesh.position.y = bodyH + 0.015;
  group.add(collarMesh);
  disposables.push(collarGeom);

  // 3. Floating clearcoat optical-glass metric cap + coherent inner light pill
  const glassCap = new THREE.Group();
  const capH = Math.max(0.22, Math.min(0.68, height * 0.26));
  const baseCapY = bodyH + 0.09 + capH * 0.5;
  glassCap.position.y = baseCapY;

  const capShellGeom = createSquircleColumnGeometry(baseRadius * 0.76, capH, 0.024);
  capShellGeom.translate(0, -capH * 0.5, 0);
  const capShellMesh = new THREE.Mesh(capShellGeom, materials.opticalGlass);

  // Coherent inner optical telemetry core inside the glass cap
  const coreRadius = baseRadius * 0.44;
  const coreGeom = new THREE.CylinderGeometry(coreRadius, coreRadius, capH * 0.64, 32);
  const coreMat = new THREE.MeshStandardMaterial({
    color: accentColor,
    emissive: accentColor,
    emissiveIntensity: focused ? 1.15 : 0.68,
    metalness: 0.12,
    roughness: 0.16,
    transparent: true,
    opacity: 0.9,
  });
  const coreMesh = new THREE.Mesh(coreGeom, coreMat);

  // Specular top crown ring on the optical cap
  const topBezelGeom = new THREE.TorusGeometry(baseRadius * 0.56, 0.016, 12, 48);
  const topBezel = new THREE.Mesh(topBezelGeom, materials.machinedAluminum);
  topBezel.rotation.x = Math.PI / 2;
  topBezel.position.y = capH * 0.48;

  glassCap.add(coreMesh, capShellMesh, topBezel);
  group.add(glassCap);
  disposables.push(capShellGeom, coreGeom, coreMat, topBezelGeom);

  // 4. Precision hairline status ring on the calibration platen
  const ringInner = baseRadius * 1.08;
  const ringOuter = baseRadius * (focused ? 1.28 : 1.17);
  const statusRingGeom = new THREE.RingGeometry(ringInner, ringOuter, 48);
  const statusRingMat = new THREE.MeshBasicMaterial({
    color: accentColor,
    side: THREE.DoubleSide,
    transparent: true,
    opacity: focused ? 0.85 : 0.42,
    depthWrite: false,
  });
  const statusRing = new THREE.Mesh(statusRingGeom, statusRingMat);
  statusRing.rotation.x = -Math.PI / 2;
  statusRing.position.y = 0.016;
  group.add(statusRing);

  // Outer ultra-thin silver vernier ring
  const outerHairlineGeom = new THREE.RingGeometry(baseRadius * 1.34, baseRadius * 1.375, 48);
  const outerHairline = new THREE.Mesh(outerHairlineGeom, materials.hairlineTick);
  outerHairline.rotation.x = -Math.PI / 2;
  outerHairline.position.y = 0.012;
  group.add(outerHairline);

  disposables.push(statusRingGeom, statusRingMat, outerHairlineGeom);

  return {
    group,
    glassCap,
    statusRing,
    baseCapY,
    anchorY: baseCapY,
  };
}

/**
 * Smooth clearcoat glass fiber-optic waveguide with an inner coherent light
 * filament and precision brushed-aluminum micro-ferrule end collars.
 */
export function createOpticalWaveguide(
  curve: THREE.Curve<THREE.Vector3>,
  radius: number,
  colorHex: number,
  disposables: Disposable[],
  materials?: AppleMaterialSet
): THREE.Group {
  const group = new THREE.Group();
  const clampedOuter = Math.max(0.042, radius);
  const innerRadius = Math.max(0.016, clampedOuter * 0.38);

  // 1. Inner coherent optical light filament
  const filamentGeom = new THREE.TubeGeometry(curve, 44, innerRadius, 12, false);
  const filamentColor = new THREE.Color(colorHex).lerp(
    new THREE.Color(APPLE_OPTICAL_PALETTE.frostedWhite),
    0.32
  );
  const filamentMat = new THREE.MeshBasicMaterial({
    color: filamentColor,
    transparent: true,
    opacity: 0.82,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const filament = new THREE.Mesh(filamentGeom, filamentMat);
  group.add(filament);

  // 2. Smooth translucent optical-glass cladding tube
  const claddingGeom = new THREE.TubeGeometry(curve, 44, clampedOuter, 16, false);
  const claddingMat = new THREE.MeshPhysicalMaterial({
    color: new THREE.Color(colorHex).lerp(
      new THREE.Color(APPLE_OPTICAL_PALETTE.frostedWhite),
      0.55
    ),
    emissive: colorHex,
    emissiveIntensity: 0.18,
    metalness: 0.05,
    roughness: 0.09,
    clearcoat: 1.0,
    clearcoatRoughness: 0.06,
    reflectivity: 0.94,
    transparent: true,
    opacity: 0.24,
    depthWrite: false,
  });
  const cladding = new THREE.Mesh(claddingGeom, claddingMat);
  group.add(cladding);

  // 3. Machined-aluminum optical ferrule collars at ingress & egress
  const ferruleGeom = new THREE.TorusGeometry(Math.max(0.068, clampedOuter * 1.18), 0.016, 10, 28);
  let ferruleMat: THREE.Material;
  if (materials) {
    ferruleMat = materials.machinedAluminum;
  } else {
    const fallbackMat = new THREE.MeshStandardMaterial({
      color: APPLE_OPTICAL_PALETTE.brushedSilver,
      metalness: 0.78,
      roughness: 0.18,
    });
    disposables.push(fallbackMat);
    ferruleMat = fallbackMat;
  }

  const zAxis = new THREE.Vector3(0, 0, 1);
  const pStart = curve.getPoint(0.03);
  const pEnd = curve.getPoint(0.97);
  const tStart = curve.getTangent(0.03).normalize();
  const tEnd = curve.getTangent(0.97).normalize();

  const startFerrule = new THREE.Mesh(ferruleGeom, ferruleMat);
  startFerrule.position.copy(pStart);
  startFerrule.quaternion.setFromUnitVectors(zAxis, tStart);

  const endFerrule = new THREE.Mesh(ferruleGeom, ferruleMat);
  endFerrule.position.copy(pEnd);
  endFerrule.quaternion.setFromUnitVectors(zAxis, tEnd);

  group.add(startFerrule, endFerrule);
  disposables.push(filamentGeom, filamentMat, claddingGeom, claddingMat, ferruleGeom);

  return group;
}

export interface StudioCalibrationPlatenHandle {
  group: THREE.Group;
  vernierGroup: THREE.Group;
}

/**
 * Minimalist dark frosted-glass Apple studio calibration platen with a machined
 * aluminum outer bezel and ultra-thin hairline concentric tick rings (0.12 opacity).
 */
export function createStudioCalibrationPlaten(
  radius: number,
  disposables: Disposable[],
  materials?: AppleMaterialSet
): StudioCalibrationPlatenHandle {
  const group = new THREE.Group();

  // 1. Dark satin frosted-glass studio disc
  const discGeom = new THREE.CircleGeometry(radius, 72);
  let discMat: THREE.Material;
  if (materials) {
    discMat = materials.satinObsidianPlaten;
  } else {
    const fallbackDisc = new THREE.MeshStandardMaterial({
      color: 0x0b0c10,
      metalness: 0.6,
      roughness: 0.36,
      transparent: true,
      opacity: 0.86,
    });
    disposables.push(fallbackDisc);
    discMat = fallbackDisc;
  }
  const disc = new THREE.Mesh(discGeom, discMat);
  disc.rotation.x = -Math.PI / 2;
  group.add(disc);
  disposables.push(discGeom);

  // 2. Machined-aluminum precision outer rim bezel
  const rimGeom = new THREE.TorusGeometry(radius, 0.032, 14, 96);
  let rimMat: THREE.Material;
  if (materials) {
    rimMat = materials.machinedAluminum;
  } else {
    const fallbackRim = new THREE.MeshStandardMaterial({
      color: APPLE_OPTICAL_PALETTE.brushedSilver,
      metalness: 0.78,
      roughness: 0.18,
    });
    disposables.push(fallbackRim);
    rimMat = fallbackRim;
  }
  const rim = new THREE.Mesh(rimGeom, rimMat);
  rim.rotation.x = Math.PI / 2;
  group.add(rim);
  disposables.push(rimGeom);

  // 3. Ultra-thin hairline concentric calibration LineLoops (0.12 opacity)
  const lineMat = new THREE.LineBasicMaterial({
    color: APPLE_OPTICAL_PALETTE.frostedWhite,
    transparent: true,
    opacity: 0.12,
  });
  disposables.push(lineMat);

  const ringRadii = [radius * 0.34, radius * 0.64, radius * 0.88];
  for (const r of ringRadii) {
    const segs = 96;
    const pts = new Float32Array(segs * 3);
    for (let i = 0; i < segs; i++) {
      const a = (i / segs) * Math.PI * 2;
      pts[i * 3] = Math.cos(a) * r;
      pts[i * 3 + 1] = 0.008;
      pts[i * 3 + 2] = Math.sin(a) * r;
    }
    const loopGeom = new THREE.BufferGeometry();
    loopGeom.setAttribute('position', new THREE.BufferAttribute(pts, 3));
    const loop = new THREE.LineLoop(loopGeom, lineMat);
    group.add(loop);
    disposables.push(loopGeom);
  }

  // 4. Precision 72-tick radial vernier scale around outer perimeter (0.12 opacity)
  const vernierGroup = new THREE.Group();
  const tickCount = 72;
  const tickPositions = new Float32Array(tickCount * 2 * 3);
  for (let i = 0; i < tickCount; i++) {
    const a = (i / tickCount) * Math.PI * 2;
    const isMajor = i % 6 === 0;
    const rInner = radius * (isMajor ? 0.915 : 0.945);
    const rOuter = radius * 0.975;
    const base = i * 6;
    tickPositions[base] = Math.cos(a) * rInner;
    tickPositions[base + 1] = 0.01;
    tickPositions[base + 2] = Math.sin(a) * rInner;
    tickPositions[base + 3] = Math.cos(a) * rOuter;
    tickPositions[base + 4] = 0.01;
    tickPositions[base + 5] = Math.sin(a) * rOuter;
  }
  const tickGeom = new THREE.BufferGeometry();
  tickGeom.setAttribute('position', new THREE.BufferAttribute(tickPositions, 3));
  const ticks = new THREE.LineSegments(tickGeom, lineMat);
  vernierGroup.add(ticks);
  group.add(vernierGroup);
  disposables.push(tickGeom);

  return { group, vernierGroup };
}
