package ai.astmora.moralink;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

public class BootReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null) {
            return;
        }
        String action = intent.getAction();
        if (Intent.ACTION_BOOT_COMPLETED.equals(action)
                || Intent.ACTION_MY_PACKAGE_REPLACED.equals(action)) {
            if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
                ShellBootstrapper.tryAutoStartAsync(context, action, true);
            }
            if (HostRuntime.isStandbyDiscoverable(context)) {
                HostRuntime.ensureStandby(context);
                StandbyHostService.tryStart(context);
            }
        }
    }
}
