package ai.astmora.moralink;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.util.Log;
import com.google.mlkit.vision.common.InputImage;
import com.google.mlkit.vision.text.Text;
import com.google.mlkit.vision.text.TextRecognition;
import com.google.mlkit.vision.text.TextRecognizer;
import com.google.mlkit.vision.text.chinese.ChineseTextRecognizerOptions;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * 端侧离线 ML Kit 中文 OCR + 无障碍可点击目标空间对齐器（迁自 AstmoraDeviceExecutor）。
 */
final class MoraOcrHelper {
    private static final String TAG = "MoraOcrHelper";
    private static final Object RECOGNIZER_LOCK = new Object();
    private static volatile TextRecognizer sharedRecognizer;

    private MoraOcrHelper() {}

    private static TextRecognizer getOrCreateRecognizer() {
        TextRecognizer existing = sharedRecognizer;
        if (existing != null) {
            return existing;
        }
        synchronized (RECOGNIZER_LOCK) {
            if (sharedRecognizer == null) {
                sharedRecognizer = TextRecognition.getClient(
                        new ChineseTextRecognizerOptions.Builder().build());
            }
            return sharedRecognizer;
        }
    }

    /**
     * 对 Bitmap 执行离线中文 OCR，并将每行文字的坐标直接映射到目标屏幕坐标系（screenW x screenH）。
     */
    static JSONObject recognizeBitmapSync(Bitmap bitmap, int screenW, int screenH, long timeoutMs) {
        if (bitmap == null || bitmap.isRecycled() || bitmap.getWidth() < 4 || bitmap.getHeight() < 4) {
            return null;
        }
        int origW = bitmap.getWidth();
        int origH = bitmap.getHeight();
        int targetW = screenW > 0 ? screenW : origW;
        int targetH = screenH > 0 ? screenH : origH;

        Bitmap input;
        boolean ownsInput = false;
        float longEdge = Math.max(origW, origH);
        float inputScale = Math.min(1.0f, 1280.0f / longEdge);
        try {
            if (inputScale < 0.999f) {
                input = Bitmap.createScaledBitmap(
                        bitmap,
                        Math.max(2, Math.round(origW * inputScale)),
                        Math.max(2, Math.round(origH * inputScale)),
                        true);
                ownsInput = (input != bitmap);
            } else if (bitmap.getConfig() == Bitmap.Config.ARGB_8888) {
                input = bitmap;
                ownsInput = false;
            } else {
                input = bitmap.copy(Bitmap.Config.ARGB_8888, false);
                ownsInput = true;
            }
        } catch (Throwable t) {
            Log.w(TAG, "OCR bitmap prepare failed: " + t.getMessage());
            return null;
        }
        if (input == null) {
            return null;
        }

        final float scaleX = targetW / (float) Math.max(1, input.getWidth());
        final float scaleY = targetH / (float) Math.max(1, input.getHeight());
        final CountDownLatch latch = new CountDownLatch(1);
        final AtomicReference<JSONObject> resultRef = new AtomicReference<>(null);
        final Bitmap ownedRef = ownsInput ? input : null;

        try {
            TextRecognizer recognizer = getOrCreateRecognizer();
            recognizer.process(InputImage.fromBitmap(input, 0))
                    .addOnSuccessListener(text -> {
                        try {
                            resultRef.set(buildOcrResult(text, scaleX, scaleY));
                        } catch (Throwable ignored) {
                        } finally {
                            if (ownedRef != null && !ownedRef.isRecycled()) {
                                ownedRef.recycle();
                            }
                            latch.countDown();
                        }
                    })
                    .addOnFailureListener(err -> {
                        Log.w(TAG, "ML Kit OCR failed: " + err.getMessage());
                        if (ownedRef != null && !ownedRef.isRecycled()) {
                            ownedRef.recycle();
                        }
                        latch.countDown();
                    });
            latch.await(Math.max(500L, timeoutMs), TimeUnit.MILLISECONDS);
        } catch (Throwable t) {
            Log.w(TAG, "ML Kit OCR threw: " + t.getMessage());
            if (ownedRef != null && !ownedRef.isRecycled()) {
                ownedRef.recycle();
            }
        }
        return resultRef.get();
    }

    private static JSONObject buildOcrResult(Text text, float scaleX, float scaleY) throws Exception {
        JSONArray lines = new JSONArray();
        StringBuilder joined = new StringBuilder();
        for (Text.TextBlock block : text.getTextBlocks()) {
            for (Text.Line line : block.getLines()) {
                String value = line.getText() == null ? "" : line.getText().trim();
                if (value.isEmpty()) {
                    continue;
                }
                Rect raw = line.getBoundingBox();
                int left = raw == null ? 0 : Math.round(raw.left * scaleX);
                int top = raw == null ? 0 : Math.round(raw.top * scaleY);
                int right = raw == null ? 1 : Math.round(raw.right * scaleX);
                int bottom = raw == null ? 1 : Math.round(raw.bottom * scaleY);
                int width = Math.max(1, right - left);
                int height = Math.max(1, bottom - top);

                JSONObject bounds = new JSONObject();
                bounds.put("left", left);
                bounds.put("top", top);
                bounds.put("width", width);
                bounds.put("height", height);

                JSONObject item = new JSONObject();
                item.put("text", value);
                item.put("bounds", bounds);
                lines.put(item);

                if (joined.length() > 0) {
                    joined.append('\n');
                }
                joined.append(value);
            }
        }
        JSONObject out = new JSONObject();
        out.put("text", joined.toString());
        out.put("lineCount", lines.length());
        out.put("lines", lines);
        return out;
    }

    static void attachScreenLines(
            JSONObject screenResult,
            JSONObject recognition,
            int lineLimit) throws Exception {
        JSONArray targets = screenResult.optJSONArray("targets");
        if (targets == null) {
            targets = new JSONArray();
        }
        JSONArray recognized = recognition == null ? new JSONArray() : recognition.optJSONArray("lines");
        if (recognized == null) {
            recognized = new JSONArray();
        }
        JSONArray lines = new JSONArray();
        StringBuilder joined = new StringBuilder();
        int cap = Math.max(1, Math.min(300, lineLimit));

        int screenW = Math.max(1, screenResult.optInt("screenWidth", 1080));
        int screenH = Math.max(1, screenResult.optInt("screenHeight", 2400));
        long screenArea = (long) screenW * (long) screenH;

        for (int i = 0; i < recognized.length() && i < cap; i++) {
            JSONObject source = recognized.optJSONObject(i);
            JSONObject sb = source == null ? null : source.optJSONObject("bounds");
            String text = source == null ? "" : source.optString("text", "").trim();
            if (sb == null || text.isEmpty()) {
                continue;
            }
            int left = sb.optInt("left", 0);
            int top = sb.optInt("top", 0);
            int width = Math.max(1, sb.optInt("width", 1));
            int height = Math.max(1, sb.optInt("height", 1));
            int cx = left + width / 2;
            int cy = top + height / 2;
            long lineArea = (long) width * (long) height;

            JSONObject matched = bestTargetForLine(
                    targets, left, top, left + width, top + height, cx, cy, screenW, screenH, screenArea);
            JSONObject line = new JSONObject();
            line.put("text", text);
            line.put("bounds", sb);
            JSONObject center = new JSONObject();
            center.put("x", cx);
            center.put("y", cy);
            line.put("center", center);
            if (matched != null) {
                line.put("target", matched.optString("target", ""));
                boolean clickable = matched.optBoolean("clickable", false);
                line.put("clickable", clickable);
                JSONObject tb = matched.optJSONObject("bounds");
                JSONObject tc = matched.optJSONObject("center");
                long tArea = tb == null
                        ? screenArea
                        : (long) Math.max(1, tb.optInt("width", 1)) * (long) Math.max(1, tb.optInt("height", 1));
                boolean containerTooBroad = tArea > (screenArea * 30L) / 100L || tArea > lineArea * 18L;
                if (clickable && tc != null && !containerTooBroad) {
                    line.put("actionCenter", tc);
                } else {
                    line.put("actionCenter", center);
                }
            } else {
                line.put("actionCenter", center);
            }
            lines.put(line);
            if (joined.length() > 0) {
                joined.append('\n');
            }
            joined.append(text);
        }

        screenResult.put("lines", lines);
        screenResult.put("lineCount", lines.length());
        screenResult.put("ocrText", joined.toString());
        screenResult.put("ocrTruncated", recognized.length() > cap);
    }

    private static JSONObject bestTargetForLine(
            JSONArray targets,
            int left,
            int top,
            int right,
            int bottom,
            int cx,
            int cy,
            int screenW,
            int screenH,
            long screenArea) {
        long lineArea = Math.max(1L, (long) (right - left) * (long) (bottom - top));
        JSONObject best = null;
        long bestScore = Long.MIN_VALUE;
        for (int i = 0; i < targets.length(); i++) {
            JSONObject t = targets.optJSONObject(i);
            JSONObject b = t == null ? null : t.optJSONObject("bounds");
            if (t == null || b == null) {
                continue;
            }
            int tl = b.optInt("left", 0);
            int tt = b.optInt("top", 0);
            int tw = Math.max(1, b.optInt("width", 1));
            int th = Math.max(1, b.optInt("height", 1));
            int tr = tl + tw;
            int tb = tt + th;
            long tArea = (long) tw * (long) th;

            // Reject full-screen or huge scrolling container backdrops so text lines don't snap to screen center.
            boolean giantContainer = tArea > (screenArea * 45L) / 100L
                    || (tw > (screenW * 88) / 100 && th > (screenH * 38) / 100);
            if (giantContainer) {
                continue;
            }

            int ol = Math.max(left, tl);
            int ot = Math.max(top, tt);
            int or = Math.min(right, tr);
            int ob = Math.min(bottom, tb);
            long overlap = Math.max(0, or - ol) * (long) Math.max(0, ob - ot);
            if (overlap <= 0) {
                continue;
            }
            long coveragePermille = (overlap * 1000L) / lineArea;
            if (coveragePermille < 250L) {
                continue;
            }

            JSONObject center = t.optJSONObject("center");
            int tcx = center == null ? (tl + tr) / 2 : center.optInt("x", (tl + tr) / 2);
            int tcy = center == null ? (tt + tb) / 2 : center.optInt("y", (tt + tb) / 2);
            long dist = Math.abs(tcx - cx) + Math.abs(tcy - cy);
            boolean clickable = t.optBoolean("clickable", false);
            long clickBonus = clickable ? 2_000_000L : 0L;
            // Tightly-fitted widgets win over broad wrapper containers.
            long areaPenalty = (tArea * 400_000L) / Math.max(1L, screenArea);
            long score = clickBonus + coveragePermille * 500L - areaPenalty - dist * 20L;
            if (score > bestScore) {
                bestScore = score;
                best = t;
            }
        }
        return best;
    }
}
