package ai.astmora.moralink;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.LinearGradient;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.RectF;
import android.graphics.Shader;
import android.graphics.Typeface;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.Display;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import java.util.ArrayList;
import java.util.Iterator;
import java.util.List;

/**
 * Agent 操作手势与点击可视化引擎（虚拟屏小窗 + 物理主屏双端共享）：
 * - 点击 / 语义点击：双层错峰扩散青色波纹 + 中心高光指尖点 + 目标控件高亮框 + 紧凑动作标签；
 * - 长按：360° 环形蓄力进度弧 + 扩散波纹；
 * - 滑动 / 滚动：渐变发光彗星轨迹 + 沿轨迹实时滑动的虚拟指尖光球 + 终点箭头；
 * - 输入文本：高亮输入框轮廓 + 浮动输入胶囊提示；
 * - 系统按键：底部居中极简玻璃胶囊提示；
 * - 物理主屏模式采用 TYPE_ACCESSIBILITY_OVERLAY + FLAG_NOT_TOUCHABLE 全穿透叠加，空闲 1.4s 自动卸载零开销。
 */
final class AgentGestureOverlay {
    static final int KIND_TAP = 1;
    static final int KIND_LONG_PRESS = 2;
    static final int KIND_SWIPE = 3;
    static final int KIND_TYPE = 4;
    static final int KIND_KEY = 5;
    static final int KIND_USER_TOUCH = 6;

    static final class GestureEvent {
        final int kind;
        final float nx1;
        final float ny1;
        final float nx2;
        final float ny2;
        final float boxL;
        final float boxT;
        final float boxR;
        final float boxB;
        final boolean hasBox;
        final String label;
        final int accentColor;
        final long startMs;
        final long gestureMs;
        final long totalMs;

        GestureEvent(
                int kind,
                float nx1,
                float ny1,
                float nx2,
                float ny2,
                float boxL,
                float boxT,
                float boxR,
                float boxB,
                boolean hasBox,
                String label,
                int accentColor,
                long gestureMs,
                long totalMs) {
            this.kind = kind;
            this.nx1 = nx1;
            this.ny1 = ny1;
            this.nx2 = nx2;
            this.ny2 = ny2;
            this.boxL = boxL;
            this.boxT = boxT;
            this.boxR = boxR;
            this.boxB = boxB;
            this.hasBox = hasBox;
            this.label = label == null ? "" : label;
            this.accentColor = accentColor;
            this.startMs = System.currentTimeMillis();
            this.gestureMs = Math.max(120L, gestureMs);
            this.totalMs = Math.max(450L, totalMs);
        }
    }

    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    private static final long MAIN_IDLE_DETACH_MS = 1_450L;

    private static WindowManager mainWm;
    private static GestureCanvasView mainCanvas;
    private static final Runnable DETACH_MAIN_TASK = AgentGestureOverlay::detachMainOverlayOnMain;

    private AgentGestureOverlay() {}

    static void showTap(
            int displayId,
            int x,
            int y,
            Rect box,
            int screenW,
            int screenH,
            String label,
            boolean longPress) {
        float w = Math.max(1f, screenW);
        float h = Math.max(1f, screenH);
        float nx = clamp01(x / w);
        float ny = clamp01(y / h);
        boolean hasBox = box != null && !box.isEmpty();
        float bl = hasBox ? clamp01(box.left / w) : 0f;
        float bt = hasBox ? clamp01(box.top / h) : 0f;
        float br = hasBox ? clamp01(box.right / w) : 0f;
        float bb = hasBox ? clamp01(box.bottom / h) : 0f;
        GestureEvent ev = new GestureEvent(
                longPress ? KIND_LONG_PRESS : KIND_TAP,
                nx, ny, nx, ny,
                bl, bt, br, bb, hasBox,
                label,
                longPress ? 0xFFA855F7 : 0xFF38BDF8,
                longPress ? 580L : 300L,
                longPress ? 1400L : 1300L);
        dispatch(displayId, ev, label);
    }

    static void showSwipe(
            int displayId,
            int x1,
            int y1,
            int x2,
            int y2,
            int durationMs,
            int screenW,
            int screenH,
            String label) {
        float w = Math.max(1f, screenW);
        float h = Math.max(1f, screenH);
        long dur = Math.max(260L, Math.min(1400L, durationMs > 0 ? durationMs : 360L));
        GestureEvent ev = new GestureEvent(
                KIND_SWIPE,
                clamp01(x1 / w), clamp01(y1 / h),
                clamp01(x2 / w), clamp01(y2 / h),
                0f, 0f, 0f, 0f, false,
                label,
                0xFF38BDF8,
                dur,
                dur + 880L);
        dispatch(displayId, ev, label);
    }

    static void showType(
            int displayId,
            Rect box,
            int screenW,
            int screenH,
            String label) {
        float w = Math.max(1f, screenW);
        float h = Math.max(1f, screenH);
        boolean hasBox = box != null && !box.isEmpty();
        float nx = hasBox ? clamp01(box.centerX() / w) : 0.5f;
        float ny = hasBox ? clamp01(box.centerY() / h) : 0.24f;
        float bl = hasBox ? clamp01(box.left / w) : 0f;
        float bt = hasBox ? clamp01(box.top / h) : 0f;
        float br = hasBox ? clamp01(box.right / w) : 0f;
        float bb = hasBox ? clamp01(box.bottom / h) : 0f;
        GestureEvent ev = new GestureEvent(
                KIND_TYPE,
                nx, ny, nx, ny,
                bl, bt, br, bb, hasBox,
                label,
                0xFF22D3EE,
                350L,
                1350L);
        dispatch(displayId, ev, label);
    }

    static void showKey(int displayId, String label) {
        GestureEvent ev = new GestureEvent(
                KIND_KEY,
                0.5f, 0.84f, 0.5f, 0.84f,
                0f, 0f, 0f, 0f, false,
                label,
                0xFF38BDF8,
                250L,
                1050L);
        dispatch(displayId, ev, label);
    }

    static GestureEvent makeUserTouch(float normX, float normY) {
        return new GestureEvent(
                KIND_USER_TOUCH,
                clamp01(normX), clamp01(normY), clamp01(normX), clamp01(normY),
                0f, 0f, 0f, 0f, false,
                "",
                0xE6FFFFFF,
                180L,
                520L);
    }

    static void hideMainOverlay() {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            detachMainOverlayOnMain();
        } else {
            MAIN.post(AgentGestureOverlay::detachMainOverlayOnMain);
        }
    }

    private static void dispatch(int displayId, GestureEvent ev, String caption) {
        if (displayId > Display.DEFAULT_DISPLAY) {
            VirtualDisplayPipOverlay.onAgentGesture(displayId, ev, caption);
            return;
        }
        MAIN.post(() -> pushToMainOverlayOnMain(ev));
    }

    private static void pushToMainOverlayOnMain(GestureEvent ev) {
        Context hostCtx = MoraAccessibilityService.current();
        int winType;
        if (hostCtx != null) {
            winType = WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY;
        } else {
            return;
        }
        if (mainCanvas == null || mainWm == null) {
            mainWm = (WindowManager) hostCtx.getSystemService(Context.WINDOW_SERVICE);
            if (mainWm == null) {
                return;
            }
            mainCanvas = new GestureCanvasView(hostCtx, false);
            WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                    WindowManager.LayoutParams.MATCH_PARENT,
                    WindowManager.LayoutParams.MATCH_PARENT,
                    winType,
                    WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                            | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                            | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                            | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
                            | WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED,
                    PixelFormat.TRANSLUCENT);
            lp.gravity = Gravity.TOP | Gravity.START;
            try {
                mainWm.addView(mainCanvas, lp);
            } catch (Throwable ignored) {
                mainCanvas = null;
                mainWm = null;
                return;
            }
        }
        mainCanvas.push(ev);
        MAIN.removeCallbacks(DETACH_MAIN_TASK);
        MAIN.postDelayed(DETACH_MAIN_TASK, Math.max(MAIN_IDLE_DETACH_MS, ev.totalMs + 250L));
    }

    private static void detachMainOverlayOnMain() {
        MAIN.removeCallbacks(DETACH_MAIN_TASK);
        if (mainCanvas != null && mainWm != null) {
            try {
                mainWm.removeViewImmediate(mainCanvas);
            } catch (Throwable ignored) {
                try {
                    mainWm.removeView(mainCanvas);
                } catch (Throwable ignored2) {
                }
            }
        }
        mainCanvas = null;
        mainWm = null;
    }

    private static float clamp01(float v) {
        return Math.max(0f, Math.min(1f, v));
    }

    /**
     * 高帧率矢量手势绘制层：可同时嵌入 PiP 悬浮小窗与主屏全屏穿透叠层。
     */
    static final class GestureCanvasView extends View {
        private final boolean compact;
        private final List<GestureEvent> events = new ArrayList<>();
        private final Paint ringPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint boxPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint boxFillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint trailPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pillBgPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pillStrokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final Paint pillTextPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private final RectF tmpRect = new RectF();
        private final Path tmpPath = new Path();
        private boolean hasViewport = false;
        private float vpX = 0f;
        private float vpY = 0f;
        private float vpW = 0f;
        private float vpH = 0f;

        GestureCanvasView(Context ctx, boolean compact) {
            super(ctx);
            this.compact = compact;
            ringPaint.setStyle(Paint.Style.STROKE);
            ringPaint.setStrokeCap(Paint.Cap.ROUND);
            fillPaint.setStyle(Paint.Style.FILL);
            boxPaint.setStyle(Paint.Style.STROKE);
            boxFillPaint.setStyle(Paint.Style.FILL);
            trailPaint.setStyle(Paint.Style.STROKE);
            trailPaint.setStrokeCap(Paint.Cap.ROUND);
            pillBgPaint.setStyle(Paint.Style.FILL);
            pillStrokePaint.setStyle(Paint.Style.STROKE);
            pillTextPaint.setTypeface(Typeface.create(Typeface.DEFAULT, Typeface.BOLD));
            pillTextPaint.setTextSize(sp(ctx, compact ? 9.5f : 12.5f));
        }

        void setViewportRect(float x, float y, float w, float h) {
            this.hasViewport = w > 1f && h > 1f;
            this.vpX = x;
            this.vpY = y;
            this.vpW = w;
            this.vpH = h;
            if (!events.isEmpty()) {
                postInvalidateOnAnimation();
            }
        }

        void push(GestureEvent ev) {
            if (ev == null) {
                return;
            }
            if (events.size() >= 6) {
                events.remove(0);
            }
            events.add(ev);
            postInvalidateOnAnimation();
        }

        void clearAll() {
            events.clear();
            invalidate();
        }

        @Override
        protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            if (events.isEmpty()) {
                return;
            }
            long now = System.currentTimeMillis();
            float cw = Math.max(1f, getWidth());
            float ch = Math.max(1f, getHeight());
            float ox = hasViewport ? vpX : 0f;
            float oy = hasViewport ? vpY : 0f;
            float vw = hasViewport ? vpW : cw;
            float vh = hasViewport ? vpH : ch;
            float scale = compact ? Math.max(0.84f, Math.min(1.15f, Math.min(cw, vw) / dp(195f))) : 1.32f;

            boolean anyAlive = false;
            Iterator<GestureEvent> it = events.iterator();
            while (it.hasNext()) {
                GestureEvent ev = it.next();
                long elapsed = now - ev.startMs;
                if (elapsed >= ev.totalMs) {
                    it.remove();
                    continue;
                }
                anyAlive = true;
                float t = elapsed / (float) ev.totalMs;
                switch (ev.kind) {
                    case KIND_TAP:
                        drawTap(canvas, ev, t, ox, oy, vw, vh, cw, ch, scale);
                        break;
                    case KIND_LONG_PRESS:
                        drawLongPress(canvas, ev, elapsed, t, ox, oy, vw, vh, cw, ch, scale);
                        break;
                    case KIND_SWIPE:
                        drawSwipe(canvas, ev, elapsed, t, ox, oy, vw, vh, cw, ch, scale);
                        break;
                    case KIND_TYPE:
                        drawType(canvas, ev, t, ox, oy, vw, vh, cw, ch, scale);
                        break;
                    case KIND_KEY:
                        drawKeyBadge(canvas, ev, t, cw, ch, scale);
                        break;
                    case KIND_USER_TOUCH:
                        drawUserTouch(canvas, ev, t, ox, oy, vw, vh, scale);
                        break;
                    default:
                        break;
                }
            }
            if (anyAlive) {
                postInvalidateOnAnimation();
            }
        }

        private void drawTap(
                Canvas canvas, GestureEvent ev, float t,
                float ox, float oy, float vw, float vh, float cw, float ch, float s) {
            int rgb = ev.accentColor & 0x00FFFFFF;
            float cx = ox + ev.nx1 * vw;
            float cy = oy + ev.ny1 * vh;

            if (ev.hasBox) {
                drawHighlightBox(canvas, ev, t, ox, oy, vw, vh, cw, ch, rgb, s);
            }

            float fade = 1f - smoothstep(0.35f, 1.0f, t);
            int haloAlpha = Math.round(fade * 85f);
            fillPaint.setColor((haloAlpha << 24) | rgb);
            canvas.drawCircle(cx, cy, dp(15f * s) * (0.85f + 0.35f * t), fillPaint);

            float r1Prog = Math.min(1f, t * 1.25f);
            float r1Ease = 1f - (1f - r1Prog) * (1f - r1Prog);
            int r1Alpha = Math.round((1f - r1Prog) * 245f);
            ringPaint.setStrokeWidth(dp(2.4f * s) * (1f - 0.35f * r1Prog));
            ringPaint.setColor((r1Alpha << 24) | rgb);
            canvas.drawCircle(cx, cy, dp((7f + 24f * r1Ease) * s), ringPaint);

            if (t > 0.16f) {
                float r2Prog = Math.min(1f, (t - 0.16f) / 0.84f);
                float r2Ease = 1f - (1f - r2Prog) * (1f - r2Prog);
                int r2Alpha = Math.round((1f - r2Prog) * 195f);
                ringPaint.setStrokeWidth(dp(1.7f * s));
                ringPaint.setColor((r2Alpha << 24) | 0x7DD3FC);
                canvas.drawCircle(cx, cy, dp((6f + 30f * r2Ease) * s), ringPaint);
            }

            float coreFade = 1f - smoothstep(0.55f, 1.0f, t);
            fillPaint.setColor((Math.round(coreFade * 240f) << 24) | rgb);
            canvas.drawCircle(cx, cy, dp(5.5f * s), fillPaint);
            fillPaint.setColor((Math.round(coreFade * 255f) << 24) | 0xFFFFFF);
            canvas.drawCircle(cx, cy, dp(2.7f * s), fillPaint);

            if (!ev.label.isEmpty()) {
                drawFloatingMicroTag(canvas, ev.label, cx, cy - dp(24f * s), cw, ch, fade, rgb, s);
            }
        }

        private void drawLongPress(
                Canvas canvas, GestureEvent ev, long elapsed, float t,
                float ox, float oy, float vw, float vh, float cw, float ch, float s) {
            int rgb = ev.accentColor & 0x00FFFFFF;
            float cx = ox + ev.nx1 * vw;
            float cy = oy + ev.ny1 * vh;
            if (ev.hasBox) {
                drawHighlightBox(canvas, ev, t, ox, oy, vw, vh, cw, ch, rgb, s);
            }
            float holdProg = Math.min(1f, elapsed / (float) ev.gestureMs);
            float fade = 1f - smoothstep(0.65f, 1.0f, t);

            fillPaint.setColor((Math.round(fade * 95f) << 24) | rgb);
            canvas.drawCircle(cx, cy, dp(16f * s), fillPaint);

            float arcR = dp(18f * s);
            tmpRect.set(cx - arcR, cy - arcR, cx + arcR, cy + arcR);
            ringPaint.setStrokeWidth(dp(3.0f * s));
            ringPaint.setColor((Math.round(fade * 245f) << 24) | rgb);
            canvas.drawArc(tmpRect, -90f, 360f * holdProg, false, ringPaint);

            if (holdProg >= 0.95f) {
                float bProg = Math.min(1f, (t - 0.45f) / 0.55f);
                ringPaint.setStrokeWidth(dp(1.8f * s));
                ringPaint.setColor((Math.round((1f - bProg) * 210f) << 24) | 0xE9D5FF);
                canvas.drawCircle(cx, cy, dp((18f + 20f * bProg) * s), ringPaint);
            }

            fillPaint.setColor((Math.round(fade * 255f) << 24) | 0xFFFFFF);
            canvas.drawCircle(cx, cy, dp(4f * s), fillPaint);

            if (!ev.label.isEmpty()) {
                drawFloatingMicroTag(canvas, ev.label, cx, cy - dp(28f * s), cw, ch, fade, rgb, s);
            }
        }

        private void drawSwipe(
                Canvas canvas, GestureEvent ev, long elapsed, float t,
                float ox, float oy, float vw, float vh, float cw, float ch, float s) {
            int rgb = ev.accentColor & 0x00FFFFFF;
            float x1 = ox + ev.nx1 * vw;
            float y1 = oy + ev.ny1 * vh;
            float x2 = ox + ev.nx2 * vw;
            float y2 = oy + ev.ny2 * vh;

            float moveRaw = Math.min(1f, elapsed / (float) ev.gestureMs);
            float moveEase = 1f - (1f - moveRaw) * (1f - moveRaw) * (1f - moveRaw);
            float curX = x1 + (x2 - x1) * moveEase;
            float curY = y1 + (y2 - y1) * moveEase;
            float fade = 1f - smoothstep(0.58f, 1.0f, t);

            fillPaint.setColor((Math.round(fade * 165f) << 24) | rgb);
            canvas.drawCircle(x1, y1, dp(4.5f * s), fillPaint);

            int tailAlpha = Math.round(fade * 40f);
            int headAlpha = Math.round(fade * 240f);
            trailPaint.setStrokeWidth(dp(4.2f * s));
            trailPaint.setShader(new LinearGradient(
                    x1, y1, curX, curY,
                    (tailAlpha << 24) | rgb,
                    (headAlpha << 24) | 0xE0F2FE,
                    Shader.TileMode.CLAMP));
            canvas.drawLine(x1, y1, curX, curY, trailPaint);
            trailPaint.setShader(null);

            trailPaint.setStrokeWidth(dp(9.5f * s));
            trailPaint.setColor((Math.round(fade * 55f) << 24) | rgb);
            canvas.drawLine(x1, y1, curX, curY, trailPaint);

            float dx = x2 - x1;
            float dy = y2 - y1;
            float dist = (float) Math.hypot(dx, dy);
            if (dist > dp(8f)) {
                float ux = dx / dist;
                float uy = dy / dist;
                float arrowLen = dp(9f * s);
                float px = -uy;
                float py = ux;
                tmpPath.reset();
                tmpPath.moveTo(curX - ux * arrowLen + px * arrowLen * 0.58f,
                        curY - uy * arrowLen + py * arrowLen * 0.58f);
                tmpPath.lineTo(curX + ux * dp(3f * s), curY + uy * dp(3f * s));
                tmpPath.lineTo(curX - ux * arrowLen - px * arrowLen * 0.58f,
                        curY - uy * arrowLen - py * arrowLen * 0.58f);
                ringPaint.setStrokeWidth(dp(2.3f * s));
                ringPaint.setColor((Math.round(fade * 245f) << 24) | 0xE0F2FE);
                canvas.drawPath(tmpPath, ringPaint);
            }

            fillPaint.setColor((Math.round(fade * 110f) << 24) | rgb);
            canvas.drawCircle(curX, curY, dp(12f * s), fillPaint);
            fillPaint.setColor((Math.round(fade * 245f) << 24) | rgb);
            canvas.drawCircle(curX, curY, dp(6.2f * s), fillPaint);
            fillPaint.setColor((Math.round(fade * 255f) << 24) | 0xFFFFFF);
            canvas.drawCircle(curX, curY, dp(2.8f * s), fillPaint);

            if (moveRaw >= 0.85f) {
                float endP = Math.min(1f, (t - 0.35f) / 0.65f);
                ringPaint.setStrokeWidth(dp(1.8f * s));
                ringPaint.setColor((Math.round((1f - endP) * 210f) << 24) | rgb);
                canvas.drawCircle(x2, y2, dp((7f + 18f * endP) * s), ringPaint);
            }

            if (!ev.label.isEmpty()) {
                float midX = (x1 + x2) * 0.5f;
                float midY = Math.min(y1, y2) - dp(18f * s);
                drawFloatingMicroTag(canvas, ev.label, midX, midY, cw, ch, fade, rgb, s);
            }
        }

        private void drawType(
                Canvas canvas, GestureEvent ev, float t,
                float ox, float oy, float vw, float vh, float cw, float ch, float s) {
            int rgb = ev.accentColor & 0x00FFFFFF;
            float fade = 1f - smoothstep(0.65f, 1.0f, t);
            if (ev.hasBox) {
                drawHighlightBox(canvas, ev, t, ox, oy, vw, vh, cw, ch, rgb, s);
            } else {
                float cx = ox + ev.nx1 * vw;
                float cy = oy + ev.ny1 * vh;
                ringPaint.setStrokeWidth(dp(2f * s));
                ringPaint.setColor((Math.round(fade * 210f) << 24) | rgb);
                canvas.drawCircle(cx, cy, dp((10f + 14f * t) * s), ringPaint);
            }
            if (!ev.label.isEmpty()) {
                float anchorX = ev.hasBox ? (ox + (ev.boxL + ev.boxR) * 0.5f * vw) : (ox + ev.nx1 * vw);
                float anchorY = ev.hasBox ? (oy + ev.boxT * vh - dp(14f * s)) : (oy + ev.ny1 * vh);
                drawFloatingMicroTag(canvas, "⌨ " + ev.label, anchorX, anchorY, cw, ch, fade, rgb, s);
            }
        }

        private void drawKeyBadge(Canvas canvas, GestureEvent ev, float t, float w, float h, float s) {
            if (ev.label.isEmpty()) {
                return;
            }
            float fadeIn = smoothstep(0f, 0.14f, t);
            float fadeOut = 1f - smoothstep(0.62f, 1.0f, t);
            float alpha = fadeIn * fadeOut;
            drawFloatingMicroTag(canvas, ev.label, w * 0.5f, h * 0.84f, w, h, alpha, ev.accentColor & 0x00FFFFFF, s);
        }

        private void drawUserTouch(
                Canvas canvas, GestureEvent ev, float t, float ox, float oy, float vw, float vh, float s) {
            float cx = ox + ev.nx1 * vw;
            float cy = oy + ev.ny1 * vh;
            float fade = 1f - t;
            fillPaint.setColor((Math.round(fade * 80f) << 24) | 0xFFFFFF);
            canvas.drawCircle(cx, cy, dp((6f + 12f * t) * s), fillPaint);
            ringPaint.setStrokeWidth(dp(1.6f * s));
            ringPaint.setColor((Math.round(fade * 210f) << 24) | 0xFFFFFF);
            canvas.drawCircle(cx, cy, dp((5f + 15f * t) * s), ringPaint);
        }

        private void drawHighlightBox(
                Canvas canvas, GestureEvent ev, float t,
                float ox, float oy, float vw, float vh, float cw, float ch, int rgb, float s) {
            float fade = 1f - smoothstep(0.45f, 1.0f, t);
            float pad = dp(2.5f * s);
            tmpRect.set(
                    Math.max(pad, ox + ev.boxL * vw - pad),
                    Math.max(pad, oy + ev.boxT * vh - pad),
                    Math.min(cw - pad, ox + ev.boxR * vw + pad),
                    Math.min(ch - pad, oy + ev.boxB * vh + pad));
            float radius = dp(8f * s);
            boxFillPaint.setColor((Math.round(fade * 42f) << 24) | rgb);
            canvas.drawRoundRect(tmpRect, radius, radius, boxFillPaint);
            boxPaint.setStrokeWidth(dp(2.0f * s));
            boxPaint.setColor((Math.round(fade * 225f) << 24) | rgb);
            canvas.drawRoundRect(tmpRect, radius, radius, boxPaint);
        }

        private void drawFloatingMicroTag(
                Canvas canvas,
                String text,
                float anchorX,
                float anchorY,
                float w,
                float h,
                float alpha,
                int rgb,
                float s) {
            if (alpha <= 0.02f || text == null || text.isEmpty()) {
                return;
            }
            String display = text.length() > 16 ? (text.substring(0, 15) + "…") : text;
            float padH = dp(7f * s);
            float padV = dp(3.5f * s);
            float tw = pillTextPaint.measureText(display);
            Paint.FontMetrics fm = pillTextPaint.getFontMetrics();
            float th = fm.descent - fm.ascent;
            float boxW = tw + padH * 2f;
            float boxH = th + padV * 2f;

            float margin = dp(6f);
            float left = Math.max(margin, Math.min(w - boxW - margin, anchorX - boxW * 0.5f));
            float top = Math.max(margin, Math.min(h - boxH - margin, anchorY - boxH * 0.5f));
            tmpRect.set(left, top, left + boxW, top + boxH);

            float rad = boxH * 0.5f;
            pillBgPaint.setColor((Math.round(alpha * 215f) << 24) | 0x0F172A);
            canvas.drawRoundRect(tmpRect, rad, rad, pillBgPaint);
            pillStrokePaint.setStrokeWidth(dp(1.0f));
            pillStrokePaint.setColor((Math.round(alpha * 185f) << 24) | rgb);
            canvas.drawRoundRect(tmpRect, rad, rad, pillStrokePaint);

            pillTextPaint.setColor((Math.round(alpha * 255f) << 24) | 0xF0F9FF);
            float baseline = top + padV - fm.ascent;
            canvas.drawText(display, left + padH, baseline, pillTextPaint);
        }

        private float dp(float v) {
            return TypedValue.applyDimension(
                    TypedValue.COMPLEX_UNIT_DIP, v, getResources().getDisplayMetrics());
        }

        private static float sp(Context ctx, float v) {
            return TypedValue.applyDimension(
                    TypedValue.COMPLEX_UNIT_SP, v, ctx.getResources().getDisplayMetrics());
        }

        private static float smoothstep(float edge0, float edge1, float x) {
            float t = Math.max(0f, Math.min(1f, (x - edge0) / Math.max(0.0001f, edge1 - edge0)));
            return t * t * (3f - 2f * t);
        }
    }
}
