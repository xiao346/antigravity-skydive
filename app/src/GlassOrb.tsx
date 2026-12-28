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

// Museum-Grade Leica / K9 Optical Crystal Glass Orb (WebGL2):
// - True 3D volumetric 3-layer sweeping silk ribbons suspended inside a solid refracting crystal
//   sphere using physical Snell refraction (IOR = 1.52) with chord-depth separation:
//     1) Back-wall internal reflection & concave aurora echo (86% refracted chord depth)
//     2) Mid-sphere sculpted multi-ribbon liquid silk folds (48% chord depth) with pearlescent
//        3D crossing hot-spots and subtle internal Snell RGB crest dispersion
//     3) Front-dome shimmering iridescent veil (20% chord depth) with warm champagne-gold glints
// - Ultra-refined liquid jewel palette: sapphire cyan, iridescent amethyst violet, opalescent
//   rose-pearl, and warm champagne-gold micro-glints (ZERO muddy mid-tones, ZERO neon garishness).
// - Real prismatic RGB chromatic dispersion along the grazing Fresnel crystal rim & inner meniscus.
// - Curved spherical studio softbox reflection computed in true reflection-vector space hugging
//   the upper-left glass dome + razor-sharp opposite micro-glint + focused bottom-crescent internal
//   caustic lens pool.
// - Whisper-thin dark-field sapphire refractive rim contour + crisp subpixel AA so the 74px crystal
//   reads with museum-grade sculptural clarity on BOTH pure white/light and dark Windows wallpapers.
// - Preserves continuous u_phase integration (ZERO spin jumps), 60/144Hz adaptive frame pacing,
//   and u_muted calm moonstone-crystal state.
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

// Signed distance to a rounded box for curved studio softbox window reflection
float sdRoundedBox(vec2 p, vec2 b, float r) {
  vec2 q = abs(p) - b + r;
  return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - r;
}

// Sweeping 3D Fluid Optical Silk Ribbon (organically curved aurora veil — zero rigid sticks or closed loops!):
// Models a translucent liquid-silk sheet sweeping smoothly across the refracted crystal volume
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

  // Graceful spherical-wrapping S-curve + bow arch so ribbons curve organically around the crystal dome
  float spine = sin(u.x * freq + wavePhase) * waveAmp
              + cos(u.x * (freq * 0.56) - wavePhase * 0.60) * (waveAmp * 0.46)
              + arch * (u.x * u.x - 0.30);
  float dy = u.y - spine;

  // Smooth helical 3D ribbon twist: ribbon swells like liquid organza as it turns in 3D space
  float twist = 0.5 + 0.5 * cos(u.x * 1.25 + wavePhase * 0.54 + twistOffset);
  float halfW = mix(widthMin, widthMax, twist);
  float ndy = dy / max(halfW, 0.055);

  // Wide, silky lengthwise fade so ribbons wrap all the way toward the refracted crystal walls
  float lenMask = exp(-pow(u.x * 0.48, 2.0));

  // Silky luminous folded crest (softly gleaming organza edge, never harsh chalk line)
  float crestMain = exp(-pow((ndy - 0.58) * (3.15 * sharpness), 2.0));
  // Delicate opposite edge whisper for 3D folded thickness
  float crestOpp  = exp(-pow((ndy + 0.68) * (4.20 * sharpness), 2.0)) * 0.34;
  // Soft inner harmonic silk ripple
  float pleat = exp(-pow((ndy - 0.14 * sin(u.x * 2.4 + wavePhase)) * (2.65 * sharpness), 2.0)) * 0.44;

  // Translucent liquid-silk veil: rich jewel chroma near the curled crest, dissolving into clear crystal
  float bodyGrad = smoothstep(-1.28, 0.72, ndy);
  float veil = smoothstep(1.38, 0.16, abs(ndy)) * (0.20 + 0.80 * bodyGrad);

  // Directional liquid-silk luster catching high-curvature fold crests
  float sheen = (crestMain + pleat * 0.55) * (0.42 + 0.58 * pow(0.5 + 0.5 * sin(u.x * 3.0 - wavePhase * 0.85), 2.0));

  float body = clamp((veil * 0.76 + crestMain * 0.78 + crestOpp * 0.34 + pleat * 0.40) * lenMask, 0.0, 1.0);
  float glow = clamp((crestMain * 0.90 + crestOpp * 0.28 + pleat * 0.42) * lenMask, 0.0, 1.0);
  float luster = clamp(sheen * lenMask, 0.0, 1.0);
  return vec3(body, glow, luster);
}

vec3 screenBlend(vec3 base, vec3 addCol) {
  return 1.0 - (1.0 - clamp(base, 0.0, 1.0)) * (1.0 - clamp(addCol, 0.0, 1.0));
}

void main() {
  // Exact 74px canvas framing: sphere anchored cleanly with room for diffused caustic pool below
  vec2 center = u_shadow > 0.5 ? vec2(0.5, 0.564) : vec2(0.5, 0.5);
  float radius = u_shadow > 0.5 ? 0.388 : 0.476;

  vec2 p = (v_uv - center) / radius;
  float r2 = dot(p, p);
  float r = sqrt(r2);

  // Continuous phase integration (u_phase) decoupled from u_time -> ZERO spin jumps!
  float t = u_time;
  float flow = u_phase;
  float vClamped = clamp(u_voice, 0.0, 1.35);
  float vNorm = clamp(u_voice, 0.0, 1.0);

  // Calm organic breathing at idle, fluid sound-wave expansion when listening
  float breathAmp = mix(0.014, 0.005, u_muted);
  float breath = 1.0
    + sin(flow * 3.10) * breathAmp
    + vClamped * (0.044 * sin(t * 4.4) + 0.018 * cos(t * 7.0));

  // 1) Grounded Optical Tabletop Shadow + Soft Prismatic Caustic Shimmer BELOW the orb
  vec4 shadowOut = vec4(0.0);
  if (u_shadow > 0.5) {
    float drift = sin(flow * 0.48) * 0.014;
    vec2 sp = (v_uv - vec2(0.506 + u_tilt.x * 0.018, 0.104)) / vec2(0.282, 0.043);
    float ambientShadow = exp(-dot(sp, sp) * 2.05) * 0.22;
    vec2 spCore = (v_uv - vec2(0.502 + u_tilt.x * 0.014, 0.107)) / vec2(0.158, 0.024);
    float contactShadow = exp(-dot(spCore, spCore) * 2.25) * 0.11;

    // Soft diffused prismatic caustic sheen blended harmoniously into the cast shadow (no pale hole!)
    vec2 cpCyan = (v_uv - vec2(0.462 - u_tilt.x * 0.018 + drift, 0.107)) / vec2(0.145, 0.026);
    vec2 cpRose = (v_uv - vec2(0.548 - u_tilt.x * 0.016 - drift, 0.106)) / vec2(0.140, 0.025);
    float c1 = exp(-dot(cpCyan, cpCyan) * 2.05);
    float c2 = exp(-dot(cpRose, cpRose) * 2.05);

    vec3 causticTintShadow = vec3(0.12, 0.62, 0.88) * c1 * 0.72
                           + vec3(0.76, 0.30, 0.66) * c2 * 0.68;
    causticTintShadow = mix(
      causticTintShadow,
      vec3(0.84, 0.20, 0.36) * (c1 * 0.72 + c2 * 0.80),
      u_danger
    );
    if (u_muted > 0.005) {
      causticTintShadow *= (1.0 - u_muted * 0.80);
    }

    float cPow = clamp((c1 + c2) * 0.42, 0.0, 1.0);
    vec3 shadowBase = mix(vec3(0.08, 0.13, 0.26), vec3(0.26, 0.06, 0.14), u_danger);
    vec3 sRgb = mix(shadowBase, clamp(causticTintShadow, 0.0, 1.0), clamp(cPow * 0.72, 0.0, 0.78));
    float sAlpha = clamp(ambientShadow + contactShadow + cPow * 0.08, 0.0, 0.34);
    shadowOut = vec4(sRgb, sAlpha);
  }

  // Subpixel-accurate analytical anti-aliased sphere mask (avoids 2x2 quad derivative stalls)
  float mask = 1.0 - smoothstep(1.0 - u_aa, 1.0 + u_aa, r);
  if (mask <= 0.001) {
    fragColor = shadowOut;
    return;
  }

  // 2) True 3D Hemisphere Geometry & Physical K9 Optical Crown Glass Snell Refraction (IOR = 1.52)
  float z = sqrt(max(0.0, 1.0 - min(r2, 1.0)));
  vec3 P0 = vec3(p, z);
  vec3 N = normalize(P0);
  vec3 V = vec3(0.0, 0.0, 1.0);
  float ndotv = max(dot(N, V), 0.0);

  // Tight optical K9 Fresnel: ultra-clear crystal belly + razor-delicate refractive rim
  float fresnel = pow(1.0 - ndotv, 4.25);
  float fresnelRim = pow(1.0 - ndotv, 6.40);
  float schlick = 0.043 + 0.957 * pow(1.0 - ndotv, 4.7);

  // Physical Snell refracted ray inside solid K9 crystal (mean IOR = 1.52)
  vec3 T_mid = refract(-V, N, 1.0 / 1.52);

  // Exact geometric chord length through the unit sphere along the refracted ray
  float tExit  = max(-2.0 * dot(P0, T_mid), 0.001);

  // 3 depth-separated 3D internal optical layers along the Snell-refracted ray:
  //   qBack  (86% chord depth) -> concave rear glass wall internal reflection & refracted echo
  //   qMid   (48% chord depth) -> mid-sphere optical core with authentic spherical magnification
  //   qFront (20% chord depth) -> front dome sub-meniscus shimmering iridescent veil
  vec3 pBack3  = P0 + (0.86 * tExit) * T_mid;
  vec3 pMid3   = P0 + (0.48 * tExit) * T_mid;
  vec3 pFront3 = P0 + (0.20 * tExit) * T_mid;

  // Organic fluid liquid-crystal swirl field inside the sphere (eliminates any rigid geometric lines!)
  float swirlAmp = 0.145 + vNorm * 0.075 + u_energy * 0.030;
  vec2 qBackRaw  = (pBack3.xy  * 1.58 + u_tilt * 0.115) / breath;
  vec2 qMidRaw   = (pMid3.xy   * 1.38 + u_tilt * 0.015) / breath;
  vec2 qFrontRaw = (pFront3.xy * 1.12 - u_tilt * 0.085) / breath;

  vec2 flowCurlMid = vec2(
    sin(qMidRaw.y * 2.25 + flow * 0.68),
    cos(qMidRaw.x * 2.25 - flow * 0.58)
  ) * swirlAmp;
  vec2 flowCurlBack = vec2(
    sin(qBackRaw.y * 1.95 - flow * 0.52),
    cos(qBackRaw.x * 1.95 + flow * 0.48)
  ) * (swirlAmp * 0.90);
  vec2 flowCurlFront = vec2(
    sin(qFrontRaw.y * 2.50 + flow * 0.74 + 1.2),
    cos(qFrontRaw.x * 2.50 - flow * 0.64 + 0.8)
  ) * (swirlAmp * 0.78);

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
    // Translucent pigeon-blood ruby & rose-quartz crystal
    cSapphire  = mix(cSapphire,  vec3(0.64, 0.06, 0.22), u_danger);
    cCyan      = mix(cCyan,      vec3(1.00, 0.42, 0.50), u_danger);
    cAmethyst  = mix(cAmethyst,  vec3(0.84, 0.10, 0.32), u_danger);
    cRosePearl = mix(cRosePearl, vec3(0.98, 0.16, 0.34), u_danger);
    cChampagne = mix(cChampagne, vec3(1.00, 0.78, 0.68), u_danger);
  }
  if (u_muted > 0.005) {
    // Serene moonstone-platinum muted crystal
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
  float waveAmp = 0.245 + vClamped * 0.155 + u_energy * 0.052;
  float driftR  = 0.072 + vClamped * 0.036 + u_energy * 0.018;

  // --- LAYER 1: Back-Wall Internal Reflection & Concave Aurora Echo (86% chord depth) ---
  vec2 offBackSap = vec2(cos(-flow * 0.32 + 0.9), sin(flow * 0.26 + 2.5)) * driftR;
  vec2 offBackAme = vec2(cos(flow * 0.28 + 3.9),  sin(-flow * 0.30 + 1.2)) * driftR;

  vec3 lBackSap = auroraSilkRibbon(
    qBack, offBackSap, -0.45 + flow * 0.18,
    1.65, flow * 0.88 + 0.7, waveAmp * 0.90, 0.48,
    0.25, 0.54 + vNorm * 0.08, 0.4, 0.72
  );
  vec3 lBackAme = auroraSilkRibbon(
    qBack, offBackAme, 1.05 - flow * 0.16,
    1.55, -flow * 0.78 + 2.6, waveAmp * 0.94, -0.46,
    0.23, 0.50 + u_energy * 0.06, 2.2, 0.70
  );

  // --- LAYER 2: Mid-Sphere Sculpted Sweeping Aurora Ribbons (Hero Focal Core, 48% chord depth) ---
  vec2 offMidCyan = vec2(cos(flow * 0.38 + 0.35),  sin(flow * 0.34 + 1.15)) * (driftR * 0.88);
  vec2 offMidRose = vec2(cos(-flow * 0.35 + 2.55), sin(-flow * 0.32 + 0.45)) * (driftR * 0.88);
  vec2 offMidAme  = vec2(cos(flow * 0.30 + 4.35),  sin(flow * 0.36 + 3.15)) * (driftR * 0.82);

  float angCyan = 0.42 + flow * 0.22;
  float angRose = -0.78 - flow * 0.19;
  float angAme  = 1.56 + flow * 0.17;

  vec3 lMidCyan = auroraSilkRibbon(
    qMid, offMidCyan, angCyan,
    1.85, flow * 1.10, waveAmp * 1.04, 0.54,
    0.19, 0.45 + vNorm * 0.11 + u_energy * 0.05, 0.0, 1.00
  );
  vec3 lMidRose = auroraSilkRibbon(
    qMid, offMidRose, angRose,
    1.78, flow * 1.02 + 1.9, waveAmp * 1.06, -0.52,
    0.18, 0.43 + vNorm * 0.10 + u_energy * 0.05, 1.8, 1.00
  );
  vec3 lMidAme = auroraSilkRibbon(
    qMid, offMidAme, angAme,
    1.68, -flow * 0.94 + 3.3, waveAmp * 0.96, 0.46,
    0.17, 0.40 + vNorm * 0.08, 3.4, 0.92
  );

  // Fast internal Snell RGB crest dispersion derived directly from hero silk crests (zero extra ribbon passes!)
  float midRoseDispR = lMidRose.y * (0.78 + 0.22 * smoothstep(-0.4, 0.7, p.x));
  float midCyanDispB = lMidCyan.y * (0.78 + 0.22 * smoothstep(-0.4, 0.7, -p.x));

  // --- LAYER 3: Front-Dome Shimmering Veil (20% chord depth, floating right beneath front optical lens) ---
  vec2 offFrontVeil = vec2(cos(-flow * 0.30 + 4.9), sin(flow * 0.34 + 0.9)) * (driftR * 0.80);
  vec3 lFrontVeil = auroraSilkRibbon(
    qFront, offFrontVeil, -0.22 + flow * 0.16,
    1.95, flow * 1.18 + 4.2, waveAmp * 0.92, -0.58,
    0.12, 0.31 + vNorm * 0.07, 2.7, 1.10
  );

  // Suspend all 3 internal layers smoothly inside the polished crystal cavity
  float backContain  = smoothstep(0.980, 0.56, r);
  float midContain   = smoothstep(0.955, 0.46, r);
  float frontContain = smoothstep(0.925, 0.40, r);

  // Compose Layer 1: Back-wall internal reflection (deep sapphire-amethyst optical volume)
  float wBackSap = lBackSap.x * backContain * 0.74;
  float wBackAme = lBackAme.x * backContain * 0.66;
  float backDensity = clamp(1.0 - exp(-(wBackSap + wBackAme) * 1.48), 0.0, 1.0);
  vec3 backCol = (cSapphire * wBackSap + cAmethyst * wBackAme) / max(wBackSap + wBackAme, 0.001);
  backCol = pow(clamp(backCol, 0.001, 1.0), vec3(1.12)) * (0.80 + 0.28 * (lBackSap.y + lBackAme.y) * 0.5);

  // Compose Layer 2: Mid-sphere sculpted aurora silk (crystalline jewel clarity!)
  float wMidCyan = lMidCyan.x * midContain * 1.12;
  float wMidRose = lMidRose.x * midContain * 1.06;
  float wMidAme  = lMidAme.x  * midContain * 0.90;
  float midRaw = wMidCyan + wMidRose + wMidAme;
  float midDensity = clamp(1.0 - exp(-midRaw * 1.56), 0.0, 1.0);
  vec3 midPigment = (cCyan * wMidCyan + cRosePearl * wMidRose + cAmethyst * wMidAme) / max(midRaw, 0.001);

  float midCrest = clamp((lMidCyan.y * 0.46 + lMidRose.y * 0.44 + lMidAme.y * 0.30) * midContain, 0.0, 1.0);
  vec3 midDeep = pow(clamp(midPigment, 0.001, 1.0), vec3(1.12)) * 0.90;
  vec3 midBright = clamp(midPigment * 1.16 + vec3(0.06, 0.07, 0.10), 0.0, 1.0);
  vec3 midCol = mix(midDeep, midBright, midCrest);
  // Subtle physical Snell dispersion glint on the ribbon crests
  vec3 internalDisp = vec3(midRoseDispR * 0.24, 0.0, midCyanDispB * 0.26) * midContain * smoothstep(0.22, 0.88, r);
  midCol = screenBlend(midCol, internalDisp);

  // Compose Layer 3: Front-dome shimmering veil
  float wFront = lFrontVeil.x * frontContain * 0.62;
  float frontCrest = lFrontVeil.y * frontContain;
  vec3 frontTint = mix(mix(cCyan, cRosePearl, 0.48), vec3(0.96, 0.98, 1.00), 0.44);

  // Luminous pearlescent hot-spots + warm champagne-gold micro-glints strictly where 3D ribbons cross!
  float crossMid = pow(lMidCyan.y * lMidRose.y, 1.32)
                 + pow(lMidRose.y * lMidAme.y, 1.50) * 0.72
                 + pow(lMidCyan.y * lMidAme.y, 1.55) * 0.66;
  float crossFront = pow(lFrontVeil.y * max(lMidCyan.y, lMidRose.y), 1.42) * 0.88;
  float pearlHotspot = clamp((crossMid * 1.85 + crossFront * 1.50) * midContain, 0.0, 0.92);

  float glintField = (lMidRose.z * lFrontVeil.z + lMidCyan.z * lMidRose.z * 0.72) * midContain;
  float champagneGlint = clamp(pow(glintField, 1.24) * 2.5 + pearlHotspot * 0.56, 0.0, 0.92) * (1.0 - u_muted * 0.74);

  // 4) Pure Optical K9 Crystal Glass Base + Back-to-Front Volumetric Compositing
  vec3 glassTop = mix(vec3(0.89, 0.96, 1.00), vec3(1.00, 0.74, 0.80), u_danger);
  vec3 glassBot = mix(vec3(0.16, 0.34, 0.76), vec3(0.56, 0.10, 0.24), u_danger);
  float glassGrad = smoothstep(-0.78, 0.84, -p.x * 0.24 + p.y * 0.46 + (1.0 - r) * 0.46);
  vec3 col = mix(glassBot, glassTop, glassGrad);

  // Subtle internal optical depth shading along the lower-left shadow chamber
  float internalDepth = smoothstep(0.40, 0.96, r) * (0.26 + 0.74 * clamp(-p.x * 0.40 - p.y * 0.55 + 0.42, 0.0, 1.0));
  col = mix(col, mix(vec3(0.08, 0.20, 0.50), vec3(0.42, 0.06, 0.16), u_danger), internalDepth * 0.20);

  // Composite: Clear K9 Crystal -> Back Reflection -> Mid Aurora Silk -> Front Shimmer Veil
  col = mix(col, mix(col, backCol, 0.78), smoothstep(0.04, 0.62, backDensity) * 0.74);
  col = mix(col, midCol, smoothstep(0.04, 0.54, midDensity) * 0.94);
  col = screenBlend(col, frontTint * (wFront * 0.32 + frontCrest * 0.42));

  // Apply warm champagne-gold micro-glints & opalescent pearl crossing fire
  col = screenBlend(col, cChampagne * champagneGlint * 0.72);
  col = mix(col, vec3(0.996, 0.994, 1.00), pearlHotspot * 0.58);

  // Serene luminous core pulse for Thinking / Acting / Listening
  float corePulse = (0.5 + 0.5 * sin(t * 2.05)) * (u_energy * 0.22 + vNorm * 0.16);
  float coreMask = exp(-r2 * 3.4);
  col = screenBlend(col, mix(vec3(0.32, 0.88, 1.00), vec3(1.00, 0.52, 0.60), u_danger) * coreMask * corePulse);

  // Fluid sound-wave acoustic shimmer wave inside the crystal when listening
  if (u_voice > 0.04) {
    float rippleWave = sin(r * 13.0 - t * 4.8);
    float rippleRing = smoothstep(0.58, 0.98, rippleWave) * smoothstep(0.92, 0.22, r) * smoothstep(0.12, 0.48, r);
    col = screenBlend(col, mix(vec3(0.68, 0.97, 1.00), cChampagne, 0.32) * rippleRing * vNorm * 0.34);
  }

  // 5) Real Prismatic Chromatic Dispersion along the Crystal Rim & Delicate Inner Meniscus
  vec3 L_key = normalize(vec3(-0.50 + u_tilt.x * 0.22, 0.70 - u_tilt.y * 0.20, 0.68));
  vec3 L_bot = normalize(vec3(0.46 - u_tilt.x * 0.18, -0.72 + u_tilt.y * 0.14, 0.50));
  float litRimMask = clamp(dot(N, L_key) * 0.82 + 0.34, 0.0, 1.0);
  float ang = atan(p.y, p.x);

  // Tight RGB wavelength dispersion strictly hugging the optical glass wall (r = 0.84..0.995)
  float fR = pow(clamp(1.0 - sqrt(max(0.0, 1.0 - min(r2 * 1.060, 1.0))), 0.0, 1.0), 4.4);
  float fG = pow(clamp(1.0 - sqrt(max(0.0, 1.0 - min(r2 * 1.000, 1.0))), 0.0, 1.0), 4.2);
  float fB = pow(clamp(1.0 - sqrt(max(0.0, 1.0 - min(r2 * 0.938, 1.0))), 0.0, 1.0), 3.9);

  float specSweep = 0.5 + 0.5 * sin(ang * 2.0 - 0.80 + u_tilt.x * 0.5);
  float upperLeftAngle  = clamp(-p.x * 0.72 + p.y * 0.58 + 0.32, 0.0, 1.0);
  float lowerRightAngle = clamp( p.x * 0.72 - p.y * 0.54 + 0.32, 0.0, 1.0);

  // Delicate optical K9 rainbow spectral micro-dispersion along the grazing rim
  vec3 spectralDisp = vec3(
    fR * (0.54 + 0.64 * lowerRightAngle + 0.24 * specSweep),
    fG * (0.64 + 0.46 * upperLeftAngle),
    fB * (0.92 + 0.24 * (1.0 - specSweep) + 0.16 * upperLeftAngle)
  );
  vec3 prismChroma = mix(cCyan, cAmethyst, 0.26) * (0.54 + 0.48 * upperLeftAngle)
                   + mix(cRosePearl, cChampagne, 0.48) * (0.50 + 0.54 * lowerRightAngle);
  prismChroma = clamp(prismChroma * 0.90, 0.0, 1.0);
  vec3 prismWallCol = mix(prismChroma, clamp(spectralDisp * 1.22, 0.0, 1.0), 0.66);

  float wallBand = smoothstep(0.84, 0.985, r);
  float prismAmt = clamp(fresnel * wallBand * (0.88 + u_energy * 0.10), 0.0, 0.86);
  col = mix(col, screenBlend(col, prismWallCol), prismAmt * 0.88);

  // 5b. Whisper-Fine Inner Concentric Glass Meniscus (r = 0.916) with delicate RGB chromatic edge
  float meniscusR = exp(-pow((r - 0.924) / 0.011, 2.0));
  float meniscusG = exp(-pow((r - 0.916) / 0.011, 2.0));
  float meniscusB = exp(-pow((r - 0.908) / 0.012, 2.0));
  float meniscusLight = 0.40 + 0.60 * clamp(litRimMask * 0.66 + lowerRightAngle * 0.54, 0.0, 1.0);
  vec3 meniscusRgb = vec3(meniscusR * 1.00, meniscusG * 0.96, meniscusB * 1.00);
  meniscusRgb = mix(meniscusRgb, meniscusRgb * (prismChroma + vec3(0.40)), 0.42);
  meniscusRgb = mix(meniscusRgb, vec3(1.00, 0.78, 0.84) * meniscusG, u_danger);
  col = screenBlend(col, meniscusRgb * meniscusLight * 0.54);

  // 5c. Razor-Thin Dark-Field Optical Refraction Contour (r = 0.966, asymmetric — NOT a thick border!)
  float rimGroove = exp(-pow((r - 0.966) / 0.014, 2.0)) * (0.18 + 0.82 * (1.0 - litRimMask));
  vec3 darkFieldTint = mix(vec3(0.06, 0.16, 0.44), vec3(0.46, 0.06, 0.18), u_danger);
  col = mix(col, darkFieldTint, rimGroove * 0.44);

  // 6) Studio Optical Specular & Focused Internal Caustic Lens Pool
  vec3 R = reflect(-V, N);

  // 6a. Tangential Curved Studio Softbox Skylight conforming to the upper-left spherical dome!
  // Using cross(sbDir, vec3(0,0,1)) aligns sbRight 100% tangentially along the circular glass dome!
  vec3 sbDir = normalize(vec3(-0.58 + u_tilt.x * 0.16, 0.74 - u_tilt.y * 0.15, 0.34));
  vec3 sbRight = normalize(cross(sbDir, vec3(0.0, 0.0, 1.0)));
  vec3 sbUp = normalize(cross(sbRight, sbDir));

  float sbFront = dot(R, sbDir);
  vec2 sbCoord = vec2(dot(R, sbRight), dot(R, sbUp)) / max(sbFront, 0.25);
  // Naturally arched Leica studio skylight window wrapping tangentially along the upper-left glass shoulder
  sbCoord.y -= 0.42 * sbCoord.x * sbCoord.x;
  float sbDist = sdRoundedBox(sbCoord, vec2(0.36, 0.082), 0.062);
  float sbCore = (1.0 - smoothstep(-0.018, 0.030, sbDist)) * step(0.28, sbFront);
  float sbHalo = exp(-max(sbDist, 0.0) * 11.0) * smoothstep(0.22, 0.65, sbFront) * 0.30;
  // Smooth studio gradient across the softbox face (brightest near outer rim, silky optical fade inward)
  float sbGrad = smoothstep(-0.085, 0.095, sbCoord.y);
  float softboxWindow = clamp(sbCore * (0.58 + 0.42 * sbGrad) + sbHalo, 0.0, 1.0) * smoothstep(0.975, 0.86, r);

  // Subtle tangential secondary studio fill reflection along the upper-right glass rim
  vec3 fillDir = normalize(vec3(0.76 - u_tilt.x * 0.10, 0.40 - u_tilt.y * 0.10, 0.34));
  vec3 fillRight = normalize(cross(fillDir, vec3(0.0, 0.0, 1.0)));
  vec3 fillUp = normalize(cross(fillRight, fillDir));
  float fillFront = dot(R, fillDir);
  vec2 fillCoord = vec2(dot(R, fillRight), dot(R, fillUp)) / max(fillFront, 0.25);
  fillCoord.y -= 0.28 * fillCoord.x * fillCoord.x;
  float fillDist = sdRoundedBox(fillCoord, vec2(0.22, 0.038), 0.026);
  float rimStrip = (1.0 - smoothstep(-0.014, 0.028, fillDist)) * step(0.28, fillFront)
                 * smoothstep(0.975, 0.84, r) * 0.28;

  // 6b. Razor-Sharp Upper-Left Specular Pinpoint + Opposite Micro-Glint (pure optical glass!)
  vec3 L_pin = normalize(vec3(-0.54 + u_tilt.x * 0.18, 0.68 - u_tilt.y * 0.16, 0.50));
  vec3 H_pin = normalize(L_pin + V);
  float specPinPrimary = pow(max(dot(N, H_pin), 0.0), 480.0) * 0.90;

  vec3 L_opp = normalize(vec3(0.64 - u_tilt.x * 0.14, -0.66 + u_tilt.y * 0.12, 0.40));
  vec3 H_opp = normalize(L_opp + V);
  float specMicroOpp = pow(max(dot(N, H_opp), 0.0), 680.0) * 0.96;

  float domeSheen = pow(max(dot(N, normalize(L_key + V)), 0.0), 44.0) * 0.14;

  // 6c. Focused Bottom-Crescent Internal Caustic Lens Pool:
  // Solid K9 crystal focuses light entering from upper-left onto the lower-right inner crescent!
  vec2 pCaust = p - vec2(u_tilt.x * 0.045, -u_tilt.y * 0.042);
  float rCaust = length(pCaust);
  float angCaust = atan(pCaust.y, pCaust.x);
  float dAngBot = atan(sin(angCaust + 0.86), cos(angCaust + 0.86));
  float botSpan = smoothstep(0.88, 0.04, abs(dAngBot));

  // Broad luminous internal caustic pool bathing the lower-right inner chamber
  float poolRadial = exp(-pow((rCaust - 0.765) / (0.095 + 0.060 * botSpan), 2.0));
  float causticPool = poolRadial * smoothstep(0.96, 0.10, abs(dAngBot)) * smoothstep(0.965, 0.81, r);

  // Focused razor-crisp caustic crescent filament hugging the lower inner rim
  float cresWidth = 0.015 + 0.025 * botSpan;
  float cresRadial = exp(-pow((rCaust - 0.862) / cresWidth, 2.0));
  float causticArc = cresRadial * smoothstep(0.82, 0.10, abs(dAngBot)) * smoothstep(0.965, 0.875, r);
  float causticCore = smoothstep(0.36, 0.88, causticArc);
  float botGlow = pow(max(dot(N, L_bot), 0.0), 5.2) * smoothstep(0.60, 0.93, r);

  float causticTotal = clamp(causticArc * 1.00 + causticPool * 0.62 + botGlow * 0.40, 0.0, 1.0);
  vec3 causticTint = mix(
    mix(vec3(0.62, 0.96, 1.00), cChampagne, 0.50),
    mix(cRosePearl, vec3(0.97, 0.99, 1.00), 0.50),
    0.28
  );
  causticTint = mix(causticTint, vec3(1.00, 0.74, 0.80), u_danger);

  // Apply focused internal caustic lens pool & curved studio dome reflections
  col = screenBlend(col, causticTint * causticTotal * 0.88);
  col = mix(col, vec3(0.996, 0.996, 1.00), causticCore * 0.68);

  float specWhite = clamp(
    softboxWindow * 0.94 + rimStrip + specPinPrimary + specMicroOpp + domeSheen,
    0.0,
    1.0
  );
  vec3 softboxTint = mix(vec3(0.97, 0.99, 1.00), vec3(1.00, 0.99, 0.97), 0.30);
  col = mix(col, softboxTint, specWhite * 0.95);

  // 6d. Razor-Clean Ultra-Fine Crystalline Outer Edge Hairline (crisp on #FFFFFF & dark, zero thick ring!)
  float hairline = smoothstep(0.964, 0.996, r);
  vec3 unlitCrystalRim = mix(vec3(0.12, 0.28, 0.64), vec3(0.62, 0.14, 0.30), u_danger);
  unlitCrystalRim = mix(unlitCrystalRim, prismChroma * 0.90, 0.42);
  vec3 litCrystalRim = mix(vec3(0.92, 0.99, 1.00), vec3(1.00), 0.82);
  vec3 rimFinalCol = mix(unlitCrystalRim, litCrystalRim, litRimMask);
  col = mix(col, rimFinalCol, hairline * (0.68 + 0.32 * fresnelRim));

  // 7) True Optical K9 Crystal Transparency Map:
  float silkComposite = clamp(backDensity * 0.56 + midDensity * 0.92 + wFront * 0.40, 0.0, 1.0);
  float bellyAlpha = mix(0.22, 0.34, smoothstep(0.0, 0.86, r));
  float silkAlpha = clamp(bellyAlpha + silkComposite * 0.72 + pearlHotspot * 0.24, 0.22, 0.96);
  float rimAlpha = clamp(
    bellyAlpha + schlick * 0.72 + meniscusG * 0.30 + rimGroove * 0.40 + hairline * 0.62,
    0.22,
    0.98
  );
  float highlightAlpha = clamp(bellyAlpha + specWhite * 0.78 + causticTotal * 0.56, 0.22, 0.99);

  float glassAlpha = clamp(max(max(silkAlpha, rimAlpha), highlightAlpha), 0.22, 0.99);

  // Soft muted moonstone dim & desaturation for Hands-Free temporary mute
  if (u_muted > 0.005) {
    float lum = dot(col, vec3(0.299, 0.587, 0.114));
    col = mix(col, vec3(lum) * 0.85 + vec3(0.035, 0.040, 0.055), u_muted * 0.44);
    glassAlpha *= (1.0 - u_muted * 0.14);
  }
  float fa = mask * glassAlpha;

  // Exact straight-alpha Porter-Duff source-over compositing (crystal orb over diffused caustic shadow)
  float outA = fa + shadowOut.a * (1.0 - fa);
  vec3 outRgb = outA > 0.0001
    ? (clamp(col, 0.0, 1.0) * fa + shadowOut.rgb * shadowOut.a * (1.0 - fa)) / outA
    : vec3(0.0);
  fragColor = vec4(outRgb, outA);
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
        speed: 0.72 + amp * 0.46,
        voice: 0.22 + Math.pow(amp, 0.75) * 1.05,
        energy: 0.45 + amp * 0.45,
        danger: 0.0,
        muted: 0.0,
      };
    case 'thinking':
      // Serene luminous pulse
      return { speed: 0.86, voice: 0.14 + amp * 0.18, energy: 0.55, danger: 0.0, muted: 0.0 };
    case 'acting':
      // Graceful, poised, purposeful chromatic glide — NEVER frantic
      return { speed: 1.10, voice: 0.20 + amp * 0.20, energy: 0.85, danger: 0.0, muted: 0.0 };
    case 'guiding':
      return { speed: 0.78, voice: 0.12 + amp * 0.18, energy: 0.50, danger: 0.0, muted: 0.0 };
    case 'awaiting_confirm':
    case 'stopped':
      return { speed: 0.65, voice: 0.12, energy: 0.35, danger: 1.0, muted: 0.0 };
    default:
      // Idle: calm gentle breathing drift
      return { speed: 0.45 + amp * 0.25, voice: amp * 0.40, energy: 0.0, danger: 0.0, muted: 0.0 };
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

    const sphereRadiusUv = showCausticShadow ? 0.388 : 0.476;
    const analyticalAa = Math.max(0.008, Math.min(0.022, 1.35 / (canvas.width * sphereRadiusUv)));

    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.useProgram(prog);
    gl.enableVertexAttribArray(locPos);
    gl.vertexAttribPointer(locPos, 2, gl.FLOAT, false, 0, 0);
    gl.uniform1f(locShadow, showCausticShadow ? 1.0 : 0.0);
    gl.uniform1f(locAa, analyticalAa);

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const ACTIVE_MIN_FRAME_MS = 16.0; // Silky 60 FPS for active states / listening / hover
    const IDLE_MIN_FRAME_MS = 55.0;   // Ultra-low-power 18 FPS for calm ambient breathing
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

      const targetInterval = isSettledIdle ? IDLE_MIN_FRAME_MS : ACTIVE_MIN_FRAME_MS;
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
      const sleepMs = isSettledIdle ? IDLE_MIN_FRAME_MS - 6 : ACTIVE_MIN_FRAME_MS - 6;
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
