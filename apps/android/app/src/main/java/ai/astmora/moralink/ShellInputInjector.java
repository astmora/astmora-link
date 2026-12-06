package ai.astmora.moralink;

import android.annotation.SuppressLint;
import android.content.Context;
import android.hardware.input.InputManager;
import android.os.IBinder;
import android.os.IInterface;
import android.os.SystemClock;
import android.util.Log;
import android.view.Display;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;

/**
 * Shell 特权原生输入注入器（`UID 2000`）：直通 Android `InputManager.injectInputEvent`，
 * 绕过无障碍分段手势插值实现 1:1 零延迟触控、原生滑轮、真实按键与物理屏幕控制。
 */
@SuppressLint("PrivateApi,DiscouragedPrivateApi")
public final class ShellInputInjector {
    private static final String TAG = "MoraLinkShell";
    private static final int INJECT_INPUT_EVENT_MODE_ASYNC = 0;

    private final InputManager inputManager;
    private final Method injectMethod;
    private final Method setDisplayIdMethod;
    private final IInterface statusBarService;
    private final KeyCharacterMap kcm;
    private final int targetDisplayId;

    private final MotionEvent.PointerProperties[] fingerProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] fingerCoords = new MotionEvent.PointerCoords[1];
    private final MotionEvent.PointerProperties[] pinchProps = new MotionEvent.PointerProperties[2];
    private final MotionEvent.PointerCoords[] pinchCoords = new MotionEvent.PointerCoords[2];
    private final MotionEvent.PointerProperties[] mouseProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] mouseCoords = new MotionEvent.PointerCoords[1];

    private long touchDownTime = 0L;
    private boolean touchDown = false;
    private float lastTouchX = 0f;
    private float lastTouchY = 0f;
    private long lastPermWarnMs = 0L;

    public ShellInputInjector(Context ctx) {
        this(ctx, Display.DEFAULT_DISPLAY);
    }

    public ShellInputInjector(Context ctx, int targetDisplayId) {
        this.targetDisplayId = targetDisplayId;
        this.inputManager = (InputManager) ctx.getSystemService(Context.INPUT_SERVICE);
        try {
            this.injectMethod = InputManager.class.getMethod("injectInputEvent", InputEvent.class, int.class);
            this.setDisplayIdMethod = InputEvent.class.getMethod("setDisplayId", int.class);
        } catch (NoSuchMethodException e) {
            throw new IllegalStateException("找不到 InputManager.injectInputEvent", e);
        }

        IInterface sb = null;
        try {
            IBinder b = (IBinder) ShellWorkarounds.getSystemServiceBinder("statusbar");
            if (b != null) {
                Class<?> stub = Class.forName("com.android.internal.statusbar.IStatusBarService$Stub");
                sb = (IInterface) stub.getMethod("asInterface", IBinder.class).invoke(null, b);
            }
        } catch (Throwable ignored) {
        }
        this.statusBarService = sb;
        this.kcm = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);

        MotionEvent.PointerProperties fp = new MotionEvent.PointerProperties();
        fp.id = 0;
        fp.toolType = MotionEvent.TOOL_TYPE_FINGER;
        fingerProps[0] = fp;
        fingerCoords[0] = new MotionEvent.PointerCoords();

        for (int i = 0; i < 2; i++) {
            MotionEvent.PointerProperties pp = new MotionEvent.PointerProperties();
            pp.id = i;
            pp.toolType = MotionEvent.TOOL_TYPE_FINGER;
            pinchProps[i] = pp;
            pinchCoords[i] = new MotionEvent.PointerCoords();
        }

        MotionEvent.PointerProperties mp = new MotionEvent.PointerProperties();
        mp.id = 0;
        mp.toolType = MotionEvent.TOOL_TYPE_MOUSE;
        mouseProps[0] = mp;
        mouseCoords[0] = new MotionEvent.PointerCoords();
    }

    public synchronized void dispatchAction(int[] act, int physW, int physH) {
        int kind = act[0];
        if (kind == 1) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectTouchDown(pt[0], pt[1]);
            injectTouchUp(pt[0], pt[1]);
        } else if (kind == 2) {
            float[] p0 = clamp(act[1], act[2], physW, physH);
            float[] p1 = clamp(act[3], act[4], physW, physH);
            injectTouchDown(p0[0], p0[1]);
            injectTouchMove(p1[0], p1[1]);
            injectTouchUp(p1[0], p1[1]);
        } else if (kind == 3) {
            performGlobal(act[6]);
        } else if (kind == 4) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectTouchDown(pt[0], pt[1]);
        } else if (kind == 5) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectTouchMove(pt[0], pt[1]);
        } else if (kind == 6) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectTouchUp(pt[0], pt[1]);
        } else if (kind == 7) {
            injectTouchCancel();
        } else if (kind == 8) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectWheel(pt[0], pt[1], act[3]);
        } else if (kind == 9) {
            performEdit(act[6], act[1]);
        } else if (kind == 10) {
            float[] pt = clamp(act[1], act[2], physW, physH);
            injectPinch(pt[0], pt[1], act[3], physW, physH);
        }
    }

    public synchronized void tap(int x, int y, int physW, int physH, boolean longPress) {
        float[] pt = clamp(x, y, physW, physH);
        injectTouchDown(pt[0], pt[1]);
        SystemClock.sleep(longPress ? 550L : 45L);
        injectTouchUp(pt[0], pt[1]);
    }

    public synchronized void swipe(int x1, int y1, int x2, int y2, int durationMs, int physW, int physH) {
        float[] p0 = clamp(x1, y1, physW, physH);
        float[] p1 = clamp(x2, y2, physW, physH);
        int dur = Math.max(60, Math.min(3000, durationMs > 0 ? durationMs : 280));
        int steps = Math.max(6, Math.min(40, dur / 16));
        long sleepPerStep = Math.max(4L, dur / steps);
        injectTouchDown(p0[0], p0[1]);
        for (int i = 1; i <= steps; i++) {
            SystemClock.sleep(sleepPerStep);
            float t = i / (float) steps;
            float cx = p0[0] + (p1[0] - p0[0]) * t;
            float cy = p0[1] + (p1[1] - p0[1]) * t;
            injectTouchMove(cx, cy);
        }
        injectTouchUp(p1[0], p1[1]);
    }

    public synchronized void scrollDirection(String direction, int physW, int physH) {
        int cx = physW / 2;
        int cy = physH / 2;
        String dir = direction == null ? "down" : direction.trim().toLowerCase();
        if ("up".equals(dir)) {
            swipe(cx, (int) (physH * 0.28f), cx, (int) (physH * 0.74f), 300, physW, physH);
        } else if ("left".equals(dir)) {
            swipe((int) (physW * 0.80f), cy, (int) (physW * 0.20f), cy, 260, physW, physH);
        } else if ("right".equals(dir)) {
            swipe((int) (physW * 0.20f), cy, (int) (physW * 0.80f), cy, 260, physW, physH);
        } else {
            swipe(cx, (int) (physH * 0.74f), cx, (int) (physH * 0.28f), 300, physW, physH);
        }
    }

    public synchronized boolean pressNamedKey(String keyName) {
        if (keyName == null) {
            return false;
        }
        switch (keyName.trim().toLowerCase()) {
            case "back":
                injectKeyPress(KeyEvent.KEYCODE_BACK, 0);
                return true;
            case "home":
                injectKeyPress(KeyEvent.KEYCODE_HOME, 0);
                return true;
            case "recents":
                injectKeyPress(KeyEvent.KEYCODE_APP_SWITCH, 0);
                return true;
            case "enter":
                injectKeyPress(KeyEvent.KEYCODE_ENTER, 0);
                return true;
            case "del":
            case "backspace":
                injectKeyPress(KeyEvent.KEYCODE_DEL, 0);
                return true;
            case "tab":
                injectKeyPress(KeyEvent.KEYCODE_TAB, 0);
                return true;
            case "notifications":
                invokeStatusBar("expandNotificationsPanel");
                return true;
            case "quick_settings":
            case "quick-settings":
                invokeStatusBar("expandSettingsPanel");
                return true;
            case "lock":
            case "power":
                injectKeyPress(KeyEvent.KEYCODE_POWER, 0);
                return true;
            case "wakeup":
                injectKeyPress(KeyEvent.KEYCODE_WAKEUP, 0);
                return true;
            case "volume_up":
            case "volume-up":
                injectKeyPress(KeyEvent.KEYCODE_VOLUME_UP, 0);
                return true;
            case "volume_down":
            case "volume-down":
                injectKeyPress(KeyEvent.KEYCODE_VOLUME_DOWN, 0);
                return true;
            case "select_all":
                injectKeyPress(KeyEvent.KEYCODE_A, KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON);
                return true;
            case "paste":
                injectKeyPress(KeyEvent.KEYCODE_PASTE, 0);
                return true;
            case "ctrl_v":
                injectKeyPress(KeyEvent.KEYCODE_V, KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON);
                return true;
            default:
                return false;
        }
    }

    private void injectTouchDown(float x, float y) {
        if (touchDown) {
            injectTouchCancel();
        }
        long now = SystemClock.uptimeMillis();
        touchDownTime = now;
        touchDown = true;
        lastTouchX = x;
        lastTouchY = y;
        sendTouch(MotionEvent.ACTION_DOWN, now, x, y, 1.0f);
    }

    private void injectTouchMove(float x, float y) {
        if (!touchDown) {
            return;
        }
        lastTouchX = x;
        lastTouchY = y;
        sendTouch(MotionEvent.ACTION_MOVE, SystemClock.uptimeMillis(), x, y, 1.0f);
    }

    private void injectTouchUp(float x, float y) {
        if (!touchDown) {
            return;
        }
        lastTouchX = x;
        lastTouchY = y;
        touchDown = false;
        sendTouch(MotionEvent.ACTION_UP, SystemClock.uptimeMillis(), x, y, 0.0f);
    }

    private void injectTouchCancel() {
        if (!touchDown) {
            return;
        }
        touchDown = false;
        sendTouch(MotionEvent.ACTION_CANCEL, SystemClock.uptimeMillis(), lastTouchX, lastTouchY, 0.0f);
    }

    private void sendTouch(int action, long eventTime, float x, float y, float pressure) {
        MotionEvent.PointerCoords c = fingerCoords[0];
        c.clear();
        c.x = x;
        c.y = y;
        c.pressure = pressure;
        c.size = 1.0f;
        MotionEvent ev = MotionEvent.obtain(
                touchDownTime, eventTime, action, 1, fingerProps, fingerCoords,
                0, 0, 1.0f, 1.0f, -1, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        injectEvent(ev);
    }

    private void injectWheel(float x, float y, int dy) {
        if (dy == 0) {
            return;
        }
        float vScroll = Math.max(-8.0f, Math.min(8.0f, dy / 220.0f));
        long now = SystemClock.uptimeMillis();

        MotionEvent.PointerCoords mc = mouseCoords[0];
        mc.clear();
        mc.x = x;
        mc.y = y;
        MotionEvent hover = MotionEvent.obtain(
                now, now, MotionEvent.ACTION_HOVER_MOVE, 1, mouseProps, mouseCoords,
                0, 0, 1.0f, 1.0f, -1, 0, InputDevice.SOURCE_MOUSE, 0);
        injectEvent(hover);

        mc.clear();
        mc.x = x;
        mc.y = y;
        mc.setAxisValue(MotionEvent.AXIS_VSCROLL, vScroll);
        MotionEvent scroll = MotionEvent.obtain(
                now, now, MotionEvent.ACTION_SCROLL, 1, mouseProps, mouseCoords,
                0, 0, 1.0f, 1.0f, -1, 0, InputDevice.SOURCE_MOUSE, 0);
        injectEvent(scroll);
    }

    private void injectPinch(float cx, float cy, int delta, int physW, int physH) {
        if (delta == 0) {
            return;
        }
        if (touchDown) {
            injectTouchCancel();
        }
        float minDim = Math.max(320f, Math.min(physW, physH));
        float scale = Math.max(0.55f, Math.min(1.8f, Math.abs(delta) / 120.0f));
        float r0;
        float r1;
        if (delta > 0) {
            r0 = minDim * 0.08f;
            r1 = Math.min(minDim * 0.34f, r0 + minDim * 0.11f * scale);
        } else {
            r0 = Math.min(minDim * 0.34f, minDim * 0.18f + minDim * 0.07f * scale);
            r1 = minDim * 0.06f;
        }
        final float cosA = 0.819f;
        final float sinA = 0.574f;
        float maxW = Math.max(24f, physW - 24f);
        float maxH = Math.max(24f, physH - 24f);
        float centerX = Math.max(24f, Math.min(maxW, cx));
        float centerY = Math.max(24f, Math.min(maxH, cy));

        long downTime = SystemClock.uptimeMillis();
        sendPinchFrame(downTime, downTime, MotionEvent.ACTION_DOWN, 1,
                clampRange(centerX - r0 * cosA, 16f, physW - 16f),
                clampRange(centerY - r0 * sinA, 16f, physH - 16f),
                clampRange(centerX + r0 * cosA, 16f, physW - 16f),
                clampRange(centerY + r0 * sinA, 16f, physH - 16f),
                1.0f);
        sendPinchFrame(downTime, downTime + 4L,
                MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), 2,
                clampRange(centerX - r0 * cosA, 16f, physW - 16f),
                clampRange(centerY - r0 * sinA, 16f, physH - 16f),
                clampRange(centerX + r0 * cosA, 16f, physW - 16f),
                clampRange(centerY + r0 * sinA, 16f, physH - 16f),
                1.0f);

        final int steps = 6;
        for (int i = 1; i <= steps; i++) {
            SystemClock.sleep(8L);
            float t = i / (float) steps;
            float r = r0 + (r1 - r0) * t;
            long now = Math.max(downTime + 4L + i * 10L, SystemClock.uptimeMillis());
            sendPinchFrame(downTime, now, MotionEvent.ACTION_MOVE, 2,
                    clampRange(centerX - r * cosA, 16f, physW - 16f),
                    clampRange(centerY - r * sinA, 16f, physH - 16f),
                    clampRange(centerX + r * cosA, 16f, physW - 16f),
                    clampRange(centerY + r * sinA, 16f, physH - 16f),
                    1.0f);
        }
        long upTime = Math.max(downTime + 80L, SystemClock.uptimeMillis());
        sendPinchFrame(downTime, upTime,
                MotionEvent.ACTION_POINTER_UP | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), 2,
                clampRange(centerX - r1 * cosA, 16f, physW - 16f),
                clampRange(centerY - r1 * sinA, 16f, physH - 16f),
                clampRange(centerX + r1 * cosA, 16f, physW - 16f),
                clampRange(centerY + r1 * sinA, 16f, physH - 16f),
                0.0f);
        sendPinchFrame(downTime, upTime + 2L, MotionEvent.ACTION_UP, 1,
                clampRange(centerX - r1 * cosA, 16f, physW - 16f),
                clampRange(centerY - r1 * sinA, 16f, physH - 16f),
                clampRange(centerX + r1 * cosA, 16f, physW - 16f),
                clampRange(centerY + r1 * sinA, 16f, physH - 16f),
                0.0f);
    }

    private void sendPinchFrame(
            long downTime, long eventTime, int action, int count,
            float x0, float y0, float x1, float y1, float pressure) {
        MotionEvent.PointerCoords c0 = pinchCoords[0];
        c0.clear();
        c0.x = x0;
        c0.y = y0;
        c0.pressure = pressure;
        c0.size = 1.0f;
        if (count >= 2) {
            MotionEvent.PointerCoords c1 = pinchCoords[1];
            c1.clear();
            c1.x = x1;
            c1.y = y1;
            c1.pressure = pressure;
            c1.size = 1.0f;
        }
        MotionEvent ev = MotionEvent.obtain(
                downTime, eventTime, action, count, pinchProps, pinchCoords,
                0, 0, 1.0f, 1.0f, -1, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        injectEvent(ev);
    }

    private static float clampRange(float v, float lo, float hi) {
        if (hi < lo) {
            return lo;
        }
        return Math.max(lo, Math.min(hi, v));
    }

    private void performGlobal(int action) {
        if (action == 1) {
            injectKeyPress(KeyEvent.KEYCODE_BACK, 0);
        } else if (action == 2) {
            injectKeyPress(KeyEvent.KEYCODE_HOME, 0);
        } else if (action == 3) {
            injectKeyPress(KeyEvent.KEYCODE_APP_SWITCH, 0);
        } else if (action == 4) {
            invokeStatusBar("expandNotificationsPanel");
        } else if (action == 5) {
            invokeStatusBar("expandSettingsPanel");
        } else if (action == 6) {
            boolean curBlanked = ShellDisplayControl.isScreenBlanked();
            ShellDisplayControl.setScreenPowerMode(curBlanked);
        } else if (action == 7) {
            ShellDisplayControl.setScreenPowerMode(false);
        } else if (action == 8) {
            ShellDisplayControl.setScreenPowerMode(true);
        } else if (action == 9) {
            ShellDisplayControl.toggleRotationForDisplay(targetDisplayId);
        } else if (action == 10) {
            injectKeyPress(KeyEvent.KEYCODE_VOLUME_UP, 0);
        } else if (action == 11) {
            injectKeyPress(KeyEvent.KEYCODE_VOLUME_DOWN, 0);
        } else if (action == 12) {
            injectKeyPress(KeyEvent.KEYCODE_POWER, 0);
        }
    }

    private void performEdit(int op, int codepoint) {
        if (op == MoraAccessibilityService.EDIT_BACKSPACE) {
            injectKeyPress(KeyEvent.KEYCODE_DEL, 0);
        } else if (op == MoraAccessibilityService.EDIT_FORWARD_DELETE) {
            injectKeyPress(KeyEvent.KEYCODE_FORWARD_DEL, 0);
        } else if (op == MoraAccessibilityService.EDIT_ENTER) {
            injectKeyPress(KeyEvent.KEYCODE_ENTER, 0);
        } else if (op == MoraAccessibilityService.EDIT_PASTE) {
            injectKeyPress(KeyEvent.KEYCODE_PASTE, 0);
        } else if (op == MoraAccessibilityService.EDIT_COPY) {
            injectKeyPress(KeyEvent.KEYCODE_COPY, 0);
        } else if (op == MoraAccessibilityService.EDIT_CUT) {
            injectKeyPress(KeyEvent.KEYCODE_CUT, 0);
        } else if (op == MoraAccessibilityService.EDIT_SELECT_ALL) {
            injectKeyPress(KeyEvent.KEYCODE_A, KeyEvent.META_CTRL_ON | KeyEvent.META_CTRL_LEFT_ON);
        } else if (op == MoraAccessibilityService.EDIT_DPAD_UP) {
            injectKeyPress(KeyEvent.KEYCODE_DPAD_UP, 0);
        } else if (op == MoraAccessibilityService.EDIT_DPAD_DOWN) {
            injectKeyPress(KeyEvent.KEYCODE_DPAD_DOWN, 0);
        } else if (op == MoraAccessibilityService.EDIT_DPAD_LEFT) {
            injectKeyPress(KeyEvent.KEYCODE_DPAD_LEFT, 0);
        } else if (op == MoraAccessibilityService.EDIT_DPAD_RIGHT) {
            injectKeyPress(KeyEvent.KEYCODE_DPAD_RIGHT, 0);
        } else if (op == MoraAccessibilityService.EDIT_TAB) {
            injectKeyPress(KeyEvent.KEYCODE_TAB, 0);
        } else if (op == MoraAccessibilityService.EDIT_PAGE_UP) {
            injectKeyPress(KeyEvent.KEYCODE_PAGE_UP, 0);
        } else if (op == MoraAccessibilityService.EDIT_PAGE_DOWN) {
            injectKeyPress(KeyEvent.KEYCODE_PAGE_DOWN, 0);
        } else if (op == MoraAccessibilityService.EDIT_MOVE_END) {
            injectKeyPress(KeyEvent.KEYCODE_MOVE_END, 0);
        } else if (op == MoraAccessibilityService.EDIT_MOVE_HOME) {
            injectKeyPress(KeyEvent.KEYCODE_MOVE_HOME, 0);
        } else if (op == MoraAccessibilityService.EDIT_INSERT_CHAR) {
            if (codepoint <= 0 || !Character.isValidCodePoint(codepoint) || kcm == null) {
                return;
            }
            char[] chars = Character.toChars(codepoint);
            KeyEvent[] events = kcm.getEvents(chars);
            if (events != null) {
                for (KeyEvent ev : events) {
                    injectEvent(ev);
                }
            }
        }
    }

    public void injectKeyPress(int keyCode, int metaState) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(
                now, now, KeyEvent.ACTION_DOWN, keyCode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        injectEvent(down);
        KeyEvent up = new KeyEvent(
                now, now, KeyEvent.ACTION_UP, keyCode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        injectEvent(up);
    }

    private void invokeStatusBar(String method) {
        if (statusBarService == null) {
            return;
        }
        try {
            if ("expandSettingsPanel".equals(method)) {
                try {
                    statusBarService.getClass().getMethod("expandSettingsPanel", String.class)
                            .invoke(statusBarService, (Object) null);
                    return;
                } catch (NoSuchMethodException ignored) {
                }
            }
            statusBarService.getClass().getMethod(method).invoke(statusBarService);
        } catch (Throwable t) {
            Log.w(TAG, "statusBar." + method + " failed: " + t.getMessage());
        }
    }

    private void injectEvent(InputEvent ev) {
        try {
            setDisplayIdMethod.invoke(ev, targetDisplayId);
            injectMethod.invoke(inputManager, ev, INJECT_INPUT_EVENT_MODE_ASYNC);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof SecurityException) {
                long now = System.currentTimeMillis();
                if (now - lastPermWarnMs >= 3000) {
                    lastPermWarnMs = now;
                    Log.w(TAG, "缺少 INJECT_EVENTS 权限，请在手机开发者选项中开启「USB调试(安全设置)」或「关闭权限监控」");
                }
                return;
            }
            Log.w(TAG, "injectInputEvent error: " + (cause != null ? cause.getMessage() : e.getMessage()));
        } catch (Throwable t) {
            Log.w(TAG, "injectInputEvent failed: " + t.getMessage());
        }
    }

    private static float[] clamp(int x, int y, int physW, int physH) {
        float px = Math.max(0f, Math.min((float) Math.max(1, physW - 1), (float) x));
        float py = Math.max(0f, Math.min((float) Math.max(1, physH - 1), (float) y));
        return new float[] { px, py };
    }
}
