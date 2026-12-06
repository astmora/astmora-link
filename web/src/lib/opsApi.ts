// Typed API client & WebSocket URL builder for Astmora Link integrated Ops (SSH & MySQL)

export type SshAuthKind = 'password' | 'private_key' | 'mfa' | 'credential' | 'none';
export type MfaPrimaryAuth = 'password' | 'private_key' | 'keyboard_interactive';

export interface SshAssetConfigView {
  host: string;
  port: number;
  username: string;
  authKind: SshAuthKind | string;
  hasPassword: boolean;
  hasPrivateKey: boolean;
  hasPassphrase: boolean;
  mfaPrimaryAuth: MfaPrimaryAuth | string;
  hasTotpSecret: boolean;
  credentialId?: string | null;
  defaultDir: string;
  jumpHostAssetId?: string | null;
  configured: boolean;
}

export type CredentialScope =
  | 'ssh'
  | 'mysql'
  | 'postgres'
  | 'redis'
  | 'rdp'
  | 's3'
  | 'elasticsearch';

export interface OpsCredentialView {
  id: string;
  name: string;
  authKind: 'password' | 'private_key' | 'mfa' | string;
  username: string;
  domain: string;
  scopes: CredentialScope[];
  mfaPrimaryAuth: MfaPrimaryAuth | string;
  hasPassword: boolean;
  hasPrivateKey: boolean;
  hasPassphrase: boolean;
  hasTotpSecret: boolean;
  note: string;
  createdAt: number;
  updatedAt: number;
}

export interface SaveOpsCredentialInput {
  name?: string;
  authKind?: 'password' | 'private_key' | 'mfa';
  username?: string;
  domain?: string;
  scopes?: CredentialScope[];
  mfaPrimaryAuth?: MfaPrimaryAuth;
  password?: string;
  clearPassword?: boolean;
  privateKey?: string;
  clearPrivateKey?: boolean;
  passphrase?: string;
  clearPassphrase?: boolean;
  totpSecret?: string;
  clearTotpSecret?: boolean;
  note?: string;
}

export interface TotpPreviewResult {
  code: string;
  remainingSeconds: number;
  period: number;
  digits: number;
}

export interface MysqlAssetConfigView {
  host: string;
  port: number;
  username: string;
  hasPassword: boolean;
  credentialId?: string | null;
  database: string;
  tls: boolean;
  configured: boolean;
}

export interface PostgresAssetConfigView {
  host: string;
  port: number;
  username: string;
  hasPassword: boolean;
  credentialId?: string | null;
  database: string;
  tls: boolean;
  configured: boolean;
}

export interface SqliteAssetConfigView {
  path: string;
  sshAssetId?: string | null;
  isRemote: boolean;
  readOnly: boolean;
  configured: boolean;
}

export interface RedisAssetConfigView {
  host: string;
  port: number;
  username: string;
  hasPassword: boolean;
  credentialId?: string | null;
  database: number;
  tls: boolean;
  tlsSkipVerify?: boolean;
  keySeparator?: string;
  readOnly?: boolean;
  markColor?: string | null;
  configured: boolean;
}

export interface DockerAssetConfigView {
  endpoint: string;
  sshAssetId?: string | null;
  configured: boolean;
}

export interface S3AssetConfigView {
  endpoint: string;
  region: string;
  bucket: string;
  accessKeyId: string;
  hasSecretAccessKey: boolean;
  hasSessionToken: boolean;
  credentialId?: string | null;
  pathStyle: boolean;
  tlsSkipVerify: boolean;
  configured: boolean;
}

export interface ElasticsearchAssetConfigView {
  endpoint: string;
  authType: 'none' | 'basic' | 'api_key' | 'bearer' | string;
  username: string;
  hasPassword: boolean;
  hasApiKey: boolean;
  hasBearerToken: boolean;
  credentialId?: string | null;
  defaultIndex: string;
  tlsSkipVerify: boolean;
  readOnly: boolean;
  markColor?: string | null;
  timeoutSecs: number;
  configured: boolean;
}

export interface RdpAssetConfigView {
  port: number;
  username: string;
  domain: string;
  credentialId?: string | null;
  fullscreen: boolean;
  configured: boolean;
}

export type ProxyHop =
  | { kind: 'peer_link'; assetId: string }
  | { kind: 'ssh_asset'; assetId: string }
  | {
      kind: 'socks5';
      host: string;
      port: number;
      username?: string;
      password?: string;
      credentialId?: string | null;
    };

export type ProxyHopView =
  | { kind: 'peer_link'; assetId: string }
  | { kind: 'ssh_asset'; assetId: string }
  | {
      kind: 'socks5';
      host: string;
      port: number;
      username: string;
      hasPassword: boolean;
      credentialId?: string | null;
    };

export interface CustomAssetConfigView {
  typeSlug: string;
  baseUrl: string;
  credentialId?: string | null;
  fields: Record<string, string>;
  configuredSecretKeys: string[];
  configured: boolean;
}

export interface CustomConfigPatch {
  typeSlug?: string;
  baseUrl?: string;
  credentialId?: string;
  fields?: Record<string, string>;
  secretFields?: Record<string, string>;
  clearSecretFields?: string[];
}

export interface CustomTypeFieldSpec {
  name: string;
  label: string;
  secret: boolean;
  required: boolean;
  placeholder: string;
  defaultValue?: string | null;
}

export interface CustomHttpInjectionSpec {
  target: 'header' | 'query' | string;
  name: string;
  template: string;
}

export interface StoredCustomType {
  slug: string;
  name: string;
  execMode: string;
  description: string;
  defaultBaseUrl: string;
  fields: CustomTypeFieldSpec[];
  injections: CustomHttpInjectionSpec[];
  docsMarkdown: string;
  createdAt: number;
  updatedAt: number;
}

export interface SaveCustomTypeInput {
  slug?: string;
  name?: string;
  execMode?: string;
  description?: string;
  defaultBaseUrl?: string;
  fields?: CustomTypeFieldSpec[];
  injections?: CustomHttpInjectionSpec[];
  docsMarkdown?: string;
}

export type ApprovalMode = 'default' | 'assisted' | 'autopilot';

export interface ModelReviewerConfigView {
  endpoint: string;
  model: string;
  hasApiKey: boolean;
  timeoutSecs: number;
  configured: boolean;
}

export interface ModelReviewerConfigPatch {
  endpoint?: string;
  model?: string;
  apiKey?: string;
  clearApiKey?: boolean;
  timeoutSecs?: number;
}

export interface AssetOpsConfigView {
  assetId: string;
  ssh: SshAssetConfigView;
  mysql: MysqlAssetConfigView;
  postgres?: PostgresAssetConfigView;
  sqlite?: SqliteAssetConfigView;
  redis?: RedisAssetConfigView;
  docker?: DockerAssetConfigView;
  s3?: S3AssetConfigView;
  elasticsearch?: ElasticsearchAssetConfigView;
  custom?: CustomAssetConfigView;
  rdp?: RdpAssetConfigView;
  proxyChain?: ProxyHopView[];
  approvalMode?: ApprovalMode;
  /** Optional remote server-side approval wait fallback */
  modelReviewer?: ModelReviewerConfigView | null;
}

export interface RevealedOpsCredential {
  id: string;
  name: string;
  username: string;
  domain: string;
  password?: string;
  passphrase?: string;
  privateKey?: string;
  totpSecret?: string;
}

export interface RevealedAssetConfigSecrets {
  assetId: string;
  sshPassword?: string;
  sshPassphrase?: string;
  sshPrivateKey?: string;
  sshTotpSecret?: string;
  mysqlPassword?: string;
  postgresPassword?: string;
  redisPassword?: string;
  s3SecretAccessKey?: string;
  s3SessionToken?: string;
  esPassword?: string;
  esApiKey?: string;
  esBearerToken?: string;
}

export interface SshConfigPatch {
  host?: string;
  port?: number;
  username?: string;
  authKind?: string;
  password?: string;
  clearPassword?: boolean;
  privateKey?: string;
  clearPrivateKey?: boolean;
  passphrase?: string;
  clearPassphrase?: boolean;
  mfaPrimaryAuth?: string;
  totpSecret?: string;
  clearTotpSecret?: boolean;
  credentialId?: string;
  oneTimeCode?: string;
  defaultDir?: string;
  jumpHostAssetId?: string;
}

export interface MysqlConfigPatch {
  host?: string;
  port?: number;
  username?: string;
  password?: string;
  clearPassword?: boolean;
  credentialId?: string;
  database?: string;
  tls?: boolean;
}

export type PostgresConfigPatch = MysqlConfigPatch;

export interface SqliteConfigPatch {
  path?: string;
  sshAssetId?: string;
  readOnly?: boolean;
}

export interface RedisConfigPatch {
  host?: string;
  port?: number;
  username?: string;
  password?: string;
  clearPassword?: boolean;
  credentialId?: string;
  database?: number;
  tls?: boolean;
  tlsSkipVerify?: boolean;
  keySeparator?: string;
  readOnly?: boolean;
  markColor?: string;
}

export interface DockerConfigPatch {
  endpoint?: string;
  sshAssetId?: string;
}

export interface S3ConfigPatch {
  endpoint?: string;
  region?: string;
  bucket?: string;
  accessKeyId?: string;
  secretAccessKey?: string;
  clearSecretAccessKey?: boolean;
  sessionToken?: string;
  clearSessionToken?: boolean;
  credentialId?: string;
  pathStyle?: boolean;
  tlsSkipVerify?: boolean;
}

export interface ElasticsearchConfigPatch {
  endpoint?: string;
  authType?: 'none' | 'basic' | 'api_key' | 'bearer' | string;
  username?: string;
  password?: string;
  clearPassword?: boolean;
  apiKey?: string;
  clearApiKey?: boolean;
  bearerToken?: string;
  clearBearerToken?: boolean;
  credentialId?: string;
  defaultIndex?: string;
  tlsSkipVerify?: boolean;
  readOnly?: boolean;
  markColor?: string;
  timeoutSecs?: number;
}

export interface RdpConfigPatch {
  port?: number;
  username?: string;
  domain?: string;
  credentialId?: string;
  fullscreen?: boolean;
}

export interface UpdateOpsConfigInput {
  ssh?: SshConfigPatch;
  mysql?: MysqlConfigPatch;
  postgres?: PostgresConfigPatch;
  sqlite?: SqliteConfigPatch;
  redis?: RedisConfigPatch;
  docker?: DockerConfigPatch;
  s3?: S3ConfigPatch;
  elasticsearch?: ElasticsearchConfigPatch;
  custom?: CustomConfigPatch;
  rdp?: RdpConfigPatch;
  proxyChain?: ProxyHop[];
  approvalMode?: ApprovalMode;
  modelReviewer?: ModelReviewerConfigPatch;
  clearModelReviewerApiKey?: boolean;
}

export interface DriverCapabilities {
  supportsSql: boolean;
  supportsMultiDatabase: boolean;
  supportsSchemaInspect: boolean;
  supportsDdlInspect: boolean;
  supportsRowCommit: boolean;
  supportsRemoteRefresh: boolean;
  supportsSshDelegation: boolean;
  supportsPty: boolean;
  supportsSftp: boolean;
  supportsTunnel: boolean;
  supportsCredentialRef: boolean;
}

export interface DriverFieldDescriptor {
  name: string;
  label: string;
  fieldType: 'text' | 'number' | 'password' | 'boolean' | 'asset_ref' | 'credential_ref' | string;
  required: boolean;
  placeholder: string;
  defaultValue?: string | null;
}

export interface DriverDescriptor {
  id: 'ssh' | 'mysql' | 'postgres' | 'sqlite' | 'redis' | 'docker' | 's3' | 'elasticsearch' | string;
  label: string;
  category: 'shell' | 'sql' | 'kv' | 'container' | 'storage' | 'search' | string;
  description: string;
  defaultPort?: number | null;
  sqlDialect?: string | null;
  quoteIdentifier?: string | null;
  capabilities: DriverCapabilities;
  fields: DriverFieldDescriptor[];
  helpExamples: string[];
}

export interface S3BucketSummary {
  name: string;
  creationDate?: string | null;
}

export interface S3ObjectEntry {
  key: string;
  size: number;
  lastModified?: string | null;
  etag?: string | null;
  storageClass?: string | null;
}

export interface S3ListObjectsResult {
  bucket: string;
  prefix: string;
  delimiter: string;
  commonPrefixes: string[];
  objects: S3ObjectEntry[];
  isTruncated: boolean;
  nextContinuationToken?: string | null;
}

export interface S3PutResult {
  bucket: string;
  key: string;
  size: number;
  etag?: string | null;
}

export interface S3PresignResult {
  bucket: string;
  key: string;
  url: string;
  expiresSecs: number;
}

export interface EsClusterOverview {
  clusterName: string;
  clusterUuid: string;
  nodeName: string;
  version: string;
  distribution: string;
  tagline: string;
  status: string;
  timedOut: boolean;
  numberOfNodes: number;
  numberOfDataNodes: number;
  activePrimaryShards: number;
  activeShards: number;
  relocatingShards: number;
  initializingShards: number;
  unassignedShards: number;
  indicesCount: number;
  docsCount: number;
  storeSizeBytes: number;
  clusterStats?: Record<string, unknown> | null;
  viaTunnel: boolean;
}

export interface EsNodeSummary {
  id: string;
  name: string;
  ip: string;
  roles: string;
  isMaster: boolean;
  heapPercent?: number | null;
  heapCurrentBytes?: number | null;
  heapMaxBytes?: number | null;
  ramPercent?: number | null;
  ramCurrentBytes?: number | null;
  ramMaxBytes?: number | null;
  cpuPercent?: number | null;
  load1m?: number | null;
  diskUsedPercent?: number | null;
  diskUsedBytes?: number | null;
  diskTotalBytes?: number | null;
  diskAvailBytes?: number | null;
  uptime: string;
  version: string;
}

export interface EsIndexSummary {
  index: string;
  uuid: string;
  health: string;
  status: string;
  pri: number;
  rep: number;
  docsCount: number;
  docsDeleted: number;
  storeSizeBytes: number;
  priStoreSizeBytes: number;
  aliases: string[];
  creationDate?: string | null;
  isSystem: boolean;
}

export interface EsIndexDetail {
  index: string;
  mappings: Record<string, unknown>;
  settings: Record<string, unknown>;
  aliases: Record<string, unknown>;
  stats?: Record<string, unknown> | null;
}

export interface EsShardSummary {
  index: string;
  shard: string;
  prirep: string;
  state: string;
  docs?: number | null;
  storeBytes?: number | null;
  ip?: string | null;
  node?: string | null;
  unassignedReason?: string | null;
}

export interface EsDocHit {
  _index: string;
  _id: string;
  _score?: number | null;
  _source: Record<string, unknown>;
  _explanation?: Record<string, unknown> | null;
  sort?: unknown[] | null;
}

export interface EsSearchResult {
  tookMs: number;
  timedOut: boolean;
  total: number;
  totalRelation: string;
  maxScore?: number | null;
  hits: EsDocHit[];
  aggregations?: Record<string, unknown> | null;
  profile?: Record<string, unknown> | null;
  raw: Record<string, unknown>;
}

export interface EsAnalyzeToken {
  token: string;
  startOffset: number;
  endOffset: number;
  type: string;
  position: number;
}

export interface EsRawResponse {
  method: string;
  path: string;
  url: string;
  statusCode: number;
  headers: Record<string, string>;
  bodyText: string;
  bodyJson?: unknown;
  truncated: boolean;
  elapsedMs: number;
  viaTunnel: boolean;
}

export interface RedisDbKeyspaceInfo {
  keys: number;
  expires: number;
  avgTtl: number;
}

export interface RedisServerInfo {
  version: string;
  role: string;
  usedMemoryHuman: string;
  connectedClients: number;
  uptimeInSeconds: number;
  dbsize: number;
  db: number;
  keyspace: Record<string, number>;
  databases?: number;
  usedMemory?: number;
  usedMemoryPeakHuman?: string;
  instantaneousOpsPerSec?: number;
  instantaneousInputKbps?: number;
  instantaneousOutputKbps?: number;
  keyspaceHits?: number;
  keyspaceMisses?: number;
  blockedClients?: number;
  totalCommandsProcessed?: number;
  os?: string;
  redisMode?: string;
  tcpPort?: number;
  keyspaceDetail?: Record<string, RedisDbKeyspaceInfo>;
  sections?: Record<string, Record<string, string>>;
}

export interface RedisKeySummary {
  key: string;
  keyType: string;
  ttl: number;
}

export interface RedisScanPage {
  nextCursor: string;
  keys: RedisKeySummary[];
  done?: boolean;
  scannedRounds?: number;
}

export interface RedisListItem {
  index: number;
  value: string;
}

export interface RedisStreamField {
  field: string;
  value: string;
}

export interface RedisStreamEntry {
  id: string;
  fields: RedisStreamField[];
}

export interface RedisKeyDetail {
  key: string;
  exists: boolean;
  keyType: string;
  ttl: number;
  length?: number | null;
  value: unknown;
  memoryBytes?: number | null;
  encoding?: string | null;
  nextCursor?: string | null;
  hasMore?: boolean;
  isBinary?: boolean;
  rawBase64?: string | null;
  detectedDecode?: string | null;
  detectedFormat?: string | null;
  formattedValue?: string | null;
}

export interface RedisCliResult {
  command: string;
  text: string;
  json: unknown;
}

export interface RedisSetKeyInput {
  db?: number;
  key: string;
  keyType: string;
  ttl?: number;
  value: unknown;
  field?: string;
  oldField?: string;
  score?: number;
  op?: string;
  encode?: string;
  inputEncoding?: string;
  preserveTtl?: boolean;
  index?: number;
}

export interface RedisSlowLogEntry {
  id: number;
  timestamp: number;
  durationUs: number;
  command: string;
  args: string[];
  clientAddr: string;
  clientName: string;
}

export interface RedisClientEntry {
  id: string;
  addr: string;
  name: string;
  db: string;
  age: string;
  idle: string;
  flags: string;
  cmd: string;
  sub: string;
  psub: string;
  qbuf: string;
  obl: string;
  oll: string;
}

export interface RedisBatchDeleteResult {
  matched: number;
  removed: number;
  truncated: boolean;
}

export interface RedisExportEntry {
  key: string;
  keyType: string;
  ttl: number;
  value: unknown;
  isBinary: boolean;
  rawBase64?: string | null;
}

export interface RedisImportResult {
  imported: number;
  skipped: number;
  failed: number;
  errors: string[];
}

export interface DockerContainerStats {
  cpuPercent: number;
  memUsageBytes: number;
  memLimitBytes: number;
  memPercent: number;
  netRxBytes: number;
  netTxBytes: number;
  pids: number;
}

export interface OpsPolicyRule {
  id: string;
  scopeKind: 'asset' | 'group' | 'global' | string;
  scopeId: string;
  scopeName: string;
  resourceKind: string;
  effect: 'allow' | 'deny' | string;
  pattern: string;
  note: string;
  createdBy: string;
  createdAt: number;
}

export interface ShadowedRuleNotice {
  allowRuleId: string;
  allowPattern: string;
  shadowedByRuleId: string;
  shadowedByScope: string;
  shadowedByPattern: string;
}

export interface PolicyListResponse {
  ok: boolean;
  scope: string;
  assetId?: string;
  assetName?: string;
  rules: OpsPolicyRule[];
  shadowedAllows: ShadowedRuleNotice[];
}

export interface CreatePolicyInput {
  scopeKind: 'asset' | 'group' | 'global';
  target?: string;
  type?: string;
  effect: 'allow' | 'deny';
  pattern: string;
  note?: string;
  createdBy?: string;
}

export interface OpsAuditRecord {
  id: number;
  ts: number;
  event: string;
  actor_id?: string | null;
  src_node_id?: string | null;
  dst_node_id?: string | null;
  asset_id?: string | null;
  key_id?: string | null;
  detail?: string | null;
}

export interface UnifiedBatchItemInput {
  asset: string;
  type?: string;
  database?: string;
  command: string;
  timeoutSecs?: number;
}

export interface UnifiedExecResponse {
  ok: boolean;
  status:
    | 'executed'
    | 'policy_blocked'
    | 'needs_authorization'
    | 'needs_tty'
    | 'user_denied'
    | 'error'
    | string;
  code?: string;
  needsAuthorization?: boolean;
  deniedByUser?: boolean;
  approvalSource?: string;
  assetId: string;
  assetName: string;
  driver: string;
  durationMs: number;
  exitCode?: number | null;
  stdout?: string | null;
  stderr?: string | null;
  queryResult?: MysqlQueryResult | null;
  data?: unknown;
  error?: string | null;
  authCommand?: string | null;
}

export type ApprovalDecision = 'allow_once' | 'allow_24h' | 'deny';

export type SshSkillReviewMode = 'none' | 'risk' | 'all';

export interface AccountOpsSettingsResponse {
  ok: boolean;
  sshSkillReviewMode: SshSkillReviewMode;
  opsSkillReviewMode?: SshSkillReviewMode;
  humanReviewEnabled: boolean;
  reviewAppliesToAllDrivers?: boolean;
  defaultModelReviewer?: ModelReviewerConfigView | null;
}

export interface UpdateAccountOpsSettingsInput {
  sshSkillReviewMode?: SshSkillReviewMode;
  defaultModelReviewer?: ModelReviewerConfigPatch;
  clearDefaultModelReviewerApiKey?: boolean;
}

export interface ModelReviewerTestInput {
  scope?: 'account' | 'asset';
  assetId?: string;
  endpoint?: string;
  model?: string;
  apiKey?: string;
  timeoutSecs?: number;
}

export interface ModelReviewerTestResponse {
  ok: boolean;
  verdict: 'approve' | 'reject' | 'unavailable' | string;
  reason: string;
  elapsedMs: number;
  model?: string;
}

export interface PendingApprovalCard {
  id: string;
  accountId: string;
  assetId: string;
  assetName: string;
  driverKind: string;
  commandPreview: string;
  normalizedSubject: string;
  reason: string;
  suggestedPattern: string;
  unauthorizable: boolean;
  createdAt: number;
  expiresAt: number;
  waitersCount: number;
  reviewMode?: SshSkillReviewMode | string;
  agentRiskFlagged?: boolean;
  disable24hGrant?: boolean;
  riskLevel?: 'low' | 'medium' | 'high' | 'critical' | string;
  commandSummary?: string;
  riskDetail?: string;
  recommendation?: string;
}

export interface SessionGrantItem {
  id: string;
  accountId: string;
  assetId: string;
  assetName: string;
  driverKind: string;
  subject: string;
  createdAt: number;
  expiresAt: number;
  grantedBy: string;
}

export interface PendingApprovalsResponse {
  ok: boolean;
  pending: PendingApprovalCard[];
  onlineApprovers: number;
}

export interface SessionGrantsResponse {
  ok: boolean;
  grants: SessionGrantItem[];
}

export interface ResolveApprovalResponse {
  ok: boolean;
  id: string;
  decision: ApprovalDecision | string;
  assetId: string;
}

export type ApprovalWsMessage =
  | { type: 'snapshot'; pending: PendingApprovalCard[]; grants: SessionGrantItem[] }
  | ({ type: 'pending' } & PendingApprovalCard)
  | { type: 'resolved'; id: string; decision: string; reason?: string }
  | { type: 'expired'; id: string }
  | { type: 'grants_updated'; grants: SessionGrantItem[] }
  | { type: 'pong' };

export interface UnifiedBatchResponse {
  ok: boolean;
  total: number;
  succeeded: number;
  blocked: number;
  failed: number;
  results: UnifiedExecResponse[];
}

export interface DockerSystemInfo {
  version: string;
  apiVersion: string;
  os: string;
  arch: string;
  kernelVersion: string;
  containers: number;
  containersRunning: number;
  containersPaused: number;
  containersStopped: number;
  images: number;
  memTotal: number;
  ncpu: number;
  serverName: string;
}

export interface DockerContainerPort {
  privatePort: number;
  publicPort?: number | null;
  protocol: string;
  ip?: string | null;
}

export interface DockerContainerSummary {
  id: string;
  shortId: string;
  names: string[];
  image: string;
  state: string;
  status: string;
  created: number;
  ports: DockerContainerPort[];
}

export interface DockerImageSummary {
  id: string;
  repoTags: string[];
  size: number;
  created: number;
}

export interface DriverTestResult {
  ok: boolean;
  latencyMs: number;
  version?: string | null;
  message: string;
  viaTunnel: boolean;
}

export interface SshExecResult {
  stdout: string;
  stderr: string;
  exitCode: number;
  truncated: boolean;
  elapsedMs: number;
}

export interface SshTunnelSummary {
  id: string;
  assetId: string;
  assetName: string;
  mode: 'local' | 'remote' | 'socks5' | string;
  localHost: string;
  localPort: number;
  remoteHost: string;
  remotePort: number;
  activeConnections: number;
  bytesTransferred: number;
  createdAt: string;
}

export interface OpsSnippet {
  id: string;
  name: string;
  category: string;
  command: string;
  description: string;
  createdAt: number;
  updatedAt: number;
}

export interface GeneratedSshKeypair {
  algorithm: string;
  privateKey: string;
  publicKey: string;
  fingerprint: string;
}

export interface DeployKeyResult {
  installed: boolean;
  alreadyPresent: boolean;
  publicKey: string;
  fingerprint: string;
  message: string;
}

export interface BatchExecHostResult {
  assetId: string;
  assetName: string;
  ok: boolean;
  exitCode: number;
  stdout: string;
  stderr: string;
  error?: string | null;
  elapsedMs: number;
}

export interface SshLiveMetrics {
  cpuTotal: number;
  cpuIdle: number;
  memTotalBytes: number;
  memUsedBytes: number;
  memPercent: number;
  netRxBytes: number;
  netTxBytes: number;
  diskReadBytes: number;
  diskWriteBytes: number;
  load1: number;
  timestampMs: number;
}

export interface SshProcessDetail {
  pid: number;
  ppid: number;
  user: string;
  cpuPercent: number;
  memPercent: number;
  rssKb: number;
  stat: string;
  elapsed: string;
  command: string;
}

export interface SshSystemdUnit {
  unit: string;
  load: string;
  active: string;
  sub: string;
  description: string;
}

export interface SshSystemdListResult {
  available: boolean;
  message?: string | null;
  units: SshSystemdUnit[];
}

export interface SshDockerContainer {
  id: string;
  name: string;
  image: string;
  state: string;
  status: string;
  ports: string;
  runningFor: string;
}

export interface SshDockerListResult {
  available: boolean;
  message?: string | null;
  containers: SshDockerContainer[];
}

export interface SshDiskUsage {
  filesystem: string;
  totalBytes: number;
  usedBytes: number;
  availBytes: number;
  usePercent: number;
  mountPoint: string;
}

export interface SshProcessInfo {
  pid: number;
  user: string;
  cpuPercent: string;
  memPercent: string;
  command: string;
}

export interface SshListenPort {
  localAddr: string;
  port: number;
}

export interface SshHostTelemetry {
  hostname: string;
  osName: string;
  kernel: string;
  arch: string;
  uptimeSeconds: number;
  cpuCores: number;
  load1: number;
  load5: number;
  load15: number;
  memTotalBytes: number;
  memUsedBytes: number;
  swapTotalBytes: number;
  swapUsedBytes: number;
  disks: SshDiskUsage[];
  topProcesses: SshProcessInfo[];
  listenPorts: SshListenPort[];
  keyType: string;
  fingerprint: string;
  collectedAt: string;
}

export interface SftpEntry {
  name: string;
  path: string;
  kind: 'dir' | 'file' | 'symlink' | 'other' | string;
  size: number;
  permissions: string;
  mode: number;
  modifiedAt: number | null;
  uid: number | null;
  gid: number | null;
}

export interface SftpDirListing {
  cwd: string;
  entries: SftpEntry[];
}

export interface SftpFileContent {
  path: string;
  size: number;
  isBinary: boolean;
  content: string | null;
  modifiedAt: number | null;
}

export interface MysqlColumnInfo {
  name: string;
  columnType: string;
  nullable: boolean;
  isPrimaryKey: boolean;
  defaultValue: string | null;
  extra: string;
  comment: string;
}

export interface MysqlTableInfo {
  name: string;
  engine: string;
  rowEstimate: number;
  comment: string;
  columns: MysqlColumnInfo[];
}

export interface MysqlSchemaOverview {
  database: string;
  tables: MysqlTableInfo[];
}

export interface MysqlIndexInfo {
  keyName: string;
  nonUnique: number;
  columnName: string;
  indexType: string;
}

export interface MysqlTableDdl {
  database: string;
  table: string;
  createSql: string;
  columns: MysqlColumnInfo[];
  indexes: MysqlIndexInfo[];
}

export interface MysqlResultColumn {
  name: string;
  typeName: string;
}

export interface MysqlQueryResult {
  database: string | null;
  columns: MysqlResultColumn[];
  rows: unknown[][];
  truncated: boolean;
  rowsAffected: number;
  lastInsertId: number;
  elapsedMs: number;
}

export interface MysqlRowEdit {
  primaryKeys: Record<string, unknown>;
  changes: Record<string, unknown>;
}

export interface MysqlSchemaDiffItem {
  table: string;
  column: string;
  sourceDef: string;
  targetDef: string;
  status: 'missing_in_target' | 'type_mismatch' | 'matched' | string;
  syncDdl: string;
}

export interface MysqlSchemaDiffResult {
  sourceDatabase: string;
  targetDatabase: string;
  diffs: MysqlSchemaDiffItem[];
  migrationSql: string;
}

export interface OpsAssetRef {
  id: string;
  kind: string;
  name: string;
  alias: string;
  host_node_id?: string;
  is_primary_node: boolean;
  online: boolean;
  virtual_ip?: string;
  target_host?: string;
  target_port?: number;
  groups?: string[];
}

export class OpsApiError extends Error {
  status: number;
  code: string;
  constructor(status: number, code: string, message: string) {
    super(message);
    this.status = status;
    this.code = code;
  }
}

function effectiveBearerToken(accessKey: string): string | null {
  const trimmed = accessKey.trim();
  return trimmed && trimmed !== '__lan_cookie__' ? trimmed : null;
}

async function opsFetch<T>(
  accessKey: string,
  path: string,
  init: RequestInit = {},
): Promise<T> {
  const headers = new Headers(init.headers);
  const token = effectiveBearerToken(accessKey);
  if (token) {
    headers.set('Authorization', `Bearer ${token}`);
  }
  if (init.body && !(init.body instanceof Uint8Array) && !(init.body instanceof ArrayBuffer) && !(init.body instanceof Blob) && !headers.has('Content-Type')) {
    headers.set('Content-Type', 'application/json');
  }
  const resp = await fetch(path, { ...init, headers });
  if (resp.status === 204 || resp.status === 201) {
    const ct = resp.headers.get('content-type') || '';
    if (!ct.includes('application/json')) {
      return undefined as T;
    }
  }
  const text = await resp.text();
  let parsed: Record<string, unknown> | null = null;
  if (text) {
    try {
      parsed = JSON.parse(text) as Record<string, unknown>;
    } catch {
      parsed = null;
    }
  }
  if (!resp.ok) {
    const msg =
      (parsed && typeof parsed.message === 'string' && parsed.message) ||
      (parsed && typeof parsed.error === 'string' && parsed.error) ||
      text ||
      `HTTP ${resp.status}`;
    const code = (parsed && typeof parsed.code === 'string' && parsed.code) || 'HTTP_ERROR';
    throw new OpsApiError(resp.status, code, msg);
  }
  return (parsed ?? (text as unknown)) as T;
}

export function formatOpsError(err: unknown): string {
  if (err instanceof OpsApiError) return err.message;
  if (err instanceof Error) return err.message;
  return String(err);
}

export function buildSshPtyWsUrl(
  accessKey: string,
  assetId: string,
  cols: number,
  rows: number,
  term = 'xterm-256color',
): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const params = new URLSearchParams({
    token: accessKey.trim(),
    cols: String(cols),
    rows: String(rows),
    term,
  });
  return `${proto}//${window.location.host}/ws/v1/ops/ssh/${encodeURIComponent(assetId)}/pty?${params.toString()}`;
}

export function buildOpsApprovalsWsUrl(accessKey: string): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const trimmed = accessKey.trim();
  if (trimmed && trimmed !== '__lan_cookie__') {
    const params = new URLSearchParams({ token: trimmed });
    return `${proto}//${window.location.host}/ws/v1/ops/approvals?${params.toString()}`;
  }
  return `${proto}//${window.location.host}/ws/v1/ops/approvals`;
}

export function buildRedisPubSubWsUrl(accessKey: string, assetId: string, db?: number): string {
  const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
  const params = new URLSearchParams();
  const trimmed = accessKey.trim();
  if (trimmed && trimmed !== '__lan_cookie__') {
    params.set('token', trimmed);
  }
  if (db !== undefined) {
    params.set('db', String(db));
  }
  const qs = params.toString() ? `?${params.toString()}` : '';
  return `${proto}//${window.location.host}/ws/v1/ops/redis/${encodeURIComponent(assetId)}/pubsub${qs}`;
}

export function listPendingApprovals(accessKey: string): Promise<PendingApprovalsResponse> {
  return opsFetch<PendingApprovalsResponse>(accessKey, `/api/v1/ops/approvals/pending`);
}

export function resolveOpsApproval(
  accessKey: string,
  id: string,
  decision: ApprovalDecision,
  reason?: string,
): Promise<ResolveApprovalResponse> {
  return opsFetch<ResolveApprovalResponse>(
    accessKey,
    `/api/v1/ops/approvals/${encodeURIComponent(id)}/resolve`,
    {
      method: 'POST',
      body: JSON.stringify({ decision, reason }),
    },
  );
}

export function listOpsGrants(accessKey: string): Promise<SessionGrantsResponse> {
  return opsFetch<SessionGrantsResponse>(accessKey, `/api/v1/ops/grants`);
}

export function revokeOpsGrant(
  accessKey: string,
  grantId: string,
): Promise<{ ok: boolean; id: string }> {
  return opsFetch<{ ok: boolean; id: string }>(
    accessKey,
    `/api/v1/ops/grants/${encodeURIComponent(grantId)}`,
    { method: 'DELETE' },
  );
}

export function getOpsSettings(accessKey: string): Promise<AccountOpsSettingsResponse> {
  return opsFetch<AccountOpsSettingsResponse>(accessKey, `/api/v1/ops/settings`);
}

export function updateOpsSettings(
  accessKey: string,
  input: SshSkillReviewMode | UpdateAccountOpsSettingsInput,
): Promise<AccountOpsSettingsResponse> {
  const body =
    typeof input === 'string' ? { sshSkillReviewMode: input } : input;
  return opsFetch<AccountOpsSettingsResponse>(accessKey, `/api/v1/ops/settings`, {
    method: 'PUT',
    body: JSON.stringify(body),
  });
}

export function testModelReviewer(
  accessKey: string,
  input: ModelReviewerTestInput,
): Promise<ModelReviewerTestResponse> {
  return opsFetch<ModelReviewerTestResponse>(accessKey, `/api/v1/ops/model-reviewer/test`, {
    method: 'POST',
    body: JSON.stringify(input),
  });
}

export function updateAssetOpsConfig(
  accessKey: string,
  assetId: string,
  patch: UpdateOpsConfigInput,
): Promise<AssetOpsConfigView> {
  return opsFetch<AssetOpsConfigView>(
    accessKey,
    `/api/v1/ops/assets/${encodeURIComponent(assetId)}/config`,
    { method: 'PUT', body: JSON.stringify(patch) },
  );
}

export interface SftpUploadOptions {
  onProgress?: (pct: number) => void;
  onBytes?: (loaded: number, total: number) => void;
  signal?: AbortSignal;
}

export function buildSftpDownloadUrl(
  accessKey: string,
  assetId: string,
  remotePath: string,
): string {
  const params = new URLSearchParams({ path: remotePath });
  const token = effectiveBearerToken(accessKey);
  if (token) {
    params.set('token', token);
  }
  return `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/download?${params.toString()}`;
}

export const opsApi = {
  getConfig: (accessKey: string, assetId: string) =>
    opsFetch<AssetOpsConfigView>(
      accessKey,
      `/api/v1/ops/assets/${encodeURIComponent(assetId)}/config`,
    ),

  saveConfig: (accessKey: string, assetId: string, patch: UpdateOpsConfigInput) =>
    opsFetch<AssetOpsConfigView>(
      accessKey,
      `/api/v1/ops/assets/${encodeURIComponent(assetId)}/config`,
      { method: 'PUT', body: JSON.stringify(patch) },
    ),

  listDrivers: (accessKey: string) =>
    opsFetch<DriverDescriptor[]>(accessKey, `/api/v1/ops/drivers`),

  testConnection: (
    accessKey: string,
    assetId: string,
    payload: {
      kind:
        | 'ssh'
        | 'mysql'
        | 'postgres'
        | 'sqlite'
        | 'redis'
        | 'docker'
        | 's3'
        | 'elasticsearch'
        | 'http';
      connectorNodeId?: string | null;
      targetHost?: string;
      targetPort?: number;
      ssh?: SshConfigPatch;
      mysql?: MysqlConfigPatch;
      postgres?: PostgresConfigPatch;
      sqlite?: SqliteConfigPatch;
      redis?: RedisConfigPatch;
      docker?: DockerConfigPatch;
      s3?: S3ConfigPatch;
      elasticsearch?: ElasticsearchConfigPatch;
      custom?: CustomConfigPatch;
    },
  ) =>
    opsFetch<DriverTestResult>(
      accessKey,
      `/api/v1/ops/assets/${encodeURIComponent(assetId)}/test`,
      { method: 'POST', body: JSON.stringify(payload) },
    ),

  testPreviewConnection: (
    accessKey: string,
    payload: {
      kind:
        | 'ssh'
        | 'mysql'
        | 'postgres'
        | 'sqlite'
        | 'redis'
        | 'docker'
        | 's3'
        | 'elasticsearch'
        | 'http';
      connectorNodeId?: string | null;
      targetHost?: string;
      targetPort?: number;
      ssh?: SshConfigPatch;
      mysql?: MysqlConfigPatch;
      postgres?: PostgresConfigPatch;
      sqlite?: SqliteConfigPatch;
      redis?: RedisConfigPatch;
      docker?: DockerConfigPatch;
      s3?: S3ConfigPatch;
      elasticsearch?: ElasticsearchConfigPatch;
      custom?: CustomConfigPatch;
    },
  ) =>
    opsFetch<DriverTestResult>(accessKey, `/api/v1/ops/test-connection`, {
      method: 'POST',
      body: JSON.stringify(payload),
    }),

  // Reusable SSH Credentials & TOTP Preview
  listCredentials: (accessKey: string) =>
    opsFetch<OpsCredentialView[]>(accessKey, `/api/v1/ops/credentials`),

  createCredential: (accessKey: string, input: SaveOpsCredentialInput) =>
    opsFetch<OpsCredentialView>(accessKey, `/api/v1/ops/credentials`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  updateCredential: (accessKey: string, credId: string, input: SaveOpsCredentialInput) =>
    opsFetch<OpsCredentialView>(
      accessKey,
      `/api/v1/ops/credentials/${encodeURIComponent(credId)}`,
      { method: 'PUT', body: JSON.stringify(input) },
    ),

  deleteCredential: (accessKey: string, credId: string) =>
    opsFetch<{ ok: boolean; id: string }>(
      accessKey,
      `/api/v1/ops/credentials/${encodeURIComponent(credId)}`,
      { method: 'DELETE' },
    ),

  revealCredential: (accessKey: string, credId: string) =>
    opsFetch<RevealedOpsCredential>(
      accessKey,
      `/api/v1/ops/credentials/${encodeURIComponent(credId)}/reveal`,
      { method: 'POST' },
    ),

  revealAssetConfigSecrets: (accessKey: string, assetId: string) =>
    opsFetch<RevealedAssetConfigSecrets>(
      accessKey,
      `/api/v1/ops/assets/${encodeURIComponent(assetId)}/config/reveal`,
      { method: 'POST' },
    ),

  previewTotp: (
    accessKey: string,
    input: { totpSecret?: string; assetId?: string; credentialId?: string },
  ) =>
    opsFetch<TotpPreviewResult>(accessKey, `/api/v1/ops/totp/preview`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  // Cloud-Synced Parameterized Snippets
  listSnippets: (accessKey: string) => opsFetch<OpsSnippet[]>(accessKey, `/api/v1/ops/snippets`),

  createSnippet: (
    accessKey: string,
    input: { name: string; category?: string; command: string; description?: string },
  ) =>
    opsFetch<OpsSnippet>(accessKey, `/api/v1/ops/snippets`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  updateSnippet: (
    accessKey: string,
    snippetId: string,
    input: { name?: string; category?: string; command?: string; description?: string },
  ) =>
    opsFetch<OpsSnippet>(
      accessKey,
      `/api/v1/ops/snippets/${encodeURIComponent(snippetId)}`,
      { method: 'PUT', body: JSON.stringify(input) },
    ),

  deleteSnippet: (accessKey: string, snippetId: string) =>
    opsFetch<{ ok: boolean; id: string }>(
      accessKey,
      `/api/v1/ops/snippets/${encodeURIComponent(snippetId)}`,
      { method: 'DELETE' },
    ),

  // Global SSH Keygen & Multi-Host Batch Exec
  sshKeygen: (
    accessKey: string,
    input: { algorithm?: 'ed25519' | 'rsa4096'; comment?: string; passphrase?: string },
  ) =>
    opsFetch<GeneratedSshKeypair>(accessKey, `/api/v1/ops/ssh/keygen`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  sshDeployKey: (
    accessKey: string,
    assetId: string,
    input: {
      credentialId?: string;
      publicKey?: string;
      privateKey?: string;
      passphrase?: string;
      switchAuth?: boolean;
    },
  ) =>
    opsFetch<DeployKeyResult>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/deploy-key`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  sshBatchExec: (
    accessKey: string,
    input: { assetIds: string[]; command: string; timeoutSecs?: number },
  ) =>
    opsFetch<BatchExecHostResult[]>(accessKey, `/api/v1/ops/ssh/batch-exec`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  // Live Metrics, Processes, Systemd, Docker
  sshMetrics: (accessKey: string, assetId: string) =>
    opsFetch<SshLiveMetrics>(accessKey, `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/metrics`),

  sshProcesses: (accessKey: string, assetId: string) =>
    opsFetch<SshProcessDetail[]>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/processes`,
    ),

  sshKillProcess: (
    accessKey: string,
    assetId: string,
    pid: number,
    signal: 'TERM' | 'KILL' | 'HUP' | 'INT' = 'TERM',
  ) =>
    opsFetch<{ ok: boolean; message: string }>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/processes/kill`,
      { method: 'POST', body: JSON.stringify({ pid, signal }) },
    ),

  sshServices: (accessKey: string, assetId: string) =>
    opsFetch<SshSystemdListResult>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/services`,
    ),

  sshServiceAction: (
    accessKey: string,
    assetId: string,
    unit: string,
    action: 'start' | 'stop' | 'restart' | 'reload' | 'enable' | 'disable',
  ) =>
    opsFetch<{ ok: boolean; message: string }>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/services/action`,
      { method: 'POST', body: JSON.stringify({ unit, action }) },
    ),

  sshDockerContainers: (accessKey: string, assetId: string) =>
    opsFetch<SshDockerListResult>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/docker/containers`,
    ),

  sshDockerAction: (
    accessKey: string,
    assetId: string,
    containerId: string,
    action: 'start' | 'stop' | 'restart' | 'pause' | 'unpause' | 'rm',
  ) =>
    opsFetch<{ ok: boolean; message: string }>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/docker/action`,
      { method: 'POST', body: JSON.stringify({ containerId, action }) },
    ),

  sftpExtract: (accessKey: string, assetId: string, path: string, destDir?: string) =>
    opsFetch<{ ok: boolean; message: string }>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/extract`,
      { method: 'POST', body: JSON.stringify({ path, destDir }) },
    ),

  sftpDownloadArchive: async (accessKey: string, assetId: string, paths: string[]) => {
    const headers: Record<string, string> = {
      'Content-Type': 'application/json',
    };
    const token = effectiveBearerToken(accessKey);
    if (token) {
      headers.Authorization = `Bearer ${token}`;
    }
    const resp = await fetch(`/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/archive`, {
      method: 'POST',
      credentials: 'same-origin',
      headers,
      body: JSON.stringify({ paths }),
    });
    if (!resp.ok) {
      const txt = await resp.text();
      let msg = txt || `HTTP ${resp.status}`;
      try {
        const parsed = JSON.parse(txt) as { message?: string; error?: string };
        msg = parsed.message || parsed.error || msg;
      } catch {
        // ignore
      }
      throw new OpsApiError(resp.status, 'ARCHIVE_ERROR', msg);
    }
    const blob = await resp.blob();
    const cd = resp.headers.get('content-disposition') || '';
    const utf8Match = /filename\*=UTF-8''([^;\s]+)/i.exec(cd);
    const asciiMatch = /filename="([^"]+)"/.exec(cd);
    let filename = asciiMatch?.[1] || 'archive.tar.gz';
    if (utf8Match?.[1]) {
      try {
        filename = decodeURIComponent(utf8Match[1]);
      } catch {
        // fallback to asciiMatch
      }
    }
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    return filename;
  },

  // SSH & SFTP
  sshTelemetry: (accessKey: string, assetId: string) =>
    opsFetch<SshHostTelemetry>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/telemetry`,
    ),

  sshExec: (accessKey: string, assetId: string, command: string, timeoutSecs = 30) =>
    opsFetch<SshExecResult>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/exec`,
      { method: 'POST', body: JSON.stringify({ command, timeoutSecs }) },
    ),

  sftpList: (accessKey: string, assetId: string, path?: string) => {
    const qs = path ? `?path=${encodeURIComponent(path)}` : '';
    return opsFetch<SftpDirListing>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/list${qs}`,
    );
  },

  sftpRead: (accessKey: string, assetId: string, path: string) =>
    opsFetch<SftpFileContent>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/read?path=${encodeURIComponent(path)}`,
    ),

  sftpWrite: (accessKey: string, assetId: string, path: string, content: string) =>
    opsFetch<{ path: string; bytesWritten: number }>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/write`,
      { method: 'POST', body: JSON.stringify({ path, content }) },
    ),

  sftpUpload: (
    accessKey: string,
    assetId: string,
    path: string,
    file: File,
    onProgressOrOpts?: ((pct: number) => void) | SftpUploadOptions,
  ) =>
    new Promise<{ path: string; bytesWritten: number }>((resolve, reject) => {
      const opts: SftpUploadOptions =
        typeof onProgressOrOpts === 'function'
          ? { onProgress: onProgressOrOpts }
          : (onProgressOrOpts ?? {});
      if (opts.signal?.aborted) {
        reject(new OpsApiError(0, 'ABORTED', '已取消上传'));
        return;
      }

      const xhr = new XMLHttpRequest();
      let settled = false;
      const cleanupAbort = () => {
        if (opts.signal) {
          opts.signal.removeEventListener('abort', onAbortSignal);
        }
      };
      const onAbortSignal = () => {
        xhr.abort();
      };
      opts.signal?.addEventListener('abort', onAbortSignal, { once: true });

      xhr.withCredentials = true;
      xhr.open(
        'POST',
        `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/upload?path=${encodeURIComponent(path)}`,
      );
      const token = effectiveBearerToken(accessKey);
      if (token) {
        xhr.setRequestHeader('Authorization', `Bearer ${token}`);
      }
      xhr.setRequestHeader('Content-Type', 'application/octet-stream');
      xhr.upload.onprogress = (ev) => {
        const total = ev.lengthComputable ? ev.total : file.size;
        opts.onBytes?.(ev.loaded, total);
        if (ev.lengthComputable && ev.total > 0 && opts.onProgress) {
          opts.onProgress(Math.min(99, Math.round((ev.loaded / ev.total) * 100)));
        }
      };
      xhr.onload = () => {
        cleanupAbort();
        if (settled) return;
        settled = true;
        const text = xhr.responseText || '';
        let parsed: Record<string, unknown> | null = null;
        try {
          parsed = text ? (JSON.parse(text) as Record<string, unknown>) : null;
        } catch {
          parsed = null;
        }
        if (xhr.status >= 200 && xhr.status < 300) {
          opts.onBytes?.(file.size, file.size);
          opts.onProgress?.(100);
          resolve((parsed ?? { path, bytesWritten: file.size }) as { path: string; bytesWritten: number });
        } else {
          const msg =
            (parsed && typeof parsed.message === 'string' && parsed.message) ||
            (parsed && typeof parsed.error === 'string' && parsed.error) ||
            text ||
            `HTTP ${xhr.status}`;
          const code = (parsed && typeof parsed.code === 'string' && parsed.code) || 'HTTP_ERROR';
          reject(new OpsApiError(xhr.status, code, msg));
        }
      };
      xhr.onerror = () => {
        cleanupAbort();
        if (settled) return;
        settled = true;
        reject(new OpsApiError(0, 'NETWORK_ERROR', '文件上传网络中断'));
      };
      xhr.onabort = () => {
        cleanupAbort();
        if (settled) return;
        settled = true;
        reject(new OpsApiError(0, 'ABORTED', '已取消上传'));
      };
      xhr.ontimeout = () => {
        cleanupAbort();
        if (settled) return;
        settled = true;
        reject(new OpsApiError(0, 'TIMEOUT', '文件上传超时'));
      };
      xhr.send(file);
    }),

  sshListTunnels: (accessKey: string, assetId: string) =>
    opsFetch<SshTunnelSummary[]>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/tunnels`,
    ),

  sshCreateTunnel: (
    accessKey: string,
    assetId: string,
    input: {
      mode?: 'local' | 'remote' | 'socks5';
      localHost?: string;
      localPort: number;
      remoteHost?: string;
      remotePort?: number;
    },
  ) =>
    opsFetch<SshTunnelSummary>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/tunnels`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  sshStopTunnel: (accessKey: string, assetId: string, tunnelId: string) =>
    opsFetch<void>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/tunnels/${encodeURIComponent(tunnelId)}`,
      { method: 'DELETE' },
    ),

  sftpMkdir: (accessKey: string, assetId: string, path: string) =>
    opsFetch<void>(accessKey, `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/mkdir`, {
      method: 'POST',
      body: JSON.stringify({ path }),
    }),

  sftpRename: (accessKey: string, assetId: string, oldPath: string, newPath: string) =>
    opsFetch<void>(accessKey, `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/rename`, {
      method: 'POST',
      body: JSON.stringify({ oldPath, newPath }),
    }),

  sftpChmod: (accessKey: string, assetId: string, path: string, mode: string) =>
    opsFetch<void>(accessKey, `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/chmod`, {
      method: 'POST',
      body: JSON.stringify({ path, mode }),
    }),

  sftpDelete: (accessKey: string, assetId: string, path: string, isDir: boolean) =>
    opsFetch<void>(
      accessKey,
      `/api/v1/ops/ssh/${encodeURIComponent(assetId)}/sftp/entry?path=${encodeURIComponent(path)}&isDir=${isDir ? 'true' : 'false'}`,
      { method: 'DELETE' },
    ),

  // MySQL
  mysqlDatabases: (accessKey: string, assetId: string) =>
    opsFetch<string[]>(
      accessKey,
      `/api/v1/ops/mysql/${encodeURIComponent(assetId)}/databases`,
    ),

  mysqlSchema: (accessKey: string, assetId: string, database: string) =>
    opsFetch<MysqlSchemaOverview>(
      accessKey,
      `/api/v1/ops/mysql/${encodeURIComponent(assetId)}/schema?database=${encodeURIComponent(database)}`,
    ),

  mysqlDdl: (accessKey: string, assetId: string, database: string, table: string) =>
    opsFetch<MysqlTableDdl>(
      accessKey,
      `/api/v1/ops/mysql/${encodeURIComponent(assetId)}/ddl?database=${encodeURIComponent(database)}&table=${encodeURIComponent(table)}`,
    ),

  mysqlQuery: (
    accessKey: string,
    assetId: string,
    input: { database?: string; sql: string; maxRows?: number },
  ) =>
    opsFetch<MysqlQueryResult>(
      accessKey,
      `/api/v1/ops/mysql/${encodeURIComponent(assetId)}/query`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  mysqlCommitRows: (
    accessKey: string,
    assetId: string,
    input: { database: string; table: string; edits: MysqlRowEdit[] },
  ) =>
    opsFetch<{ rowsAffected: number }>(
      accessKey,
      `/api/v1/ops/mysql/${encodeURIComponent(assetId)}/rows/commit`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  mysqlSchemaDiff: (
    accessKey: string,
    input: {
      sourceAssetId: string;
      sourceDatabase: string;
      targetAssetId: string;
      targetDatabase: string;
    },
  ) =>
    opsFetch<MysqlSchemaDiffResult>(accessKey, `/api/v1/ops/mysql/schema-diff`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  // Unified Descriptor-driven SQL DB (MySQL / PostgreSQL / SQLite)
  dbDatabases: (accessKey: string, assetId: string, driver?: string) => {
    const qs = driver ? `?driver=${encodeURIComponent(driver)}` : '';
    return opsFetch<string[]>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/databases${qs}`,
    );
  },

  dbSchema: (accessKey: string, assetId: string, database?: string, driver?: string) => {
    const params = new URLSearchParams();
    if (database) params.set('database', database);
    if (driver) params.set('driver', driver);
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<MysqlSchemaOverview>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/schema${qs}`,
    );
  },

  dbDdl: (
    accessKey: string,
    assetId: string,
    table: string,
    database?: string,
    driver?: string,
  ) => {
    const params = new URLSearchParams({ table });
    if (database) params.set('database', database);
    if (driver) params.set('driver', driver);
    return opsFetch<MysqlTableDdl>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/ddl?${params.toString()}`,
    );
  },

  dbQuery: (
    accessKey: string,
    assetId: string,
    input: { database?: string; sql: string; maxRows?: number; driver?: string },
  ) =>
    opsFetch<MysqlQueryResult>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/query`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  dbCommitRows: (
    accessKey: string,
    assetId: string,
    input: { database: string; table: string; edits: MysqlRowEdit[]; driver?: string },
  ) =>
    opsFetch<{ rowsAffected: number; driver: string }>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/rows/commit`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  dbRefresh: (accessKey: string, assetId: string) =>
    opsFetch<{ ok: boolean; assetId: string }>(
      accessKey,
      `/api/v1/ops/db/${encodeURIComponent(assetId)}/refresh`,
      { method: 'POST' },
    ),

  // Redis
  redisInfo: (accessKey: string, assetId: string, db?: number) =>
    opsFetch<RedisServerInfo>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/info${db !== undefined ? `?db=${db}` : ''}`,
    ),

  redisScan: (
    accessKey: string,
    assetId: string,
    opts?: {
      db?: number;
      pattern?: string;
      keyType?: string;
      exact?: boolean;
      meta?: boolean;
      cursor?: number;
      count?: number;
    },
  ) => {
    const params = new URLSearchParams();
    if (opts?.db !== undefined) params.set('db', String(opts.db));
    if (opts?.pattern) params.set('pattern', opts.pattern);
    if (opts?.keyType) params.set('keyType', opts.keyType);
    if (opts?.exact) params.set('exact', 'true');
    if (opts?.meta) params.set('meta', 'true');
    if (opts?.cursor !== undefined) params.set('cursor', String(opts.cursor));
    if (opts?.count !== undefined) params.set('count', String(opts.count));
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<RedisScanPage>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/scan${qs}`,
    );
  },

  redisGetKey: (
    accessKey: string,
    assetId: string,
    key: string,
    db?: number,
    opts?: {
      cursor?: number;
      streamCursor?: string;
      count?: number;
      matchPattern?: string;
      decode?: string;
      format?: string;
    },
  ) => {
    const params = new URLSearchParams({ key });
    if (db !== undefined) params.set('db', String(db));
    if (opts?.cursor !== undefined) params.set('cursor', String(opts.cursor));
    if (opts?.streamCursor) params.set('streamCursor', opts.streamCursor);
    if (opts?.count !== undefined) params.set('count', String(opts.count));
    if (opts?.matchPattern) params.set('matchPattern', opts.matchPattern);
    if (opts?.decode) params.set('decode', opts.decode);
    if (opts?.format) params.set('format', opts.format);
    return opsFetch<RedisKeyDetail>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/key?${params.toString()}`,
    );
  },

  redisSetKey: (accessKey: string, assetId: string, input: RedisSetKeyInput) =>
    opsFetch<RedisKeyDetail>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/key`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisUpdateTtl: (
    accessKey: string,
    assetId: string,
    input: { db?: number; key: string; ttl: number },
  ) =>
    opsFetch<{ ok: boolean; ttl: number }>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/ttl`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisRenameKey: (
    accessKey: string,
    assetId: string,
    input: { db?: number; key: string; newKey: string; overwrite?: boolean },
  ) =>
    opsFetch<{ ok: boolean; newKey: string }>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/rename`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisDeleteKey: (
    accessKey: string,
    assetId: string,
    key: string,
    db?: number,
    asyncUnlink = true,
  ) => {
    const params = new URLSearchParams({ key });
    if (db !== undefined) params.set('db', String(db));
    if (!asyncUnlink) params.set('async', 'false');
    return opsFetch<{ ok: boolean; removed: number }>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/key?${params.toString()}`,
      { method: 'DELETE' },
    );
  },

  redisBatchDelete: (
    accessKey: string,
    assetId: string,
    input: { db?: number; keys?: string[]; pattern?: string; async?: boolean },
  ) =>
    opsFetch<RedisBatchDeleteResult>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/keys/delete`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisBatchTtl: (
    accessKey: string,
    assetId: string,
    input: { db?: number; keys: string[]; ttl: number },
  ) =>
    opsFetch<{ ok: boolean; updated: number; ttl: number }>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/keys/ttl`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisExportKeys: (
    accessKey: string,
    assetId: string,
    input: { db?: number; keys: string[] },
  ) =>
    opsFetch<RedisExportEntry[]>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/keys/export`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisImportKeys: (
    accessKey: string,
    assetId: string,
    input: {
      db?: number;
      entries: RedisExportEntry[];
      conflict?: 'skip' | 'overwrite';
      ttlMode?: 'keep' | 'persist' | 'custom';
      customTtl?: number;
    },
  ) =>
    opsFetch<RedisImportResult>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/keys/import`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisSlowLog: (
    accessKey: string,
    assetId: string,
    opts?: { db?: number; count?: number },
  ) => {
    const params = new URLSearchParams();
    if (opts?.db !== undefined) params.set('db', String(opts.db));
    if (opts?.count !== undefined) params.set('count', String(opts.count));
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<RedisSlowLogEntry[]>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/slowlog${qs}`,
    );
  },

  redisClients: (accessKey: string, assetId: string, db?: number) =>
    opsFetch<RedisClientEntry[]>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/clients${db !== undefined ? `?db=${db}` : ''}`,
    ),

  redisPublish: (
    accessKey: string,
    assetId: string,
    input: { db?: number; channel: string; message: string },
  ) =>
    opsFetch<{ ok: boolean; receivers: number }>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/publish`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  redisExec: (accessKey: string, assetId: string, command: string, db?: number) =>
    opsFetch<RedisCliResult>(
      accessKey,
      `/api/v1/ops/redis/${encodeURIComponent(assetId)}/exec`,
      { method: 'POST', body: JSON.stringify({ command, db }) },
    ),

  // Docker
  dockerInfo: (accessKey: string, assetId: string) =>
    opsFetch<DockerSystemInfo>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/info`,
    ),

  dockerContainers: (accessKey: string, assetId: string) =>
    opsFetch<DockerContainerSummary[]>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/containers`,
    ),

  dockerContainerAction: (accessKey: string, assetId: string, containerId: string, action: string) =>
    opsFetch<{ ok: boolean; containerId: string; action: string }>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/containers/${encodeURIComponent(containerId)}/action`,
      { method: 'POST', body: JSON.stringify({ action }) },
    ),

  dockerContainerLogs: (accessKey: string, assetId: string, containerId: string, tail = 200) =>
    opsFetch<{ containerId: string; tail: number; logs: string }>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/containers/${encodeURIComponent(containerId)}/logs?tail=${tail}`,
    ),

  dockerContainerStats: (accessKey: string, assetId: string, containerId: string) =>
    opsFetch<DockerContainerStats>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/containers/${encodeURIComponent(containerId)}/stats`,
    ),

  dockerContainerInspect: (accessKey: string, assetId: string, containerId: string) =>
    opsFetch<unknown>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/containers/${encodeURIComponent(containerId)}/inspect`,
    ),

  dockerImages: (accessKey: string, assetId: string) =>
    opsFetch<DockerImageSummary[]>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/images`,
    ),

  dockerRemoveImage: (accessKey: string, assetId: string, imageId: string) =>
    opsFetch<void>(
      accessKey,
      `/api/v1/ops/docker/${encodeURIComponent(assetId)}/images/${encodeURIComponent(imageId)}`,
      { method: 'DELETE' },
    ),

  // S3 Object Storage
  s3ListBuckets: (accessKey: string, assetId: string) =>
    opsFetch<S3BucketSummary[]>(
      accessKey,
      `/api/v1/ops/s3/${encodeURIComponent(assetId)}/buckets`,
    ),

  s3ListObjects: (
    accessKey: string,
    assetId: string,
    opts: {
      bucket?: string;
      prefix?: string;
      delimiter?: string;
      continuationToken?: string;
      maxKeys?: number;
    },
  ) => {
    const params = new URLSearchParams();
    if (opts.bucket) params.set('bucket', opts.bucket);
    if (opts.prefix !== undefined) params.set('prefix', opts.prefix);
    if (opts.delimiter !== undefined) params.set('delimiter', opts.delimiter);
    if (opts.continuationToken) params.set('continuationToken', opts.continuationToken);
    if (opts.maxKeys !== undefined) params.set('maxKeys', String(opts.maxKeys));
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<S3ListObjectsResult>(
      accessKey,
      `/api/v1/ops/s3/${encodeURIComponent(assetId)}/objects${qs}`,
    );
  },

  s3FetchObjectBlob: async (
    accessKey: string,
    assetId: string,
    bucket: string,
    key: string,
  ): Promise<{ blob: Blob; contentType: string; filename: string; etag: string | null }> => {
    const params = new URLSearchParams({ bucket, key });
    const resp = await fetch(
      `/api/v1/ops/s3/${encodeURIComponent(assetId)}/object?${params.toString()}`,
      {
        method: 'GET',
        headers: accessKey.trim() ? { Authorization: `Bearer ${accessKey.trim()}` } : {},
      },
    );
    if (!resp.ok) {
      const txt = await resp.text();
      let msg = txt || `HTTP ${resp.status}`;
      let code = 'HTTP_ERROR';
      try {
        const parsed = JSON.parse(txt) as { message?: string; error?: string; code?: string };
        msg = parsed.message || parsed.error || msg;
        code = parsed.code || code;
      } catch {
        // ignore
      }
      throw new OpsApiError(resp.status, code, msg);
    }
    const blob = await resp.blob();
    const contentType = resp.headers.get('content-type') || 'application/octet-stream';
    const etag = resp.headers.get('etag');
    const cd = resp.headers.get('content-disposition') || '';
    const match = /filename="([^"]+)"/.exec(cd);
    const filename = match?.[1] || key.split('/').pop() || 'object';
    return { blob, contentType, filename, etag };
  },

  s3DownloadObject: async (
    accessKey: string,
    assetId: string,
    bucket: string,
    key: string,
  ): Promise<string> => {
    const { blob, filename } = await opsApi.s3FetchObjectBlob(accessKey, assetId, bucket, key);
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    URL.revokeObjectURL(url);
    return filename;
  },

  s3UploadObject: (
    accessKey: string,
    assetId: string,
    bucket: string,
    key: string,
    file: File | Blob,
    contentType?: string,
    onProgress?: (pct: number) => void,
  ) =>
    new Promise<S3PutResult>((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      const params = new URLSearchParams({ bucket, key });
      xhr.open(
        'POST',
        `/api/v1/ops/s3/${encodeURIComponent(assetId)}/object?${params.toString()}`,
      );
      if (accessKey.trim()) {
        xhr.setRequestHeader('Authorization', `Bearer ${accessKey.trim()}`);
      }
      xhr.setRequestHeader(
        'Content-Type',
        contentType || (file instanceof File && file.type) || 'application/octet-stream',
      );
      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable && onProgress) {
          onProgress(Math.min(99, Math.round((ev.loaded / ev.total) * 100)));
        }
      };
      xhr.onload = () => {
        const text = xhr.responseText || '';
        let parsed: Record<string, unknown> | null = null;
        try {
          parsed = text ? (JSON.parse(text) as Record<string, unknown>) : null;
        } catch {
          parsed = null;
        }
        if (xhr.status >= 200 && xhr.status < 300) {
          onProgress?.(100);
          resolve(
            (parsed ?? { bucket, key, size: file.size }) as unknown as S3PutResult,
          );
        } else {
          const msg =
            (parsed && typeof parsed.message === 'string' && parsed.message) ||
            (parsed && typeof parsed.error === 'string' && parsed.error) ||
            text ||
            `HTTP ${xhr.status}`;
          const code = (parsed && typeof parsed.code === 'string' && parsed.code) || 'HTTP_ERROR';
          reject(new OpsApiError(xhr.status, code, msg));
        }
      };
      xhr.onerror = () => reject(new OpsApiError(0, 'NETWORK_ERROR', '对象上传网络中断'));
      xhr.send(file);
    }),

  s3DeleteObject: (accessKey: string, assetId: string, bucket: string, key: string) => {
    const params = new URLSearchParams({ bucket, key });
    return opsFetch<{ ok: boolean; bucket: string; key: string }>(
      accessKey,
      `/api/v1/ops/s3/${encodeURIComponent(assetId)}/object?${params.toString()}`,
      { method: 'DELETE' },
    );
  },

  s3PresignObject: (
    accessKey: string,
    assetId: string,
    input: { bucket: string; key: string; expiresSecs?: number },
  ) =>
    opsFetch<S3PresignResult>(
      accessKey,
      `/api/v1/ops/s3/${encodeURIComponent(assetId)}/presign`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  // Elasticsearch / OpenSearch
  esOverview: (accessKey: string, assetId: string) =>
    opsFetch<EsClusterOverview>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/overview`,
    ),

  esNodes: (accessKey: string, assetId: string) =>
    opsFetch<EsNodeSummary[]>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/nodes`,
    ),

  esListIndices: (accessKey: string, assetId: string) =>
    opsFetch<EsIndexSummary[]>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices`,
    ),

  esGetIndexDetail: (accessKey: string, assetId: string, index: string) =>
    opsFetch<EsIndexDetail>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices/${encodeURIComponent(index)}`,
    ),

  esCreateIndex: (
    accessKey: string,
    assetId: string,
    input: {
      index: string;
      settings?: Record<string, unknown>;
      mappings?: Record<string, unknown>;
      aliases?: Record<string, unknown>;
      body?: Record<string, unknown>;
    },
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  esDeleteIndex: (accessKey: string, assetId: string, index: string) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices/${encodeURIComponent(index)}`,
      { method: 'DELETE' },
    ),

  esIndexAction: (
    accessKey: string,
    assetId: string,
    index: string,
    action: 'open' | 'close' | 'refresh' | 'flush' | 'forcemerge',
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices/${encodeURIComponent(index)}/action`,
      { method: 'POST', body: JSON.stringify({ action }) },
    ),

  esUpdateSettings: (
    accessKey: string,
    assetId: string,
    index: string,
    body: Record<string, unknown>,
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices/${encodeURIComponent(index)}/settings`,
      { method: 'POST', body: JSON.stringify(body) },
    ),

  esUpdateMapping: (
    accessKey: string,
    assetId: string,
    index: string,
    body: Record<string, unknown>,
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/indices/${encodeURIComponent(index)}/mapping`,
      { method: 'POST', body: JSON.stringify(body) },
    ),

  esManageAliases: (
    accessKey: string,
    assetId: string,
    body: { actions: Record<string, unknown>[] },
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/aliases`,
      { method: 'POST', body: JSON.stringify(body) },
    ),

  esListShards: (accessKey: string, assetId: string, index?: string) => {
    const qs = index ? `?index=${encodeURIComponent(index)}` : '';
    return opsFetch<EsShardSummary[]>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/shards${qs}`,
    );
  },

  esSearch: (
    accessKey: string,
    assetId: string,
    input: {
      index?: string;
      body?: Record<string, unknown>;
      explain?: boolean;
      profile?: boolean;
    },
  ) =>
    opsFetch<EsSearchResult>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/search`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  esGetDoc: (accessKey: string, assetId: string, index: string, id: string) => {
    const params = new URLSearchParams({ index, id });
    return opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/doc?${params.toString()}`,
    );
  },

  esIndexDoc: (
    accessKey: string,
    assetId: string,
    input: {
      index: string;
      id?: string;
      source: Record<string, unknown>;
      refresh?: string;
    },
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/doc`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  esUpdateDoc: (
    accessKey: string,
    assetId: string,
    input: {
      index: string;
      id: string;
      body: Record<string, unknown>;
      refresh?: string;
    },
  ) =>
    opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/doc/update`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  esDeleteDoc: (
    accessKey: string,
    assetId: string,
    index: string,
    id: string,
    refresh?: string,
  ) => {
    const params = new URLSearchParams({ index, id });
    if (refresh) params.set('refresh', refresh);
    return opsFetch<Record<string, unknown>>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/doc?${params.toString()}`,
      { method: 'DELETE' },
    );
  },

  esAnalyze: (
    accessKey: string,
    assetId: string,
    input: { index?: string; analyzer?: string; field?: string; text: string },
  ) =>
    opsFetch<EsAnalyzeToken[]>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/analyze`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  esCat: (accessKey: string, assetId: string, endpoint: string, query?: string) => {
    const qs = query ? `?query=${encodeURIComponent(query)}` : '';
    return opsFetch<unknown>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/cat/${encodeURIComponent(endpoint)}${qs}`,
    );
  },

  esRawRequest: (
    accessKey: string,
    assetId: string,
    input: { method: string; path: string; body?: string; timeoutSecs?: number },
  ) =>
    opsFetch<EsRawResponse>(
      accessKey,
      `/api/v1/ops/es/${encodeURIComponent(assetId)}/request`,
      { method: 'POST', body: JSON.stringify(input) },
    ),

  // Policies & Audit
  listPolicies: (
    accessKey: string,
    query?: { asset?: string; group?: string; global?: boolean; type?: string },
  ) => {
    const params = new URLSearchParams();
    if (query?.asset) params.set('asset', query.asset);
    if (query?.group) params.set('group', query.group);
    if (query?.global) params.set('global', 'true');
    if (query?.type) params.set('type', query.type);
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<PolicyListResponse>(accessKey, `/api/v1/ops/policies${qs}`);
  },

  createPolicy: (accessKey: string, input: CreatePolicyInput) =>
    opsFetch<OpsPolicyRule>(accessKey, `/api/v1/ops/policies`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  deletePolicy: (accessKey: string, ruleId: string) =>
    opsFetch<{ ok: boolean; id: string }>(
      accessKey,
      `/api/v1/ops/policies/${encodeURIComponent(ruleId)}`,
      { method: 'DELETE' },
    ),

  listAudit: (
    accessKey: string,
    query?: { assetId?: string; event?: string; limit?: number },
  ) => {
    const params = new URLSearchParams();
    if (query?.assetId) params.set('asset_id', query.assetId);
    if (query?.event) params.set('event', query.event);
    if (query?.limit) params.set('limit', String(query.limit));
    const qs = params.toString() ? `?${params.toString()}` : '';
    return opsFetch<OpsAuditRecord[]>(accessKey, `/api/v1/audit${qs}`);
  },

  unifiedExec: (
    accessKey: string,
    input: {
      asset: string;
      type?: string;
      database?: string;
      command: string;
      timeoutSecs?: number;
      ai?: boolean;
      strict?: boolean;
      confirmed?: boolean;
      source?: string;
    },
  ) =>
    opsFetch<UnifiedExecResponse>(accessKey, `/api/v1/ops/exec`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  unifiedBatch: (
    accessKey: string,
    input: {
      items: UnifiedBatchItemInput[];
      ai?: boolean;
      strict?: boolean;
      confirmed?: boolean;
      source?: string;
    },
  ) =>
    opsFetch<UnifiedBatchResponse>(accessKey, `/api/v1/ops/batch`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  // Custom Asset Types (`ops_custom_types`)
  listCustomTypes: (accessKey: string) =>
    opsFetch<StoredCustomType[]>(accessKey, `/api/v1/ops/custom-types`),

  createCustomType: (accessKey: string, input: SaveCustomTypeInput) =>
    opsFetch<StoredCustomType>(accessKey, `/api/v1/ops/custom-types`, {
      method: 'POST',
      body: JSON.stringify(input),
    }),

  updateCustomType: (accessKey: string, slug: string, input: SaveCustomTypeInput) =>
    opsFetch<StoredCustomType>(
      accessKey,
      `/api/v1/ops/custom-types/${encodeURIComponent(slug)}`,
      {
        method: 'PUT',
        body: JSON.stringify(input),
      },
    ),

  deleteCustomType: (accessKey: string, slug: string) =>
    opsFetch<{ ok: boolean; slug: string }>(
      accessKey,
      `/api/v1/ops/custom-types/${encodeURIComponent(slug)}`,
      { method: 'DELETE' },
    ),

  // Cross-Device Live Approvals & 24h Session Grants
  listPendingApprovals,
  resolveOpsApproval,
  listOpsGrants,
  revokeOpsGrant,
  updateAssetOpsConfig,
};
