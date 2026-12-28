import { useEffect, useRef } from 'react';
import { listen } from '@tauri-apps/api/event';
import type { OverlayCommand, OverlayTone, ScreenPoint, ScreenRect } from './types';

interface TimedBox {
  id: string;
  rect: ScreenRect;
  label?: string | null;
  tone: OverlayTone;
  createdAt: number;
  expiresAt?: number;
}

interface TimedArrow {
  id: string;
  from: ScreenPoint;
  to: ScreenPoint;
  label?: string | null;
  tone: OverlayTone;
  createdAt: number;
  expiresAt?: number;
}

interface TimedCallout {
  id: string;
  anchor: ScreenPoint;
  title: string;
  body?: string | null;
  step?: number | null;
  tone: OverlayTone;
  createdAt: number;
  expiresAt?: number;
}

interface CursorState {
  x: number;
  y: number;
  visible: boolean;
  clicking: boolean;
  trail: Array<{ x: number; y: number; t: number }>;
  clickRippleAt: number;
}

interface EmergencyFlashState {
  createdAt: number;
  expiresAt: number;
}

function roundedPath(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  const rad = Math.min(r, w / 2, h / 2);
  ctx.beginPath();
  ctx.moveTo(x + rad, y);
  ctx.arcTo(x + w, y, x + w, y + h, rad);
  ctx.arcTo(x + w, y + h, x, y + h, rad);
  ctx.arcTo(x, y + h, x, y, rad);
  ctx.arcTo(x, y, x + w, y, rad);
  ctx.closePath();
}

export function OverlayCanvas() {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const boxes = new Map<string, TimedBox>();
    const arrows = new Map<string, TimedArrow>();
    const callouts = new Map<string, TimedCallout>();
    let emergencyFlash: EmergencyFlashState | null = null;
    const cursor: CursorState = {
      x: 0,
      y: 0,
      visible: false,
      clicking: false,
      trail: [],
      clickRippleAt: 0,
    };

    const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    let rafId = 0;
    let running = false;

    const syncSize = () => {
      const dpr = window.devicePixelRatio || 1;
      const w = window.innerWidth;
      const h = window.innerHeight;
      if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
      }
    };

    const active = () =>
      boxes.size > 0 ||
      arrows.size > 0 ||
      callouts.size > 0 ||
      cursor.visible ||
      cursor.trail.length > 0 ||
      emergencyFlash !== null;

    const wake = () => {
      if (!running) {
        running = true;
        rafId = requestAnimationFrame(render);
      }
    };

    const render = (now: number) => {
      syncSize();
      const dpr = window.devicePixelRatio || 1;
      const vw = window.innerWidth;
      const vh = window.innerHeight;

      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, vw, vh);

      for (const [k, b] of boxes) if (b.expiresAt && now > b.expiresAt) boxes.delete(k);
      for (const [k, a] of arrows) if (a.expiresAt && now > a.expiresAt) arrows.delete(k);
      for (const [k, c] of callouts) if (c.expiresAt && now > c.expiresAt) callouts.delete(k);
      if (emergencyFlash && now > emergencyFlash.expiresAt) emergencyFlash = null;
      cursor.trail = cursor.trail.filter((p) => now - p.t < 200);

      // 1) Scheme B Double-Halo Optical Highlight Frame (crisp on both light and dark apps!)
      for (const b of boxes.values()) {
        const x = b.rect.x / dpr;
        const y = b.rect.y / dpr;
        const w = b.rect.width / dpr;
        const h = b.rect.height / dpr;
        const fade = Math.min(1, (now - b.createdAt) / 180);
        const breath = reducedMotion ? 0.5 : 0.5 + 0.5 * Math.sin(now / 360);
        const isDanger = b.tone === 'danger';

        ctx.save();
        ctx.globalAlpha = fade;

        // Soft translucent porcelain outer halo (matches State 3 of Scheme B concept!)
        roundedPath(ctx, x - 4, y - 4, w + 8, h + 8, 15);
        ctx.strokeStyle = isDanger
          ? `rgba(225, 29, 72, ${(0.24 + breath * 0.16).toFixed(3)})`
          : `rgba(255, 255, 255, ${(0.52 + breath * 0.22).toFixed(3)})`;
        ctx.lineWidth = 4;
        ctx.stroke();

        // Subtle interior frost tint
        roundedPath(ctx, x, y, w, h, 11);
        ctx.fillStyle = isDanger ? 'rgba(225, 29, 72, 0.055)' : 'rgba(255, 255, 255, 0.08)';
        ctx.fill();

        // Crisp hairline inner stroke (charcoal-silver or danger crimson)
        ctx.lineWidth = 1.4;
        ctx.strokeStyle = isDanger ? 'rgba(225, 29, 72, 0.88)' : 'rgba(24, 26, 31, 0.34)';
        ctx.stroke();

        // Delicate target dot inside right edge (direct homage to Scheme B State 3!)
        if (!isDanger && w > 64 && h > 32) {
          const dx = x + w - 18;
          const dy = y + h / 2;
          ctx.beginPath();
          ctx.arc(dx, dy, 7, 0, Math.PI * 2);
          ctx.fillStyle = 'rgba(24, 26, 31, 0.09)';
          ctx.fill();
          ctx.beginPath();
          ctx.arc(dx, dy, 3.2, 0, Math.PI * 2);
          ctx.fillStyle = 'rgba(24, 26, 31, 0.65)';
          ctx.fill();
        }

        if (b.label) {
          ctx.font = '500 12px "Segoe UI Variable Display", "Microsoft YaHei UI", sans-serif';
          const tw = ctx.measureText(b.label).width;
          const pw = tw + 18;
          const ph = 25;
          const px = Math.max(8, Math.min(vw - pw - 8, x));
          const py = y - ph - 8 > 8 ? y - ph - 8 : y + h + 8;

          ctx.shadowColor = 'rgba(15, 23, 42, 0.14)';
          ctx.shadowBlur = 12;
          roundedPath(ctx, px, py, pw, ph, 999);
          ctx.fillStyle = isDanger ? 'rgba(225, 29, 72, 0.94)' : 'rgba(252, 252, 254, 0.94)';
          ctx.fill();
          ctx.shadowBlur = 0;
          ctx.lineWidth = 1;
          ctx.strokeStyle = isDanger ? 'rgba(255, 255, 255, 0.2)' : 'rgba(15, 23, 42, 0.1)';
          ctx.stroke();
          ctx.fillStyle = isDanger ? '#ffffff' : '#181a1f';
          ctx.textBaseline = 'middle';
          ctx.fillText(b.label, px + 9, py + ph / 2);
        }
        ctx.restore();
      }

      // 2) Ultra-refined monochrome silk pointer arc
      for (const a of arrows.values()) {
        const fx = a.from.x / dpr;
        const fy = a.from.y / dpr;
        const tx = a.to.x / dpr;
        const ty = a.to.y / dpr;
        const mx = (fx + tx) / 2;
        const my = (fy + ty) / 2 - 26;
        const fade = Math.min(1, (now - a.createdAt) / 180);

        ctx.save();
        ctx.globalAlpha = fade;
        // White soft backing halo so it reads clearly on dark windows too
        ctx.strokeStyle = 'rgba(255, 255, 255, 0.72)';
        ctx.lineWidth = 4;
        ctx.lineCap = 'round';
        ctx.beginPath();
        ctx.moveTo(fx, fy);
        ctx.quadraticCurveTo(mx, my, tx, ty);
        ctx.stroke();

        ctx.strokeStyle = 'rgba(24, 26, 31, 0.72)';
        ctx.lineWidth = 1.6;
        ctx.stroke();

        const ang = Math.atan2(ty - my, tx - mx);
        const len = 9;
        ctx.beginPath();
        ctx.moveTo(tx - len * Math.cos(ang - 0.55), ty - len * Math.sin(ang - 0.55));
        ctx.lineTo(tx, ty);
        ctx.lineTo(tx - len * Math.cos(ang + 0.55), ty - len * Math.sin(ang + 0.55));
        ctx.stroke();
        ctx.restore();
      }

      // 3) Quiet frosted porcelain whisper chip
      for (const c of callouts.values()) {
        const ax = c.anchor.x / dpr;
        const ay = c.anchor.y / dpr;
        const fade = Math.min(1, (now - c.createdAt) / 180);
        ctx.save();
        ctx.globalAlpha = fade;
        ctx.font = '500 13px "Segoe UI Variable Display", "Microsoft YaHei UI", sans-serif';
        const tw = ctx.measureText(c.title).width;
        const pw = Math.min(320, tw + 26);
        const ph = 34;
        const cx = Math.max(12, Math.min(vw - pw - 12, ax));
        const cy = Math.max(12, Math.min(vh - ph - 12, ay));
        ctx.shadowColor = 'rgba(15, 23, 42, 0.14)';
        ctx.shadowBlur = 16;
        roundedPath(ctx, cx, cy, pw, ph, 12);
        ctx.fillStyle = 'rgba(252, 252, 254, 0.94)';
        ctx.fill();
        ctx.shadowBlur = 0;
        ctx.lineWidth = 1;
        ctx.strokeStyle = 'rgba(15, 23, 42, 0.1)';
        ctx.stroke();
        ctx.fillStyle = '#181a1f';
        ctx.textBaseline = 'middle';
        ctx.fillText(c.title, cx + 13, cy + ph / 2);
        ctx.restore();
      }

      // 4) Scheme B Crystal Pearl Cursor Dot + whisper-soft mist trail
      if (cursor.trail.length > 1) {
        ctx.save();
        for (let i = 1; i < cursor.trail.length; i++) {
          const p0 = cursor.trail[i - 1];
          const p1 = cursor.trail[i];
          const ratio = i / cursor.trail.length;
          ctx.strokeStyle = `rgba(255, 255, 255, ${(ratio * 0.55).toFixed(3)})`;
          ctx.lineWidth = ratio * 4.5;
          ctx.lineCap = 'round';
          ctx.beginPath();
          ctx.moveTo(p0.x / dpr, p0.y / dpr);
          ctx.lineTo(p1.x / dpr, p1.y / dpr);
          ctx.stroke();

          ctx.strokeStyle = `rgba(24, 26, 31, ${(ratio * 0.22).toFixed(3)})`;
          ctx.lineWidth = ratio * 1.6;
          ctx.stroke();
        }
        ctx.restore();
      }

      if (cursor.visible) {
        const cx = cursor.x / dpr;
        const cy = cursor.y / dpr;
        ctx.save();
        if (now - cursor.clickRippleAt < 260) {
          const p = (now - cursor.clickRippleAt) / 260;
          ctx.beginPath();
          ctx.arc(cx, cy, 8 + p * 18, 0, Math.PI * 2);
          ctx.strokeStyle = `rgba(24, 26, 31, ${(0.35 * (1 - p)).toFixed(3)})`;
          ctx.lineWidth = 1.5;
          ctx.stroke();
        }

        // Porcelain crystal halo + crisp graphite core dot
        ctx.shadowColor = 'rgba(15, 23, 42, 0.22)';
        ctx.shadowBlur = 10;
        ctx.beginPath();
        ctx.arc(cx, cy, 8, 0, Math.PI * 2);
        ctx.fillStyle = 'rgba(255, 255, 255, 0.92)';
        ctx.fill();
        ctx.shadowBlur = 0;
        ctx.lineWidth = 1;
        ctx.strokeStyle = 'rgba(15, 23, 42, 0.14)';
        ctx.stroke();

        ctx.beginPath();
        ctx.arc(cx, cy, 3.2, 0, Math.PI * 2);
        ctx.fillStyle = '#181a1f';
        ctx.fill();
        ctx.restore();
      }

      // 5) Brief subtle edge pulse on 1ms emergency stop
      if (emergencyFlash) {
        const elapsed = now - emergencyFlash.createdAt;
        const dur = emergencyFlash.expiresAt - emergencyFlash.createdAt;
        const alpha = Math.max(0, 1 - elapsed / dur) * 0.45;
        ctx.save();
        ctx.strokeStyle = `rgba(225, 29, 72, ${alpha.toFixed(3)})`;
        ctx.lineWidth = 3.5;
        ctx.strokeRect(2, 2, vw - 4, vh - 4);
        ctx.restore();
      }

      if (active()) {
        rafId = requestAnimationFrame(render);
      } else {
        running = false;
      }
    };

    const unlistenPromise = listen<OverlayCommand>('skydive://overlay-cmd', (ev) => {
      const cmd = ev.payload;
      const now = performance.now();
      switch (cmd.kind) {
        case 'highlight_box':
          boxes.set(cmd.id, {
            id: cmd.id,
            rect: cmd.rect,
            label: cmd.label,
            tone: cmd.tone,
            createdAt: now,
            expiresAt: cmd.duration_ms ? now + cmd.duration_ms : undefined,
          });
          break;
        case 'arrow':
          arrows.set(cmd.id, {
            id: cmd.id,
            from: cmd.from,
            to: cmd.to,
            label: cmd.label,
            tone: cmd.tone,
            createdAt: now,
            expiresAt: cmd.duration_ms ? now + cmd.duration_ms : undefined,
          });
          break;
        case 'callout':
          callouts.set(cmd.id, {
            id: cmd.id,
            anchor: cmd.anchor,
            title: cmd.title,
            body: cmd.body,
            step: cmd.step,
            tone: cmd.tone,
            createdAt: now,
            expiresAt: cmd.duration_ms ? now + cmd.duration_ms : undefined,
          });
          break;
        case 'ai_cursor':
          cursor.x = cmd.x;
          cursor.y = cmd.y;
          cursor.visible = cmd.visible;
          cursor.clicking = cmd.clicking;
          if (cmd.visible) cursor.trail.push({ x: cmd.x, y: cmd.y, t: now });
          else cursor.trail = [];
          if (cmd.clicking) cursor.clickRippleAt = now;
          break;
        case 'clear':
          if (cmd.id) {
            boxes.delete(cmd.id);
            arrows.delete(cmd.id);
            callouts.delete(cmd.id);
          } else {
            boxes.clear();
            arrows.clear();
            callouts.clear();
            cursor.visible = false;
            cursor.trail = [];
          }
          break;
        case 'emergency_flash':
          boxes.clear();
          arrows.clear();
          callouts.clear();
          cursor.visible = false;
          cursor.trail = [];
          emergencyFlash = { createdAt: now, expiresAt: now + 480 };
          break;
      }
      wake();
    });

    window.addEventListener('resize', syncSize);
    syncSize();
    return () => {
      cancelAnimationFrame(rafId);
      window.removeEventListener('resize', syncSize);
      unlistenPromise.then((u) => u());
    };
  }, []);

  return (
    <div className="overlay-root" aria-hidden="true">
      <canvas ref={canvasRef} className="overlay-canvas" />
    </div>
  );
}
