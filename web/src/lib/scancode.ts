/**
 * W3C KeyboardEvent.code → IBM Set-1 扫描码映射（与 apps/viewer/src/imp.rs 完全一致）
 * 及 WebSocket 紧凑二进制输入封包编解码。
 */

export const WS_BIN_VIDEO = 0x01;
export const WS_BIN_AUDIO = 0x02;

const WS_IN_POINTER = 0x01;
const WS_IN_RELATIVE = 0x02;
const WS_IN_BUTTON = 0x03;
const WS_IN_WHEEL = 0x04;
const WS_IN_KEY = 0x05;
const WS_IN_RESET = 0x06;

const CODE_TO_SCANCODE: Record<string, number> = {
  Escape: 0x0001,
  Digit1: 0x0002,
  Digit2: 0x0003,
  Digit3: 0x0004,
  Digit4: 0x0005,
  Digit5: 0x0006,
  Digit6: 0x0007,
  Digit7: 0x0008,
  Digit8: 0x0009,
  Digit9: 0x000a,
  Digit0: 0x000b,
  Minus: 0x000c,
  Equal: 0x000d,
  Backspace: 0x000e,
  Tab: 0x000f,
  KeyQ: 0x0010,
  KeyW: 0x0011,
  KeyE: 0x0012,
  KeyR: 0x0013,
  KeyT: 0x0014,
  KeyY: 0x0015,
  KeyU: 0x0016,
  KeyI: 0x0017,
  KeyO: 0x0018,
  KeyP: 0x0019,
  BracketLeft: 0x001a,
  BracketRight: 0x001b,
  Enter: 0x001c,
  ControlLeft: 0x001d,
  KeyA: 0x001e,
  KeyS: 0x001f,
  KeyD: 0x0020,
  KeyF: 0x0021,
  KeyG: 0x0022,
  KeyH: 0x0023,
  KeyJ: 0x0024,
  KeyK: 0x0025,
  KeyL: 0x0026,
  Semicolon: 0x0027,
  Quote: 0x0028,
  Backquote: 0x0029,
  ShiftLeft: 0x002a,
  Backslash: 0x002b,
  KeyZ: 0x002c,
  KeyX: 0x002d,
  KeyC: 0x002e,
  KeyV: 0x002f,
  KeyB: 0x0030,
  KeyN: 0x0031,
  KeyM: 0x0032,
  Comma: 0x0033,
  Period: 0x0034,
  Slash: 0x0035,
  ShiftRight: 0x0036,
  NumpadMultiply: 0x0037,
  AltLeft: 0x0038,
  Space: 0x0039,
  CapsLock: 0x003a,
  F1: 0x003b,
  F2: 0x003c,
  F3: 0x003d,
  F4: 0x003e,
  F5: 0x003f,
  F6: 0x0040,
  F7: 0x0041,
  F8: 0x0042,
  F9: 0x0043,
  F10: 0x0044,
  NumLock: 0x0045,
  ScrollLock: 0x0046,
  Numpad7: 0x0047,
  Numpad8: 0x0048,
  Numpad9: 0x0049,
  NumpadSubtract: 0x004a,
  Numpad4: 0x004b,
  Numpad5: 0x004c,
  Numpad6: 0x004d,
  NumpadAdd: 0x004e,
  Numpad1: 0x004f,
  Numpad2: 0x0050,
  Numpad3: 0x0051,
  Numpad0: 0x0052,
  NumpadDecimal: 0x0053,
  IntlBackslash: 0x0056,
  F11: 0x0057,
  F12: 0x0058,
  ControlRight: 0xe01d,
  AltRight: 0xe038,
  NumpadEnter: 0xe01c,
  NumpadDivide: 0xe035,
  Insert: 0xe052,
  Delete: 0xe053,
  Home: 0xe047,
  End: 0xe04f,
  PageUp: 0xe049,
  PageDown: 0xe051,
  ArrowUp: 0xe048,
  ArrowLeft: 0xe04b,
  ArrowDown: 0xe050,
  ArrowRight: 0xe04d,
  MetaLeft: 0xe05b,
  OSLeft: 0xe05b,
  MetaRight: 0xe05c,
  OSRight: 0xe05c,
  ContextMenu: 0xe05d,
  PrintScreen: 0xe037,
};

export function domCodeToScanCode(code: string): number | null {
  return CODE_TO_SCANCODE[code] ?? null;
}

export function domMouseButtonToWire(button: number): number | null {
  switch (button) {
    case 0:
      return 1; // Left
    case 1:
      return 3; // Middle
    case 2:
      return 2; // Right
    case 3:
      return 4; // Back
    case 4:
      return 5; // Forward
    default:
      return null;
  }
}

// Reusable scratch buffers for zero-GC binary input encoding (WebSocket.send copies synchronously).
const ptrBuf = new Uint8Array(5);
const ptrView = new DataView(ptrBuf.buffer);
const relBuf = new Uint8Array(9);
const relView = new DataView(relBuf.buffer);
const btnBuf = new Uint8Array(3);
const wheelBuf = new Uint8Array(3);
const wheelView = new DataView(wheelBuf.buffer);
const keyBuf = new Uint8Array(4);
const keyView = new DataView(keyBuf.buffer);
const resetBuf = new Uint8Array([WS_IN_RESET]);

export function encodePointerMove(x: number, y: number): Uint8Array {
  ptrBuf[0] = WS_IN_POINTER;
  ptrView.setUint16(1, Math.max(0, Math.min(65535, Math.round(x))), true);
  ptrView.setUint16(3, Math.max(0, Math.min(65535, Math.round(y))), true);
  return ptrBuf;
}

export function encodeRelativePointer(dx: number, dy: number): Uint8Array {
  relBuf[0] = WS_IN_RELATIVE;
  relView.setInt32(1, Math.trunc(dx), true);
  relView.setInt32(5, Math.trunc(dy), true);
  return relBuf;
}

export function encodeMouseButton(button: number, pressed: boolean): Uint8Array {
  btnBuf[0] = WS_IN_BUTTON;
  btnBuf[1] = button;
  btnBuf[2] = pressed ? 1 : 0;
  return btnBuf;
}

export function encodeWheel(delta: number): Uint8Array {
  const clamped = Math.max(-32768, Math.min(32767, Math.round(delta)));
  wheelBuf[0] = WS_IN_WHEEL;
  wheelView.setInt16(1, clamped, true);
  return wheelBuf;
}

export function encodeKey(scanCode: number, pressed: boolean): Uint8Array {
  keyBuf[0] = WS_IN_KEY;
  keyView.setUint16(1, scanCode & 0xffff, true);
  keyBuf[3] = pressed ? 1 : 0;
  return keyBuf;
}

export function encodeReset(): Uint8Array {
  return resetBuf;
}

export function remoteCursorToCss(shape: string): string {
  switch (shape) {
    case "hidden":
      return "none";
    case "context_menu":
      return "context-menu";
    case "help":
      return "help";
    case "pointer":
      return "pointer";
    case "progress":
      return "progress";
    case "wait":
      return "wait";
    case "cell":
      return "cell";
    case "crosshair":
      return "crosshair";
    case "text":
      return "text";
    case "move":
      return "move";
    case "not_allowed":
      return "not-allowed";
    case "grab":
      return "grab";
    case "grabbing":
      return "grabbing";
    case "ew_resize":
      return "ew-resize";
    case "ns_resize":
      return "ns-resize";
    case "nesw_resize":
      return "nesw-resize";
    case "nwse_resize":
      return "nwse-resize";
    default:
      return "default";
  }
}

export function isModifierScanCode(sc: number): boolean {
  return (
    sc === 0x001d || // ControlLeft
    sc === 0xe01d || // ControlRight
    sc === 0x002a || // ShiftLeft
    sc === 0x0036 || // ShiftRight
    sc === 0x0038 || // AltLeft
    sc === 0xe038 || // AltRight
    sc === 0xe05b || // MetaLeft
    sc === 0xe05c || // MetaRight
    sc === 0x003a || // CapsLock
    sc === 0x0045 || // NumLock
    sc === 0x0046    // ScrollLock
  );
}

export function isAndroidRepeatableScanCode(sc: number): boolean {
  return (
    sc === 0x000e || // Backspace
    sc === 0xe053 || // Delete
    sc === 0xe048 || // ArrowUp
    sc === 0xe050 || // ArrowDown
    sc === 0xe04b || // ArrowLeft
    sc === 0xe04d || // ArrowRight
    sc === 0xe049 || // PageUp
    sc === 0xe051 || // PageDown
    sc === 0x000f || // Tab
    sc === 0x0039    // Space
  );
}

export interface WebKeyDownOptions {
  repeat: boolean;
  isComposing: boolean;
  isProcess: boolean;
  isAndroid: boolean;
  nowMs: number;
}

/**
 * Deduplicates browser keydown/keyup events against IME composition leaks,
 * Process (keyCode 229) + real-key double dispatches (e.g. Wayland/fcitx5 or TSF),
 * and spurious sub-15ms virtual-keyboard bounces, while preserving genuine held-key
 * auto-repeat and fast intentional double-taps.
 */
export class WebKeyInputGuard {
  private readonly keysDown = new Set<number>();
  private readonly suppressedKeys = new Set<number>();
  private readonly lastPressByCode = new Map<number, { at: number; wasProcess: boolean }>();
  private composing = false;
  private lastCompositionEndMs = 0;

  reset(): void {
    this.keysDown.clear();
    this.suppressedKeys.clear();
    this.lastPressByCode.clear();
    this.composing = false;
    this.lastCompositionEndMs = 0;
  }

  onCompositionStart(): void {
    this.composing = true;
  }

  onCompositionEnd(nowMs: number): void {
    this.composing = false;
    this.lastCompositionEndMs = nowMs;
  }

  onKeyDown(sc: number, opts: WebKeyDownOptions): boolean {
    if (opts.isComposing || this.composing) {
      if (!this.keysDown.has(sc)) this.suppressedKeys.add(sc);
      return false;
    }
    if (opts.isAndroid && opts.isProcess) {
      if (!this.keysDown.has(sc)) this.suppressedKeys.add(sc);
      return false;
    }
    if (
      this.lastCompositionEndMs > 0 &&
      opts.nowMs - this.lastCompositionEndMs < 40 &&
      !isModifierScanCode(sc)
    ) {
      if (!this.keysDown.has(sc)) this.suppressedKeys.add(sc);
      return false;
    }

    if (this.keysDown.has(sc)) {
      if (!opts.repeat) {
        return false;
      }
      if (isModifierScanCode(sc) || opts.isProcess) {
        return false;
      }
      if (opts.isAndroid && !isAndroidRepeatableScanCode(sc)) {
        return false;
      }
      return true;
    }

    const prev = this.lastPressByCode.get(sc);
    if (prev) {
      const elapsed = opts.nowMs - prev.at;
      if (prev.wasProcess !== opts.isProcess && elapsed < 45) {
        this.suppressedKeys.add(sc);
        return false;
      }
      if (!opts.isProcess && !prev.wasProcess && elapsed < 15 && !isModifierScanCode(sc)) {
        this.suppressedKeys.add(sc);
        return false;
      }
    }

    this.suppressedKeys.delete(sc);
    this.keysDown.add(sc);
    this.lastPressByCode.set(sc, { at: opts.nowMs, wasProcess: opts.isProcess });
    return true;
  }

  onKeyUp(sc: number): boolean {
    if (this.suppressedKeys.delete(sc) && !this.keysDown.has(sc)) {
      return false;
    }
    return this.keysDown.delete(sc);
  }
}
