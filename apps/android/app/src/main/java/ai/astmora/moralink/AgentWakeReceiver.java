package ai.astmora.moralink;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/**
 * 接收来自 ShellHostMain（UID 2000）的唤醒广播，确保 APK 进程启动 `moralink.app.agent` 本地控制套接字。
 */
public class AgentWakeReceiver extends BroadcastReceiver {
    public static final String ACTION_WAKE = "ai.astmora.moralink.WAKE_AGENT";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (context != null) {
            AgentControlServer.ensureStarted(context.getApplicationContext());
        }
    }
}
