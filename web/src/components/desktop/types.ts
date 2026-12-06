import type { AcpAgentInfo } from '../acp/types';
export type { AssetGroupSummary } from '../../lib/groupsApi';

export interface DesktopActionSpec {
  name: string;
  description: string;
  dangerous: boolean;
  required_cap: string;
}

export interface DesktopAssetSummary {
  id: string;
  kind: string;
  name: string;
  alias: string;
  host_node_id?: string;
  host_node_code?: string;
  host_platform?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  target_host?: string;
  target_port?: number;
  target_proto: string;
  actions: DesktopActionSpec[];
  tags: string[];
  groups: string[];
  advertise_exit?: boolean;
  advertise_routes?: string[];
  acp_agents?: AcpAgentInfo[];
  effective_caps?: string[];
}

export interface DesktopClusterServerView {
  url: string;
  priority: number;
  is_self: boolean;
  reachable: boolean;
  role: string;
  rtt_ms?: number | null;
  online_nodes?: number | null;
}

export interface DesktopServerHealth {
  ok: boolean;
  bundle_id: string;
  domain_id: string;
  server_root_pubkey: string;
  relay_addrs: string[];
  online_nodes: number;
  role?: 'active' | 'standby' | string;
  service_port?: number | null;
  console_port?: number | null;
  console_url?: string | null;
  active_server_url?: string | null;
  server_urls?: string[];
  cluster_servers?: DesktopClusterServerView[];
  app_version_name?: string;
  app_version_code?: number;
  releases_base_url?: string;
  overlay_cidr?: string | null;
}

export interface DesktopLanWebStatus {
  enabled: boolean;
  running: boolean;
  port: number;
  has_password: boolean;
  urls: string[];
  active_sessions: number;
  error?: string | null;
}

export interface DesktopLocalNodeStatus {
  ok?: boolean;
  mode?: string;
  unified_app?: boolean;
  lan_remote?: boolean;
  lan_same_host?: boolean;
  platform?: string;
  client_is_local: boolean;
  self_node_id: string;
  self_node_name: string;
  self_virtual_ip?: string | null;
  server_url?: string | null;
  server_configured?: boolean;
  has_access_key?: boolean;
  access_key?: string | null;
  username?: string | null;
  joined?: boolean;
  node_enabled?: boolean;
  node_running?: boolean;
  node_connecting?: boolean;
  node_error?: string | null;
  tun_enabled: boolean;
  tun_requested?: boolean;
  tun_error?: string | null;
  proxy_addr?: string | null;
  stream_port?: number | null;
  stream_host_running?: boolean;
  inbound_mode?: string;
  viewer_supported: boolean;
  native_viewers: string[];
  web_control_supported: boolean;
  forwards_supported?: boolean;
  exit_supported?: boolean;
  exit_advertise?: boolean;
  exit_mode?: string | null;
  exit_active_node_name?: string | null;
  exit_tun_active?: boolean;
  exit_proxy_active?: boolean;
  autostart_supported?: boolean;
  autostart_enabled?: boolean;
  lan_web?: DesktopLanWebStatus;
  acp_supported?: boolean;
  acp_available_count?: number;
  app_version_name?: string;
  app_version_code?: number;
  update_available_version?: string | null;
  releases_base_url?: string;
  boot_id?: string | null;
  overlay_cidr?: string | null;
}

export type NetworkSubTabId = 'exit' | 'topology' | 'forwards' | 'gateway' | 'capture';
export type AiSubTabId = 'acp' | 'skills';
export type SecuritySubTabId = 'credentials' | 'keys' | 'audit';

export type DesktopSystemViewId =
  | 'welcome'
  | 'network'
  | 'ai'
  | 'security'
  | 'acp'
  | 'exit'
  | 'forwards'
  | 'gateway'
  | 'capture'
  | 'cluster'
  | 'credentials'
  | 'skills'
  | 'keys'
  | 'topology'
  | 'audit'
  | 'settings';

export type DesktopActiveTab =
  | { type: 'system'; id: DesktopSystemViewId; title: string }
  | { type: 'asset'; id: string; title: string; assetId: string };
