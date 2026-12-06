package ai.astmora.moralink;

import static org.junit.Assert.*;
import org.junit.Test;

public class ViewportMathTest {
    @Test
    public void computeEncodeDimsAlignsTo16WithoutUpscaling() {
        assertArrayEquals(new int[] { 720, 1600 }, ViewportMath.computeEncodeDims(1080, 2400, 1600));
        assertArrayEquals(new int[] { 1600, 720 }, ViewportMath.computeEncodeDims(2400, 1080, 1600));
        assertArrayEquals(new int[] { 720, 1280 }, ViewportMath.computeEncodeDims(720, 1280, 1600));
    }

    @Test
    public void letterboxRejectsBlackBarsAndMapsCorners() {
        int[] box = ViewportMath.fitLetterbox(1080, 2400, 1920, 1080);
        assertEquals(0, box[0]);
        assertEquals(896, box[1]);
        assertEquals(1080, box[2]);
        assertEquals(608, box[3]);

        assertNull(ViewportMath.touchToNormalized(540f, 100f, 1080, 2400, 1920, 1080));
        assertNull(ViewportMath.touchToNormalized(540f, 2000f, 1080, 2400, 1920, 1080));

        int[] topLeft = ViewportMath.touchToNormalized(0f, 896f, 1080, 2400, 1920, 1080);
        assertNotNull(topLeft);
        assertArrayEquals(new int[] { 0, 0 }, topLeft);

        int[] bottomRight = ViewportMath.touchToNormalized(1079f, 896f + 607f, 1080, 2400, 1920, 1080);
        assertNotNull(bottomRight);
        assertArrayEquals(new int[] { 65535, 65535 }, bottomRight);
    }

    @Test
    public void zoomedPanClampsAndInvertsCoordinates() {
        // 1920x1080 内容放在 1000x1000 容器内 -> 基础绘制 1000x563，缩放 2.0x -> 2000x1126
        float[] clamped = ViewportMath.clampPan(2.0f, 5000f, -5000f, 1000, 1000, 1000, 563);
        assertEquals(2.0f, clamped[0], 0.001f);
        assertEquals(500f, clamped[1], 0.5f);
        assertEquals(-63f, clamped[2], 0.5f);

        // 围绕屏幕中心放大 2 倍后，屏幕中心仍指向视频中心 (~32768, ~32768)
        int[] center = ViewportMath.zoomedTouchToNormalized(
                500f, 500f, 1000, 1000, 1920, 1080, 2.0f, 0f, 0f);
        assertNotNull(center);
        assertTrue(Math.abs(center[0] - 32768) <= 64);
        assertTrue(Math.abs(center[1] - 32768) <= 128);

        // 带平移量后，视频坐标与容器坐标互逆
        float[] pos = ViewportMath.normalizedToContainer(32768, 32768, 1000, 1000, 1920, 1080, 2.0f, 120f, -40f);
        int[] back = ViewportMath.zoomedTouchToNormalized(
                pos[0], pos[1], 1000, 1000, 1920, 1080, 2.0f, 120f, -40f);
        assertNotNull(back);
        assertTrue(Math.abs(back[0] - 32768) <= 80);
        assertTrue(Math.abs(back[1] - 32768) <= 140);
    }

    @Test
    public void autoResolutionAlignsEvenAndCapsTo2560() {
        assertNull(ViewportMath.computeAutoResolution(200, 200));
        assertArrayEquals(new int[] { 2400, 1080 }, ViewportMath.computeAutoResolution(2400, 1080));
        int[] capped = ViewportMath.computeAutoResolution(3200, 1440);
        assertNotNull(capped);
        assertEquals(2560, capped[0]);
        assertEquals(0, capped[1] % 2);
    }

    @Test
    public void coverAndStretchModesEliminateBlackBarsAndMapAccurately() {
        // 16:9 desktop (1920x1080) inside 2400x1080 phone landscape
        int[] cover = ViewportMath.computeBaseRect(2400, 1080, 1920, 1080, ViewportMath.FIT_COVER);
        assertEquals(2400, cover[2]);
        assertEquals(1350, cover[3]);
        assertEquals(0, cover[0]);
        assertEquals(-135, cover[1]);

        // Cover mode allows vertical panning even at scale == 1.0f (+/- 135px)
        float[] clamped = ViewportMath.clampPan(1.0f, 500f, 500f, 2400, 1080, cover[2], cover[3]);
        assertEquals(0f, clamped[1], 0.01f);
        assertEquals(135f, clamped[2], 0.5f);

        // Top-left touch (0, 0) in Cover maps to (0, 135/1350 = 10% = ~6554)
        int[] tl = ViewportMath.zoomedTouchToNormalized(
                0f, 0f, 2400, 1080, 1920, 1080, 1.0f, 0f, 0f, ViewportMath.FIT_COVER);
        assertNotNull(tl);
        assertEquals(0, tl[0]);
        assertTrue(Math.abs(tl[1] - 6554) <= 64);

        // Stretch fills exact 2400x1080 with corners at (0,0) and (65535,65535)
        int[] stretch = ViewportMath.computeBaseRect(2400, 1080, 1920, 1080, ViewportMath.FIT_STRETCH);
        assertArrayEquals(new int[] { 0, 0, 2400, 1080 }, stretch);
        int[] br = ViewportMath.zoomedTouchToNormalized(
                2399f, 1079f, 2400, 1080, 1920, 1080, 1.0f, 0f, 0f, ViewportMath.FIT_STRETCH);
        assertNotNull(br);
        assertTrue(br[0] >= 65450 && br[1] >= 65450);
    }
}
