import { useEffect, useRef } from 'react';
import * as THREE from 'three';
import {
  isWebGLAvailable,
  observeConsoleTheme,
  prefersStaticMotion,
  type Disposable,
} from './appleOpticalPrimitives';

const SILK_CAUSTIC_VERTEX_SHADER = /* glsl */ `
  varying vec2 vUv;
  void main() {
    vUv = uv;
    gl_Position = vec4(position.xy, 0.0, 1.0);
  }
`;

const SILK_CAUSTIC_FRAGMENT_SHADER = /* glsl */ `
  precision mediump float;

  uniform float uTime;
  uniform vec2 uResolution;
  uniform float uLightMode;
  varying vec2 vUv;

  void main() {
    float aspect = max(uResolution.x / max(uResolution.y, 1.0), 0.5);
    vec2 p = (vUv - 0.5) * vec2(aspect, 1.0);

    // Slow, buttery domain-warped liquid-glass silk coordinates
    float t = uTime * 0.14;
    vec2 q = p;
    q.x += 0.24 * sin(p.y * 2.3 + t) + 0.12 * cos(p.x * 1.9 - t * 0.7);
    q.y += 0.22 * cos(p.x * 2.1 - t * 0.85) + 0.11 * sin(p.y * 2.7 + t * 0.6);

    // Dual optical caustic interference ribbons
    float ribbonA = sin(q.x * 3.2 + q.y * 2.4 - t * 0.9);
    float ribbonB = cos(q.x * 2.5 - q.y * 3.4 + t * 0.65);
    float causticFold = pow(clamp(1.0 - abs(ribbonA * 0.62 + ribbonB * 0.38), 0.0, 1.0), 3.4);

    // Broad peripheral studio rim glow (leaves central reading plane extra calm)
    float radial = length(p * vec2(0.72, 0.95));
    float studioVignette = smoothstep(1.35, 0.18, radial);
    float silkEnvelope = causticFold * studioVignette;

    // Apple Optical Palette colors: Cyan (#64d2ff), Emerald (#30d158), Indigo (#5e5ce6)
    vec3 opticalCyan = vec3(0.392, 0.824, 1.000);
    vec3 empiricalEmerald = vec3(0.188, 0.820, 0.345);
    vec3 systemIndigo = vec3(0.369, 0.361, 0.902);

    float spectralMix = smoothstep(-0.7, 0.7, sin(q.x * 1.8 - t * 0.4));
    vec3 darkTint = mix(opticalCyan, systemIndigo, spectralMix);
    darkTint = mix(darkTint, empiricalEmerald, 0.24 * smoothstep(0.1, 0.9, vUv.y));

    // Light theme shifts to subtle pearl-cyan & soft indigo studio refraction
    vec3 lightTint = mix(vec3(0.18, 0.52, 0.78), vec3(0.34, 0.33, 0.76), spectralMix);
    vec3 tint = mix(darkTint, lightTint, uLightMode);

    // Strictly bounded 4.0% - 6.6% peak alpha so text contrast remains razor-sharp
    float baseSheen = 0.014 * studioVignette;
    float peakAlpha = mix(0.052, 0.038, uLightMode);
    float alpha = clamp(baseSheen + silkEnvelope * peakAlpha, 0.0, 0.066);

    gl_FragColor = vec4(tint, alpha);
  }
`;

/**
 * Ultra-subtle Apple Sequoia / visionOS liquid-glass silk-caustic ambient shader
 * rendered on an orthographic full-screen quad with DPR capped at 1.25.
 */
export function ThreeGalaxyCanvas() {
  const hostRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !isWebGLAvailable()) {
      return;
    }

    const staticMotion = prefersStaticMotion();
    let renderer: THREE.WebGLRenderer;
    try {
      renderer = new THREE.WebGLRenderer({
        alpha: true,
        antialias: false,
        powerPreference: 'low-power',
      });
    } catch {
      return;
    }

    const width = Math.max(host.clientWidth, window.innerWidth || 1280);
    const height = Math.max(host.clientHeight, window.innerHeight || 720);
    const dpr = Math.min(window.devicePixelRatio || 1, 1.25);
    renderer.setPixelRatio(dpr);
    renderer.setSize(width, height);
    renderer.domElement.className = 'three-canvas-layer';
    host.appendChild(renderer.domElement);

    const scene = new THREE.Scene();
    const camera = new THREE.OrthographicCamera(-1, 1, 1, -1, 0, 1);

    const disposables: Disposable[] = [];
    const uniforms = {
      uTime: { value: 0.85 },
      uResolution: { value: new THREE.Vector2(width, height) },
      uLightMode: { value: 0.0 },
    };

    const quadGeom = new THREE.PlaneGeometry(2, 2);
    const shaderMat = new THREE.ShaderMaterial({
      uniforms,
      vertexShader: SILK_CAUSTIC_VERTEX_SHADER,
      fragmentShader: SILK_CAUSTIC_FRAGMENT_SHADER,
      transparent: true,
      depthWrite: false,
      depthTest: false,
    });

    const quad = new THREE.Mesh(quadGeom, shaderMat);
    scene.add(quad);
    disposables.push(quadGeom, shaderMat);

    const disconnectTheme = observeConsoleTheme((isLight) => {
      uniforms.uLightMode.value = isLight ? 1.0 : 0.0;
      if (staticMotion) {
        renderer.render(scene, camera);
      }
    });

    const onResize = () => {
      const w = Math.max(host.clientWidth, window.innerWidth || 1280);
      const h = Math.max(host.clientHeight, window.innerHeight || 720);
      uniforms.uResolution.value.set(w, h);
      renderer.setSize(w, h);
      if (staticMotion) {
        renderer.render(scene, camera);
      }
    };
    window.addEventListener('resize', onResize);

    // Render deterministic initial frame immediately
    renderer.render(scene, camera);

    let rafId = 0;
    if (!staticMotion) {
      const start = performance.now();
      const renderFrame = (now: number) => {
        uniforms.uTime.value = 0.85 + (now - start) * 0.001;
        renderer.render(scene, camera);
        rafId = window.requestAnimationFrame(renderFrame);
      };
      rafId = window.requestAnimationFrame(renderFrame);
    }

    return () => {
      if (rafId) {
        window.cancelAnimationFrame(rafId);
      }
      disconnectTheme();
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
