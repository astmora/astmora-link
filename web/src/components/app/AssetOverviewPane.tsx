import {
  Check,
  Cloud,
  Copy,
  Database,
  ExternalLink,
  Globe,
  Keyboard,
  Layers,
  Monitor,
  MonitorPlay,
  Radar,
  Search,
  Server,
  Terminal,
} from 'lucide-react';
import {
  AssetPlatformIcon,
  PlatformBadge,
  getPlatformMeta,
} from '../PlatformIcons';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import {
  remoteProfile,
  type AudioMode,
  type VirtualDisplayMode,
} from '../../lib/consoleHelpers';
import { AssetStreamParamsCard } from './AssetStreamParamsCard';
import type { StreamPreferencesState } from './useStreamPreferences';
import { AssetGroupChipsEditor } from '../desktop/AssetGroupDialogs';
import { cn } from '../../lib/utils';
import {
  formatNodeCode,
  supportsSshWorkbench,
  type AssetGroupSummary,
  type AssetOpsLaunchMode,
  type AssetSummary,
} from './types';

interface AssetOverviewPaneProps {
  asset: AssetSummary;
  groups?: AssetGroupSummary[];
  backgroundOpsModes?: AssetOpsLaunchMode[];
  accessKey?: string;
  onRefreshGroupsAndAssets?: () => Promise<void> | void;
  onSelectGroupFilter?: (groupId: string) => void;
  isServerConsole?: boolean;
  isLocalMobileMode: boolean;
  readOnlyGroups?: boolean;
  preferWebControl: boolean;
  hasNativeStream: boolean;
  launchingNativeId: string | null;
  copiedId: string | null;
  virtualDisplayMode: VirtualDisplayMode;
  virtualDisplays: number;
  autoResolution: boolean;
  streamAudioMode: AudioMode;
  streamPrefs: StreamPreferencesState;
  onNotify?: (text: string, tone?: 'default' | 'error') => void;
  isSelfLoopAsset: (asset: AssetSummary) => boolean;
  hasBuiltinStream: (asset: AssetSummary) => boolean;
  supportsRdp: (asset: AssetSummary) => boolean;
  isAndroidPhoneAsset: (asset: AssetSummary) => boolean;
  onOpenAssetOps: (asset: AssetSummary, mode: AssetOpsLaunchMode) => void;
  onLaunchNativeRemote: (asset: AssetSummary, mode: 'moralink' | 'rdp') => void;
  onOpenRdpModal: (asset: AssetSummary) => void;
  onOpenAndroidApps: (asset: AssetSummary) => void;
  onOpenAndroidNativeViewer: (asset: AssetSummary) => void;
  onOpenAndroidNativeTrackpad?: (asset: AssetSummary) => void;
  onOpenWebStream: (asset: AssetSummary, opts?: { newTab?: boolean }) => void;
  onOpenAssetControl: (asset: AssetSummary) => void;
  onOpenAssetAcp?: (asset: AssetSummary) => void;
  onVirtualDisplayModeChange: (mode: VirtualDisplayMode) => void;
  onVirtualDisplaysChange: (count: number) => void;
  onAutoResolutionChange: (enabled: boolean) => void;
  onStreamAudioModeChange: (mode: AudioMode) => void;
  onCopyText: (id: string, value: string) => void;
}

const LIVE_OPS_LABELS: Record<AssetOpsLaunchMode, string> = {
  ssh: 'SSH 终端 / SFTP',
  mysql: 'SQL 数据库工作台',
  redis: 'Redis 工作台',
  docker: 'Docker 工作台',
  s3: 'S3 对象存储工作台',
  elasticsearch: 'Elasticsearch 工作台',
};

export function AssetOverviewPane({
  asset,
  groups = [],
  backgroundOpsModes = [],
  accessKey = '',
  onRefreshGroupsAndAssets,
  onSelectGroupFilter,
  isServerConsole = false,
  isLocalMobileMode,
  readOnlyGroups,
  preferWebControl,
  hasNativeStream,
  launchingNativeId,
  copiedId,
  virtualDisplayMode,
  virtualDisplays,
  autoResolution,
  streamAudioMode,
  streamPrefs,
  onNotify,
  isSelfLoopAsset,
  hasBuiltinStream,
  supportsRdp,
  isAndroidPhoneAsset,
  onOpenAssetOps,
  onLaunchNativeRemote,
  onOpenRdpModal,
  onOpenAndroidApps,
  onOpenAndroidNativeViewer,
  onOpenAndroidNativeTrackpad,
  onOpenWebStream,
  onOpenAssetControl,
  onOpenAssetAcp,
  onVirtualDisplayModeChange,
  onVirtualDisplaysChange,
  onAutoResolutionChange,
  onStreamAudioModeChange,
  onCopyText,
}: AssetOverviewPaneProps) {
  const profile = remoteProfile(asset);
  const selfLoop = isSelfLoopAsset(asset);
  const hasNativeViewer =
    typeof window !== 'undefined' && Boolean(window.MoraLinkAndroid || window.MoraLinkHarmony);
  const hasAndroidBridge = typeof window !== 'undefined' && Boolean(window.MoraLinkAndroid);
  const canAndroidTrackpad =
    isLocalMobileMode &&
    hasAndroidBridge &&
    Boolean(onOpenAndroidNativeTrackpad) &&
    (profile === 'windows' || profile === 'linux');
  const cliCmd = asset.target_port
    ? `linkctl connect ${asset.name} --port ${asset.target_port}`
    : `linkctl invoke ${asset.name} node.status`;

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-4">
        <div className="flex items-center gap-3">
          <div
            className={cn(
              'flex h-10 w-10 items-center justify-center rounded-xl',
              getPlatformMeta(asset.host_platform, asset.kind, asset.is_primary_node).avatarClass,
            )}
          >
            <AssetPlatformIcon
              platform={asset.host_platform}
              kind={asset.kind}
              isPrimaryNode={asset.is_primary_node}
              className="h-5 w-5"
              colored={false}
            />
          </div>
          <div>
            <div className="flex items-center gap-2">
              <h1 className="text-base font-semibold tracking-tight">{asset.name}</h1>
              <Badge variant={asset.online ? 'success' : 'secondary'}>
                {asset.online ? '在线就绪' : '离线'}
              </Badge>
              <PlatformBadge
                platform={asset.host_platform}
                kind={asset.kind}
                isPrimaryNode={asset.is_primary_node}
              />
            </div>
            <p className="mt-0.5 font-mono text-xs text-muted-foreground">
              {asset.alias ? `${asset.alias} · ` : ''}
              {asset.id}
            </p>
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-1.5">
          {!isServerConsole &&
            onOpenAssetAcp &&
            asset.is_primary_node &&
            !isAndroidPhoneAsset(asset) && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              className="h-8 gap-1.5 text-xs"
              onClick={() => onOpenAssetAcp(asset)}
            >
              <Radar className="h-3.5 w-3.5 text-primary" />
              <span>
                ACP 管理
                {(asset.acp_agents?.filter((a) => a.available).length ?? 0) > 0
                  ? ` (${asset.acp_agents!.filter((a) => a.available).length})`
                  : ''}
              </span>
            </Button>
          )}
          {!isLocalMobileMode && supportsSshWorkbench(asset) && (
            <Button
              type="button"
              size="sm"
              variant={
                asset.kind === 'ssh' || backgroundOpsModes.includes('ssh') ? 'default' : 'outline'
              }
              className="h-8 gap-1.5 text-xs"
              disabled={!asset.online}
              onClick={() => onOpenAssetOps(asset, 'ssh')}
            >
              {backgroundOpsModes.includes('ssh') && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
              )}
              <Terminal className="h-3.5 w-3.5" />
              {backgroundOpsModes.includes('ssh') ? '返回 SSH 会话' : 'SSH 终端 / SFTP'}
            </Button>
          )}
          {!isLocalMobileMode &&
            (asset.kind === 'mysql' || asset.kind === 'postgres' || asset.kind === 'sqlite') && (
              <Button
                type="button"
                size="sm"
                className="h-8 gap-1.5 text-xs"
                disabled={!asset.online && asset.kind !== 'sqlite'}
                onClick={() => onOpenAssetOps(asset, 'mysql')}
              >
                {backgroundOpsModes.includes('mysql') && (
                  <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
                )}
                <Database className="h-3.5 w-3.5" />
                {backgroundOpsModes.includes('mysql')
                  ? '返回数据库工作台'
                  : asset.kind === 'postgres'
                    ? 'PostgreSQL 工作台'
                    : asset.kind === 'sqlite'
                      ? 'SQLite 工作台'
                      : 'MySQL 工作台'}
              </Button>
            )}
          {!isLocalMobileMode && asset.kind === 'redis' && (
            <Button
              type="button"
              size="sm"
              className="h-8 gap-1.5 text-xs"
              onClick={() => onOpenAssetOps(asset, 'redis')}
            >
              {backgroundOpsModes.includes('redis') && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
              )}
              <Database className="h-3.5 w-3.5" />
              {backgroundOpsModes.includes('redis') ? '返回 Redis 工作台' : 'Redis 工作台'}
            </Button>
          )}
          {!isLocalMobileMode && asset.kind === 'docker' && (
            <Button
              type="button"
              size="sm"
              className="h-8 gap-1.5 text-xs"
              onClick={() => onOpenAssetOps(asset, 'docker')}
            >
              {backgroundOpsModes.includes('docker') && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
              )}
              <Server className="h-3.5 w-3.5" />
              {backgroundOpsModes.includes('docker') ? '返回 Docker 工作台' : 'Docker 工作台'}
            </Button>
          )}
          {!isLocalMobileMode && asset.kind === 's3' && (
            <Button
              type="button"
              size="sm"
              className="h-8 gap-1.5 text-xs"
              onClick={() => onOpenAssetOps(asset, 's3')}
            >
              {backgroundOpsModes.includes('s3') && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
              )}
              <Cloud className="h-3.5 w-3.5" />
              {backgroundOpsModes.includes('s3') ? '返回 S3 工作台' : 'S3 对象存储工作台'}
            </Button>
          )}
          {!isLocalMobileMode && asset.kind === 'elasticsearch' && (
            <Button
              type="button"
              size="sm"
              className="h-8 gap-1.5 text-xs"
              onClick={() => onOpenAssetOps(asset, 'elasticsearch')}
            >
              {backgroundOpsModes.includes('elasticsearch') && (
                <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.9)]" />
              )}
              <Search className="h-3.5 w-3.5" />
              {backgroundOpsModes.includes('elasticsearch')
                ? '返回 Elasticsearch 工作台'
                : 'Elasticsearch 工作台'}
            </Button>
          )}
          {!isServerConsole && profile && (
            <>
              {selfLoop ? (
                <Badge
                  variant="outline"
                  className="h-8 px-2.5 text-xs"
                  title="为防止本机控制本机陷入死循环，已禁止在本机浏览器远控当前设备；请从其他设备或局域网浏览器访问控制"
                >
                  当前本机（已防自控循环）
                </Badge>
              ) : !preferWebControl ? (
                <>
                  {hasNativeStream && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 text-xs"
                      disabled={!asset.online || launchingNativeId !== null}
                      onClick={() => onLaunchNativeRemote(asset, 'moralink')}
                    >
                      <MonitorPlay className="h-3.5 w-3.5" />
                      {launchingNativeId === `${asset.id}:moralink`
                        ? '正在启动…'
                        : '原生串流控制'}
                    </Button>
                  )}
                  {supportsRdp(asset) && (
                    <Button
                      type="button"
                      size="sm"
                      variant={hasNativeStream ? 'outline' : 'default'}
                      className="h-8 text-xs"
                      disabled={!asset.online || launchingNativeId !== null}
                      onClick={() => onOpenRdpModal(asset)}
                    >
                      <Monitor className="h-3.5 w-3.5" />
                      系统 RDP
                    </Button>
                  )}
                  {!isLocalMobileMode && isAndroidPhoneAsset(asset) && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 border-sky-500/40 bg-sky-500/10 text-xs text-sky-600 hover:bg-sky-500/20 dark:text-sky-300"
                      disabled={!asset.online}
                      onClick={() => onOpenAndroidApps(asset)}
                      title="拉起手机独立虚拟屏平行应用小窗与手机悬浮 PiP"
                    >
                      <Layers className="h-3.5 w-3.5" />
                      应用小窗
                    </Button>
                  )}
                  {isLocalMobileMode && hasNativeViewer && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 text-xs"
                      disabled={!asset.online}
                      onClick={() => onOpenAndroidNativeViewer(asset)}
                      title="打开高清远程控制"
                    >
                      <MonitorPlay className="h-3.5 w-3.5" />
                      远程控制
                    </Button>
                  )}
                  {canAndroidTrackpad && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 text-xs"
                      disabled={!asset.online || !asset.virtual_ip}
                      onClick={() => onOpenAndroidNativeTrackpad?.(asset)}
                      title="不传输画面，将本机作为无线触控板和键盘操控远程电脑"
                    >
                      <Keyboard className="h-3.5 w-3.5" />
                      无线键鼠
                    </Button>
                  )}
                  {!isLocalMobileMode && (
                    <Button
                      type="button"
                      size="sm"
                      variant="secondary"
                      className="h-8 text-xs"
                      disabled={!asset.online}
                      onClick={() => onOpenWebStream(asset)}
                      title="在浏览器内打开远程桌面"
                    >
                      <Globe className="h-3.5 w-3.5" />
                      网页远控
                    </Button>
                  )}
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    className="h-8 text-xs"
                    disabled={!asset.online}
                    onClick={() => onOpenAssetControl(asset)}
                  >
                    轻量点控
                  </Button>
                </>
              ) : (
                <>
                  {isLocalMobileMode && hasNativeViewer && (
                    <Button
                      type="button"
                      size="sm"
                      className="h-8 text-xs"
                      disabled={!asset.online}
                      onClick={() => onOpenAndroidNativeViewer(asset)}
                      title="打开高清远程控制"
                    >
                      <MonitorPlay className="h-3.5 w-3.5" />
                      远程控制
                    </Button>
                  )}
                  {canAndroidTrackpad && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 text-xs"
                      disabled={!asset.online || !asset.virtual_ip}
                      onClick={() => onOpenAndroidNativeTrackpad?.(asset)}
                      title="不串流画面，将手机作为无线触控板和键盘操控远程电脑"
                    >
                      <Keyboard className="h-3.5 w-3.5" />
                      无线键鼠
                    </Button>
                  )}
                  {!isLocalMobileMode && (
                    <Button
                      type="button"
                      size="sm"
                      variant={hasBuiltinStream(asset) ? 'default' : 'secondary'}
                      className="h-8 text-xs"
                      disabled={!asset.online}
                      onClick={() => onOpenWebStream(asset)}
                      title="浏览器内零安装实时远程控制（HTTPS/localhost 走 WebCodecs，明文 HTTP 自动走 fMP4 MSE）"
                    >
                      <MonitorPlay className="h-3.5 w-3.5" />
                      {hasBuiltinStream(asset) ? 'Web 实时远控' : '尝试 Web 远控'}
                    </Button>
                  )}
                  {supportsRdp(asset) && !isLocalMobileMode && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 text-xs"
                      disabled={!asset.online}
                      onClick={() => onOpenRdpModal(asset)}
                      title="生成 Windows .rdp 文件一键拉起系统「远程桌面连接 (mstsc.exe)」，或跳转本机节点无 TUN 直连"
                    >
                      <Monitor className="h-3.5 w-3.5" />
                      系统 RDP
                    </Button>
                  )}
                  {!isLocalMobileMode && isAndroidPhoneAsset(asset) && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 border-sky-500/40 bg-sky-500/10 text-xs text-sky-600 hover:bg-sky-500/20 dark:text-sky-300"
                      disabled={!asset.online}
                      onClick={() => onOpenAndroidApps(asset)}
                      title="拉起手机独立虚拟屏平行应用小窗与手机悬浮 PiP"
                    >
                      <Layers className="h-3.5 w-3.5" />
                      应用小窗
                    </Button>
                  )}
                  {!isLocalMobileMode && hasBuiltinStream(asset) && (
                    <Button
                      type="button"
                      size="icon"
                      variant="outline"
                      className="h-8 w-8"
                      disabled={!asset.online}
                      title="在新标签页独立打开（多屏时自动分别打开多个标签页）"
                      onClick={() => onOpenWebStream(asset, { newTab: true })}
                    >
                      <ExternalLink className="h-3.5 w-3.5" />
                    </Button>
                  )}
                  <Button
                    type="button"
                    size="sm"
                    variant={hasBuiltinStream(asset) ? 'outline' : 'default'}
                    className="h-8 text-xs"
                    disabled={!asset.online}
                    onClick={() => onOpenAssetControl(asset)}
                  >
                    轻量截屏点控
                  </Button>
                </>
              )}
            </>
          )}
        </div>
      </div>

      {backgroundOpsModes.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-emerald-500/35 bg-emerald-500/[0.07] px-3.5 py-2 text-xs">
          <div className="flex items-center gap-2 text-emerald-700 dark:text-emerald-300">
            <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-500 shadow-[0_0_6px_rgba(16,185,129,0.7)]" />
            <span>
              当前会话仍在后台保持连接（{backgroundOpsModes.map((m) => LIVE_OPS_LABELS[m]).join('、')}）
            </span>
          </div>
          <div className="flex flex-wrap items-center gap-1.5">
            {backgroundOpsModes.map((mode) => (
              <Button
                key={mode}
                type="button"
                size="sm"
                variant="outline"
                className="h-7 border-emerald-500/40 bg-emerald-500/10 px-2.5 text-xs text-emerald-700 hover:bg-emerald-500/20 dark:text-emerald-200"
                onClick={() => onOpenAssetOps(asset, mode)}
              >
                返回{LIVE_OPS_LABELS[mode]}
              </Button>
            ))}
          </div>
        </div>
      )}

      {/* Per-Device Stream Control Parameters (Desktop & Android terminals) */}
      {!isServerConsole && profile && profile !== 'harmony' && !selfLoop && (
        <AssetStreamParamsCard
          assetId={asset.id}
          isDesktopTarget={profile !== 'android'}
          streamPrefs={streamPrefs}
          variant="wide"
          onNotify={onNotify}
        />
      )}

      <div className="grid gap-3 sm:grid-cols-3">
        <div className="rounded-md border bg-card p-3.5 text-xs">
          <div className="text-muted-foreground">接入形态</div>
          <div className="mt-1 font-medium">
            {asset.is_primary_node
              ? '托管终端节点'
              : asset.host_node_id
                ? '经由节点代理 (Connector)'
                : '本地直连 (Direct)'}
          </div>
        </div>
        <div className="rounded-md border bg-card p-3.5 text-xs">
          <div className="text-muted-foreground">
            {asset.target_port ? '锁定目标端点' : '虚拟 IP'}
          </div>
          <div className="mt-1 font-mono font-medium">
            {asset.target_port
              ? `${asset.target_host || '127.0.0.1'}:${asset.target_port}`
              : asset.virtual_ip || '-'}
          </div>
        </div>
        <div className="rounded-md border bg-card p-3.5 text-xs">
          <div className="text-muted-foreground">9 位设备码 / 平台</div>
          <div className="mt-1 font-mono font-medium">
            {asset.host_node_code
              ? `${formatNodeCode(asset.host_node_code)} · ${asset.host_platform || '-'}`
              : 'Server 托管'}
          </div>
        </div>
      </div>

      {/* Asset Groups */}
      <div className="rounded-md border bg-card p-3.5 text-xs">
        <AssetGroupChipsEditor
          asset={asset}
          groups={groups}
          accessKey={accessKey}
          readOnly={readOnlyGroups ?? isLocalMobileMode}
          onChanged={() => onRefreshGroupsAndAssets?.()}
          onNotify={(msg, tone) => onNotify?.(msg, tone)}
          onSelectGroupFilter={onSelectGroupFilter}
        />
      </div>

      {/* Quick CLI Command */}
      <div className="space-y-2">
        <h2 className="text-xs font-medium text-muted-foreground">终端 / AI 接入命令</h2>
        <div className="flex items-center gap-2 rounded-md border bg-card px-3 py-2 font-mono text-xs">
          <span className="min-w-0 flex-1 break-all">{cliCmd}</span>
          <Button
            type="button"
            variant="ghost"
            size="icon"
            className="h-7 w-7 shrink-0"
            onClick={() => onCopyText('inspect-cmd', cliCmd)}
          >
            {copiedId === 'inspect-cmd' ? (
              <Check className="h-3.5 w-3.5 text-emerald-500" />
            ) : (
              <Copy className="h-3.5 w-3.5" />
            )}
          </Button>
        </div>
      </div>

      {/* Declared Actions */}
      {asset.actions.length > 0 && (
        <div className="space-y-2">
          <h2 className="text-xs font-medium text-muted-foreground">
            声明能力 / Actions ({asset.actions.length})
          </h2>
          <div className="divide-y divide-border/70 rounded-md border bg-card">
            {asset.actions.map((act) => (
              <div
                key={act.name}
                className="flex items-center justify-between gap-3 px-3.5 py-2.5 text-xs"
              >
                <div>
                  <code className="font-mono font-semibold text-foreground">{act.name}</code>
                  <p className="mt-0.5 text-muted-foreground">{act.description}</p>
                </div>
                <div className="flex items-center gap-2">
                  <Badge variant={act.dangerous ? 'warning' : 'outline'}>
                    {act.required_cap}
                  </Badge>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    className="h-7 text-xs"
                    onClick={() =>
                      onCopyText(`act-${act.name}`, `linkctl invoke ${asset.name} ${act.name}`)
                    }
                  >
                    复制调用
                  </Button>
                </div>
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
