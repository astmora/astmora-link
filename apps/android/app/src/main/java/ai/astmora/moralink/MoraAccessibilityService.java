package ai.astmora.moralink;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Path;
import android.graphics.Rect;
import android.hardware.HardwareBuffer;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.SparseArray;
import android.view.Display;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Locale;
import java.util.TreeSet;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import java.util.regex.Pattern;
import org.json.JSONArray;
import org.json.JSONObject;

public class MoraAccessibilityService extends AccessibilityService {
    public static final int EDIT_INSERT_CHAR = 1;
    public static final int EDIT_BACKSPACE = 2;
    public static final int EDIT_FORWARD_DELETE = 3;
    public static final int EDIT_ENTER = 4;
    public static final int EDIT_PASTE = 5;
    public static final int EDIT_COPY = 6;
    public static final int EDIT_CUT = 7;
    public static final int EDIT_SELECT_ALL = 8;
    public static final int EDIT_DPAD_UP = 9;
    public static final int EDIT_DPAD_DOWN = 10;
    public static final int EDIT_DPAD_LEFT = 11;
    public static final int EDIT_DPAD_RIGHT = 12;
    public static final int EDIT_TAB = 13;
    public static final int EDIT_PAGE_UP = 14;
    public static final int EDIT_PAGE_DOWN = 15;
    public static final int EDIT_MOVE_END = 16;
    public static final int EDIT_MOVE_HOME = 17;

    private static volatile MoraAccessibilityService instance;
    private static volatile String latestForegroundPackage = "";
    private static final Object AGENT_UI_LOCK = new Object();
    private static int snapshotSeq = 0;
    private static String cachedSnapshotId = null;
    private static int cachedSnapshotDisplayId = Display.DEFAULT_DISPLAY;
    private static long cachedSnapshotAtMs = 0L;
    private static ArrayList<AccessibilityNodeInfo> cachedNodes = null;

    private static final Pattern PAY_CONFIRM = Pattern.compile(
            "^(?:确认支付|确认付款|立即支付|立即付款|马上支付|马上付款|同意支付|同意付款|确认并支付|确认并付款)(?:\\s*[¥￥].*)?$"
                    + "|^(?:pay now|confirm payment|confirm and pay)$",
            Pattern.CASE_INSENSITIVE);
    private static final Pattern BIOMETRIC_PROMPT = Pattern.compile(
            "请验证.{0,6}(?:指纹|面容|人脸)|请进行.{0,6}(?:指纹|面容|人脸)|触摸.{0,4}指纹|验证(?:指纹|面容|人脸)|fingerprint|face\\s*id|face\\s*unlock|biometric",
            Pattern.CASE_INSENSITIVE);

    interface ShellRpcInvoker {
        JSONObject invoke(JSONObject req);
    }

    private HandlerThread gestureThread;
    private Handler gestureHandler;

    // 仅由 gestureHandler 单线程访问的实时触控/滚轮状态机
    private int gestureGen = 0;
    private boolean touchActive = false;
    private boolean gestureInFlight = false;
    private boolean liftingTouch = false;
    private boolean pendingUp = false;
    private boolean pendingDown = false;
    private float pendingDownX = 0f;
    private float pendingDownY = 0f;
    private GestureDescription.StrokeDescription activeStroke = null;
    private float strokeX = 0f;
    private float strokeY = 0f;
    private float targetX = 0f;
    private float targetY = 0f;

    private boolean wheelActive = false;
    private float wheelStartX = 0f;
    private float wheelStartY = 0f;
    private int pendingWheelDy = 0;

    public static boolean isConnected() {
        return instance != null;
    }

    public static MoraAccessibilityService current() {
        return instance;
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        if (gestureThread == null) {
            gestureThread = new HandlerThread("moralink-gesture");
            gestureThread.start();
            gestureHandler = new Handler(gestureThread.getLooper());
        }
        instance = this;
        AgentControlServer.ensureStarted(this);
        if (HostRuntime.isStandbyDiscoverable(this)) {
            HostRuntime.ensureStandby(this);
            StandbyHostService.tryStart(this);
        }
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        if (event != null && event.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            CharSequence pkg = event.getPackageName();
            if (pkg != null && pkg.length() > 0) {
                String pkgStr = pkg.toString();
                if (isEventOnDefaultDisplay(event)) {
                    latestForegroundPackage = pkgStr;
                    if (!"ai.astmora.moralink".equals(pkgStr)
                            && !"com.android.systemui".equals(pkgStr)
                            && !"android".equals(pkgStr)) {
                        VirtualDisplayPipOverlay.onMainDisplayPackageForeground(pkgStr);
                    }
                }
            }
        }
    }

    private boolean isEventOnDefaultDisplay(AccessibilityEvent event) {
        if (event == null) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= 33) {
            int wid = event.getWindowId();
            if (wid >= 0) {
                try {
                    SparseArray<List<AccessibilityWindowInfo>> byDisplay = getWindowsOnAllDisplays();
                    if (byDisplay != null) {
                        List<AccessibilityWindowInfo> mainWins = byDisplay.get(Display.DEFAULT_DISPLAY);
                        if (mainWins != null) {
                            for (AccessibilityWindowInfo w : mainWins) {
                                if (w != null && w.getId() == wid) {
                                    return true;
                                }
                            }
                            return false;
                        }
                    }
                } catch (Throwable ignored) {
                }
            }
        }
        AccessibilityNodeInfo src = event.getSource();
        if (src != null) {
            try {
                AccessibilityWindowInfo w = src.getWindow();
                if (w != null && Build.VERSION.SDK_INT >= 30) {
                    return w.getDisplayId() == Display.DEFAULT_DISPLAY;
                }
            } catch (Throwable ignored) {
            } finally {
                try {
                    src.recycle();
                } catch (Throwable ignored) {
                }
            }
        }
        return true;
    }

    public static String currentForegroundPackage() {
        return latestForegroundPackage == null ? "" : latestForegroundPackage;
    }

    static void invalidateCachedSnapshot(int displayId) {
        synchronized (AGENT_UI_LOCK) {
            if (displayId <= 0 || cachedSnapshotDisplayId == displayId) {
                cachedSnapshotId = null;
                cachedSnapshotAtMs = 0L;
                cachedNodes = null;
            }
        }
    }

    @Override
    public void onInterrupt() {
        // v1 真机教训：系统中断回调绝不主动终止屏幕共享会话
    }

    @Override
    public boolean onUnbind(android.content.Intent intent) {
        VirtualDisplayPipOverlay.hideAll();
        AgentGestureOverlay.hideMainOverlay();
        instance = null;
        shutdownGestureThread();
        return super.onUnbind(intent);
    }

    @Override
    public void onDestroy() {
        VirtualDisplayPipOverlay.hideAll();
        AgentGestureOverlay.hideMainOverlay();
        instance = null;
        shutdownGestureThread();
        super.onDestroy();
    }

    private void shutdownGestureThread() {
        Handler h = gestureHandler;
        HandlerThread t = gestureThread;
        gestureHandler = null;
        gestureThread = null;
        if (h != null) {
            h.post(this::resetGestureStateLocked);
        }
        if (t != null) {
            t.quitSafely();
        }
    }

    public void performTap(int x, int y, int durationMs) {
        int clampedDur = Math.max(20, Math.min(durationMs, 1500));
        float[] pt = clampToPhysical(x, y);
        Path path = pointPath(pt[0], pt[1]);
        GestureDescription.StrokeDescription stroke =
                new GestureDescription.StrokeDescription(path, 0, clampedDur);
        dispatchGesture(new GestureDescription.Builder().addStroke(stroke).build(), null, null);
    }

    public void performSwipe(int x0, int y0, int x1, int y1, int durationMs) {
        int clampedDur = Math.max(40, Math.min(durationMs, 1500));
        float[] p0 = clampToPhysical(x0, y0);
        float[] p1 = clampToPhysical(x1, y1);
        Path path = linePath(p0[0], p0[1], p1[0], p1[1]);
        GestureDescription.StrokeDescription stroke =
                new GestureDescription.StrokeDescription(path, 0, clampedDur);
        dispatchGesture(new GestureDescription.Builder().addStroke(stroke).build(), null, null);
    }

    public void performTouchDown(int x, int y) {
        Handler h = gestureHandler;
        if (h == null) {
            return;
        }
        h.post(() -> {
            try {
                float[] pt = clampToPhysical(x, y);
                handleTouchDownOnThread(pt[0], pt[1]);
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performTouchMove(int x, int y) {
        Handler h = gestureHandler;
        if (h == null) {
            return;
        }
        h.post(() -> {
            try {
                float[] pt = clampToPhysical(x, y);
                handleTouchMoveOnThread(pt[0], pt[1]);
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performTouchUp(int x, int y) {
        Handler h = gestureHandler;
        if (h == null) {
            return;
        }
        h.post(() -> {
            try {
                float[] pt = clampToPhysical(x, y);
                handleTouchUpOnThread(pt[0], pt[1]);
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performTouchCancel() {
        Handler h = gestureHandler;
        if (h == null) {
            return;
        }
        h.post(() -> {
            try {
                handleTouchCancelOnThread();
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performWheel(int x, int y, int dy) {
        Handler h = gestureHandler;
        if (h == null || dy == 0) {
            return;
        }
        h.post(() -> {
            try {
                handleWheelOnThread(x, y, dy);
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performPinch(int x, int y, int delta) {
        Handler h = gestureHandler;
        if (h == null || delta == 0) {
            return;
        }
        h.post(() -> {
            try {
                if (touchActive || gestureInFlight) {
                    return;
                }
                int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
                int physW = Math.max(320, phys[0]);
                int physH = Math.max(480, phys[1]);
                float[] pt = clampToPhysical(x, y);
                float cx = Math.max(24f, Math.min(physW - 24f, pt[0]));
                float cy = Math.max(24f, Math.min(physH - 24f, pt[1]));
                float minDim = Math.min(physW, physH);
                float scale = Math.max(0.55f, Math.min(1.8f, Math.abs(delta) / 120.0f));
                float r0 = delta > 0
                        ? minDim * 0.08f
                        : Math.min(minDim * 0.34f, minDim * 0.18f + minDim * 0.07f * scale);
                float r1 = delta > 0
                        ? Math.min(minDim * 0.34f, r0 + minDim * 0.11f * scale)
                        : minDim * 0.06f;
                float dx0 = r0 * 0.819f;
                float dy0 = r0 * 0.574f;
                float dx1 = r1 * 0.819f;
                float dy1 = r1 * 0.574f;
                Path pA = linePath(
                        Math.max(16f, Math.min(physW - 16f, cx - dx0)),
                        Math.max(16f, Math.min(physH - 16f, cy - dy0)),
                        Math.max(16f, Math.min(physW - 16f, cx - dx1)),
                        Math.max(16f, Math.min(physH - 16f, cy - dy1)));
                Path pB = linePath(
                        Math.max(16f, Math.min(physW - 16f, cx + dx0)),
                        Math.max(16f, Math.min(physH - 16f, cy + dy0)),
                        Math.max(16f, Math.min(physW - 16f, cx + dx1)),
                        Math.max(16f, Math.min(physH - 16f, cy + dy1)));
                GestureDescription desc = new GestureDescription.Builder()
                        .addStroke(new GestureDescription.StrokeDescription(pA, 0, 110))
                        .addStroke(new GestureDescription.StrokeDescription(pB, 0, 110))
                        .build();
                dispatchGesture(desc, null, gestureHandler);
            } catch (Throwable ignored) {
                resetGestureStateLocked();
            }
        });
    }

    public void performGlobal(int action) {
        int sysAction;
        if (action == 1) {
            sysAction = GLOBAL_ACTION_BACK;
        } else if (action == 2) {
            sysAction = GLOBAL_ACTION_HOME;
        } else if (action == 3) {
            sysAction = GLOBAL_ACTION_RECENTS;
        } else if (action == 4) {
            sysAction = GLOBAL_ACTION_NOTIFICATIONS;
        } else if (action == 5) {
            sysAction = GLOBAL_ACTION_QUICK_SETTINGS;
        } else if (action == 12) {
            sysAction = GLOBAL_ACTION_LOCK_SCREEN;
        } else {
            return;
        }
        performGlobalAction(sysAction);
    }

    public void performEdit(int op, int codepoint, String fallbackPasteText) {
        AccessibilityNodeInfo node = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if (node == null) {
            return;
        }
        try {
            if (op == EDIT_COPY) {
                node.performAction(AccessibilityNodeInfo.ACTION_COPY);
                return;
            }
            if (op == EDIT_CUT) {
                node.performAction(AccessibilityNodeInfo.ACTION_CUT);
                return;
            }
            if (op == EDIT_SELECT_ALL) {
                CharSequence raw = node.isShowingHintText() ? "" : node.getText();
                int len = raw != null ? raw.length() : 0;
                Bundle sel = new Bundle();
                sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0);
                sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, len);
                node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel);
                return;
            }
            if (op == EDIT_PASTE) {
                if (node.performAction(AccessibilityNodeInfo.ACTION_PASTE)) {
                    return;
                }
                if (fallbackPasteText != null && !fallbackPasteText.isEmpty() && node.isEditable()) {
                    insertTextAtSelection(node, fallbackPasteText);
                }
                return;
            }
            if (op == EDIT_ENTER) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && !node.isMultiLine()) {
                    if (node.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId())) {
                        return;
                    }
                }
                if (node.isEditable()) {
                    if (node.isMultiLine()) {
                        insertTextAtSelection(node, "\n");
                    } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        node.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId());
                    }
                }
                return;
            }
            if (!node.isEditable()) {
                return;
            }
            if (op == EDIT_INSERT_CHAR) {
                if (codepoint <= 0 || !Character.isValidCodePoint(codepoint)) {
                    return;
                }
                insertTextAtSelection(node, new String(Character.toChars(codepoint)));
            } else if (op == EDIT_BACKSPACE) {
                deleteAtSelection(node, true);
            } else if (op == EDIT_FORWARD_DELETE) {
                deleteAtSelection(node, false);
            } else if (op == EDIT_DPAD_LEFT || op == EDIT_DPAD_RIGHT
                    || op == EDIT_MOVE_END || op == EDIT_MOVE_HOME) {
                String cur = getActualText(node);
                int[] range = getSelectionRange(node, cur.length());
                int pos;
                if (op == EDIT_DPAD_LEFT) {
                    pos = range[0] > 0 ? Character.offsetByCodePoints(cur, range[0], -1) : 0;
                } else if (op == EDIT_DPAD_RIGHT) {
                    pos = range[1] < cur.length() ? Character.offsetByCodePoints(cur, range[1], 1) : cur.length();
                } else if (op == EDIT_MOVE_HOME) {
                    pos = 0;
                } else {
                    pos = cur.length();
                }
                Bundle sel = new Bundle();
                sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, pos);
                sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, pos);
                node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel);
            }
        } catch (Throwable ignored) {
        } finally {
            try {
                node.recycle();
            } catch (Throwable ignored) {
            }
        }
    }

    private static void insertTextAtSelection(AccessibilityNodeInfo node, String textToInsert) {
        String cur = getActualText(node);
        int[] range = getSelectionRange(node, cur.length());
        int lo = range[0];
        int hi = range[1];
        String next = cur.substring(0, lo) + textToInsert + cur.substring(hi);
        applyNodeTextAndCursor(node, next, lo + textToInsert.length());
    }

    private static void deleteAtSelection(AccessibilityNodeInfo node, boolean backspace) {
        String cur = getActualText(node);
        if (cur.isEmpty()) {
            return;
        }
        int[] range = getSelectionRange(node, cur.length());
        int lo = range[0];
        int hi = range[1];
        int delLo = lo;
        int delHi = hi;
        if (delLo == delHi) {
            if (backspace) {
                if (delLo <= 0) {
                    return;
                }
                delLo = Character.offsetByCodePoints(cur, delLo, -1);
            } else {
                if (delHi >= cur.length()) {
                    return;
                }
                delHi = Character.offsetByCodePoints(cur, delHi, 1);
            }
        }
        String next = cur.substring(0, delLo) + cur.substring(delHi);
        applyNodeTextAndCursor(node, next, delLo);
    }

    private static String getActualText(AccessibilityNodeInfo node) {
        if (node.isShowingHintText()) {
            return "";
        }
        CharSequence cs = node.getText();
        return cs != null ? cs.toString() : "";
    }

    private static int[] getSelectionRange(AccessibilityNodeInfo node, int textLen) {
        if (node.isShowingHintText()) {
            return new int[] { textLen, textLen };
        }
        int s = node.getTextSelectionStart();
        int e = node.getTextSelectionEnd();
        if (s < 0 || e < 0 || s > textLen || e > textLen) {
            return new int[] { textLen, textLen };
        }
        return new int[] { Math.min(s, e), Math.max(s, e) };
    }

    private static void applyNodeTextAndCursor(AccessibilityNodeInfo node, String next, int cursorPos) {
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, next);
        if (node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
            int clampedPos = Math.max(0, Math.min(next.length(), cursorPos));
            Bundle sel = new Bundle();
            sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, clampedPos);
            sel.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, clampedPos);
            node.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel);
        }
    }

    private void handleTouchDownOnThread(float x, float y) {
        if (wheelActive) {
            wheelActive = false;
            pendingWheelDy = 0;
            gestureGen++;
            gestureInFlight = false;
            activeStroke = null;
        }
        if (touchActive && activeStroke != null) {
            // 若上次按下意外未收到抬起，先复位状态
            touchActive = false;
            pendingUp = false;
            liftingTouch = false;
            activeStroke = null;
            gestureInFlight = false;
        }
        if (liftingTouch && gestureInFlight) {
            // 上一笔快速松手即将完成，挂起本笔按下以防打断连击
            pendingDown = true;
            pendingDownX = x;
            pendingDownY = y;
            return;
        }
        startDownStroke(x, y);
    }

    private void startDownStroke(float x, float y) {
        pendingDown = false;
        touchActive = true;
        liftingTouch = false;
        pendingUp = false;
        targetX = x;
        targetY = y;
        strokeX = x;
        strokeY = y;

        GestureDescription.StrokeDescription stroke =
                new GestureDescription.StrokeDescription(pointPath(x, y), 0, 12, true);
        activeStroke = stroke;
        gestureInFlight = true;
        int myGen = ++gestureGen;
        dispatchOnGestureThread(stroke, myGen, false);
    }

    private void handleTouchMoveOnThread(float x, float y) {
        if (pendingDown) {
            pendingDownX = x;
            pendingDownY = y;
            return;
        }
        if (!touchActive) {
            return;
        }
        targetX = x;
        targetY = y;
        if (!gestureInFlight && activeStroke != null) {
            flushTouchStateOnThread();
        }
    }

    private void handleTouchUpOnThread(float x, float y) {
        if (pendingDown && !touchActive) {
            // 按下尚在排队即松开，保证发出一次完整轻触
            pendingUp = true;
            targetX = x;
            targetY = y;
            return;
        }
        if (!touchActive) {
            return;
        }
        targetX = x;
        targetY = y;
        pendingUp = true;
        if (!gestureInFlight && activeStroke != null) {
            flushTouchStateOnThread();
        }
    }

    private void handleTouchCancelOnThread() {
        pendingDown = false;
        pendingWheelDy = 0;
        if (touchActive && !gestureInFlight && activeStroke != null) {
            pendingUp = true;
            targetX = strokeX;
            targetY = strokeY;
            flushTouchStateOnThread();
            return;
        }
        if (touchActive) {
            pendingUp = true;
        }
    }

    private void flushTouchStateOnThread() {
        if (gestureInFlight || activeStroke == null) {
            return;
        }
        boolean moved = Math.abs(targetX - strokeX) >= 0.5f || Math.abs(targetY - strokeY) >= 0.5f;
        if (pendingUp || !touchActive) {
            Path p = moved ? linePath(strokeX, strokeY, targetX, targetY) : pointPath(strokeX, strokeY);
            long dur = moved ? 16L : 10L;
            GestureDescription.StrokeDescription fin =
                    activeStroke.continueStroke(p, 0, dur, false);
            strokeX = targetX;
            strokeY = targetY;
            touchActive = false;
            pendingUp = false;
            liftingTouch = true;
            activeStroke = null;
            gestureInFlight = true;
            int myGen = ++gestureGen;
            dispatchOnGestureThread(fin, myGen, false);
            return;
        }
        if (moved) {
            GestureDescription.StrokeDescription next = activeStroke.continueStroke(
                    linePath(strokeX, strokeY, targetX, targetY), 0, 16, true);
            strokeX = targetX;
            strokeY = targetY;
            activeStroke = next;
            gestureInFlight = true;
            int myGen = ++gestureGen;
            dispatchOnGestureThread(next, myGen, false);
        }
    }

    private void handleWheelOnThread(int rawX, int rawY, int dy) {
        if (touchActive || (gestureInFlight && !wheelActive)) {
            return;
        }
        float[] pt = clampToPhysical(rawX, rawY);
        float x = pt[0];
        float y = pt[1];
        if (wheelActive || gestureInFlight) {
            wheelStartX = x;
            wheelStartY = y;
            pendingWheelDy = Math.max(-2400, Math.min(2400, pendingWheelDy + dy));
            return;
        }
        int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
        int maxH = Math.max(480, phys[1]);
        float margin = Math.min(80f, maxH * 0.1f);
        float startY = Math.max(margin, Math.min(maxH - margin, y));
        float endY = Math.max(margin * 0.5f, Math.min(maxH - margin * 0.5f, startY + dy));
        if (Math.abs(endY - startY) < 4f) {
            return;
        }
        wheelActive = true;
        wheelStartX = x;
        wheelStartY = startY;
        pendingWheelDy = 0;

        GestureDescription.StrokeDescription stroke = new GestureDescription.StrokeDescription(
                linePath(x, startY, x, endY), 0, 85, false);
        activeStroke = null;
        gestureInFlight = true;
        int myGen = ++gestureGen;
        dispatchOnGestureThread(stroke, myGen, true);
    }

    private void dispatchOnGestureThread(
            GestureDescription.StrokeDescription stroke, int expectedGen, boolean isWheel) {
        GestureDescription desc = new GestureDescription.Builder().addStroke(stroke).build();
        boolean accepted = dispatchGesture(desc, new GestureResultCallback() {
            @Override
            public void onCompleted(GestureDescription gestureDescription) {
                try {
                    if (expectedGen != gestureGen) {
                        return;
                    }
                    gestureInFlight = false;
                    liftingTouch = false;
                    if (isWheel) {
                        wheelActive = false;
                        if (pendingWheelDy != 0) {
                            int rem = pendingWheelDy;
                            pendingWheelDy = 0;
                            handleWheelOnThread(Math.round(wheelStartX), Math.round(wheelStartY), rem);
                        }
                        return;
                    }
                    if (pendingDown) {
                        boolean tapUp = pendingUp;
                        float dx = pendingDownX;
                        float dy = pendingDownY;
                        float ux = targetX;
                        float uy = targetY;
                        startDownStroke(dx, dy);
                        if (tapUp) {
                            pendingUp = true;
                            targetX = ux;
                            targetY = uy;
                        }
                        return;
                    }
                    flushTouchStateOnThread();
                } catch (Throwable ignored) {
                    resetGestureStateLocked();
                }
            }

            @Override
            public void onCancelled(GestureDescription gestureDescription) {
                if (expectedGen != gestureGen) {
                    return;
                }
                resetGestureStateLocked();
            }
        }, gestureHandler);
        if (!accepted) {
            resetGestureStateLocked();
        }
    }

    private void resetGestureStateLocked() {
        touchActive = false;
        gestureInFlight = false;
        liftingTouch = false;
        pendingUp = false;
        pendingDown = false;
        wheelActive = false;
        pendingWheelDy = 0;
        activeStroke = null;
    }

    private float[] clampToPhysical(int x, int y) {
        int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
        int maxW = Math.max(1, phys[0] - 1);
        int maxH = Math.max(1, phys[1] - 1);
        float px = Math.max(0f, Math.min((float) maxW, (float) x));
        float py = Math.max(0f, Math.min((float) maxH, (float) y));
        return new float[] { px, py };
    }

    private static Path pointPath(float x, float y) {
        Path p = new Path();
        p.moveTo(x, y);
        p.lineTo(x, y);
        return p;
    }

    private static Path linePath(float x0, float y0, float x1, float y1) {
        Path p = new Path();
        p.moveTo(x0, y0);
        p.lineTo(x1, y1);
        return p;
    }

    // ====================== Agent 语义树感知与动作执行 ======================

    static Bitmap takeScreenshotBitmapSync(int displayId, long timeoutMs) {
        MoraAccessibilityService svc = instance;
        if (svc == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return null;
        }
        CountDownLatch latch = new CountDownLatch(1);
        AtomicReference<Bitmap> holder = new AtomicReference<>(null);
        try {
            svc.takeScreenshot(
                    displayId >= 0 ? displayId : Display.DEFAULT_DISPLAY,
                    svc.getMainExecutor(),
                    new TakeScreenshotCallback() {
                        @Override
                        public void onSuccess(ScreenshotResult screenshot) {
                            try (HardwareBuffer hb = screenshot.getHardwareBuffer()) {
                                Bitmap hw = Bitmap.wrapHardwareBuffer(hb, screenshot.getColorSpace());
                                if (hw != null) {
                                    holder.set(hw.copy(Bitmap.Config.ARGB_8888, false));
                                    hw.recycle();
                                }
                            } catch (Throwable ignored) {
                            } finally {
                                latch.countDown();
                            }
                        }

                        @Override
                        public void onFailure(int errorCode) {
                            latch.countDown();
                        }
                    });
            latch.await(Math.max(500L, timeoutMs), TimeUnit.MILLISECONDS);
        } catch (Throwable ignored) {
        }
        return holder.get();
    }

    static JSONObject snapshotDisplaySync(int displayId, int limit) throws Exception {
        MoraAccessibilityService svc = instance;
        if (svc == null) {
            return agentErr("accessibility_disabled");
        }
        synchronized (AGENT_UI_LOCK) {
            int safeDisplay = Math.max(Display.DEFAULT_DISPLAY, displayId);
            int safeLimit = Math.max(10, Math.min(300, limit));
            AccessibilityNodeInfo root = null;
            for (int attempt = 0; attempt < 6; attempt++) {
                root = svc.resolveRootForDisplay(safeDisplay);
                if (usableRoot(root)) {
                    break;
                }
                try {
                    Thread.sleep(90L);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                    break;
                }
            }
            return svc.collectTreeForDisplay(root, safeDisplay, safeLimit);
        }
    }

    static JSONObject performAgentActionSync(
            JSONObject args, boolean shellPrivileged, ShellRpcInvoker shellInvoker) throws Exception {
        MoraAccessibilityService svc = instance;
        if (svc == null) {
            return agentErr("accessibility_disabled");
        }
        synchronized (AGENT_UI_LOCK) {
            return svc.executeSingleAgentAction(args, shellPrivileged, shellInvoker);
        }
    }

    static JSONObject performAgentStepsSync(
            JSONObject args, boolean shellPrivileged, ShellRpcInvoker shellInvoker) throws Exception {
        MoraAccessibilityService svc = instance;
        if (svc == null) {
            return agentErr("accessibility_disabled");
        }
        JSONArray steps = args == null ? null : args.optJSONArray("steps");
        if (steps == null || steps.length() == 0 || steps.length() > 10) {
            return agentErr("ui_steps_invalid: steps 需为 1..10 步的 JSON 数组");
        }
        int defaultDisplay = args.optInt("displayId", Display.DEFAULT_DISPLAY);
        synchronized (AGENT_UI_LOCK) {
            JSONArray results = new JSONArray();
            String stopped = "completed";
            for (int i = 0; i < steps.length(); i++) {
                JSONObject step = steps.optJSONObject(i);
                if (step == null) {
                    stopped = "ui_steps_invalid";
                    break;
                }
                JSONObject copy = new JSONObject(step.toString());
                if (!copy.has("displayId") && defaultDisplay > 0) {
                    copy.put("displayId", defaultDisplay);
                }
                JSONObject res = svc.executeSingleAgentAction(copy, shellPrivileged, shellInvoker);
                JSONObject rec = new JSONObject();
                rec.put("index", i);
                rec.put("ok", res.optBoolean("ok", false));
                rec.put("operation", copy.optString("operation", copy.optString("action", "")));
                if (res.has("effect")) rec.put("effect", res.optString("effect"));
                if (res.has("error")) rec.put("error", res.optString("error"));
                results.put(rec);
                if (!res.optBoolean("ok", false)) {
                    stopped = res.optString("error", "ui_action_failed");
                    break;
                }
            }
            JSONObject out = new JSONObject();
            out.put("ok", "completed".equals(stopped));
            out.put("executed", results.length());
            out.put("stopped", stopped);
            out.put("steps", results);
            out.put("displayId", defaultDisplay);
            AccessibilityNodeInfo finalRoot = svc.resolveRootForDisplay(defaultDisplay);
            if (usableRoot(finalRoot)) {
                JSONObject snap = svc.collectTreeForDisplay(finalRoot, defaultDisplay, 120);
                out.put("snapshotId", snap.optString("snapshotId", ""));
                out.put("foregroundPackage", snap.optString("foregroundPackage", ""));
                out.put("nodeCount", snap.optInt("nodeCount", 0));
                out.put("targets", snap.optJSONArray("targets"));
            }
            return out;
        }
    }

    private JSONObject executeSingleAgentAction(
            JSONObject args, boolean shellPrivileged, ShellRpcInvoker shellInvoker) throws Exception {
        if (args == null) {
            return agentErr("ui_action_invalid");
        }
        int displayId = Math.max(Display.DEFAULT_DISPLAY, args.optInt("displayId", Display.DEFAULT_DISPLAY));
        String opRaw = args.optString("operation", args.optString("action", "")).trim();
        if (opRaw.isEmpty()) {
            return agentErr("ui_action_invalid: 缺少 operation");
        }
        String op = opRaw.toLowerCase(Locale.ROOT);
        String target = args.optString("target", "").trim();
        String text = args.optString("text", "");
        boolean confirmSensitive = args.optBoolean("confirmSensitive", false);

        AccessibilityNodeInfo beforeRoot = resolveRootForDisplay(displayId);
        String beforeSig = treeSignature(beforeRoot);
        int[] dims = resolveDisplaySizeForVisual(displayId, beforeRoot);
        int dispW = dims[0];
        int dispH = dims[1];

        // 全局系统按键 / 导航键
        if (isGlobalOrKeyOp(op)) {
            AgentGestureOverlay.showKey(displayId, formatKeyLabel(op));
            if (shellPrivileged && shellInvoker != null) {
                JSONObject shellArgs = new JSONObject();
                shellArgs.put("operation", op);
                shellArgs.put("displayId", displayId);
                JSONObject shellRes = shellInvoker.invoke(
                        new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                if (shellRes != null && shellRes.optBoolean("ok", false)) {
                    return finishActionAndObserve(displayId, op, target, beforeSig, "shell_input_manager");
                }
            }
            boolean ok = performAccessibilityGlobalKey(op);
            if (!ok) {
                return agentErr("ui_action_failed: 无法执行按键 " + op);
            }
            return finishActionAndObserve(displayId, op, target, beforeSig, "accessibility_global");
        }

        // 坐标点击 / 长按
        if (("tap".equals(op) || "long_press".equals(op) || "longtap".equals(op))
                && args.has("x") && args.has("y")) {
            int x = args.optInt("x", -1);
            int y = args.optInt("y", -1);
            if (x < 0 || y < 0) {
                return agentErr("ui_action_invalid: 非法坐标");
            }
            boolean longPress = "long_press".equals(op) || "longtap".equals(op) || args.optBoolean("longPress", false);
            if (!confirmSensitive && containsSensitivePrompt(beforeRoot)) {
                return sensitiveBlocked("检测到密码/生物识别界面，请用户接管确认");
            }
            AgentGestureOverlay.showTap(
                    displayId, x, y, null, dispW, dispH,
                    longPress ? "长按" : "点击", longPress);
            if (shellPrivileged && shellInvoker != null) {
                JSONObject shellArgs = new JSONObject();
                shellArgs.put("operation", longPress ? "long_press" : "tap");
                shellArgs.put("x", x);
                shellArgs.put("y", y);
                shellArgs.put("displayId", displayId);
                JSONObject shellRes = shellInvoker.invoke(
                        new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                if (shellRes != null && shellRes.optBoolean("ok", false)) {
                    return finishActionAndObserve(displayId, op, target, beforeSig, "shell_input_manager");
                }
            }
            if (displayId > Display.DEFAULT_DISPLAY) {
                return agentErr("virtual_display_input_requires_shell");
            }
            performTap(x, y, longPress ? 550 : 60);
            return finishActionAndObserve(displayId, op, target, beforeSig, "accessibility_gesture");
        }

        // 滑动 / 方向滚动
        if ("swipe".equals(op) || "scroll".equals(op)) {
            if ("swipe".equals(op)) {
                int sx1 = args.optInt("x1", -1);
                int sy1 = args.optInt("y1", -1);
                int sx2 = args.optInt("x2", -1);
                int sy2 = args.optInt("y2", -1);
                int sdur = args.optInt("durationMs", 280);
                if (sx1 >= 0 && sy1 >= 0 && sx2 >= 0 && sy2 >= 0) {
                    AgentGestureOverlay.showSwipe(displayId, sx1, sy1, sx2, sy2, sdur, dispW, dispH, "滑动");
                }
            } else {
                String dir = args.optString("direction", "down").trim().toLowerCase(Locale.ROOT);
                if ("up".equals(dir)) {
                    AgentGestureOverlay.showSwipe(displayId, dispW / 2, (int) (dispH * 0.28f), dispW / 2, (int) (dispH * 0.74f), 300, dispW, dispH, "向上滚动");
                } else if ("left".equals(dir)) {
                    AgentGestureOverlay.showSwipe(displayId, (int) (dispW * 0.80f), dispH / 2, (int) (dispW * 0.20f), dispH / 2, 260, dispW, dispH, "向左滑动");
                } else if ("right".equals(dir)) {
                    AgentGestureOverlay.showSwipe(displayId, (int) (dispW * 0.20f), dispH / 2, (int) (dispW * 0.80f), dispH / 2, 260, dispW, dispH, "向右滑动");
                } else {
                    AgentGestureOverlay.showSwipe(displayId, dispW / 2, (int) (dispH * 0.74f), dispW / 2, (int) (dispH * 0.28f), 300, dispW, dispH, "向下滚动");
                }
            }
            if (shellPrivileged && shellInvoker != null) {
                JSONObject shellArgs = new JSONObject(args.toString());
                shellArgs.put("operation", op);
                shellArgs.put("displayId", displayId);
                JSONObject shellRes = shellInvoker.invoke(
                        new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                if (shellRes != null && shellRes.optBoolean("ok", false)) {
                    return finishActionAndObserve(displayId, op, target, beforeSig, "shell_input_manager");
                }
            }
            if ("swipe".equals(op)) {
                int x1 = args.optInt("x1", -1);
                int y1 = args.optInt("y1", -1);
                int x2 = args.optInt("x2", -1);
                int y2 = args.optInt("y2", -1);
                int dur = args.optInt("durationMs", 280);
                if (x1 < 0 || y1 < 0 || x2 < 0 || y2 < 0) {
                    return agentErr("ui_action_invalid: swipe 缺少坐标");
                }
                performSwipe(x1, y1, x2, y2, dur);
            } else {
                int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
                int pw = Math.max(320, phys[0]);
                int ph = Math.max(480, phys[1]);
                String dir = args.optString("direction", "down").trim().toLowerCase(Locale.ROOT);
                if ("up".equals(dir)) {
                    performSwipe(pw / 2, (int) (ph * 0.28f), pw / 2, (int) (ph * 0.74f), 300);
                } else if ("left".equals(dir)) {
                    performSwipe((int) (pw * 0.80f), ph / 2, (int) (pw * 0.20f), ph / 2, 260);
                } else if ("right".equals(dir)) {
                    performSwipe((int) (pw * 0.20f), ph / 2, (int) (pw * 0.80f), ph / 2, 260);
                } else {
                    performSwipe(pw / 2, (int) (ph * 0.74f), pw / 2, (int) (ph * 0.28f), 300);
                }
            }
            return finishActionAndObserve(displayId, op, target, beforeSig, "accessibility_gesture");
        }

        // 输入文本（type / setText / clearText）
        if ("type".equals(op) || "settext".equals(op) || "cleartext".equals(op)) {
            String value = "cleartext".equals(op) ? "" : text;
            boolean clear = args.optBoolean("clear", "settext".equals(op) || "cleartext".equals(op));
            boolean submit = args.optBoolean("submit", false);
            String typeLabel = value.isEmpty() ? "清空输入"
                    : ("输入「" + (value.length() > 10 ? value.substring(0, 10) + "…" : value) + "」");
            AccessibilityNodeInfo node = null;
            if (!target.isEmpty()) {
                node = resolveNodeTarget(target, displayId);
            }
            if (node == null) {
                node = findEditableNode(beforeRoot);
            }
            if (node != null) {
                if (!confirmSensitive && passwordField(node)) {
                    return sensitiveBlocked("目标为密码输入框，需用户接管输入");
                }
                Rect editBox = new Rect();
                node.getBoundsInScreen(editBox);
                AgentGestureOverlay.showType(displayId, editBox.isEmpty() ? null : editBox, dispW, dispH, typeLabel);
                boolean filled = fillEditableNode(node, value, clear);
                if (filled) {
                    if (submit) {
                        boolean submitted = false;
                        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                            submitted = node.performAction(
                                    AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.getId());
                        }
                        if (!submitted && shellPrivileged && shellInvoker != null) {
                            shellInvoker.invoke(new JSONObject()
                                    .put("cmd", "shell.input")
                                    .put("arguments", new JSONObject()
                                            .put("operation", "enter")
                                            .put("displayId", displayId)));
                        }
                    }
                    return finishActionAndObserve(displayId, op, target, beforeSig, "accessibility_node");
                }
            }
            // 兜底：无障碍树未暴露 EditText 时，借 ShellHostMain 写剪贴板并定向注入粘贴/回车
            if (shellPrivileged && shellInvoker != null) {
                AgentGestureOverlay.showType(displayId, null, dispW, dispH, typeLabel);
                JSONObject shellArgs = new JSONObject();
                shellArgs.put("operation", "type");
                shellArgs.put("text", value);
                shellArgs.put("clear", clear);
                shellArgs.put("submit", submit);
                shellArgs.put("displayId", displayId);
                JSONObject shellRes = shellInvoker.invoke(
                        new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                if (shellRes != null && shellRes.optBoolean("ok", false)) {
                    return finishActionAndObserve(displayId, op, target, beforeSig, "shell_clipboard_paste");
                }
            }
            return agentErr("ui_node_missing: 未找到可输入控件");
        }

        // 语义点击 / 长按 / 节点滚动（click / tap / tapText / longTap / scrollForward / scrollBackward）
        AccessibilityNodeInfo node = null;
        if (!target.isEmpty()) {
            node = resolveNodeTarget(target, displayId);
        }
        if (node == null && !text.trim().isEmpty()) {
            TextMatch hit = resolveNodeByText(beforeRoot, text.trim());
            if (hit.error != null) {
                return agentErr(hit.error);
            }
            node = hit.node;
        }
        if (node == null) {
            return agentErr("ui_node_missing: 未找到目标控件（请先执行 snapshot/screen 刷新）");
        }
        String label = controlLabel(node);
        if (!confirmSensitive) {
            if (containsSensitivePrompt(beforeRoot)) {
                return sensitiveBlocked("当前界面包含密码或生物识别验证，请用户人工接管");
            }
            if (!label.isEmpty() && label.length() <= 24 && PAY_CONFIRM.matcher(label).matches()) {
                return sensitiveBlocked("拦截高风险支付确认按钮: " + label);
            }
        }

        Rect nodeBounds = new Rect();
        node.getBoundsInScreen(nodeBounds);
        boolean ok;
        String method = "accessibility_node";
        if ("scrollforward".equals(op)) {
            if (!nodeBounds.isEmpty()) {
                AgentGestureOverlay.showSwipe(displayId,
                        nodeBounds.centerX(), (int) (nodeBounds.top + nodeBounds.height() * 0.72f),
                        nodeBounds.centerX(), (int) (nodeBounds.top + nodeBounds.height() * 0.28f),
                        300, dispW, dispH, "向下滚动");
            }
            ok = node.performAction(AccessibilityNodeInfo.ACTION_SCROLL_FORWARD);
        } else if ("scrollbackward".equals(op)) {
            if (!nodeBounds.isEmpty()) {
                AgentGestureOverlay.showSwipe(displayId,
                        nodeBounds.centerX(), (int) (nodeBounds.top + nodeBounds.height() * 0.28f),
                        nodeBounds.centerX(), (int) (nodeBounds.top + nodeBounds.height() * 0.72f),
                        300, dispW, dispH, "向上滚动");
            }
            ok = node.performAction(AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD);
        } else {
            boolean longPress = "longtap".equals(op) || "long_press".equals(op) || args.optBoolean("longPress", false);
            if (!nodeBounds.isEmpty()) {
                String shortLbl = !label.isEmpty()
                        ? (label.length() > 10 ? label.substring(0, 10) + "…" : label)
                        : (!text.trim().isEmpty() ? text.trim() : "");
                String visualLbl = (longPress ? "长按" : "点击") + (shortLbl.isEmpty() ? "" : (" " + shortLbl));
                AgentGestureOverlay.showTap(
                        displayId, nodeBounds.centerX(), nodeBounds.centerY(),
                        nodeBounds, dispW, dispH, visualLbl, longPress);
            }
            ok = node.performAction(longPress
                    ? AccessibilityNodeInfo.ACTION_LONG_CLICK
                    : AccessibilityNodeInfo.ACTION_CLICK);
            // ColorOS / custom views (e.g. Settings search bar, Douyin) sometimes return true from
            // ACTION_CLICK while swallowing the click without updating focus/UI. If no tree change
            // occurs within 120ms and Shell InputManager is ready, fall back to a real touch tap.
            if (ok && !longPress && !nodeBounds.isEmpty() && !node.isCheckable()
                    && shellPrivileged && shellInvoker != null) {
                try {
                    Thread.sleep(120L);
                } catch (InterruptedException ignored) {
                    Thread.currentThread().interrupt();
                }
                AccessibilityNodeInfo probeRoot = resolveRootForDisplay(displayId);
                String probeSig = treeSignature(probeRoot);
                if (probeSig.equals(beforeSig) && !beforeSig.isEmpty()) {
                    JSONObject shellArgs = new JSONObject();
                    shellArgs.put("operation", "tap");
                    shellArgs.put("x", nodeBounds.centerX());
                    shellArgs.put("y", nodeBounds.centerY());
                    shellArgs.put("displayId", displayId);
                    JSONObject sr = shellInvoker.invoke(
                            new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                    if (sr != null && sr.optBoolean("ok", false)) {
                        method = "shell_input_fallback";
                    }
                }
            }
            if (!ok) {
                if (!nodeBounds.isEmpty()) {
                    if (shellPrivileged && shellInvoker != null) {
                        JSONObject shellArgs = new JSONObject();
                        shellArgs.put("operation", longPress ? "long_press" : "tap");
                        shellArgs.put("x", nodeBounds.centerX());
                        shellArgs.put("y", nodeBounds.centerY());
                        shellArgs.put("displayId", displayId);
                        JSONObject sr = shellInvoker.invoke(
                                new JSONObject().put("cmd", "shell.input").put("arguments", shellArgs));
                        if (sr != null && sr.optBoolean("ok", false)) {
                            ok = true;
                            method = "shell_input_manager";
                        }
                    } else if (displayId == Display.DEFAULT_DISPLAY) {
                        performTap(nodeBounds.centerX(), nodeBounds.centerY(), longPress ? 550 : 60);
                        ok = true;
                        method = "accessibility_gesture";
                    }
                }
            }
        }
        if (!ok) {
            return agentErr("ui_action_failed");
        }
        return finishActionAndObserve(displayId, op, target, beforeSig, method);
    }

    private int[] resolveDisplaySizeForVisual(int displayId, AccessibilityNodeInfo root) {
        if (displayId > Display.DEFAULT_DISPLAY) {
            int[] pipDims = VirtualDisplayPipOverlay.getVirtualDisplayDimensions(displayId);
            if (pipDims != null && pipDims[0] > 0 && pipDims[1] > 0) {
                return pipDims;
            }
            if (root != null) {
                Rect r = new Rect();
                root.getBoundsInScreen(r);
                if (r.width() >= 200 && r.height() >= 200) {
                    return new int[] { r.width(), r.height() };
                }
            }
            return new int[] { 1088, 2400 };
        }
        int[] phys = HostRuntime.queryPhysicalSizeAndDpi(this);
        return new int[] { Math.max(320, phys[0]), Math.max(480, phys[1]) };
    }

    private static String formatKeyLabel(String op) {
        if ("back".equals(op)) return "‹ 返回";
        if ("home".equals(op)) return "⌂ 主页";
        if ("recents".equals(op)) return "▢ 多任务";
        if ("enter".equals(op)) return "↵ 回车";
        if ("notifications".equals(op)) return "▾ 通知栏";
        if ("quick_settings".equals(op)) return "▾ 快捷设置";
        if ("volume_up".equals(op)) return "🔊 音量+";
        if ("volume_down".equals(op)) return "🔉 音量-";
        return "按键 " + op;
    }

    private JSONObject finishActionAndObserve(
            int displayId, String op, String target, String beforeSig, String method) throws Exception {
        String effect = "settled";
        AccessibilityNodeInfo afterRoot = null;
        final long[] pollDelaysMs = { 50L, 70L, 90L, 110L };
        for (int poll = 0; poll < pollDelaysMs.length; poll++) {
            try {
                Thread.sleep(pollDelaysMs[poll]);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
                break;
            }
            afterRoot = resolveRootForDisplay(displayId);
            String sig = treeSignature(afterRoot);
            if (!sig.equals(beforeSig) && !sig.isEmpty()) {
                effect = "changed";
                break;
            }
            if (poll == pollDelaysMs.length - 1) {
                effect = sig.isEmpty() ? "tree_blind" : "no_effect";
            }
        }
        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("operation", op);
        if (target != null && !target.isEmpty()) {
            out.put("target", target);
        }
        out.put("displayId", displayId);
        out.put("method", method);
        out.put("effect", effect);
        if (usableRoot(afterRoot)) {
            JSONObject snap = collectTreeForDisplay(afterRoot, displayId, 120);
            out.put("snapshotId", snap.optString("snapshotId", ""));
            out.put("foregroundPackage", snap.optString("foregroundPackage", ""));
            out.put("nodeCount", snap.optInt("nodeCount", 0));
            out.put("targetCount", snap.optInt("targetCount", 0));
        } else {
            out.put("foregroundPackage",
                    displayId == Display.DEFAULT_DISPLAY ? currentForegroundPackage() : "");
        }
        return out;
    }

    private AccessibilityNodeInfo resolveRootForDisplay(int displayId) {
        if (displayId > Display.DEFAULT_DISPLAY) {
            List<AccessibilityWindowInfo> windows;
            if (Build.VERSION.SDK_INT >= 33) {
                SparseArray<List<AccessibilityWindowInfo>> byDisplay = getWindowsOnAllDisplays();
                windows = byDisplay == null ? Collections.emptyList() : byDisplay.get(displayId);
            } else {
                windows = getWindows();
            }
            if (windows == null) {
                return null;
            }
            AccessibilityNodeInfo best = null;
            long bestScore = Long.MIN_VALUE;
            for (AccessibilityWindowInfo w : windows) {
                if (w == null) continue;
                if (Build.VERSION.SDK_INT >= 30 && w.getDisplayId() != displayId) continue;
                if (w.getType() == AccessibilityWindowInfo.TYPE_INPUT_METHOD) continue;
                AccessibilityNodeInfo r = w.getRoot();
                if (r == null) continue;
                Rect wb = new Rect();
                r.getBoundsInScreen(wb);
                long area = Math.max(0L, (long) wb.width() * (long) wb.height());
                // 过滤极窄透明手势条（如 2x2400 边缘占位窗口），优先选择主应用大窗口
                long score = area;
                if (w.getType() == AccessibilityWindowInfo.TYPE_APPLICATION) score += 500_000L;
                if (w.isFocused()) score += 100_000L;
                if (w.isActive()) score += 50_000L;
                if (usableRoot(r) && wb.width() >= 100 && wb.height() >= 100) score += 1_000_000L;
                score += Math.min(safeChildCount(r), 50) * 1000L;
                if (score > bestScore) {
                    bestScore = score;
                    best = r;
                }
            }
            return best;
        }

        AccessibilityNodeInfo active = getRootInActiveWindow();
        if (usableRoot(active)) {
            return active;
        }
        AccessibilityNodeInfo selected = active;
        int bestScore = usableRoot(selected) ? 1 : 0;
        List<AccessibilityWindowInfo> windows = allWindows();
        for (AccessibilityWindowInfo w : windows) {
            if (w == null) continue;
            if (Build.VERSION.SDK_INT >= 30 && w.getDisplayId() != Display.DEFAULT_DISPLAY) continue;
            AccessibilityNodeInfo c = w.getRoot();
            if (!usableRoot(c)) continue;
            int score = 1 + (w.isFocused() ? 3 : 0) + (w.isActive() ? 2 : 0)
                    + (w.getType() == AccessibilityWindowInfo.TYPE_APPLICATION ? 2 : 0);
            if (score > bestScore) {
                bestScore = score;
                selected = c;
            }
        }
        return selected;
    }

    private List<AccessibilityWindowInfo> allWindows() {
        List<AccessibilityWindowInfo> out = new ArrayList<>();
        if (Build.VERSION.SDK_INT >= 33) {
            SparseArray<List<AccessibilityWindowInfo>> byDisplay = getWindowsOnAllDisplays();
            if (byDisplay != null) {
                for (int i = 0; i < byDisplay.size(); i++) {
                    List<AccessibilityWindowInfo> list = byDisplay.valueAt(i);
                    if (list != null) out.addAll(list);
                }
            }
        } else {
            List<AccessibilityWindowInfo> list = getWindows();
            if (list != null) out.addAll(list);
        }
        return out;
    }

    private JSONObject collectTreeForDisplay(AccessibilityNodeInfo root, int displayId, int limit) throws Exception {
        snapshotSeq++;
        String snapId = "ui-" + snapshotSeq;
        ArrayList<AccessibilityNodeInfo> nodes = new ArrayList<>();
        JSONArray nodesArr = new JSONArray();
        JSONArray targetsArr = new JSONArray();

        String pkg = "";
        if (root != null) {
            CharSequence p = root.getPackageName();
            pkg = p == null ? "" : p.toString();
            ArrayDeque<AccessibilityNodeInfo> q = new ArrayDeque<>();
            q.add(root);
            // Traverse deeper than `limit` and skip pure empty layout wrappers, with a strict
            // wall-clock budget so heavy apps (e.g. Douyin) never stall Binder IPCs or time out.
            int maxVisit = Math.min(360, Math.max(limit * 3, 220));
            long deadlineMs = android.os.SystemClock.uptimeMillis() + 550L;
            int visited = 0;
            while (!q.isEmpty() && visited < maxVisit && nodes.size() < limit) {
                if ((visited & 15) == 15 && android.os.SystemClock.uptimeMillis() >= deadlineMs) {
                    break;
                }
                AccessibilityNodeInfo node = q.poll();
                if (node == null) continue;
                visited++;

                int cc = safeChildCount(node);
                boolean visible = node.isVisibleToUser();
                boolean actionable = node.isClickable() || node.isLongClickable()
                        || node.isEditable() || node.isScrollable() || node.isCheckable();
                String label = nodeLabel(node);

                if (cc > 0 && (visible || actionable || visited < 40)) {
                    for (int c = 0; c < cc; c++) {
                        AccessibilityNodeInfo child = safeChildAt(node, c);
                        if (child != null) q.add(child);
                    }
                }

                if (!visible && !actionable && label.isEmpty()) {
                    continue;
                }
                if (!actionable && label.isEmpty() && cc > 0) {
                    // Pure container wrapper with no text/interaction: children already enqueued above.
                    continue;
                }
                Rect b = new Rect();
                node.getBoundsInScreen(b);
                if (b.isEmpty() && !actionable && label.isEmpty()) {
                    continue;
                }

                int idx = nodes.size();
                nodes.add(node);
                String ref = snapId + "-n" + idx;

                JSONObject nv = new JSONObject();
                nv.put("id", ref);
                nv.put("shortId", "n" + idx);
                nv.put("class", node.getClassName() == null ? "" : node.getClassName().toString());
                nv.put("text", shortText(node.getText()));
                nv.put("description", shortText(node.getContentDescription()));
                nv.put("hint", Build.VERSION.SDK_INT >= 26 ? shortText(node.getHintText()) : "");
                nv.put("resourceId", node.getViewIdResourceName() == null ? "" : node.getViewIdResourceName());
                nv.put("bounds", boundsObj(b));
                nv.put("clickable", node.isClickable());
                nv.put("editable", node.isEditable());
                nv.put("scrollable", node.isScrollable());
                nv.put("enabled", node.isEnabled());
                nv.put("visible", visible);
                nodesArr.put(nv);

                if (visible && !b.isEmpty() && (actionable || !label.isEmpty())
                        && targetsArr.length() < 120) {
                    JSONObject tv = new JSONObject();
                    tv.put("target", ref);
                    tv.put("shortId", "n" + idx);
                    tv.put("text", label);
                    tv.put("bounds", boundsObj(b));
                    JSONObject center = new JSONObject();
                    center.put("x", b.centerX());
                    center.put("y", b.centerY());
                    tv.put("center", center);
                    tv.put("clickable", node.isClickable());
                    tv.put("editable", node.isEditable());
                    tv.put("scrollable", node.isScrollable());
                    targetsArr.put(tv);
                }
            }
        }

        cachedNodes = nodes;
        cachedSnapshotId = snapId;
        cachedSnapshotDisplayId = displayId;
        cachedSnapshotAtMs = System.currentTimeMillis();

        JSONObject out = new JSONObject();
        out.put("ok", true);
        out.put("snapshotId", snapId);
        out.put("displayId", displayId);
        out.put("package", pkg);
        out.put("foregroundPackage",
                pkg.isEmpty() && displayId == Display.DEFAULT_DISPLAY ? currentForegroundPackage() : pkg);
        out.put("nodeCount", nodes.size());
        out.put("targetCount", targetsArr.length());
        out.put("targets", targetsArr);
        out.put("nodes", nodesArr);
        return out;
    }

    private AccessibilityNodeInfo resolveNodeTarget(String target, int displayId) {
        if (cachedNodes == null || cachedSnapshotId == null
                || (System.currentTimeMillis() - cachedSnapshotAtMs) > 45_000L
                || cachedSnapshotDisplayId != displayId) {
            return null;
        }
        int idx = -1;
        String fullPrefix = cachedSnapshotId + "-n";
        if (target.startsWith(fullPrefix)) {
            idx = parseIndex(target.substring(fullPrefix.length()));
        } else if (target.startsWith("n") && target.length() > 1) {
            idx = parseIndex(target.substring(1));
        } else {
            int dash = target.lastIndexOf("-n");
            if (dash >= 0) {
                idx = parseIndex(target.substring(dash + 2));
            }
        }
        if (idx >= 0 && idx < cachedNodes.size()) {
            AccessibilityNodeInfo node = cachedNodes.get(idx);
            if (node != null) {
                try {
                    node.refresh();
                } catch (Throwable ignored) {
                }
                return node;
            }
        }
        return null;
    }

    private static int parseIndex(String s) {
        try {
            return Integer.parseInt(s);
        } catch (NumberFormatException e) {
            return -1;
        }
    }

    private AccessibilityNodeInfo findEditableNode(AccessibilityNodeInfo root) {
        AccessibilityNodeInfo focused = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if (focused != null && focused.isEditable()) {
            return focused;
        }
        if (root == null) return null;
        ArrayDeque<AccessibilityNodeInfo> q = new ArrayDeque<>();
        q.add(root);
        int seen = 0;
        while (!q.isEmpty() && seen < 200) {
            AccessibilityNodeInfo n = q.poll();
            if (n == null) continue;
            seen++;
            if (n.isEditable() && n.isVisibleToUser()) {
                return n;
            }
            int cc = safeChildCount(n);
            for (int c = 0; c < cc; c++) {
                AccessibilityNodeInfo ch = safeChildAt(n, c);
                if (ch != null) q.add(ch);
            }
        }
        return null;
    }

    private boolean fillEditableNode(AccessibilityNodeInfo node, String value, boolean clear) {
        node.performAction(AccessibilityNodeInfo.ACTION_FOCUS);
        String nextText = value;
        if (!clear) {
            CharSequence cur = node.isShowingHintText() ? "" : node.getText();
            if (cur != null && cur.length() > 0) {
                nextText = cur.toString() + value;
            }
        }
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, nextText);
        if (node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
            return true;
        }
        try {
            ClipboardManager cm = (ClipboardManager) getSystemService(Context.CLIPBOARD_SERVICE);
            if (cm != null) {
                cm.setPrimaryClip(ClipData.newPlainText("MoraLink", nextText));
                return node.performAction(AccessibilityNodeInfo.ACTION_PASTE);
            }
        } catch (Throwable ignored) {
        }
        return false;
    }

    private boolean performAccessibilityGlobalKey(String op) {
        if ("back".equals(op)) return performGlobalAction(GLOBAL_ACTION_BACK);
        if ("home".equals(op)) return performGlobalAction(GLOBAL_ACTION_HOME);
        if ("recents".equals(op)) return performGlobalAction(GLOBAL_ACTION_RECENTS);
        if ("notifications".equals(op)) return performGlobalAction(GLOBAL_ACTION_NOTIFICATIONS);
        if ("quick_settings".equals(op) || "quick-settings".equals(op)) {
            return performGlobalAction(GLOBAL_ACTION_QUICK_SETTINGS);
        }
        if ("lock".equals(op) && Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            return performGlobalAction(GLOBAL_ACTION_LOCK_SCREEN);
        }
        if ("enter".equals(op)) {
            performEdit(EDIT_ENTER, 0, null);
            return true;
        }
        return false;
    }

    private static boolean isGlobalOrKeyOp(String op) {
        return "back".equals(op) || "home".equals(op) || "recents".equals(op)
                || "enter".equals(op) || "notifications".equals(op)
                || "quick_settings".equals(op) || "quick-settings".equals(op)
                || "lock".equals(op) || "power".equals(op) || "wakeup".equals(op)
                || "volume_up".equals(op) || "volume-up".equals(op)
                || "volume_down".equals(op) || "volume-down".equals(op);
    }

    private static final class TextMatch {
        final AccessibilityNodeInfo node;
        final String error;

        TextMatch(AccessibilityNodeInfo node, String error) {
            this.node = node;
            this.error = error;
        }
    }

    private static TextMatch resolveNodeByText(AccessibilityNodeInfo root, String wanted) {
        if (root == null || wanted == null || wanted.isEmpty()) {
            return new TextMatch(null, "text_not_found");
        }
        ArrayList<AccessibilityNodeInfo> exactHits = new ArrayList<>();
        ArrayList<AccessibilityNodeInfo> partialHits = new ArrayList<>();
        ArrayDeque<AccessibilityNodeInfo> q = new ArrayDeque<>();
        q.add(root);
        int seen = 0;
        String wantedLow = wanted.toLowerCase(Locale.ROOT);
        while (!q.isEmpty() && seen < 500) {
            AccessibilityNodeInfo n = q.poll();
            if (n == null) continue;
            seen++;
            String t = shortText(n.getText()).trim();
            String d = shortText(n.getContentDescription()).trim();
            boolean exact = wanted.equals(t) || wanted.equals(d);
            boolean partial = !exact && (t.toLowerCase(Locale.ROOT).contains(wantedLow)
                    || d.toLowerCase(Locale.ROOT).contains(wantedLow));
            if (exact || partial) {
                AccessibilityNodeInfo row = clickableAncestorOrSelf(n);
                if (row != null) {
                    if (exact) exactHits.add(row);
                    else partialHits.add(row);
                }
            }
            int cc = safeChildCount(n);
            for (int c = 0; c < cc; c++) {
                AccessibilityNodeInfo ch = safeChildAt(n, c);
                if (ch != null) q.add(ch);
            }
        }
        ArrayList<AccessibilityNodeInfo> chosen = !exactHits.isEmpty() ? exactHits : partialHits;
        if (chosen.isEmpty()) {
            return new TextMatch(null, "text_not_found: 未找到包含「" + wanted + "」的可点击控件");
        }
        for (AccessibilityNodeInfo cand : chosen) {
            try {
                if (cand.isVisibleToUser()) {
                    return new TextMatch(cand, null);
                }
            } catch (Throwable ignored) {
            }
        }
        return new TextMatch(chosen.get(0), null);
    }

    private static AccessibilityNodeInfo clickableAncestorOrSelf(AccessibilityNodeInfo node) {
        AccessibilityNodeInfo cur = node;
        for (int depth = 0; cur != null && depth < 10; depth++) {
            try {
                if (cur.isClickable() && cur.isEnabled()) {
                    Rect r = new Rect();
                    cur.getBoundsInScreen(r);
                    if (!r.isEmpty()) return cur;
                }
                cur = cur.getParent();
            } catch (Throwable ignored) {
                break;
            }
        }
        return node;
    }

    private static boolean containsSensitivePrompt(AccessibilityNodeInfo root) {
        if (root == null) return false;
        ArrayDeque<AccessibilityNodeInfo> q = new ArrayDeque<>();
        q.add(root);
        int seen = 0;
        while (!q.isEmpty() && seen < 160) {
            AccessibilityNodeInfo n = q.poll();
            if (n == null) continue;
            seen++;
            if (passwordField(n)) return true;
            String label = controlLabel(n);
            if (label.length() >= 2 && label.length() <= 40 && BIOMETRIC_PROMPT.matcher(label).find()) {
                return true;
            }
            int cc = safeChildCount(n);
            for (int c = 0; c < cc; c++) {
                AccessibilityNodeInfo ch = safeChildAt(n, c);
                if (ch != null) q.add(ch);
            }
        }
        return false;
    }

    private static boolean passwordField(AccessibilityNodeInfo node) {
        try {
            if (node.isPassword()) return true;
            if (!node.isEditable()) return false;
            String hint = ((Build.VERSION.SDK_INT >= 26 ? shortText(node.getHintText()) : "")
                    + " " + shortText(node.getContentDescription())).toLowerCase(Locale.ROOT);
            return hint.contains("密码") || hint.contains("password") || hint.contains("passcode");
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static String controlLabel(AccessibilityNodeInfo node) {
        if (node == null) return "";
        String direct = nodeLabel(node);
        if (!direct.isEmpty()) return direct;
        int cc = safeChildCount(node);
        if (cc <= 0 || cc > 3) return "";
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < cc; i++) {
            String l = nodeLabel(safeChildAt(node, i));
            if (!l.isEmpty()) {
                if (sb.length() > 0) sb.append(' ');
                sb.append(l);
            }
        }
        return sb.toString().trim();
    }

    private static String nodeLabel(AccessibilityNodeInfo node) {
        if (node == null) return "";
        String t = shortText(node.getText()).trim();
        if (!t.isEmpty()) return t;
        String d = shortText(node.getContentDescription()).trim();
        if (!d.isEmpty()) return d;
        if (Build.VERSION.SDK_INT >= 26) {
            String h = shortText(node.getHintText()).trim();
            if (!h.isEmpty()) return h;
        }
        return "";
    }

    private static String treeSignature(AccessibilityNodeInfo root) {
        if (!usableRoot(root)) return "";
        StringBuilder sb = new StringBuilder();
        sb.append(root.getPackageName()).append('\n');
        ArrayDeque<AccessibilityNodeInfo> q = new ArrayDeque<>();
        q.add(root);
        int count = 0;
        while (!q.isEmpty() && count < 80) {
            AccessibilityNodeInfo n = q.poll();
            if (n == null) continue;
            count++;
            Rect b = new Rect();
            n.getBoundsInScreen(b);
            sb.append(shortText(n.getText())).append('|')
                    .append(shortText(n.getContentDescription())).append('|')
                    .append(n.isChecked() ? '1' : '0')
                    .append(n.isFocused() ? '1' : '0')
                    .append(n.isSelected() ? '1' : '0').append('|')
                    .append(b.left / 4).append(',').append(b.top / 4).append('\n');
            int cc = safeChildCount(n);
            for (int c = 0; c < cc; c++) {
                AccessibilityNodeInfo ch = safeChildAt(n, c);
                if (ch != null) q.add(ch);
            }
        }
        return sb.toString();
    }

    private static boolean usableRoot(AccessibilityNodeInfo root) {
        if (root == null) return false;
        try {
            Rect b = new Rect();
            root.getBoundsInScreen(b);
            return root.getChildCount() > 0 && !b.isEmpty();
        } catch (Throwable ignored) {
            return false;
        }
    }

    private static int safeChildCount(AccessibilityNodeInfo n) {
        try {
            return n == null ? 0 : n.getChildCount();
        } catch (Throwable ignored) {
            return 0;
        }
    }

    private static AccessibilityNodeInfo safeChildAt(AccessibilityNodeInfo n, int i) {
        try {
            return n == null ? null : n.getChild(i);
        } catch (Throwable ignored) {
            return null;
        }
    }

    private static String shortText(CharSequence cs) {
        if (cs == null) return "";
        String s = cs.toString();
        return s.length() > 120 ? s.substring(0, 120) : s;
    }

    private static JSONObject boundsObj(Rect b) throws Exception {
        JSONObject o = new JSONObject();
        o.put("left", b.left);
        o.put("top", b.top);
        o.put("width", b.width());
        o.put("height", b.height());
        return o;
    }

    private static JSONObject sensitiveBlocked(String detail) throws Exception {
        JSONObject out = new JSONObject();
        out.put("ok", false);
        out.put("error", "sensitive_confirm_required");
        out.put("detail", detail);
        return out;
    }

    private static JSONObject agentErr(String msg) throws Exception {
        JSONObject out = new JSONObject();
        out.put("ok", false);
        out.put("error", msg);
        return out;
    }
}
