package ai.astmora.moralink;

/**
 * Pure relative-motion trackpad & scroll-strip gesture controller for screenless
 * wireless mouse/keyboard mode (zero Android framework imports for fast JVM unit tests).
 *
 * Gestures:
 * - Single-finger slide: accelerated relative pointer movement with lossless fractional carryover
 * - Single-finger tap: Left click
 * - Double-tap & hold/drag: Left button drag (or crisp double-click on quick lift)
 * - Two-finger tap: Right click
 * - Two-finger vertical slide: Smooth wheel scroll (natural or classic)
 * - Three-finger tap: Middle click
 * - Dedicated single-finger scroll rail: One-handed vertical wheel scroll
 */
public final class RelativeTrackpadController {
    public static final int ACTION_DOWN = 0;
    public static final int ACTION_UP = 1;
    public static final int ACTION_MOVE = 2;
    public static final int ACTION_CANCEL = 3;
    public static final int ACTION_POINTER_DOWN = 5;
    public static final int ACTION_POINTER_UP = 6;

    public static final int BUTTON_LEFT = 1;
    public static final int BUTTON_RIGHT = 2;
    public static final int BUTTON_MIDDLE = 3;

    public static final int HAPTIC_CLICK = 1;
    public static final int HAPTIC_RIGHT_CLICK = 2;
    public static final int HAPTIC_DRAG_START = 3;
    public static final int HAPTIC_SCROLL_TICK = 4;

    public static final long DOUBLE_TAP_WINDOW_MS = 260L;
    public static final long TWO_FINGER_TAP_MAX_MS = 280L;
    public static final long THREE_FINGER_TAP_MAX_MS = 300L;

    private static final float TOUCH_SLOP_DP = 3.5f;
    private static final float DOUBLE_TAP_SLOP_DP = 28.0f;
    private static final float BASE_PX_PER_DP = 1.45f;
    private static final float SCROLL_UNITS_PER_DP = 4.6f;
    private static final float WHEEL_EMIT_STEP = 60.0f;

    public interface Sink {
        void sendRelativePointer(int dx, int dy);
        void sendButton(int button, boolean pressed);
        void sendWheel(int delta);
        void sendReset();
        void onHaptic(int kind);
        void onDragStateChanged(boolean dragging);
    }

    public interface Clock {
        long nowMs();
    }

    private enum State {
        IDLE,
        SINGLE_PENDING,
        SINGLE_MOVE,
        DRAG_PENDING,
        DRAG_MOVE,
        TWO_FINGER,
        THREE_FINGER,
        GESTURE_DONE
    }

    private final Sink sink;
    private final Clock clock;

    private float density = 3.0f;
    private float sensitivity = 1.5f;
    private float scrollSensitivity = 1.2f;
    private boolean naturalScroll = true;

    private State state = State.IDLE;
    private boolean leftPressed = false;
    private boolean dragReported = false;

    private float downX;
    private float downY;
    private float lastX;
    private float lastY;
    private long lastMoveMs;
    private float remX;
    private float remY;

    private float lastMidY;
    private float twoFingerStartMidY;
    private long twoFingerDownMs;
    private boolean twoFingerMoved;
    private long threeFingerDownMs;
    private boolean threeFingerMoved;
    private float threeFingerStartX;
    private float threeFingerStartY;
    private float wheelAccum;

    private long lastTapUpMs = -1000L;
    private float lastTapUpX;
    private float lastTapUpY;

    private boolean scrollStripActive = false;
    private float scrollStripLastY;
    private float scrollStripAccum;

    public RelativeTrackpadController(Sink sink, float density) {
        this(sink, density, System::currentTimeMillis);
    }

    public RelativeTrackpadController(Sink sink, float density, Clock clock) {
        this.sink = sink;
        this.density = Math.max(1.0f, density);
        this.clock = clock;
    }

    public void setSensitivity(float sensitivity) {
        this.sensitivity = clamp(sensitivity, 0.5f, 3.5f);
    }

    public float getSensitivity() {
        return sensitivity;
    }

    public void setScrollSensitivity(float scrollSensitivity) {
        this.scrollSensitivity = clamp(scrollSensitivity, 0.5f, 3.0f);
    }

    public float getScrollSensitivity() {
        return scrollSensitivity;
    }

    public void setNaturalScroll(boolean naturalScroll) {
        this.naturalScroll = naturalScroll;
    }

    public boolean isNaturalScroll() {
        return naturalScroll;
    }

    public boolean isDragging() {
        return leftPressed;
    }

    public void onPadTouch(
            int actionMasked,
            int pointerCount,
            float x0,
            float y0,
            float x1,
            float y1) {
        long now = clock.nowMs();
        float slopPx = TOUCH_SLOP_DP * density;
        float doubleTapSlopPx = DOUBLE_TAP_SLOP_DP * density;

        switch (actionMasked) {
            case ACTION_DOWN: {
                downX = x0;
                downY = y0;
                lastX = x0;
                lastY = y0;
                lastMoveMs = now;
                remX = 0f;
                remY = 0f;

                boolean isDoubleTap = (now - lastTapUpMs) <= DOUBLE_TAP_WINDOW_MS
                        && hypot(x0 - lastTapUpX, y0 - lastTapUpY) <= doubleTapSlopPx;
                if (isDoubleTap) {
                    state = State.DRAG_PENDING;
                    sink.sendButton(BUTTON_LEFT, true);
                    leftPressed = true;
                } else {
                    state = State.SINGLE_PENDING;
                }
                break;
            }
            case ACTION_POINTER_DOWN: {
                if (pointerCount >= 3) {
                    releaseDragIfHeld();
                    if (state != State.THREE_FINGER) {
                        state = State.THREE_FINGER;
                        threeFingerDownMs = now;
                        threeFingerMoved = false;
                        threeFingerStartX = x0;
                        threeFingerStartY = y0;
                    }
                    return;
                }
                if (pointerCount == 2 && state != State.TWO_FINGER) {
                    releaseDragIfHeld();
                    state = State.TWO_FINGER;
                    twoFingerDownMs = now;
                    twoFingerMoved = false;
                    lastMidY = (y0 + y1) * 0.5f;
                    twoFingerStartMidY = lastMidY;
                    wheelAccum = 0f;
                }
                break;
            }
            case ACTION_MOVE: {
                if (state == State.THREE_FINGER) {
                    if (hypot(x0 - threeFingerStartX, y0 - threeFingerStartY) >= slopPx) {
                        threeFingerMoved = true;
                    }
                    return;
                }
                if (state == State.TWO_FINGER && pointerCount >= 2) {
                    float midY = (y0 + y1) * 0.5f;
                    if (Math.abs(midY - twoFingerStartMidY) >= slopPx) {
                        twoFingerMoved = true;
                    }
                    float dyPx = midY - lastMidY;
                    lastMidY = midY;
                    emitScrollDelta(dyPx);
                    return;
                }
                if (state == State.SINGLE_PENDING) {
                    if (hypot(x0 - downX, y0 - downY) >= slopPx) {
                        state = State.SINGLE_MOVE;
                        emitRelativeMove(x0 - lastX, y0 - lastY, now);
                        lastX = x0;
                        lastY = y0;
                        lastMoveMs = now;
                    }
                } else if (state == State.SINGLE_MOVE) {
                    emitRelativeMove(x0 - lastX, y0 - lastY, now);
                    lastX = x0;
                    lastY = y0;
                    lastMoveMs = now;
                } else if (state == State.DRAG_PENDING) {
                    if (hypot(x0 - downX, y0 - downY) >= slopPx) {
                        state = State.DRAG_MOVE;
                        setDragReported(true);
                        sink.onHaptic(HAPTIC_DRAG_START);
                        emitRelativeMove(x0 - lastX, y0 - lastY, now);
                        lastX = x0;
                        lastY = y0;
                        lastMoveMs = now;
                    }
                } else if (state == State.DRAG_MOVE) {
                    emitRelativeMove(x0 - lastX, y0 - lastY, now);
                    lastX = x0;
                    lastY = y0;
                    lastMoveMs = now;
                }
                break;
            }
            case ACTION_POINTER_UP: {
                if (state == State.THREE_FINGER && pointerCount <= 3) {
                    if (!threeFingerMoved && (now - threeFingerDownMs) <= THREE_FINGER_TAP_MAX_MS) {
                        sink.sendButton(BUTTON_MIDDLE, true);
                        sink.sendButton(BUTTON_MIDDLE, false);
                        sink.onHaptic(HAPTIC_RIGHT_CLICK);
                    }
                    state = State.GESTURE_DONE;
                } else if (state == State.TWO_FINGER && pointerCount <= 2) {
                    if (!twoFingerMoved && (now - twoFingerDownMs) <= TWO_FINGER_TAP_MAX_MS) {
                        sink.sendButton(BUTTON_RIGHT, true);
                        sink.sendButton(BUTTON_RIGHT, false);
                        sink.onHaptic(HAPTIC_RIGHT_CLICK);
                    }
                    state = State.GESTURE_DONE;
                }
                break;
            }
            case ACTION_UP: {
                if (state == State.SINGLE_PENDING) {
                    sink.sendButton(BUTTON_LEFT, true);
                    sink.sendButton(BUTTON_LEFT, false);
                    sink.onHaptic(HAPTIC_CLICK);
                    lastTapUpMs = now;
                    lastTapUpX = x0;
                    lastTapUpY = y0;
                } else if (state == State.DRAG_PENDING) {
                    // Quick second tap without dragging -> crisp double-click release
                    releaseDragIfHeld();
                    sink.onHaptic(HAPTIC_CLICK);
                    lastTapUpMs = -1000L;
                } else if (state == State.DRAG_MOVE) {
                    releaseDragIfHeld();
                    lastTapUpMs = -1000L;
                }
                remX = 0f;
                remY = 0f;
                wheelAccum = 0f;
                state = State.IDLE;
                break;
            }
            case ACTION_CANCEL: {
                cancelAll();
                break;
            }
            default:
                break;
        }
    }

    public void onScrollStripTouch(int actionMasked, float y) {
        switch (actionMasked) {
            case ACTION_DOWN:
                scrollStripActive = true;
                scrollStripLastY = y;
                scrollStripAccum = 0f;
                break;
            case ACTION_MOVE:
                if (scrollStripActive) {
                    float dyPx = y - scrollStripLastY;
                    scrollStripLastY = y;
                    float dyDp = dyPx / density;
                    float sign = naturalScroll ? 1.0f : -1.0f;
                    scrollStripAccum += dyDp * scrollSensitivity * SCROLL_UNITS_PER_DP * sign;
                    while (Math.abs(scrollStripAccum) >= WHEEL_EMIT_STEP) {
                        int step = scrollStripAccum > 0f ? (int) WHEEL_EMIT_STEP : -(int) WHEEL_EMIT_STEP;
                        scrollStripAccum -= step;
                        sink.sendWheel(step);
                        sink.onHaptic(HAPTIC_SCROLL_TICK);
                    }
                }
                break;
            case ACTION_UP:
            case ACTION_CANCEL:
                scrollStripActive = false;
                scrollStripAccum = 0f;
                break;
            default:
                break;
        }
    }

    public void cancelAll() {
        releaseDragIfHeld();
        state = State.IDLE;
        remX = 0f;
        remY = 0f;
        wheelAccum = 0f;
        scrollStripActive = false;
        scrollStripAccum = 0f;
        sink.sendReset();
    }

    private void emitRelativeMove(float dxPx, float dyPx, long now) {
        if (dxPx == 0f && dyPx == 0f) {
            return;
        }
        float dxDp = dxPx / density;
        float dyDp = dyPx / density;
        float distDp = hypot(dxDp, dyDp);
        float dtMs = clamp((float) (now - lastMoveMs), 4.0f, 40.0f);
        float speedDpPerMs = distDp / dtMs;
        float accel;
        if (speedDpPerMs < 0.12f) {
            accel = 0.78f + (speedDpPerMs / 0.12f) * 0.22f;
        } else {
            accel = 1.0f + Math.min(1.65f, (speedDpPerMs - 0.12f) * 0.95f);
        }
        float gain = sensitivity * BASE_PX_PER_DP * accel;
        remX += dxDp * gain;
        remY += dyDp * gain;
        int outX = (int) remX;
        int outY = (int) remY;
        if (outX != 0 || outY != 0) {
            remX -= outX;
            remY -= outY;
            sink.sendRelativePointer(outX, outY);
        }
    }

    private void emitScrollDelta(float dyPx) {
        if (dyPx == 0f) {
            return;
        }
        float dyDp = dyPx / density;
        float sign = naturalScroll ? 1.0f : -1.0f;
        wheelAccum += dyDp * scrollSensitivity * SCROLL_UNITS_PER_DP * sign;
        while (Math.abs(wheelAccum) >= WHEEL_EMIT_STEP) {
            int step = wheelAccum > 0f ? (int) WHEEL_EMIT_STEP : -(int) WHEEL_EMIT_STEP;
            wheelAccum -= step;
            sink.sendWheel(step);
            sink.onHaptic(HAPTIC_SCROLL_TICK);
        }
    }

    private void releaseDragIfHeld() {
        if (leftPressed) {
            leftPressed = false;
            sink.sendButton(BUTTON_LEFT, false);
        }
        setDragReported(false);
    }

    private void setDragReported(boolean dragging) {
        if (dragReported != dragging) {
            dragReported = dragging;
            sink.onDragStateChanged(dragging);
        }
    }

    private static float clamp(float v, float min, float max) {
        return Math.max(min, Math.min(max, v));
    }

    private static float hypot(float dx, float dy) {
        return (float) Math.hypot(dx, dy);
    }
}
