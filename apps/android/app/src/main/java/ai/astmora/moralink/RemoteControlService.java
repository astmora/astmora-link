package ai.astmora.moralink;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.GestureDescription;
import android.graphics.Bitmap;
import android.graphics.Path;
import android.hardware.HardwareBuffer;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.Base64;
import android.util.DisplayMetrics;
import android.view.Display;
import android.view.accessibility.AccessibilityNodeInfo;
import java.io.ByteArrayOutputStream;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Controlled-endpoint executor for the Web console. The service must be enabled
 * by the owner under system accessibility settings. The console flavor does not
 * declare this service.
 */
public final class RemoteControlService extends MoraAccessibilityService {
    private final ExecutorService poller = Executors.newSingleThreadExecutor();
    private final ExecutorService shots = Executors.newSingleThreadExecutor();
    private final Handler main = new Handler(Looper.getMainLooper());
    private final AtomicBoolean stopped = new AtomicBoolean(false);
    private int screenW;
    private int screenH;
    private int imageW;
    private int imageH;

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        stopped.set(false);
        poller.execute(this::pollLoop);
    }

    @Override
    public void onAccessibilityEvent(android.view.accessibility.AccessibilityEvent event) {
        super.onAccessibilityEvent(event);
    }

    @Override
    public void onInterrupt() {
        super.onInterrupt();
    }

    @Override
    public void onDestroy() {
        stopped.set(true);
        poller.shutdownNow();
        shots.shutdownNow();
        super.onDestroy();
    }

    private void pollLoop() {
        while (!stopped.get()) {
            String raw;
            try {
                raw = NativeBridge.remoteTake(1000);
            } catch (Throwable ignored) {
                return;
            }
            if (raw == null || raw.isEmpty()) {
                continue;
            }
            CountDownLatch done = new CountDownLatch(1);
            main.post(() -> {
                try {
                    handle(raw);
                } catch (Exception err) {
                    try {
                        JSONObject req = new JSONObject(raw);
                        fail(req.optString("request_id"), err.getMessage());
                    } catch (Exception ignored) {
                    }
                } finally {
                    done.countDown();
                }
            });
            try {
                done.await(20, TimeUnit.SECONDS);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
                return;
            }
        }
    }

    private void handle(String raw) throws Exception {
        JSONObject req = new JSONObject(raw);
        String id = req.optString("request_id");
        String action = req.optString("action");
        JSONObject params = req.optJSONObject("params");
        if (params == null) {
            params = new JSONObject();
        }
        if ("screen.capture".equals(action)) {
            capture(id);
        } else if ("input.action".equals(action)) {
            input(id, params);
        } else if ("clipboard.get".equals(action)) {
            clipboardGet(id);
        } else if ("clipboard.set".equals(action)) {
            clipboardSet(id, params.optString("text", ""));
        } else if ("ui.snapshot".equals(action)) {
            snapshot(id);
        } else if ("ui.action".equals(action)) {
            uiAction(id, params);
        } else {
            fail(id, "unsupported action " + action);
        }
    }

    private void capture(String id) {
        if (Build.VERSION.SDK_INT < 30) {
            fail(id, "截屏需要 Android 11 及以上");
            return;
        }
        DisplayMetrics metrics = getResources().getDisplayMetrics();
        screenW = metrics.widthPixels;
        screenH = metrics.heightPixels;
        takeScreenshot(Display.DEFAULT_DISPLAY, shots, new TakeScreenshotCallback() {
            @Override
            public void onSuccess(ScreenshotResult screenshot) {
                HardwareBuffer buffer = screenshot.getHardwareBuffer();
                try {
                    Bitmap hw = Bitmap.wrapHardwareBuffer(buffer, screenshot.getColorSpace());
                    if (hw == null) {
                        fail(id, "screenshot buffer was empty");
                        return;
                    }
                    Bitmap soft = hw.copy(Bitmap.Config.ARGB_8888, false);
                    hw.recycle();
                    if (soft == null) {
                        fail(id, "screenshot copy failed");
                        return;
                    }
                    int maxEdge = 1080;
                    Bitmap encoded = soft;
                    int w = soft.getWidth();
                    int h = soft.getHeight();
                    if (Math.max(w, h) > maxEdge) {
                        float scale = maxEdge / (float) Math.max(w, h);
                        encoded = Bitmap.createScaledBitmap(
                                soft, Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale)), true);
                        soft.recycle();
                    }
                    imageW = encoded.getWidth();
                    imageH = encoded.getHeight();
                    ByteArrayOutputStream out = new ByteArrayOutputStream();
                    encoded.compress(Bitmap.CompressFormat.JPEG, 60, out);
                    encoded.recycle();
                    JSONObject result = new JSONObject();
                    result.put("mime", "image/jpeg");
                    result.put("width", imageW);
                    result.put("height", imageH);
                    result.put("screen_width", screenW);
                    result.put("screen_height", screenH);
                    result.put("image_b64", Base64.encodeToString(out.toByteArray(), Base64.NO_WRAP));
                    ok(id, result);
                } catch (Exception err) {
                    fail(id, err.getMessage());
                } finally {
                    if (buffer != null) {
                        buffer.close();
                    }
                }
            }

            @Override
            public void onFailure(int errorCode) {
                fail(id, "截屏被系统拒绝 (" + errorCode + ")。请确认无障碍服务已开启。");
            }
        });
    }

    private void input(String id, JSONObject params) {
        String kind = params.optString("kind", "tap");
        if ("button".equals(kind)) {
            String button = params.optString("button", "");
            int global = -1;
            if ("back".equals(button)) {
                global = GLOBAL_ACTION_BACK;
            } else if ("home".equals(button)) {
                global = GLOBAL_ACTION_HOME;
            } else if ("recents".equals(button)) {
                global = GLOBAL_ACTION_RECENTS;
            }
            if (global < 0 || !performGlobalAction(global)) {
                fail(id, "系统拒绝了按键");
                return;
            }
            ok(id, new JSONObject());
            return;
        }
        if ("text".equals(kind) || "key".equals(kind)) {
            typeText(id, "key".equals(kind) ? keyText(params.optString("key", "")) : params.optString("text", ""));
            return;
        }
        float[] start = mapPoint(params.optDouble("x", 0), params.optDouble("y", 0));
        if ("swipe".equals(kind)) {
            float[] end = mapPoint(params.optDouble("x2", start[0]), params.optDouble("y2", start[1]));
            gesture(id, start[0], start[1], end[0], end[1], 280);
            return;
        }
        gesture(id, start[0], start[1], start[0], start[1], 40);
    }

    private String keyText(String key) {
        if ("Return".equals(key) || "Enter".equals(key)) {
            return "\n";
        }
        if ("Tab".equals(key)) {
            return "\t";
        }
        if ("BackSpace".equals(key)) {
            return "\b";
        }
        return key.length() == 1 ? key : "";
    }

    private void typeText(String id, String text) {
        AccessibilityNodeInfo focus = findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if (focus == null) {
            focus = getRootInActiveWindow();
        }
        if (focus == null) {
            fail(id, "没有可输入的焦点");
            return;
        }
        Bundle args = new Bundle();
        CharSequence current = focus.getText();
        String next = text;
        if ("\b".equals(text)) {
            String now = current == null ? "" : current.toString();
            next = now.isEmpty() ? "" : now.substring(0, now.length() - 1);
        } else if (current != null && !"\n".equals(text) && !"\t".equals(text)) {
            next = current + text;
        }
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, next);
        boolean applied = focus.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
        focus.recycle();
        if (!applied) {
            fail(id, "当前焦点不接受文本");
            return;
        }
        ok(id, new JSONObject());
    }

    private float[] mapPoint(double x, double y) {
        if (imageW > 0 && imageH > 0 && screenW > 0 && screenH > 0) {
            return new float[] {
                (float) (x * screenW / imageW),
                (float) (y * screenH / imageH)
            };
        }
        return new float[] { (float) x, (float) y };
    }

    private void gesture(String id, float x, float y, float x2, float y2, long duration) {
        Path path = new Path();
        path.moveTo(x, y);
        if (x != x2 || y != y2) {
            path.lineTo(x2, y2);
        }
        GestureDescription gesture = new GestureDescription.Builder()
                .addStroke(new GestureDescription.StrokeDescription(path, 0, Math.max(duration, 1)))
                .build();
        boolean accepted = dispatchGesture(gesture, new GestureResultCallback() {
            @Override
            public void onCompleted(GestureDescription gestureDescription) {
                ok(id, new JSONObject());
            }

            @Override
            public void onCancelled(GestureDescription gestureDescription) {
                fail(id, "手势被系统取消");
            }
        }, null);
        if (!accepted) {
            fail(id, "系统拒绝注入手势");
        }
    }

    private void clipboardGet(String id) {
        try {
            android.content.ClipboardManager clipboard =
                    (android.content.ClipboardManager) getSystemService(CLIPBOARD_SERVICE);
            CharSequence text = clipboard.getPrimaryClip() != null && clipboard.getPrimaryClip().getItemCount() > 0
                    ? clipboard.getPrimaryClip().getItemAt(0).coerceToText(this)
                    : "";
            JSONObject result = new JSONObject();
            result.put("text", text == null ? "" : text.toString());
            ok(id, result);
        } catch (Exception err) {
            fail(id, err.getMessage());
        }
    }

    private void clipboardSet(String id, String text) {
        try {
            android.content.ClipboardManager clipboard =
                    (android.content.ClipboardManager) getSystemService(CLIPBOARD_SERVICE);
            clipboard.setPrimaryClip(android.content.ClipData.newPlainText("astmora", text));
            ok(id, new JSONObject());
        } catch (Exception err) {
            fail(id, err.getMessage());
        }
    }

    private void snapshot(String id) {
        try {
            AccessibilityNodeInfo root = getRootInActiveWindow();
            JSONArray nodes = new JSONArray();
            if (root != null) {
                collect(root, nodes, 0);
                root.recycle();
            }
            JSONObject result = new JSONObject();
            result.put("nodes", nodes);
            ok(id, result);
        } catch (Exception err) {
            fail(id, err.getMessage());
        }
    }

    private void collect(AccessibilityNodeInfo node, JSONArray out, int depth) throws Exception {
        if (node == null || depth > 6 || out.length() >= 40) {
            return;
        }
        CharSequence text = node.getText();
        if (text == null) {
            text = node.getContentDescription();
        }
        if (text != null && text.length() > 0 && out.length() < 40) {
            JSONObject row = new JSONObject();
            row.put("text", text.toString());
            android.graphics.Rect bounds = new android.graphics.Rect();
            node.getBoundsInScreen(bounds);
            row.put("x", bounds.left);
            row.put("y", bounds.top);
            row.put("w", bounds.width());
            row.put("h", bounds.height());
            out.put(row);
        }
        for (int i = 0; i < node.getChildCount() && out.length() < 40; i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                collect(child, out, depth + 1);
                child.recycle();
            }
        }
    }

    private void uiAction(String id, JSONObject params) {
        String text = params.optString("text", "");
        if (text.isEmpty()) {
            input(id, params);
            return;
        }
        AccessibilityNodeInfo root = getRootInActiveWindow();
        if (root == null) {
            fail(id, "没有活动窗口");
            return;
        }
        boolean clicked = clickText(root, text);
        root.recycle();
        if (!clicked) {
            fail(id, "没有找到「" + text + "」");
            return;
        }
        ok(id, new JSONObject());
    }

    private boolean clickText(AccessibilityNodeInfo node, String text) {
        if (node == null) {
            return false;
        }
        CharSequence label = node.getText() != null ? node.getText() : node.getContentDescription();
        if (label != null && label.toString().contains(text)) {
            if (node.isClickable()) {
                return node.performAction(AccessibilityNodeInfo.ACTION_CLICK);
            }
            AccessibilityNodeInfo parent = node.getParent();
            while (parent != null) {
                if (parent.isClickable() && parent.performAction(AccessibilityNodeInfo.ACTION_CLICK)) {
                    parent.recycle();
                    return true;
                }
                AccessibilityNodeInfo next = parent.getParent();
                parent.recycle();
                parent = next;
            }
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                boolean hit = clickText(child, text);
                child.recycle();
                if (hit) {
                    return true;
                }
            }
        }
        return false;
    }

    private void ok(String id, JSONObject result) {
        try {
            JSONObject body = new JSONObject();
            body.put("ok", true);
            body.put("result", result);
            NativeBridge.remoteComplete(id, body.toString());
        } catch (Exception ignored) {
        }
    }

    private void fail(String id, String error) {
        try {
            JSONObject body = new JSONObject();
            body.put("ok", false);
            body.put("error", error == null ? "remote control failed" : error);
            NativeBridge.remoteComplete(id, body.toString());
        } catch (Exception ignored) {
        }
    }
}
