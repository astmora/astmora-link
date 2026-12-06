import { useEffect, useState } from 'react';
import { ChevronDown, ChevronUp, RotateCcw, SlidersHorizontal } from 'lucide-react';
import {
  getLocalScreenResolution,
  resolveStreamBitrateMbps,
  STREAM_RESOLUTION_OPTIONS,
  type AudioMode,
  type DisplayFitMode,
  type StreamFpsOption,
  type StreamQualityPreset,
  type StreamResolutionPreset,
  type VirtualDisplayMode,
} from '../../lib/consoleHelpers';
import { cn } from '../../lib/utils';
import { Select } from '../ui/input';
import type { StreamPreferencesState } from './useStreamPreferences';

const FPS_OPTIONS: readonly StreamFpsOption[] = [30, 60, 90, 120, 144];
const CUSTOM_BITRATE_OPTIONS: readonly number[] = [4, 8, 12, 16, 24, 32, 50, 80];

const QUALITY_OPTIONS: readonly { id: StreamQualityPreset; label: string }[] = [
  { id: 'auto', label: '自动' },
  { id: 'smooth', label: '流畅 6M' },
  { id: 'hd', label: '高清 12M' },
  { id: 'ultra', label: '超清 24M' },
];

const DISPLAY_MODE_OPTIONS: readonly { id: VirtualDisplayMode; short: string; full: string }[] = [
  { id: 'off', short: '物理屏', full: '沿用物理屏' },
  { id: 'exclusive', short: '专属屏', full: '专属虚拟屏' },
  { id: 'extend', short: '扩展屏', full: '扩展虚拟屏' },
];

export function formatAssetStreamSummary(
  streamPrefs: Pick<StreamPreferencesState, 'getEffectiveConfig'>,
  assetId: string,
  isDesktopTarget: boolean,
): string {
  const cfg = streamPrefs.getEffectiveConfig(assetId);
  const br = resolveStreamBitrateMbps(cfg);
  const brText = br ? `${br}M` : '自动画质';
  const resMeta = STREAM_RESOLUTION_OPTIONS.find((r) => r.id === cfg.resolutionPreset);
  const parts = [`${cfg.fps} FPS`, brText];
  if (isDesktopTarget && resMeta) {
    const localRes = cfg.resolutionPreset === 'local' ? getLocalScreenResolution() : null;
    parts.push(localRes ? `本地 ${localRes.width}×${localRes.height}` : resMeta.short);
  }
  if (isDesktopTarget && cfg.virtualDisplayMode !== 'off') {
    parts.push(
      `${cfg.virtualDisplayMode === 'exclusive' ? '专属屏' : '扩展屏'}${cfg.virtualDisplays > 1 ? `×${cfg.virtualDisplays}` : ''}`,
    );
  }
  if (cfg.audioMode === 'host') parts.push('远端声');
  else if (cfg.audioMode === 'both') parts.push('双端声');
  return parts.join(' · ');
}

interface AssetStreamParamsCardProps {
  assetId: string;
  isDesktopTarget: boolean;
  streamPrefs: StreamPreferencesState;
  variant?: 'compact' | 'wide';
  collapsible?: boolean;
  defaultExpanded?: boolean;
  onNotify?: (text: string) => void;
}

export function AssetStreamParamsCard({
  assetId,
  isDesktopTarget,
  streamPrefs,
  variant = 'compact',
  collapsible = false,
  defaultExpanded = true,
  onNotify,
}: AssetStreamParamsCardProps) {
  const cfg = streamPrefs.getEffectiveConfig(assetId);
  const isCustom = streamPrefs.hasAssetOverride(assetId);
  const isWide = variant === 'wide';
  const [expanded, setExpanded] = useState<boolean>(() => !collapsible || defaultExpanded);

  useEffect(() => {
    if (collapsible) {
      setExpanded(defaultExpanded);
    }
  }, [assetId, collapsible, defaultExpanded]);

  const patch = (next: Parameters<StreamPreferencesState['updateAssetOverride']>[1]) => {
    streamPrefs.updateAssetOverride(assetId, next);
  };

  if (collapsible && !expanded) {
    return (
      <button
        type="button"
        onClick={() => setExpanded(true)}
        className={cn(
          'w-full rounded-md border border-border/70 bg-card/80 text-left transition-colors hover:border-border hover:bg-accent/40',
          isWide ? 'px-3.5 py-2.5 text-xs' : 'px-2.5 py-2 text-[11px]',
        )}
      >
        <div className="flex items-center justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5 font-medium text-muted-foreground">
            <SlidersHorizontal className="h-3.5 w-3.5 shrink-0 text-primary/80" />
            <span>画面与控制设置</span>
            {isCustom && (
              <span className="rounded bg-primary/15 px-1.5 py-0.5 text-[10px] font-medium leading-none text-primary">
                本机独立
              </span>
            )}
          </div>
          <ChevronDown className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
        </div>
        <div className="mt-1 truncate font-mono text-[10.5px] text-muted-foreground">
          {formatAssetStreamSummary(streamPrefs, assetId, isDesktopTarget)}
        </div>
      </button>
    );
  }

  return (
    <div
      className={cn(
        'rounded-md border border-border/70 bg-card/80',
        isWide ? 'space-y-3 p-3.5 text-xs' : 'space-y-2.5 p-2.5 text-[11px]',
      )}
    >
      {/* Header */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 font-medium text-muted-foreground">
          <SlidersHorizontal className="h-3.5 w-3.5 text-primary/80" />
          <span>画面与控制设置</span>
          <span
            className={cn(
              'rounded px-1.5 py-0.5 text-[10px] font-medium leading-none',
              isCustom
                ? 'bg-primary/15 text-primary'
                : 'bg-muted text-muted-foreground',
            )}
          >
            {isCustom ? '本机独立配置' : '跟随全局默认'}
          </span>
        </div>

        {(isCustom || collapsible) && (
          <div className="flex items-center gap-1.5 text-[10.5px]">
            {isCustom && (
              <>
                <button
                  type="button"
                  onClick={() => {
                    streamPrefs.applyAssetConfigToGlobal(assetId);
                    onNotify?.('已将当前设备参数设为全局默认');
                  }}
                  className="rounded border border-border/70 px-1.5 py-0.5 text-muted-foreground transition-colors hover:border-primary/40 hover:text-foreground"
                  title="将此设备的参数应用为所有设备的全局默认值"
                >
                  设为全局
                </button>
                <button
                  type="button"
                  onClick={() => {
                    streamPrefs.resetAssetOverride(assetId);
                    onNotify?.('已恢复为全局默认参数');
                  }}
                  className="inline-flex items-center gap-0.5 rounded border border-border/70 px-1.5 py-0.5 text-muted-foreground transition-colors hover:border-destructive/40 hover:text-foreground"
                  title="清除此设备的独立配置，恢复跟随全局默认"
                >
                  <RotateCcw className="h-2.5 w-2.5" />
                  <span>重置</span>
                </button>
              </>
            )}
            {collapsible && (
              <button
                type="button"
                onClick={() => setExpanded(false)}
                className="flex h-5 w-5 items-center justify-center rounded text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                title="收起画面与控制设置"
                aria-label="收起画面与控制设置"
              >
                <ChevronUp className="h-3.5 w-3.5" />
              </button>
            )}
          </div>
        )}
      </div>

      {/* Target FPS */}
      <div className="space-y-1">
        <div className="flex items-center justify-between text-[10.5px] text-muted-foreground">
          <span>目标帧率 (FPS)</span>
          <span className="font-mono text-foreground/90">{cfg.fps} FPS</span>
        </div>
        <div className="grid grid-cols-5 gap-1 rounded bg-muted/60 p-0.5 text-[10.5px]">
          {FPS_OPTIONS.map((fps) => (
            <button
              key={fps}
              type="button"
              onClick={() => patch({ fps })}
              className={cn(
                'rounded py-1 font-mono transition-colors',
                cfg.fps === fps
                  ? 'bg-background font-semibold text-foreground shadow-sm'
                  : 'text-muted-foreground hover:text-foreground',
              )}
            >
              {fps}
            </button>
          ))}
        </div>
      </div>

      {/* Quality preset & custom bitrate */}
      <div className={cn('grid gap-2', isWide ? 'sm:grid-cols-2' : 'grid-cols-1')}>
        <div className="space-y-1">
          <div className="text-[10.5px] text-muted-foreground">画质预设</div>
          <div className="grid grid-cols-4 gap-1 rounded bg-muted/60 p-0.5 text-[10px]">
            {QUALITY_OPTIONS.map((opt) => {
              const active = cfg.customBitrateMbps === null && cfg.qualityPreset === opt.id;
              return (
                <button
                  key={opt.id}
                  type="button"
                  onClick={() => patch({ qualityPreset: opt.id, customBitrateMbps: null })}
                  className={cn(
                    'truncate rounded py-1 transition-colors',
                    active
                      ? 'bg-background font-medium text-foreground shadow-sm'
                      : 'text-muted-foreground hover:text-foreground',
                  )}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="space-y-1">
          <div className="text-[10.5px] text-muted-foreground">自定义码率上限</div>
          <Select
            value={cfg.customBitrateMbps === null ? 'preset' : String(cfg.customBitrateMbps)}
            onChange={(e) => {
              const raw = e.target.value;
              patch({ customBitrateMbps: raw === 'preset' ? null : Number(raw) });
            }}
            className="h-7 px-2 text-[11px]"
          >
            <option value="preset">按画质预设</option>
            {CUSTOM_BITRATE_OPTIONS.map((mbps) => (
              <option key={mbps} value={mbps}>
                固定上限：{mbps} Mbps
              </option>
            ))}
          </Select>
        </div>
      </div>

      {/* Desktop display output mode */}
      {isDesktopTarget && (
        <div className="space-y-1.5">
          <div className="text-[10.5px] text-muted-foreground">显示输出模式</div>
          <div className="grid grid-cols-3 gap-1 rounded bg-muted/60 p-0.5 text-[10.5px]">
            {DISPLAY_MODE_OPTIONS.map((opt) => (
              <button
                key={opt.id}
                type="button"
                onClick={() => patch({ virtualDisplayMode: opt.id })}
                className={cn(
                  'rounded py-1 transition-colors',
                  cfg.virtualDisplayMode === opt.id
                    ? 'bg-background font-medium text-foreground shadow-sm'
                    : 'text-muted-foreground hover:text-foreground',
                )}
              >
                {isWide ? opt.full : opt.short}
              </button>
            ))}
          </div>
        </div>
      )}

      {/* Audio / Virtual display count / Auto resolution / Fit mode */}
      <div className={cn('grid gap-2', isWide ? 'sm:grid-cols-3' : 'grid-cols-2')}>
        <Select
          value={cfg.audioMode}
          onChange={(e) => patch({ audioMode: e.target.value as AudioMode })}
          className="h-7 px-2 text-[11px]"
          title="远程声音输出方式"
        >
          <option value="viewer">声音：本机</option>
          <option value="both">声音：双端</option>
          <option value="host">声音：远端</option>
        </Select>

        <Select
          value={cfg.fitMode}
          onChange={(e) => patch({ fitMode: e.target.value as DisplayFitMode })}
          className="h-7 px-2 text-[11px]"
          title="Web 与移动端画面填充方式"
        >
          <option value="contain">画面：完整适应</option>
          <option value="cover">画面：裁边满屏</option>
          <option value="stretch">画面：拉伸铺满</option>
        </Select>

        {isDesktopTarget && (
          <Select
            value={cfg.resolutionPreset}
            onChange={(e) => {
              const preset = e.target.value as StreamResolutionPreset;
              patch({ resolutionPreset: preset, autoResolution: preset === 'auto' });
            }}
            className={cn('h-7 px-2 text-[11px]', !isWide && 'col-span-2')}
            title="远程桌面分辨率"
          >
            {STREAM_RESOLUTION_OPTIONS.map((opt) => {
              const localRes = opt.id === 'local' ? getLocalScreenResolution() : null;
              const label = localRes
                ? `本地分辨率 (${localRes.width}×${localRes.height})`
                : opt.label;
              return (
                <option key={opt.id} value={opt.id}>
                  分辨率：{label}
                </option>
              );
            })}
          </Select>
        )}

        {isDesktopTarget && cfg.virtualDisplayMode !== 'off' && (
          <Select
            value={String(cfg.virtualDisplays)}
            onChange={(e) => patch({ virtualDisplays: Number(e.target.value) })}
            className={cn('h-7 px-2 text-[11px]', !isWide && 'col-span-2')}
            title="虚拟显示器数量"
          >
            {[1, 2, 3, 4].map((n) => (
              <option key={n} value={n}>
                虚拟屏数量：{n} 块
              </option>
            ))}
          </Select>
        )}
      </div>
    </div>
  );
}
