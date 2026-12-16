// 登录注册与邮箱验证、忘记密码（账户包的领域文件）。接口形状与 api/accountMock.ts 的模拟层一致：
// 模拟层挂在 fetch 上，这里的函数不知道它在不在。
import { hasActiveSession } from './session'
import { read, rust } from './rust/http'
import { V1 } from '../apiPaths'
import { parseFixed } from '../shared/format/fixed'
import { request, WRITE_TIMEOUT_MS } from './accountRequest'
import { refreshNow, ApiError, granted, strField, type Granted } from './client'
import { errorEnvelope } from './fromWire'

export async function register(
  username: string,
  password: string,
  idempotencyKey: string = crypto.randomUUID(),
  contact?: { email?: string; phone?: string },
): Promise<{ accountId: bigint; username: string }> {
  // 邮箱必填（A4d）：总是发送，空串由服务端以 422「请填写邮箱」提示；手机号可选，只带非空值。
  const body: Record<string, string> = { username, password, email: contact?.email ?? '' }
  if (contact?.phone) body['phone'] = contact.phone
  const r = await request('POST', `${V1}/auth/register`, { body, idempotencyKey })
  return { accountId: parseFixed(strField(r, 'account_id')), username: strField(r, 'username') }
}

/**
 * 登录第一步的结果：直接签发令牌，或要走第二步（ticket 只放在组件状态里，不存储、不打印）。
 * factor：totp＝账户开了验证器；email＝没开验证器、这是一台没用过的设备，验证码已发到账户的邮箱（功能清单 10.7.7）；
 * totp_email＝开了验证器又是一台没用过的设备：验证器码与邮件里的码两个都要（用户 2026-11-20 裁定，选项 b）。
 */
export type LoginFactor = 'totp' | 'email' | 'totp_email'
export type LoginOutcome = ({ kind: 'granted' } & Granted) | { kind: 'mfa'; ticket: string; factor: LoginFactor }

/** 信封 data 里 name 为 mfa_types 的那一项（逗号连接）：totp 与 email 都有就两个码都要，只有 email 是邮箱验证码，否则按验证器。 */
function factorOf(json: unknown): LoginFactor {
  const data = typeof json === 'object' && json !== null ? (json as Record<string, unknown>)['data'] : undefined
  if (!Array.isArray(data)) return 'totp'
  for (const item of data as unknown[]) {
    if (typeof item === 'object' && item !== null) {
      const { name, value } = item as Record<string, unknown>
      if (name === 'mfa_types' && typeof value === 'string') {
        const types = value.split(',')
        if (types.includes('email')) return types.includes('totp') ? 'totp_email' : 'email'
      }
    }
  }
  return 'totp'
}

/** 信封 data 里 name 为 ticket 的那一项（401/2016 的应答）；形状不对返回 null。 */
function ticketOf(json: unknown): string | null {
  const data = typeof json === 'object' && json !== null ? (json as Record<string, unknown>)['data'] : undefined
  if (!Array.isArray(data)) return null
  for (const item of data as unknown[]) {
    if (typeof item === 'object' && item !== null) {
      const { name, value } = item as Record<string, unknown>
      if (name === 'ticket' && typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)) return value
    }
  }
  return null
}

/**
 * 刷新凭据由网关写在 HttpOnly cookie 里，应答体里没有。
 * 请求层的错误信封不带 data，而 2016 的 ticket 就在 data 里，所以登录第一步自己读应答（其余错误照常抛 ApiError）。
 */
export async function login(username: string, password: string): Promise<LoginOutcome> {
  let res: Response
  try {
    res = await fetch(`${V1}/auth/login`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, credentials: 'same-origin', signal: AbortSignal.timeout(WRITE_TIMEOUT_MS), body: JSON.stringify({ username, password }) })
  } catch (e) {
    throw new ApiError(0, null, `网络不可达：${e instanceof Error ? e.message : String(e)}`, 'network')
  }
  const text = await res.text()
  let json: unknown
  try {
    json = text === '' ? null : JSON.parse(text)
  } catch {
    json = undefined
  }
  if (res.ok) {
    if (json === undefined) throw new ApiError(res.status, null, '响应不是合法 JSON', 'bad-response')
    return { kind: 'granted', ...granted(json) }
  }
  let envelope = null
  try {
    envelope = errorEnvelope(json, 'error')
  } catch {
    // 不是信封形状（代理层的 502）：保留 null
  }
  if (envelope?.errCode === 2016) {
    const ticket = ticketOf(json)
    if (ticket !== null) return { kind: 'mfa', ticket, factor: factorOf(json) }
  }
  throw new ApiError(res.status, envelope, envelope ? `${envelope.errCode} ${envelope.errMsg}` : `HTTP ${res.status}`)
}

/**
 * 登录第二步：验证码（6 位）或恢复码；totp_email 时 code 是验证器码（或恢复码），emailCode 是邮件里的码。
 * 任何失败都是同一个 401/2010：调用方让用户从输入密码重来。
 */
export async function loginMfa(ticket: string, code: string, emailCode?: string): Promise<Granted> {
  const body = emailCode === undefined ? { ticket, code } : { ticket, code, email_code: emailCode }
  return granted(await request('POST', `${V1}/auth/login/mfa`, { body, noRefresh: true }))
}

/** 给注册邮箱发验证码（需要登录令牌）。 */
export async function sendEmailVerifyCode(token: string): Promise<void> {
  if (rust) return read<void>('auth/email/verify/send', token, {})
  await request('POST', `${V1}/auth/email/verify/send`, { token, body: {} })
}

export async function confirmEmailVerify(token: string, code: string): Promise<void> {
  if (rust) {
    await read('auth/email/verify/confirm', token, { code })
    if (hasActiveSession()) await refreshNow()
    return
  }
  await request('POST', `${V1}/auth/email/verify/confirm`, { token, body: { code } })
}

/** 忘记密码第一步：不论用户是否存在，应答都是同一个 200。 */
export async function requestPasswordReset(username: string): Promise<void> {
  if (rust) return read<void>('auth/password/reset/request', undefined, { username })
  await request('POST', `${V1}/auth/password/reset/request`, { body: { username }, noRefresh: true })
}

/** 忘记密码第二步。code 只在账户开了验证器时需要（验证码或恢复码），没有就不发这个字段。 */
export async function confirmPasswordReset(resetToken: string, newPassword: string, code?: string): Promise<void> {
  const body: Record<string, string> = { token: resetToken, new_password: newPassword }
  if (code !== undefined && code !== '') body['code'] = code
  if (rust) return read<void>('auth/password/reset/confirm', undefined, body)
  await request('POST', `${V1}/auth/password/reset/confirm`, { body, noRefresh: true })
}

/** 自助解冻第一步：申请邮箱验证码。不论用户是否存在、是否冻结、由谁冻结，应答都是同一个 200，页面也不据此判断任何事。 */
export async function requestUnfreeze(username: string): Promise<void> {
  if (rust) return read<void>('auth/unfreeze/request', undefined, { username })
  await request('POST', `${V1}/auth/unfreeze/request`, { body: { username }, noRefresh: true })
}

/**
 * 自助解冻第二步：口令、邮件里的验证码，开了验证器的再加 code（验证码或恢复码）。成功不会自动登录。
 * 各种失败（用户不存在、没被冻结、被运营冻结、口令或验证码错）一律是同一个 401/2010。
 */
export async function confirmUnfreeze(p: { username: string; password: string; emailCode: string; code?: string }): Promise<void> {
  const body: Record<string, string> = { username: p.username, password: p.password, email_code: p.emailCode }
  if (p.code !== undefined && p.code !== '') body['code'] = p.code
  if (rust) return read<void>('auth/unfreeze/confirm', undefined, body)
  await request('POST', `${V1}/auth/unfreeze/confirm`, { body, noRefresh: true })
}
