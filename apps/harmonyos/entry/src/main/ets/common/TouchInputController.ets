import { computeViewportRect, FIT_CONTAIN, ViewportRect } from './Types';

export const ACTION_DOWN: number = 0;
export const ACTION_UP: number = 1;
export const ACTION_MOVE: number = 2;
export const ACTION_CANCEL: number = 3;
export const ACTION_POINTER_DOWN: number = 5;
export const ACTION_POINTER_UP: number = 6;

export const MODE_DIRECT: number = 0;
export const MODE_TRACKPAD: number = 1;
export const MODE_GAME_RELATIVE: number = 2;

// 严格对齐 crates/protocol/src/input.rs MouseButton::try_from(u8)
export const BUTTON_LEFT: number = 1;
export const BUTTON_RIGHT: number = 2;
export const BUTTON_MIDDLE: number = 3;
export const BUTTON_BACK: number = 4;
export const BUTTON_FORWARD: number = 5;

export const MIN_SCALE: number = 1.0;
export const MAX_SCALE: number = 4.0;

const LONG_PRESS_MS: number = 450;
const GAME_HOLD_FIRE_MS: number = 380;
// HarmonyOS ArkUI 触摸坐标单位为 vp（约 160dpi 基准），换算与 Android px 一致的交互手感
const TOUCH_SLOP_VP: number = 7.0;
const PINCH_SLOP_VP: number = 8.0;
const WHEEL_THRESHOLD_VP: number = 3.0;
const WHEEL_DELTA_PER_VP: number = 3.2;
const TRACKPAD_GAIN: number = 1.45;
const GAME_SENSITIVITY: number = 2.6;
const DOUBLE_TAP_DIST_VP: number = 22.0;

export interface ZoomTransform {
  scale: number;
  panX: number;
  panY: number;
}

export interface Point2D {
  x: number;
  y: number;
}

export interface AutoResSize {
  width: number;
  height: number;
}

export interface TouchInputSink {
  sendPointer: (normX: number, normY: number) => void;
  sendRelativePointer: (dx: number, dy: number) => void;
  sendButton: (button: number, pressed: boolean) => void;
  sendWheel: (delta: number) => void;
  sendReset: () => void;
  onOneShotRightClickConsumed: () => void;
  onViewportTransformChanged: (scale: number, panX: number, panY: number) => void;
  onVirtualCursorMoved: (normX: number, normY: number) => void;
}

export function computeAutoResolution(viewW: number, viewH: number): AutoResSize | null {
  if (viewW < 320 || viewH < 240) {
    return null;
  }
  let w = viewW;
  let h = viewH;
  const longEdge = Math.max(w, h);
  if (longEdge > 2560) {
    const ratio = 2560.0 / longEdge;
    w = Math.round(w * ratio);
    h = Math.round(h * ratio);
  }
  w = Math.max(640, Math.min(3840, Math.round(w))) & ~1;
  h = Math.max(480, Math.min(2160, Math.round(h))) & ~1;
  return { width: w, height: h };
}

export function clampPan(
  scale: number,
  panX: number,
  panY: number,
  containerW: number,
  containerH: number,
  baseVideoW: number,
  baseVideoH: number
): ZoomTransform {
  const finiteScale = Number.isFinite(scale) ? scale : 1.0;
  const s = Math.max(MIN_SCALE, Math.min(MAX_SCALE, finiteScale));
  if (containerW <= 0 || containerH <= 0 || baseVideoW <= 0 || baseVideoH <= 0) {
    return { scale: s <= 1.001 ? 1.0 : s, panX: 0, panY: 0 };
  }
  const maxPanX = Math.max(0, (baseVideoW * s - containerW) * 0.5);
  const maxPanY = Math.max(0, (baseVideoH * s - containerH) * 0.5);
  if (s <= 1.001 && maxPanX <= 0.5 && maxPanY <= 0.5) {
    return { scale: 1.0, panX: 0, panY: 0 };
  }
  const px = Number.isFinite(panX) ? panX : 0;
  const py = Number.isFinite(panY) ? panY : 0;
  return {
    scale: s <= 1.001 ? 1.0 : s,
    panX: Math.max(-maxPanX, Math.min(maxPanX, px)),
    panY: Math.max(-maxPanY, Math.min(maxPanY, py))
  };
}

export function zoomAroundPoint(
  oldScale: number,
  oldPanX: number,
  oldPanY: number,
  targetScale: number,
  focusX0: number,
  focusY0: number,
  focusX1: number,
  focusY1: number,
  containerW: number,
  containerH: number,
  baseVideoW: number,
  baseVideoH: number
): ZoomTransform {
  const s0 = Math.max(MIN_SCALE, Math.min(MAX_SCALE, oldScale));
  const s1 = Math.max(MIN_SCALE, Math.min(MAX_SCALE, targetScale));
  const cx = containerW * 0.5;
  const cy = containerH * 0.5;
  const ratio = s1 / s0;
  const nextPanX = focusX1 - cx - (focusX0 - cx - oldPanX) * ratio;
  const nextPanY = focusY1 - cy - (focusY0 - cy - oldPanY) * ratio;
  return clampPan(s1, nextPanX, nextPanY, containerW, containerH, baseVideoW, baseVideoH);
}

export function zoomedTouchToNormalized(
  tx: number,
  ty: number,
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number,
  scale: number,
  panX: number,
  panY: number,
  fitMode: number = FIT_CONTAIN
): Point2D | null {
  if (!Number.isFinite(tx) || !Number.isFinite(ty)) {
    return null;
  }
  const rect: ViewportRect = computeViewportRect(containerW, containerH, videoW, videoH, fitMode);
  const drawW = rect.width;
  const drawH = rect.height;
  if (drawW <= 0 || drawH <= 0) {
    return null;
  }
  const s = Math.max(MIN_SCALE, scale);
  const rx = drawW * 0.5 + (tx - containerW * 0.5 - panX) / s;
  const ry = drawH * 0.5 + (ty - containerH * 0.5 - panY) / s;
  if (rx < 0 || ry < 0 || rx >= drawW || ry >= drawH) {
    return null;
  }
  const u = drawW <= 1 ? 0 : Math.max(0, Math.min(1, rx / (drawW - 1)));
  const v = drawH <= 1 ? 0 : Math.max(0, Math.min(1, ry / (drawH - 1)));
  return {
    x: Math.round(u * 65535),
    y: Math.round(v * 65535)
  };
}

export function normalizedToContainer(
  normX: number,
  normY: number,
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number,
  scale: number,
  panX: number,
  panY: number,
  fitMode: number = FIT_CONTAIN
): Point2D {
  const rect: ViewportRect = computeViewportRect(containerW, containerH, videoW, videoH, fitMode);
  const drawW = rect.width;
  const drawH = rect.height;
  const u = Math.max(0, Math.min(65535, normX)) / 65535;
  const v = Math.max(0, Math.min(65535, normY)) / 65535;
  const localX = u * Math.max(0, drawW - 1);
  const localY = v * Math.max(0, drawH - 1);
  const s = Math.max(MIN_SCALE, scale);
  return {
    x: containerW * 0.5 + panX + (localX - drawW * 0.5) * s,
    y: containerH * 0.5 + panY + (localY - drawH * 0.5) * s
  };
}

enum GestureState {
  IDLE,
  DIRECT_PENDING,
  DIRECT_DRAG,
  DIRECT_TWO_FINGER_MAYBE_SCROLL,
  DIRECT_PINCH_PAN,
  TRACKPAD_SINGLE,
  TRACKPAD_DRAG,
  TRACKPAD_TWO_FINGER,
  GAME_SINGLE,
  GAME_HOLD_FIRE,
  GAME_TWO_FINGER,
  GESTURE_DONE
}

export class TouchInputController {
  private readonly sink: TouchInputSink;

  private mode: number = MODE_DIRECT;
  private fitMode: number = FIT_CONTAIN;
  private state: GestureState = GestureState.IDLE;
  private oneShotRightClick: boolean = false;
  private leftPressed: boolean = false;

  private scale: number = 1.0;
  private panX: number = 0;
  private panY: number = 0;

  private cursorNormX: number = 32768;
  private cursorNormY: number = 32768;

  private downX: number = 0;
  private downY: number = 0;
  private lastX: number = 0;
  private lastY: number = 0;
  private lastX1: number = 0;
  private lastY1: number = 0;
  private downNormX: number = 32768;
  private downNormY: number = 32768;
  private lastNormX: number = 32768;
  private lastNormY: number = 32768;
  private movedBeyondSlop: boolean = false;

  private lastMidX: number = 0;
  private lastMidY: number = 0;
  private twoFingerStartMidY: number = 0;
  private pinchStartDist: number = 0;
  private lastPinchDist: number = 0;
  private wheelAccum: number = 0;
  private twoFingerDownMs: number = 0;
  private twoFingerMoved: boolean = false;

  private lastTapUpMs: number = -1000;
  private lastTapUpX: number = 0;
  private lastTapUpY: number = 0;

  private longPressTimer: number = -1;
  private activeGestureEpoch: number = 0;

  constructor(sink: TouchInputSink) {
    this.sink = sink;
  }

  setMode(nextMode: number): void {
    if (this.mode !== nextMode) {
      this.cancelAll();
      this.mode = nextMode;
    }
  }

  getMode(): number {
    return this.mode;
  }

  setOneShotRightClick(enabled: boolean): void {
    this.oneShotRightClick = enabled;
  }

  isOneShotRightClick(): boolean {
    return this.oneShotRightClick;
  }

  getScale(): number {
    return this.scale;
  }

  getPanX(): number {
    return this.panX;
  }

  getPanY(): number {
    return this.panY;
  }

  getCursorNormX(): number {
    return this.cursorNormX;
  }

  getCursorNormY(): number {
    return this.cursorNormY;
  }

  resetZoom(): void {
    this.scale = 1.0;
    this.panX = 0;
    this.panY = 0;
    this.sink.onViewportTransformChanged(this.scale, this.panX, this.panY);
  }

  setFitMode(nextFitMode: number): void {
    this.fitMode = nextFitMode;
  }

  reclampZoom(containerW: number, containerH: number, videoW: number, videoH: number): void {
    const rect = computeViewportRect(containerW, containerH, videoW, videoH, this.fitMode);
    const clamped = clampPan(this.scale, this.panX, this.panY, containerW, containerH, rect.width, rect.height);
    this.scale = clamped.scale;
    this.panX = clamped.panX;
    this.panY = clamped.panY;
    this.sink.onViewportTransformChanged(this.scale, this.panX, this.panY);
  }

  onTouch(
    actionMasked: number,
    pointerCount: number,
    x0: number,
    y0: number,
    x1: number,
    y1: number,
    containerW: number,
    containerH: number,
    videoW: number,
    videoH: number
  ): void {
    if (this.mode === MODE_TRACKPAD) {
      this.handleTrackpadTouch(actionMasked, pointerCount, x0, y0, x1, y1, containerW, containerH);
    } else if (this.mode === MODE_GAME_RELATIVE) {
      this.handleGameTouch(actionMasked, pointerCount, x0, y0, x1, y1);
    } else {
      this.handleDirectTouch(actionMasked, pointerCount, x0, y0, x1, y1, containerW, containerH, videoW, videoH);
    }
  }

  private handleDirectTouch(
    actionMasked: number,
    pointerCount: number,
    x0: number,
    y0: number,
    x1: number,
    y1: number,
    containerW: number,
    containerH: number,
    videoW: number,
    videoH: number
  ): void {
    if (actionMasked === ACTION_DOWN) {
      this.cancelLongPress();
      const norm = zoomedTouchToNormalized(
        x0, y0, containerW, containerH, videoW, videoH, this.scale, this.panX, this.panY, this.fitMode
      );
      if (norm === null) {
        this.state = GestureState.GESTURE_DONE;
        return;
      }
      this.activeGestureEpoch++;
      this.state = GestureState.DIRECT_PENDING;
      this.downX = x0;
      this.downY = y0;
      this.downNormX = norm.x;
      this.downNormY = norm.y;
      this.lastNormX = norm.x;
      this.lastNormY = norm.y;
      const epoch = this.activeGestureEpoch;
      this.longPressTimer = setTimeout(() => {
        if (this.state === GestureState.DIRECT_PENDING && this.activeGestureEpoch === epoch) {
          this.state = GestureState.GESTURE_DONE;
          this.longPressTimer = -1;
          this.consumeOneShotIfSet();
          this.sink.sendPointer(this.downNormX, this.downNormY);
          this.sink.sendButton(BUTTON_RIGHT, true);
          this.sink.sendButton(BUTTON_RIGHT, false);
        }
      }, LONG_PRESS_MS);
      return;
    }

    if (actionMasked === ACTION_POINTER_DOWN) {
      if (
        pointerCount >= 2 &&
        this.state !== GestureState.DIRECT_TWO_FINGER_MAYBE_SCROLL &&
        this.state !== GestureState.DIRECT_PINCH_PAN
      ) {
        this.cancelLongPress();
        if (this.leftPressed) {
          this.leftPressed = false;
          this.sink.sendButton(BUTTON_LEFT, false);
        }
        this.pinchStartDist = Math.hypot(x1 - x0, y1 - y0);
        this.lastPinchDist = this.pinchStartDist;
        this.lastMidX = (x0 + x1) * 0.5;
        this.lastMidY = (y0 + y1) * 0.5;
        this.wheelAccum = 0;
        this.state = this.scale > 1.03
          ? GestureState.DIRECT_PINCH_PAN
          : GestureState.DIRECT_TWO_FINGER_MAYBE_SCROLL;
      }
      return;
    }

    if (actionMasked === ACTION_MOVE) {
      if (this.state === GestureState.DIRECT_PINCH_PAN && pointerCount >= 2) {
        this.applyPinchPan(x0, y0, x1, y1, containerW, containerH, videoW, videoH);
        return;
      }
      if (this.state === GestureState.DIRECT_TWO_FINGER_MAYBE_SCROLL && pointerCount >= 2) {
        const curDist = Math.hypot(x1 - x0, y1 - y0);
        if (Math.abs(curDist - this.pinchStartDist) >= PINCH_SLOP_VP && this.pinchStartDist > 4) {
          this.state = GestureState.DIRECT_PINCH_PAN;
          this.lastPinchDist = this.pinchStartDist;
          this.applyPinchPan(x0, y0, x1, y1, containerW, containerH, videoW, videoH);
          return;
        }
        const midY = (y0 + y1) * 0.5;
        const dy = midY - this.lastMidY;
        this.lastMidX = (x0 + x1) * 0.5;
        this.lastMidY = midY;
        this.wheelAccum += dy;
        if (Math.abs(this.wheelAccum) >= WHEEL_THRESHOLD_VP) {
          const delta = Math.round(this.wheelAccum * WHEEL_DELTA_PER_VP);
          this.wheelAccum = 0;
          if (delta !== 0) {
            this.sink.sendWheel(delta);
          }
        }
        return;
      }
      if (this.state === GestureState.DIRECT_PENDING) {
        const dx = x0 - this.downX;
        const dy = y0 - this.downY;
        if (dx * dx + dy * dy >= TOUCH_SLOP_VP * TOUCH_SLOP_VP) {
          this.cancelLongPress();
          const norm = zoomedTouchToNormalized(
            x0, y0, containerW, containerH, videoW, videoH, this.scale, this.panX, this.panY, this.fitMode
          );
          if (norm === null) {
            this.state = GestureState.GESTURE_DONE;
            return;
          }
          this.state = GestureState.DIRECT_DRAG;
          this.sink.sendPointer(this.downNormX, this.downNormY);
          this.sink.sendButton(BUTTON_LEFT, true);
          this.leftPressed = true;
          this.lastNormX = norm.x;
          this.lastNormY = norm.y;
          this.sink.sendPointer(norm.x, norm.y);
        }
      } else if (this.state === GestureState.DIRECT_DRAG) {
        const norm = zoomedTouchToNormalized(
          x0, y0, containerW, containerH, videoW, videoH, this.scale, this.panX, this.panY, this.fitMode
        );
        if (norm !== null) {
          this.lastNormX = norm.x;
          this.lastNormY = norm.y;
          this.sink.sendPointer(norm.x, norm.y);
        }
      }
      return;
    }

    if (actionMasked === ACTION_POINTER_UP) {
      if (
        (this.state === GestureState.DIRECT_TWO_FINGER_MAYBE_SCROLL ||
          this.state === GestureState.DIRECT_PINCH_PAN) &&
        pointerCount <= 2
      ) {
        this.state = GestureState.GESTURE_DONE;
      }
      return;
    }

    if (actionMasked === ACTION_UP) {
      this.cancelLongPress();
      if (this.state === GestureState.DIRECT_PENDING) {
        const norm = zoomedTouchToNormalized(
          x0, y0, containerW, containerH, videoW, videoH, this.scale, this.panX, this.panY, this.fitMode
        );
        const nx = norm !== null ? norm.x : this.downNormX;
        const ny = norm !== null ? norm.y : this.downNormY;
        this.sink.sendPointer(nx, ny);
        const btn = this.consumeOneShotIfSet() ? BUTTON_RIGHT : BUTTON_LEFT;
        this.sink.sendButton(btn, true);
        this.sink.sendButton(btn, false);
      } else if (this.state === GestureState.DIRECT_DRAG) {
        const norm = zoomedTouchToNormalized(
          x0, y0, containerW, containerH, videoW, videoH, this.scale, this.panX, this.panY, this.fitMode
        );
        if (norm !== null) {
          this.lastNormX = norm.x;
          this.lastNormY = norm.y;
        }
        this.sink.sendPointer(this.lastNormX, this.lastNormY);
        if (this.leftPressed) {
          this.leftPressed = false;
          this.sink.sendButton(BUTTON_LEFT, false);
        }
      }
      this.state = GestureState.IDLE;
      return;
    }

    if (actionMasked === ACTION_CANCEL) {
      this.cancelAll();
    }
  }

  private applyPinchPan(
    x0: number,
    y0: number,
    x1: number,
    y1: number,
    containerW: number,
    containerH: number,
    videoW: number,
    videoH: number
  ): void {
    const newDist = Math.hypot(x1 - x0, y1 - y0);
    const midX = (x0 + x1) * 0.5;
    const midY = (y0 + y1) * 0.5;
    if (this.lastPinchDist > 2 && newDist > 2) {
      const targetScale = this.scale * (newDist / this.lastPinchDist);
      const rect = computeViewportRect(containerW, containerH, videoW, videoH, this.fitMode);
      const res = zoomAroundPoint(
        this.scale,
        this.panX,
        this.panY,
        targetScale,
        this.lastMidX,
        this.lastMidY,
        midX,
        midY,
        containerW,
        containerH,
        rect.width,
        rect.height
      );
      this.scale = res.scale;
      this.panX = res.panX;
      this.panY = res.panY;
      this.sink.onViewportTransformChanged(this.scale, this.panX, this.panY);
    }
    this.lastPinchDist = newDist;
    this.lastMidX = midX;
    this.lastMidY = midY;
  }

  private handleTrackpadTouch(
    actionMasked: number,
    pointerCount: number,
    x0: number,
    y0: number,
    x1: number,
    y1: number,
    containerW: number,
    containerH: number
  ): void {
    const now = Date.now();
    if (actionMasked === ACTION_DOWN) {
      this.cancelLongPress();
      this.activeGestureEpoch++;
      this.downX = x0;
      this.downY = y0;
      this.lastX = x0;
      this.lastY = y0;
      this.movedBeyondSlop = false;

      const isDoubleTap =
        (now - this.lastTapUpMs) <= 260 &&
        Math.hypot(x0 - this.lastTapUpX, y0 - this.lastTapUpY) < DOUBLE_TAP_DIST_VP;
      if (isDoubleTap) {
        this.state = GestureState.TRACKPAD_DRAG;
        this.sink.sendPointer(this.cursorNormX, this.cursorNormY);
        this.sink.sendButton(BUTTON_LEFT, true);
        this.leftPressed = true;
      } else {
        this.state = GestureState.TRACKPAD_SINGLE;
        const epoch = this.activeGestureEpoch;
        this.longPressTimer = setTimeout(() => {
          if (
            this.state === GestureState.TRACKPAD_SINGLE &&
            !this.movedBeyondSlop &&
            this.activeGestureEpoch === epoch
          ) {
            this.state = GestureState.TRACKPAD_DRAG;
            this.longPressTimer = -1;
            this.sink.sendPointer(this.cursorNormX, this.cursorNormY);
            this.sink.sendButton(BUTTON_LEFT, true);
            this.leftPressed = true;
          }
        }, LONG_PRESS_MS);
      }
      return;
    }

    if (actionMasked === ACTION_POINTER_DOWN) {
      if (pointerCount >= 2 && this.state !== GestureState.TRACKPAD_TWO_FINGER) {
        this.cancelLongPress();
        if (this.leftPressed) {
          this.leftPressed = false;
          this.sink.sendButton(BUTTON_LEFT, false);
        }
        this.state = GestureState.TRACKPAD_TWO_FINGER;
        this.twoFingerDownMs = now;
        this.twoFingerMoved = false;
        this.lastMidY = (y0 + y1) * 0.5;
        this.twoFingerStartMidY = this.lastMidY;
        this.wheelAccum = 0;
      }
      return;
    }

    if (actionMasked === ACTION_MOVE) {
      if (this.state === GestureState.TRACKPAD_TWO_FINGER && pointerCount >= 2) {
        const midY = (y0 + y1) * 0.5;
        if (Math.abs(midY - this.twoFingerStartMidY) >= TOUCH_SLOP_VP) {
          this.twoFingerMoved = true;
        }
        const dy = midY - this.lastMidY;
        this.lastMidY = midY;
        this.wheelAccum += dy;
        if (Math.abs(this.wheelAccum) >= WHEEL_THRESHOLD_VP) {
          const delta = Math.round(this.wheelAccum * WHEEL_DELTA_PER_VP);
          this.wheelAccum = 0;
          if (delta !== 0) {
            this.sink.sendWheel(delta);
          }
        }
        return;
      }
      if (this.state === GestureState.TRACKPAD_SINGLE || this.state === GestureState.TRACKPAD_DRAG) {
        if (!this.movedBeyondSlop && Math.hypot(x0 - this.downX, y0 - this.downY) >= TOUCH_SLOP_VP) {
          this.movedBeyondSlop = true;
          this.cancelLongPress();
        }
        const dx = x0 - this.lastX;
        const dy = y0 - this.lastY;
        this.lastX = x0;
        this.lastY = y0;
        if (dx !== 0 || dy !== 0) {
          const spanW = Math.max(containerW, 240);
          const spanH = Math.max(containerH, 240);
          const nx = Math.round(this.cursorNormX + (dx / spanW) * 65535 * TRACKPAD_GAIN);
          const ny = Math.round(this.cursorNormY + (dy / spanH) * 65535 * TRACKPAD_GAIN);
          this.cursorNormX = Math.max(0, Math.min(65535, nx));
          this.cursorNormY = Math.max(0, Math.min(65535, ny));
          this.sink.sendPointer(this.cursorNormX, this.cursorNormY);
          this.sink.onVirtualCursorMoved(this.cursorNormX, this.cursorNormY);
        }
      }
      return;
    }

    if (actionMasked === ACTION_POINTER_UP) {
      if (this.state === GestureState.TRACKPAD_TWO_FINGER && pointerCount <= 2) {
        if (!this.twoFingerMoved && (now - this.twoFingerDownMs) < 320) {
          this.sink.sendPointer(this.cursorNormX, this.cursorNormY);
          this.sink.sendButton(BUTTON_RIGHT, true);
          this.sink.sendButton(BUTTON_RIGHT, false);
        }
        this.state = GestureState.GESTURE_DONE;
      }
      return;
    }

    if (actionMasked === ACTION_UP) {
      this.cancelLongPress();
      if (this.state === GestureState.TRACKPAD_SINGLE && !this.movedBeyondSlop) {
        this.sink.sendPointer(this.cursorNormX, this.cursorNormY);
        const btn = this.consumeOneShotIfSet() ? BUTTON_RIGHT : BUTTON_LEFT;
        this.sink.sendButton(btn, true);
        this.sink.sendButton(btn, false);
        this.lastTapUpMs = now;
        this.lastTapUpX = x0;
        this.lastTapUpY = y0;
      } else if (this.state === GestureState.TRACKPAD_DRAG && this.leftPressed) {
        this.leftPressed = false;
        this.sink.sendButton(BUTTON_LEFT, false);
      }
      this.state = GestureState.IDLE;
      return;
    }

    if (actionMasked === ACTION_CANCEL) {
      this.cancelAll();
    }
  }

  private handleGameTouch(
    actionMasked: number,
    pointerCount: number,
    x0: number,
    y0: number,
    x1: number,
    y1: number
  ): void {
    const now = Date.now();
    if (actionMasked === ACTION_DOWN) {
      this.cancelLongPress();
      this.activeGestureEpoch++;
      this.state = GestureState.GAME_SINGLE;
      this.downX = x0;
      this.downY = y0;
      this.lastX = x0;
      this.lastY = y0;
      this.movedBeyondSlop = false;
      const epoch = this.activeGestureEpoch;
      this.longPressTimer = setTimeout(() => {
        if (
          this.state === GestureState.GAME_SINGLE &&
          !this.movedBeyondSlop &&
          this.activeGestureEpoch === epoch
        ) {
          this.state = GestureState.GAME_HOLD_FIRE;
          this.longPressTimer = -1;
          this.sink.sendButton(BUTTON_LEFT, true);
          this.leftPressed = true;
        }
      }, GAME_HOLD_FIRE_MS);
      return;
    }

    if (actionMasked === ACTION_POINTER_DOWN) {
      if (pointerCount >= 2 && this.state !== GestureState.GAME_TWO_FINGER) {
        this.cancelLongPress();
        this.state = GestureState.GAME_TWO_FINGER;
        this.twoFingerDownMs = now;
        this.twoFingerMoved = false;
        this.lastX1 = x1;
        this.lastY1 = y1;
      }
      return;
    }

    if (actionMasked === ACTION_MOVE) {
      if (this.state === GestureState.GAME_TWO_FINGER && pointerCount >= 2) {
        if (Math.hypot(x1 - this.lastX1, y1 - this.lastY1) >= TOUCH_SLOP_VP) {
          this.twoFingerMoved = true;
        }
        const dx = Math.round((x0 - this.lastX) * GAME_SENSITIVITY);
        const dy = Math.round((y0 - this.lastY) * GAME_SENSITIVITY);
        this.lastX = x0;
        this.lastY = y0;
        if (dx !== 0 || dy !== 0) {
          this.sink.sendRelativePointer(dx, dy);
        }
        return;
      }
      if (this.state === GestureState.GAME_SINGLE || this.state === GestureState.GAME_HOLD_FIRE) {
        if (!this.movedBeyondSlop && Math.hypot(x0 - this.downX, y0 - this.downY) >= TOUCH_SLOP_VP) {
          this.movedBeyondSlop = true;
          this.cancelLongPress();
        }
        const dx = Math.round((x0 - this.lastX) * GAME_SENSITIVITY);
        const dy = Math.round((y0 - this.lastY) * GAME_SENSITIVITY);
        this.lastX = x0;
        this.lastY = y0;
        if (dx !== 0 || dy !== 0) {
          this.sink.sendRelativePointer(dx, dy);
        }
      }
      return;
    }

    if (actionMasked === ACTION_POINTER_UP) {
      if (this.state === GestureState.GAME_TWO_FINGER && pointerCount <= 2) {
        if (!this.twoFingerMoved && (now - this.twoFingerDownMs) < 320) {
          this.sink.sendButton(BUTTON_RIGHT, true);
          this.sink.sendButton(BUTTON_RIGHT, false);
        }
        this.state = this.leftPressed ? GestureState.GAME_HOLD_FIRE : GestureState.GESTURE_DONE;
      }
      return;
    }

    if (actionMasked === ACTION_UP) {
      this.cancelLongPress();
      if (this.state === GestureState.GAME_SINGLE && !this.movedBeyondSlop) {
        const btn = this.consumeOneShotIfSet() ? BUTTON_RIGHT : BUTTON_LEFT;
        this.sink.sendButton(btn, true);
        this.sink.sendButton(btn, false);
      } else if (this.leftPressed) {
        this.leftPressed = false;
        this.sink.sendButton(BUTTON_LEFT, false);
      }
      this.state = GestureState.IDLE;
      return;
    }

    if (actionMasked === ACTION_CANCEL) {
      this.cancelAll();
    }
  }

  cancelAll(): void {
    this.cancelLongPress();
    this.activeGestureEpoch++;
    const wasPressed = this.leftPressed;
    this.leftPressed = false;
    this.state = GestureState.IDLE;
    if (wasPressed) {
      this.sink.sendButton(BUTTON_LEFT, false);
    }
    this.sink.sendReset();
  }

  private consumeOneShotIfSet(): boolean {
    if (this.oneShotRightClick) {
      this.oneShotRightClick = false;
      this.sink.onOneShotRightClickConsumed();
      return true;
    }
    return false;
  }

  private cancelLongPress(): void {
    if (this.longPressTimer >= 0) {
      clearTimeout(this.longPressTimer);
      this.longPressTimer = -1;
    }
  }
}
