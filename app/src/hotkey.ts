import { DEFAULT_PTT_HOTKEY, type HotkeyModifier, type PttHotkeySpec } from './types';

export const VK_XBUTTON1 = 0x05;
export const VK_XBUTTON2 = 0x06;
export const VK_LMENU = 0xa4;
export const VK_RMENU = 0xa5;
export const VK_RCONTROL = 0xa3;

export const LEFT_ALT_REJECT_HINT =
  '已禁用左 Alt（容易和软件菜单冲突），请按右 Alt、其他功能键、组合键或鼠标侧键';

const MODIFIER_ORDER: readonly HotkeyModifier[] = ['ctrl', 'shift', 'alt', 'win'];

const MODIFIER_LABELS: Record<HotkeyModifier, string> = {
  ctrl: 'Ctrl',
  shift: 'Shift',
  alt: 'Alt',
  win: 'Win',
};

const DOM_CODE_TO_VK: Record<string, number> = {
  // Right-side / special keys
  AltRight: 0xa5,
  AltLeft: 0xa4,
  ControlRight: 0xa3,
  ControlLeft: 0xa2,
  ShiftLeft: 0xa0,
  ShiftRight: 0xa1,
  MetaLeft: 0x5b,
  MetaRight: 0x5c,
  CapsLock: 0x14,
  Insert: 0x2d,
  Pause: 0x13,
  ScrollLock: 0x91,
  PrintScreen: 0x2c,
  ContextMenu: 0x5d,
  Space: 0x20,

  // Navigation & editing
  Backspace: 0x08,
  Tab: 0x09,
  Enter: 0x0d,
  NumpadEnter: 0x0d,
  Escape: 0x1b,
  PageUp: 0x21,
  PageDown: 0x22,
  End: 0x23,
  Home: 0x24,
  ArrowLeft: 0x25,
  ArrowUp: 0x26,
  ArrowRight: 0x27,
  ArrowDown: 0x28,
  Delete: 0x2e,

  // Numpad
  Numpad0: 0x60,
  Numpad1: 0x61,
  Numpad2: 0x62,
  Numpad3: 0x63,
  Numpad4: 0x64,
  Numpad5: 0x65,
  Numpad6: 0x66,
  Numpad7: 0x67,
  Numpad8: 0x68,
  Numpad9: 0x69,
  NumpadMultiply: 0x6a,
  NumpadAdd: 0x6b,
  NumpadSubtract: 0x6d,
  NumpadDecimal: 0x6e,
  NumpadDivide: 0x6f,
  NumLock: 0x90,

  // Punctuation
  Semicolon: 0xba,
  Equal: 0xbb,
  Comma: 0xbc,
  Minus: 0xbd,
  Period: 0xbe,
  Slash: 0xbf,
  Backquote: 0xc0,
  BracketLeft: 0xdb,
  Backslash: 0xdc,
  BracketRight: 0xdd,
  Quote: 0xde,
};

export function domCodeToVk(code: string): number | null {
  if (code in DOM_CODE_TO_VK) {
    return DOM_CODE_TO_VK[code];
  }
  // KeyA..KeyZ -> 0x41..0x5A
  if (code.length === 4 && code.startsWith('Key')) {
    const ch = code.charCodeAt(3);
    if (ch >= 0x41 && ch <= 0x5a) {
      return ch;
    }
  }
  // Digit0..Digit9 -> 0x30..0x39
  if (code.length === 6 && code.startsWith('Digit')) {
    const ch = code.charCodeAt(5);
    if (ch >= 0x30 && ch <= 0x39) {
      return ch;
    }
  }
  // F1..F24 -> 0x70..0x87
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) {
    const fn = Number(code.slice(1));
    return 0x70 + fn - 1;
  }
  return null;
}

export function vkCodeLabel(vkCode: number): string {
  if (vkCode >= 0x30 && vkCode <= 0x39) return String.fromCharCode(vkCode);
  if (vkCode >= 0x41 && vkCode <= 0x5a) return String.fromCharCode(vkCode);
  if (vkCode >= 0x60 && vkCode <= 0x69) return `Num${vkCode - 0x60}`;
  if (vkCode >= 0x70 && vkCode <= 0x87) return `F${vkCode - 0x70 + 1}`;

  switch (vkCode) {
    case 0x04:
      return '鼠标中键';
    case 0x05:
      return '鼠标后退侧键';
    case 0x06:
      return '鼠标前进侧键';
    case 0x08:
      return 'Backspace';
    case 0x09:
      return 'Tab';
    case 0x0d:
      return 'Enter';
    case 0x10:
      return 'Shift';
    case 0x11:
      return 'Ctrl';
    case 0x12:
      return 'Alt';
    case 0x13:
      return 'Pause';
    case 0x14:
      return 'CapsLock';
    case 0x1b:
      return 'Esc';
    case 0x20:
      return '空格';
    case 0x21:
      return 'PageUp';
    case 0x22:
      return 'PageDown';
    case 0x23:
      return 'End';
    case 0x24:
      return 'Home';
    case 0x25:
      return 'Left';
    case 0x26:
      return 'Up';
    case 0x27:
      return 'Right';
    case 0x28:
      return 'Down';
    case 0x2c:
      return 'PrintScreen';
    case 0x2d:
      return 'Insert';
    case 0x2e:
      return 'Delete';
    case 0x5b:
      return '左 Win';
    case 0x5c:
      return '右 Win';
    case 0x5d:
      return 'Apps';
    case 0x6a:
      return 'Num*';
    case 0x6b:
      return 'Num+';
    case 0x6d:
      return 'Num-';
    case 0x6e:
      return 'Num.';
    case 0x6f:
      return 'Num/';
    case 0x90:
      return 'NumLock';
    case 0x91:
      return 'ScrollLock';
    case 0xa0:
      return '左 Shift';
    case 0xa1:
      return '右 Shift';
    case 0xa2:
      return '左 Ctrl';
    case 0xa3:
      return '右 Ctrl';
    case 0xa4:
      return '左 Alt';
    case 0xa5:
      return '右 Alt';
    case 0xba:
      return ';';
    case 0xbb:
      return '=';
    case 0xbc:
      return ',';
    case 0xbd:
      return '-';
    case 0xbe:
      return '.';
    case 0xbf:
      return '/';
    case 0xc0:
      return '`';
    case 0xdb:
      return '[';
    case 0xdc:
      return '\\';
    case 0xdd:
      return ']';
    case 0xde:
      return "'";
    default:
      return `按键 0x${vkCode.toString(16).toUpperCase()}`;
  }
}

export function normalizeModifiers(mods: HotkeyModifier[]): HotkeyModifier[] {
  return MODIFIER_ORDER.filter((m) => mods.includes(m));
}

export function canonicalHotkeyLabel(vkCode: number, modifiers: HotkeyModifier[]): string {
  const ordered = normalizeModifiers(modifiers);
  const parts = ordered.map((m) => MODIFIER_LABELS[m]);
  parts.push(vkCodeLabel(vkCode));
  return parts.join(' + ');
}

export function normalizeHotkeySpec(spec: PttHotkeySpec): PttHotkeySpec {
  const modifiers = normalizeModifiers(spec.modifiers ?? []);
  return {
    vk_code: spec.vk_code,
    modifiers,
    label: canonicalHotkeyLabel(spec.vk_code, modifiers),
  };
}

export function isDefaultRightAlt(spec?: PttHotkeySpec | null): boolean {
  if (!spec) return true;
  return spec.vk_code === DEFAULT_PTT_HOTKEY.vk_code && (spec.modifiers?.length ?? 0) === 0;
}

export function effectiveHotkeyLabel(spec?: PttHotkeySpec | null): string {
  if (!spec) return DEFAULT_PTT_HOTKEY.label;
  const trimmed = spec.label?.trim();
  if (trimmed) return trimmed;
  return canonicalHotkeyLabel(spec.vk_code, spec.modifiers ?? []);
}

export function extractKeyboardModifiers(
  e: KeyboardEvent,
  primaryCode: string,
): HotkeyModifier[] {
  const mods: HotkeyModifier[] = [];
  const isRightAlt = primaryCode === 'AltRight';
  const isLeftAlt = primaryCode === 'AltLeft';
  const isRightCtrl = primaryCode === 'ControlRight';
  const isLeftCtrl = primaryCode === 'ControlLeft';
  const isShift = primaryCode === 'ShiftLeft' || primaryCode === 'ShiftRight';
  const isWin = primaryCode === 'MetaLeft' || primaryCode === 'MetaRight';
  const altGraph = typeof e.getModifierState === 'function' && e.getModifierState('AltGraph');

  // Windows AltGr layouts synthesize Ctrl+RightAlt; ignore phantom Ctrl when primary key is Right Alt.
  if (e.ctrlKey && !isRightCtrl && !isLeftCtrl && !(isRightAlt && altGraph)) {
    mods.push('ctrl');
  }
  if (e.shiftKey && !isShift) {
    mods.push('shift');
  }
  if (e.altKey && !isRightAlt && !isLeftAlt) {
    mods.push('alt');
  }
  if (e.metaKey && !isWin) {
    mods.push('win');
  }
  return mods;
}

export function extractMouseModifiers(e: MouseEvent): HotkeyModifier[] {
  const mods: HotkeyModifier[] = [];
  if (e.ctrlKey) mods.push('ctrl');
  if (e.shiftKey) mods.push('shift');
  if (e.altKey) mods.push('alt');
  if (e.metaKey) mods.push('win');
  return mods;
}

/**
 * Mirrors `PttHotkeySpec::validate()` from `skydive-protocol` with plain, friendly Chinese hints.
 */
export function validatePttHotkeyClient(spec: PttHotkeySpec): string | null {
  const hasMod = spec.modifiers.length > 0;
  const vk = spec.vk_code;

  if (!vk || vk <= 0 || vk > 0xfe) {
    return '暂不支持这个按键，请换一个键盘键、组合键或鼠标侧键';
  }
  if (vk === 0x01 || vk === 0x02) {
    return '不能将鼠标左右键设为说话快捷键，请使用鼠标侧键或键盘按键';
  }
  if (vk === 0x0d) {
    return '不能将回车键设为说话快捷键，请换其他按键';
  }
  if (vk === 0x1b) {
    return 'Esc 已保留用于急停取消，请换其他按键';
  }
  if (vk === 0xa4 || vk === 0x12) {
    return LEFT_ALT_REJECT_HINT;
  }
  if (vk === 0x5b || vk === 0x5c) {
    return '不能单独把 Win 键设为主键，请搭配其他按键组合使用';
  }
  if ((vk === 0x10 || vk === 0x11 || vk === 0xa0 || vk === 0xa1 || vk === 0xa2) && !hasMod) {
    return '不能单独使用左 Ctrl 或 Shift，请按右 Alt、右 Ctrl、功能键或组合键';
  }
  if ((vk === 0x08 || vk === 0x09 || vk === 0x2e) && !hasMod) {
    return '退格、Tab 或 Delete 键不能单独设置，请配合 Ctrl/Alt/Shift 组合使用';
  }
  if ((vk === 0x20 || (vk >= 0x30 && vk <= 0x5a)) && !hasMod) {
    return '字母、数字和空格键不能单独设置，请配合 Ctrl / Shift / Alt 组合使用';
  }
  return null;
}

/**
 * Translates backend voice recognition engine identifiers into natural, jargon-free Chinese.
 */
export function formatVoiceEngineStatus(raw: string | null | undefined): string {
  const text = (raw ?? '').trim();
  if (!text) return '';

  const lower = text.toLowerCase();
  if (lower === 'downloading') {
    return '离线语音模型后台下载中…';
  }
  if (lower === 'unavailable') {
    return '离线语音待下载（联网自动就绪）';
  }
  if (lower.includes('sensevoice') || lower.includes('sherpa') || lower.includes('onnx')) {
    return '本地离线听写（高精度）';
  }
  if (lower.includes('whisper')) {
    return '本地离线听写';
  }
  if (lower.includes('sapi') || lower.includes('windows') || lower.includes('system')) {
    return '系统自带语音听写';
  }
  if (
    lower.includes('cloud') ||
    lower.includes('realtime') ||
    lower.includes('gemini') ||
    lower.includes('qwen') ||
    lower.includes('glm')
  ) {
    return '云端实时听写';
  }
  // If backend already sent a clean Chinese description with no technical acronyms, show it verbatim.
  if (
    /[\u4e00-\u9fff]/.test(text) &&
    !/\b(onnx|sapi5?|vad|aec|uipi|asr|sherpa|wasm)\b/i.test(text)
  ) {
    return text;
  }
  return '本地离线听写已就绪';
}
