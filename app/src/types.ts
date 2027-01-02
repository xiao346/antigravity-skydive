export type OverlayTone = 'info' | 'action' | 'guide' | 'danger';

export interface ScreenPoint {
  x: number;
  y: number;
}

export interface ScreenRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type OverlayCommand =
  | {
      kind: 'highlight_box';
      id: string;
      rect: ScreenRect;
      label?: string | null;
      tone: OverlayTone;
      duration_ms?: number | null;
    }
  | {
      kind: 'arrow';
      id: string;
      from: ScreenPoint;
      to: ScreenPoint;
      label?: string | null;
      tone: OverlayTone;
      duration_ms?: number | null;
    }
  | {
      kind: 'callout';
      id: string;
      anchor: ScreenPoint;
      title: string;
      body?: string | null;
      step?: number | null;
      tone: OverlayTone;
      duration_ms?: number | null;
    }
  | {
      kind: 'ai_cursor';
      x: number;
      y: number;
      visible: boolean;
      clicking: boolean;
      label?: string | null;
    }
  | {
      kind: 'clear';
      id?: string | null;
    }
  | {
      kind: 'emergency_flash';
      reason: string;
    };

export type AgentMode = 'act' | 'guide';

export type AgentState =
  | 'idle'
  | 'listening'
  | 'thinking'
  | 'acting'
  | 'guiding'
  | 'awaiting_confirm'
  | 'stopped';

export type BrainProvider =
  | 'antigravity_acp'
  | 'deepseek'
  | 'domestic_realtime'
  | 'google_gemini_live';

export type DomesticVendor = 'qwen_omni_realtime' | 'glm_realtime';

export type DeepSeekVisionMode = 'auto' | 'force_on' | 'text_only';

export type VoiceTriggerMode = 'push_to_talk_right_alt' | 'hands_free_vad';

export type HotkeyModifier = 'ctrl' | 'shift' | 'alt' | 'win';

export interface PttHotkeySpec {
  vk_code: number;
  modifiers: HotkeyModifier[];
  label: string;
}

export const DEFAULT_PTT_HOTKEY: PttHotkeySpec = {
  vk_code: 0xa5,
  modifiers: [],
  label: '右 Alt',
};

export type WakeState = 'off' | 'standby' | 'active';

export type ForegroundProtectionKind =
  | 'fullscreen_exclusive_game'
  | 'protected_security_control'
  | 'elevated_window';

export interface ForegroundProtectionNotice {
  kind: ForegroundProtectionKind;
  window_title: string;
  message: string;
  blocked_action?: boolean;
}

export interface SkydiveConfig {
  mode: AgentMode;
  brain_provider: BrainProvider;
  agy_fast_model: string;
  agy_deep_model: string;
  deepseek_api_key: string;
  deepseek_model: string;
  deepseek_base_url: string;
  deepseek_vision_mode?: DeepSeekVisionMode;
  domestic_vendor: DomesticVendor;
  domestic_api_key: string;
  domestic_endpoint: string;
  gemini_api_key: string;
  gemini_live_model: string;
  voice_trigger: VoiceTriggerMode;
  capture_protected: boolean;
  ptt_hotkey: PttHotkeySpec;
  wake_word_enabled: boolean;
  wake_word: string;
  wake_followup_secs: number;
  preferred_input_device?: string | null;
}

export interface DangerConfirmationRequest {
  request_id: string;
  summary: string;
  matched_rule: string;
  target_rect?: ScreenRect | null;
  timestamp_ms: number;
}

export interface ElevationStatus {
  foreground_title: string;
  foreground_elevated: boolean;
  self_elevated: boolean;
}

export interface RuntimeSnapshot {
  state: AgentState;
  mode: AgentMode;
  brain_provider: BrainProvider;
  subtitle: string;
  capture_protected: boolean;
  emergency_armed: boolean;
  hook_active: boolean;
  elevation: ElevationStatus;
  pending_confirmation?: DangerConfirmationRequest | null;
  ipc_port: number;
  mic_muted: boolean;
  wake_state: WakeState;
  wake_window_remaining_secs: number;
  foreground_protection?: ForegroundProtectionNotice | null;
  asr_engine: string;
  active_input_device?: string | null;
}

export interface CaptionDeltaPayload {
  text: string;
  reset?: boolean;
  done?: boolean;
}

export type CaptionScaleDirective = 'bigger' | 'smaller' | 'super_big' | 'reset';
