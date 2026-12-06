export interface ViewerConnectResult {
  ok: boolean;
  error: string;
}

export interface ViewerStats {
  width: number;
  height: number;
  fps: number;
  configGen: number;
  receivedFrames: number;
  decodedFrames: number;
  fecRecoveredFrames: number;
  videoPackets: number;
  audioPackets: number;
  rttMs: number;
  ended: boolean;
  cursorShape: number;
  hasRemoteClipboard: boolean;
}

export const bundleId: () => string;
export const planRoutesJson: (reqJson: string) => string;
export const start: (cfgJson: string) => bigint;
export const statusJson: (handle: bigint) => string;
export const pokeReconnect: (handle: bigint) => number;
export const vpnStartFd: (handle: bigint, fd: number, mtu: number, vpnCfgJson: string) => string;
export const vpnStop: (handle: bigint) => number;
export const closeFd: (fd: number) => void;
export const stop: (handle: bigint) => void;
export const remoteTake: (waitMs: number) => string;
export const remoteComplete: (requestId: string, resultJson: string) => number;

export const setIdentityHint: (seed: string, hostname: string) => void;
export const viewerConnect: (
  addr: string,
  fps: number,
  bitrate: number,
  parity: number,
  audioEnabled: boolean,
  virtualDisplayMode: number,
  reqW: number,
  reqH: number
) => Promise<ViewerConnectResult>;
export const viewerDisconnect: () => void;
export const viewerGetStats: () => ViewerStats;
export const viewerSetAudioEnabled: (enabled: boolean) => boolean;
export const viewerRequestIdr: () => void;
export const viewerSendPointer: (x: number, y: number) => boolean;
export const viewerSendRelativePointer: (dx: number, dy: number) => boolean;
export const viewerSendButton: (button: number, pressed: boolean) => boolean;
export const viewerSendWheel: (delta: number) => boolean;
export const viewerSendKey: (scanCode: number, pressed: boolean) => boolean;
export const viewerSendReset: () => boolean;
export const viewerSelectNextDisplay: () => boolean;
export const viewerSelectDisplay: (name: string) => boolean;
export const viewerRequestResolution: (w: number, h: number, scale: number) => boolean;
export const viewerOfferClipboard: (text: string) => boolean;
export const viewerPasteText: (text: string) => boolean;
export const viewerTakeClipboard: () => string;
export const viewerGetDisplaysJson: () => string;
