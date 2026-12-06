package ai.astmora.moralink;

import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.media.projection.MediaProjectionManager;
import android.os.Bundle;
import android.widget.Toast;

public class SharePromptActivity extends Activity {
    private static final int REQ_MEDIA_PROJECTION = 2001;
    private boolean prompted = false;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        HostRuntime.cancelPromptNotification(this);
        if (HostForegroundService.isSharing()) {
            finish();
            return;
        }
        promptForCapture();
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        HostRuntime.cancelPromptNotification(this);
        if (HostForegroundService.isSharing()) {
            finish();
            return;
        }
        if (!prompted) {
            promptForCapture();
        }
    }

    private void promptForCapture() {
        prompted = true;
        MediaProjectionManager mpm = (MediaProjectionManager) getSystemService(Context.MEDIA_PROJECTION_SERVICE);
        if (mpm == null) {
            Toast.makeText(this, "当前系统不支持屏幕采集", Toast.LENGTH_SHORT).show();
            HostRuntime.onSharePromptDeclined(this);
            finish();
            return;
        }
        try {
            startActivityForResult(HostForegroundService.createScreenCaptureIntent(mpm), REQ_MEDIA_PROJECTION);
        } catch (Throwable t) {
            HostRuntime.onSharePromptDeclined(this);
            finish();
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_MEDIA_PROJECTION) {
            if (resultCode == Activity.RESULT_OK && data != null) {
                SharedPreferences prefs = getSharedPreferences(HostRuntime.PREFS, Context.MODE_PRIVATE);
                int fps = Math.max(1, Math.min(240, prefs.getInt(HostRuntime.KEY_FPS, 60)));
                boolean control = prefs.getBoolean(HostRuntime.KEY_CONTROL, true);

                Intent svc = new Intent(this, HostForegroundService.class);
                svc.setAction(HostForegroundService.ACTION_START);
                svc.putExtra(HostForegroundService.EXTRA_RESULT_CODE, resultCode);
                svc.putExtra(HostForegroundService.EXTRA_RESULT_DATA, data);
                svc.putExtra(HostForegroundService.EXTRA_FPS, fps);
                svc.putExtra(HostForegroundService.EXTRA_BITRATE, 20_000_000);
                svc.putExtra(HostForegroundService.EXTRA_CONTROL_ENABLED, control);
                startForegroundService(svc);
            } else {
                HostRuntime.onSharePromptDeclined(this);
            }
            finish();
        }
    }
}
