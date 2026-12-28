import { useEffect, useRef } from 'react';
import type { AgentState } from './types';

interface PearlOrbProps {
  size: number;
  state: AgentState;
}

const VERT_SRC = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
`;

// Real-time ray-projected frosted pearl crystal sphere with counter-flowing liquid-silk
// internal ribbons, Fresnel rim depth, subtle opalescent refraction, and specular lens glint.
const FRAG_SRC = `#version 300 es
precision highp float;

in vec2 v_uv;
out vec4 fragColor;

uniform float u_time;
uniform float u_energy;
uniform vec3 u_tint;

float hash(vec2 p) {
  return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453123);
}

float noise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  f = f * f * (3.0 - 2.0 * f);
  float a = hash(i);
  float b = hash(i + vec2(1.0, 0.0));
  float c = hash(i + vec2(0.0, 1.0));
  float d = hash(i + vec2(1.0, 1.0));
  return mix(mix(a, b, f.x), mix(c, d, f.x), f.y);
}

float fbm(vec2 p) {
  float v = 0.0;
  float amp = 0.52;
  mat2 rot = mat2(0.8, 0.6, -0.6, 0.8);
  for (int i = 0; i < 4; i++) {
    v += amp * noise(p);
    p = rot * p * 2.02;
    amp *= 0.5;
  }
  return v;
}

void main() {
  vec2 p = (v_uv - 0.5) * 2.06;
  float r2 = dot(p, p);
  float r = sqrt(r2);

  // Crisp anti-aliased sphere mask
  float aa = 0.025;
  float alpha = 1.0 - smoothstep(1.0 - aa, 1.0 + aa, r);
  if (alpha <= 0.001) {
    fragColor = vec4(0.0);
    return;
  }

  // Spherical surface normal for true 3D lens projection & Fresnel optics
  float z = sqrt(max(0.0, 1.0 - min(r2, 1.0)));
  vec3 N = normalize(vec3(p.x, p.y, z));
  vec3 V = vec3(0.0, 0.0, 1.0);
  float fresnel = pow(1.0 - max(dot(N, V), 0.0), 2.4);

  // Subtle glass refraction coordinates inside the crystal orb
  vec2 refr = p / (0.68 + 0.45 * z);
  float t = u_time * (0.28 + u_energy * 0.48);

  // Graceful S-curve swirling silk ribbons matching the Nano Banana pearl orb
  float angle = atan(refr.y, refr.x);
  float swirl = angle + 1.45 * r - t * 0.75;
  vec2 sp = vec2(cos(swirl), sin(swirl)) * r;

  float qx = fbm(sp * 1.9 + vec2(t * 0.35, -t * 0.25));
  float qy = fbm(sp * 1.9 + vec2(-t * 0.28, t * 0.41) + vec2(3.7, 1.9));
  float fold = fbm(refr * 2.1 + 1.35 * vec2(qx, qy) - vec2(t * 0.2, t * 0.16));

  // Crisp silk-ribbon ridge highlight (creates those sculptural satin liquid folds)
  float ribbonA = 1.0 - abs(sin((refr.x * 2.3 + refr.y * 1.4 + qx * 2.4 - t * 0.5) * 1.6));
  ribbonA = pow(clamp(ribbonA, 0.0, 1.0), 3.0);

  float ribbonB = 1.0 - abs(cos((refr.y * 2.2 - refr.x * 1.5 + qy * 2.3 + t * 0.42) * 1.5));
  ribbonB = pow(clamp(ribbonB, 0.0, 1.0), 3.6);

  float silk = clamp(ribbonA * 0.65 + ribbonB * 0.52 + fold * 0.35, 0.0, 1.0);

  // Porcelain crystal palette: warm alabaster, dove silver, soft quartz shadow, whisper of tint
  vec3 deepQuartz = vec3(0.67, 0.70, 0.75);
  vec3 warmSilver = vec3(0.84, 0.85, 0.87);
  vec3 purePearl  = vec3(0.985, 0.985, 0.992);
  vec3 opalescent = mix(vec3(0.87, 0.92, 0.97), u_tint, 0.42);

  vec3 col = mix(deepQuartz, warmSilver, smoothstep(0.12, 0.65, fold));
  col = mix(col, purePearl, smoothstep(0.28, 0.88, silk));
  // Subtle iridescent tint along grazing internal folds
  col = mix(col, opalescent, fresnel * 0.42 + ribbonB * 0.18);

  // Soft studio top-left directional key light + subtle lower-right ambient bounce
  vec3 L1 = normalize(vec3(-0.55, 0.68, 0.75));
  vec3 L2 = normalize(vec3(0.62, -0.58, 0.42));
  float diff = clamp(dot(N, L1), 0.0, 1.0);
  float bounce = clamp(dot(N, L2), 0.0, 1.0);
  col *= 0.84 + 0.18 * diff;
  col += vec3(0.95, 0.97, 1.0) * bounce * 0.09;

  // Lower-right subtle internal glass depth shadow (keeps orb legible on white wallpapers!)
  float rimShadow = smoothstep(0.35, 0.98, r) * clamp(-dot(N, L1) * 0.8 + 0.45, 0.0, 1.0);
  col -= vec3(0.14, 0.15, 0.17) * rimShadow * 0.65;

  // Sharp curved optical lens specular crescent (top-left Leica glass reflection)
  vec3 H = normalize(L1 + V);
  float specTight = pow(max(dot(N, H), 0.0), 42.0) * 0.78;
  float specBroad = pow(max(dot(N, H), 0.0), 8.0) * 0.16;

  // Thin crisp white crystal rim highlight
  float rimGlint = smoothstep(0.76, 0.97, r) * (0.32 + 0.45 * clamp(dot(N, L1) + 0.25, 0.0, 1.0));
  col += vec3(1.0) * (specTight + specBroad + rimGlint * 0.36);

  // Subtle hairline outer bevel ring so the sphere reads crisply against pure white backgrounds
  float outerEdge = smoothstep(0.91, 0.985, r);
  col = mix(col, vec3(0.72, 0.74, 0.78), outerEdge * 0.35);

  fragColor = vec4(clamp(col, 0.0, 1.0), alpha);
}
`;

function tintForState(state: AgentState): [number, number, number] {
  switch (state) {
    case 'listening':
      return [0.98, 0.86, 0.68]; // warm champagne pearl
    case 'awaiting_confirm':
    case 'stopped':
      return [0.98, 0.72, 0.78]; // subtle rose quartz
    case 'acting':
    case 'thinking':
      return [0.76, 0.90, 0.99]; // cool glacier crystal
    default:
      return [0.89, 0.93, 0.97]; // neutral opalescent pearl
  }
}

function energyForState(state: AgentState): number {
  switch (state) {
    case 'acting':
      return 1.35;
    case 'thinking':
      return 1.0;
    case 'listening':
      return 1.15;
    case 'guiding':
      return 0.75;
    default:
      return 0.22;
  }
}

export function PearlOrb({ size, state }: PearlOrbProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const stateRef = useRef<AgentState>(state);
  stateRef.current = state;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
    canvas.width = Math.round(size * dpr);
    canvas.height = Math.round(size * dpr);

    const gl = canvas.getContext('webgl2', {
      alpha: true,
      antialias: true,
      premultipliedAlpha: false,
      powerPreference: 'default',
    });

    if (!gl) {
      // Graceful 2D porcelain crystal fallback
      const ctx = canvas.getContext('2d');
      if (ctx) {
        ctx.scale(dpr, dpr);
        const g = ctx.createRadialGradient(
          size * 0.34,
          size * 0.3,
          size * 0.06,
          size * 0.5,
          size * 0.5,
          size * 0.49,
        );
        g.addColorStop(0, '#ffffff');
        g.addColorStop(0.55, '#eceef2');
        g.addColorStop(0.88, '#c5cbd4');
        g.addColorStop(1, '#adb4bf');
        ctx.beginPath();
        ctx.arc(size / 2, size / 2, size * 0.48, 0, Math.PI * 2);
        ctx.fillStyle = g;
        ctx.fill();
      }
      return;
    }

    const compile = (type: number, src: string) => {
      const sh = gl.createShader(type);
      if (!sh) return null;
      gl.shaderSource(sh, src);
      gl.compileShader(sh);
      if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
        gl.deleteShader(sh);
        return null;
      }
      return sh;
    };

    const vs = compile(gl.VERTEX_SHADER, VERT_SRC);
    const fs = compile(gl.FRAGMENT_SHADER, FRAG_SRC);
    if (!vs || !fs) return;

    const prog = gl.createProgram();
    if (!prog) return;
    gl.attachShader(prog, vs);
    gl.attachShader(prog, fs);
    gl.linkProgram(prog);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) return;

    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(
      gl.ARRAY_BUFFER,
      new Float32Array([-1, -1, 1, -1, -1, 1, -1, 1, 1, -1, 1, 1]),
      gl.STATIC_DRAW,
    );

    const locPos = gl.getAttribLocation(prog, 'a_pos');
    const locTime = gl.getUniformLocation(prog, 'u_time');
    const locEnergy = gl.getUniformLocation(prog, 'u_energy');
    const locTint = gl.getUniformLocation(prog, 'u_tint');

    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.useProgram(prog);
    gl.enableVertexAttribArray(locPos);
    gl.vertexAttribPointer(locPos, 2, gl.FLOAT, false, 0, 0);

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    let rafId = 0;
    let start = performance.now();
    let curEnergy = energyForState(stateRef.current);
    let curTint = tintForState(stateRef.current);

    const draw = (now: number) => {
      const targetEnergy = energyForState(stateRef.current);
      const targetTint = tintForState(stateRef.current);
      curEnergy += (targetEnergy - curEnergy) * 0.08;
      curTint = [
        curTint[0] + (targetTint[0] - curTint[0]) * 0.08,
        curTint[1] + (targetTint[1] - curTint[1]) * 0.08,
        curTint[2] + (targetTint[2] - curTint[2]) * 0.08,
      ];

      const elapsed = reducedMotion ? 1.8 : (now - start) / 1000;
      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.uniform1f(locTime, elapsed);
      gl.uniform1f(locEnergy, curEnergy);
      gl.uniform3f(locTint, curTint[0], curTint[1], curTint[2]);
      gl.drawArrays(gl.TRIANGLES, 0, 6);

      if (!reducedMotion) {
        rafId = requestAnimationFrame(draw);
      }
    };

    rafId = requestAnimationFrame(draw);

    return () => {
      cancelAnimationFrame(rafId);
      gl.deleteBuffer(buf);
      gl.deleteProgram(prog);
      gl.deleteShader(vs);
      gl.deleteShader(fs);
    };
  }, [size]);

  return (
    <canvas
      ref={canvasRef}
      style={{
        width: `${size}px`,
        height: `${size}px`,
        display: 'block',
        pointerEvents: 'none',
      }}
    />
  );
}
