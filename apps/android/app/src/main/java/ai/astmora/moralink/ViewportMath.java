package ai.astmora.moralink;

public final class ViewportMath {
    public static final float MIN_SCALE = 1.0f;
    public static final float MAX_SCALE = 4.0f;

    /** 完整适应（保留原始比例，不裁剪） */
    public static final int FIT_CONTAIN = 0;
    /** 裁边满屏（等比放大消除黑边，可双指平移查看边缘） */
    public static final int FIT_COVER = 1;
    /** 拉伸铺满（铺满全屏，无黑边无裁剪） */
    public static final int FIT_STRETCH = 2;

    private ViewportMath() {}

    public static int[] computeEncodeDims(int physW, int physH, int maxLongEdge) {
        int pw = Math.max(128, physW);
        int ph = Math.max(128, physH);
        int maxEdge = Math.max(128, maxLongEdge);
        int longEdge = Math.max(pw, ph);

        int scaledW;
        int scaledH;
        if (longEdge > maxEdge) {
            scaledW = (int) ((pw * (long) maxEdge + longEdge / 2L) / longEdge);
            scaledH = (int) ((ph * (long) maxEdge + longEdge / 2L) / longEdge);
        } else {
            scaledW = pw;
            scaledH = ph;
        }
        return new int[] { align16(scaledW), align16(scaledH) };
    }

    /**
     * 按手机屏幕容器尺寸计算对齐到偶数像素的远端自适应分辨率（与桌面端 align_remote_resolution 对齐）。
     */
    public static int[] computeAutoResolution(int viewW, int viewH) {
        if (viewW < 320 || viewH < 240) {
            return null;
        }
        int w = viewW;
        int h = viewH;
        int longEdge = Math.max(w, h);
        if (longEdge > 2560) {
            w = (int) Math.round(w * (2560.0 / longEdge));
            h = (int) Math.round(h * (2560.0 / longEdge));
        }
        w = Math.max(640, Math.min(3840, w)) & ~1;
        h = Math.max(480, Math.min(2160, h)) & ~1;
        return new int[] { w, h };
    }

    private static int align16(int v) {
        int rounded = ((v + 8) / 16) * 16;
        return Math.max(128, Math.min(65520, rounded));
    }

    /**
     * 计算视频内容在容器内的等比居中矩形 `[left, top, width, height]`（完整适应模式）。
     */
    public static int[] fitLetterbox(int containerW, int containerH, int contentW, int contentH) {
        return computeBaseRect(containerW, containerH, contentW, contentH, FIT_CONTAIN);
    }

    /**
     * 根据画面填充模式计算基础渲染矩形 `[left, top, width, height]`：
     * - `FIT_CONTAIN`: 等比完整适应（保留比例）
     * - `FIT_COVER`: 等比裁边满屏（消除黑边，宽高至少一边超出或等于容器）
     * - `FIT_STRETCH`: 铺满整个容器（无黑边无裁剪）
     */
    public static int[] computeBaseRect(
            int containerW, int containerH, int contentW, int contentH, int fitMode) {
        if (containerW <= 0 || containerH <= 0 || contentW <= 0 || contentH <= 0) {
            return new int[] { 0, 0, Math.max(0, containerW), Math.max(0, containerH) };
        }
        if (fitMode == FIT_STRETCH) {
            return new int[] { 0, 0, containerW, containerH };
        }
        long cwXh = (long) containerW * contentH;
        long chXw = (long) containerH * contentW;
        if (fitMode == FIT_COVER) {
            if (cwXh >= chXw) {
                int drawW = containerW;
                int drawH = (int) Math.max(containerH, ((long) containerW * contentH + contentW / 2L) / contentW);
                drawH = Math.max(1, drawH);
                int top = (containerH - drawH) / 2;
                return new int[] { 0, top, drawW, drawH };
            } else {
                int drawH = containerH;
                int drawW = (int) Math.max(containerW, ((long) containerH * contentW + contentH / 2L) / contentH);
                drawW = Math.max(1, drawW);
                int left = (containerW - drawW) / 2;
                return new int[] { left, 0, drawW, drawH };
            }
        }
        // FIT_CONTAIN
        if (cwXh >= chXw) {
            int drawH = containerH;
            int drawW = (int) Math.min(containerW, ((long) containerH * contentW + contentH / 2L) / contentH);
            drawW = Math.max(1, drawW);
            int left = (containerW - drawW) / 2;
            return new int[] { left, 0, drawW, drawH };
        } else {
            int drawW = containerW;
            int drawH = (int) Math.min(containerH, ((long) containerW * contentH + contentW / 2L) / contentW);
            drawH = Math.max(1, drawH);
            int top = (containerH - drawH) / 2;
            return new int[] { 0, top, drawW, drawH };
        }
    }

    /**
     * 钳制缩放和平移偏移，保证画布边缘不脱离视口；在 `FIT_COVER` 下即使 1.0x 也允许平移超出边缘。
     * 返回 `[scale, panX, panY]`。
     */
    public static float[] clampPan(
            float scale,
            float panX,
            float panY,
            int containerW,
            int containerH,
            int baseVideoW,
            int baseVideoH) {
        float s = Math.max(MIN_SCALE, Math.min(MAX_SCALE, Float.isFinite(scale) ? scale : 1.0f));
        if (containerW <= 0 || containerH <= 0 || baseVideoW <= 0 || baseVideoH <= 0) {
            return new float[] { s <= 1.001f ? 1.0f : s, 0f, 0f };
        }
        float maxPanX = Math.max(0f, (baseVideoW * s - containerW) * 0.5f);
        float maxPanY = Math.max(0f, (baseVideoH * s - containerH) * 0.5f);
        if (s <= 1.001f && maxPanX <= 0.5f && maxPanY <= 0.5f) {
            return new float[] { 1.0f, 0f, 0f };
        }
        float finalScale = s <= 1.001f ? 1.0f : s;
        float cx = Math.max(-maxPanX, Math.min(maxPanX, Float.isFinite(panX) ? panX : 0f));
        float cy = Math.max(-maxPanY, Math.min(maxPanY, Float.isFinite(panY) ? panY : 0f));
        return new float[] { finalScale, cx, cy };
    }

    /**
     * 围绕焦点 `(focus0 -> focus1)` 缩放，返回钳制后的 `[scale, panX, panY]`。
     */
    public static float[] zoomAroundPoint(
            float oldScale,
            float oldPanX,
            float oldPanY,
            float targetScale,
            float focusX0,
            float focusY0,
            float focusX1,
            float focusY1,
            int containerW,
            int containerH,
            int baseVideoW,
            int baseVideoH) {
        float s0 = Math.max(MIN_SCALE, Math.min(MAX_SCALE, oldScale));
        float s1 = Math.max(MIN_SCALE, Math.min(MAX_SCALE, targetScale));
        float cx = containerW * 0.5f;
        float cy = containerH * 0.5f;
        float ratio = s1 / s0;
        float nextPanX = focusX1 - cx - (focusX0 - cx - oldPanX) * ratio;
        float nextPanY = focusY1 - cy - (focusY0 - cy - oldPanY) * ratio;
        return clampPan(s1, nextPanX, nextPanY, containerW, containerH, baseVideoW, baseVideoH);
    }

    /**
     * 将视图触控点映射为 `0..65535` 归一化坐标；落在黑边区域返回 `null`。
     */
    public static int[] touchToNormalized(
            float tx, float ty, int containerW, int containerH, int videoW, int videoH) {
        return zoomedTouchToNormalized(tx, ty, containerW, containerH, videoW, videoH, 1.0f, 0f, 0f, FIT_CONTAIN);
    }

    public static int[] zoomedTouchToNormalized(
            float tx,
            float ty,
            int containerW,
            int containerH,
            int videoW,
            int videoH,
            float scale,
            float panX,
            float panY) {
        return zoomedTouchToNormalized(
                tx, ty, containerW, containerH, videoW, videoH, scale, panX, panY, FIT_CONTAIN);
    }

    /**
     * 在缩放、平移与指定填充模式 `(scale, panX, panY, fitMode)` 下，将容器坐标 `(tx, ty)` 反算为 `0..65535` 归一化坐标。
     */
    public static int[] zoomedTouchToNormalized(
            float tx,
            float ty,
            int containerW,
            int containerH,
            int videoW,
            int videoH,
            float scale,
            float panX,
            float panY,
            int fitMode) {
        if (Float.isNaN(tx) || Float.isNaN(ty) || Float.isInfinite(tx) || Float.isInfinite(ty)) {
            return null;
        }
        int[] rect = computeBaseRect(containerW, containerH, videoW, videoH, fitMode);
        int drawW = rect[2];
        int drawH = rect[3];
        if (drawW <= 0 || drawH <= 0) {
            return null;
        }
        float s = Math.max(MIN_SCALE, scale);
        float rx = drawW * 0.5f + (tx - containerW * 0.5f - panX) / s;
        float ry = drawH * 0.5f + (ty - containerH * 0.5f - panY) / s;
        if (rx < 0f || ry < 0f || rx >= drawW || ry >= drawH) {
            return null;
        }
        int nx = drawW <= 1 ? 0 : Math.round(clamp01(rx / (drawW - 1)) * 65535f);
        int ny = drawH <= 1 ? 0 : Math.round(clamp01(ry / (drawH - 1)) * 65535f);
        return new int[] { nx, ny };
    }

    public static float[] normalizedToContainer(
            int normX,
            int normY,
            int containerW,
            int containerH,
            int videoW,
            int videoH,
            float scale,
            float panX,
            float panY) {
        return normalizedToContainer(
                normX, normY, containerW, containerH, videoW, videoH, scale, panX, panY, FIT_CONTAIN);
    }

    /**
     * 将 `0..65535` 归一化虚拟光标坐标映射回当前容器坐标系 `[px, py]`（用于绘制叠加光标）。
     */
    public static float[] normalizedToContainer(
            int normX,
            int normY,
            int containerW,
            int containerH,
            int videoW,
            int videoH,
            float scale,
            float panX,
            float panY,
            int fitMode) {
        int[] rect = computeBaseRect(containerW, containerH, videoW, videoH, fitMode);
        int drawW = rect[2];
        int drawH = rect[3];
        float u = Math.max(0, Math.min(65535, normX)) / 65535f;
        float v = Math.max(0, Math.min(65535, normY)) / 65535f;
        float localX = u * Math.max(0, drawW - 1);
        float localY = v * Math.max(0, drawH - 1);
        float s = Math.max(MIN_SCALE, scale);
        float rx = containerW * 0.5f + panX + (localX - drawW * 0.5f) * s;
        float ry = containerH * 0.5f + panY + (localY - drawH * 0.5f) * s;
        return new float[] { rx, ry };
    }

    private static float clamp01(float v) {
        return Math.max(0f, Math.min(1f, v));
    }
}
