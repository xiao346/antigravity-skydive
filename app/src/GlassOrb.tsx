import { useEffect, useRef, type MutableRefObject } from 'react';
import type { AgentState } from './types';

interface GlassOrbProps {
  size: number;
  state: AgentState;
  voiceLevel?: number;
  voiceLevelRef?: MutableRefObject<number>;
  mouseOffset?: { x: number; y: number };
  mouseOffsetRef?: MutableRefObject<{ x: number; y: number }>;
  showCausticShadow?: boolean;
  muted?: boolean;
}

const VERT_SRC = `#version 300 es
in vec2 a_pos;
out vec2 v_uv;
void main() {
  v_uv = a_pos * 0.5 + 0.5;
  gl_Position = vec4(a_pos, 0.0, 1.0);
}
`;

// Borderless Living Liquid-Silk Aurora Orb (WebGL2):
// - Zero hard outer glass shell / rim ring / concentric meniscus / hairline frame:
//   the luminous 3D orb floats freely with a subtle organic breathing contour and
//   silky center-weighted volumetric falloff that dissolves seamlessly into air.
// - True 3D volumetric 3-layer sweeping silk ribbons suspended inside a refracting
//   liquid-light sphere (IOR = 1.52) with chord-depth separation:
//     1) Deep inner aurora echo (84% refracted chord depth)
//     2) Mid-sphere sculpted multi-ribbon liquid silk folds (46% chord depth) with
//        pearlescent 3D crossing hot-spots and subtle internal Snell RGB crest dispersion
//     3) Front-dome shimmering iridescent veil (20% chord depth) with champagne-gold glints
// - Ultra-refined liquid jewel palette: sapphire cyan, iridescent amethyst violet,
//   opalescent rose-pearl, and warm champagne-gold micro-glints; vibrant & sculptural
//   on BOTH pure white windows and dark wallpapers without needing any outer border.
// - Preserves continuous u_phase integration (ZERO spin jumps), adaptive frame pacing,
//   and u_muted calm moonstone state.
const FRAG_SRC = `#version 300 es
precision highp float;

in vec2 v_uv;
out vec4 fragColor;

uniform float u_time;
uniform float u_phase;
uniform float u_energy;
uniform float u_voice;
uniform float u_danger;
uniform float u_muted;
uniform vec2 u_tilt;
uniform float u_shadow;
uniform float u_aa;

mat2 rot(float a) {
  float c = cos(a), s = sin(a);
  return mat2(c, -s, s, c);
}

// Sweeping 3D Fluid Optical Silk Ribbon (organically curved aurora veil — zero rigid sticks or closed loops!):
// Models a translucent liquid-silk sheet sweeping smoothly across the refracted volume
// with graceful spherical wrap, helical 3D twist, soft luminous fold crest, and gossamer translucency.
// Returns vec3(opticalDensity, luminousCrest, microLuster).
vec3 auroraSilkRibbon(
  vec2 p,
  vec2 offset,
  float angle,
  float freq,
  float wavePhase,
  float waveAmp,
  float arch,
  float widthMin,
  float widthMax,
  float twistOffset,
  float sharpness
) {
  vec2 u = rot(angle) * (p - offset);

  // Graceful spherical-wrapping S-curve + bow arch so ribbons curve organically across the 3D volume
  float spine = sin(u.x * freq + wavePhase) * waveAmp
              + cos(u.x * (freq * 0.56) - wavePhase * 0.60) * (waveAmp * 0.46)
              + arch * (u.x * u.x - 0.30);
  float dy = u.y - spine;

  // Smooth helical 3D ribbon twist: ribbon swells like liquid organza as it turns in 3D space
  float twist = 0.5 + 0.5 * cos(u.x * 1.25 + wavePhase * 0.54 + twistOffset);
  float halfW = mix(widthMin, widthMax, twist);
  float ndy = dy / max(halfW, 0.055);

  // Wide, silky lengthwise fade so ribbons flow freely all the way toward the feathered boundary
  float lenMask = exp(-pow(u.x * 0.46, 2.0));

  // Silky luminous folded crest (softly gleaming organza edge, never harsh chalk line)
  float crestMain = exp(-pow((ndy - 0.58) * (3.10 * sharpness), 2.0));
  // Delicate opposite edge whisper for 3D folded thickness
  float crestOpp  = exp(-pow((ndy + 0.68) * (4.15 * sharpness), 2.0)) * 0.34;
  // Soft inner harmonic silk ripple
  float pleat = exp(-pow((ndy - 0.14 * sin(u.x * 2.4 + wavePhase)) * (2.60 * sharpness), 2.0)) * 0.45;

  // Translucent liquid-silk veil: rich jewel chroma near the curled crest, dissolving into fluid light
  float bodyGrad = smoothstep(-1.28, 0.72, ndy);
  float veil = smoothstep(1.40, 0.16, abs(ndy)) * (0.22 + 0.78 * bodyGrad);

  // Directional liquid-silk luster catching high-curvature fold crests
  float sheen = (crestMain + pleat * 0.55) * (0.42 + 0.58 * pow(0.5 + 0.5 * sin(u.x * 3.0 - wavePhase * 0.85), 2.0));

  float body = clamp((veil * 0.78 + crestMain * 0.78 + crestOpp * 0.34 + pleat * 0.40) * lenMask, 0.0, 1.0);
  float glow = clamp((crestMain * 0.90 + crestOpp * 0.28 + pleat * 0.42) * lenMask, 0.0, 1.0);
  float luster = clamp(sheen * lenMask, 0.0, 1.0);
  return vec3(body, glow, luster);
}

vec3 screenBlend(vec3 base, vec3 addCol) {
  return 1.0 - (1.0 - clamp(base, 0.0, 1.0)) * (1.0 - clamp(addCol, 0.0, 1.0));
}

void main() {
  // Generous borderless canvas framing: leaves >= 1.23r clearance in every direction so
  // the organic breathing silhouette and soft ambient aura NEVER clip against the 74px bounds.
  vec2 center = u_shadow > 0.5 ? vec2(0.5, 0.52) : vec2(0.5, 0.5);
  float radius = u_shadow > 0.5 ? 0.388 : 0.412;

  vec2 p = (v_uv - center) / radius;
  float r2 = dot(p, p);
  float r = sqrt(r2);

  // Continuous phase integration (u_phase) decoupled from u_time -> ZERO spin jumps!
  float t = u_time;
  float flow = u_phase;
  float vClamped = clamp(u_voice, 0.0, 1.35);
  float vNorm = clamp(u_voice, 0.0, 1.0);

  // 1) Living Zero-Gravity Fluid Contour (no rigid glass frame trapping the sphere!)
  float ang = atan(p.y, p.x);
  float morphAmp = mix(0.028 + u_energy * 0.016 + vClamped * 0.044, 0.005, u_muted);
  float organicWave =
      sin(ang * 2.0 + flow * 1.15) * 0.45
    + cos(ang * 3.0 - flow * 0.88 + 1.1) * 0.35
    + sin(ang * 4.0 + flow * 1.45 - 0.6) * 0.20;

  // Calm organic breathing at idle, fluid sound-wave expansion when listening
  float breathAmp = mix(0.022, 0.005, u_muted);
  float breath = 1.0
    + sin(flow * 2.45) * breathAmp
    + vClamped * (0.045 * sin(t * 4.5) + 0.020 * cos(t * 7.1));

  float rEdge = clamp(breath + organicWave * morphAmp, 0.89, 1.07);
  float rEff = r / rEdge;

  // Fast early discard outside the soft ambient mist
  float canvasLimit = u_shadow > 0.5 ? 1.23 : 1.19;
  if (rEff > 1.24 || r > canvasLimit) {
    fragColor = vec4(0.0);
    return;
  }

  // 2) True 3D Volumetric Hemisphere Geometry & Internal Snell Fluid Refraction (IOR = 1.52)
  vec2 pNorm = p / rEdge;
  float rSurf = min(rEff, 0.998);
  float rSurf2 = rSurf * rSurf;
  float z = sqrt(max(0.0, 1.0 - rSurf2));
  vec2 pSurf = (rEff > 0.0001) ? (pNorm * (rSurf / rEff)) : vec2(0.0);
  vec3 P0 = vec3(pSurf, z);
  vec3 N = normalize(P0);
  vec3 V = vec3(0.0, 0.0, 1.0);

  // Physical Snell refracted ray inside the luminous liquid volume (IOR = 1.52)
  vec3 T_mid = refract(-V, N, 1.0 / 1.52);

  // Exact geometric chord length through the unit sphere along the refracted ray
  float tExit = max(-2.0 * dot(P0, T_mid), 0.001);

  // 3 depth-separated 3D internal optical layers along the Snell-refracted ray:
  //   qBack  (84% chord depth) -> deep rear aurora echo
  //   qMid   (46% chord depth) -> mid-sphere optical core with authentic spherical magnification
  //   qFront (20% chord depth) -> front-dome shimmering iridescent veil
  vec3 pBack3  = P0 + (0.84 * tExit) * T_mid;
  vec3 pMid3   = P0 + (0.46 * tExit) * T_mid;
  vec3 pFront3 = P0 + (0.20 * tExit) * T_mid;

  // Organic fluid liquid-crystal swirl field inside the sphere
  float swirlAmp = 0.165 + vNorm * 0.085 + u_energy * 0.036;
  vec2 qBackRaw  = (pBack3.xy  * 1.54 + u_tilt * 0.125) / breath;
  vec2 qMidRaw   = (pMid3.xy   * 1.34 + u_tilt * 0.020) / breath;
  vec2 qFrontRaw = (pFront3.xy * 1.10 - u_tilt * 0.095) / breath;

  vec2 flowCurlMid = vec2(
    sin(qMidRaw.y * 2.25 + flow * 0.72),
    cos(qMidRaw.x * 2.25 - flow * 0.62)
  ) * swirlAmp;
  vec2 flowCurlBack = vec2(
    sin(qBackRaw.y * 1.95 - flow * 0.56),
    cos(qBackRaw.x * 1.95 + flow * 0.50)
  ) * (swirlAmp * 0.90);
  vec2 flowCurlFront = vec2(
    sin(qFrontRaw.y * 2.50 + flow * 0.78 + 1.2),
    cos(qFrontRaw.x * 2.50 - flow * 0.68 + 0.8)
  ) * (swirlAmp * 0.80);

  vec2 qBack  = qBackRaw  + flowCurlBack;
  vec2 qMid   = qMidRaw   + flowCurlMid;
  vec2 qFront = qFrontRaw + flowCurlFront;

  // 3) Ultra-Refined Liquid Jewel Palette:
  // Sapphire Cyan, Iridescent Amethyst Violet, Opalescent Rose-Pearl, Warm Champagne-Gold
  vec3 cSapphire  = vec3(0.06, 0.34, 0.94);
  vec3 cCyan      = vec3(0.08, 0.84, 0.99);
  vec3 cAmethyst  = vec3(0.49, 0.25, 0.95);
  vec3 cRosePearl = vec3(0.95, 0.39, 0.72);
  vec3 cChampagne = vec3(1.00, 0.88, 0.64);

  if (u_voice > 0.01) {
    // Fluid listening resonance: luminous aquamarine-mint + opalescent coral-rose + champagne shimmer
    cCyan      = mix(cCyan,      vec3(0.08, 0.97, 0.89), vNorm * 0.55);
    cRosePearl = mix(cRosePearl, vec3(1.00, 0.46, 0.62), vNorm * 0.50);
    cAmethyst  = mix(cAmethyst,  vec3(0.68, 0.36, 0.98), vNorm * 0.38);
    cChampagne = mix(cChampagne, vec3(1.00, 0.93, 0.74), vNorm * 0.46);
  }
  if (u_danger > 0.01) {
    // Translucent pigeon-blood ruby & rose-quartz glow
    cSapphire  = mix(cSapphire,  vec3(0.64, 0.06, 0.22), u_danger);
    cCyan      = mix(cCyan,      vec3(1.00, 0.42, 0.50), u_danger);
    cAmethyst  = mix(cAmethyst,  vec3(0.84, 0.10, 0.32), u_danger);
    cRosePearl = mix(cRosePearl, vec3(0.98, 0.16, 0.34), u_danger);
    cChampagne = mix(cChampagne, vec3(1.00, 0.78, 0.68), u_danger);
  }
  if (u_muted > 0.005) {
    // Serene moonstone-platinum muted orb
    vec3 muteCool = vec3(0.45, 0.52, 0.63);
    vec3 muteIris = vec3(0.54, 0.55, 0.66);
    vec3 muteRose = vec3(0.69, 0.59, 0.62);
    cSapphire  = mix(cSapphire,  muteCool * 0.86, u_muted * 0.82);
    cCyan      = mix(cCyan,      vec3(0.58, 0.68, 0.77), u_muted * 0.80);
    cAmethyst  = mix(cAmethyst,  muteIris, u_muted * 0.82);
    cRosePearl = mix(cRosePearl, muteRose, u_muted * 0.80);
    cChampagne = mix(cChampagne, vec3(0.82, 0.80, 0.77), u_muted * 0.74);
  }

  // Fluid wave undulation: serene breathing at idle, expanded sound-wave sweep in listening, silky glide in acting
  float waveAmp = 0.255 + vClamped * 0.160 + u_energy * 0.056;
  float driftR  = 0.078 + vClamped * 0.038 + u_energy * 0.020;

  // --- LAYER 1: Deep Inner Aurora Echo (84% chord depth) ---
  vec2 offBackSap = vec2(cos(-flow * 0.34 + 0.9), sin(flow * 0.28 + 2.5)) * driftR;
  vec2 offBackAme = vec2(cos(flow * 0.30 + 3.9),  sin(-flow * 0.32 + 1.2)) * driftR;

  vec3 lBackSap = auroraSilkRibbon(
    qBack, offBackSap, -0.45 + flow * 0.20,
    1.65, flow * 0.92 + 0.7, waveAmp * 0.90, 0.48,
    0.26, 0.56 + vNorm * 0.08, 0.4, 0.72
  );
  vec3 lBackAme = auroraSilkRibbon(
    qBack, offBackAme, 1.05 - flow * 0.18,
    1.55, -flow * 0.82 + 2.6, waveAmp * 0.94, -0.46,
    0.24, 0.52 + u_energy * 0.06, 2.2, 0.70
  );

  // --- LAYER 2: Mid-Sphere Sculpted Sweeping Aurora Ribbons (Hero Focal Core, 46% chord depth) ---
  vec2 offMidCyan = vec2(cos(flow * 0.40 + 0.35),  sin(flow * 0.36 + 1.15)) * (driftR * 0.90);
  vec2 offMidRose = vec2(cos(-flow * 0.37 + 2.55), sin(-flow * 0.34 + 0.45)) * (driftR * 0.90);
  vec2 offMidAme  = vec2(cos(flow * 0.32 + 4.35),  sin(flow * 0.38 + 3.15)) * (driftR * 0.84);

  float angCyan = 0.42 + flow * 0.24;
  float angRose = -0.78 - flow * 0.21;
  float angAme  = 1.56 + flow * 0.19;

  vec3 lMidCyan = auroraSilkRibbon(
    qMid, offMidCyan, angCyan,
    1.85, flow * 1.14, waveAmp * 1.04, 0.54,
    0.20, 0.47 + vNorm * 0.11 + u_energy * 0.05, 0.0, 1.00
  );
  vec3 lMidRose = auroraSilkRibbon(
    qMid, offMidRose, angRose,
    1.78, flow * 1.06 + 1.9, waveAmp * 1.06, -0.52,
    0.19, 0.45 + vNorm * 0.10 + u_energy * 0.05, 1.8, 1.00
  );
  vec3 lMidAme = auroraSilkRibbon(
    qMid, offMidAme, angAme,
    1.68, -flow * 0.98 + 3.3, waveAmp * 0.96, 0.46,
    0.18, 0.42 + vNorm * 0.08, 3.4, 0.92
  );

  // Fast internal Snell RGB crest dispersion derived directly from hero silk crests (zero extra ribbon passes!)
  float midRoseDispR = lMidRose.y * (0.78 + 0.22 * smoothstep(-0.4, 0.7, pNorm.x));
  float midCyanDispB = lMidCyan.y * (0.78 + 0.22 * smoothstep(-0.4, 0.7, -pNorm.x));

  // --- LAYER 3: Front-Dome Shimmering Veil (20% chord depth) ---
  vec2 offFrontVeil = vec2(cos(-flow * 0.32 + 4.9), sin(flow * 0.36 + 0.9)) * (driftR * 0.82);
  vec3 lFrontVeil = auroraSilkRibbon(
    qFront, offFrontVeil, -0.22 + flow * 0.18,
    1.95, flow * 1.22 + 4.2, waveAmp * 0.92, -0.58,
    0.13, 0.33 + vNorm * 0.07, 2.7, 1.08
  );

  // Open containment masks so liquid silk dances all the way to the soft borderless edge
  float backContain  = smoothstep(1.08, 0.56, rEff);
  float midContain   = smoothstep(1.06, 0.50, rEff);
  float frontContain = smoothstep(1.02, 0.44, rEff);

  // Compose Layer 1: Deep aurora volume
  float wBackSap = lBackSap.x * backContain * 0.78;
  float wBackAme = lBackAme.x * backContain * 0.70;
  float backDensity = clamp(1.0 - exp(-(wBackSap + wBackAme) * 1.52), 0.0, 1.0);
  vec3 backCol = (cSapphire * wBackSap + cAmethyst * wBackAme) / max(wBackSap + wBackAme, 0.001);
  backCol = pow(clamp(backCol, 0.001, 1.0), vec3(1.10)) * (0.84 + 0.28 * (lBackSap.y + lBackAme.y) * 0.5);

  // Compose Layer 2: Mid-sphere sculpted aurora silk (crystalline jewel clarity!)
  float wMidCyan = lMidCyan.x * midContain * 1.15;
  float wMidRose = lMidRose.x * midContain * 1.08;
  float wMidAme  = lMidAme.x  * midContain * 0.94;
  float midRaw = wMidCyan + wMidRose + wMidAme;
  float midDensity = clamp(1.0 - exp(-midRaw * 1.60), 0.0, 1.0);
  vec3 midPigment = (cCyan * wMidCyan + cRosePearl * wMidRose + cAmethyst * wMidAme) / max(midRaw, 0.001);

  float midCrest = clamp((lMidCyan.y * 0.46 + lMidRose.y * 0.44 + lMidAme.y * 0.30) * midContain, 0.0, 1.0);
  vec3 midDeep = pow(clamp(midPigment, 0.001, 1.0), vec3(1.10)) * 0.92;
  vec3 midBright = clamp(midPigment * 1.18 + vec3(0.06, 0.07, 0.10), 0.0, 1.0);
  vec3 midCol = mix(midDeep, midBright, midCrest);
  // Subtle physical Snell dispersion glint on the ribbon crests
  vec3 internalDisp = vec3(midRoseDispR * 0.24, 0.0, midCyanDispB * 0.26) * midContain * smoothstep(0.20, 0.88, rEff);
  midCol = screenBlend(midCol, internalDisp);

  // Compose Layer 3: Front-dome shimmering veil
  float wFront = lFrontVeil.x * frontContain * 0.66;
  float frontCrest = lFrontVeil.y * frontContain;
  vec3 frontTint = mix(mix(cCyan, cRosePearl, 0.48), vec3(0.96, 0.98, 1.00), 0.44);

  // Luminous pearlescent hot-spots + warm champagne-gold micro-glints where 3D ribbons cross!
  float crossMid = pow(lMidCyan.y * lMidRose.y, 1.30)
                 + pow(lMidRose.y * lMidAme.y, 1.48) * 0.72
                 + pow(lMidCyan.y * lMidAme.y, 1.52) * 0.66;
  float crossFront = pow(lFrontVeil.y * max(lMidCyan.y, lMidRose.y), 1.40) * 0.88;
  float pearlHotspot = clamp((crossMid * 1.90 + crossFront * 1.55) * midContain, 0.0, 0.92);

  float glintField = (lMidRose.z * lFrontVeil.z + lMidCyan.z * lMidRose.z * 0.72) * midContain;
  float champagneGlint = clamp(pow(glintField, 1.22) * 2.55 + pearlHotspot * 0.56, 0.0, 0.92) * (1.0 - u_muted * 0.74);

  // Live outer chromatic hue (never fades to black!) so the feathered perimeter carries the living ribbon colors
  float rawMidSum = lMidCyan.x + lMidRose.x + lMidAme.x;
  vec3 liveEdgeHue = (cCyan * (lMidCyan.x + 0.14)
                    + cRosePearl * (lMidRose.x + 0.12)
                    + cAmethyst * (lMidAme.x + 0.10))
                   / (rawMidSum + 0.36);

  // 4) Volumetric Translucent Liquid-Light Core + Back-to-Front Compositing (NO outer glass wall!)
  vec3 coreTop = mix(vec3(0.46, 0.76, 1.00), vec3(0.98, 0.46, 0.60), u_danger);
  vec3 coreBot = mix(vec3(0.12, 0.26, 0.70), vec3(0.52, 0.08, 0.22), u_danger);
  if (u_muted > 0.005) {
    coreTop = mix(coreTop, vec3(0.62, 0.68, 0.78), u_muted * 0.76);
    coreBot = mix(coreBot, vec3(0.28, 0.34, 0.44), u_muted * 0.76);
  }
  float bodyGrad = smoothstep(-0.82, 0.86, -pSurf.x * 0.26 + pSurf.y * 0.48 + z * 0.46);
  vec3 col = mix(coreBot, coreTop, bodyGrad);

  // Gentle spherical volume shading in the lower-left deep chamber (gives lush 3D roundness without any outline)
  float internalDepth = smoothstep(0.32, 0.90, rEff) * (0.24 + 0.76 * clamp(-pSurf.x * 0.42 - pSurf.y * 0.56 + 0.40, 0.0, 1.0));
  col = mix(col, mix(vec3(0.08, 0.18, 0.48), vec3(0.40, 0.06, 0.16), u_danger), internalDepth * 0.24);

  // Composite: Luminous Liquid Core -> Deep Aurora Echo -> Mid Silk Ribbons -> Front Shimmer Veil
  col = mix(col, mix(col, backCol, 0.82), smoothstep(0.04, 0.60, backDensity) * 0.78);
  col = mix(col, midCol, smoothstep(0.04, 0.52, midDensity) * 0.95);
  col = screenBlend(col, frontTint * (wFront * 0.34 + frontCrest * 0.44));

  // Apply warm champagne-gold micro-glints & opalescent pearl crossing fire
  col = screenBlend(col, cChampagne * champagneGlint * 0.74);
  col = mix(col, vec3(0.996, 0.994, 1.00), pearlHotspot * 0.58);

  // Serene luminous core pulse for Thinking / Acting / Listening
  float corePulse = (0.5 + 0.5 * sin(t * 2.15)) * (u_energy * 0.24 + vNorm * 0.18);
  float coreMask = exp(-rSurf2 * 3.2);
  col = screenBlend(col, mix(vec3(0.34, 0.90, 1.00), vec3(1.00, 0.52, 0.60), u_danger) * coreMask * corePulse);

  // Fluid sound-wave acoustic shimmer wave inside the sphere when listening
  if (u_voice > 0.04) {
    float rippleWave = sin(rEff * 12.5 - t * 5.0);
    float rippleRing = smoothstep(0.56, 0.98, rippleWave) * smoothstep(0.94, 0.24, rEff) * smoothstep(0.10, 0.44, rEff);
    col = screenBlend(col, mix(vec3(0.68, 0.97, 1.00), cChampagne, 0.32) * rippleRing * vNorm * 0.36);
  }

  // 5) Soft Organic 3D Volumetric Luster (kept strictly INSIDE the orb — ZERO rim ring / glass frame!)
  vec3 L_key = normalize(vec3(-0.48 + u_tilt.x * 0.24, 0.68 - u_tilt.y * 0.22, 0.72));
  vec3 L_bot = normalize(vec3(0.46 - u_tilt.x * 0.18, -0.68 + u_tilt.y * 0.16, 0.56));
  vec3 H_pin = normalize(L_key + V);

  float innerSafe = smoothstep(0.92, 0.34, rEff);
  float softDomeGlow = pow(max(dot(N, L_key), 0.0), 4.2) * 0.18 * innerSafe;
  float dewyPin = pow(max(dot(N, H_pin), 0.0), 68.0) * 0.36 * innerSafe;
  float subsurfWarm = pow(max(dot(N, L_bot), 0.0), 3.2) * 0.26 * innerSafe;

  vec3 subsurfTint = mix(
    mix(vec3(0.56, 0.94, 1.00), cChampagne, 0.46),
    vec3(1.00, 0.70, 0.78),
    u_danger
  );
  col = screenBlend(col, subsurfTint * subsurfWarm);
  col = screenBlend(col, vec3(0.96, 0.99, 1.00) * (softDomeGlow + dewyPin));

  // Transition the outer feathering color smoothly toward the live silk hues (never dark muddy fringe!)
  vec3 auraCol = clamp(liveEdgeHue * 1.16 + vec3(0.05, 0.06, 0.09), 0.0, 1.0);
  float edgeColorBlend = smoothstep(0.76, 1.04, rEff);
  col = mix(col, auraCol, edgeColorBlend * 0.70);

  // 6) Borderless Center-Weighted Volumetric Alpha (crisp luminous 3D core -> silky edge dissolve -> subtle aura)
  float volDepth = pow(z, 0.36);
  float silkComposite = clamp(backDensity * 0.56 + midDensity * 0.96 + wFront * 0.46, 0.0, 1.0);
  float coreOpacity = clamp(
    0.48 * volDepth + silkComposite * 0.56 + pearlHotspot * 0.26 + champagneGlint * 0.18,
    0.0,
    0.96
  );

  // Silky borderless edge dissolve (~3px crisp-yet-feathered fade at 74px, ZERO ring and ZERO haze!)
  float featherInner = max(0.885, 0.905 - u_aa * 0.6);
  float orbEdge = smoothstep(1.008, featherInner, rEff);
  float bodyAlpha = coreOpacity * orbEdge;

  // Whisper-soft chromatic ambient aura melting seamlessly to 0.0 strictly inside the canvas bounds
  float canvasSafe = smoothstep(canvasLimit, canvasLimit - 0.14, r);
  float auraGlow = exp(-pow(max(rEff - 0.86, 0.0) / 0.125, 2.0))
                 * canvasSafe
                 * (0.11 + 0.10 * silkComposite + 0.08 * vNorm + 0.05 * u_energy)
                 * (1.0 - u_muted * 0.55);

  float finalAlpha = clamp(max(bodyAlpha, auraGlow), 0.0, 0.97);

  // Soft muted moonstone dim & desaturation for Hands-Free temporary mute
  if (u_muted > 0.005) {
    float lum = dot(col, vec3(0.299, 0.587, 0.114));
    col = mix(col, vec3(lum) * 0.86 + vec3(0.035, 0.040, 0.055), u_muted * 0.44);
    finalAlpha *= (1.0 - u_muted * 0.14);
  }

  fragColor = vec4(clamp(col, 0.0, 1.0), finalAlpha);
}
`;

function paramsForState(state: AgentState, voiceLevel: number, muted: boolean) {
  const amp = muted ? 0 : Math.max(0, Math.min(1, Number.isFinite(voiceLevel) ? voiceLevel : 0));
  if (muted) {
    const isDanger = state === 'awaiting_confirm' || state === 'stopped';
    return {
      speed: 0.16,
      voice: 0.0,
      energy: 0.0,
      danger: isDanger ? 1.0 : 0.0,
      muted: 1.0,
    };
  }
  switch (state) {
    case 'listening':
      // Silky wave bloom reacting smoothly to real microphone voice amplitude
      return {
        speed: 0.76 + amp * 0.48,
        voice: 0.22 + Math.pow(amp, 0.75) * 1.05,
        energy: 0.45 + amp * 0.45,
        danger: 0.0,
        muted: 0.0,
      };
    case 'thinking':
      // Serene luminous pulse
      return { speed: 0.90, voice: 0.14 + amp * 0.18, energy: 0.55, danger: 0.0, muted: 0.0 };
    case 'acting':
      // Graceful, poised, purposeful chromatic glide — NEVER frantic
      return { speed: 1.14, voice: 0.20 + amp * 0.20, energy: 0.85, danger: 0.0, muted: 0.0 };
    case 'guiding':
      return { speed: 0.82, voice: 0.12 + amp * 0.18, energy: 0.50, danger: 0.0, muted: 0.0 };
    case 'awaiting_confirm':
    case 'stopped':
      return { speed: 0.68, voice: 0.12, energy: 0.35, danger: 1.0, muted: 0.0 };
    default:
      // Idle: buoyant, fluid ambient breathing drift
      return { speed: 0.52 + amp * 0.26, voice: amp * 0.40, energy: 0.0, danger: 0.0, muted: 0.0 };
  }
}

export function GlassOrb({
  size,
  state,
  voiceLevel = 0,
  voiceLevelRef: externalVoiceRef,
  mouseOffset = { x: 0, y: 0 },
  mouseOffsetRef: externalMouseRef,
  showCausticShadow = true,
  muted = false,
}: GlassOrbProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const stateRef = useRef<AgentState>(state);
  const fallbackVoiceRef = useRef<number>(voiceLevel);
  const fallbackMouseRef = useRef(mouseOffset);
  const mutedRef = useRef<boolean>(muted);
  const wakeNowRef = useRef<(() => void) | null>(null);
  stateRef.current = state;
  fallbackVoiceRef.current = voiceLevel;
  fallbackMouseRef.current = mouseOffset;
  mutedRef.current = muted;

  useEffect(() => {
    wakeNowRef.current?.();
  }, [state, muted]);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const dpr = Math.min(window.devicePixelRatio || 1, 2.0);
    canvas.width = Math.round(size * dpr);
    canvas.height = Math.round(size * dpr);

    // CRITICAL FOR HYBRID-GPU LAPTOPS (Intel Iris Xe + NVIDIA dGPU):
    // - `powerPreference: 'low-power'` keeps the 74px orb strictly on the iGPU driving the display,
    //   eliminating discrete GPU wakeups and cross-GPU PCIe readback copies every frame!
    // - `antialias: false` avoids 4x MSAA buffer allocation + resolve on a 2-triangle fragment shader
    //   that already computes analytical subpixel anti-aliasing.
    const gl = canvas.getContext('webgl2', {
      alpha: true,
      antialias: false,
      depth: false,
      stencil: false,
      premultipliedAlpha: false,
      preserveDrawingBuffer: false,
      powerPreference: 'low-power',
    });
    if (!gl) return;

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
    const locPhase = gl.getUniformLocation(prog, 'u_phase');
    const locEnergy = gl.getUniformLocation(prog, 'u_energy');
    const locVoice = gl.getUniformLocation(prog, 'u_voice');
    const locDanger = gl.getUniformLocation(prog, 'u_danger');
    const locMuted = gl.getUniformLocation(prog, 'u_muted');
    const locTilt = gl.getUniformLocation(prog, 'u_tilt');
    const locShadow = gl.getUniformLocation(prog, 'u_shadow');
    const locAa = gl.getUniformLocation(prog, 'u_aa');

    const sphereRadiusUv = showCausticShadow ? 0.388 : 0.412;
    const analyticalAa = Math.max(0.008, Math.min(0.022, 1.35 / (canvas.width * sphereRadiusUv)));

    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.useProgram(prog);
    gl.enableVertexAttribArray(locPos);
    gl.vertexAttribPointer(locPos, 2, gl.FLOAT, false, 0, 0);
    gl.uniform1f(locShadow, showCausticShadow ? 1.0 : 0.0);
    gl.uniform1f(locAa, analyticalAa);

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const ACTIVE_MIN_FRAME_MS = 16.0; // Silky 60 FPS for active states / listening / hover
    const IDLE_MIN_FRAME_MS = 33.0;   // Fluid 30 FPS for organic ambient breathing at negligible iGPU load
    const MUTED_MIN_FRAME_MS = 55.0;  // Ultra-low-power 18 FPS when muted
    let rafId = 0;
    let timerId = 0;
    let disposed = false;
    let hasRenderedOnce = false;
    let lastRenderNow = performance.now();
    let accumTime = 1.6;
    let accumPhase = 1.6;

    const readVoice = () =>
      mutedRef.current ? 0 : (externalVoiceRef ? externalVoiceRef.current : fallbackVoiceRef.current);
    const readMouse = () =>
      externalMouseRef ? externalMouseRef.current : fallbackMouseRef.current;

    const cur = paramsForState(stateRef.current, readVoice(), mutedRef.current);
    const curTilt = { x: 0, y: 0 };

    const scheduleNext = (delayMs: number) => {
      if (disposed || reducedMotion || document.hidden) return;
      if (delayMs <= 0) {
        rafId = requestAnimationFrame(draw);
      } else {
        timerId = window.setTimeout(() => {
          timerId = 0;
          if (!disposed && !document.hidden) {
            rafId = requestAnimationFrame(draw);
          }
        }, delayMs);
      }
    };

    const wakeNow = () => {
      if (disposed || document.hidden) return;
      if (timerId) {
        window.clearTimeout(timerId);
        timerId = 0;
      }
      if (!rafId) {
        rafId = requestAnimationFrame(draw);
      }
    };
    wakeNowRef.current = wakeNow;

    const onVisibilityChange = () => {
      if (document.hidden) {
        if (rafId) {
          cancelAnimationFrame(rafId);
          rafId = 0;
        }
        if (timerId) {
          window.clearTimeout(timerId);
          timerId = 0;
        }
      } else {
        lastRenderNow = performance.now();
        wakeNow();
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);

    const draw = (now: number) => {
      rafId = 0;
      if (disposed) return;

      const liveVoice = readVoice();
      const tgt = paramsForState(stateRef.current, liveVoice, mutedRef.current);
      const tgtT = readMouse();
      const isHovered = Math.abs(tgtT.x) > 0.001 || Math.abs(tgtT.y) > 0.001;
      const isTransitioning =
        Math.abs(cur.speed - tgt.speed) > 0.01 ||
        Math.abs(cur.voice - tgt.voice) > 0.01 ||
        Math.abs(cur.energy - tgt.energy) > 0.01 ||
        Math.abs(cur.danger - tgt.danger) > 0.01 ||
        Math.abs(cur.muted - tgt.muted) > 0.01 ||
        Math.abs(curTilt.x - tgtT.x) > 0.005 ||
        Math.abs(curTilt.y - tgtT.y) > 0.005;
      const isSettledIdle =
        (stateRef.current === 'idle' || mutedRef.current) &&
        (mutedRef.current || liveVoice <= 0.01) &&
        !isHovered &&
        !isTransitioning;

      const targetInterval = isSettledIdle
        ? (mutedRef.current ? MUTED_MIN_FRAME_MS : IDLE_MIN_FRAME_MS)
        : ACTIVE_MIN_FRAME_MS;
      const elapsedSinceRender = now - lastRenderNow;
      if (hasRenderedOnce && elapsedSinceRender < targetInterval - 1.5) {
        scheduleNext(Math.max(0, targetInterval - elapsedSinceRender - 4));
        return;
      }

      const dt = Math.min(0.06, Math.max(0, elapsedSinceRender / 1000));
      lastRenderNow = now;
      hasRenderedOnce = true;

      // Frame-rate independent exponential smoothing so 24/60/144Hz feel identical
      const speedAlpha = 1 - Math.exp(-5.0 * dt);
      const voiceAlpha = 1 - Math.exp(-(tgt.voice > cur.voice ? 16.0 : 6.5) * dt);
      const energyAlpha = 1 - Math.exp(-4.8 * dt);
      const dangerAlpha = 1 - Math.exp(-5.5 * dt);
      const mutedAlpha = 1 - Math.exp(-5.2 * dt);
      const tiltAlpha = 1 - Math.exp(-8.5 * dt);

      cur.speed += (tgt.speed - cur.speed) * speedAlpha;
      cur.voice += (tgt.voice - cur.voice) * voiceAlpha;
      cur.energy += (tgt.energy - cur.energy) * energyAlpha;
      cur.danger += (tgt.danger - cur.danger) * dangerAlpha;
      cur.muted += (tgt.muted - cur.muted) * mutedAlpha;

      curTilt.x += (tgtT.x - curTilt.x) * tiltAlpha;
      curTilt.y += (tgtT.y - curTilt.y) * tiltAlpha;

      if (!reducedMotion) {
        accumTime += dt;
        // Continuous phase integration: changing speed smoothly alters angular velocity with ZERO jumps!
        accumPhase += dt * cur.speed;
      }

      gl.clearColor(0, 0, 0, 0);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.uniform1f(locTime, accumTime);
      gl.uniform1f(locPhase, accumPhase);
      gl.uniform1f(locEnergy, cur.energy);
      gl.uniform1f(locVoice, cur.voice);
      gl.uniform1f(locDanger, cur.danger);
      gl.uniform1f(locMuted, cur.muted);
      gl.uniform2f(locTilt, curTilt.x, curTilt.y);
      gl.drawArrays(gl.TRIANGLES, 0, 6);

      // Sleep between frames via setTimeout instead of spinning 144Hz rAF wakeups!
      const sleepMs = Math.max(0, targetInterval - 6);
      scheduleNext(sleepMs);
    };

    rafId = requestAnimationFrame(draw);
    return () => {
      disposed = true;
      wakeNowRef.current = null;
      document.removeEventListener('visibilitychange', onVisibilityChange);
      if (rafId) cancelAnimationFrame(rafId);
      if (timerId) window.clearTimeout(timerId);
      gl.deleteBuffer(buf);
      gl.deleteProgram(prog);
      gl.deleteShader(vs);
      gl.deleteShader(fs);
    };
  }, [size, showCausticShadow, externalVoiceRef, externalMouseRef]);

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
