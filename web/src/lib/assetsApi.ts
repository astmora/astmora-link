export interface UpdateAssetPayload {
  name?: string;
  alias?: string;
  tags?: string[];
  target_host?: string | null;
  target_port?: number | null;
  connector_node_id?: string | null;
}

export interface UpdateAssetResponse {
  ok: boolean;
  asset: {
    id: string;
    name: string;
    alias: string;
    kind: string;
    is_primary_node: boolean;
    host_node_id?: string | null;
    target_host?: string | null;
    target_port?: number | null;
    tags: string[];
  };
}

export interface DeleteAssetResponse {
  ok: boolean;
  deleted_asset_id: string;
  deleted_node_id?: string | null;
  name: string;
}

export class AssetApiError extends Error {
  readonly status: number;

  constructor(message: string, status: number) {
    super(message);
    this.name = 'AssetApiError';
    this.status = status;
  }
}

function buildAuthHeaders(accessKey: string, jsonBody = false): Record<string, string> {
  const headers: Record<string, string> = {};
  if (jsonBody) headers['Content-Type'] = 'application/json';
  const trimmed = accessKey.trim();
  if (trimmed && trimmed !== '__lan_cookie__') {
    headers.Authorization = `Bearer ${trimmed}`;
  }
  return headers;
}

async function readJsonOrThrow<T>(resp: Response, fallbackMsg: string): Promise<T> {
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok || data?.ok === false) {
    throw new AssetApiError(data?.error || fallbackMsg, resp.status);
  }
  return data as T;
}

export const assetsApi = {
  async update(
    accessKey: string,
    assetId: string,
    payload: UpdateAssetPayload,
  ): Promise<UpdateAssetResponse> {
    const resp = await fetch(`/api/v1/assets/${encodeURIComponent(assetId)}`, {
      method: 'PATCH',
      headers: buildAuthHeaders(accessKey, true),
      body: JSON.stringify(payload),
    });
    return readJsonOrThrow<UpdateAssetResponse>(resp, '更新资产信息失败');
  },

  async remove(
    accessKey: string,
    assetId: string,
    opts?: { force?: boolean },
  ): Promise<DeleteAssetResponse> {
    const qs = opts?.force ? '?force=true' : '';
    const resp = await fetch(`/api/v1/assets/${encodeURIComponent(assetId)}${qs}`, {
      method: 'DELETE',
      headers: buildAuthHeaders(accessKey),
    });
    return readJsonOrThrow<DeleteAssetResponse>(resp, '删除资产失败');
  },
};
