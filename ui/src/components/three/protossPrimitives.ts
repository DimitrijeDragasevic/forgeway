import * as THREE from 'three';

/**
 * Unified StarCraft Protoss (Khalai Golden Armada) 3D Asset & Material Library.
 * Every Three.js canvas in the console shares these exact metallic gold armor
 * finishes, Khaydarin cyan crystal shaders, beveled chevron blade geometries,
 * circular Spear-of-Adun holotables, and Nano Banana procedural texture maps.
 */

export const PROTOSS_PALETTE = {
  obsidian: 0x09080c,
  bronzeDark: 0x261d0e,
  bronzeMid: 0x5c4316,
  gold: 0xf5c518,
  goldBright: 0xffe478,
  cyan: 0x00e5ff,
  psionicIce: 0xa5f9ff,
  solarAmber: 0xf59e0b,
  voidViolet: 0x9b6bff,
  crimson: 0xff3b5c,
} as const;

export const PROTOSS_TEXTURE_URLS = {
  armorFiligree: '/holo/protoss-armor-filigree.jpg',
  starMapPlate: '/holo/protoss-star-map-plate.jpg',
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
 * Safely loads a local bundled Nano Banana JPEG texture for Three.js materials.
 * Returns null gracefully in headless/JSDOM environments without breaking rendering.
 */
export function loadProtossTexture(
  url: string,
  disposables: Disposable[],
  options?: { repeat?: [number, number] }
): THREE.Texture | null {
  try {
    const loader = new THREE.TextureLoader();
    const tex = loader.load(url);
    tex.colorSpace = THREE.SRGBColorSpace;
    if (options?.repeat) {
      tex.wrapS = THREE.RepeatWrapping;
      tex.wrapT = THREE.RepeatWrapping;
      tex.repeat.set(options.repeat[0], options.repeat[1]);
    }
    disposables.push(tex);
    return tex;
  } catch {
    return null;
  }
}

/**
 * Standard Khalai Golden Armada 3-point studio lighting rig so every 3D scene
 * shares identical gold specular highlights and cyan crystal rim reflections.
 */
export function addProtossLighting(scene: THREE.Scene): void {
  const ambient = new THREE.AmbientLight(0xdbe8ff, 0.55);
  const hemi = new THREE.HemisphereLight(PROTOSS_PALETTE.goldBright, PROTOSS_PALETTE.obsidian, 0.65);

  const goldKey = new THREE.PointLight(PROTOSS_PALETTE.gold, 5.2, 42);
  goldKey.position.set(-7, 9, 9);

  const cyanRim = new THREE.PointLight(PROTOSS_PALETTE.cyan, 4.8, 42);
  cyanRim.position.set(8, 5, 8);

  const backFill = new THREE.PointLight(PROTOSS_PALETTE.solarAmber, 2.2, 34);
  backFill.position.set(0, -5, -8);

  scene.add(ambient, hemi, goldKey, cyanRim, backFill);
}

export interface ProtossMaterialSet {
  goldArmor: THREE.MeshStandardMaterial;
  bronzeChassis: THREE.MeshStandardMaterial;
  goldFiligree: THREE.MeshBasicMaterial;
}

export function createProtossMaterialSet(disposables: Disposable[]): ProtossMaterialSet {
  const armorTex = loadProtossTexture(PROTOSS_TEXTURE_URLS.armorFiligree, disposables, {
    repeat: [2, 2],
  });

  const goldArmor = new THREE.MeshStandardMaterial({
    color: PROTOSS_PALETTE.gold,
    emissive: 0x5c4204,
    emissiveIntensity: 0.42,
    metalness: 0.88,
    roughness: 0.22,
    map: armorTex ?? undefined,
  });

  const bronzeChassis = new THREE.MeshStandardMaterial({
    color: PROTOSS_PALETTE.bronzeMid,
    emissive: 0x1b1406,
    emissiveIntensity: 0.35,
    metalness: 0.78,
    roughness: 0.34,
    map: armorTex ?? undefined,
  });

  const goldFiligree = new THREE.MeshBasicMaterial({
    color: PROTOSS_PALETTE.goldBright,
    transparent: true,
    opacity: 0.72,
    side: THREE.DoubleSide,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });

  disposables.push(goldArmor, bronzeChassis, goldFiligree);
  return { goldArmor, bronzeChassis, goldFiligree };
}

/**
 * Builds an extruded swept Protoss chevron armor blade fin (signature silhouette).
 */
function createChevronBladeGeometry(height: number, radius: number): THREE.ExtrudeGeometry {
  const shape = new THREE.Shape();
  shape.moveTo(0, 0);
  shape.lineTo(radius * 0.55, height * 0.14);
  shape.lineTo(radius * 0.78, height * 0.62);
  shape.lineTo(radius * 0.26, height);
  shape.lineTo(radius * 0.08, height * 0.72);
  shape.lineTo(radius * 0.24, height * 0.24);
  shape.closePath();

  const geom = new THREE.ExtrudeGeometry(shape, {
    depth: Math.max(0.04, radius * 0.18),
    bevelEnabled: true,
    bevelThickness: 0.022,
    bevelSize: 0.018,
    bevelSegments: 2,
  });
  geom.center();
  return geom;
}

export interface ProtossPylonOptions {
  height: number;
  crystalColor: number;
  baseRadius?: number;
  focused?: boolean;
  finCount?: 3 | 4;
  materials: ProtossMaterialSet;
}

export interface ProtossPylonHandle {
  group: THREE.Group;
  crystal: THREE.Group;
  halo: THREE.Mesh;
  baseCrystalY: number;
}

/**
 * Sculpted StarCraft Protoss Khaydarin Pylon Obelisk:
 * - Stepped obsidian-bronze octagonal plinth with brushed gold collar
 * - Swept extruded golden chevron armor wing-fins cradling the core
 * - Floating faceted Khaydarin energy crystal suspended at center
 * - Concentric gilded + psionic power-field rune rings on the deck
 */
export function createProtossPylon(
  opts: ProtossPylonOptions,
  disposables: Disposable[]
): ProtossPylonHandle {
  const {
    height,
    crystalColor,
    baseRadius = 0.44,
    focused = false,
    finCount = 3,
    materials,
  } = opts;

  const group = new THREE.Group();

  // 1. Stepped obsidian-bronze pedestal plinth
  const plinthH = Math.min(0.32, Math.max(0.18, height * 0.16));
  const plinthGeom = new THREE.CylinderGeometry(baseRadius * 0.72, baseRadius, plinthH, 6);
  const plinth = new THREE.Mesh(plinthGeom, materials.bronzeChassis);
  plinth.position.y = plinthH * 0.5;
  group.add(plinth);
  disposables.push(plinthGeom);

  // 2. Brushed-gold beveled collar ring atop plinth
  const collarGeom = new THREE.TorusGeometry(baseRadius * 0.74, 0.036, 8, 6);
  const collar = new THREE.Mesh(collarGeom, materials.goldArmor);
  collar.rotation.x = Math.PI / 2;
  collar.position.y = plinthH + 0.02;
  group.add(collar);
  disposables.push(collarGeom);

  // 3. Swept golden Protoss armor wing-fins cradling the crystal
  const finH = Math.max(0.52, height * 0.76);
  const finGeom = createChevronBladeGeometry(finH, baseRadius * 0.75);
  disposables.push(finGeom);

  for (let i = 0; i < finCount; i++) {
    const angle = (i * Math.PI * 2) / finCount + Math.PI / 6;
    const fin = new THREE.Mesh(finGeom, materials.goldArmor);
    const orbitR = baseRadius * 0.68;
    fin.position.set(Math.cos(angle) * orbitR, plinthH + finH * 0.48, Math.sin(angle) * orbitR);
    fin.rotation.y = -angle;
    fin.rotation.z = -0.1;
    group.add(fin);
  }

  // 4. Floating faceted Khaydarin crystal core suspended inside the fins
  const crystalGroup = new THREE.Group();
  const crystalH = Math.max(0.45, height * 0.58);
  const baseCrystalY = plinthH + height * 0.56;
  crystalGroup.position.y = baseCrystalY;

  const crystalGeom = new THREE.OctahedronGeometry(baseRadius * 0.52, 0);
  const crystalMat = new THREE.MeshStandardMaterial({
    color: crystalColor,
    emissive: crystalColor,
    emissiveIntensity: focused ? 1.35 : 0.78,
    metalness: 0.18,
    roughness: 0.08,
    transparent: true,
    opacity: 0.92,
  });
  const crystalCore = new THREE.Mesh(crystalGeom, crystalMat);
  crystalCore.scale.set(0.74, crystalH / (baseRadius * 0.95), 0.74);

  const facetWireGeom = new THREE.OctahedronGeometry(baseRadius * 0.58, 0);
  const facetWireMat = new THREE.MeshBasicMaterial({
    color: PROTOSS_PALETTE.psionicIce,
    wireframe: true,
    transparent: true,
    opacity: focused ? 0.65 : 0.34,
    blending: THREE.AdditiveBlending,
  });
  const crystalWire = new THREE.Mesh(facetWireGeom, facetWireMat);
  crystalWire.scale.set(0.78, (crystalH * 1.06) / (baseRadius * 0.95), 0.78);

  crystalGroup.add(crystalCore, crystalWire);
  group.add(crystalGroup);
  disposables.push(crystalGeom, crystalMat, facetWireGeom, facetWireMat);

  // 5. Crown golden stabilizer ring hovering near top of crystal
  const crownGeom = new THREE.TorusGeometry(baseRadius * 0.48, 0.022, 8, 6);
  const crown = new THREE.Mesh(crownGeom, materials.goldArmor);
  crown.rotation.x = Math.PI / 2;
  crown.position.y = plinthH + height * 0.92;
  group.add(crown);
  disposables.push(crownGeom);

  // 6. Power-field deck halo rings (outer gold + inner glowing crystal ring)
  const haloGeom = new THREE.RingGeometry(baseRadius * 1.12, baseRadius * 1.38, 6);
  const haloMat = new THREE.MeshBasicMaterial({
    color: crystalColor,
    side: THREE.DoubleSide,
    transparent: true,
    opacity: focused ? 0.92 : 0.48,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const halo = new THREE.Mesh(haloGeom, haloMat);
  halo.rotation.x = -Math.PI / 2;
  halo.position.y = 0.02;
  group.add(halo);

  const outerRuneGeom = new THREE.RingGeometry(baseRadius * 1.48, baseRadius * 1.56, 36);
  const outerRune = new THREE.Mesh(outerRuneGeom, materials.goldFiligree);
  outerRune.rotation.x = -Math.PI / 2;
  outerRune.position.y = 0.015;
  group.add(outerRune);
  disposables.push(haloGeom, haloMat, outerRuneGeom);

  return { group, crystal: crystalGroup, halo, baseCrystalY };
}

export interface ProtossHolotableHandle {
  group: THREE.Group;
  innerArcGroup: THREE.Group;
  outerArcGroup: THREE.Group;
}

/**
 * Spear-of-Adun Circular Tactical Holotable:
 * Replaces generic square GridHelpers with a Nano Banana star-chart holographic
 * projection plate encircled by counter-rotating brushed-gold astrolabe arcs.
 */
export function createProtossHolotable(
  radius: number,
  materials: ProtossMaterialSet,
  disposables: Disposable[]
): ProtossHolotableHandle {
  const group = new THREE.Group();

  // 1. Circular holographic projection disc using Nano Banana star-map texture
  const plateTex = loadProtossTexture(PROTOSS_TEXTURE_URLS.starMapPlate, disposables);
  const discGeom = new THREE.CircleGeometry(radius, 64);
  const discMat = new THREE.MeshBasicMaterial({
    map: plateTex ?? undefined,
    color: plateTex ? 0xffffff : PROTOSS_PALETTE.cyan,
    transparent: true,
    opacity: plateTex ? 0.72 : 0.14,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
    side: THREE.DoubleSide,
  });
  const disc = new THREE.Mesh(discGeom, discMat);
  disc.rotation.x = -Math.PI / 2;
  group.add(disc);
  disposables.push(discGeom, discMat);

  // 2. Sculpted brushed-gold outer astrolabe bevel rim
  const rimGeom = new THREE.TorusGeometry(radius * 1.01, 0.065, 12, 96);
  const rim = new THREE.Mesh(rimGeom, materials.goldArmor);
  rim.rotation.x = Math.PI / 2;
  group.add(rim);
  disposables.push(rimGeom);

  // 3. Outer counter-rotating segmented golden calibration arcs (3 sacred sweeps)
  const outerArcGroup = new THREE.Group();
  for (let i = 0; i < 3; i++) {
    const startAngle = (i * Math.PI * 2) / 3 + 0.14;
    const sweep = (Math.PI * 2) / 3 - 0.36;
    const arcGeom = new THREE.RingGeometry(radius * 0.9, radius * 0.945, 32, 1, startAngle, sweep);
    const arc = new THREE.Mesh(arcGeom, materials.goldFiligree);
    arc.rotation.x = -Math.PI / 2;
    arc.position.y = 0.02;
    outerArcGroup.add(arc);
    disposables.push(arcGeom);
  }
  group.add(outerArcGroup);

  // 4. Inner counter-rotating cyan Khaydarin targeting arcs
  const innerArcGroup = new THREE.Group();
  const cyanArcMat = new THREE.MeshBasicMaterial({
    color: PROTOSS_PALETTE.cyan,
    transparent: true,
    opacity: 0.36,
    blending: THREE.AdditiveBlending,
    side: THREE.DoubleSide,
    depthWrite: false,
  });
  disposables.push(cyanArcMat);

  for (let i = 0; i < 4; i++) {
    const startAngle = (i * Math.PI) / 2 + 0.18;
    const sweep = Math.PI / 2 - 0.42;
    const arcGeom = new THREE.RingGeometry(radius * 0.58, radius * 0.605, 24, 1, startAngle, sweep);
    const arc = new THREE.Mesh(arcGeom, cyanArcMat);
    arc.rotation.x = -Math.PI / 2;
    arc.position.y = 0.03;
    innerArcGroup.add(arc);
    disposables.push(arcGeom);
  }
  group.add(innerArcGroup);

  return { group, innerArcGroup, outerArcGroup };
}

/**
 * Faceted Protoss Khala Energy Conduit (diamond-section crystal energy ribbon +
 * gilded socket collars at endpoints). Replaces generic matte round tubes.
 */
export function createKhalaConduit(
  curve: THREE.Curve<THREE.Vector3>,
  radius: number,
  colorHex: number,
  materials: ProtossMaterialSet,
  disposables: Disposable[]
): THREE.Group {
  const group = new THREE.Group();

  // Inner sharp faceted psionic core (4 radial segments = diamond blade profile)
  const coreGeom = new THREE.TubeGeometry(curve, 36, Math.max(0.025, radius * 0.48), 4, false);
  const coreMat = new THREE.MeshBasicMaterial({
    color: new THREE.Color(colorHex).lerp(new THREE.Color(0xffffff), 0.35),
    transparent: true,
    opacity: 0.82,
    blending: THREE.AdditiveBlending,
    depthWrite: false,
  });
  const core = new THREE.Mesh(coreGeom, coreMat);
  group.add(core);

  // Outer translucent faceted plasma ribbon
  const sheathGeom = new THREE.TubeGeometry(curve, 36, Math.max(0.055, radius), 6, false);
  const sheathMat = new THREE.MeshStandardMaterial({
    color: colorHex,
    emissive: colorHex,
    emissiveIntensity: 0.45,
    metalness: 0.25,
    roughness: 0.15,
    transparent: true,
    opacity: 0.28,
    depthWrite: false,
  });
  const sheath = new THREE.Mesh(sheathGeom, sheathMat);
  group.add(sheath);

  // Golden socket rings anchoring start & end points
  const pStart = curve.getPoint(0.04);
  const pEnd = curve.getPoint(0.96);
  const tStart = curve.getTangent(0.04).normalize();
  const tEnd = curve.getTangent(0.96).normalize();
  const collarGeom = new THREE.TorusGeometry(Math.max(0.09, radius * 1.25), 0.022, 6, 6);
  const zAxis = new THREE.Vector3(0, 0, 1);

  const startCollar = new THREE.Mesh(collarGeom, materials.goldArmor);
  startCollar.position.copy(pStart);
  startCollar.quaternion.setFromUnitVectors(zAxis, tStart);

  const endCollar = new THREE.Mesh(collarGeom, materials.goldArmor);
  endCollar.position.copy(pEnd);
  endCollar.quaternion.setFromUnitVectors(zAxis, tEnd);

  group.add(startCollar, endCollar);
  disposables.push(coreGeom, coreMat, sheathGeom, sheathMat, collarGeom);

  return group;
}

/**
 * Sculpted 3D Protoss Phase-Prism Vessel (swept golden twin-wing armor hull
 * cradling a levitating Khaydarin cyan crystal core + tilted astrolabe ring).
 */
export function createPhasePrismVessel(
  materials: ProtossMaterialSet,
  disposables: Disposable[]
): { group: THREE.Group; crystal: THREE.Mesh; ring: THREE.Mesh } {
  const group = new THREE.Group();

  // Central levitating Khaydarin crystal core
  const crystalGeom = new THREE.OctahedronGeometry(0.68, 0);
  const crystalMat = new THREE.MeshStandardMaterial({
    color: PROTOSS_PALETTE.cyan,
    emissive: PROTOSS_PALETTE.cyan,
    emissiveIntensity: 1.15,
    metalness: 0.2,
    roughness: 0.08,
    transparent: true,
    opacity: 0.92,
  });
  const crystal = new THREE.Mesh(crystalGeom, crystalMat);
  crystal.scale.set(1.45, 0.72, 0.72);
  group.add(crystal);

  // Twin swept golden armor wing blades (dorsal & ventral)
  const wingGeom = createChevronBladeGeometry(2.15, 1.05);
  const topWing = new THREE.Mesh(wingGeom, materials.goldArmor);
  topWing.rotation.z = -Math.PI / 2;
  topWing.position.set(-0.15, 0.85, 0);

  const botWing = new THREE.Mesh(wingGeom, materials.goldArmor);
  botWing.rotation.z = -Math.PI / 2;
  botWing.scale.y = -1;
  botWing.position.set(-0.15, -0.85, 0);

  // Obsidian-bronze side armor chevrons
  const sideWingA = new THREE.Mesh(wingGeom, materials.bronzeChassis);
  sideWingA.rotation.z = -Math.PI / 2;
  sideWingA.rotation.x = Math.PI / 2;
  sideWingA.scale.setScalar(0.78);
  sideWingA.position.set(-0.2, 0, 0.75);

  const sideWingB = new THREE.Mesh(wingGeom, materials.bronzeChassis);
  sideWingB.rotation.z = -Math.PI / 2;
  sideWingB.rotation.x = -Math.PI / 2;
  sideWingB.scale.setScalar(0.78);
  sideWingB.position.set(-0.2, 0, -0.75);

  // Tilted gilded warp gyroscope ring
  const ringGeom = new THREE.TorusGeometry(1.68, 0.055, 12, 64);
  const ring = new THREE.Mesh(ringGeom, materials.goldArmor);
  ring.rotation.y = Math.PI / 2.25;

  group.add(topWing, botWing, sideWingA, sideWingB, ring);
  disposables.push(crystalGeom, crystalMat, wingGeom, ringGeom);

  return { group, crystal, ring };
}
