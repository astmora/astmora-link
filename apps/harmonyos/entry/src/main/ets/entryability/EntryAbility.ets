import { AbilityConstant, UIAbility, Want } from '@kit.AbilityKit';
import { window } from '@kit.ArkUI';
import { hilog } from '@kit.PerformanceAnalysisKit';
import astmora from 'libastmora_ohos.so';

const LOG_DOMAIN: number = 0xD004D01;
const LOG_TAG: string = 'MoraLinkAbility';

export default class EntryAbility extends UIAbility {
  onCreate(_want: Want, _launchParam: AbilityConstant.LaunchParam): void {
    hilog.info(LOG_DOMAIN, LOG_TAG, 'MoraLink HarmonyOS EntryAbility onCreate');
  }

  onWindowStageCreate(windowStage: window.WindowStage): void {
    windowStage.loadContent('pages/Index', (err) => {
      if (err && err.code) {
        hilog.error(LOG_DOMAIN, LOG_TAG, 'Failed to load pages/Index: %{public}s', JSON.stringify(err));
        return;
      }
      try {
        const mainWin = windowStage.getMainWindowSync();
        mainWin.setWindowBackgroundColor('#0B0D12');
        mainWin.setWindowSystemBarProperties({
          statusBarColor: '#0B0D12',
          statusBarContentColor: '#F8FAFC',
          navigationBarColor: '#0B0D12',
          navigationBarContentColor: '#F8FAFC'
        });
      } catch (_barErr) {
        // Ignore system bar customization failures on unsupported form factors.
      }
    });
  }

  onDestroy(): void {
    try {
      astmora.viewerDisconnect();
    } catch (_err) {
      // ignore
    }
  }
}
