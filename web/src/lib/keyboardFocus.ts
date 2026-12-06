/**
 * Web / Lightweight Viewer keyboard focus capture & double-tap Win (`MetaLeft` / `MetaRight`)
 * exit state machine — mirrors `crates/stream/viewer/src/keyboard_capture.rs`.
 */

export const WIN_HOLD_FLUSH_MS = 280;
export const WIN_DOUBLE_TAP_RELEASE_MS = 240;

export const SC_WIN_LEFT = 0xe05b;
export const SC_WIN_RIGHT = 0xe05c;

export type WinTapState =
  | { kind: 'idle' }
  | { kind: 'first_held'; code: string; scanCode: number; pressedAt: number }
  | { kind: 'first_released'; scanCode: number; releasedAt: number };

export interface KeyboardFocusResult {
  kind: 'ignore' | 'emit' | 'exit_capture';
  events: Array<[number, boolean]>;
  scheduleTimerMs?: number;
  emittedMetaRelease?: boolean;
}

export function isWinKeyCode(code: string): boolean {
  return code === 'MetaLeft' || code === 'MetaRight';
}

export function winScanCodeForDomCode(code: string): number {
  return code === 'MetaRight' ? SC_WIN_RIGHT : SC_WIN_LEFT;
}

export class WebKeyboardFocusCapture {
  private captured: boolean;
  private winState: WinTapState = { kind: 'idle' };

  constructor(initiallyCaptured = true) {
    this.captured = initiallyCaptured;
  }

  isCaptured(): boolean {
    return this.captured;
  }

  enterCapture(): boolean {
    const changed = !this.captured;
    this.captured = true;
    this.winState = { kind: 'idle' };
    return changed;
  }

  exitCapture(): boolean {
    const changed = this.captured;
    this.captured = false;
    this.winState = { kind: 'idle' };
    return changed;
  }

  onKeyDown(
    code: string,
    scanCode: number,
    repeat: boolean,
    otherModsOrKeysHeld: boolean,
    nowMs: number,
  ): KeyboardFocusResult {
    if (!this.captured) {
      return { kind: 'ignore', events: [] };
    }
    if (isWinKeyCode(code)) {
      if (repeat) {
        return { kind: 'ignore', events: [] };
      }
      if (this.winState.kind === 'idle') {
        if (otherModsOrKeysHeld) {
          return { kind: 'emit', events: [[scanCode, true]] };
        }
        this.winState = { kind: 'first_held', code, scanCode, pressedAt: nowMs };
        return { kind: 'ignore', events: [], scheduleTimerMs: WIN_HOLD_FLUSH_MS };
      }
      if (this.winState.kind === 'first_held') {
        return { kind: 'ignore', events: [] };
      }
      const prev = this.winState;
      if (nowMs - prev.releasedAt <= WIN_DOUBLE_TAP_RELEASE_MS) {
        this.winState = { kind: 'idle' };
        this.captured = false;
        return { kind: 'exit_capture', events: [] };
      }
      this.winState = { kind: 'first_held', code, scanCode, pressedAt: nowMs };
      return {
        kind: 'emit',
        events: [
          [prev.scanCode, true],
          [prev.scanCode, false],
        ],
        scheduleTimerMs: WIN_HOLD_FLUSH_MS,
      };
    }

    if (this.winState.kind === 'first_held') {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return {
        kind: 'emit',
        events: [
          [winSc, true],
          [scanCode, true],
        ],
      };
    }
    if (this.winState.kind === 'first_released') {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return {
        kind: 'emit',
        events: [
          [winSc, true],
          [winSc, false],
          [scanCode, true],
        ],
      };
    }
    return { kind: 'emit', events: [[scanCode, true]] };
  }

  onKeyUp(code: string, scanCode: number, nowMs: number): KeyboardFocusResult {
    if (!this.captured) {
      return { kind: 'ignore', events: [] };
    }
    if (isWinKeyCode(code)) {
      if (this.winState.kind === 'first_held' && this.winState.code === code) {
        const heldSc = this.winState.scanCode;
        this.winState = { kind: 'first_released', scanCode: heldSc, releasedAt: nowMs };
        return { kind: 'ignore', events: [], scheduleTimerMs: WIN_DOUBLE_TAP_RELEASE_MS };
      }
      return { kind: 'emit', events: [[scanCode, false]], emittedMetaRelease: true };
    }
    return { kind: 'emit', events: [[scanCode, false]] };
  }

  onPointerClick(): Array<[number, boolean]> {
    if (!this.captured) {
      return [];
    }
    if (this.winState.kind === 'first_held') {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return [[winSc, true]];
    }
    if (this.winState.kind === 'first_released') {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return [
        [winSc, true],
        [winSc, false],
      ];
    }
    return [];
  }

  pollTimer(nowMs: number): Array<[number, boolean]> {
    if (!this.captured) {
      this.winState = { kind: 'idle' };
      return [];
    }
    if (
      this.winState.kind === 'first_held' &&
      nowMs - this.winState.pressedAt >= WIN_HOLD_FLUSH_MS
    ) {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return [[winSc, true]];
    }
    if (
      this.winState.kind === 'first_released' &&
      nowMs - this.winState.releasedAt >= WIN_DOUBLE_TAP_RELEASE_MS
    ) {
      const winSc = this.winState.scanCode;
      this.winState = { kind: 'idle' };
      return [
        [winSc, true],
        [winSc, false],
      ];
    }
    return [];
  }
}
