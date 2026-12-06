export const FIT_CONTAIN: number = 0;
export const FIT_COVER: number = 1;
export const FIT_STRETCH: number = 2;

export interface ViewerRouteParams {
  addr: string;
  title: string;
  fps: number;
  bitrateMbps: number;
  audioEnabled: boolean;
  virtualDisplayMode: number;
  autoResolution: boolean;
  reqWidth?: number;
  reqHeight?: number;
  targetPlatform?: string;
  linkLabel?: string;
  fitMode?: number;
}

export interface ViewportRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export function computeLetterboxViewport(
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number
): ViewportRect {
  return computeViewportRect(containerW, containerH, videoW, videoH, FIT_CONTAIN);
}

export function computeViewportRect(
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number,
  fitMode: number
): ViewportRect {
  if (containerW <= 0 || containerH <= 0) {
    return { left: 0, top: 0, width: 1, height: 1 };
  }
  if (videoW <= 0 || videoH <= 0 || fitMode === FIT_STRETCH) {
    return { left: 0, top: 0, width: containerW, height: containerH };
  }
  const scale = fitMode === FIT_COVER
    ? Math.max(containerW / videoW, containerH / videoH)
    : Math.min(containerW / videoW, containerH / videoH);
  const drawW = videoW * scale;
  const drawH = videoH * scale;
  return {
    left: (containerW - drawW) / 2,
    top: (containerH - drawH) / 2,
    width: Math.max(1, drawW),
    height: Math.max(1, drawH)
  };
}
