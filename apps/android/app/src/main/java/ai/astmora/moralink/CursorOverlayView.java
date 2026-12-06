package ai.astmora.moralink;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.Path;
import android.view.View;

/**
 * 触控板模式下的本地虚拟鼠标叠加层，以及游戏视角模式下的中心准星。
 * 按 Rust `cursor_shape_code` 枚举（0..17）渲染对应远端光标形状。
 */
public final class CursorOverlayView extends View {
    public static final int SHAPE_DEFAULT = 0;
    public static final int SHAPE_HIDDEN = 1;
    public static final int SHAPE_POINTER = 4;
    public static final int SHAPE_CROSSHAIR = 8;
    public static final int SHAPE_TEXT = 9;
    public static final int SHAPE_MOVE = 10;
    public static final int SHAPE_NOT_ALLOWED = 11;
    public static final int SHAPE_EW_RESIZE = 14;
    public static final int SHAPE_NS_RESIZE = 15;
    public static final int SHAPE_NESW_RESIZE = 16;
    public static final int SHAPE_NWSE_RESIZE = 17;

    private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint strokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path arrowPath = new Path();

    private int mode = TouchInputController.MODE_DIRECT;
    private int cursorShape = SHAPE_DEFAULT;
    private int normX = 32768;
    private int normY = 32768;
    private int videoW = 1920;
    private int videoH = 1080;
    private int fitMode = ViewportMath.FIT_CONTAIN;
    private float scale = 1.0f;
    private float panX = 0f;
    private float panY = 0f;

    public CursorOverlayView(Context context) {
        super(context);
        fillPaint.setStyle(Paint.Style.FILL);
        fillPaint.setColor(Color.WHITE);

        strokePaint.setStyle(Paint.Style.STROKE);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
        strokePaint.setStrokeJoin(Paint.Join.ROUND);
        strokePaint.setStrokeCap(Paint.Cap.ROUND);
    }

    public void updateState(
            int mode,
            int cursorShape,
            int normX,
            int normY,
            int videoW,
            int videoH,
            float scale,
            float panX,
            float panY,
            int fitMode) {
        this.mode = mode;
        this.cursorShape = cursorShape;
        this.normX = normX;
        this.normY = normY;
        this.videoW = Math.max(1, videoW);
        this.videoH = Math.max(1, videoH);
        this.fitMode = fitMode;
        this.scale = scale;
        this.panX = panX;
        this.panY = panY;
        invalidate();
    }

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        if (mode == TouchInputController.MODE_DIRECT) {
            return;
        }
        if (mode == TouchInputController.MODE_GAME_RELATIVE) {
            drawCenterReticle(canvas, getWidth() * 0.5f, getHeight() * 0.5f);
            return;
        }
        if (cursorShape == SHAPE_HIDDEN) {
            return;
        }
        float[] pos = ViewportMath.normalizedToContainer(
                normX, normY, getWidth(), getHeight(), videoW, videoH, scale, panX, panY, fitMode);
        float px = pos[0];
        float py = pos[1];

        switch (cursorShape) {
            case SHAPE_TEXT:
                drawIBeam(canvas, px, py);
                break;
            case SHAPE_CROSSHAIR:
                drawCrosshair(canvas, px, py);
                break;
            case SHAPE_NOT_ALLOWED:
                drawNotAllowed(canvas, px, py);
                break;
            case SHAPE_EW_RESIZE:
                drawResizeLine(canvas, px, py, dp(9), 0f);
                break;
            case SHAPE_NS_RESIZE:
                drawResizeLine(canvas, px, py, 0f, dp(9));
                break;
            case SHAPE_NESW_RESIZE:
                drawResizeLine(canvas, px, py, dp(7), -dp(7));
                break;
            case SHAPE_NWSE_RESIZE:
                drawResizeLine(canvas, px, py, dp(7), dp(7));
                break;
            case SHAPE_MOVE:
                drawResizeLine(canvas, px, py, dp(8), 0f);
                drawResizeLine(canvas, px, py, 0f, dp(8));
                break;
            case SHAPE_POINTER:
                drawPointerAccent(canvas, px, py);
                break;
            default:
                drawArrow(canvas, px, py);
                break;
        }
    }

    private void drawArrow(Canvas canvas, float x, float y) {
        float s = dp(1);
        arrowPath.reset();
        arrowPath.moveTo(x, y);
        arrowPath.lineTo(x, y + 18 * s);
        arrowPath.lineTo(x + 4.5f * s, y + 14 * s);
        arrowPath.lineTo(x + 8.5f * s, y + 21 * s);
        arrowPath.lineTo(x + 11.5f * s, y + 19.5f * s);
        arrowPath.lineTo(x + 7.5f * s, y + 12.5f * s);
        arrowPath.lineTo(x + 13 * s, y + 12.5f * s);
        arrowPath.close();

        fillPaint.setColor(Color.WHITE);
        strokePaint.setColor(0xFF0F172A);
        canvas.drawPath(arrowPath, fillPaint);
        canvas.drawPath(arrowPath, strokePaint);
    }

    private void drawPointerAccent(Canvas canvas, float x, float y) {
        fillPaint.setColor(0xFF38BDF8);
        strokePaint.setColor(0xFF0F172A);
        canvas.drawCircle(x, y, dp(6.5f), fillPaint);
        canvas.drawCircle(x, y, dp(6.5f), strokePaint);
    }

    private void drawIBeam(Canvas canvas, float x, float y) {
        float h = dp(9);
        float w = dp(4);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(3.2f));
        drawIBeamPaint(canvas, x, y, w, h, strokePaint);
        strokePaint.setColor(Color.WHITE);
        strokePaint.setStrokeWidth(dp(1.6f));
        drawIBeamPaint(canvas, x, y, w, h, strokePaint);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
    }

    private static void drawIBeamPaint(Canvas canvas, float x, float y, float w, float h, Paint p) {
        canvas.drawLine(x, y - h, x, y + h, p);
        canvas.drawLine(x - w, y - h, x + w, y - h, p);
        canvas.drawLine(x - w, y + h, x + w, y + h, p);
    }

    private void drawCrosshair(Canvas canvas, float x, float y) {
        float r = dp(8);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(3.0f));
        canvas.drawLine(x - r, y, x + r, y, strokePaint);
        canvas.drawLine(x, y - r, x, y + r, strokePaint);
        strokePaint.setColor(Color.WHITE);
        strokePaint.setStrokeWidth(dp(1.5f));
        canvas.drawLine(x - r, y, x + r, y, strokePaint);
        canvas.drawLine(x, y - r, x, y + r, strokePaint);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
    }

    private void drawResizeLine(Canvas canvas, float x, float y, float dx, float dy) {
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(3.5f));
        canvas.drawLine(x - dx, y - dy, x + dx, y + dy, strokePaint);
        strokePaint.setColor(0xFF38BDF8);
        strokePaint.setStrokeWidth(dp(1.8f));
        canvas.drawLine(x - dx, y - dy, x + dx, y + dy, strokePaint);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
    }

    private void drawNotAllowed(Canvas canvas, float x, float y) {
        float r = dp(7);
        strokePaint.setColor(0xFFEF4444);
        strokePaint.setStrokeWidth(dp(2.2f));
        canvas.drawCircle(x, y, r, strokePaint);
        canvas.drawLine(x - r * 0.7f, y - r * 0.7f, x + r * 0.7f, y + r * 0.7f, strokePaint);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
    }

    private void drawCenterReticle(Canvas canvas, float cx, float cy) {
        float gap = dp(3);
        float len = dp(7);
        strokePaint.setColor(0x99FFFFFF);
        strokePaint.setStrokeWidth(dp(1.5f));
        canvas.drawLine(cx - gap - len, cy, cx - gap, cy, strokePaint);
        canvas.drawLine(cx + gap, cy, cx + gap + len, cy, strokePaint);
        canvas.drawLine(cx, cy - gap - len, cx, cy - gap, strokePaint);
        canvas.drawLine(cx, cy + gap, cx, cy + gap + len, strokePaint);
        strokePaint.setColor(0xFF0F172A);
        strokePaint.setStrokeWidth(dp(2.0f));
    }

    private float dp(float v) {
        return v * getResources().getDisplayMetrics().density;
    }
}
