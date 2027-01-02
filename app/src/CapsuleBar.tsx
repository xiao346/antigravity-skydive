import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { GlassOrb } from './GlassOrb';
import { SettingsDrawer } from './SettingsDrawer';
import { effectiveHotkeyLabel } from './hotkey';
import type {
  CaptionDeltaPayload,
  CaptionScaleDirective,
  ForegroundProtectionNotice,
  PttHotkeySpec,
  RuntimeSnapshot,
  SkydiveConfig,
} from './types';

type PanelMode = 'none' | 'prompt' | 'settings';

const MIN_FONT = 13;
const MAX_FONT = 38;
const ORB_SIZE_PX = 74;
const RESTING_WINDOW_W = 112;
const RESTING_WINDOW_H = 100;
const HANDS_FREE_RESTING_W = 138;
const HANDS_FREE_RESTING_H = 102;
const CAPTION_AUTO_HIDE_MS = 5000;
const CAPTION_FADE_OUT_MS = 180;

function protectionSignature(notice?: ForegroundProtectionNotice | null): string | null {
  if (!notice) return null;
  return `${notice.kind}|${notice.window_title}|${notice.message}`;
}

export function CapsuleBar() {
  const [snap, setSnap] = useState<RuntimeSnapshot | null>(null);
  const [config, setConfig] = useState<SkydiveConfig | null>(null);
  const [panel, setPanel] = useState<PanelMode>('none');
  const [captionText, setCaptionText] = useState<string>('');
  const [captionStreaming, setCaptionStreaming] = useState<boolean>(false);
  const [captionClosing, setCaptionClosing] = useState<boolean>(false);
  const [captionFontPx, setCaptionFontPx] = useState<number>(17);
  const [isSpeaking, setIsSpeaking] = useState<boolean>(false);
  const [isHoveringCaption, setIsHoveringCaption] = useState<boolean>(false);
  const [isResizingCaption, setIsResizingCaption] = useState<boolean>(false);
  const [captionActivityTick, setCaptionActivityTick] = useState<number>(0);
  const [inputText, setInputText] = useState('');
  const [optimisticMuted, setOptimisticMuted] = useState<boolean | null>(null);
  const [dismissedProtectionSig, setDismissedProtectionSig] = useState<string | null>(null);
  const [settingsHotkeyExpanded, setSettingsHotkeyExpanded] = useState<boolean>(false);

  const inputRef = useRef<HTMLInputElement | null>(null);
  const voiceLevelRef = useRef<number>(0);
  const mouseOffsetRef = useRef<{ x: number; y: number }>({ x: 0, y: 0 });
  const isSpeakingRef = useRef<boolean>(false);
  const captionTextRef = useRef<string>('');
  const dismissedTextRef = useRef<string | null>(null);
  const dragOriginRef = useRef<{ x: number; y: number; dragged: boolean } | null>(null);
  const resizeDragRef = useRef<{ startY: number; startFont: number } | null>(null);
  const lastSentBoundsRef = useRef<{ width: number; height: number } | null>(null);
  const streamingCapWRef = useRef<number>(0);
  const streamingCapHRef = useRef<number>(0);
  const captionStreamingRef = useRef<boolean>(false);
  captionTextRef.current = captionText;

  const setStreamingFlag = useCallback((streaming: boolean) => {
    captionStreamingRef.current = streaming;
    setCaptionStreaming(streaming);
  }, []);

  // Dynamically compute exact transparent window bounds anchored to top-center orb
  // so the glass orb NEVER jumps a single pixel while captions, notices, or panels open!
  const syncWindowBounds = useCallback(
    (opts: {
      nextPanel: PanelMode;
      nextCaption: string;
      isCaptionStreaming: boolean;
      nextFontPx: number;
      hasConfirm: boolean;
      isHandsFree: boolean;
      orbPillKind: 'none' | 'muted' | 'wake';
      protectionMessage: string | null;
      protectionHasElevate: boolean;
      wakeWordEnabled: boolean;
      hasAsrEngine: boolean;
      hotkeyExpanded: boolean;
      isDeepSeek: boolean;
    }) => {
      const hasCaption = opts.nextCaption.trim().length > 0;
      let width = opts.isHandsFree ? HANDS_FREE_RESTING_W : RESTING_WINDOW_W;
      let height = opts.isHandsFree ? HANDS_FREE_RESTING_H : RESTING_WINDOW_H;

      if (opts.orbPillKind === 'muted') {
        width = Math.max(width, 138);
        height += 32;
      } else if (opts.orbPillKind === 'wake') {
        width = Math.max(width, 178);
        height += 32;
      }

      if (opts.hasConfirm) {
        width = Math.max(width, 436);
        height += 174;
      }

      if (opts.protectionMessage) {
        const noticeW = opts.protectionHasElevate ? 446 : 416;
        const charsPerLine = opts.protectionHasElevate ? 16 : 20;
        const lines = Math.max(1, Math.ceil(opts.protectionMessage.length / charsPerLine));
        const noticeH = 26 + lines * 20 + 16;
        width = Math.max(width, noticeW);
        height += noticeH + 8;
      }

      if (!hasCaption) {
        streamingCapWRef.current = 0;
        streamingCapHRef.current = 0;
      } else {
        const estChars = Math.min(opts.nextCaption.length, 32);
        const rawCapW = Math.max(
          300,
          Math.min(780, estChars * opts.nextFontPx * 1.05 + 150),
        );
        // While streaming, quantize width into stable tiers (420 / 600 / 780 px) and grow
        // monotonically so the crystal orb and glass caption never jitter horizontally!
        let capW = rawCapW;
        if (opts.isCaptionStreaming) {
          const bucketW = rawCapW <= 420 ? 420 : rawCapW <= 600 ? 600 : 780;
          capW = Math.max(streamingCapWRef.current, bucketW);
          streamingCapWRef.current = capW;
        } else if (streamingCapWRef.current > 0) {
          capW = Math.max(streamingCapWRef.current, rawCapW);
        }
        const lines = Math.max(
          1,
          Math.ceil(
            (opts.nextCaption.length * opts.nextFontPx * 0.98) /
              Math.max(180, capW - 120),
          ),
        );
        let capH = Math.ceil(lines * opts.nextFontPx * 1.48 + 30);
        if (opts.isCaptionStreaming) {
          capH = Math.max(streamingCapHRef.current, capH);
          streamingCapHRef.current = capH;
        } else if (streamingCapHRef.current > 0) {
          capH = Math.max(streamingCapHRef.current, capH);
        }
        width = Math.max(width, capW + 48);
        height += capH + 16;
      }

      if (opts.nextPanel === 'prompt') {
        width = Math.max(width, 456);
        height += 68;
      } else if (opts.nextPanel === 'settings') {
        width = Math.max(width, 444);
        let settingsH = 330 + (opts.isDeepSeek ? 116 : 0);
        if (opts.isHandsFree) {
          settingsH += 116 + (opts.wakeWordEnabled ? 44 : 0);
        } else {
          settingsH += 52 + (opts.hotkeyExpanded ? 98 : 0);
        }
        if (opts.hasAsrEngine) {
          settingsH += 32;
        }
        height += settingsH;
      }

      const roundedW = Math.round(width);
      const roundedH = Math.round(height);
      const prev = lastSentBoundsRef.current;
      if (prev && prev.width === roundedW && prev.height === roundedH) {
        return;
      }
      lastSentBoundsRef.current = { width: roundedW, height: roundedH };
      invoke('set_widget_bounds', { width: roundedW, height: roundedH }).catch(() => {});
    },
    [],
  );

  const applyCaptionScale = useCallback((directive: CaptionScaleDirective) => {
    streamingCapWRef.current = 0;
    streamingCapHRef.current = 0;
    setCaptionClosing(false);
    setCaptionActivityTick((n) => n + 1);
    switch (directive) {
      case 'super_big':
        setCaptionFontPx(34);
        break;
      case 'bigger':
        setCaptionFontPx((c) => Math.min(MAX_FONT, c + 6));
        break;
      case 'smaller':
        setCaptionFontPx((c) => Math.max(MIN_FONT, c - 5));
        break;
      case 'reset':
        setCaptionFontPx(17);
        break;
    }
  }, []);

  useEffect(() => {
    invoke<RuntimeSnapshot>('get_runtime_snapshot')
      .then((s) => {
        setSnap(s);
        const initialSub = s.subtitle?.trim() ?? '';
        if (initialSub.length > 0 && initialSub !== dismissedTextRef.current) {
          setCaptionText(s.subtitle);
        }
      })
      .catch(() => {});
    invoke<SkydiveConfig>('get_config').then(setConfig).catch(() => {});

    const unlistenState = listen<RuntimeSnapshot>('skydive://state-updated', (ev) => {
      const next = ev.payload;
      setSnap(next);
      setOptimisticMuted(null);
      if (!next.foreground_protection) {
        setDismissedProtectionSig(null);
      }
      const trimmedSub = next.subtitle?.trim() ?? '';
      if (trimmedSub.length > 0) {
        if (trimmedSub !== dismissedTextRef.current) {
          dismissedTextRef.current = null;
          if (next.subtitle !== captionTextRef.current) {
            if (!captionStreamingRef.current) {
              streamingCapWRef.current = 0;
              streamingCapHRef.current = 0;
            }
            setCaptionClosing(false);
            setCaptionText(next.subtitle);
            setCaptionActivityTick((n) => n + 1);
          }
        }
      } else {
        // Once backend clears subtitle (e.g., via clear_caption), lift dismissal lock
        dismissedTextRef.current = null;
      }
      if (next.state !== 'thinking' && next.state !== 'acting' && next.state !== 'guiding') {
        setStreamingFlag(false);
      }
      if (next.state !== 'listening' && voiceLevelRef.current !== 0) {
        voiceLevelRef.current = 0;
      }
    });

    const unlistenSpeakingState = listen<boolean>('skydive://speaking-state', (ev) => {
      const speaking = Boolean(ev.payload);
      if (speaking) {
        setCaptionClosing(false);
      }
      if (isSpeakingRef.current !== speaking) {
        isSpeakingRef.current = speaking;
        setIsSpeaking(speaking);
        setCaptionActivityTick((n) => n + 1);
      }
    });

    const unlistenSettings = listen<boolean>('skydive://open-settings', () => {
      setPanel('settings');
    });

    const unlistenVoiceLevel = listen<number>('skydive://voice-level', (ev) => {
      const raw = typeof ev.payload === 'number' ? ev.payload : 0;
      const clamped = Math.max(0, Math.min(1, Number.isFinite(raw) ? raw : 0));
      // Write directly to ref so 50Hz microphone levels NEVER re-render the React tree!
      voiceLevelRef.current = clamped;
    });

    const unlistenCaptionDelta = listen<CaptionDeltaPayload | string>(
      'skydive://caption-delta',
      (ev) => {
        const payload = ev.payload;
        if (typeof payload === 'string') {
          if (payload.length > 0) {
            dismissedTextRef.current = null;
            setCaptionClosing(false);
            setStreamingFlag(true);
            setCaptionText((prev) => prev + payload);
            setCaptionActivityTick((n) => n + 1);
          }
          return;
        }
        if (payload.reset) {
          const nextText = payload.text ?? '';
          if (
            nextText.trim().length === 0 ||
            !payload.done ||
            !captionStreamingRef.current
          ) {
            streamingCapWRef.current = 0;
            streamingCapHRef.current = 0;
          }
          dismissedTextRef.current = null;
          setCaptionClosing(false);
          setCaptionText(nextText);
          if (nextText.length > 0) {
            setCaptionActivityTick((n) => n + 1);
          }
        } else if (payload.text) {
          dismissedTextRef.current = null;
          setCaptionClosing(false);
          setCaptionText((prev) => prev + payload.text);
          setCaptionActivityTick((n) => n + 1);
        }
        setStreamingFlag(!payload.done);
      },
    );

    const unlistenCaptionScale = listen<CaptionScaleDirective>(
      'skydive://caption-scale',
      (ev) => {
        if (ev.payload) {
          applyCaptionScale(ev.payload);
        }
      },
    );

    return () => {
      unlistenState.then((u) => u());
      unlistenSpeakingState.then((u) => u());
      unlistenSettings.then((u) => u());
      unlistenVoiceLevel.then((u) => u());
      unlistenCaptionDelta.then((u) => u());
      unlistenCaptionScale.then((u) => u());
    };
  }, [applyCaptionScale, setStreamingFlag]);

  const state = snap?.state ?? 'idle';
  const listening = state === 'listening';
  const busy = state === 'acting' || state === 'thinking';
  const isHandsFree = config?.voice_trigger === 'hands_free_vad';
  const wakeWordEnabled = config?.wake_word_enabled ?? true;
  const wakeWord = config?.wake_word?.trim() || 'sky';
  const pttLabel = effectiveHotkeyLabel(config?.ptt_hotkey);
  const micMuted = optimisticMuted ?? Boolean(snap?.mic_muted);
  const effectiveMuted = isHandsFree && micMuted;
  const wakeState = snap?.wake_state ?? 'off';
  const wakeRemainingSecs = snap?.wake_window_remaining_secs ?? 0;

  const rawProtectionNotice = snap?.foreground_protection ?? null;
  const rawProtectionSig = protectionSignature(rawProtectionNotice);
  const activeProtectionNotice =
    rawProtectionNotice && rawProtectionSig !== dismissedProtectionSig
      ? rawProtectionNotice
      : null;

  const hasPendingConfirmation = Boolean(snap?.pending_confirmation);
  const visibleCaption = captionText;

  const showMutedPill = effectiveMuted;
  const showWakeActivePill =
    isHandsFree && !micMuted && wakeWordEnabled && wakeState === 'active';
  const orbPillKind: 'none' | 'muted' | 'wake' = showMutedPill
    ? 'muted'
    : showWakeActivePill
      ? 'wake'
      : 'none';

  const protectionHasElevate = Boolean(
    activeProtectionNotice &&
      activeProtectionNotice.kind === 'elevated_window' &&
      !snap?.elevation.self_elevated,
  );

  // Re-sync transparent window bounds whenever panel, caption, font size, protection notice, or orb status changes.
  useEffect(() => {
    syncWindowBounds({
      nextPanel: panel,
      nextCaption: visibleCaption,
      isCaptionStreaming: captionStreaming,
      nextFontPx: captionFontPx,
      hasConfirm: hasPendingConfirmation,
      isHandsFree,
      orbPillKind,
      protectionMessage: activeProtectionNotice?.message ?? null,
      protectionHasElevate,
      wakeWordEnabled,
      hasAsrEngine: Boolean(snap?.asr_engine?.trim()),
      hotkeyExpanded: settingsHotkeyExpanded,
      isDeepSeek: config?.brain_provider === 'deepseek',
    });
  }, [
    panel,
    visibleCaption,
    captionStreaming,
    captionFontPx,
    hasPendingConfirmation,
    isHandsFree,
    orbPillKind,
    activeProtectionNotice,
    protectionHasElevate,
    wakeWordEnabled,
    snap?.asr_engine,
    settingsHotkeyExpanded,
    config?.brain_provider,
    syncWindowBounds,
  ]);

  const adjustFontSize = (delta: number) => {
    streamingCapWRef.current = 0;
    streamingCapHRef.current = 0;
    setCaptionClosing(false);
    setCaptionActivityTick((n) => n + 1);
    setCaptionFontPx((cur) => Math.max(MIN_FONT, Math.min(MAX_FONT, cur + delta)));
  };

  // Drag-resize grip on caption bottom-right corner
  const startCaptionResize = (e: React.PointerEvent) => {
    e.preventDefault();
    e.stopPropagation();
    streamingCapWRef.current = 0;
    streamingCapHRef.current = 0;
    setIsResizingCaption(true);
    setCaptionClosing(false);
    resizeDragRef.current = { startY: e.screenY, startFont: captionFontPx };
    const onMove = (ev: PointerEvent) => {
      if (!resizeDragRef.current) return;
      const dy = ev.screenY - resizeDragRef.current.startY;
      const next = Math.round(
        Math.max(MIN_FONT, Math.min(MAX_FONT, resizeDragRef.current.startFont + dy * 0.22)),
      );
      setCaptionFontPx(next);
    };
    const onUp = () => {
      resizeDragRef.current = null;
      setIsResizingCaption(false);
      setCaptionActivityTick((n) => n + 1);
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
      window.removeEventListener('pointercancel', onUp);
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    window.addEventListener('pointercancel', onUp);
  };

  // Parallax glass highlight tracking when hovering the orb (ref-only: 0 React re-renders!)
  const handleOrbHoverMove = (e: React.PointerEvent) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const nx = ((e.clientX - rect.left) / rect.width - 0.5) * 2;
    const ny = ((e.clientY - rect.top) / rect.height - 0.5) * 2;
    mouseOffsetRef.current = { x: nx, y: ny };

    const origin = dragOriginRef.current;
    if (!origin || origin.dragged) return;
    if (Math.hypot(e.screenX - origin.x, e.screenY - origin.y) > 4) {
      origin.dragged = true;
      getCurrentWindow().startDragging().catch(() => {});
    }
  };

  const handleOrbPointerDown = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    dragOriginRef.current = { x: e.screenX, y: e.screenY, dragged: false };
  };

  const dismissCaption = useCallback(() => {
    const trimmed = captionText.trim();
    if (trimmed.length > 0) {
      dismissedTextRef.current = trimmed;
    }
    streamingCapWRef.current = 0;
    streamingCapHRef.current = 0;
    setCaptionClosing(false);
    setCaptionText('');
    setStreamingFlag(false);
    setIsHoveringCaption(false);
    invoke('clear_caption').catch(() => {});
  }, [captionText, setStreamingFlag]);

  const handleToggleMicMute = useCallback(async () => {
    const nextMuted = !micMuted;
    setOptimisticMuted(nextMuted);
    try {
      const res = await invoke<unknown>('toggle_mic_mute');
      if (typeof res === 'boolean') {
        setOptimisticMuted(res);
      } else if (res && typeof res === 'object' && 'mic_muted' in res) {
        const maybeSnap = res as RuntimeSnapshot;
        if (typeof maybeSnap.state === 'string' && maybeSnap.elevation) {
          setSnap(maybeSnap);
          setOptimisticMuted(null);
        } else {
          setOptimisticMuted(Boolean((res as { mic_muted: boolean }).mic_muted));
        }
      }
    } catch {
      setOptimisticMuted(null);
    }
  }, [micMuted]);

  const handleDismissProtectionNotice = useCallback(() => {
    if (rawProtectionSig) {
      setDismissedProtectionSig(rawProtectionSig);
    }
    invoke('dismiss_protection_notice').catch(() => {});
  }, [rawProtectionSig]);

  const handleResetConversation = useCallback(async () => {
    dismissedTextRef.current = null;
    streamingCapWRef.current = 0;
    streamingCapHRef.current = 0;
    try {
      await invoke('reset_conversation_memory');
      setStreamingFlag(false);
      setCaptionText('已开启新对话');
      setPanel('none');
    } catch (err) {
      setStreamingFlag(false);
      setCaptionText(`开启新对话失败：${String(err)}`);
    }
  }, [setStreamingFlag]);

  const toggleVoiceListening = useCallback(async () => {
    dismissedTextRef.current = null;
    try {
      const started = await invoke<boolean>('toggle_voice_listening');
      if (started) {
        setPanel('none');
      }
    } catch (err) {
      streamingCapWRef.current = 0;
      streamingCapHRef.current = 0;
      setCaptionText(`麦克风开启失败：${String(err)}`);
    }
  }, []);

  const handleOrbClick = () => {
    const origin = dragOriginRef.current;
    dragOriginRef.current = null;
    if (origin?.dragged) return;
    if (snap?.state === 'listening') {
      void toggleVoiceListening();
      return;
    }
    if (panel === 'none') {
      setPanel('prompt');
      requestAnimationFrame(() => inputRef.current?.focus());
    } else {
      setPanel('none');
    }
  };

  const handlePromptSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    const text = inputText.trim();
    if (!text) return;
    dismissedTextRef.current = null;
    setInputText('');
    setPanel('none');
    await invoke('submit_prompt', { prompt: text }).catch((err) => {
      setCaptionText(`发送指令失败：${String(err)}`);
    });
  };

  const saveConfig = async (nextCfg: SkydiveConfig) => {
    setConfig(nextCfg);
    const updated = await invoke<RuntimeSnapshot>('update_config', { config: nextCfg });
    setSnap(updated);
  };

  const handleHotkeySaved = useCallback(
    (
      savedHotkey: PttHotkeySpec,
      updatedConfig?: SkydiveConfig,
      updatedSnap?: RuntimeSnapshot,
    ) => {
      if (updatedConfig) {
        setConfig(updatedConfig);
      } else {
        setConfig((prev) => (prev ? { ...prev, ptt_hotkey: savedHotkey } : prev));
      }
      if (updatedSnap) {
        setSnap(updatedSnap);
      }
    },
    [],
  );

  const resolveConfirm = async (approved: boolean) => {
    if (!snap?.pending_confirmation) return;
    const updated = await invoke<RuntimeSnapshot>('resolve_danger_confirmation', {
      decision: {
        request_id: snap.pending_confirmation.request_id,
        approved,
      },
    });
    setSnap(updated);
  };

  const settledForAutoHide = state === 'idle' || state === 'stopped' || state === 'guiding';
  const canAutoHideCaption =
    captionText.trim().length > 0 &&
    !captionStreaming &&
    !isSpeaking &&
    !hasPendingConfirmation &&
    panel === 'none' &&
    settledForAutoHide &&
    !isHoveringCaption &&
    !isResizingCaption;

  // Ensure hover/closing flags reset cleanly whenever caption clears so future captions auto-hide reliably.
  useEffect(() => {
    if (captionText.trim().length === 0) {
      setIsHoveringCaption(false);
      setCaptionClosing(false);
    }
  }, [captionText]);

  // 5-second post-speech auto-hide state machine: keeps the final reply visible for 5s after
  // streaming & speech playback both finish, pauses on hover/resize/panel/warn/confirm, then
  // smoothly fades out (180ms) and collapses the transparent window back to only the 74px orb.
  useEffect(() => {
    setCaptionClosing(false);
    if (!canAutoHideCaption) return;

    let fadeTimer: number | undefined;
    const hideTimer = window.setTimeout(() => {
      setCaptionClosing(true);
      fadeTimer = window.setTimeout(() => {
        const trimmed = captionTextRef.current.trim();
        if (trimmed.length > 0) {
          dismissedTextRef.current = trimmed;
        }
        streamingCapWRef.current = 0;
        streamingCapHRef.current = 0;
        setCaptionText('');
        setCaptionClosing(false);
        setStreamingFlag(false);
        setIsHoveringCaption(false);
        invoke('clear_caption').catch(() => {});
      }, CAPTION_FADE_OUT_MS);
    }, CAPTION_AUTO_HIDE_MS);

    return () => {
      window.clearTimeout(hideTimer);
      if (fadeTimer !== undefined) {
        window.clearTimeout(fadeTimer);
      }
    };
  }, [canAutoHideCaption, captionText, captionFontPx, captionActivityTick, setStreamingFlag]);

  const orbTitle = listening
    ? '正在聆听 · 点击光球结束说话并发送'
    : effectiveMuted
      ? '已临时闭麦 · 点击右侧麦克风恢复收声'
      : isHandsFree && wakeWordEnabled && wakeState === 'standby'
        ? `喊「${wakeWord}」唤醒 · 点击对话 · 按住拖动位置`
        : isHandsFree && wakeWordEnabled && wakeState === 'active'
          ? '连续对话中，可直接继续说 · 点击光球打字'
          : !isHandsFree
            ? `按住 ${pttLabel} 说话 · 点击对话 · 按住拖动位置`
            : '点击对话 · 按住拖动位置';

  const promptPlaceholder = effectiveMuted
    ? '当前已临时闭麦，可打字或点击恢复收声…'
    : isHandsFree
      ? wakeWordEnabled
        ? `喊 ${wakeWord} 唤醒，或直接打字告诉我做什么…`
        : '直接开口说话，或打字告诉我做什么…'
      : `告诉我做什么，或点麦克风 / 按住 ${pttLabel} 说话…`;

  const micButtonTitle = isHandsFree
    ? '点击立刻收声说话'
    : `点击开始说话 · 也可按住 ${pttLabel}`;

  return (
    <div className="skydive-stage">
      {/* 1. Always-anchored Optical Crystal Glass Orb (Top-Center) + Hands-Free Mute Satellite */}
      <div className="orb-anchor-wrap">
        <button
          type="button"
          className="glass-orb-trigger"
          aria-label={listening ? '正在聆听，点击结束说话并发送' : '唤醒 Antigravity Skydive'}
          title={orbTitle}
          onPointerDown={handleOrbPointerDown}
          onPointerMove={handleOrbHoverMove}
          onPointerLeave={() => {
            mouseOffsetRef.current = { x: 0, y: 0 };
          }}
          onClick={handleOrbClick}
        >
          <GlassOrb
            size={ORB_SIZE_PX}
            state={state}
            voiceLevelRef={voiceLevelRef}
            mouseOffsetRef={mouseOffsetRef}
            showCausticShadow
            muted={effectiveMuted}
          />
        </button>

        {/* Item #1: One-click Temporary Mute tucked cleanly beside the orb ONLY in Hands-Free mode */}
        {isHandsFree && (
          <button
            type="button"
            className="liquid-glass orb-mute-btn"
            data-muted={micMuted ? 'true' : undefined}
            aria-pressed={micMuted}
            aria-label={micMuted ? '已闭麦，点击恢复收声' : '临时闭麦'}
            title={micMuted ? '点击恢复收声' : '临时闭麦'}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              void handleToggleMicMute();
            }}
          >
            {micMuted ? (
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                <path
                  d="M9 9v2a3 3 0 0 0 5.12 2.12M15 9.34V6a3 3 0 0 0-5.94-.6"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
                <path
                  d="M17 16.95A7 7 0 0 1 5 12v-1m14 0v1a7 7 0 0 1-.11 1.23M12 19v3m-3 0h6M3 3l18 18"
                  stroke="currentColor"
                  strokeWidth="1.9"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            ) : (
              <svg width="13" height="13" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                <rect
                  x="9"
                  y="3"
                  width="6"
                  height="11"
                  rx="3"
                  stroke="currentColor"
                  strokeWidth="1.8"
                />
                <path
                  d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3m-3 0h6"
                  stroke="currentColor"
                  strokeWidth="1.8"
                  strokeLinecap="round"
                />
              </svg>
            )}
          </button>
        )}
      </div>

      {/* Contextual Micro-Pill beneath orb: ONLY shown when Muted or inside Wake Follow-Up Window */}
      {showMutedPill && (
        <div
          className="liquid-glass orb-status-pill orb-status-muted"
          role="status"
          aria-live="polite"
        >
          <span className="orb-status-dot" aria-hidden="true" />
          <span>已闭麦</span>
        </div>
      )}

      {showWakeActivePill && (
        <div
          className="liquid-glass orb-status-pill orb-status-wake"
          role="status"
          aria-live="polite"
        >
          <span className="orb-status-dot" aria-hidden="true" />
          <span>{wakeRemainingSecs > 0 ? `连续对话中 · ${wakeRemainingSecs}s` : '连续对话中'}</span>
        </div>
      )}

      {/* 2. Skydive Signature Live Reply Caption Directly Beneath the Orb (Resizable & 5s Auto-Hide!) */}
      {visibleCaption && (
        <div
          className="liquid-glass caption-glass"
          data-closing={captionClosing ? 'true' : undefined}
          onMouseEnter={() => setIsHoveringCaption(true)}
          onMouseLeave={() => setIsHoveringCaption(false)}
          onWheel={(e) => {
            e.preventDefault();
            adjustFontSize(e.deltaY < 0 ? 2 : -2);
          }}
          title="滚轮或点右侧 A-/A+ 调节字号，也可拖动右下角缩放"
        >
          <div
            className="caption-text"
            data-streaming={captionStreaming}
            style={{ fontSize: `${captionFontPx}px` }}
          >
            {visibleCaption}
            {captionStreaming && <span className="caption-caret" aria-hidden="true" />}
          </div>

          <div className="caption-controls">
            <button
              type="button"
              className="cap-btn"
              disabled={captionFontPx <= MIN_FONT}
              aria-label="缩小文字"
              title="缩小字号"
              onClick={() => adjustFontSize(-3)}
            >
              A−
            </button>
            <button
              type="button"
              className="cap-btn"
              disabled={captionFontPx >= MAX_FONT}
              aria-label="放大文字"
              title="放大字号"
              onClick={() => adjustFontSize(3)}
            >
              A+
            </button>
            {listening ? (
              <button
                type="button"
                className="cap-btn cap-btn-mic-live"
                aria-label="结束说话并发送"
                title="结束说话并发送"
                onClick={() => void toggleVoiceListening()}
              >
                发送
              </button>
            ) : busy ? (
              <button
                type="button"
                className="cap-btn"
                aria-label="急停"
                title="立即停止"
                onClick={() => invoke('trigger_emergency_stop')}
              >
                ■
              </button>
            ) : (
              <button
                type="button"
                className="cap-btn"
                aria-label="收起文字"
                title="收起文字"
                onClick={dismissCaption}
              >
                ×
              </button>
            )}
          </div>

          <div
            className="caption-resize-grip"
            onPointerDown={startCaptionResize}
            title="拖动调整文字大小"
          >
            <svg width="10" height="10" viewBox="0 0 10 10" fill="none" aria-hidden="true">
              <path
                d="M9 3L3 9M9 6.5L6.5 9"
                stroke="currentColor"
                strokeWidth="1.2"
                strokeLinecap="round"
              />
            </svg>
          </div>
        </div>
      )}

      {/* Item #6: Calm Foreground Protection Notice Card (Fullscreen Game / Bank Security / Elevated) */}
      {activeProtectionNotice && (
        <aside
          className="liquid-glass protection-glass"
          data-kind={activeProtectionNotice.kind}
          role="status"
          aria-live="polite"
          aria-label="当前窗口保护提示"
        >
          <span className="protection-icon" aria-hidden="true">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none">
              <path
                d="M12 3l7 3v5.5c0 4.65-3 8.68-7 9.95-4-1.27-7-5.3-7-9.95V6l7-3z"
                stroke="currentColor"
                strokeWidth="1.75"
                strokeLinejoin="round"
              />
              <path
                d="M12 8.5v4.2M12 15.8h.01"
                stroke="currentColor"
                strokeWidth="1.85"
                strokeLinecap="round"
              />
            </svg>
          </span>
          <p className="protection-msg">{activeProtectionNotice.message}</p>
          {protectionHasElevate && (
            <button
              type="button"
              className="protection-elevate-btn"
              title="以管理员身份重启，以便协助操作当前管理员窗口"
              onClick={() => {
                invoke('relaunch_as_admin').catch((err) => {
                  setCaptionText(`提权重启失败：${String(err)}`);
                });
              }}
            >
              提权重启
            </button>
          )}
          <button
            type="button"
            className="protection-close-btn"
            aria-label="收起提示"
            title="收起提示"
            onClick={handleDismissProtectionNotice}
          >
            ×
          </button>
        </aside>
      )}

      {/* 3. High-Risk Confirmation Glass Card (Only Appears on Intercept) */}
      {snap?.pending_confirmation && (
        <section
          className="liquid-glass panel-glass"
          data-danger="true"
          role="alertdialog"
          aria-label="确认操作"
        >
          <div className="panel-inner">
            <div className="panel-head">
              <span className="panel-title">需要确认</span>
              <span className="panel-hint">Esc 取消</span>
            </div>
            <p className="panel-desc">{snap.pending_confirmation.summary}</p>
            <div className="panel-actions">
              <button
                type="button"
                className="glass-btn"
                onClick={() => void resolveConfirm(false)}
              >
                取消
              </button>
              <button
                type="button"
                className="glass-btn glass-btn-danger"
                onClick={() => void resolveConfirm(true)}
              >
                允许一次
              </button>
            </div>
          </div>
        </section>
      )}

      {/* 4. Minimalist Liquid-Glass Prompt Input Pill (Opens cleanly below orb on click) */}
      {panel === 'prompt' && (
        <div className="liquid-glass prompt-glass">
          <form className="prompt-form" onSubmit={handlePromptSubmit}>
            <input
              ref={inputRef}
              className="prompt-input"
              aria-label="输入指令"
              placeholder={promptPlaceholder}
              value={inputText}
              onChange={(e) => setInputText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Escape') {
                  e.preventDefault();
                  setPanel('none');
                }
              }}
            />
          </form>

          <div className="pill-icons">
            {listening ? (
              <button
                type="button"
                className="glass-icon-btn glass-icon-mic-live"
                data-active="true"
                aria-pressed="true"
                aria-label="结束说话并发送"
                title="再次点击结束说话并发送"
                onClick={() => void toggleVoiceListening()}
              >
                <svg width="16" height="16" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                  <rect
                    x="9"
                    y="3"
                    width="6"
                    height="11"
                    rx="3"
                    fill="currentColor"
                    stroke="currentColor"
                    strokeWidth="1.6"
                  />
                  <path
                    d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3m-3 0h6"
                    stroke="currentColor"
                    strokeWidth="1.6"
                    strokeLinecap="round"
                  />
                </svg>
              </button>
            ) : busy ? (
              <button
                type="button"
                className="glass-icon-btn glass-icon-stop"
                aria-label="停止"
                onClick={() => invoke('trigger_emergency_stop')}
              >
                <svg width="13" height="13" viewBox="0 0 14 14" fill="currentColor" aria-hidden="true">
                  <rect x="2.5" y="2.5" width="9" height="9" rx="2.2" />
                </svg>
              </button>
            ) : inputText.trim().length > 0 ? (
              <button
                type="button"
                className="glass-icon-btn glass-icon-send"
                aria-label="发送"
                onClick={handlePromptSubmit}
              >
                <svg width="14" height="14" viewBox="0 0 16 16" fill="none" aria-hidden="true">
                  <path
                    d="M8 12.5V3.5M8 3.5L4 7.5M8 3.5L12 7.5"
                    stroke="currentColor"
                    strokeWidth="1.9"
                    strokeLinecap="round"
                    strokeLinejoin="round"
                  />
                </svg>
              </button>
            ) : (
              <>
                <button
                  type="button"
                  className="glass-icon-btn"
                  aria-pressed="false"
                  aria-label="语音输入"
                  title={micButtonTitle}
                  onClick={() => void toggleVoiceListening()}
                >
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                    <rect
                      x="9"
                      y="3"
                      width="6"
                      height="11"
                      rx="3"
                      stroke="currentColor"
                      strokeWidth="1.6"
                    />
                    <path
                      d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3m-3 0h6"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                    />
                  </svg>
                </button>
                <button
                  type="button"
                  className="glass-icon-btn"
                  aria-label="设置"
                  title="语音与隐私设置"
                  onClick={() => setPanel('settings')}
                >
                  <svg width="16" height="16" viewBox="0 0 24 24" fill="none" aria-hidden="true">
                    <path
                      d="M4 7h16M4 17h16M9 7a2 2 0 1 0 4 0 2 2 0 0 0-4 0zM13 17a2 2 0 1 0 4 0 2 2 0 0 0-4 0z"
                      stroke="currentColor"
                      strokeWidth="1.6"
                      strokeLinecap="round"
                    />
                  </svg>
                </button>
              </>
            )}
          </div>
        </div>
      )}

      {/* 5. Restrained Liquid-Glass Settings Panel */}
      {panel === 'settings' && config && (
        <SettingsDrawer
          config={config}
          asrEngine={snap?.asr_engine}
          activeInputDevice={snap?.active_input_device}
          onSaveConfig={saveConfig}
          onHotkeySaved={handleHotkeySaved}
          onResetConversation={handleResetConversation}
          onClose={() => setPanel('none')}
          onQuit={() => invoke('quit_app')}
          onHotkeyUiExpandChange={setSettingsHotkeyExpanded}
        />
      )}
    </div>
  );
}
