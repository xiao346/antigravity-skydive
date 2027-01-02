import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import {
  DEFAULT_PTT_HOTKEY,
  type BrainProvider,
  type DeepSeekVisionMode,
  type DomesticVendor,
  type PttHotkeySpec,
  type RuntimeSnapshot,
  type SkydiveConfig,
  type VoiceTriggerMode,
} from './types';
import {
  LEFT_ALT_REJECT_HINT,
  VK_RCONTROL,
  VK_XBUTTON1,
  VK_XBUTTON2,
  canonicalHotkeyLabel,
  domCodeToVk,
  effectiveHotkeyLabel,
  extractKeyboardModifiers,
  extractMouseModifiers,
  formatVoiceEngineStatus,
  isDefaultRightAlt,
  normalizeHotkeySpec,
  validatePttHotkeyClient,
} from './hotkey';

const GEMINI_LIVE_MODELS = ['gemini-live-1', 'gemini-live-duplex-1'];
const WAKE_FOLLOWUP_OPTIONS = [10, 15, 25] as const;
const DEEPSEEK_VISION_OPTIONS: Array<[DeepSeekVisionMode, string]> = [
  ['auto', '自动'],
  ['force_on', '强制看图'],
  ['text_only', '纯文本'],
];

const PURE_PREFIX_MODIFIER_CODES = new Set([
  'ControlLeft',
  'ShiftLeft',
  'ShiftRight',
  'MetaLeft',
  'MetaRight',
]);

interface SettingsDrawerProps {
  config: SkydiveConfig;
  asrEngine?: string;
  activeInputDevice?: string | null;
  onSaveConfig: (nextCfg: SkydiveConfig) => Promise<void>;
  onHotkeySaved: (
    savedHotkey: PttHotkeySpec,
    updatedConfig?: SkydiveConfig,
    updatedSnap?: RuntimeSnapshot,
  ) => void;
  onResetConversation: () => Promise<void>;
  onClose: () => void;
  onQuit: () => void;
  onHotkeyUiExpandChange?: (expanded: boolean) => void;
}

function vendorLabel(v: DomesticVendor): string {
  return v === 'qwen_omni_realtime' ? '阿里云百炼 · 通义实时' : '智谱 AI · GLM 实时';
}

function voiceModeLabel(v: VoiceTriggerMode, pttLabel: string): string {
  return v === 'push_to_talk_right_alt' ? `按住 ${pttLabel}` : '自由开口';
}

function parseSavedHotkeyResult(
  res: unknown,
  fallback: PttHotkeySpec,
): {
  hotkey: PttHotkeySpec;
  updatedConfig?: SkydiveConfig;
  updatedSnap?: RuntimeSnapshot;
} {
  if (res && typeof res === 'object') {
    const obj = res as Record<string, unknown>;
    if (typeof obj.vk_code === 'number') {
      return { hotkey: normalizeHotkeySpec(res as PttHotkeySpec) };
    }
    if (obj.ptt_hotkey && typeof obj.ptt_hotkey === 'object') {
      const cfg = res as SkydiveConfig;
      return {
        hotkey: normalizeHotkeySpec(cfg.ptt_hotkey),
        updatedConfig: cfg,
      };
    }
    if (typeof obj.state === 'string' && obj.elevation && typeof obj.elevation === 'object') {
      return {
        hotkey: fallback,
        updatedSnap: res as RuntimeSnapshot,
      };
    }
  }
  return { hotkey: fallback };
}

export function SettingsDrawer({
  config,
  asrEngine,
  activeInputDevice,
  onSaveConfig,
  onHotkeySaved,
  onResetConversation,
  onClose,
  onQuit,
  onHotkeyUiExpandChange,
}: SettingsDrawerProps) {
  const wakeLabelId = useId();
  const wakeHelpId = useId();
  const hotkeyErrorId = useId();
  const micSelectId = useId();

  const [isRecording, setIsRecording] = useState(false);
  const [recordingHint, setRecordingHint] = useState<string>('');
  const [hotkeyError, setHotkeyError] = useState<string>('');
  const [savingHotkey, setSavingHotkey] = useState(false);
  const [inputDevices, setInputDevices] = useState<string[]>([]);
  const [devicesLoaded, setDevicesLoaded] = useState(false);

  const recordingBackendActiveRef = useRef(false);
  const pendingRightCtrlRef = useRef(false);
  const mountedRef = useRef(true);

  const currentHotkey = config.ptt_hotkey ?? DEFAULT_PTT_HOTKEY;
  const pttLabel = effectiveHotkeyLabel(currentHotkey);
  const isPttMode = config.voice_trigger === 'push_to_talk_right_alt';
  const wakeWordEnabled = config.wake_word_enabled ?? true;
  const wakeWord = config.wake_word?.trim() || 'sky';
  const followupSecs = config.wake_followup_secs || 15;
  const formattedEngine = formatVoiceEngineStatus(asrEngine);

  const preferredDevice = config.preferred_input_device ?? '';
  const isAutoDevice = preferredDevice.trim().length === 0;
  const selectDeviceValue = isAutoDevice ? '' : preferredDevice;
  const liveInputDevice = activeInputDevice?.trim() || '';
  const isPreferredInList = !isAutoDevice && inputDevices.includes(preferredDevice);
  const showFallbackPreferredOption = !isAutoDevice && !isPreferredInList;
  const isPreferredDisconnected = showFallbackPreferredOption && devicesLoaded;

  const autoOptionLabel =
    isAutoDevice && liveInputDevice
      ? `自动（当前：${liveInputDevice}）`
      : '自动（跟随系统）';

  const micSelectTitle = isAutoDevice
    ? liveInputDevice
      ? `自动跟随系统默认麦克风（当前：${liveInputDevice}）`
      : '自动跟随系统默认麦克风'
    : isPreferredDisconnected
      ? liveInputDevice
        ? `${preferredDevice}（未连接，当前临时使用：${liveInputDevice}）`
        : `${preferredDevice}（未连接）`
      : liveInputDevice && liveInputDevice !== preferredDevice
        ? `已选择：${preferredDevice}（当前生效：${liveInputDevice}）`
        : `当前麦克风：${preferredDevice}`;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  // Fetch available input devices once when the settings drawer opens (zero background polling).
  useEffect(() => {
    let cancelled = false;
    invoke<string[]>('list_input_devices')
      .then((devices) => {
        if (cancelled) return;
        const unique = Array.from(
          new Set(
            (Array.isArray(devices) ? devices : []).filter(
              (d): d is string => typeof d === 'string' && d.trim().length > 0,
            ),
          ),
        );
        setInputDevices(unique);
        setDevicesLoaded(true);
      })
      .catch(() => {
        // Keep graceful fallback (auto + any saved preferred device) if backend query fails.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  useEffect(() => {
    onHotkeyUiExpandChange?.(isPttMode && (isRecording || hotkeyError.length > 0));
  }, [isPttMode, isRecording, hotkeyError, onHotkeyUiExpandChange]);

  const setBackendRecording = useCallback((recording: boolean) => {
    if (recording) {
      if (!recordingBackendActiveRef.current) {
        recordingBackendActiveRef.current = true;
        invoke('set_hotkey_recording', { recording: true }).catch(() => {});
      }
    } else if (recordingBackendActiveRef.current) {
      recordingBackendActiveRef.current = false;
      invoke('set_hotkey_recording', { recording: false }).catch(() => {});
    }
  }, []);

  const stopRecording = useCallback(() => {
    pendingRightCtrlRef.current = false;
    if (mountedRef.current) {
      setIsRecording(false);
      setRecordingHint('');
    }
    setBackendRecording(false);
  }, [setBackendRecording]);

  // Always guarantee set_hotkey_recording(false) on unmount.
  useEffect(() => {
    return () => {
      if (recordingBackendActiveRef.current) {
        recordingBackendActiveRef.current = false;
        invoke('set_hotkey_recording', { recording: false }).catch(() => {});
      }
    };
  }, []);

  // If user switches voice mode away from Push-to-Talk while recording, exit cleanly.
  useEffect(() => {
    if (!isPttMode && isRecording) {
      stopRecording();
      setHotkeyError('');
    }
  }, [isPttMode, isRecording, stopRecording]);

  const submitHotkeySpec = useCallback(
    async (rawSpec: PttHotkeySpec, fromRecording: boolean) => {
      const normalized = normalizeHotkeySpec(rawSpec);
      const clientErr = validatePttHotkeyClient(normalized);
      if (clientErr) {
        setHotkeyError(clientErr);
        return;
      }

      setSavingHotkey(true);
      setHotkeyError('');
      try {
        const res = await invoke<unknown>('validate_and_save_ptt_hotkey', {
          hotkey: normalized,
        });
        const parsed = parseSavedHotkeyResult(res, normalized);
        if (mountedRef.current) {
          onHotkeySaved(parsed.hotkey, parsed.updatedConfig, parsed.updatedSnap);
          setHotkeyError('');
        }
      } catch (err) {
        if (mountedRef.current) {
          const msg =
            typeof err === 'string'
              ? err
              : err instanceof Error
                ? err.message
                : String(err);
          setHotkeyError(msg || '快捷键保存失败，请换一个按键试试');
        }
      } finally {
        if (mountedRef.current) {
          setSavingHotkey(false);
        }
        if (fromRecording) {
          stopRecording();
        } else {
          setBackendRecording(false);
        }
      }
    },
    [onHotkeySaved, setBackendRecording, stopRecording],
  );

  // Keep mouse side-button (XButton1/XButton2) release/auxclick suppressed for the entire
  // lifetime of SettingsDrawer so WebView2 never triggers Back/Forward navigation when the
  // user physically releases the side button ~100ms after mousedown already finished saving.
  useEffect(() => {
    const suppressSideMouseNav = (e: MouseEvent) => {
      if (e.button === 3 || e.button === 4) {
        e.preventDefault();
        e.stopPropagation();
      }
    };

    window.addEventListener('mouseup', suppressSideMouseNav, true);
    window.addEventListener('auxclick', suppressSideMouseNav, true);
    return () => {
      window.removeEventListener('mouseup', suppressSideMouseNav, true);
      window.removeEventListener('auxclick', suppressSideMouseNav, true);
    };
  }, []);

  // Capture-phase keyboard & mouse side-button recorder while recording mode is active.
  useEffect(() => {
    if (!isRecording) return;
    setBackendRecording(true);

    const onBlur = () => {
      stopRecording();
    };

    const onVisibilityChange = () => {
      if (document.hidden) {
        stopRecording();
      }
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.repeat) {
        e.preventDefault();
        e.stopPropagation();
        return;
      }

      if (e.code === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setHotkeyError('');
        stopRecording();
        return;
      }

      e.preventDefault();
      e.stopPropagation();

      // Explicitly reject Left Alt with friendly inline guidance.
      if (e.code === 'AltLeft') {
        pendingRightCtrlRef.current = false;
        setRecordingHint('');
        setHotkeyError(LEFT_ALT_REJECT_HINT);
        return;
      }

      // Hold Right Ctrl: allow either standalone Right Ctrl (on release) OR Ctrl + key combo.
      if (e.code === 'ControlRight') {
        pendingRightCtrlRef.current = true;
        setHotkeyError('');
        setRecordingHint('右 Ctrl（松开确认，或继续按其他键组合）');
        return;
      }

      // Wait for primary key when pure combo-prefix modifier is pressed.
      if (PURE_PREFIX_MODIFIER_CODES.has(e.code)) {
        pendingRightCtrlRef.current = false;
        setHotkeyError('');
        const held: string[] = [];
        if (e.ctrlKey || e.code === 'ControlLeft') held.push('Ctrl');
        if (e.shiftKey || e.code === 'ShiftLeft' || e.code === 'ShiftRight') held.push('Shift');
        if (e.altKey) held.push('Alt');
        if (e.metaKey || e.code === 'MetaLeft' || e.code === 'MetaRight') held.push('Win');
        setRecordingHint(held.length > 0 ? `已按下 ${held.join(' + ')} + … 请继续按主键` : '');
        return;
      }

      pendingRightCtrlRef.current = false;
      const vk = domCodeToVk(e.code);
      if (vk === null) {
        setHotkeyError('暂不识别该按键，请按右 Alt、功能键、组合键或鼠标侧键');
        return;
      }

      const modifiers = extractKeyboardModifiers(e, e.code);
      const spec: PttHotkeySpec = {
        vk_code: vk,
        modifiers,
        label: canonicalHotkeyLabel(vk, modifiers),
      };
      void submitHotkeySpec(spec, true);
    };

    const onKeyUp = (e: KeyboardEvent) => {
      if (e.code === 'ControlRight' && pendingRightCtrlRef.current) {
        e.preventDefault();
        e.stopPropagation();
        pendingRightCtrlRef.current = false;
        const modifiers = extractKeyboardModifiers(e, 'ControlRight');
        const spec: PttHotkeySpec = {
          vk_code: VK_RCONTROL,
          modifiers,
          label: canonicalHotkeyLabel(VK_RCONTROL, modifiers),
        };
        void submitHotkeySpec(spec, true);
        return;
      }

      if (PURE_PREFIX_MODIFIER_CODES.has(e.code)) {
        setRecordingHint('');
      }
    };

    const onMouseDown = (e: MouseEvent) => {
      if (e.button !== 3 && e.button !== 4) return;
      e.preventDefault();
      e.stopPropagation();
      pendingRightCtrlRef.current = false;
      const vk = e.button === 3 ? VK_XBUTTON1 : VK_XBUTTON2;
      const modifiers = extractMouseModifiers(e);
      const spec: PttHotkeySpec = {
        vk_code: vk,
        modifiers,
        label: canonicalHotkeyLabel(vk, modifiers),
      };
      void submitHotkeySpec(spec, true);
    };

    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('keyup', onKeyUp, true);
    window.addEventListener('mousedown', onMouseDown, true);
    window.addEventListener('blur', onBlur);
    document.addEventListener('visibilitychange', onVisibilityChange);

    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('keyup', onKeyUp, true);
      window.removeEventListener('mousedown', onMouseDown, true);
      window.removeEventListener('blur', onBlur);
      document.removeEventListener('visibilitychange', onVisibilityChange);
    };
  }, [isRecording, setBackendRecording, stopRecording, submitHotkeySpec]);

  const startRecording = () => {
    if (savingHotkey) return;
    setHotkeyError('');
    setRecordingHint('');
    setIsRecording(true);
  };

  const resetDefaultHotkey = () => {
    if (savingHotkey) return;
    if (isRecording) {
      stopRecording();
    }
    void submitHotkeySpec(DEFAULT_PTT_HOTKEY, false);
  };

  const footerHint = isPttMode
    ? `按住 ${pttLabel} 说话 · 双击 Esc 急停`
    : wakeWordEnabled
      ? `喊 ${wakeWord} 唤醒 · 双击 Esc 急停`
      : '自由开口说话 · 双击 Esc 急停';

  return (
    <section className="liquid-glass panel-glass" aria-label="设置">
      <div className="panel-inner">
        <div className="seg-track" role="radiogroup" aria-label="大脑引擎">
          {(
            [
              ['antigravity_acp', '反重力'],
              ['deepseek', 'DeepSeek'],
              ['domestic_realtime', '国内实时'],
              ['google_gemini_live', 'Gemini Live'],
            ] as Array<[BrainProvider, string]>
          ).map(([id, label]) => (
            <button
              key={id}
              type="button"
              role="radio"
              aria-checked={config.brain_provider === id}
              className="seg-item"
              onClick={() =>
                void onSaveConfig({
                  ...config,
                  brain_provider: id,
                  ...(id === 'deepseek' && !config.deepseek_model?.trim()
                    ? { deepseek_model: 'deepseek-flash' }
                    : {}),
                })
              }
            >
              {label}
            </button>
          ))}
        </div>

        <div className="row-list">
          {config.brain_provider === 'antigravity_acp' && (
            <>
              <div className="setting-row">
                <span className="row-label">极速档</span>
                <input
                  className="row-input"
                  aria-label="极速档模型"
                  value={config.agy_fast_model}
                  onChange={(e) =>
                    void onSaveConfig({ ...config, agy_fast_model: e.target.value })
                  }
                />
              </div>
              <div className="setting-row">
                <span className="row-label">深度档</span>
                <input
                  className="row-input"
                  aria-label="深度档模型"
                  value={config.agy_deep_model}
                  onChange={(e) =>
                    void onSaveConfig({ ...config, agy_deep_model: e.target.value })
                  }
                />
              </div>
            </>
          )}

          {config.brain_provider === 'deepseek' && (
            <>
              <div className="setting-row">
                <span className="row-label">接口模型</span>
                <input
                  className="row-input"
                  type="text"
                  aria-label="DeepSeek 接口模型"
                  placeholder="默认 deepseek-flash"
                  value={config.deepseek_model ?? ''}
                  onChange={(e) =>
                    void onSaveConfig({
                      ...config,
                      deepseek_model: e.target.value,
                    })
                  }
                />
              </div>
              <div className="setting-row">
                <span className="row-label">DeepSeek 密钥</span>
                <input
                  className="row-input"
                  type="password"
                  aria-label="DeepSeek API 密钥"
                  placeholder="填入 sk-... 密钥"
                  value={config.deepseek_api_key ?? ''}
                  onChange={(e) =>
                    void onSaveConfig({
                      ...config,
                      deepseek_api_key: e.target.value,
                    })
                  }
                />
              </div>
              <div className="setting-row">
                <span className="row-label">接口地址</span>
                <input
                  className="row-input"
                  aria-label="DeepSeek 接口地址"
                  placeholder="默认 https://api.deepseek.com"
                  value={config.deepseek_base_url ?? ''}
                  onChange={(e) =>
                    void onSaveConfig({
                      ...config,
                      deepseek_base_url: e.target.value,
                    })
                  }
                />
              </div>
              <div className="setting-subblock">
                <div className="setting-subrow">
                  <span className="row-sublabel">看图模式</span>
                  <div className="duration-pills" role="radiogroup" aria-label="DeepSeek 看图模式">
                    {DEEPSEEK_VISION_OPTIONS.map(([mode, label]) => (
                      <button
                        key={mode}
                        type="button"
                        role="radio"
                        aria-checked={(config.deepseek_vision_mode ?? 'auto') === mode}
                        className="duration-pill"
                        onClick={() =>
                          void onSaveConfig({
                            ...config,
                            deepseek_vision_mode: mode,
                          })
                        }
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </div>
                <p className="setting-helper">
                  自动：自定义模型默认先试看图，网关不支持时自动降级纯文本并缓存。
                </p>
              </div>
            </>
          )}

          {config.brain_provider === 'domestic_realtime' && (
            <>
              <div className="setting-row">
                <span className="row-label">服务商</span>
                <button
                  type="button"
                  className="row-cycle-btn"
                  onClick={() =>
                    void onSaveConfig({
                      ...config,
                      domestic_vendor:
                        config.domestic_vendor === 'qwen_omni_realtime'
                          ? 'glm_realtime'
                          : 'qwen_omni_realtime',
                    })
                  }
                >
                  <span>{vendorLabel(config.domestic_vendor)}</span>
                  <span aria-hidden="true">›</span>
                </button>
              </div>
              <div className="setting-row">
                <span className="row-label">密钥</span>
                <input
                  className="row-input"
                  type="password"
                  aria-label="国内实时服务密钥"
                  placeholder="填入平台密钥"
                  value={config.domestic_api_key}
                  onChange={(e) =>
                    void onSaveConfig({ ...config, domestic_api_key: e.target.value })
                  }
                />
              </div>
            </>
          )}

          {config.brain_provider === 'google_gemini_live' && (
            <>
              <div className="setting-row">
                <span className="row-label">实时模型</span>
                <button
                  type="button"
                  className="row-cycle-btn"
                  onClick={() => {
                    const idx = GEMINI_LIVE_MODELS.indexOf(config.gemini_live_model);
                    void onSaveConfig({
                      ...config,
                      gemini_live_model:
                        GEMINI_LIVE_MODELS[(idx + 1) % GEMINI_LIVE_MODELS.length],
                    });
                  }}
                >
                  <span>{config.gemini_live_model}</span>
                  <span aria-hidden="true">›</span>
                </button>
              </div>
              <div className="setting-row">
                <span className="row-label">AI Studio 密钥</span>
                <input
                  className="row-input"
                  type="password"
                  aria-label="AI Studio 密钥"
                  placeholder="免费档或付费密钥"
                  value={config.gemini_api_key}
                  onChange={(e) =>
                    void onSaveConfig({ ...config, gemini_api_key: e.target.value })
                  }
                />
              </div>
            </>
          )}

          {/* Voice Trigger Section */}
          <div className="setting-row">
            <span className="row-label">语音触发</span>
            <button
              type="button"
              className="row-cycle-btn"
              onClick={() =>
                void onSaveConfig({
                  ...config,
                  voice_trigger: isPttMode ? 'hands_free_vad' : 'push_to_talk_right_alt',
                })
              }
            >
              <span>{voiceModeLabel(config.voice_trigger, pttLabel)}</span>
              <span aria-hidden="true">›</span>
            </button>
          </div>

          {/* Item #5: Custom Push-to-Talk Hotkey Recorder (Default Right Alt ONLY, Left Alt Disabled) */}
          {isPttMode && (
            <div className="setting-subblock">
              <div className="setting-subrow">
                <span className="row-label">说话快捷键</span>
                <div className="hotkey-controls">
                  <kbd
                    className="hotkey-badge"
                    data-recording={isRecording ? 'true' : undefined}
                    aria-describedby={hotkeyError ? hotkeyErrorId : undefined}
                  >
                    {isRecording ? '等待按键…' : pttLabel}
                  </kbd>
                  {isRecording ? (
                    <button
                      type="button"
                      className="hotkey-action-btn"
                      onClick={() => {
                        setHotkeyError('');
                        stopRecording();
                      }}
                    >
                      取消
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="hotkey-action-btn"
                      disabled={savingHotkey}
                      onClick={startRecording}
                    >
                      修改
                    </button>
                  )}
                  {!isRecording && !isDefaultRightAlt(currentHotkey) && (
                    <button
                      type="button"
                      className="quiet-link hotkey-reset-link"
                      disabled={savingHotkey}
                      onClick={resetDefaultHotkey}
                    >
                      恢复默认
                    </button>
                  )}
                </div>
              </div>

              {isRecording && (
                <div className="hotkey-recording-banner" role="status" aria-live="polite">
                  {recordingHint || '请按下键盘键或鼠标侧键（Esc 取消）'}
                </div>
              )}

              {hotkeyError && (
                <p id={hotkeyErrorId} className="hotkey-error" role="alert" aria-live="assertive">
                  {hotkeyError}
                </p>
              )}
            </div>
          )}

          {/* Item #4: Optional "sky" Wake Word + Continuous Follow-Up Window */}
          {!isPttMode && (
            <div className="setting-subblock">
              <div className="setting-subrow">
                <span id={wakeLabelId} className="row-label">
                  喊 “{wakeWord}” 唤醒
                </span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={wakeWordEnabled}
                  aria-labelledby={wakeLabelId}
                  aria-describedby={wakeHelpId}
                  className="switch-btn"
                  onClick={() =>
                    void onSaveConfig({
                      ...config,
                      wake_word_enabled: !wakeWordEnabled,
                    })
                  }
                >
                  <span className="switch-thumb" />
                </button>
              </div>
              <p id={wakeHelpId} className="setting-helper">
                开启后平时聊天不误听；喊一声 {wakeWord}（或直接说「{wakeWord}，打开浏览器」）后，接下来 {followupSecs} 秒内可直接连续对话，不用每句都喊
              </p>

              {wakeWordEnabled && (
                <div className="setting-subrow setting-subrow-compact">
                  <span className="row-sublabel">连续对话时长</span>
                  <div className="duration-pills" role="radiogroup" aria-label="连续对话时长">
                    {WAKE_FOLLOWUP_OPTIONS.map((secs) => (
                      <button
                        key={secs}
                        type="button"
                        role="radio"
                        aria-checked={followupSecs === secs}
                        className="duration-pill"
                        onClick={() =>
                          void onSaveConfig({
                            ...config,
                            wake_followup_secs: secs,
                          })
                        }
                      >
                        {secs}秒
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}

          {/* Microphone Input Device Selector (defaults to auto-following system default) */}
          <div className="setting-row">
            <label htmlFor={micSelectId} className="row-label">
              麦克风
            </label>
            <select
              id={micSelectId}
              name="preferred_input_device"
              className="row-select"
              value={selectDeviceValue}
              title={micSelectTitle}
              onChange={(e) => {
                const val = e.target.value;
                void onSaveConfig({
                  ...config,
                  preferred_input_device: val || null,
                });
              }}
            >
              <option value="">{autoOptionLabel}</option>
              {showFallbackPreferredOption && (
                <option value={preferredDevice}>
                  {isPreferredDisconnected ? `${preferredDevice}（未连接）` : preferredDevice}
                </option>
              )}
              {inputDevices.map((deviceName) => (
                <option key={deviceName} value={deviceName}>
                  {deviceName}
                </option>
              ))}
            </select>
          </div>
        </div>

        {formattedEngine && (
          <div className="engine-status-line" title="当前生效的语音识别方式">
            <span className="engine-status-dot" aria-hidden="true" />
            <span>语音听写：{formattedEngine}</span>
          </div>
        )}

        <div className="panel-head">
          <span className="panel-hint">{footerHint}</span>
          <div className="panel-actions">
            <button
              type="button"
              className="quiet-link"
              title="清空当前对话记忆，开启新话题"
              onClick={() => void onResetConversation()}
            >
              新对话
            </button>
            <button
              type="button"
              className="quiet-link"
              onClick={() => {
                if (isRecording) stopRecording();
                onClose();
              }}
            >
              收起
            </button>
            <button
              type="button"
              className="quiet-link"
              onClick={() => {
                if (isRecording) stopRecording();
                onQuit();
              }}
            >
              退出
            </button>
          </div>
        </div>
      </div>
    </section>
  );
}
