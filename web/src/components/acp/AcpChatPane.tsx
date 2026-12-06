import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  AlertCircle,
  ArrowDown,
  ArrowUp,
  Bot,
  Check,
  Copy,
  CornerDownLeft,
  FolderOpen,
  HardDrive,
  History,
  Loader2,
  MessageSquarePlus,
  Network,
  Power,
  RefreshCw,
  Shield,
  Sparkles,
  Square,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import { AssetPlatformIcon } from '../PlatformIcons';
import { Badge } from '../ui/badge';
import { Button } from '../ui/button';
import { Input, Select } from '../ui/input';
import { cn } from '../../lib/utils';
import type { DesktopAssetSummary } from '../desktop/types';
import { MarkdownRenderer } from './MarkdownRenderer';
import { ThinkingBlock, ToolTraceGroup } from './ToolTraceGroup';
import {
  formatTimeShort,
  formatTokens,
  normalizeAcpAgents,
  transportLabel,
  type AcpAgentInfo,
  type AcpMachineTarget,
  type AcpUsage,
  type ChatMessage,
  type ChatSessionSummary,
  type ChatToolCall,
  type StoredChatSession,
} from './types';

function shortBasename(path: string): string {
  const clean = path.trim().replace(/[\\/]+$/, '');
  if (!clean) return '';
  const parts = clean.split(/[\\/]/);
  return parts[parts.length - 1] || clean;
}

export interface AcpChatPaneProps {
  machine: AcpMachineTarget;
  initialAgentId?: string | null;
  localDefaultCwd: string;
  localSessions: ChatSessionSummary[];
  onLocalSessionsChange: (sessions: ChatSessionSummary[]) => void;
  onLocalPoolCountChange?: (count: number) => void;
  onMachineAgentsUpdated: (machineKey: string, agents: AcpAgentInfo[]) => void;
  onSingleAgentUpdated: (machineKey: string, agent: AcpAgentInfo) => void;
  onProbeAgent: (machine: AcpMachineTarget, agentId: string) => Promise<void>;
  probingKeys: Record<string, boolean>;
  localAuthHeaders: Record<string, string>;
  controlAuthHeaders: Record<string, string>;
  localToken: string;
  accessKey: string;
  isLanRemote?: boolean;
  isLocalMobileMode?: boolean;
  assets: DesktopAssetSummary[];
  onNotify: (text: string, tone?: 'default' | 'error') => void;
}

export function AcpChatPane({
  machine,
  initialAgentId,
  localDefaultCwd,
  localSessions,
  onLocalSessionsChange,
  onLocalPoolCountChange,
  onMachineAgentsUpdated,
  onSingleAgentUpdated,
  onProbeAgent,
  probingKeys,
  localAuthHeaders,
  controlAuthHeaders,
  localToken,
  accessKey,
  isLanRemote,
  isLocalMobileMode,
  assets,
  onNotify,
}: AcpChatPaneProps) {
  const availableAgents = useMemo(
    () => machine.agents.filter((a) => a.available),
    [machine.agents],
  );

  const [selectedAgentId, setSelectedAgentId] = useState<string>(() => {
    if (initialAgentId) return initialAgentId;
    if (machine.isLocal) {
      try {
        return localStorage.getItem('moralink.acp.agent') || '';
      } catch {
        return '';
      }
    }
    return availableAgents[0]?.id || '';
  });
  const [selectedMode, setSelectedMode] = useState('');
  const [selectedModel, setSelectedModel] = useState('');
  const [readOnly, setReadOnly] = useState(false);
  const [injectAssetsCtx, setInjectAssetsCtx] = useState(true);
  const [cwdInput, setCwdInput] = useState(() => {
    if (machine.isLocal) {
      try {
        return localStorage.getItem('moralink.acp.cwd') || localDefaultCwd || '';
      } catch {
        return localDefaultCwd || '';
      }
    }
    return '';
  });
  const [showCwdBar, setShowCwdBar] = useState(false);
  const [historyOpen, setHistoryOpen] = useState(false);

  const [sessionId, setSessionId] = useState<string | null>(null);
  const [remoteWindowId, setRemoteWindowId] = useState<string>(() => `win_${Date.now()}`);
  const [remoteAcpSessionId, setRemoteAcpSessionId] = useState<string | null>(null);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [draft, setDraft] = useState('');
  const [streamingTurnId, setStreamingTurnId] = useState<string | null>(null);
  const [waitSecs, setWaitSecs] = useState(0);
  const [wsConnected, setWsConnected] = useState(false);
  const [wsError, setWsError] = useState<string | null>(null);
  const [wsGaveUp, setWsGaveUp] = useState(false);
  const [wsReconnectNonce, setWsReconnectNonce] = useState(0);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [closingRemote, setClosingRemote] = useState(false);
  const [showScrollBottom, setShowScrollBottom] = useState(false);

  const wsRef = useRef<WebSocket | null>(null);
  const reconnectTimerRef = useRef<number>(0);
  const scrollContainerRef = useRef<HTMLDivElement>(null);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const nearBottomRef = useRef(true);
  const activeSessionIdRef = useRef<string | null>(null);
  activeSessionIdRef.current = sessionId;

  const callbacksRef = useRef({
    onLocalSessionsChange,
    onLocalPoolCountChange,
    onMachineAgentsUpdated,
    onSingleAgentUpdated,
    onNotify,
    maybeAutoScroll: () => {},
  });

  const selectedAgent = useMemo(
    () =>
      availableAgents.find((a) => a.id === selectedAgentId) ??
      availableAgents[0] ??
      null,
    [availableAgents, selectedAgentId],
  );

  useEffect(() => {
    if (initialAgentId && availableAgents.some((a) => a.id === initialAgentId)) {
      setSelectedAgentId(initialAgentId);
    }
  }, [initialAgentId, availableAgents]);

  useEffect(() => {
    if (availableAgents.length === 0) return;
    if (!selectedAgentId || !availableAgents.some((a) => a.id === selectedAgentId)) {
      setSelectedAgentId(availableAgents[0].id);
    }
  }, [availableAgents, selectedAgentId]);

  useEffect(() => {
    if (machine.isLocal && localDefaultCwd && !cwdInput) {
      setCwdInput(localDefaultCwd);
    }
  }, [machine.isLocal, localDefaultCwd, cwdInput]);

  useEffect(() => {
    if (machine.isLocal && selectedAgentId) {
      try {
        localStorage.setItem('moralink.acp.agent', selectedAgentId);
      } catch {
        /* ignore */
      }
    }
  }, [machine.isLocal, selectedAgentId]);

  useEffect(() => {
    if (machine.isLocal && cwdInput) {
      try {
        localStorage.setItem('moralink.acp.cwd', cwdInput);
      } catch {
        /* ignore */
      }
    }
  }, [machine.isLocal, cwdInput]);

  useEffect(() => {
    if (!selectedAgent) return;
    const modes = selectedAgent.modes || [];
    if (modes.length > 0 && selectedMode && !modes.some((m) => m.id === selectedMode)) {
      setSelectedMode(selectedAgent.current_mode || '');
    }
    const models = selectedAgent.models || [];
    if (models.length > 0 && selectedModel && !models.some((m) => m.id === selectedModel)) {
      setSelectedModel(selectedAgent.current_model || '');
    }
  }, [selectedAgent, selectedMode, selectedModel]);

  // Auto-resize composer textarea cleanly
  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(180, Math.max(44, el.scrollHeight))}px`;
  }, [draft]);

  const scrollToBottom = useCallback((behavior: ScrollBehavior = 'smooth') => {
    window.requestAnimationFrame(() => {
      messagesEndRef.current?.scrollIntoView({ behavior, block: 'end' });
    });
  }, []);

  const maybeAutoScroll = useCallback(() => {
    if (nearBottomRef.current) {
      scrollToBottom('auto');
    }
  }, [scrollToBottom]);

  callbacksRef.current = {
    onLocalSessionsChange,
    onLocalPoolCountChange,
    onMachineAgentsUpdated,
    onSingleAgentUpdated,
    onNotify,
    maybeAutoScroll,
  };

  const handleScroll = useCallback(() => {
    const el = scrollContainerRef.current;
    if (!el) return;
    const dist = el.scrollHeight - el.scrollTop - el.clientHeight;
    const isNear = dist < 110;
    nearBottomRef.current = isNear;
    setShowScrollBottom(!isNear && el.scrollHeight > el.clientHeight + 160);
  }, []);

  useEffect(() => {
    if (nearBottomRef.current) {
      scrollToBottom('smooth');
    }
  }, [messages.length, streamingTurnId, scrollToBottom]);

  useEffect(() => {
    if (!streamingTurnId) {
      setWaitSecs(0);
      return;
    }
    setWaitSecs(0);
    const id = window.setInterval(() => setWaitSecs((s) => s + 1), 1000);
    return () => window.clearInterval(id);
  }, [streamingTurnId]);

  const canConnectRemoteWs =
    !machine.isLocal &&
    machine.online &&
    Boolean(machine.assetId) &&
    !isLocalMobileMode &&
    (Boolean(isLanRemote) || Boolean(accessKey));

  // Persistent streaming WS for local `/ws/local/acp/chat` or remote `/ws/v1/assets/{id}/acp`
  useEffect(() => {
    if (!machine.isLocal && !canConnectRemoteWs) {
      setWsConnected(false);
      return;
    }
    let disposed = false;
    let consecutiveFailures = 0;
    let openedOnce = false;
    const MAX_INITIAL_FAILURES = 6;

    const scheduleReconnect = () => {
      if (disposed || document.hidden) return;
      if (!openedOnce && consecutiveFailures >= MAX_INITIAL_FAILURES) {
        setWsGaveUp(true);
        setWsError((prev) => prev || 'ACP 通道多次连接失败，请检查权限或节点状态');
        return;
      }
      const delayMs = Math.min(
        20_000,
        2500 * 2 ** Math.min(3, Math.max(0, consecutiveFailures - 1)),
      );
      reconnectTimerRef.current = window.setTimeout(connect, delayMs);
    };

    const connect = () => {
      if (disposed) return;
      window.clearTimeout(reconnectTimerRef.current);
      setWsGaveUp(false);
      const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
      const params = new URLSearchParams();
      let wsUrl = '';
      if (machine.isLocal) {
        if (isLanRemote) {
          if (accessKey && accessKey !== '__lan_cookie__') {
            params.set('lan_token', accessKey);
          }
        } else if (localToken) {
          params.set('token', localToken);
        }
        const q = params.toString();
        wsUrl = `${proto}//${window.location.host}/ws/local/acp/chat${q ? `?${q}` : ''}`;
      } else {
        if (isLanRemote) {
          if (accessKey && accessKey !== '__lan_cookie__') {
            params.set('lan_token', accessKey);
          }
        } else if (accessKey) {
          params.set('token', accessKey);
        }
        const q = params.toString();
        wsUrl = `${proto}//${window.location.host}/ws/v1/assets/${encodeURIComponent(machine.assetId || '')}/acp${q ? `?${q}` : ''}`;
      }

      const ws = new WebSocket(wsUrl);
      wsRef.current = ws;

      ws.onopen = () => {
        if (disposed) return;
        openedOnce = true;
        consecutiveFailures = 0;
        setWsConnected(true);
        setWsError(null);
        setWsGaveUp(false);
      };
      ws.onclose = () => {
        if (disposed) return;
        consecutiveFailures += 1;
        setWsConnected(false);
        setStreamingTurnId(null);
        scheduleReconnect();
      };
      ws.onerror = () => {
        /* handled on close */
      };
      ws.onmessage = (ev) => {
        if (disposed || typeof ev.data !== 'string') return;
        let msg: Record<string, unknown>;
        try {
          msg = JSON.parse(ev.data) as Record<string, unknown>;
        } catch {
          return;
        }
        const evType = String(msg.type || '');
        const cbs = callbacksRef.current;

        if (machine.isLocal) {
          switch (evType) {
            case 'ready': {
              if (typeof msg.default_cwd === 'string' && msg.default_cwd) {
                setCwdInput((prev) => prev || String(msg.default_cwd));
              }
              if (typeof msg.active_pool_count === 'number') {
                cbs.onLocalPoolCountChange?.(msg.active_pool_count);
              }
              break;
            }
            case 'turn_started': {
              const sid = String(msg.session_id || '');
              const turnId = String(msg.turn_id || '');
              if (sid) setSessionId(sid);
              setStreamingTurnId(turnId);
              setMessages((prev) => [
                ...prev,
                {
                  id: turnId,
                  role: 'assistant',
                  content: '',
                  thinking: '',
                  tools: [],
                  created_at: Math.floor(Date.now() / 1000),
                  streaming: true,
                },
              ]);
              break;
            }
            case 'thinking_delta': {
              const turnId = String(msg.turn_id || '');
              const delta = String(msg.delta || '');
              if (!delta) break;
              setMessages((prev) =>
                prev.map((m) => (m.id === turnId ? { ...m, thinking: m.thinking + delta } : m)),
              );
              break;
            }
            case 'answer_delta': {
              const turnId = String(msg.turn_id || '');
              const delta = String(msg.delta || '');
              if (!delta) break;
              setMessages((prev) =>
                prev.map((m) => (m.id === turnId ? { ...m, content: m.content + delta } : m)),
              );
              cbs.maybeAutoScroll();
              break;
            }
            case 'tool_started': {
              const turnId = String(msg.turn_id || '');
              const callId = String(msg.call_id || '');
              const tool: ChatToolCall = {
                call_id: callId,
                name: String(msg.name || 'tool'),
                detail: String(msg.detail || ''),
                arguments: msg.arguments,
                output: '',
                status: 'running',
              };
              setMessages((prev) =>
                prev.map((m) => {
                  if (m.id !== turnId) return m;
                  const exists = m.tools.some((t) => t.call_id === callId);
                  return {
                    ...m,
                    tools: exists
                      ? m.tools.map((t) => (t.call_id === callId ? { ...t, ...tool } : t))
                      : [...m.tools, tool],
                  };
                }),
              );
              cbs.maybeAutoScroll();
              break;
            }
            case 'tool_finished': {
              const turnId = String(msg.turn_id || '');
              const callId = String(msg.call_id || '');
              const status = msg.ok === false ? 'failed' : 'completed';
              const output = String(msg.output || '');
              setMessages((prev) =>
                prev.map((m) => {
                  if (m.id !== turnId) return m;
                  const exists = m.tools.some((t) => t.call_id === callId);
                  return {
                    ...m,
                    tools: exists
                      ? m.tools.map((t) =>
                          t.call_id === callId
                            ? {
                                ...t,
                                name: String(msg.name || t.name),
                                detail: String(msg.detail || t.detail),
                                arguments: msg.arguments ?? t.arguments,
                                output: output || t.output,
                                status,
                              }
                            : t,
                        )
                      : [
                          ...m.tools,
                          {
                            call_id: callId,
                            name: String(msg.name || 'tool'),
                            detail: String(msg.detail || ''),
                            output,
                            status,
                          },
                        ],
                  };
                }),
              );
              break;
            }
            case 'turn_done': {
              const turnId = String(msg.turn_id || '');
              setStreamingTurnId((cur) => (cur === turnId ? null : cur));
              setMessages((prev) =>
                prev.map((m) =>
                  m.id === turnId
                    ? {
                        ...m,
                        content:
                          typeof msg.content === 'string' && msg.content.length > 0
                            ? msg.content
                            : m.content,
                        thinking:
                          typeof msg.thinking === 'string' && msg.thinking.length > 0
                            ? msg.thinking
                            : m.thinking,
                        streaming: false,
                        stop_reason:
                          typeof msg.stop_reason === 'string' ? msg.stop_reason : 'end_turn',
                        usage: (msg.usage as AcpUsage | null) ?? null,
                        model: typeof msg.current_model === 'string' ? msg.current_model : null,
                        mode: typeof msg.current_mode === 'string' ? msg.current_mode : null,
                        reused_session: Boolean(msg.reused_session),
                      }
                    : m,
                ),
              );
              if (msg.agent && typeof msg.agent === 'object') {
                const updated = normalizeAcpAgents([msg.agent])[0];
                if (updated) {
                  cbs.onSingleAgentUpdated(machine.key, updated);
                }
              }
              if (typeof msg.active_pool_count === 'number') {
                cbs.onLocalPoolCountChange?.(msg.active_pool_count);
              }
              if (Array.isArray(msg.sessions)) {
                cbs.onLocalSessionsChange(msg.sessions as ChatSessionSummary[]);
              }
              cbs.maybeAutoScroll();
              break;
            }
            case 'turn_error': {
              const turnId = String(msg.turn_id || '');
              const errText = String(msg.error || 'ACP 执行失败');
              setStreamingTurnId((cur) => (cur === turnId ? null : cur));
              setMessages((prev) =>
                prev.map((m) => (m.id === turnId ? { ...m, streaming: false, error: errText } : m)),
              );
              if (Array.isArray(msg.sessions)) {
                cbs.onLocalSessionsChange(msg.sessions as ChatSessionSummary[]);
              }
              cbs.maybeAutoScroll();
              break;
            }
            case 'error': {
              const err = String(msg.error || msg.message || 'ACP 通道错误');
              setWsError(err);
              cbs.onNotify(err, 'error');
              break;
            }
          }
          return;
        }

        // Remote ACP WebSocket protocol (`/ws/v1/assets/{id}/acp`)
        switch (evType) {
          case 'ready': {
            if (msg.online === false) {
              setWsError('目标节点当前不在线');
            }
            if (Array.isArray(msg.agents) && msg.agents.length > 0) {
              cbs.onMachineAgentsUpdated(machine.key, normalizeAcpAgents(msg.agents));
            }
            break;
          }
          case 'acp_event': {
            const turnId = String(msg.turnId || msg.turn_id || '');
            const eventObj = msg.event as Record<string, unknown> | undefined;
            if (!eventObj || !turnId) break;
            const kind = String(eventObj.type || '');
            if (kind === 'thinking_delta') {
              const delta = String(eventObj.data || '');
              if (delta) {
                setMessages((prev) =>
                  prev.map((m) => (m.id === turnId ? { ...m, thinking: m.thinking + delta } : m)),
                );
              }
            } else if (kind === 'answer_delta') {
              const delta = String(eventObj.data || '');
              if (delta) {
                setMessages((prev) =>
                  prev.map((m) => (m.id === turnId ? { ...m, content: m.content + delta } : m)),
                );
                cbs.maybeAutoScroll();
              }
            } else if (kind === 'tool_started') {
              const data = (eventObj.data as Record<string, unknown>) || {};
              const callId = String(data.call_id || '');
              const tool: ChatToolCall = {
                call_id: callId,
                name: String(data.name || 'tool'),
                detail: String(data.detail || ''),
                arguments: data.arguments,
                output: '',
                status: 'running',
              };
              setMessages((prev) =>
                prev.map((m) => {
                  if (m.id !== turnId) return m;
                  const exists = m.tools.some((t) => t.call_id === callId);
                  return {
                    ...m,
                    tools: exists
                      ? m.tools.map((t) => (t.call_id === callId ? { ...t, ...tool } : t))
                      : [...m.tools, tool],
                  };
                }),
              );
              cbs.maybeAutoScroll();
            } else if (kind === 'tool_finished') {
              const data = (eventObj.data as Record<string, unknown>) || {};
              const callId = String(data.call_id || '');
              const status = data.ok === false ? 'failed' : 'completed';
              const output = String(data.output || '');
              setMessages((prev) =>
                prev.map((m) => {
                  if (m.id !== turnId) return m;
                  const exists = m.tools.some((t) => t.call_id === callId);
                  return {
                    ...m,
                    tools: exists
                      ? m.tools.map((t) =>
                          t.call_id === callId
                            ? {
                                ...t,
                                name: String(data.name || t.name),
                                detail: String(data.detail || t.detail),
                                arguments: data.arguments ?? t.arguments,
                                output: output || t.output,
                                status,
                              }
                            : t,
                        )
                      : [
                          ...m.tools,
                          {
                            call_id: callId,
                            name: String(data.name || 'tool'),
                            detail: String(data.detail || ''),
                            output,
                            status,
                          },
                        ],
                  };
                }),
              );
            }
            break;
          }
          case 'acp_turn_done': {
            const turnId = String(msg.turnId || msg.turn_id || '');
            setStreamingTurnId((cur) => (cur === turnId ? null : cur));
            if (Array.isArray(msg.agents) && msg.agents.length > 0) {
              cbs.onMachineAgentsUpdated(machine.key, normalizeAcpAgents(msg.agents));
            }
            if (msg.ok === false) {
              const errText = String(msg.error || '远端 ACP 执行失败');
              setMessages((prev) =>
                prev.map((m) => (m.id === turnId ? { ...m, streaming: false, error: errText } : m)),
              );
            } else {
              const outcome = (msg.outcome as Record<string, unknown>) || {};
              if (typeof outcome.session_id === 'string' && outcome.session_id) {
                setRemoteAcpSessionId(outcome.session_id);
              }
              setMessages((prev) =>
                prev.map((m) =>
                  m.id === turnId
                    ? {
                        ...m,
                        content:
                          typeof outcome.content === 'string' && outcome.content.length > 0
                            ? outcome.content
                            : m.content,
                        thinking:
                          typeof outcome.thinking === 'string' && outcome.thinking.length > 0
                            ? outcome.thinking
                            : m.thinking,
                        streaming: false,
                        stop_reason:
                          typeof outcome.stop_reason === 'string'
                            ? outcome.stop_reason
                            : 'end_turn',
                        usage: (outcome.usage as AcpUsage | null) ?? null,
                        model:
                          typeof outcome.current_model === 'string'
                            ? outcome.current_model
                            : null,
                        mode:
                          typeof outcome.current_mode === 'string' ? outcome.current_mode : null,
                        reused_session: Boolean(outcome.reused_session),
                      }
                    : m,
                ),
              );
            }
            cbs.maybeAutoScroll();
            break;
          }
          case 'error': {
            const err = String(msg.error || msg.message || '远端 ACP 通道错误');
            setWsError(err);
            cbs.onNotify(err, 'error');
            break;
          }
        }
      };
    };

    const onVisibility = () => {
      if (
        !disposed &&
        !document.hidden &&
        (!wsRef.current || wsRef.current.readyState === WebSocket.CLOSED)
      ) {
        consecutiveFailures = 0;
        connect();
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    connect();
    return () => {
      disposed = true;
      document.removeEventListener('visibilitychange', onVisibility);
      window.clearTimeout(reconnectTimerRef.current);
      if (wsRef.current) {
        try {
          wsRef.current.close();
        } catch {
          /* ignore */
        }
        wsRef.current = null;
      }
    };
  }, [
    machine.key,
    machine.isLocal,
    machine.assetId,
    canConnectRemoteWs,
    isLanRemote,
    accessKey,
    localToken,
    wsReconnectNonce,
  ]);

  async function loadLocalSession(id: string) {
    try {
      const resp = await fetch(`/api/local/acp/sessions/${encodeURIComponent(id)}`, {
        headers: localAuthHeaders,
      });
      if (!resp.ok) return;
      const data = await resp.json();
      if (!data.ok || !data.session) return;
      const s = data.session as StoredChatSession;
      setSessionId(s.id);
      setMessages(s.messages || []);
      if (s.acp_agent) setSelectedAgentId(s.acp_agent);
      if (s.cwd) setCwdInput(s.cwd);
      if (s.mode) setSelectedMode(s.mode);
      if (s.model) setSelectedModel(s.model);
      setReadOnly(Boolean(s.read_only));
      setHistoryOpen(false);
    } catch {
      onNotify('加载历史对话失败', 'error');
    }
  }

  async function deleteLocalSession(id: string) {
    try {
      const resp = await fetch(`/api/local/acp/sessions/${encodeURIComponent(id)}`, {
        method: 'DELETE',
        headers: localAuthHeaders,
      });
      if (!resp.ok) return;
      const data = await resp.json().catch(() => ({}));
      if (typeof data.active_pool_count === 'number') {
        onLocalPoolCountChange?.(data.active_pool_count);
      }
      onLocalSessionsChange(localSessions.filter((s) => s.id !== id));
      if (activeSessionIdRef.current === id) {
        startNewChat();
      }
      onNotify('已删除对话并释放本机 ACP 进程');
    } catch {
      onNotify('删除对话失败', 'error');
    }
  }

  async function releaseRemoteSession() {
    if (machine.isLocal || !machine.assetId) return;
    setClosingRemote(true);
    try {
      await fetch(`/api/v1/assets/${encodeURIComponent(machine.assetId)}/acp/close`, {
        method: 'POST',
        headers: controlAuthHeaders,
        body: JSON.stringify({ agent_id: 'moralink', window_id: remoteWindowId }),
      });
      setRemoteAcpSessionId(null);
      setRemoteWindowId(`win_${Date.now()}`);
      onNotify(`已释放 ${machine.name} 上的 ACP 会话进程`);
    } catch {
      onNotify('释放远端 ACP 进程失败', 'error');
    } finally {
      setClosingRemote(false);
    }
  }

  function startNewChat() {
    if (streamingTurnId && wsRef.current?.readyState === WebSocket.OPEN) {
      if (machine.isLocal && sessionId) {
        wsRef.current.send(JSON.stringify({ type: 'cancel', session_id: sessionId }));
      } else if (!machine.isLocal) {
        wsRef.current.send(JSON.stringify({ type: 'acp_turn_cancel', turnId: streamingTurnId }));
      }
    }
    if (!machine.isLocal && remoteAcpSessionId && wsRef.current?.readyState === WebSocket.OPEN) {
      wsRef.current.send(
        JSON.stringify({
          type: 'acp_session_close',
          agentId: 'moralink',
          windowId: remoteWindowId,
        }),
      );
    }
    setStreamingTurnId(null);
    setSessionId(null);
    setRemoteAcpSessionId(null);
    setRemoteWindowId(`win_${Date.now()}`);
    setMessages([]);
  }

  function buildAssetsContextSummary(): string {
    if (!injectAssetsCtx || assets.length === 0) return '';
    const online = assets.filter((a) => a.online);
    const lines = [
      `当前 MoraLink 控制台共登记 ${assets.length} 项资产，其中 ${online.length} 项在线。`,
      ...online.slice(0, 20).map((a) => {
        const role = a.is_primary_node ? '节点' : '服务';
        const ip = a.virtual_ip || '-';
        const plat = a.host_platform || a.kind;
        return `- ${a.name} (${role}/${plat}, VIP: ${ip}, id: ${a.id})`;
      }),
    ];
    return lines.join('\n');
  }

  function handleSend(promptOverride?: string) {
    const text = (promptOverride ?? draft).trim();
    if (!text) return;
    if (!selectedAgent || !selectedAgent.available) {
      onNotify(`请先选择 ${machine.name} 上已安装的 ACP Agent`, 'error');
      return;
    }
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) {
      onNotify('ACP 流式通道尚未就绪，请稍候重试', 'error');
      return;
    }
    if (streamingTurnId) {
      onNotify('当前回复仍在生成中，请等待完成或点击停止', 'error');
      return;
    }

    nearBottomRef.current = true;
    const userMsg: ChatMessage = {
      id: `u_${Date.now()}`,
      role: 'user',
      content: text,
      thinking: '',
      tools: [],
      created_at: Math.floor(Date.now() / 1000),
    };
    if (!promptOverride) setDraft('');

    if (machine.isLocal) {
      setMessages((prev) => [...prev, userMsg]);
      wsRef.current.send(
        JSON.stringify({
          type: 'send',
          session_id: sessionId,
          acp_agent: selectedAgent.id,
          prompt: text,
          cwd: cwdInput.trim() || localDefaultCwd || undefined,
          mode: selectedMode || undefined,
          model: selectedModel || undefined,
          read_only: readOnly,
          context_summary: buildAssetsContextSummary() || undefined,
        }),
      );
    } else {
      const turnId = `rturn_${Date.now()}_${Math.random().toString(36).slice(2, 7)}`;
      const isFirstTurn = !remoteAcpSessionId;
      const ctx = buildAssetsContextSummary();
      const bootstrapPrompt =
        isFirstTurn && ctx
          ? `[MoraLink 控制台实时上下文]\n${ctx}\n\n[用户指令]\n${text}`
          : undefined;
      setStreamingTurnId(turnId);
      setMessages((prev) => [
        ...prev,
        userMsg,
        {
          id: turnId,
          role: 'assistant',
          content: '',
          thinking: '',
          tools: [],
          created_at: Math.floor(Date.now() / 1000),
          streaming: true,
        },
      ]);
      wsRef.current.send(
        JSON.stringify({
          type: 'acp_turn_start',
          turnId,
          request: {
            agent_id: 'moralink',
            window_id: remoteWindowId,
            acp_agent: selectedAgent.id,
            cwd: cwdInput.trim() || '.',
            prompt: text,
            bootstrap_prompt: bootstrapPrompt,
            existing_session_id: remoteAcpSessionId || undefined,
            read_only: readOnly,
            acp_mode: selectedMode || undefined,
            acp_model: selectedModel || undefined,
          },
        }),
      );
    }
    scrollToBottom('smooth');
  }

  function handleCancel() {
    if (!wsRef.current || wsRef.current.readyState !== WebSocket.OPEN) return;
    if (machine.isLocal && sessionId) {
      wsRef.current.send(JSON.stringify({ type: 'cancel', session_id: sessionId }));
    } else if (!machine.isLocal && streamingTurnId) {
      wsRef.current.send(JSON.stringify({ type: 'acp_turn_cancel', turnId: streamingTurnId }));
    }
  }

  async function handleCopy(key: string, text: string) {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      window.setTimeout(() => setCopiedKey((cur) => (cur === key ? null : cur)), 1400);
    } catch {
      onNotify('复制失败，请手动选中复制', 'error');
    }
  }

  const isProbingCurrent =
    selectedAgent !== null && Boolean(probingKeys[`${machine.key}:${selectedAgent.id}`]);
  const cwdShort = shortBasename(cwdInput || (machine.isLocal ? localDefaultCwd : ''));

  const starterCards = useMemo(
    () => [
      {
        icon: HardDrive,
        title: '系统与资源体检',
        desc: '排查 OS 版本、CPU、内存与磁盘使用率',
        prompt: '检查当前机器的操作系统、内存与磁盘使用情况，并给出健康评估。',
      },
      {
        icon: Network,
        title: '端口与服务巡检',
        desc: '列出监听端口、关键进程与网络连通性',
        prompt: '检查本机当前监听端口和正在运行的关键服务，汇总为表格。',
      },
      {
        icon: Activity,
        title: '近期日志与异常',
        desc: '快速检查系统负载与近期错误日志',
        prompt: '检查当前系统负载、运行时间以及近期可能存在的服务异常。',
      },
      {
        icon: FolderOpen,
        title: '工作区概览',
        desc: '查看当前目录结构与主要项目文件',
        prompt: '列出当前工作目录的主要文件与子目录并简要说明。',
      },
    ],
    [],
  );

  const showSessionStrip =
    machine.isLocal ||
    messages.length > 0 ||
    Boolean(remoteAcpSessionId) ||
    !wsConnected ||
    Boolean(wsError);

  return (
    <div className="flex h-full min-h-0 flex-col overflow-hidden bg-background">
      {/* Slim Single-Row Session Utility Strip (no wrapped selects!) */}
      {showSessionStrip && (
        <div className="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-border/60 bg-sidebar/30 px-3.5 text-[11px]">
          <div className="flex min-w-0 items-center gap-2">
            {machine.isLocal && (
              <button
                type="button"
                onClick={() => setHistoryOpen((v) => !v)}
                className={cn(
                  'inline-flex h-6 shrink-0 items-center gap-1 rounded-md border px-2 font-medium transition-colors',
                  historyOpen
                    ? 'border-primary/45 bg-primary/[0.12] text-primary'
                    : 'border-border/70 bg-background/70 text-muted-foreground hover:bg-accent hover:text-foreground',
                )}
              >
                <History className="h-3 w-3" />
                <span>历史 ({localSessions.length})</span>
              </button>
            )}
            <span className="inline-flex min-w-0 items-center gap-1.5 text-muted-foreground">
              <span
                className={cn(
                  'h-1.5 w-1.5 shrink-0 rounded-full',
                  wsConnected
                    ? 'bg-emerald-500'
                    : machine.online
                      ? 'bg-amber-500'
                      : 'bg-muted-foreground/40',
                )}
              />
              <span className="truncate">
                {!machine.online
                  ? '节点离线'
                  : wsConnected
                    ? remoteAcpSessionId
                      ? '远端会话复用中'
                      : selectedAgent
                        ? `${selectedAgent.name} · ${transportLabel(selectedAgent.transport)}`
                        : 'ACP 通道已连接'
                    : wsError || '正在连接 ACP 通道…'}
              </span>
            </span>
            {!wsConnected && machine.online && (wsGaveUp || wsError) && (
              <button
                type="button"
                onClick={() => setWsReconnectNonce((n) => n + 1)}
                className="inline-flex h-5 items-center gap-1 rounded border border-border/75 bg-background px-1.5 text-[10px] text-primary hover:bg-accent"
              >
                <RefreshCw className="h-2.5 w-2.5" />
                <span>重连</span>
              </button>
            )}
          </div>

          <div className="flex shrink-0 items-center gap-1.5">
            {!machine.isLocal && remoteAcpSessionId && (
              <button
                type="button"
                disabled={closingRemote}
                onClick={() => void releaseRemoteSession()}
                title="释放远端节点上的 ACP 复用子进程"
                className="inline-flex h-6 items-center gap-1 rounded-md border border-border/70 bg-background/70 px-2 text-[11px] text-muted-foreground transition-colors hover:border-destructive/40 hover:bg-destructive/10 hover:text-destructive disabled:opacity-50"
              >
                <Power className="h-3 w-3" />
                <span>{closingRemote ? '释放中…' : '释放进程'}</span>
              </button>
            )}
            {messages.length > 0 && (
              <button
                type="button"
                onClick={startNewChat}
                className="inline-flex h-6 items-center gap-1 rounded-md border border-border/70 bg-background/70 px-2 text-[11px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
              >
                <MessageSquarePlus className="h-3 w-3" />
                <span>新对话</span>
              </button>
            )}
          </div>
        </div>
      )}

      {/* Main Split: Optional Local History Sidebar + Chat Stream & Floating Composer */}
      <div className="relative flex min-h-0 flex-1 overflow-hidden">
        {machine.isLocal && historyOpen && (
          <div className="flex w-[240px] shrink-0 flex-col border-r border-border/75 bg-sidebar/55">
            <div className="flex items-center justify-between border-b border-border/60 px-3 py-2 text-[11px] font-medium text-muted-foreground">
              <span>本机历史会话 ({localSessions.length})</span>
              <button
                type="button"
                onClick={() => setHistoryOpen(false)}
                className="rounded p-0.5 hover:bg-accent hover:text-foreground"
              >
                <X className="h-3 w-3" />
              </button>
            </div>
            <div className="min-h-0 flex-1 overflow-y-auto p-2">
              {localSessions.length === 0 ? (
                <div className="rounded-lg border border-dashed border-border/75 p-4 text-center text-[11px] text-muted-foreground">
                  暂无历史会话
                </div>
              ) : (
                <div className="space-y-1">
                  {localSessions.map((s) => {
                    const active = sessionId === s.id;
                    return (
                      <div
                        key={s.id}
                        onClick={() => void loadLocalSession(s.id)}
                        className={cn(
                          'group flex cursor-pointer items-start justify-between gap-1.5 rounded-lg border px-2.5 py-2 text-xs transition-colors',
                          active
                            ? 'border-primary/45 bg-primary/[0.09]'
                            : 'border-transparent hover:border-border/70 hover:bg-accent/50',
                        )}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="truncate font-medium text-foreground">{s.title}</div>
                          <div className="mt-0.5 flex items-center gap-1 font-mono text-[10px] text-muted-foreground">
                            <span>{s.acp_agent}</span>
                            <span>·</span>
                            <span>{s.message_count} 条</span>
                          </div>
                        </div>
                        <button
                          type="button"
                          onClick={(e) => {
                            e.stopPropagation();
                            void deleteLocalSession(s.id);
                          }}
                          title="删除会话"
                          className="rounded p-1 text-muted-foreground opacity-0 transition-opacity hover:bg-destructive/15 hover:text-destructive group-hover:opacity-100"
                        >
                          <Trash2 className="h-3 w-3" />
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </div>
        )}

        {/* Chat Stream + Unified Floating Composer */}
        <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
          <div className="relative min-h-0 flex-1 overflow-hidden">
            <div
              ref={scrollContainerRef}
              onScroll={handleScroll}
              className="h-full overflow-y-auto px-4 py-5 sm:px-8"
            >
            {messages.length === 0 ? (
              /* ── Polished Empty Hero + 2x2 Starter Cards ── */
              <div className="mx-auto flex h-full min-h-[280px] max-w-2xl flex-col items-center justify-center gap-5 py-6">
                <div className="flex flex-col items-center gap-3 text-center">
                  <div className="relative flex h-12 w-12 items-center justify-center rounded-2xl border border-primary/30 bg-primary/[0.09] shadow-sm">
                    <AssetPlatformIcon
                      platform={machine.platform}
                      kind={machine.kind}
                      isPrimaryNode
                      className="h-6 w-6"
                      colored
                    />
                    <span
                      className={cn(
                        'absolute -bottom-0.5 -right-0.5 h-3 w-3 rounded-full border-2 border-background',
                        machine.online ? 'bg-emerald-500' : 'bg-muted-foreground/45',
                      )}
                    />
                  </div>
                  <div className="space-y-1">
                    <div className="flex flex-wrap items-center justify-center gap-1.5">
                      <h3 className="text-[15px] font-semibold tracking-tight text-foreground">
                        {machine.name}
                      </h3>
                      {selectedAgent?.available && (
                        <span className="inline-flex items-center gap-1 rounded-full border border-primary/30 bg-primary/[0.09] px-2 py-0.5 font-mono text-[11px] font-medium text-primary">
                          <Bot className="h-3 w-3" />
                          {selectedAgent.name}
                        </span>
                      )}
                    </div>
                    <p className="max-w-lg text-xs leading-relaxed text-muted-foreground">
                      {!machine.online
                        ? '该机器当前处于离线状态，节点重新上线后即可发起远端 ACP 对话。'
                        : isLocalMobileMode && !machine.isLocal
                          ? '当前为手机 App 内嵌模式，暂支持查看 ACP 清单；如需远端流式对话请在桌面端或 Web 控制台打开。'
                          : selectedAgent?.available
                            ? `指令将直接发送到 ${machine.name} 的 ${selectedAgent.name} 执行，支持工具调用追踪、思考过程展示与多轮会话复用。`
                            : '该机器暂未检测到可用 ACP Agent，请切回「ACP 清单」点击扫描刷新。'}
                    </p>
                  </div>
                </div>

                {selectedAgent?.available &&
                  machine.online &&
                  (!isLocalMobileMode || machine.isLocal) && (
                    <div className="grid w-full grid-cols-1 gap-2 sm:grid-cols-2">
                      {starterCards.map((card) => {
                        const Icon = card.icon;
                        return (
                          <button
                            key={card.title}
                            type="button"
                            disabled={!wsConnected}
                            onClick={() => handleSend(card.prompt)}
                            className="group flex items-start gap-2.5 rounded-xl border border-border/75 bg-card/70 p-3 text-left transition-all hover:border-primary/45 hover:bg-card hover:shadow-sm disabled:opacity-50"
                          >
                            <div className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-muted/70 text-muted-foreground transition-colors group-hover:bg-primary/15 group-hover:text-primary">
                              <Icon className="h-3.5 w-3.5" />
                            </div>
                            <div className="min-w-0 flex-1">
                              <div className="text-[12.5px] font-medium text-foreground">
                                {card.title}
                              </div>
                              <div className="mt-0.5 line-clamp-2 text-[11px] leading-snug text-muted-foreground">
                                {card.desc}
                              </div>
                            </div>
                          </button>
                        );
                      })}
                    </div>
                  )}
              </div>
            ) : (
              /* ── Conversation Stream ── */
              <div className="mx-auto max-w-4xl space-y-5 pb-4">
                {messages.map((m) => {
                  if (m.role === 'user') {
                    const userCopyKey = `u-copy-${m.id}`;
                    return (
                      <div key={m.id} className="group flex flex-col items-end gap-1">
                        <div className="max-w-[82%] rounded-2xl rounded-tr-sm border border-primary/25 bg-primary/[0.12] px-4 py-2.5 text-[13px] leading-relaxed text-foreground whitespace-pre-wrap break-words shadow-sm">
                          {m.content}
                        </div>
                        <div className="flex items-center gap-2 pr-1 text-[10px] text-muted-foreground opacity-0 transition-opacity group-hover:opacity-100">
                          {m.created_at > 0 && (
                            <span className="font-mono">{formatTimeShort(m.created_at)}</span>
                          )}
                          <button
                            type="button"
                            onClick={() => void handleCopy(userCopyKey, m.content)}
                            className="inline-flex items-center gap-0.5 hover:text-foreground"
                            title="复制指令"
                          >
                            {copiedKey === userCopyKey ? (
                              <Check className="h-2.5 w-2.5 text-emerald-500" />
                            ) : (
                              <Copy className="h-2.5 w-2.5" />
                            )}
                            <span>{copiedKey === userCopyKey ? '已复制' : '复制'}</span>
                          </button>
                          <button
                            type="button"
                            onClick={() => {
                              setDraft(m.content);
                              textareaRef.current?.focus();
                            }}
                            className="inline-flex items-center gap-0.5 hover:text-foreground"
                            title="填入输入框重新编辑"
                          >
                            <CornerDownLeft className="h-2.5 w-2.5" />
                            <span>复用</span>
                          </button>
                        </div>
                      </div>
                    );
                  }

                  const tokLabel = formatTokens(m.usage);
                  const msgCopyKey = `a-copy-${m.id}`;
                  const hasAnswer = Boolean(m.content.trim());

                  return (
                    <div key={m.id} className="group flex items-start gap-3">
                      {/* Assistant Avatar */}
                      <div className="mt-0.5 flex h-7 w-7 shrink-0 items-center justify-center rounded-xl border border-border/80 bg-sidebar text-primary shadow-sm">
                        {m.streaming ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        ) : (
                          <Bot className="h-3.5 w-3.5" />
                        )}
                      </div>

                      <div className="min-w-0 flex-1 space-y-2.5">
                        {/* Subtle Assistant Turn Header */}
                        <div className="flex items-center gap-2 text-[11px]">
                          <span className="font-semibold text-foreground/95">
                            {selectedAgent?.name || 'ACP Agent'}
                          </span>
                          <span className="font-mono text-[10px] text-muted-foreground/75">
                            @{machine.name}
                          </span>
                          {m.streaming ? (
                            <span className="inline-flex items-center gap-1 text-[10.5px] text-primary">
                              <span>
                                {m.tools.some((t) => t.status === 'running')
                                  ? '正在调用工具…'
                                  : hasAnswer
                                    ? '生成中…'
                                    : m.thinking
                                      ? '思考中…'
                                      : '等待响应…'}
                              </span>
                            </span>
                          ) : (
                            m.created_at > 0 && (
                              <span className="font-mono text-[10px] text-muted-foreground/65">
                                {formatTimeShort(m.created_at)}
                              </span>
                            )
                          )}
                        </div>

                        {/* Collapsible Thinking Trace */}
                        {m.thinking && (
                          <ThinkingBlock
                            thinking={m.thinking}
                            streaming={m.streaming}
                            hasAnswer={hasAnswer}
                          />
                        )}

                        {/* Grouped Tool Calls Timeline */}
                        {m.tools.length > 0 && (
                          <ToolTraceGroup
                            tools={m.tools}
                            streaming={m.streaming}
                            hasAnswer={hasAnswer}
                          />
                        )}

                        {/* Main Formatted Answer (with GFM Tables & Code Blocks) */}
                        {m.content ? (
                          <div className="rounded-2xl rounded-tl-sm border border-border/70 bg-card/85 px-4 py-3 shadow-sm">
                            <MarkdownRenderer
                              text={m.content}
                              copiedKey={copiedKey}
                              onCopyCode={(k, c) => void handleCopy(k, c)}
                            />
                          </div>
                        ) : m.streaming && !m.thinking && m.tools.length === 0 ? (
                          <div className="space-y-1.5">
                            <div className="inline-flex items-center gap-2 rounded-xl border border-border/70 bg-card/70 px-3.5 py-2 text-xs text-muted-foreground">
                              <Loader2 className="h-3.5 w-3.5 animate-spin text-primary" />
                              <span>
                                正在与 {machine.name} / {selectedAgent?.name || 'ACP'} 通信…
                                {waitSecs >= 2 ? ` (${waitSecs}s)` : ''}
                              </span>
                            </div>
                            {waitSecs >= 12 && (
                              <div className="text-[11px] text-amber-600 dark:text-amber-400">
                                等待较久：请确认目标机器上 {selectedAgent?.name || '该 Agent'} 的上游 API 与网络是否可达，或点击「停止」切换其他 Agent。
                              </div>
                            )}
                          </div>
                        ) : null}

                        {/* Error Box */}
                        {m.error && (
                          <div className="flex items-start gap-2 rounded-xl border border-destructive/40 bg-destructive/10 px-3.5 py-2.5 text-xs text-destructive">
                            <AlertCircle className="mt-0.5 h-4 w-4 shrink-0" />
                            <span className="break-words">{m.error}</span>
                          </div>
                        )}

                        {/* Footer: Copy Answer + Model/Mode/Token Metadata */}
                        {!m.streaming && (hasAnswer || m.model || tokLabel || m.reused_session) && (
                          <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                            <div className="flex flex-wrap items-center gap-1.5 font-mono text-[10.5px] text-muted-foreground/80">
                              {m.model && (
                                <span className="rounded bg-muted/70 px-1.5 py-0.5 text-foreground/80">
                                  {m.model}
                                </span>
                              )}
                              {m.mode && (
                                <span className="rounded bg-muted/50 px-1.5 py-0.5">{m.mode}</span>
                              )}
                              {tokLabel && <span>{tokLabel}</span>}
                              {m.reused_session && (
                                <Badge
                                  variant="outline"
                                  className="h-4 border-emerald-500/35 bg-emerald-500/[0.08] px-1.5 text-[9.5px] text-emerald-600 dark:text-emerald-400"
                                >
                                  会话复用
                                </Badge>
                              )}
                            </div>

                            {hasAnswer && (
                              <button
                                type="button"
                                onClick={() => void handleCopy(msgCopyKey, m.content)}
                                className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[10.5px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                                title="复制整条 Markdown 回复"
                              >
                                {copiedKey === msgCopyKey ? (
                                  <>
                                    <Check className="h-3 w-3 text-emerald-500" />
                                    <span className="text-emerald-500">已复制</span>
                                  </>
                                ) : (
                                  <>
                                    <Copy className="h-3 w-3" />
                                    <span>复制</span>
                                  </>
                                )}
                              </button>
                            )}
                          </div>
                        )}
                      </div>
                    </div>
                  );
                })}
                <div ref={messagesEndRef} />
              </div>
            )}
          </div>

            {/* Floating Scroll-To-Bottom Pill (anchored to scroll viewport, never overlaps composer) */}
            {showScrollBottom && (
              <button
                type="button"
                onClick={() => {
                  nearBottomRef.current = true;
                  setShowScrollBottom(false);
                  scrollToBottom('smooth');
                }}
                className="absolute bottom-3 left-1/2 z-10 inline-flex -translate-x-1/2 items-center gap-1 rounded-full border border-border/80 bg-popover/95 px-3 py-1 text-[11px] font-medium text-foreground shadow-md backdrop-blur-md transition-transform hover:bg-accent active:scale-95"
              >
                <ArrowDown className="h-3 w-3 text-primary" />
                <span>回到底部</span>
              </button>
            )}
          </div>

          {/* ── Unified Floating Composer Dock (Cursor / Claude Desktop Style) ── */}
          <div className="shrink-0 bg-gradient-to-t from-background via-background/95 to-transparent px-4 pb-3 pt-1 sm:px-8">
            <div className="mx-auto max-w-4xl">
              <div className="overflow-hidden rounded-2xl border border-border/85 bg-card/90 shadow-sm transition-all focus-within:border-primary/55 focus-within:ring-2 focus-within:ring-primary/15">
                {/* Inline Working Directory & Context Options Drawer */}
                {showCwdBar && (
                  <div className="flex flex-wrap items-center gap-2 border-b border-border/65 bg-sidebar/55 px-3 py-2 text-[11px]">
                    <div className="flex min-w-[200px] flex-1 items-center gap-1.5">
                      <FolderOpen className="h-3.5 w-3.5 shrink-0 text-muted-foreground" />
                      <span className="shrink-0 text-muted-foreground">
                        {machine.isLocal ? '工作目录' : '远端目录'}
                      </span>
                      <Input
                        value={cwdInput}
                        onChange={(e) => setCwdInput(e.target.value)}
                        placeholder={
                          machine.isLocal
                            ? localDefaultCwd || '/home/...'
                            : '留空使用远端默认工作目录'
                        }
                        className="h-6 bg-background font-mono text-[11px]"
                      />
                    </div>
                    <label className="flex cursor-pointer items-center gap-1.5 text-muted-foreground hover:text-foreground">
                      <input
                        type="checkbox"
                        checked={injectAssetsCtx}
                        onChange={(e) => setInjectAssetsCtx(e.target.checked)}
                        className="h-3 w-3 accent-primary"
                      />
                      <span>首轮注入设备列表</span>
                    </label>
                    <button
                      type="button"
                      onClick={() => setShowCwdBar(false)}
                      className="rounded p-0.5 text-muted-foreground hover:bg-accent hover:text-foreground"
                    >
                      <X className="h-3 w-3" />
                    </button>
                  </div>
                )}

                {/* Auto-Resizing Textarea */}
                <div className="px-3.5 pt-2.5 pb-1">
                  <textarea
                    ref={textareaRef}
                    value={draft}
                    onChange={(e) => setDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                        e.preventDefault();
                        handleSend();
                      }
                    }}
                    rows={1}
                    disabled={!machine.online || !selectedAgent?.available}
                    placeholder={
                      !machine.online
                        ? `${machine.name} 当前离线…`
                        : selectedAgent?.available
                          ? `向 ${machine.name} 的 ${selectedAgent.name} 发送指令…（Enter 发送，Shift+Enter 换行）`
                          : '请先选择该机器上已安装的 ACP Agent…'
                    }
                    className="max-h-[180px] min-h-[44px] w-full resize-none bg-transparent text-[13px] leading-relaxed text-foreground placeholder:text-muted-foreground/65 focus:outline-none disabled:opacity-60"
                  />
                </div>

                {/* Integrated Single-Row Control Bar inside Composer (all w-auto pills — zero awkward wrapping!) */}
                <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/50 bg-sidebar/35 px-2.5 py-1.5">
                  <div className="flex min-w-0 flex-wrap items-center gap-1">
                    {/* Agent Pill Select */}
                    <div className="inline-flex h-7 items-center gap-1 rounded-lg border border-border/70 bg-muted/45 px-2 transition-colors hover:border-border dark:border-white/[0.09] dark:bg-white/[0.05]">
                      <Bot className="h-3 w-3 shrink-0 text-primary" />
                      <Select
                        value={selectedAgent?.id || ''}
                        onChange={(e) => {
                          setSelectedAgentId(e.target.value);
                          if (!machine.isLocal) setRemoteAcpSessionId(null);
                        }}
                        className="h-full w-auto max-w-[140px] border-0 bg-transparent px-0.5 text-[11.5px] font-medium hover:bg-transparent focus-visible:ring-0 dark:bg-transparent dark:hover:bg-transparent"
                        title={`选择 ${machine.name} 上的 ACP Agent`}
                      >
                        {availableAgents.length === 0 ? (
                          <option value="">暂无可用 ACP</option>
                        ) : (
                          availableAgents.map((a) => (
                            <option key={a.id} value={a.id}>
                              {a.name}
                            </option>
                          ))
                        )}
                      </Select>
                    </div>

                    {/* Model Pill Select */}
                    {selectedAgent?.models && selectedAgent.models.length > 0 && (
                      <Select
                        value={selectedModel}
                        onChange={(e) => setSelectedModel(e.target.value)}
                        className="h-7 w-auto max-w-[165px] rounded-lg px-2 font-mono text-[11px]"
                        title="切换模型"
                      >
                        <option value="">默认模型</option>
                        {selectedAgent.models.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.name}
                          </option>
                        ))}
                      </Select>
                    )}

                    {/* Mode Pill Select */}
                    {selectedAgent?.modes && selectedAgent.modes.length > 0 && (
                      <Select
                        value={selectedMode}
                        onChange={(e) => setSelectedMode(e.target.value)}
                        className="h-7 w-auto max-w-[125px] rounded-lg px-2 text-[11px]"
                        title="执行权限模式"
                      >
                        <option value="">自动模式</option>
                        {selectedAgent.modes.map((m) => (
                          <option key={m.id} value={m.id}>
                            {m.name}
                          </option>
                        ))}
                      </Select>
                    )}

                    {/* Probe Models Icon Pill */}
                    {selectedAgent && machine.online && (
                      <button
                        type="button"
                        disabled={isProbingCurrent}
                        onClick={() => void onProbeAgent(machine, selectedAgent.id)}
                        title={`探测 ${selectedAgent.name} 支持的模型与模式`}
                        className="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-border/70 bg-background/80 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:opacity-50"
                      >
                        {isProbingCurrent ? (
                          <Loader2 className="h-3.5 w-3.5 animate-spin text-primary" />
                        ) : (
                          <Sparkles className="h-3.5 w-3.5" />
                        )}
                      </button>
                    )}

                    {/* CWD Toggle Pill */}
                    <button
                      type="button"
                      onClick={() => setShowCwdBar((v) => !v)}
                      title={`工作目录: ${cwdInput || (machine.isLocal ? localDefaultCwd : '远端默认工作区')}`}
                      className={cn(
                        'inline-flex h-7 items-center gap-1 rounded-lg border px-2 text-[11px] transition-colors',
                        showCwdBar
                          ? 'border-primary/45 bg-primary/[0.12] text-primary'
                          : 'border-border/70 bg-background/80 text-muted-foreground hover:bg-accent hover:text-foreground',
                      )}
                    >
                      <FolderOpen className="h-3 w-3 shrink-0" />
                      {cwdShort && (
                        <span className="hidden max-w-[90px] truncate font-mono text-[10.5px] sm:inline">
                          {cwdShort}
                        </span>
                      )}
                    </button>

                    {/* Read-Only Toggle Pill */}
                    <button
                      type="button"
                      onClick={() => setReadOnly((v) => !v)}
                      title="开启后以只读模式保护目标机器文件与系统"
                      className={cn(
                        'inline-flex h-7 items-center gap-1 rounded-lg border px-2 text-[11px] transition-colors',
                        readOnly
                          ? 'border-amber-500/45 bg-amber-500/[0.14] font-medium text-amber-600 dark:text-amber-400'
                          : 'border-border/70 bg-background/80 text-muted-foreground hover:bg-accent hover:text-foreground',
                      )}
                    >
                      <Shield className="h-3 w-3 shrink-0" />
                      <span className="hidden sm:inline">只读</span>
                    </button>
                  </div>

                  {/* Right Side: Subtle Status + Send / Stop Pill */}
                  <div className="flex shrink-0 items-center gap-2">
                    {selectedAgent?.command_preview && (
                      <span
                        className="hidden items-center gap-1 font-mono text-[10px] text-muted-foreground/65 lg:inline-flex"
                        title={selectedAgent.command_preview}
                      >
                        <Terminal className="h-2.5 w-2.5" />
                        <span className="max-w-[140px] truncate">{selectedAgent.id}</span>
                      </span>
                    )}

                    {streamingTurnId ? (
                      <Button
                        type="button"
                        size="sm"
                        variant="destructive"
                        className="h-7 gap-1 rounded-lg px-2.5 text-[11.5px]"
                        onClick={handleCancel}
                      >
                        <Square className="h-2.5 w-2.5 fill-current" />
                        <span>停止</span>
                      </Button>
                    ) : (
                      <Button
                        type="button"
                        size="sm"
                        className="h-7 gap-1 rounded-lg px-3 text-[11.5px] font-medium shadow-sm"
                        disabled={
                          !draft.trim() ||
                          !selectedAgent?.available ||
                          !wsConnected ||
                          !machine.online
                        }
                        onClick={() => handleSend()}
                      >
                        <ArrowUp className="h-3.5 w-3.5" />
                        <span>发送</span>
                      </Button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
