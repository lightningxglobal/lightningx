// API Key 管理（账户包的领域文件）。创建上传的是 Ed25519 公钥（32 字节的标准 Base64，44 个字符），私钥不经过服务端。
import { V1 } from '../apiPaths'
import { request as legacyRequest } from './accountRequest'
import { rust, read } from './rust/http'

function request(method: string, path: string, opts: {token:string, body?:object, idempotencyKey?:string}) {
  if (!rust) return legacyRequest(method,path,opts)
  return read(path.slice(V1.length+1), opts.token, method === 'GET' ? undefined : opts.body ?? {}, undefined, method, opts.idempotencyKey)
}

export const API_KEY_SCOPES = ['read', 'trade', 'transfer'] as const
export type ApiKeyScope = (typeof API_KEY_SCOPES)[number]

export interface ApiKey {
  keyId: string
  scope: ApiKeyScope[]
  ipAllowlist: string[]
  revoked: boolean
  label: string | null
  /** 纪元纳秒，交给 LocalTime；服务端没给（条件出现）就是 null，界面显示「—」。 */
  createdAtNs: bigint | null
  /** 同上：条件出现，没有就是 null。 */
  fingerprint: string | null
}

function isScope(v: unknown): v is ApiKeyScope {
  return typeof v === 'string' && (API_KEY_SCOPES as readonly string[]).includes(v)
}

export function apiKeyFromWire(v: unknown): ApiKey {
  if (typeof v !== 'object' || v === null) throw new Error('API Key 不是对象')
  const o = v as Record<string, unknown>
  const keyId = o['key_id']
  const created = o['created_at']
  const fingerprint = o['public_key_fingerprint']
  const scope = o['scope']
  const ips = o['ip_allowlist'] ?? []
  const ms = typeof created === 'string' ? Date.parse(created) : Number.NaN
  if (typeof keyId !== 'string') throw new Error('API Key 缺 key_id')
  if (!Array.isArray(scope) || !(scope as unknown[]).every(isScope)) throw new Error('API Key 的权限范围不认识')
  if (!Array.isArray(ips) || !(ips as unknown[]).every((x) => typeof x === 'string')) throw new Error('API Key 的来源清单不合格')
  return {
    keyId,
    scope: scope as ApiKeyScope[],
    ipAllowlist: ips as string[],
    revoked: o['revoked'] === true,
    label: typeof o['label'] === 'string' ? o['label'] : null,
    createdAtNs: Number.isNaN(ms) ? null : BigInt(ms) * 1_000_000n,
    fingerprint: typeof fingerprint === 'string' ? fingerprint : null,
  }
}

export interface CreateApiKeyInput {
  publicKey: string
  scope: readonly ApiKeyScope[]
  ipAllowlist: readonly string[]
  label: string
  password: string
  /** 账户开了验证器且范围含划转时要带（验证码或恢复码）。 */
  totp?: string
}

/** 幂等键由调用方给：同一次提交的重试复用同一个键。 */
export async function createApiKey(token: string, p: CreateApiKeyInput, idempotencyKey: string): Promise<ApiKey> {
  const body: Record<string, unknown> = { public_key: p.publicKey, scope: p.scope, password: p.password }
  if (p.ipAllowlist.length > 0) body['ip_allowlist'] = p.ipAllowlist
  if (p.label !== '') body['label'] = p.label
  if (p.totp !== undefined && p.totp !== '') body['totp'] = p.totp
  const r = await request('POST', `${V1}/api-keys`, { token, body, idempotencyKey })
  // 创建已经成功：应答里缺什么都不能再抛错，否则调用方丢掉刚生成的私钥（它只在浏览器里、没有第二份）
  try {
    return apiKeyFromWire(r)
  } catch {
    return { keyId: '', scope: [...p.scope], ipAllowlist: [...p.ipAllowlist], revoked: false, label: p.label === '' ? null : p.label, createdAtNs: null, fingerprint: null }
  }
}

export async function listApiKeys(token: string): Promise<ApiKey[]> {
  const r = await request('GET', `${V1}/api-keys`, { token })
  const keys = typeof r === 'object' && r !== null ? (r as Record<string, unknown>)['keys'] : undefined
  if (!Array.isArray(keys)) throw new Error('响应缺少 keys')
  return (keys as unknown[]).map(apiKeyFromWire)
}

/** 撤销（幂等）。被撤销的 Key 含划转范围且账户开了验证器时要带 totp。 */
export async function revokeApiKey(token: string, keyId: string, totp?: string): Promise<void> {
  const path = `${V1}/api-keys?key_id=${encodeURIComponent(keyId)}`
  await request('DELETE', path, totp === undefined || totp === '' ? { token } : { token, body: { totp } })
}

// ---- IP 白名单：与服务端一致（internal/accountd/apikey.go：netip.ParsePrefix、只收 IPv4、必须与掩码对齐、不重复、最多 20 条）----
export const MAX_ALLOWLIST = 20
export type AllowlistError = 'format' | 'aligned' | 'duplicate' | 'tooMany'

const OCTET = '(25[0-5]|2[0-4]\\d|1\\d\\d|[1-9]?\\d)'
const PREFIX_RE = new RegExp(`^${OCTET}\\.${OCTET}\\.${OCTET}\\.${OCTET}/(3[0-2]|[12]?\\d)$`)

/** 一条「地址/位数」：格式不对 'format'，主机位不为零（如 10.0.0.1/24）'aligned'，合格 null。 */
export function checkPrefix(value: string): AllowlistError | null {
  const m = PREFIX_RE.exec(value)
  if (m === null) return 'format'
  const [a = '', b = '', c = '', d = '', bits = ''] = m.slice(1)
  const addr = ((BigInt(a) * 256n + BigInt(b)) * 256n + BigInt(c)) * 256n + BigInt(d)
  const host = (1n << (32n - BigInt(bits))) - 1n
  return (addr & host) === 0n ? null : 'aligned'
}

/** 页面输入（逗号或空白分隔）→ 发给服务端的清单：单个地址补成 /32，其余检查对齐、去重、条数。 */
export function normalizeAllowlist(raw: string): { ok: true; list: string[] } | { ok: false; error: AllowlistError } {
  const items = raw.split(/[\s,]+/).filter((x) => x !== '').map((x) => (x.includes('/') ? x : `${x}/32`))
  const seen = new Set<string>()
  for (const item of items) {
    const bad = checkPrefix(item)
    if (bad !== null) return { ok: false, error: bad }
    if (seen.has(item)) return { ok: false, error: 'duplicate' }
    seen.add(item)
  }
  if (items.length > MAX_ALLOWLIST) return { ok: false, error: 'tooMany' }
  return { ok: true, list: items }
}
