package ai.astmora.moralink;

import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.graphics.Typeface;
import android.opengl.EGL14;
import android.opengl.EGLConfig;
import android.opengl.EGLContext;
import android.opengl.EGLDisplay;
import android.opengl.EGLExt;
import android.opengl.EGLSurface;
import android.opengl.GLES11Ext;
import android.opengl.GLES20;
import android.opengl.GLUtils;
import android.opengl.Matrix;
import android.os.Handler;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.nio.FloatBuffer;

/**
 * 基于 EGL14 + GLES20 的硬件编码输入端渲染器：
 * - 模式 A（External OES）：接收 VirtualDisplay 的 SurfaceTexture，可随时重绘最后一帧以解决静止画面零输出问题；
 * - 模式 B（2D 静态提示图）：将待机提示 Bitmap 上传至 GPU 纹理并渲染，规避高通 UBWC Surface.lockCanvas 不兼容问题。
 * 所有 EGL/GL 方法必须在同一编码线程上创建、调用与释放。
 */
final class EglSurfaceRenderer {
    private static final String VERTEX_SHADER =
            "uniform mat4 uTexMatrix;\n"
                    + "attribute vec4 aPosition;\n"
                    + "attribute vec4 aTexCoord;\n"
                    + "varying vec2 vTexCoord;\n"
                    + "void main() {\n"
                    + "    gl_Position = aPosition;\n"
                    + "    vTexCoord = (uTexMatrix * aTexCoord).xy;\n"
                    + "}\n";

    private static final String FRAGMENT_SHADER_OES =
            "#extension GL_OES_EGL_image_external : require\n"
                    + "precision mediump float;\n"
                    + "varying vec2 vTexCoord;\n"
                    + "uniform samplerExternalOES sTexture;\n"
                    + "void main() {\n"
                    + "    gl_FragColor = texture2D(sTexture, vTexCoord);\n"
                    + "}\n";

    private static final String FRAGMENT_SHADER_2D =
            "precision mediump float;\n"
                    + "varying vec2 vTexCoord;\n"
                    + "uniform sampler2D sTexture;\n"
                    + "void main() {\n"
                    + "    gl_FragColor = texture2D(sTexture, vTexCoord);\n"
                    + "}\n";

    private static final float[] QUAD_POSITIONS = {
        -1.0f, -1.0f,
         1.0f, -1.0f,
        -1.0f,  1.0f,
         1.0f,  1.0f,
    };

    // OES：配合 SurfaceTexture.getTransformMatrix 使用 OpenGL 标准左下角原点纹理坐标
    private static final float[] TEX_COORDS_OES = {
        0.0f, 0.0f,
        1.0f, 0.0f,
        0.0f, 1.0f,
        1.0f, 1.0f,
    };

    // 2D Bitmap：GLUtils.texImage2D 将位图顶行置于 t=0，翻转 V 使文字正立
    private static final float[] TEX_COORDS_2D = {
        0.0f, 1.0f,
        1.0f, 1.0f,
        0.0f, 0.0f,
        1.0f, 0.0f,
    };

    private final int width;
    private final int height;
    private final boolean externalMode;

    private EGLDisplay eglDisplay = EGL14.EGL_NO_DISPLAY;
    private EGLContext eglContext = EGL14.EGL_NO_CONTEXT;
    private EGLSurface eglSurface = EGL14.EGL_NO_SURFACE;

    private int programId = 0;
    private int aPositionLoc = -1;
    private int aTexCoordLoc = -1;
    private int uTexMatrixLoc = -1;
    private int textureId = 0;

    private final FloatBuffer posBuffer;
    private final FloatBuffer texBuffer;
    private final float[] texMatrix = new float[16];

    private SurfaceTexture surfaceTexture;
    private Surface captureSurface;

    private EglSurfaceRenderer(
            Surface encoderInputSurface,
            int width,
            int height,
            boolean externalMode,
            Handler stHandler,
            SurfaceTexture.OnFrameAvailableListener frameListener) {
        this.width = width;
        this.height = height;
        this.externalMode = externalMode;
        Matrix.setIdentityM(this.texMatrix, 0);

        this.posBuffer = toFloatBuffer(QUAD_POSITIONS);
        this.texBuffer = toFloatBuffer(externalMode ? TEX_COORDS_OES : TEX_COORDS_2D);

        try {
            initEgl(encoderInputSurface);
            initGl(stHandler, frameListener);
        } catch (Throwable t) {
            release();
            throw t;
        }
    }

    static EglSurfaceRenderer createForExternalCapture(
            Surface encoderInputSurface,
            int width,
            int height,
            Handler stHandler,
            SurfaceTexture.OnFrameAvailableListener frameListener) {
        return new EglSurfaceRenderer(encoderInputSurface, width, height, true, stHandler, frameListener);
    }

    static EglSurfaceRenderer createForBanner(Surface encoderInputSurface, int width, int height) {
        return new EglSurfaceRenderer(encoderInputSurface, width, height, false, null, null);
    }

    Surface getCaptureSurface() {
        return captureSurface;
    }

    void latchTexImage() {
        if (!externalMode || surfaceTexture == null) {
            return;
        }
        makeCurrent();
        surfaceTexture.updateTexImage();
        surfaceTexture.getTransformMatrix(texMatrix);
    }

    void drawExternalAndSwap(long presentationTimeNs) {
        if (!externalMode) {
            throw new IllegalStateException("Not in external capture mode");
        }
        drawAndSwapInternal(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, presentationTimeNs);
    }

    void drawBannerAndSwap(long presentationTimeNs) {
        if (externalMode) {
            throw new IllegalStateException("Not in 2D banner mode");
        }
        drawAndSwapInternal(GLES20.GL_TEXTURE_2D, presentationTimeNs);
    }

    void drawClearAndSwap(long presentationTimeNs) {
        makeCurrent();
        GLES20.glViewport(0, 0, width, height);
        GLES20.glClearColor(0.043f, 0.063f, 0.106f, 1.0f);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);
        EGLExt.eglPresentationTimeANDROID(eglDisplay, eglSurface, presentationTimeNs);
        if (!EGL14.eglSwapBuffers(eglDisplay, eglSurface)) {
            throw new IllegalStateException("eglSwapBuffers 失败: " + hexErr());
        }
    }

    /**
     * 在 EGL 渲染线程上将当前 OES 纹理直接缩放渲染到离屏 FBO 并读回 Bitmap（供虚拟屏截屏与 OCR）。
     */
    Bitmap captureExternalBitmap(int maxLongEdge) {
        if (!externalMode || textureId == 0 || width <= 0 || height <= 0) {
            return null;
        }
        makeCurrent();
        int edge = Math.max(128, Math.min(2400, maxLongEdge > 0 ? maxLongEdge : 960));
        float scale = Math.min(1.0f, edge / (float) Math.max(width, height));
        int outW = Math.max(2, Math.round(width * scale));
        int outH = Math.max(2, Math.round(height * scale));

        int[] fboIds = new int[1];
        int[] texIds = new int[1];
        GLES20.glGenFramebuffers(1, fboIds, 0);
        GLES20.glGenTextures(1, texIds, 0);
        try {
            GLES20.glBindTexture(GLES20.GL_TEXTURE_2D, texIds[0]);
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE);
            GLES20.glTexParameteri(GLES20.GL_TEXTURE_2D, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE);
            GLES20.glTexImage2D(
                    GLES20.GL_TEXTURE_2D, 0, GLES20.GL_RGBA, outW, outH, 0,
                    GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, null);

            GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, fboIds[0]);
            GLES20.glFramebufferTexture2D(
                    GLES20.GL_FRAMEBUFFER, GLES20.GL_COLOR_ATTACHMENT0,
                    GLES20.GL_TEXTURE_2D, texIds[0], 0);
            if (GLES20.glCheckFramebufferStatus(GLES20.GL_FRAMEBUFFER) != GLES20.GL_FRAMEBUFFER_COMPLETE) {
                return null;
            }

            GLES20.glViewport(0, 0, outW, outH);
            GLES20.glUseProgram(programId);
            GLES20.glUniformMatrix4fv(uTexMatrixLoc, 1, false, texMatrix, 0);
            GLES20.glActiveTexture(GLES20.GL_TEXTURE0);
            GLES20.glBindTexture(GLES11Ext.GL_TEXTURE_EXTERNAL_OES, textureId);

            posBuffer.position(0);
            GLES20.glEnableVertexAttribArray(aPositionLoc);
            GLES20.glVertexAttribPointer(aPositionLoc, 2, GLES20.GL_FLOAT, false, 0, posBuffer);

            texBuffer.position(0);
            GLES20.glEnableVertexAttribArray(aTexCoordLoc);
            GLES20.glVertexAttribPointer(aTexCoordLoc, 2, GLES20.GL_FLOAT, false, 0, texBuffer);

            GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);
            GLES20.glFinish();

            ByteBuffer raw = ByteBuffer.allocateDirect(outW * outH * 4).order(ByteOrder.nativeOrder());
            GLES20.glReadPixels(0, 0, outW, outH, GLES20.GL_RGBA, GLES20.GL_UNSIGNED_BYTE, raw);

            // GL 帧缓冲原点在左下角，按行翻转成 Android 正向 Bitmap
            byte[] src = new byte[outW * outH * 4];
            raw.rewind();
            raw.get(src);
            int rowBytes = outW * 4;
            byte[] flipped = new byte[src.length];
            for (int y = 0; y < outH; y++) {
                System.arraycopy(src, (outH - 1 - y) * rowBytes, flipped, y * rowBytes, rowBytes);
            }
            Bitmap bmp = Bitmap.createBitmap(outW, outH, Bitmap.Config.ARGB_8888);
            bmp.copyPixelsFromBuffer(ByteBuffer.wrap(flipped));
            return bmp;
        } catch (Throwable ignored) {
            return null;
        } finally {
            GLES20.glBindFramebuffer(GLES20.GL_FRAMEBUFFER, 0);
            GLES20.glDeleteTextures(1, texIds, 0);
            GLES20.glDeleteFramebuffers(1, fboIds, 0);
        }
    }

    void release() {
        if (captureSurface != null) {
            try { captureSurface.release(); } catch (Throwable ignored) {}
            captureSurface = null;
        }
        if (surfaceTexture != null) {
            try { surfaceTexture.setOnFrameAvailableListener(null); } catch (Throwable ignored) {}
            try { surfaceTexture.release(); } catch (Throwable ignored) {}
            surfaceTexture = null;
        }
        if (eglDisplay != EGL14.EGL_NO_DISPLAY && eglContext != EGL14.EGL_NO_CONTEXT && eglSurface != EGL14.EGL_NO_SURFACE) {
            try {
                if (EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)) {
                    if (textureId != 0) {
                        GLES20.glDeleteTextures(1, new int[] { textureId }, 0);
                        textureId = 0;
                    }
                    if (programId != 0) {
                        GLES20.glDeleteProgram(programId);
                        programId = 0;
                    }
                }
            } catch (Throwable ignored) {
            }
        }
        if (eglDisplay != EGL14.EGL_NO_DISPLAY) {
            EGL14.eglMakeCurrent(
                    eglDisplay, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT);
            if (eglSurface != EGL14.EGL_NO_SURFACE) {
                EGL14.eglDestroySurface(eglDisplay, eglSurface);
                eglSurface = EGL14.EGL_NO_SURFACE;
            }
            if (eglContext != EGL14.EGL_NO_CONTEXT) {
                EGL14.eglDestroyContext(eglDisplay, eglContext);
                eglContext = EGL14.EGL_NO_CONTEXT;
            }
            EGL14.eglReleaseThread();
            EGL14.eglTerminate(eglDisplay);
            eglDisplay = EGL14.EGL_NO_DISPLAY;
        }
    }

    private void initEgl(Surface encoderInputSurface) {
        if (encoderInputSurface == null || !encoderInputSurface.isValid()) {
            throw new IllegalArgumentException("无效编码输入 Surface");
        }
        eglDisplay = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY);
        if (eglDisplay == EGL14.EGL_NO_DISPLAY) {
            throw new IllegalStateException("eglGetDisplay 失败");
        }
        int[] version = new int[2];
        if (!EGL14.eglInitialize(eglDisplay, version, 0, version, 1)) {
            eglDisplay = EGL14.EGL_NO_DISPLAY;
            throw new IllegalStateException("eglInitialize 失败: " + hexErr());
        }

        int[] cfgAttribs = {
            EGL14.EGL_RED_SIZE, 8,
            EGL14.EGL_GREEN_SIZE, 8,
            EGL14.EGL_BLUE_SIZE, 8,
            EGL14.EGL_ALPHA_SIZE, 8,
            EGL14.EGL_RENDERABLE_TYPE, EGL14.EGL_OPENGL_ES2_BIT,
            EGLExt.EGL_RECORDABLE_ANDROID, 1,
            EGL14.EGL_NONE
        };
        EGLConfig[] configs = new EGLConfig[1];
        int[] numConfigs = new int[1];
        if (!EGL14.eglChooseConfig(eglDisplay, cfgAttribs, 0, configs, 0, configs.length, numConfigs, 0)
                || numConfigs[0] <= 0 || configs[0] == null) {
            throw new IllegalStateException("eglChooseConfig 失败: " + hexErr());
        }

        int[] ctxAttribs = {
            EGL14.EGL_CONTEXT_CLIENT_VERSION, 2,
            EGL14.EGL_NONE
        };
        eglContext = EGL14.eglCreateContext(eglDisplay, configs[0], EGL14.EGL_NO_CONTEXT, ctxAttribs, 0);
        if (eglContext == null || eglContext == EGL14.EGL_NO_CONTEXT) {
            throw new IllegalStateException("eglCreateContext 失败: " + hexErr());
        }

        int[] surfAttribs = { EGL14.EGL_NONE };
        eglSurface = EGL14.eglCreateWindowSurface(eglDisplay, configs[0], encoderInputSurface, surfAttribs, 0);
        if (eglSurface == null || eglSurface == EGL14.EGL_NO_SURFACE) {
            throw new IllegalStateException("eglCreateWindowSurface 失败: " + hexErr());
        }

        makeCurrent();
    }

    private void initGl(Handler stHandler, SurfaceTexture.OnFrameAvailableListener frameListener) {
        String fragSrc = externalMode ? FRAGMENT_SHADER_OES : FRAGMENT_SHADER_2D;
        programId = buildProgram(VERTEX_SHADER, fragSrc);
        aPositionLoc = GLES20.glGetAttribLocation(programId, "aPosition");
        aTexCoordLoc = GLES20.glGetAttribLocation(programId, "aTexCoord");
        uTexMatrixLoc = GLES20.glGetUniformLocation(programId, "uTexMatrix");
        if (aPositionLoc < 0 || aTexCoordLoc < 0 || uTexMatrixLoc < 0) {
            throw new IllegalStateException("GL shader attribute/uniform 缺失");
        }

        int target = externalMode ? GLES11Ext.GL_TEXTURE_EXTERNAL_OES : GLES20.GL_TEXTURE_2D;
        int[] texIds = new int[1];
        GLES20.glGenTextures(1, texIds, 0);
        textureId = texIds[0];
        if (textureId == 0) {
            throw new IllegalStateException("glGenTextures 失败: 0x" + Integer.toHexString(GLES20.glGetError()));
        }
        GLES20.glBindTexture(target, textureId);
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_MIN_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_MAG_FILTER, GLES20.GL_LINEAR);
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_WRAP_S, GLES20.GL_CLAMP_TO_EDGE);
        GLES20.glTexParameteri(target, GLES20.GL_TEXTURE_WRAP_T, GLES20.GL_CLAMP_TO_EDGE);

        if (externalMode) {
            surfaceTexture = new SurfaceTexture(textureId);
            surfaceTexture.setDefaultBufferSize(width, height);
            if (frameListener != null) {
                surfaceTexture.setOnFrameAvailableListener(frameListener, stHandler);
            }
            captureSurface = new Surface(surfaceTexture);
        } else {
            Bitmap bmp = renderStandbyBitmap(width, height);
            try {
                GLUtils.texImage2D(GLES20.GL_TEXTURE_2D, 0, bmp, 0);
            } finally {
                bmp.recycle();
            }
        }
    }

    private void makeCurrent() {
        if (!EGL14.eglMakeCurrent(eglDisplay, eglSurface, eglSurface, eglContext)) {
            throw new IllegalStateException("eglMakeCurrent 失败: " + hexErr());
        }
    }

    private void drawAndSwapInternal(int texTarget, long presentationTimeNs) {
        makeCurrent();
        GLES20.glViewport(0, 0, width, height);
        GLES20.glClearColor(0.043f, 0.063f, 0.106f, 1.0f);
        GLES20.glClear(GLES20.GL_COLOR_BUFFER_BIT);

        GLES20.glUseProgram(programId);
        GLES20.glActiveTexture(GLES20.GL_TEXTURE0);
        GLES20.glBindTexture(texTarget, textureId);

        GLES20.glUniformMatrix4fv(uTexMatrixLoc, 1, false, texMatrix, 0);

        posBuffer.position(0);
        GLES20.glEnableVertexAttribArray(aPositionLoc);
        GLES20.glVertexAttribPointer(aPositionLoc, 2, GLES20.GL_FLOAT, false, 0, posBuffer);

        texBuffer.position(0);
        GLES20.glEnableVertexAttribArray(aTexCoordLoc);
        GLES20.glVertexAttribPointer(aTexCoordLoc, 2, GLES20.GL_FLOAT, false, 0, texBuffer);

        GLES20.glDrawArrays(GLES20.GL_TRIANGLE_STRIP, 0, 4);

        GLES20.glDisableVertexAttribArray(aPositionLoc);
        GLES20.glDisableVertexAttribArray(aTexCoordLoc);
        GLES20.glBindTexture(texTarget, 0);

        EGLExt.eglPresentationTimeANDROID(eglDisplay, eglSurface, presentationTimeNs);
        if (!EGL14.eglSwapBuffers(eglDisplay, eglSurface)) {
            throw new IllegalStateException("eglSwapBuffers 失败: " + hexErr());
        }
    }

    private static Bitmap renderStandbyBitmap(int w, int h) {
        Bitmap bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888);
        Canvas canvas = new Canvas(bmp);
        canvas.drawColor(Color.rgb(11, 16, 27));

        float minSide = Math.min(w, h);
        float cardW = Math.min(w * 0.88f, minSide * 1.15f);
        float cardH = Math.max(h * 0.24f, minSide * 0.34f);
        float left = (w - cardW) * 0.5f;
        float top = (h - cardH) * 0.5f;
        RectF cardRect = new RectF(left, top, left + cardW, top + cardH);

        Paint cardPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        cardPaint.setColor(Color.rgb(19, 27, 46));
        canvas.drawRoundRect(cardRect, 24f, 24f, cardPaint);

        Paint borderPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        borderPaint.setStyle(Paint.Style.STROKE);
        borderPaint.setStrokeWidth(Math.max(2f, minSide * 0.004f));
        borderPaint.setColor(Color.rgb(56, 189, 248));
        canvas.drawRoundRect(cardRect, 24f, 24f, borderPaint);

        Paint titlePaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        titlePaint.setColor(Color.WHITE);
        titlePaint.setTypeface(Typeface.DEFAULT_BOLD);
        titlePaint.setTextAlign(Paint.Align.CENTER);
        titlePaint.setTextSize(Math.max(24f, minSide * 0.042f));
        canvas.drawText(
                "MoraLink · 等待手机端授权屏幕共享",
                w * 0.5f,
                top + cardH * 0.44f,
                titlePaint);

        Paint subPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
        subPaint.setColor(Color.rgb(148, 163, 184));
        subPaint.setTextAlign(Paint.Align.CENTER);
        subPaint.setTextSize(Math.max(18f, minSide * 0.030f));
        canvas.drawText(
                "请在手机弹窗点击「立即开始」",
                w * 0.5f,
                top + cardH * 0.68f,
                subPaint);

        return bmp;
    }

    private static int buildProgram(String vertSrc, String fragSrc) {
        int vs = compileShader(GLES20.GL_VERTEX_SHADER, vertSrc);
        int fs = 0;
        int prog = 0;
        try {
            fs = compileShader(GLES20.GL_FRAGMENT_SHADER, fragSrc);
            prog = GLES20.glCreateProgram();
            if (prog == 0) {
                throw new IllegalStateException("glCreateProgram 失败");
            }
            GLES20.glAttachShader(prog, vs);
            GLES20.glAttachShader(prog, fs);
            GLES20.glLinkProgram(prog);
            int[] linked = new int[1];
            GLES20.glGetProgramiv(prog, GLES20.GL_LINK_STATUS, linked, 0);
            if (linked[0] != GLES20.GL_TRUE) {
                String log = GLES20.glGetProgramInfoLog(prog);
                GLES20.glDeleteProgram(prog);
                prog = 0;
                throw new IllegalStateException("glLinkProgram 失败: " + log);
            }
            return prog;
        } catch (Throwable t) {
            if (prog != 0) GLES20.glDeleteProgram(prog);
            throw t;
        } finally {
            if (vs != 0) GLES20.glDeleteShader(vs);
            if (fs != 0) GLES20.glDeleteShader(fs);
        }
    }

    private static int compileShader(int type, String src) {
        int shader = GLES20.glCreateShader(type);
        if (shader == 0) {
            throw new IllegalStateException("glCreateShader 失败");
        }
        GLES20.glShaderSource(shader, src);
        GLES20.glCompileShader(shader);
        int[] compiled = new int[1];
        GLES20.glGetShaderiv(shader, GLES20.GL_COMPILE_STATUS, compiled, 0);
        if (compiled[0] != GLES20.GL_TRUE) {
            String log = GLES20.glGetShaderInfoLog(shader);
            GLES20.glDeleteShader(shader);
            throw new IllegalStateException("glCompileShader 失败: " + log);
        }
        return shader;
    }

    private static FloatBuffer toFloatBuffer(float[] data) {
        FloatBuffer fb = ByteBuffer.allocateDirect(data.length * 4)
                .order(ByteOrder.nativeOrder())
                .asFloatBuffer();
        fb.put(data);
        fb.position(0);
        return fb;
    }

    private static String hexErr() {
        return "0x" + Integer.toHexString(EGL14.eglGetError());
    }
}
