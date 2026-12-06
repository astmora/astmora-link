import { useCallback, useState } from 'react';
import { getNativeMobileBridge } from './types';
import type { MobileFpsOption, MobileQualityPreset } from '../MobileShell';
import {
  isStreamResolutionPreset,
  type AssetStreamOverride,
  type AudioMode,
  type DisplayFitMode,
  type StreamParamsConfig,
  type StreamResolutionPreset,
  type VirtualDisplayMode,
} from '../../lib/consoleHelpers';

const ASSET_OVERRIDES_STORAGE_KEY = 'moralink_asset_stream_overrides_v1';
const CUSTOM_BITRATE_STORAGE_KEY = 'moralink_custom_bitrate_mbps';
const RESOLUTION_PRESET_STORAGE_KEY = 'moralink_resolution_preset';

function clampFps(value: number): number {
  return Math.max(15, Math.min(240, Math.round(value)));
}

function normalizeCustomBitrate(value: unknown): number | null {
  if (value === null || value === undefined || value === '') return null;
  const n = Number(value);
  if (!Number.isFinite(n) || n < 2 || n > 80) return null;
  return Math.round(n);
}

function sanitizeOverride(raw: unknown): AssetStreamOverride {
  if (!raw || typeof raw !== 'object') return {};
  const obj = raw as Record<string, unknown>;
  const out: AssetStreamOverride = {};
  if (typeof obj.fps === 'number' && Number.isFinite(obj.fps) && obj.fps >= 15 && obj.fps <= 240) {
    out.fps = clampFps(obj.fps);
  }
  if (
    obj.qualityPreset === 'auto' ||
    obj.qualityPreset === 'smooth' ||
    obj.qualityPreset === 'hd' ||
    obj.qualityPreset === 'ultra'
  ) {
    out.qualityPreset = obj.qualityPreset;
  }
  if ('customBitrateMbps' in obj) {
    out.customBitrateMbps = normalizeCustomBitrate(obj.customBitrateMbps);
  }
  if (
    obj.virtualDisplayMode === 'off' ||
    obj.virtualDisplayMode === 'exclusive' ||
    obj.virtualDisplayMode === 'extend'
  ) {
    out.virtualDisplayMode = obj.virtualDisplayMode;
  }
  if (
    typeof obj.virtualDisplays === 'number' &&
    Number.isFinite(obj.virtualDisplays) &&
    obj.virtualDisplays >= 1 &&
    obj.virtualDisplays <= 4
  ) {
    out.virtualDisplays = Math.round(obj.virtualDisplays);
  }
  if (typeof obj.autoResolution === 'boolean') {
    out.autoResolution = obj.autoResolution;
  }
  if (isStreamResolutionPreset(obj.resolutionPreset)) {
    out.resolutionPreset = obj.resolutionPreset;
    out.autoResolution = obj.resolutionPreset === 'auto';
  }
  if (obj.audioMode === 'viewer' || obj.audioMode === 'host' || obj.audioMode === 'both') {
    out.audioMode = obj.audioMode;
  }
  if (obj.fitMode === 'contain' || obj.fitMode === 'cover' || obj.fitMode === 'stretch') {
    out.fitMode = obj.fitMode;
  }
  return out;
}

function loadAssetOverrides(): Record<string, AssetStreamOverride> {
  try {
    const raw = localStorage.getItem(ASSET_OVERRIDES_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
    const result: Record<string, AssetStreamOverride> = {};
    for (const [assetId, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (!assetId) continue;
      const cleaned = sanitizeOverride(value);
      if (Object.keys(cleaned).length > 0) {
        result[assetId] = cleaned;
      }
    }
    return result;
  } catch {
    return {};
  }
}

function persistAssetOverrides(map: Record<string, AssetStreamOverride>) {
  try {
    if (Object.keys(map).length === 0) {
      localStorage.removeItem(ASSET_OVERRIDES_STORAGE_KEY);
    } else {
      localStorage.setItem(ASSET_OVERRIDES_STORAGE_KEY, JSON.stringify(map));
    }
  } catch {
    // ignore storage quota errors
  }
}

export interface StreamPreferencesState {
  virtualDisplayMode: VirtualDisplayMode;
  virtualDisplays: number;
  autoResolution: boolean;
  resolutionPreset: StreamResolutionPreset;
  streamAudioMode: AudioMode;
  mobileQualityPreset: MobileQualityPreset;
  customBitrateMbps: number | null;
  mobileTargetFps: MobileFpsOption;
  streamFitMode: DisplayFitMode;
  assetOverrides: Record<string, AssetStreamOverride>;
  getEffectiveConfig: (assetId?: string | null) => StreamParamsConfig;
  getAssetOverride: (assetId: string) => AssetStreamOverride | undefined;
  hasAssetOverride: (assetId: string) => boolean;
  updateAssetOverride: (assetId: string, patch: AssetStreamOverride) => void;
  resetAssetOverride: (assetId: string) => void;
  applyAssetConfigToGlobal: (assetId: string) => void;
  updateVirtualDisplayMode: (mode: VirtualDisplayMode) => void;
  updateVirtualDisplays: (count: number) => void;
  updateAutoResolution: (enabled: boolean) => void;
  toggleAutoResolution: () => void;
  updateResolutionPreset: (preset: StreamResolutionPreset) => void;
  updateStreamAudioMode: (mode: AudioMode) => void;
  toggleMobileAudioMode: () => void;
  updateMobileQualityPreset: (preset: MobileQualityPreset) => void;
  updateCustomBitrateMbps: (mbps: number | null) => void;
  updateMobileTargetFps: (fps: MobileFpsOption) => void;
  updateStreamFitMode: (mode: DisplayFitMode) => void;
}

export function useStreamPreferences(): StreamPreferencesState {
  const [virtualDisplayMode, setVirtualDisplayMode] = useState<VirtualDisplayMode>(() => {
    const raw = localStorage.getItem('moralink_vdisplay_mode');
    return raw === 'exclusive' || raw === 'extend' || raw === 'off' ? raw : 'off';
  });
  const [virtualDisplays, setVirtualDisplays] = useState<number>(() => {
    const n = Number(localStorage.getItem('moralink_vdisplay_count') || '1');
    return Number.isFinite(n) && n >= 1 && n <= 4 ? n : 1;
  });
  const [autoResolution, setAutoResolution] = useState<boolean>(() => {
    const rawPreset = localStorage.getItem(RESOLUTION_PRESET_STORAGE_KEY);
    if (isStreamResolutionPreset(rawPreset)) return rawPreset === 'auto';
    const raw = localStorage.getItem('moralink_auto_resolution');
    return raw === null ? true : raw === '1';
  });
  const [resolutionPreset, setResolutionPreset] = useState<StreamResolutionPreset>(() => {
    const rawPreset = localStorage.getItem(RESOLUTION_PRESET_STORAGE_KEY);
    if (isStreamResolutionPreset(rawPreset)) return rawPreset;
    const rawAuto = localStorage.getItem('moralink_auto_resolution');
    return rawAuto === '0' ? 'native' : 'auto';
  });
  const [streamAudioMode, setStreamAudioMode] = useState<AudioMode>(() => {
    const raw = localStorage.getItem('moralink_audio_mode');
    return raw === 'host' || raw === 'both' || raw === 'viewer' ? raw : 'viewer';
  });
  const [mobileQualityPreset, setMobileQualityPreset] = useState<MobileQualityPreset>(() => {
    const raw = localStorage.getItem('moralink_mobile_quality');
    return raw === 'auto' || raw === 'smooth' || raw === 'hd' || raw === 'ultra' ? raw : 'auto';
  });
  const [customBitrateMbps, setCustomBitrateMbps] = useState<number | null>(() =>
    normalizeCustomBitrate(localStorage.getItem(CUSTOM_BITRATE_STORAGE_KEY)),
  );
  const [mobileTargetFps, setMobileTargetFps] = useState<MobileFpsOption>(() => {
    const raw = Number(localStorage.getItem('moralink_mobile_fps') || '60');
    return raw === 30 || raw === 60 || raw === 90 || raw === 120 || raw === 144
      ? (raw as MobileFpsOption)
      : 60;
  });
  const [streamFitMode, setStreamFitMode] = useState<DisplayFitMode>(() => {
    try {
      const nativeMode = getNativeMobileBridge()?.getPreferredFitMode?.();
      if (nativeMode === 1) return 'cover';
      if (nativeMode === 2) return 'stretch';
      if (nativeMode === 0) return 'contain';
    } catch {
      // ignore
    }
    const raw = localStorage.getItem('moralink_web_fit_mode');
    return raw === 'cover' || raw === 'stretch' ? raw : 'contain';
  });
  const [assetOverrides, setAssetOverrides] = useState<Record<string, AssetStreamOverride>>(
    loadAssetOverrides,
  );

  const updateMobileQualityPreset = useCallback((preset: MobileQualityPreset) => {
    setMobileQualityPreset(preset);
    localStorage.setItem('moralink_mobile_quality', preset);
    setCustomBitrateMbps(null);
    localStorage.removeItem(CUSTOM_BITRATE_STORAGE_KEY);
  }, []);

  const updateCustomBitrateMbps = useCallback((mbps: number | null) => {
    const cleaned = normalizeCustomBitrate(mbps);
    setCustomBitrateMbps(cleaned);
    if (cleaned === null) {
      localStorage.removeItem(CUSTOM_BITRATE_STORAGE_KEY);
    } else {
      localStorage.setItem(CUSTOM_BITRATE_STORAGE_KEY, String(cleaned));
    }
  }, []);

  const updateMobileTargetFps = useCallback((fps: MobileFpsOption) => {
    setMobileTargetFps(fps);
    localStorage.setItem('moralink_mobile_fps', String(fps));
  }, []);

  const updateStreamFitMode = useCallback((mode: DisplayFitMode) => {
    setStreamFitMode(mode);
    localStorage.setItem('moralink_web_fit_mode', mode);
    try {
      const code = mode === 'cover' ? 1 : mode === 'stretch' ? 2 : 0;
      getNativeMobileBridge()?.setPreferredFitMode?.(code);
    } catch {
      // ignore
    }
  }, []);

  const updateResolutionPreset = useCallback((preset: StreamResolutionPreset) => {
    setResolutionPreset(preset);
    localStorage.setItem(RESOLUTION_PRESET_STORAGE_KEY, preset);
    const isAuto = preset === 'auto';
    setAutoResolution(isAuto);
    localStorage.setItem('moralink_auto_resolution', isAuto ? '1' : '0');
  }, []);

  const toggleAutoResolution = useCallback(() => {
    setAutoResolution((prev) => {
      const next = !prev;
      localStorage.setItem('moralink_auto_resolution', next ? '1' : '0');
      const nextPreset: StreamResolutionPreset = next ? 'auto' : 'native';
      setResolutionPreset(nextPreset);
      localStorage.setItem(RESOLUTION_PRESET_STORAGE_KEY, nextPreset);
      return next;
    });
  }, []);

  const toggleMobileAudioMode = useCallback(() => {
    setStreamAudioMode((prev) => {
      const next: AudioMode = prev === 'host' ? 'viewer' : 'host';
      localStorage.setItem('moralink_audio_mode', next);
      return next;
    });
  }, []);

  const updateVirtualDisplayMode = useCallback((mode: VirtualDisplayMode) => {
    setVirtualDisplayMode(mode);
    localStorage.setItem('moralink_vdisplay_mode', mode);
  }, []);

  const updateVirtualDisplays = useCallback((count: number) => {
    const clamped = Math.max(1, Math.min(4, count));
    setVirtualDisplays(clamped);
    localStorage.setItem('moralink_vdisplay_count', String(clamped));
  }, []);

  const updateAutoResolution = useCallback((enabled: boolean) => {
    setAutoResolution(enabled);
    localStorage.setItem('moralink_auto_resolution', enabled ? '1' : '0');
    setResolutionPreset((prev) => {
      const next: StreamResolutionPreset = enabled ? 'auto' : prev === 'auto' ? 'native' : prev;
      localStorage.setItem(RESOLUTION_PRESET_STORAGE_KEY, next);
      return next;
    });
  }, []);

  const updateStreamAudioMode = useCallback((mode: AudioMode) => {
    setStreamAudioMode(mode);
    localStorage.setItem('moralink_audio_mode', mode);
  }, []);

  const getEffectiveConfig = useCallback(
    (assetId?: string | null): StreamParamsConfig => {
      const base: StreamParamsConfig = {
        fps: mobileTargetFps,
        qualityPreset: mobileQualityPreset,
        customBitrateMbps,
        virtualDisplayMode,
        virtualDisplays,
        autoResolution,
        resolutionPreset,
        audioMode: streamAudioMode,
        fitMode: streamFitMode,
      };
      if (!assetId) return base;
      const ov = assetOverrides[assetId];
      if (!ov) return base;
      const mergedPreset: StreamResolutionPreset = ov.resolutionPreset
        ? ov.resolutionPreset
        : typeof ov.autoResolution === 'boolean'
          ? ov.autoResolution
            ? 'auto'
            : base.resolutionPreset === 'auto'
              ? 'native'
              : base.resolutionPreset
          : base.resolutionPreset;
      return {
        ...base,
        ...ov,
        resolutionPreset: mergedPreset,
        autoResolution: mergedPreset === 'auto',
        customBitrateMbps:
          'customBitrateMbps' in ov ? (ov.customBitrateMbps ?? null) : base.customBitrateMbps,
      };
    },
    [
      assetOverrides,
      autoResolution,
      customBitrateMbps,
      mobileQualityPreset,
      mobileTargetFps,
      resolutionPreset,
      streamAudioMode,
      streamFitMode,
      virtualDisplayMode,
      virtualDisplays,
    ],
  );

  const getAssetOverride = useCallback(
    (assetId: string) => assetOverrides[assetId],
    [assetOverrides],
  );

  const hasAssetOverride = useCallback(
    (assetId: string) => {
      const ov = assetOverrides[assetId];
      return Boolean(ov && Object.keys(ov).length > 0);
    },
    [assetOverrides],
  );

  const updateAssetOverride = useCallback((assetId: string, patch: AssetStreamOverride) => {
    if (!assetId) return;
    const cleanedPatch = sanitizeOverride(patch);
    if (Object.keys(cleanedPatch).length === 0) return;
    setAssetOverrides((prev) => {
      const merged: AssetStreamOverride = {
        ...(prev[assetId] ?? {}),
        ...cleanedPatch,
      };
      const next = { ...prev, [assetId]: merged };
      persistAssetOverrides(next);
      return next;
    });
  }, []);

  const resetAssetOverride = useCallback((assetId: string) => {
    if (!assetId) return;
    setAssetOverrides((prev) => {
      if (!(assetId in prev)) return prev;
      const next = { ...prev };
      delete next[assetId];
      persistAssetOverrides(next);
      return next;
    });
  }, []);

  const applyAssetConfigToGlobal = useCallback(
    (assetId: string) => {
      const cfg = getEffectiveConfig(assetId);
      const fpsOpt: MobileFpsOption =
        cfg.fps === 30 || cfg.fps === 60 || cfg.fps === 90 || cfg.fps === 120 || cfg.fps === 144
          ? (cfg.fps as MobileFpsOption)
          : 60;
      updateMobileTargetFps(fpsOpt);
      setMobileQualityPreset(cfg.qualityPreset);
      localStorage.setItem('moralink_mobile_quality', cfg.qualityPreset);
      updateCustomBitrateMbps(cfg.customBitrateMbps);
      updateVirtualDisplayMode(cfg.virtualDisplayMode);
      updateVirtualDisplays(cfg.virtualDisplays);
      updateResolutionPreset(cfg.resolutionPreset);
      updateStreamAudioMode(cfg.audioMode);
      updateStreamFitMode(cfg.fitMode);
      resetAssetOverride(assetId);
    },
    [
      getEffectiveConfig,
      resetAssetOverride,
      updateCustomBitrateMbps,
      updateMobileTargetFps,
      updateResolutionPreset,
      updateStreamAudioMode,
      updateStreamFitMode,
      updateVirtualDisplayMode,
      updateVirtualDisplays,
    ],
  );

  return {
    virtualDisplayMode,
    virtualDisplays,
    autoResolution,
    resolutionPreset,
    streamAudioMode,
    mobileQualityPreset,
    customBitrateMbps,
    mobileTargetFps,
    streamFitMode,
    assetOverrides,
    getEffectiveConfig,
    getAssetOverride,
    hasAssetOverride,
    updateAssetOverride,
    resetAssetOverride,
    applyAssetConfigToGlobal,
    updateVirtualDisplayMode,
    updateVirtualDisplays,
    updateAutoResolution,
    toggleAutoResolution,
    updateResolutionPreset,
    updateStreamAudioMode,
    toggleMobileAudioMode,
    updateMobileQualityPreset,
    updateCustomBitrateMbps,
    updateMobileTargetFps,
    updateStreamFitMode,
  };
}
