package ai.astmora.moralink;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

public class StandbyHostService extends Service {
    public static final String ACTION_START = "ai.astmora.moralink.STANDBY_START";
    public static final String ACTION_STOP = "ai.astmora.moralink.STANDBY_STOP";

    private static final String CHANNEL_ID = "moralink_standby";
    private static final int NOTIF_ID = 5555;

    public static void tryStart(Context context) {
        if (context == null || !HostRuntime.isStandbyDiscoverable(context)) {
            return;
        }
        try {
            Intent i = new Intent(context.getApplicationContext(), StandbyHostService.class);
            i.setAction(ACTION_START);
            context.getApplicationContext().startForegroundService(i);
        } catch (Throwable ignored) {
        }
    }

    public static void stop(Context context) {
        if (context == null) {
            return;
        }
        try {
            Intent i = new Intent(context.getApplicationContext(), StandbyHostService.class);
            i.setAction(ACTION_STOP);
            context.getApplicationContext().stopService(i);
        } catch (Throwable ignored) {
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null && ACTION_STOP.equals(intent.getAction())) {
            stopForeground(STOP_FOREGROUND_REMOVE);
            stopSelf();
            return START_NOT_STICKY;
        }

        createNotificationChannel();
        Notification notif = buildNotification();
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startForeground(NOTIF_ID, notif, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE);
            } else {
                startForeground(NOTIF_ID, notif);
            }
        } catch (Throwable ignored) {
            stopSelf();
            return START_NOT_STICKY;
        }

        MoraApplication.ensureCoreStarted(this);
        AgentControlServer.ensureStarted(this);
        if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
            ShellBootstrapper.tryAutoStartAsync(this, "standby_service");
        }
        if (HostRuntime.isStandbyDiscoverable(this)
                || HostRuntime.isSharingActive()
                || MoraApplication.getCoreHandle() != 0L) {
            if (HostRuntime.isStandbyDiscoverable(this)) {
                HostRuntime.ensureStandby(this);
            }
            return START_STICKY;
        }
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        HostRuntime.destroyHost();
        super.onDestroy();
    }

    private void createNotificationChannel() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            NotificationChannel ch = new NotificationChannel(
                    CHANNEL_ID, "MoraLink 待机发现", NotificationManager.IMPORTANCE_LOW);
            ch.setShowBadge(false);
            nm.createNotificationChannel(ch);
        }
    }

    private Notification buildNotification() {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        PendingIntent contentPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        return new Notification.Builder(this, CHANNEL_ID)
                .setContentTitle("MoraLink 节点后台在线")
                .setContentText("保持零信任 P2P 加密通道与低延迟串流常驻")
                .setSmallIcon(R.drawable.ic_stat_moralink)
                .setContentIntent(contentPi)
                .setOngoing(true)
                .build();
    }
}
