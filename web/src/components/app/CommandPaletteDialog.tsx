import { useEffect, useMemo, useState } from 'react';
import { Zap } from 'lucide-react';
import { PlatformBadge } from '../PlatformIcons';
import { Dialog } from '../ui/dialog';
import { Input } from '../ui/input';
import { cn } from '../../lib/utils';
import { renderKindIcon } from './sharedUi';
import {
  assetEndpointSummary,
  type AssetSummary,
  type SystemViewId,
} from './types';

interface CommandPaletteDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  assets: AssetSummary[];
  isDesktopUnified: boolean;
  isServerConsole: boolean;
  serverConsoleUrl?: string;
  themeMode: 'light' | 'dark';
  onOpenAssetTab: (asset: AssetSummary) => void;
  onOpenSystemTab: (id: SystemViewId) => void;
  onOpenLanWebModal: () => void;
  onOpenQuickAdd: (kind?: string, port?: string) => void;
  onOpenSshImport: () => void;
  onToggleThemeMode: () => void;
}

type PaletteEntry =
  | { kind: 'asset'; key: string; asset: AssetSummary; run: () => void }
  | { kind: 'command'; key: string; label: string; run: () => void };

export function CommandPaletteDialog({
  open,
  onOpenChange,
  assets,
  isDesktopUnified,
  isServerConsole,
  serverConsoleUrl,
  themeMode,
  onOpenAssetTab,
  onOpenSystemTab,
  onOpenLanWebModal,
  onOpenQuickAdd,
  onOpenSshImport,
  onToggleThemeMode,
}: CommandPaletteDialogProps) {
  const [query, setQuery] = useState('');
  const [selectedIndex, setSelectedIndex] = useState(0);

  useEffect(() => {
    if (open) {
      setQuery('');
      setSelectedIndex(0);
    }
  }, [open]);

  const filteredAssets = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return assets;
    return assets.filter(
      (a) =>
        a.name.toLowerCase().includes(q) ||
        a.alias.toLowerCase().includes(q) ||
        a.kind.toLowerCase().includes(q) ||
        (a.virtual_ip || '').includes(q),
    );
  }, [assets, query]);

  const filteredCommands = useMemo(() => {
    const commands = [
      ...(!isServerConsole
        ? [
            {
              label: 'AI 中心 · ACP 管理（查看本机与其他机器的 ACP）',
              keywords: 'acp manage agent claude codex gemini scan 管理 扫描 对话 ai 中心',
              run: () => onOpenSystemTab('acp'),
            },
            {
              label: 'AI 中心 · AI Skill 与 P2P 设备控制',
              keywords: 'ai skill agent mcp ctl invoke action',
              run: () => onOpenSystemTab('skills'),
            },
            {
              label: '网络中心 · 组网与出口（TUN / Exit Node / SOCKS5 / 子网）',
              keywords: 'network exit node socks5 tun proxy vpn route subnet 网络中心 出口',
              run: () => onOpenSystemTab('exit'),
            },
            {
              label: '网络中心 · 端口映射与加密隧道（TCP / UDP 无 TUN）',
              keywords: 'network forwards port tunnel tcp udp 网络中心 端口映射',
              run: () => onOpenSystemTab('forwards'),
            },
            {
              label: '网络中心 · 网络抓包（HTTP/HTTPS/WS MITM · HAR/PCAP）',
              keywords: 'capture mitm netcap charles pcap har https 抓包 证书',
              run: () => onOpenSystemTab('capture'),
            },
            ...(isDesktopUnified
              ? [
                  {
                    label: '网络中心 · 局域网 Web 访问设置（开关与访问密码）',
                    keywords: 'lan web remote password wifi 局域网 密码 开关 网络中心',
                    run: onOpenLanWebModal,
                  },
                ]
              : []),
            {
              label: '打开：SSH 集群批量执行与多主机同屏终端',
              keywords: 'ssh cluster batch exec grid terminal',
              run: () => onOpenSystemTab('cluster'),
            },
            {
              label: '打开：设置（本机节点 / 串流偏好 / 外观主题 / 应用更新）',
              keywords: 'settings preferences theme stream update 设置 串流 主题',
              run: () => onOpenSystemTab('settings'),
            },
          ]
        : [
            {
              label: '打开：设置与更新',
              keywords: 'settings update version 设置 更新',
              run: () => onOpenSystemTab('settings'),
            },
          ]),
      {
        label: '网络中心 · 轻网关与泛域名反代（NPM / SSL / Spaceship DNS）',
        keywords:
          'network gateway nginx proxy manager npm reverse proxy ssl tls acme spaceship dns wildcard 网络中心 轻网关 泛域名',
        run: () => onOpenSystemTab('gateway'),
      },
      {
        label: '网络中心 · 网络拓扑图与设备互联（P2P / Relay / Mesh）',
        keywords: 'network topology graph p2p relay mesh group 网络中心 网络拓扑 互联',
        run: () => onOpenSystemTab('topology'),
      },
      {
        label: '安全与凭据 · 账号与密钥库（SSH / MySQL / S3 / RDP）',
        keywords: 'security credentials vault password key ssh mysql s3 rdp 安全 凭据 密钥',
        run: () => onOpenSystemTab('credentials'),
      },
      {
        label: '安全与凭据 · 入网访问码与终端入网',
        keywords: 'security keys join token access 安全 访问码 入网',
        run: () => onOpenSystemTab('keys'),
      },
      {
        label: '安全与凭据 · 策略与审计中心（Allow / Deny 规则 & 流水）',
        keywords: 'security audit logs policy allow deny rules approval 安全 审计 策略',
        run: () => onOpenSystemTab('audit'),
      },
      {
        label: '登记外部服务资产（SSH / MySQL / Redis / Docker / S3 / IoT）',
        keywords:
          'add external service ssh mysql redis docker s3 bucket minio oss iot postgres sqlite http',
        run: () => onOpenQuickAdd('ssh', '22'),
      },
      {
        label: '登记 S3 对象存储资产（AWS S3 / MinIO / R2 / OSS）',
        keywords: 's3 object storage bucket minio oss r2 cos 对象存储',
        run: () => onOpenQuickAdd('s3', '9000'),
      },
      {
        label: '登记 Elasticsearch / OpenSearch 资产',
        keywords: 'es elasticsearch opensearch search log index 索引 搜索',
        run: () => onOpenQuickAdd('elasticsearch', '9200'),
      },
      {
        label: '导入：批量解析 ~/.ssh/config 主机配置',
        keywords: 'import ssh config',
        run: onOpenSshImport,
      },
      {
        label: themeMode === 'dark' ? '切换为浅色主题' : '切换为深色主题',
        keywords: 'theme dark light',
        run: onToggleThemeMode,
      },
    ];
    const q = query.trim().toLowerCase();
    if (!q) return commands;
    return commands.filter(
      (cmd) => cmd.label.toLowerCase().includes(q) || cmd.keywords.includes(q),
    );
  }, [
    isDesktopUnified,
    isServerConsole,
    themeMode,
    query,
    onOpenSystemTab,
    onOpenLanWebModal,
    onOpenQuickAdd,
    onOpenSshImport,
    onToggleThemeMode,
  ]);

  const flatEntries: PaletteEntry[] = useMemo(
    () => [
      ...filteredAssets.map<PaletteEntry>((a) => ({
        kind: 'asset',
        key: `asset:${a.id}`,
        asset: a,
        run: () => onOpenAssetTab(a),
      })),
      ...filteredCommands.map<PaletteEntry>((cmd) => ({
        kind: 'command',
        key: `cmd:${cmd.label}`,
        label: cmd.label,
        run: cmd.run,
      })),
    ],
    [filteredAssets, filteredCommands, onOpenAssetTab],
  );

  useEffect(() => {
    setSelectedIndex(0);
  }, [query]);

  const handleKeyDown = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (flatEntries.length === 0) return;
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setSelectedIndex((prev) => (prev + 1) % flatEntries.length);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      setSelectedIndex((prev) => (prev - 1 + flatEntries.length) % flatEntries.length);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const entry = flatEntries[selectedIndex];
      if (entry) {
        entry.run();
        onOpenChange(false);
      }
    }
  };

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="命令面板"
      description="快速切换资产、登记外部服务或切换界面功能"
      className="max-w-md"
    >
      <div className="space-y-3">
        <Input
          autoFocus
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={handleKeyDown}
          placeholder="输入资产名或命令（如 mysql、s3、keys、audit）…"
          className="h-8 text-xs"
        />
        <div className="max-h-64 space-y-1 overflow-y-auto text-xs">
          {filteredAssets.map((a, idx) => (
            <button
              key={a.id}
              type="button"
              onMouseEnter={() => setSelectedIndex(idx)}
              onClick={() => {
                onOpenAssetTab(a);
                onOpenChange(false);
              }}
              className={cn(
                'flex w-full items-center justify-between rounded-md px-2.5 py-2 transition-colors',
                selectedIndex === idx ? 'bg-accent text-foreground' : 'hover:bg-accent',
              )}
            >
              <span className="flex items-center gap-2">
                {renderKindIcon(a.kind, 'h-4 w-4 shrink-0', a.host_platform, a.is_primary_node)}
                <span className="font-medium">{a.name}</span>
                <PlatformBadge
                  platform={a.host_platform}
                  kind={a.kind}
                  isPrimaryNode={a.is_primary_node}
                  compact
                />
              </span>
              <span className="font-mono text-[11px] text-muted-foreground">
                {assetEndpointSummary(a)}
              </span>
            </button>
          ))}
          <div className="my-1 border-t pt-1">
            {filteredCommands.map((cmd, idx) => {
              const entryIdx = filteredAssets.length + idx;
              return (
                <button
                  key={cmd.label}
                  type="button"
                  onMouseEnter={() => setSelectedIndex(entryIdx)}
                  onClick={() => {
                    cmd.run();
                    onOpenChange(false);
                  }}
                  className={cn(
                    'flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left transition-colors',
                    selectedIndex === entryIdx
                      ? 'bg-accent text-foreground'
                      : 'text-muted-foreground hover:bg-accent hover:text-foreground',
                  )}
                >
                  <Zap className="h-3.5 w-3.5 shrink-0" />
                  <span>{cmd.label}</span>
                </button>
              );
            })}
          </div>
        </div>
      </div>
    </Dialog>
  );
}
