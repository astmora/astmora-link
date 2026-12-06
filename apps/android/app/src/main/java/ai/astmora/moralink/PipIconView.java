package ai.astmora.moralink;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.view.View;

/**
 * 轻量矢量图标绘制控件（基于 24×24 归一化坐标系，适配任意高 DPI 屏幕无锯齿）：
 * 供悬浮小窗顶部快捷按钮、侧边功能坞与贴边侧条复用，零外部依赖。
 */
final class PipIconView extends View {
    static final int ICON_VOLUME_ON = 1;
    static final int ICON_VOLUME_OFF = 2;
    static final int ICON_MORE = 3;
    static final int ICON_CLOSE = 4;
    static final int ICON_BACK = 5;
    static final int ICON_EXPAND_MAIN = 6;
    static final int ICON_DOCK_LEFT = 7;
    static final int ICON_DOCK_RIGHT = 8;
    static final int ICON_TOUCH = 9;
    static final int ICON_EYE = 10;
    static final int ICON_FILL_CROP = 11;
    static final int ICON_FIT_FULL = 12;
    static final int ICON_CHEVRON_LEFT = 13;
    static final int ICON_CHEVRON_RIGHT = 14;

    private final Paint strokePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path path = new Path();
    private final RectF arcRect = new RectF();

    private int iconType;
    private int tintColor;
    private float strokeRatio = 2.0f;

    PipIconView(Context ctx, int iconType, int tintColor) {
        super(ctx);
        this.iconType = iconType;
        this.tintColor = tintColor;
        strokePaint.setStyle(Paint.Style.STROKE);
        strokePaint.setStrokeCap(Paint.Cap.ROUND);
        strokePaint.setStrokeJoin(Paint.Join.ROUND);
        fillPaint.setStyle(Paint.Style.FILL);
    }

    void setIcon(int iconType, int tintColor) {
        if (this.iconType == iconType && this.tintColor == tintColor) {
            return;
        }
        this.iconType = iconType;
        this.tintColor = tintColor;
        invalidate();
    }

    void setTintColor(int tintColor) {
        if (this.tintColor == tintColor) {
            return;
        }
        this.tintColor = tintColor;
        invalidate();
    }

    void setStrokeRatio(float ratio) {
        this.strokeRatio = ratio;
        invalidate();
    }

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        float w = getWidth() - getPaddingLeft() - getPaddingRight();
        float h = getHeight() - getPaddingTop() - getPaddingBottom();
        float size = Math.min(w, h);
        if (size <= 1f) {
            return;
        }
        float ox = getPaddingLeft() + (w - size) * 0.5f;
        float oy = getPaddingTop() + (h - size) * 0.5f;
        float u = size / 24f;

        strokePaint.setColor(tintColor);
        strokePaint.setStrokeWidth(Math.max(1.5f, strokeRatio * u));
        fillPaint.setColor(tintColor);

        canvas.save();
        canvas.translate(ox, oy);
        switch (iconType) {
            case ICON_VOLUME_ON:
                drawSpeakerBody(canvas, u, false);
                arcRect.set(11.5f * u, 8.2f * u, 18.0f * u, 15.8f * u);
                canvas.drawArc(arcRect, -48f, 96f, false, strokePaint);
                arcRect.set(12.2f * u, 5.2f * u, 21.4f * u, 18.8f * u);
                canvas.drawArc(arcRect, -46f, 92f, false, strokePaint);
                break;

            case ICON_VOLUME_OFF:
                drawSpeakerBody(canvas, u, true);
                canvas.drawLine(15.6f * u, 9.4f * u, 20.6f * u, 14.6f * u, strokePaint);
                canvas.drawLine(20.6f * u, 9.4f * u, 15.6f * u, 14.6f * u, strokePaint);
                break;

            case ICON_MORE:
                canvas.drawCircle(6.0f * u, 12.0f * u, 1.85f * u, fillPaint);
                canvas.drawCircle(12.0f * u, 12.0f * u, 1.85f * u, fillPaint);
                canvas.drawCircle(18.0f * u, 12.0f * u, 1.85f * u, fillPaint);
                break;

            case ICON_CLOSE:
                canvas.drawLine(6.6f * u, 6.6f * u, 17.4f * u, 17.4f * u, strokePaint);
                canvas.drawLine(17.4f * u, 6.6f * u, 6.6f * u, 17.4f * u, strokePaint);
                break;

            case ICON_BACK:
                path.reset();
                path.moveTo(14.8f * u, 5.8f * u);
                path.lineTo(8.4f * u, 12.0f * u);
                path.lineTo(14.8f * u, 18.2f * u);
                canvas.drawPath(path, strokePaint);
                break;

            case ICON_EXPAND_MAIN:
                // Top-right outward arrow
                path.reset();
                path.moveTo(13.8f * u, 5.4f * u);
                path.lineTo(18.6f * u, 5.4f * u);
                path.lineTo(18.6f * u, 10.2f * u);
                canvas.drawPath(path, strokePaint);
                canvas.drawLine(18.3f * u, 5.7f * u, 13.4f * u, 10.6f * u, strokePaint);
                // Bottom-left outward arrow
                path.reset();
                path.moveTo(10.2f * u, 18.6f * u);
                path.lineTo(5.4f * u, 18.6f * u);
                path.lineTo(5.4f * u, 13.8f * u);
                canvas.drawPath(path, strokePaint);
                canvas.drawLine(5.7f * u, 18.3f * u, 10.6f * u, 13.4f * u, strokePaint);
                break;

            case ICON_DOCK_LEFT:
                // Vertical wall on left + arrow pointing left
                canvas.drawLine(5.2f * u, 5.8f * u, 5.2f * u, 18.2f * u, strokePaint);
                canvas.drawLine(18.8f * u, 12.0f * u, 9.4f * u, 12.0f * u, strokePaint);
                path.reset();
                path.moveTo(13.0f * u, 8.2f * u);
                path.lineTo(9.2f * u, 12.0f * u);
                path.lineTo(13.0f * u, 15.8f * u);
                canvas.drawPath(path, strokePaint);
                break;

            case ICON_DOCK_RIGHT:
                // Vertical wall on right + arrow pointing right
                canvas.drawLine(18.8f * u, 5.8f * u, 18.8f * u, 18.2f * u, strokePaint);
                canvas.drawLine(5.2f * u, 12.0f * u, 14.6f * u, 12.0f * u, strokePaint);
                path.reset();
                path.moveTo(11.0f * u, 8.2f * u);
                path.lineTo(14.8f * u, 12.0f * u);
                path.lineTo(11.0f * u, 15.8f * u);
                canvas.drawPath(path, strokePaint);
                break;

            case ICON_TOUCH:
                // Target dot + concentric ripple ring + pointer stem
                canvas.drawCircle(12.0f * u, 10.6f * u, 2.3f * u, fillPaint);
                canvas.drawCircle(12.0f * u, 10.6f * u, 5.6f * u, strokePaint);
                arcRect.set(3.2f * u, 1.8f * u, 20.8f * u, 19.4f * u);
                canvas.drawArc(arcRect, 205f, 130f, false, strokePaint);
                canvas.drawLine(12.0f * u, 16.4f * u, 12.0f * u, 19.6f * u, strokePaint);
                break;

            case ICON_EYE:
                path.reset();
                path.moveTo(3.4f * u, 12.0f * u);
                path.quadTo(12.0f * u, 4.6f * u, 20.6f * u, 12.0f * u);
                path.quadTo(12.0f * u, 19.4f * u, 3.4f * u, 12.0f * u);
                canvas.drawPath(path, strokePaint);
                canvas.drawCircle(12.0f * u, 12.0f * u, 2.7f * u, fillPaint);
                break;

            case ICON_FILL_CROP:
                // 4 corner crop-fill brackets
                drawCornerBracket(canvas, u, 5.0f, 5.0f, 1, 1);
                drawCornerBracket(canvas, u, 19.0f, 5.0f, -1, 1);
                drawCornerBracket(canvas, u, 5.0f, 19.0f, 1, -1);
                drawCornerBracket(canvas, u, 19.0f, 19.0f, -1, -1);
                arcRect.set(9.4f * u, 9.4f * u, 14.6f * u, 14.6f * u);
                canvas.drawRoundRect(arcRect, 1.4f * u, 1.4f * u, fillPaint);
                break;

            case ICON_FIT_FULL:
                // Outer rounded frame + inner full-screen rectangle
                arcRect.set(4.5f * u, 5.4f * u, 19.5f * u, 18.6f * u);
                canvas.drawRoundRect(arcRect, 2.6f * u, 2.6f * u, strokePaint);
                arcRect.set(8.8f * u, 8.2f * u, 15.2f * u, 15.8f * u);
                canvas.drawRoundRect(arcRect, 1.4f * u, 1.4f * u, fillPaint);
                break;

            case ICON_CHEVRON_LEFT:
                path.reset();
                path.moveTo(14.5f * u, 6.2f * u);
                path.lineTo(8.8f * u, 12.0f * u);
                path.lineTo(14.5f * u, 17.8f * u);
                canvas.drawPath(path, strokePaint);
                break;

            case ICON_CHEVRON_RIGHT:
                path.reset();
                path.moveTo(9.5f * u, 6.2f * u);
                path.lineTo(15.2f * u, 12.0f * u);
                path.lineTo(9.5f * u, 17.8f * u);
                canvas.drawPath(path, strokePaint);
                break;

            default:
                break;
        }
        canvas.restore();
    }

    private void drawSpeakerBody(Canvas canvas, float u, boolean compactLeft) {
        float shift = compactLeft ? -0.6f : 0f;
        path.reset();
        path.moveTo((4.2f + shift) * u, 9.4f * u);
        path.lineTo((7.6f + shift) * u, 9.4f * u);
        path.lineTo((12.4f + shift) * u, 5.8f * u);
        path.lineTo((12.4f + shift) * u, 18.2f * u);
        path.lineTo((7.6f + shift) * u, 14.6f * u);
        path.lineTo((4.2f + shift) * u, 14.6f * u);
        path.close();
        canvas.drawPath(path, strokePaint);
    }

    private void drawCornerBracket(Canvas canvas, float u, float x, float y, int dx, int dy) {
        float len = 4.2f;
        path.reset();
        path.moveTo((x + dx * len) * u, y * u);
        path.lineTo(x * u, y * u);
        path.lineTo(x * u, (y + dy * len) * u);
        canvas.drawPath(path, strokePaint);
    }
}
