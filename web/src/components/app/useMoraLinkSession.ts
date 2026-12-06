import { useEffect, useRef, useState } from 'react';
import { groupsApi, type AssetGroupSummary } from '../../lib/groupsApi';
import { opsApi, type OpsCredentialView } from '../../lib/opsApi';
import { DEFAULT_SERVER_URL_PLACEHOLDER } from '../../lib/ports';
import type {
  AndroidHostStatus,
  AssetSummary,
  DesktopNodeControlPayload,
  LocalNodeStatus,
  ServerHealth,
} from './types';

interface LanRemoteBoot {
  lan_web: boolean;
  host_name: string;
  same_host: boolean;
  authenticated: boolean;
}

interface UseMoraLinkSessionParams {
  localToken: string;
  desktopLocalToken: string;
  isDesktopUnified: boolean;
  isLanRemoteMode: boolean;
  lanRemoteBoot: LanRemoteBoot | undefined;
  isLocalMobileMode: boolean;
  notify: (text: string, tone?: 'default' | 'error') => void;
  onLoggedOut: () => void;
}

export function useMoraLinkSession({
  localToken,
  desktopLocalToken,
  isDesktopUnified,
  isLanRemoteMode,
  lanRemoteBoot,
  isLocalMobileMode,
  notify,
  onLoggedOut,
}: UseMoraLinkSessionParams) {
  const [lanHostName, setLanHostName] = useState<string>(
    () => lanRemoteBoot?.host_name || 'MoraLink Host',
  );
  const [lanSameHost, setLanSameHost] = useState<boolean>(() => Boolean(lanRemoteBoot?.same_host));
  const [lanWebBusy, setLanWebBusy] = useState(false);

  const [health, setHealth] = useState<ServerHealth | null>(null);
  const [localNodeStatus, setLocalNodeStatus] = useState<LocalNodeStatus | null>(null);
  const [assets, setAssets] = useState<AssetSummary[]>([]);
  const [groups, setGroups] = useState<AssetGroupSummary[]>([]);
  const [vaultCredentials, setVaultCredentials] = useState<OpsCredentialView[]>([]);
  const [loading, setLoading] = useState(false);

  const [accessKey, setAccessKey] = useState<string>(() => {
    if (isLanRemoteMode) {
      return (
        sessionStorage.getItem('moralink_lan_token') ||
        (lanRemoteBoot?.authenticated ? '__lan_cookie__' : '')
      );
    }
    return localStorage.getItem('astmora_access_key') || '';
  });
  const [authed, setAuthed] = useState<boolean>(() => {
    if (isLanRemoteMode) {
      return Boolean(lanRemoteBoot?.authenticated || sessionStorage.getItem('moralink_lan_token'));
    }
    return isLocalMobileMode || Boolean(localStorage.getItem('astmora_access_key'));
  });

  const [loginTab, setLoginTab] = useState<'password' | 'key'>('password');
  const [desktopServerUrl, setDesktopServerUrl] = useState<string>(
    () => localStorage.getItem('moralink_desktop_server') || '',
  );
  const [desktopJoinName, setDesktopJoinName] = useState<string>('');
  const [desktopJoinKey, setDesktopJoinKey] = useState<string>('');
  const [desktopNodeBusy, setDesktopNodeBusy] = useState(false);
  const [username, setUsername] = useState('admin');
  const [password, setPassword] = useState('');
  const [keyInput, setKeyInput] = useState('');
  const [authError, setAuthError] = useState('');
  const [submitting, setSubmitting] = useState(false);

  // Local mobile host state
  const [localNodeRunning, setLocalNodeRunning] = useState(false);
  const [localMobileNodeId, setLocalMobileNodeId] = useState('');
  const [localMobileNodeCode, setLocalMobileNodeCode] = useState('');
  const [localMobileVip, setLocalMobileVip] = useState('');
  const [localMobileVpnActive, setLocalMobileVpnActive] = useState(false);
  const [androidHostStatus, setAndroidHostStatus] = useState<AndroidHostStatus | null>(null);
  const [mobileHasKey, setMobileHasKey] = useState(false);
  const [localMode, setLocalMode] = useState('');
  const [joinServer, setJoinServer] = useState('');
  const [joinKey, setJoinKey] = useState('');
  const [joinName, setJoinName] = useState('');
  const [mobileLoginServer, setMobileLoginServer] = useState('');
  const [mobileLoginUser, setMobileLoginUser] = useState('admin');
  const [mobileLoginPass, setMobileLoginPass] = useState('');

  const lastAndroidHostRawRef = useRef('');
  const groupsReqSeqRef = useRef(0);
  const assetsReqSeqRef = useRef(0);
  const reloadPendingRef = useRef(false);

  async function checkDesktopTokenRotatedAndReload() {
    if (!isDesktopUnified || reloadPendingRef.current) return;
    try {
      const pingResp = await fetch('/api/local/ping', { cache: 'no-store' });
      if (!pingResp.ok) return;
      const ping = (await pingResp.json().catch(() => null)) as { ok?: boolean } | null;
      if (ping?.ok !== false) {
        reloadPendingRef.current = true;
        window.location.reload();
      }
    } catch {
      // ignore transient network errors while daemon restarts
    }
  }

  function refreshAndroidHostStatus() {
    if (typeof window === 'undefined') return;
    const bridge = window.MoraLinkAndroid || window.MoraLinkHarmony;
    if (!bridge?.getHostStatusJson) return;
    if (typeof document !== 'undefined' && document.hidden) return;
    try {
      const raw = bridge.getHostStatusJson();
      if (!raw || raw === lastAndroidHostRawRef.current) return;
      lastAndroidHostRawRef.current = raw;
      const parsed = JSON.parse(raw) as AndroidHostStatus;
      setAndroidHostStatus(parsed);
      if (typeof parsed.node_running === 'boolean') {
        setLocalNodeRunning(parsed.node_running);
      }
      if (parsed.tun_vip && parsed.tun_vip !== 'null') {
        setLocalMobileVip(parsed.tun_vip);
      }
      if (typeof parsed.tun_active === 'boolean') {
        setLocalMobileVpnActive(parsed.tun_active);
      }
    } catch {
      // ignore
    }
  }

  useEffect(() => {
    if (
      !isLocalMobileMode ||
      typeof window === 'undefined' ||
      !(window.MoraLinkAndroid || window.MoraLinkHarmony)
    ) {
      return;
    }
    refreshAndroidHostStatus();
    const timer = window.setInterval(refreshAndroidHostStatus, 3000);
    const onFocus = () => refreshAndroidHostStatus();
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [isLocalMobileMode]);

  async function refreshCredentials(keyOverride?: string) {
    const activeKey = (keyOverride ?? accessKey).trim();
    if (!activeKey) return;
    try {
      const list = await opsApi.listCredentials(activeKey);
      setVaultCredentials(list);
    } catch {
      // ignore
    }
  }

  useEffect(() => {
    if (!isLocalMobileMode) return;
    if (mobileHasKey && localToken) {
      setAccessKey(localToken);
      void refreshCredentials(localToken);
    } else {
      setAccessKey('');
    }
  }, [isLocalMobileMode, mobileHasKey, localToken]);

  async function refreshGroups(keyOverride?: string) {
    const activeKey = (keyOverride ?? accessKey).trim();
    if (!isLocalMobileMode && !isLanRemoteMode && !activeKey) return;
    if (isLanRemoteMode && !activeKey && !lanRemoteBoot?.authenticated) return;
    const reqSeq = ++groupsReqSeqRef.current;
    try {
      const list = await groupsApi.list(activeKey, {
        isLocalMobileMode,
        localToken,
      });
      if (reqSeq === groupsReqSeqRef.current) {
        setGroups(list);
      }
    } catch {
      // Backward compatibility: older control servers without GET /api/v1/groups
    }
  }

  async function refreshAssets(keyOverride?: string) {
    const activeKey = (keyOverride ?? accessKey).trim();
    if (!isLocalMobileMode && !isLanRemoteMode && !activeKey) return false;
    if (isLanRemoteMode && !activeKey && !lanRemoteBoot?.authenticated) return false;
    const reqSeq = ++assetsReqSeqRef.current;
    setLoading(true);
    try {
      const lanHeaders: Record<string, string> =
        activeKey && activeKey !== '__lan_cookie__'
          ? { Authorization: `Bearer ${activeKey}` }
          : {};
      const resp = isLocalMobileMode
        ? await fetch('/api/local/assets', {
            headers: { Authorization: `Bearer ${localToken}` },
          })
        : isLanRemoteMode
          ? await fetch('/api/v1/assets', { headers: lanHeaders })
          : await fetch('/api/v1/assets', {
              headers: { Authorization: `Bearer ${activeKey}` },
            });
      const data = await resp.json();
      if (!resp.ok) {
        if (isLanRemoteMode) {
          if (resp.status === 401) {
            sessionStorage.removeItem('moralink_lan_token');
            setAccessKey('');
            setAuthed(false);
            setAuthError('局域网会话已失效或被宿主机关闭，请重新输入密码');
          } else {
            setAuthError(data.error || '加载资产失败');
          }
          return false;
        }
        setAuthError(data.error || '访问码无效或已吊销');
        if (resp.status === 401 || resp.status === 403) {
          setAuthed(false);
          localStorage.removeItem('astmora_access_key');
        } else if (data.code === 'server_not_configured') {
          setAuthed(false);
        }
        return false;
      }
      if (reqSeq !== assetsReqSeqRef.current) {
        return true;
      }
      const list = isLocalMobileMode ? data.assets || [] : data;
      setAssets(list);
      setAuthed(true);
      setAuthError('');
      if (isLanRemoteMode) {
        const effKey = activeKey || '__lan_cookie__';
        setAccessKey(effKey);
        if (activeKey && activeKey !== '__lan_cookie__') {
          sessionStorage.setItem('moralink_lan_token', activeKey);
        }
        void refreshCredentials(effKey);
      } else if (!isLocalMobileMode) {
        setAccessKey(activeKey);
        localStorage.setItem('astmora_access_key', activeKey);
        void refreshCredentials(activeKey);
      }
      return true;
    } catch (err) {
      setAuthError(String(err));
      return false;
    } finally {
      if (reqSeq === assetsReqSeqRef.current) {
        setLoading(false);
      }
    }
  }

  async function refreshHealth(lanTokenOverride?: string) {
    try {
      if (isLocalMobileMode) {
        const r = await fetch('/api/local/status', {
          headers: { Authorization: `Bearer ${localToken}` },
        }).then((x) => x.json());
        if (r.ok) {
          setLocalNodeRunning(Boolean(r.node_running));
          setLocalMobileNodeId(String(r.node_id || ''));
          setLocalMobileNodeCode(String(r.node_code || ''));
          setLocalMobileVip(String(r.virtual_ip || ''));
          setLocalMobileVpnActive(Boolean(r.vpn_active));
          setMobileHasKey(Boolean(r.has_access_key));
          setLocalMode(String(r.mode || ''));
          if (r.server_url) {
            setJoinServer((prev) => prev || String(r.server_url));
            setMobileLoginServer((prev) => prev || String(r.server_url));
          }
          if (r.node_name) {
            setJoinName((prev) => prev || String(r.node_name));
          }
          setHealth({
            ok: true,
            bundle_id: r.bundle_id,
            domain_id: r.server_url || 'local-mobile-console',
            server_root_pubkey: r.node_id,
            relay_addrs: [],
            online_nodes: r.vpn_active ? 1 : 0,
          });
        }
        return;
      }
      if (isLanRemoteMode) {
        const tok = (lanTokenOverride ?? accessKey).trim();
        const lanHeaders: Record<string, string> =
          tok && tok !== '__lan_cookie__' ? { Authorization: `Bearer ${tok}` } : {};
        const infoResp = await fetch('/api/local/lan/info');
        if (infoResp.ok) {
          const info = (await infoResp.json()) as {
            host_name?: string;
            same_host?: boolean;
            authenticated?: boolean;
          };
          if (info.host_name) setLanHostName(info.host_name);
          if (typeof info.same_host === 'boolean') setLanSameHost(info.same_host);
        }
        if (!tok && !lanRemoteBoot?.authenticated) return;
        const lr = await fetch('/api/local/status', { headers: lanHeaders });
        if (lr.status === 401) {
          sessionStorage.removeItem('moralink_lan_token');
          setAccessKey('');
          setAuthed(false);
          return;
        }
        if (lr.ok) {
          const ldata = (await lr.json()) as LocalNodeStatus;
          setLocalNodeStatus(ldata);
          if (ldata.self_node_name) setLanHostName(ldata.self_node_name);
          if (typeof ldata.lan_same_host === 'boolean') setLanSameHost(ldata.lan_same_host);
        }
        const hr = await fetch('/api/v1/health', { headers: lanHeaders });
        if (hr.ok) setHealth(await hr.json());
        return;
      }
      let serverReady = true;
      if (desktopLocalToken) {
        const lr = await fetch('/api/local/status', {
          headers: { Authorization: `Bearer ${desktopLocalToken}` },
          cache: 'no-store',
        });
        if (lr.status === 401 && isDesktopUnified) {
          await checkDesktopTokenRotatedAndReload();
          return;
        }
        if (lr.ok) {
          const ldata = (await lr.json()) as LocalNodeStatus;
          setLocalNodeStatus(ldata);
          if (ldata.server_url) {
            const srv = String(ldata.server_url);
            setDesktopServerUrl((prev) => prev || srv);
            localStorage.setItem('moralink_desktop_server', srv);
          }
          if (ldata.self_node_name) {
            setDesktopJoinName((prev) => prev || String(ldata.self_node_name));
          }
          if (ldata.unified_app) {
            serverReady = Boolean(ldata.server_configured);
            if (ldata.access_key && !localStorage.getItem('astmora_access_key')) {
              localStorage.setItem('astmora_access_key', ldata.access_key);
              setAccessKey(ldata.access_key);
              void refreshAssets(ldata.access_key);
              void refreshGroups(ldata.access_key);
            }
          }
        }
      }
      if (!serverReady) {
        setHealth(null);
        return;
      }
      const r = await fetch('/api/v1/health').then((x) => x.json());
      setHealth(r);
      if (
        !isDesktopUnified &&
        !isLocalMobileMode &&
        !isLanRemoteMode &&
        !localToken &&
        r?.role === 'standby' &&
        typeof r?.active_server_url === 'string' &&
        r.active_server_url.startsWith('http')
      ) {
        try {
          const targetOrigin = new URL(r.active_server_url).origin;
          if (targetOrigin && targetOrigin !== window.location.origin) {
            window.location.replace(r.active_server_url);
          }
        } catch {
          // ignore invalid URL
        }
      }
    } catch {
      setHealth(null);
    }
  }

  async function handlePasswordLogin(e: React.FormEvent) {
    e.preventDefault();
    setSubmitting(true);
    setAuthError('');
    try {
      if (isDesktopUnified) {
        const srv = desktopServerUrl.trim();
        if (!srv) {
          setAuthError(`请先填写主控台服务端地址（如 ${DEFAULT_SERVER_URL_PLACEHOLDER}）`);
          return;
        }
        const resp = await fetch('/api/local/login', {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Authorization: `Bearer ${desktopLocalToken}`,
          },
          body: JSON.stringify({
            server_url: srv,
            username,
            password,
            label: 'moralink-desktop',
          }),
        });
        const data = await resp.json();
        if (!resp.ok || data.ok === false || !data.access_key) {
          setAuthError(data.error || '连接服务端或登录失败');
          return;
        }
        localStorage.setItem('moralink_desktop_server', data.server_url || srv);
        setDesktopServerUrl(data.server_url || srv);
        setPassword('');
        await refreshHealth();
        const ok = await refreshAssets(data.access_key);
        if (ok) {
          void refreshGroups(data.access_key);
          notify(`已登录工作空间 · ${data.username || username}`);
        }
        return;
      }

      const resp = await fetch('/api/v1/auth/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ username, password, label: 'moralink-console' }),
      });
      const data = await resp.json();
      if (!resp.ok || !data.access_key) {
        setAuthError(data.error || '账号或密码错误');
        return;
      }
      setPassword('');
      const ok = await refreshAssets(data.access_key);
      if (ok) {
        void refreshGroups(data.access_key);
        notify(`已登录工作空间 · ${data.username}`);
      }
    } catch (err) {
      setAuthError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleKeyLogin(e: React.FormEvent) {
    e.preventDefault();
    if (!keyInput.trim()) return;
    setSubmitting(true);
    setAuthError('');
    try {
      if (isDesktopUnified) {
        const srv = desktopServerUrl.trim();
        if (!srv) {
          setAuthError(`请先填写主控台服务端地址（如 ${DEFAULT_SERVER_URL_PLACEHOLDER}）`);
          return;
        }
        const resp = await fetch('/api/local/login', {
          method: 'POST',
          headers: {
            'Content-Type': 'application/json',
            Authorization: `Bearer ${desktopLocalToken}`,
          },
          body: JSON.stringify({
            server_url: srv,
            access_key: keyInput.trim(),
          }),
        });
        const data = await resp.json();
        if (!resp.ok || data.ok === false) {
          setAuthError(data.error || '访问码验证失败');
          return;
        }
        localStorage.setItem('moralink_desktop_server', data.server_url || srv);
        setDesktopServerUrl(data.server_url || srv);
        await refreshHealth();
        const ok = await refreshAssets(keyInput.trim());
        if (ok) {
          void refreshGroups(keyInput.trim());
          setKeyInput('');
          notify('已通过个人访问码连接');
        }
        return;
      }
      const ok = await refreshAssets(keyInput.trim());
      if (ok) {
        void refreshGroups(keyInput.trim());
        setKeyInput('');
        notify('已通过个人访问码连接');
      }
    } catch (err) {
      setAuthError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleLanUnlock(pw: string) {
    setSubmitting(true);
    setAuthError('');
    try {
      const resp = await fetch('/api/local/lan/login', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password: pw }),
      });
      const data = await resp.json();
      if (!resp.ok || data.ok === false || !data.lan_token) {
        setAuthError(data.error || '局域网访问密码错误');
        return;
      }
      const tok = String(data.lan_token);
      sessionStorage.setItem('moralink_lan_token', tok);
      setAccessKey(tok);
      if (data.host_name) setLanHostName(String(data.host_name));
      if (typeof data.same_host === 'boolean') setLanSameHost(data.same_host);
      setAuthed(true);
      setAuthError('');
      await refreshHealth(tok);
      await Promise.all([refreshAssets(tok), refreshGroups(tok)]);
      notify(`已解锁局域网控制台 · 宿主机 ${data.host_name || lanHostName}`);
    } catch (err) {
      setAuthError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleLanWebUpdate(payload: {
    enabled?: boolean;
    port?: number;
    password?: string;
    revoke_sessions?: boolean;
  }): Promise<boolean> {
    if (!desktopLocalToken) return false;
    setLanWebBusy(true);
    try {
      const resp = await fetch('/api/local/lan-web', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${desktopLocalToken}`,
        },
        body: JSON.stringify(payload),
      });
      const data = await resp.json();
      if (data?.lan_web) {
        setLocalNodeStatus((prev) => (prev ? { ...prev, lan_web: data.lan_web } : prev));
      }
      if (!resp.ok || data.ok === false) {
        notify(data.error || '更新局域网 Web 配置失败', 'error');
        return false;
      }
      if (payload.revoke_sessions) {
        notify('已踢出全部局域网浏览器会话');
      } else if (data.lan_web?.running) {
        notify(`局域网 Web 控制台已开放 · 端口 :${data.lan_web.port}`);
      } else {
        notify('已关闭局域网 Web 控制台并断开全部外部会话');
      }
      await refreshHealth();
      return true;
    } catch (err) {
      notify(String(err), 'error');
      return false;
    } finally {
      setLanWebBusy(false);
    }
  }

  function handleLogout() {
    if (isLanRemoteMode) {
      void fetch('/api/local/lan/logout', { method: 'POST' });
      sessionStorage.removeItem('moralink_lan_token');
    } else if (isLocalMobileMode) {
      if (localToken) {
        void fetch('/api/local/logout', {
          method: 'POST',
          headers: { Authorization: `Bearer ${localToken}` },
        });
      }
      setMobileHasKey(false);
    } else {
      if (isDesktopUnified && desktopLocalToken) {
        void fetch('/api/local/logout', {
          method: 'POST',
          headers: { Authorization: `Bearer ${desktopLocalToken}` },
        });
      }
      localStorage.removeItem('astmora_access_key');
    }
    setAccessKey('');
    setAssets([]);
    setGroups([]);
    setVaultCredentials([]);
    setAuthed(false);
    onLoggedOut();
  }

  async function handleDesktopUnifiedJoin() {
    if (!desktopLocalToken) return;
    setDesktopNodeBusy(true);
    try {
      const resp = await fetch('/api/local/join', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${desktopLocalToken}`,
        },
        body: JSON.stringify({
          server_url: (desktopServerUrl || localNodeStatus?.server_url || '').trim(),
          join_key: desktopJoinKey.trim(),
          name: desktopJoinName.trim(),
        }),
      });
      const data = await resp.json();
      if (!resp.ok || data.ok === false) {
        notify(data.error || '本机节点入网失败', 'error');
        return;
      }
      setDesktopJoinKey('');
      notify(
        data.virtual_ip
          ? `本机已入网并上线 · ${data.virtual_ip}`
          : '本机已作为节点入网，正在建立连接…',
      );
      await refreshHealth();
      await Promise.all([refreshAssets(), refreshGroups()]);
    } catch (err) {
      notify(String(err), 'error');
    } finally {
      setDesktopNodeBusy(false);
    }
  }

  async function handleDesktopNodeControl(payload: DesktopNodeControlPayload) {
    if (!desktopLocalToken) return;
    setDesktopNodeBusy(true);
    try {
      const resp = await fetch('/api/local/node/control', {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `Bearer ${desktopLocalToken}`,
        },
        body: JSON.stringify(payload),
      });
      const data = await resp.json();
      if (!resp.ok || data.ok === false) {
        notify(data.error || '节点操作失败', 'error');
        return;
      }
      if (payload.action === 'start') notify('本机节点已启动并上线');
      else if (payload.action === 'stop') notify('已暂停本机被控节点（当前为仅主控模式）');
      else if (payload.action === 'unjoin') notify('已解绑本机节点配置');
      else if (payload.action === 'set_inbound')
        notify(`入站主权策略已切换为 ${data.inbound_mode}`);
      else if (payload.action === 'set_autostart')
        notify(data.autostart_enabled ? '已开启开机静默自启' : '已关闭开机自启');
      else if (payload.action === 'set_tun') {
        if (data.tun_error) {
          notify(String(data.tun_error), 'error');
        } else if (data.tun_requested) {
          notify(
            data.tun_enabled
              ? '虚拟网卡 (TUN) 已开启并生效'
              : '已开启虚拟网卡 (TUN)，正在重新连接生效',
          );
        } else {
          notify('已关闭虚拟网卡 (TUN)');
        }
      }
      await refreshHealth();
      await Promise.all([refreshAssets(), refreshGroups()]);
    } catch (err) {
      notify(String(err), 'error');
    } finally {
      setDesktopNodeBusy(false);
    }
  }

  async function pollLocalStatus() {
    try {
      if (isLocalMobileMode) {
        const res = await fetch('/api/local/status', {
          headers: { Authorization: `Bearer ${localToken}` },
          cache: 'no-store',
        });
        if (!res.ok) return;
        const r = await res.json();
        if (r?.ok) {
          setLocalNodeRunning(Boolean(r.node_running));
          setLocalMobileNodeId(String(r.node_id || ''));
          setLocalMobileNodeCode(String(r.node_code || ''));
          setLocalMobileVip(String(r.virtual_ip || ''));
          setLocalMobileVpnActive(Boolean(r.vpn_active));
          setMobileHasKey(Boolean(r.has_access_key));
          setLocalMode(String(r.mode || ''));
        }
        return;
      }
      if (isLanRemoteMode) {
        const tok = accessKey.trim();
        if (!tok && !lanRemoteBoot?.authenticated) return;
        const lanHeaders: Record<string, string> =
          tok && tok !== '__lan_cookie__' ? { Authorization: `Bearer ${tok}` } : {};
        const lr = await fetch('/api/local/status', {
          headers: lanHeaders,
          cache: 'no-store',
        });
        if (lr.status === 401) {
          sessionStorage.removeItem('moralink_lan_token');
          setAccessKey('');
          setAuthed(false);
          return;
        }
        if (lr.ok) {
          const ldata = (await lr.json()) as LocalNodeStatus;
          setLocalNodeStatus(ldata);
          if (ldata.self_node_name) setLanHostName(ldata.self_node_name);
          if (typeof ldata.lan_same_host === 'boolean') setLanSameHost(ldata.lan_same_host);
        }
        return;
      }
      if (desktopLocalToken) {
        const lr = await fetch('/api/local/status', {
          headers: { Authorization: `Bearer ${desktopLocalToken}` },
          cache: 'no-store',
        });
        if (lr.status === 401 && isDesktopUnified) {
          await checkDesktopTokenRotatedAndReload();
          return;
        }
        if (lr.ok) {
          const ldata = (await lr.json()) as LocalNodeStatus;
          setLocalNodeStatus(ldata);
        }
      }
    } catch {
      // ignore transient network errors
    }
  }

  const pollLocalStatusRef = useRef(pollLocalStatus);
  pollLocalStatusRef.current = pollLocalStatus;

  // Poll `/api/local/status` once at +15s after mount, every 2 minutes, and on window focus so
  // background update badges (sidebar amber dot + status bar pill) and delayed tun_error appear automatically.
  useEffect(() => {
    if (!desktopLocalToken && !isLocalMobileMode && !isLanRemoteMode) return;
    const initialTimer = window.setTimeout(() => {
      void pollLocalStatusRef.current();
    }, 15_000);
    const intervalTimer = window.setInterval(() => {
      if (typeof document === 'undefined' || !document.hidden) {
        void pollLocalStatusRef.current();
      }
    }, 120_000);
    const onFocus = () => {
      void pollLocalStatusRef.current();
    };
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearTimeout(initialTimer);
      window.clearInterval(intervalTimer);
      window.removeEventListener('focus', onFocus);
    };
  }, [desktopLocalToken, isLocalMobileMode, isLanRemoteMode]);

  useEffect(() => {
    void refreshHealth();
    if (isLocalMobileMode || accessKey || (isLanRemoteMode && lanRemoteBoot?.authenticated)) {
      void refreshAssets();
      void refreshGroups();
    }
  }, []);

  return {
    lanHostName,
    lanSameHost,
    lanWebBusy,
    health,
    localNodeStatus,
    assets,
    groups,
    vaultCredentials,
    loading,
    accessKey,
    authed,
    loginTab,
    setLoginTab,
    desktopServerUrl,
    setDesktopServerUrl,
    desktopJoinName,
    setDesktopJoinName,
    desktopJoinKey,
    setDesktopJoinKey,
    desktopNodeBusy,
    username,
    setUsername,
    password,
    setPassword,
    keyInput,
    setKeyInput,
    authError,
    setAuthError,
    submitting,
    localNodeRunning,
    setLocalNodeRunning,
    localMobileNodeId,
    localMobileNodeCode,
    localMobileVip,
    localMobileVpnActive,
    androidHostStatus,
    mobileHasKey,
    setMobileHasKey,
    localMode,
    joinServer,
    setJoinServer,
    joinKey,
    setJoinKey,
    joinName,
    setJoinName,
    mobileLoginServer,
    setMobileLoginServer,
    mobileLoginUser,
    setMobileLoginUser,
    mobileLoginPass,
    setMobileLoginPass,
    refreshHealth,
    refreshAssets,
    refreshGroups,
    refreshCredentials,
    refreshAndroidHostStatus,
    handlePasswordLogin,
    handleKeyLogin,
    handleLanUnlock,
    handleLanWebUpdate,
    handleLogout,
    handleDesktopUnifiedJoin,
    handleDesktopNodeControl,
  };
}
