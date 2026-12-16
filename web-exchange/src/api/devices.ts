import { read, rust } from './rust/http'
// 登录设备（会话）管理（docs/specs/device-management.md、openapi 的 auth/sessions）：列出、撤销单个、撤销其余。
// 一次登录算一个「设备」；对外编号 session_id 不是令牌。撤销要重新验证身份：口令，启用了验证器的再加 6 位验证码。
// 撤销结果在账户服务不可用或尚未通知其它网关时是 9001（结果未知，重试幂等）——调用方不能当成功。
import { V1 } from '../apiPaths'
import { request } from './accountRequest'

export interface DeviceSession {
  /** 对外的会话编号（32 位小写十六进制）。 */
  id: string
  /** 由登录时的 User-Agent 粗分得出的显示用摘要，只用于显示。 */
  device: string
  /** 登录来源：IPv4（/32）或 IPv6 的 /64；不知道为空串。今天只有地址，没有地区。 */
  source: string
  /** 纪元纳秒，交给 LocalTime。 */
  loginAtNs: bigint | null
  expiresAtNs: bigint | null
  /** 发这个请求的就是这个会话（由服务端按令牌判定）。 */
  current: boolean
}

export const SESSION_ID_RE = /^[0-9a-f]{32}$/

const toNs = (v: unknown): bigint | null => {
  const ms = typeof v === 'string' ? Date.parse(v) : Number.NaN
  return Number.isNaN(ms) ? null : BigInt(ms) * 1_000_000n
}

export function deviceFromWire(v: unknown): DeviceSession {
  if (typeof v !== 'object' || v === null) throw new Error('会话不是对象')
  const o = v as Record<string, unknown>
  const id = o['session_id']
  if (typeof id !== 'string' || !SESSION_ID_RE.test(id)) throw new Error('会话缺 session_id')
  return {
    id,
    device: typeof o['device'] === 'string' ? o['device'] : '',
    source: typeof o['source'] === 'string' ? o['source'] : '',
    loginAtNs: toNs(o['login_at']),
    expiresAtNs: toNs(o['expires_at']),
    current: o['current'] === true,
  }
}

export async function listDeviceSessions(token: string): Promise<DeviceSession[]> {
  if (rust) {
    const data = await read<{ sessions: { device_id: string; summary: string }[] }>('auth/sessions', token)
    return data.sessions.map((v) => deviceFromWire({ ...v, session_id: v.device_id, device: v.summary }))
  }
  const r = await request('GET', `${V1}/auth/sessions`, { token })
  const items = typeof r === 'object' && r !== null ? (r as Record<string, unknown>)['sessions'] : undefined
  if (!Array.isArray(items)) throw new Error('响应缺少 sessions')
  return (items as unknown[]).map(deviceFromWire)
}

function proofBody(p: { password: string; totp?: string }): Record<string, string> {
  return p.totp === undefined || p.totp === '' ? { password: p.password } : { password: p.password, totp: p.totp }
}

/** 撤销一个会话。编号格式不对就不发请求（路径里不放未校验的字符串）。 */
export async function revokeDeviceSession(token: string, id: string, p: { password: string; totp?: string }): Promise<void> {
  if (!SESSION_ID_RE.test(id)) throw new Error('会话编号格式不对')
  if (rust) return read<void>('auth/sessions/revoke', token, { ...proofBody(p), device_id: id })
  await request('POST', `${V1}/auth/sessions/${id}/revoke`, { token, body: proofBody(p) })
}

/** 撤销除当前会话外的全部会话（当前会话保留，API Key 不动）。 */
export async function revokeOtherSessions(token: string, p: { password: string; totp?: string }): Promise<void> {
  if (rust) return read<void>('auth/sessions/revoke-others', token, proofBody(p))
  await request('POST', `${V1}/auth/sessions/revoke-others`, { token, body: proofBody(p) })
}
