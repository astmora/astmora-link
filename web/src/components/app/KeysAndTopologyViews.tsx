import { Suspense, lazy, useState } from 'react';
import { Ban, Check, Copy } from 'lucide-react';
import { isUserGroup } from '../../lib/groupsApi';
import { Button } from '../ui/button';
import { Input, Label } from '../ui/input';
import { LazyPaneFallback } from './sharedUi';
import type {
  AssetSummary,
  CreatedGroupInfo,
  MintedKeyInfo,
} from './types';

const NetworkTopologyGraph = lazy(() =>
  import('../NetworkTopologyGraph').then((m) => ({ default: m.NetworkTopologyGraph })),
);

interface KeysOnboardingViewProps {
  accessKey: string;
  effectiveServerUrl: string;
  mintedKey: MintedKeyInfo | null;
  copiedId: string | null;
  onMintedKeyChange: (key: MintedKeyInfo | null) => void;
  onCopyText: (id: string, value: string) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function KeysOnboardingView({
  accessKey,
  effectiveServerUrl,
  mintedKey,
  copiedId,
  onMintedKeyChange,
  onCopyText,
  onNotify,
}: KeysOnboardingViewProps) {
  const [revokeKeyId, setRevokeKeyId] = useState('');

  async function handleMintKey(kind: 'join' | 'login' | 'share') {
    try {
      const resp = await fetch('/api/v1/keys', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(accessKey.trim() && accessKey.trim() !== '__lan_cookie__'
            ? { Authorization: `Bearer ${accessKey.trim()}` }
            : {}),
        },
        body: JSON.stringify({
          kind,
          label:
            kind === 'join'
              ? 'console-node-join'
              : kind === 'share'
                ? 'console-temp-share'
                : 'console-personal-key',
          max_uses: kind === 'join' ? 16 : kind === 'share' ? 5 : null,
        }),
      });
      const data = await resp.json();
      if (!resp.ok) {
        onNotify(data.error || '签发失败', 'error');
        return;
      }
      onMintedKeyChange({ kind: data.kind, key: data.access_key, id: data.key_id });
      onNotify(`已签发 ${kind} 访问码`);
    } catch (err) {
      onNotify(String(err), 'error');
    }
  }

  async function handleRevokeKey(e: React.FormEvent) {
    e.preventDefault();
    const id = revokeKeyId.trim();
    if (!id) return;
    try {
      const resp = await fetch(`/api/v1/keys/${encodeURIComponent(id)}/revoke`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(accessKey.trim() && accessKey.trim() !== '__lan_cookie__'
            ? { Authorization: `Bearer ${accessKey.trim()}` }
            : {}),
        },
        body: JSON.stringify({ reason: 'revoked from MoraLink console' }),
      });
      const data = await resp.json();
      if (!resp.ok) {
        onNotify(data.error || '吊销失败', 'error');
        return;
      }
      setRevokeKeyId('');
      onNotify(`已广播秒级吊销 (${id})，活跃连接 <1s 断开`);
    } catch (err) {
      onNotify(String(err), 'error');
    }
  }

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      <div className="border-b border-border/70 pb-4">
        <h1 className="text-base font-semibold tracking-tight">访问码与终端入网</h1>
        <p className="mt-0.5 text-xs text-muted-foreground">
          服务端仅存 BLAKE3 哈希；明文仅展示一次，吊销后 1 秒内广播断开活跃隧道
        </p>
      </div>

      <div className="grid gap-3 md:grid-cols-3">
        {[
          {
            kind: 'join' as const,
            title: '节点入网码 (Join Key)',
            desc: '用于电脑、手机、服务器运行 astmora-node join 绑定硬件密钥',
            btn: '生成 Join Key',
            variant: 'default' as const,
          },
          {
            kind: 'login' as const,
            title: '个人访问码 (Login Key)',
            desc: '用于 Web 主控台、moralink CLI 或 AI Agent 直接鉴权',
            btn: '生成 Login Key',
            variant: 'secondary' as const,
          },
          {
            kind: 'share' as const,
            title: '临时共享码 (Share Key)',
            desc: '受限作用域、默认限次 5 次，用完随时秒级吊销',
            btn: '生成 Share Key',
            variant: 'outline' as const,
          },
        ].map((item) => (
          <div
            key={item.kind}
            className="flex flex-col justify-between rounded-md border border-border/70 bg-card p-4"
          >
            <div className="space-y-1">
              <div className="text-xs font-semibold">{item.title}</div>
              <p className="text-[11px] leading-relaxed text-muted-foreground">{item.desc}</p>
            </div>
            <Button
              type="button"
              size="sm"
              variant={item.variant}
              className="mt-4 h-7 w-full text-xs"
              onClick={() => void handleMintKey(item.kind)}
            >
              {item.btn}
            </Button>
          </div>
        ))}
      </div>

      {mintedKey && (
        <div className="space-y-2.5 rounded-md border border-emerald-500/40 bg-emerald-500/5 p-4 text-xs">
          <div className="flex items-center justify-between">
            <span className="font-semibold">新签发密钥（仅展示一次）</span>
            <span className="font-mono text-[11px] text-muted-foreground">
              {mintedKey.kind} · {mintedKey.id}
            </span>
          </div>
          <div className="flex items-center gap-2 rounded border bg-background px-3 py-2 font-mono">
            <span className="min-w-0 flex-1 break-all">{mintedKey.key}</span>
            <Button
              type="button"
              size="icon"
              variant="ghost"
              className="h-7 w-7 shrink-0"
              onClick={() => onCopyText('minted', mintedKey.key)}
            >
              {copiedId === 'minted' ? (
                <Check className="h-3.5 w-3.5 text-emerald-500" />
              ) : (
                <Copy className="h-3.5 w-3.5" />
              )}
            </Button>
          </div>
          {mintedKey.kind === 'join' && (
            <div className="rounded bg-muted px-3 py-2 font-mono text-[11px] text-muted-foreground">
              astmora-node join --server {effectiveServerUrl} --key {mintedKey.key} --name
              my-device --kind desktop
            </div>
          )}
        </div>
      )}

      <div className="space-y-3 rounded-md border border-border/70 bg-card p-4">
        <div className="flex items-center gap-1.5 text-xs font-semibold">
          <Ban className="h-3.5 w-3.5 text-destructive" />
          <span>秒级吊销访问码</span>
        </div>
        <form onSubmit={(e) => void handleRevokeKey(e)} className="flex flex-col gap-2 sm:flex-row">
          <Input
            value={revokeKeyId}
            onChange={(e) => setRevokeKeyId(e.target.value)}
            placeholder="输入 Key ID（例如 key_01a2...）"
            className="h-8 font-mono text-xs"
          />
          <Button type="submit" size="sm" variant="destructive" className="h-8 text-xs">
            立即吊销
          </Button>
        </form>
      </div>
    </div>
  );
}

interface TopologyGroupsViewProps {
  accessKey: string;
  localToken: string;
  isLocalMobileMode: boolean;
  clientIsLocal: boolean;
  selfNodeId: string;
  domainId: string;
  relayAddrs: string[];
  assets: AssetSummary[];
  groups?: { id: string; name: string; topology: string }[];
  onRefreshGroupsAndAssets?: () => Promise<void> | void;
  onOpenAssetTab: (asset: AssetSummary) => void;
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function TopologyGroupsView({
  accessKey,
  localToken,
  isLocalMobileMode,
  clientIsLocal,
  selfNodeId,
  domainId,
  relayAddrs,
  assets,
  groups,
  onRefreshGroupsAndAssets,
  onOpenAssetTab,
  onNotify,
}: TopologyGroupsViewProps) {
  const [groupName, setGroupName] = useState('');
  const [createdGroups, setCreatedGroups] = useState<CreatedGroupInfo[]>([]);

  const displayedGroups = (groups && groups.length > 0 ? groups : createdGroups).filter(isUserGroup);

  async function handleCreateGroup(e: React.FormEvent) {
    e.preventDefault();
    if (!groupName.trim()) return;
    try {
      const resp = await fetch('/api/v1/groups', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(accessKey.trim() && accessKey.trim() !== '__lan_cookie__'
            ? { Authorization: `Bearer ${accessKey.trim()}` }
            : {}),
        },
        body: JSON.stringify({
          name: groupName.trim(),
          topology: 'isolated',
        }),
      });
      const data = await resp.json();
      if (!resp.ok) {
        onNotify(data.error || '创建分组失败', 'error');
        return;
      }
      setCreatedGroups((prev) => [data, ...prev]);
      setGroupName('');
      onNotify(`已创建分组 · ${data.name}`);
      await onRefreshGroupsAndAssets?.();
    } catch (err) {
      onNotify(String(err), 'error');
    }
  }

  return (
    <div className="space-y-4 px-4 py-4 sm:px-6 sm:py-5">
      <div className="border-b border-border/70 pb-4">
        <h1 className="text-base font-semibold tracking-tight">网络拓扑与设备互联</h1>
        <p className="mt-0.5 text-xs text-muted-foreground">
          实时展示控制面星形心跳、Noise IK P2P 直连 / Relay 中继链路、Exit 出口路径、Mesh 组网与
          Connector 服务节点
        </p>
      </div>

      <Suspense fallback={<LazyPaneFallback />}>
        <NetworkTopologyGraph
          accessKey={accessKey}
          localToken={localToken}
          isLocalMobileMode={isLocalMobileMode}
          clientIsLocal={clientIsLocal}
          selfNodeId={selfNodeId}
          domainId={domainId}
          relayAddrs={relayAddrs}
          assets={assets}
          onOpenAssetById={(aid) => {
            const matched = assets.find((x) => x.id === aid);
            if (matched) onOpenAssetTab(matched);
          }}
          onGroupsLoaded={(gs) => {
            const next = gs.map((g) => ({ id: g.id, name: g.name, topology: g.topology }));
            setCreatedGroups((prev) => {
              if (
                prev.length === next.length &&
                prev.every(
                  (p, idx) =>
                    p.id === next[idx].id &&
                    p.name === next[idx].name &&
                    p.topology === next[idx].topology,
                )
              ) {
                return prev;
              }
              return next;
            });
          }}
        />
      </Suspense>

      <div className={isLocalMobileMode || domainId === 'lan.local' ? 'grid gap-4' : 'grid gap-4 md:grid-cols-2'}>
        {!isLocalMobileMode && domainId !== 'lan.local' && (
          <div className="rounded-md border border-border/70 bg-card p-4">
            <div className="mb-3 text-xs font-semibold">创建资产分组</div>
            <form onSubmit={(e) => void handleCreateGroup(e)} className="space-y-3">
              <div className="space-y-1.5">
                <Label htmlFor="grp-name" className="text-xs">
                  分组名称
                </Label>
                <Input
                  id="grp-name"
                  value={groupName}
                  onChange={(e) => setGroupName(e.target.value)}
                  placeholder="例如：生产环境 / 家庭设备 / 数据库"
                  className="h-8 text-xs"
                  required
                />
              </div>
              <Button type="submit" size="sm" className="h-8 w-full text-xs">
                创建分组
              </Button>
            </form>
          </div>
        )}

        <div className="space-y-2.5 rounded-md border border-border/70 bg-card p-4 text-xs">
          <div className="font-semibold">零信任拓扑说明</div>
          <div className="space-y-2 text-[11px] leading-relaxed text-muted-foreground">
            <p>
              • <strong className="text-foreground">星形轻待机 O(N)</strong>
              ：所有终端仅与 Server 维持 1 条心跳通道，无 N×N 后台耗电探测。
            </p>
            <p>
              • <strong className="text-foreground">按需 P2P 热迁移</strong>
              ：发起访问时 Relay 抢跑建链，后台打洞成功后无感切换直连。
            </p>
            <p>
              • <strong className="text-foreground">双重锁主权</strong>：最终权限 = Server 票据 ∩
              终端本地策略，个人手机默认仅主控单向。
            </p>
          </div>
          {displayedGroups.length > 0 && (
            <div className="space-y-1 border-t pt-2.5">
              {displayedGroups.map((g) => (
                <div
                  key={g.id}
                  className="flex items-center justify-between rounded bg-muted px-2.5 py-1 text-[11px]"
                >
                  <span className="font-medium text-foreground">{g.name}</span>
                </div>
              ))}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
