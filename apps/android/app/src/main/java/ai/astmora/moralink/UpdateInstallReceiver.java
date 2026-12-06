package ai.astmora.moralink;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Build;
import android.util.Log;

/**
 * Receives commit status broadcasts from Android's native {@link PackageInstaller.Session}.
 * Launches the system confirmation activity on {@code STATUS_PENDING_USER_ACTION} and forwards
 * completion/error state to {@link AppUpdater}.
 */
public class UpdateInstallReceiver extends BroadcastReceiver {
    private static final String TAG = "MoraUpdateReceiver";

    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null) return;
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        String msg = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
        Log.i(TAG, "PackageInstaller status=" + status + " msg=" + msg);

        switch (status) {
            case PackageInstaller.STATUS_PENDING_USER_ACTION: {
                Intent confirm;
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class);
                } else {
                    @SuppressWarnings("deprecation")
                    Intent legacy = intent.getParcelableExtra(Intent.EXTRA_INTENT);
                    confirm = legacy;
                }
                if (confirm != null) {
                    confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    try {
                        context.startActivity(confirm);
                        AppUpdater.notifyState("installing", 100, "请在系统弹窗中确认更新");
                    } catch (Throwable t) {
                        Log.e(TAG, "Failed to launch install confirmation activity", t);
                        AppUpdater.notifyState("error", 0, "拉起系统安装界面失败: " + t.getMessage());
                    }
                } else {
                    AppUpdater.notifyState("error", 0, "系统未返回安装确认页面");
                }
                break;
            }
            case PackageInstaller.STATUS_SUCCESS:
                AppUpdater.notifyState("installed", 100, "更新安装完成");
                if (!"console".equals(BuildConfig.ASTMORA_MODE)) {
                    ShellBootstrapper.tryAutoStartAsync(context, "ota_installed", true);
                }
                break;
            case PackageInstaller.STATUS_FAILURE_ABORTED:
                AppUpdater.notifyState("cancelled", 0, "已取消本次更新安装");
                break;
            case PackageInstaller.STATUS_FAILURE_CONFLICT:
                AppUpdater.notifyState("error", 0, "安装冲突：新旧安装包签名不一致，请卸载旧版后安装");
                break;
            case PackageInstaller.STATUS_FAILURE_STORAGE:
                AppUpdater.notifyState("error", 0, "存储空间不足，无法安装更新");
                break;
            case PackageInstaller.STATUS_FAILURE_INCOMPATIBLE:
                AppUpdater.notifyState("error", 0, "安装包与当前设备架构或系统不兼容");
                break;
            default:
                AppUpdater.notifyState("error", 0, "安装失败 (" + status + "): " + (msg != null ? msg : "未知错误"));
                break;
        }
    }
}
