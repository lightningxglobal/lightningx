// 账户与认证的模拟后端（只给开发用）：把 window.fetch 包一层，只截 /api/v1/auth/* 与 /api/v1/api-keys，
// 其余请求原样放行；所以 api/auth.ts、security.ts、apikeys.ts 的真实封装照常工作，关掉模拟就是真后端。
// 规则按 docs/web-authentication.md 与 docs/web-api/openapi.yaml 的描述写；状态只在内存里，刷新页面即重置。
// 约定：邮箱验证码、验证器验证码一律是 123456（页面上的「模拟数据」标记里写明）；重置码在「模拟邮箱」里取。
import { V1 } from '../apiPaths'
import { checkPrefix, MAX_ALLOWLIST } from './apikeys'
import { registerMockRoute, subscribeMockFetch, type MockReply } from './mockFetch'

export const MOCK_CODE = '123456'
const LOCK_AFTER = 5
const TOKEN_LIFETIME_S = 28_800 // 8 小时：真刷新计时器不会在模拟会话期间去打真后端

interface MockKey {
  keyId: string
  scope: string[]
  ipAllowlist: string[]
  revoked: boolean
  label: string | undefined
  createdAt: string
  fingerprint: string
  publicKey: string
}

interface MockDevice {
  /** 对外的会话编号（32 位小写十六进制），不是令牌。 */
  id: string
  username: string
  device: string
  source: string
  loginAt: string
  expiresAt: string
  revoked: boolean
}

interface MockUser {
  /** 用户自己冻结的（只有这种能自助解冻）；运营冻结的不是。 */
  selfFrozen: boolean
  accountId: string
  username: string
  password: string
  email: string
  emailVerified: boolean
  frozen: boolean
  totpEnabled: boolean
  pendingSeed: string | null
  recoveryCodes: string[]
  failures: number
  locked: boolean
  keys: MockKey[]
  /** 通知偏好（10.7.7）：只记可关闭的种类，没有就是开启 */
  notifyOff: Set<string>
  /** 下一次登录算新设备（10.7.7）：没开验证器时要邮箱验证码（模拟层固定为 MOCK_CODE） */
  newDevice: boolean
}

export interface MockMail {
  id: number
  to: string
  /** 给人看的种类：verify（邮箱验证码）、change（更换邮箱码）、reset（重置码）。 */
  kind: 'verify' | 'change' | 'reset' | 'unfreeze'
  code: string
}

interface State {
  users: Map<string, MockUser>
  /** 令牌 → 用户名。 */
  sessions: Map<string, string>
  /** 令牌 → 该令牌所属的交易账户编号（登录是主账户；带账户编号的刷新换出所选账户的令牌）。 */
  sessionAccounts: Map<string, string>
  /** 登录会话（设备）：每次登录一行；刷新沿用同一行。 */
  devices: MockDevice[]
  tokenDevice: Map<string, string>
  cookieDevice: string | null
  /** 发过解冻验证码的用户名。 */
  unfreezeCodes: Set<string>
  nextAccount: number
  /** 当前「cookie」里的会话用户（刷新用）。 */
  cookieUser: string | null
  tickets: Map<string, string>
  resetTokens: Map<string, string>
  registered: Map<string, string>
  /** API Key 创建的幂等重放：Idempotency-Key → 请求指纹与已创建的 Key。 */
  keyReplays: Map<string, { sig: string; key: MockKey }>
  mails: MockMail[]
  seq: number
}

let state: State = /* @__PURE__ */ fresh()
const listeners = new Set<() => void>()

function hex(bytes: number): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(bytes)), (b) => b.toString(16).padStart(2, '0')).join('')
}

function recoveryCode(): string {
  const alphabet = 'ABCDEFGHJKLMNPQRSTUVWXYZ23456789'
  return Array.from(crypto.getRandomValues(new Uint8Array(10)), (b) => alphabet.charAt(b % alphabet.length)).join('')
}

function user(username: string, o: Partial<MockUser>): MockUser {
  return {
    accountId: '2147483649', username, password: 'password1', email: `${username}@example.com`, emailVerified: true, frozen: false,
    totpEnabled: false, pendingSeed: null, recoveryCodes: [], failures: 0, locked: false, keys: [], notifyOff: new Set(), newDevice: false, selfFrozen: false, ...o,
  }
}

function fresh(): State {
  const demo = user('demo', {
    accountId: '2147483649',
    keys: [{ keyId: '0123456789abcdef01234567', scope: ['read', 'trade'], ipAllowlist: ['203.0.113.0/24'], revoked: false, label: 'bot', createdAt: '2026-11-05T08:00:00Z', fingerprint: 'ae216c2ef5247a3782c135efa279a3e4', publicKey: 'AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA=' }],
  })
  const demo2fa = user('demo2fa', { accountId: '2147483650', totpEnabled: true, recoveryCodes: Array.from({ length: 10 }, recoveryCode) })
  // 冻结的示范账户：frozen1 是自己冻结的（能自助解冻），opsfrozen 是运营冻结的（不能，回同一个 2010）
  const frozen1 = user('frozen1', { accountId: '2147483700', frozen: true, selfFrozen: true })
  const opsfrozen = user('opsfrozen', { accountId: '2147483701', frozen: true })
  const day = 24 * 3600 * 1000
  const row = (username: string, device: string, source: string, hoursAgo: number): MockDevice => ({
    id: hex(16), username, device, source, loginAt: new Date(Date.now() - hoursAgo * 3600_000).toISOString(), expiresAt: new Date(Date.now() + day).toISOString(), revoked: false,
  })
  return {
    users: new Map([[demo.username, demo], [demo2fa.username, demo2fa], [frozen1.username, frozen1], [opsfrozen.username, opsfrozen]]),
    devices: [row('demo', 'Safari · iOS · Phone', '2001:db8:1:2::/64', 3), row('demo', 'Firefox · Windows · Desktop', '198.51.100.20/32', 30), row('demo2fa', 'Safari · iOS · Phone', '2001:db8:1:2::/64', 5)],
    tokenDevice: new Map(), cookieDevice: null, unfreezeCodes: new Set(), nextAccount: 2147483651,
    sessions: new Map(), sessionAccounts: new Map(), cookieUser: null, tickets: new Map(), resetTokens: new Map(), registered: new Map(), keyReplays: new Map(), mails: [], seq: 0,
  }
}

const notify = () => { for (const l of listeners) l() }

/** 模拟邮箱：页面上的标记据此显示「刚收到的邮件」。 */
export function subscribeMock(fn: () => void): () => void {
  listeners.add(fn)
  const off = subscribeMockFetch(fn)
  return () => { listeners.delete(fn); off() }
}
export function mockMails(): readonly MockMail[] {
  return state.mails
}
export const MOCK_ACCOUNTS = ['demo', 'demo2fa'] as const

/** 测试用：某个模拟用户手里还剩的恢复码（真实世界里只有用户自己抄下的那一份）。 */
/** 让 username 的下一次登录算作新设备（10.7.7）：第一步回 2016、mfa_types 为 email，第二步认 MOCK_CODE。 */
export function mockNewDeviceForTest(username: string): void {
  const u = state.users.get(username)
  if (u !== undefined) u.newDevice = true
}

export function mockRecoveryCodesForTest(username: string): string[] {
  return [...(state.users.get(username)?.recoveryCodes ?? [])]
}

/** 测试用：回到初始状态。 */
export function resetAccountMock(): void {
  state = fresh()
  notify()
}

type Reply = MockReply
const ok = (body: unknown = {}, status = 200): Reply => ({ status, body })
const fail = (status: number, code: number, msg: string, retry = 'RETRY_NEVER', extra: Partial<{ afterMs: string; data: unknown }> = {}): Reply => ({
  status,
  body: { err_code: code, err_msg: msg, retry, retry_after_ms: extra.afterMs ?? '0', request_id: `mock-${hex(6)}`, data: extra.data ?? null },
})
const badRequest = (msg: string) => fail(422, 1001, msg)
const lost = () => fail(401, 2009, '未登录或会话已失效')
const badCredential = () => fail(401, 2010, '用户名、密码或验证码错误')
const locked = () => fail(429, 3014, '尝试次数过多，账户已暂时锁定，请稍后再试', 'RETRY_AFTER_WAIT', { afterMs: '900000' })

const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined)
const isCode = (v: string | undefined): v is string => v !== undefined && /^\d{6}$/.test(v)
const normRecovery = (v: string): string => v.replace('-', '').toUpperCase()
const isRecoveryShape = (v: string): boolean => /^[A-Za-z0-9]{5}-?[A-Za-z0-9]{5}$/.test(v)

function grant(username: string, setCookie: boolean, accountId?: string): Reply {
  const token = `mock-${hex(12)}`
  state.sessions.set(token, username)
  state.sessionAccounts.set(token, accountId ?? state.users.get(username)?.accountId ?? '0')
  // 登录是一个新的设备（会话）；刷新、切换账户沿用同一个
  if (setCookie) {
    const id = hex(16)
    state.devices.push({ id, username, device: 'Chrome · macOS · Desktop', source: '203.0.113.7/32', loginAt: new Date().toISOString(), expiresAt: new Date(Date.now() + 8 * 3600_000).toISOString(), revoked: false })
    state.cookieDevice = id
  }
  if (state.cookieDevice !== null) state.tokenDevice.set(token, state.cookieDevice)
  if (setCookie) state.cookieUser = username
  const now = Date.now()
  return ok({
    token,
    expires_at: new Date(now + TOKEN_LIFETIME_S * 1000).toISOString(),
    session_expires_at: new Date(now + TOKEN_LIFETIME_S * 1000).toISOString(),
    expires_in_s: TOKEN_LIFETIME_S,
  })
}

function revokeAll(u: MockUser): void {
  for (const d of state.devices) if (d.username === u.username) d.revoked = true
  for (const [t, name] of state.sessions) if (name === u.username) state.sessions.delete(t)
  if (state.cookieUser === u.username) state.cookieUser = null
  for (const k of u.keys) k.revoked = true
}

function mail(u: MockUser, kind: MockMail['kind'], code: string, to = u.email): void {
  state.mails = [{ id: ++state.seq, to, kind, code }, ...state.mails].slice(0, 6)
}

/** 失败计数：连续错 5 次锁定（与登录共用同一个计数）。返回 true = 这次错误已被计入。 */
function strike(u: MockUser): void {
  u.failures++
  if (u.failures >= LOCK_AFTER) u.locked = true
}

/** 校验密码：锁定期间连正确密码也不接受（429/3014）。 */
function checkPassword(u: MockUser, password: string | undefined): Reply | null {
  if (u.locked) return locked()
  if (password === undefined || password !== u.password) { strike(u); return u.locked ? locked() : badCredential() }
  return null
}

/** 校验验证器码：验证码或（allowRecovery 时）恢复码；成功用掉恢复码。 */
function checkTotp(u: MockUser, code: string | undefined, allowRecovery: boolean): Reply | null {
  if (u.locked) return locked()
  if (code === MOCK_CODE && isCode(code)) return null
  if (allowRecovery && code !== undefined && isRecoveryShape(code)) {
    const i = u.recoveryCodes.indexOf(normRecovery(code))
    if (i >= 0) { u.recoveryCodes.splice(i, 1); return null }
  }
  strike(u)
  return u.locked ? locked() : badCredential()
}

interface Req { method: string; path: string; query: URLSearchParams; headers: Headers; body: Record<string, unknown> }

/** 发请求的令牌所属的会话编号。 */
function bearerDevice(r: Req): string | undefined {
  const m = /^Bearer (.+)$/.exec(r.headers.get('Authorization') ?? '')
  return m?.[1] === undefined ? undefined : state.tokenDevice.get(m[1])
}

/** 撤销设备要重新验证身份：口令，启用了验证器的还要 6 位验证码（缺失按错误处理）；错误同改密。 */
function deviceProof(u: MockUser, body: Record<string, unknown>): Reply | null {
  const totp = str(body['totp'])
  if (totp !== undefined && !isCode(totp)) return badRequest('验证码须为 6 位数字')
  const bad = checkPassword(u, str(body['password']))
  if (bad !== null) return bad
  return u.totpEnabled ? checkTotp(u, totp, false) : null
}

function sessionUser(r: Req): MockUser | Reply {
  const m = /^Bearer (.+)$/.exec(r.headers.get('Authorization') ?? '')
  const name = m?.[1] === undefined ? undefined : state.sessions.get(m[1])
  const u = name === undefined ? undefined : state.users.get(name)
  // 这个令牌所属的会话被撤销了（在别的设备上踢出、登出）：2009
  const dev = m?.[1] === undefined ? undefined : state.devices.find((d) => d.id === state.tokenDevice.get(m[1] as string))
  return u === undefined || u.frozen || dev?.revoked === true ? lost() : u
}
const isReply = (v: MockUser | Reply): v is Reply => 'status' in v

const USERNAME = /^[A-Za-z0-9_]{3,32}$/
const EMAIL = /^[a-z0-9._%+-]{1,64}@[a-z0-9-]+(\.[a-z0-9-]+)*\.[a-z]{2,}$/i
const enc = new TextEncoder()
const passwordOk = (p: string | undefined): p is string => p !== undefined && enc.encode(p).length >= 8 && enc.encode(p).length <= 128

/** 每条写路由允许的请求体字段：多一个未知字段就是 422（与服务端合同一致，不悄悄忽略）。 */
/** 交易账户模拟层登记：判断「目标账户属于这个用户」。没登记时刷新不认 account_id。 */
let switchHook: ((username: string, accountId: string, mainAccountId: string) => boolean) | null = null
export function setMockSwitchHook(fn: ((username: string, accountId: string, mainAccountId: string) => boolean) | null): void {
  switchHook = fn
}

/** 交易账户模拟层用：按请求头里的令牌找到用户与令牌所属账户；令牌无效（或用户被冻结）返回 null。 */
export function mockSessionOf(headers: Headers): { username: string; accountId: string; mainAccountId: string } | null {
  const m = /^Bearer (.+)$/.exec(headers.get('Authorization') ?? '')
  const token = m?.[1]
  const name = token === undefined ? undefined : state.sessions.get(token)
  const u = name === undefined ? undefined : state.users.get(name)
  if (token === undefined || u === undefined || u.frozen) return null
  return { username: u.username, accountId: state.sessionAccounts.get(token) ?? u.accountId, mainAccountId: u.accountId }
}

const ALLOWED: Record<string, readonly string[]> = {
  'POST /auth/register': ['username', 'password', 'email', 'phone'],
  'POST /auth/login': ['username', 'password'],
  'POST /auth/login/mfa': ['ticket', 'code', 'email_code'],
  'POST /auth/email/verify/send': [],
  'POST /auth/email/verify/confirm': ['code'],
  'POST /auth/password/change': ['current_password', 'new_password', 'totp'],
  'POST /auth/logout-all': ['password', 'totp'],
  'POST /auth/freeze': ['password', 'totp'],
  'POST /auth/sessions/revoke-others': ['password', 'totp'],
  'POST /auth/unfreeze/request': ['username'],
  'POST /auth/unfreeze/confirm': ['username', 'password', 'email_code', 'code'],
  'POST /auth/totp/enroll': ['password'],
  'POST /auth/totp/confirm': ['password', 'email_code', 'code'],
  'POST /auth/totp/disable': ['password', 'code', 'email_code'],
  'POST /auth/recovery-codes/regenerate': ['password', 'code'],
  'POST /auth/email/otp/send': ['action'],
  'POST /auth/email/change': ['new_email', 'password', 'totp', 'email_code'],
  'POST /auth/password/reset/request': ['username'],
  'POST /auth/password/reset/confirm': ['token', 'new_password', 'code'],
  'POST /api-keys': ['public_key', 'scope', 'ip_allowlist', 'label', 'password', 'totp'],
  'DELETE /api-keys': ['totp'],
  'PUT /auth/notifications': ['prefs'],
}

const OPTIONAL_NOTICES = ['login_new_address', 'login_new_device']
const NOTICE_KINDS = [...OPTIONAL_NOTICES, 'password_changed', 'totp_enabled', 'totp_disabled', 'api_key_created', 'logout_all', 'email_changed', 'notification_prefs_changed']
const prefsOf = (u: MockUser) => ({ prefs: NOTICE_KINDS.map((kind) => ({ kind, enabled: !u.notifyOff.has(kind), can_disable: OPTIONAL_NOTICES.includes(kind) })) })

function handle(r: Req): Reply | null {
  const { method, path, body } = r
  const route = `${method} ${path}`
  const one = /^POST \/auth\/sessions\/([^/]+)\/revoke$/.exec(route)
  if (one !== null) {
    const u = sessionUser(r)
    if (isReply(u)) return u
    const id = one[1] ?? ''
    if (!/^[0-9a-f]{32}$/.test(id) || Object.keys(body).some((k) => k !== 'password' && k !== 'totp')) return badRequest('session_id 须为 32 位小写十六进制，或请求体含未知字段')
    const bad = deviceProof(u, body)
    if (bad !== null) return bad
    // 不属于本人与不存在是同一个结果；已撤销的再次请求照样 200（幂等）
    const target = state.devices.find((d) => d.id === id && d.username === u.username)
    if (target === undefined) return fail(404, 1017, '会话不存在')
    target.revoked = true
    return ok()
  }
  const allowed = ALLOWED[route]
  if (allowed !== undefined && Object.keys(body).some((k) => !allowed.includes(k))) return badRequest('请求体含未知字段')
  switch (route) {
    case 'POST /auth/register': {
      const key = r.headers.get('Idempotency-Key')
      const username = str(body['username']), password = str(body['password']), email = str(body['email'])
      if (key === null || key === '') return badRequest('需要 Idempotency-Key')
      if (username === undefined || !USERNAME.test(username) || !passwordOk(password)) return badRequest('用户名或密码不合规')
      if (email === undefined || email === '' || !EMAIL.test(email)) return badRequest('请填写邮箱')
      const name = username.toLowerCase()
      const sig = `${name}\n${password}\n${email}`
      const prior = state.registered.get(key)
      if (prior !== undefined) return prior === sig ? ok({ account_id: state.users.get(name)?.accountId ?? '0', username: name }) : fail(409, 6002, '幂等键被另一次请求用过')
      if (state.users.has(name)) return fail(409, 6002, '用户名已被占用')
      const u = user(name, { accountId: String(state.nextAccount++), password, email: email.toLowerCase(), emailVerified: false })
      state.users.set(name, u)
      state.registered.set(key, sig)
      return ok({ account_id: u.accountId, username: name })
    }
    case 'POST /auth/login': {
      const u = state.users.get((str(body['username']) ?? '').toLowerCase())
      const password = str(body['password'])
      if (u === undefined || u.frozen) return badCredential()
      const bad = checkPassword(u, password)
      if (bad !== null) return bad
      if (u.totpEnabled || u.newDevice) {
        const ticket = hex(32)
        // 开了验证器的新设备：验证器码与邮件码两个都要（用户 2026-11-20 裁定，选项 b）
        const factor = u.totpEnabled ? (u.newDevice ? 'totp_email' : 'totp') : 'email'
        state.tickets.set(ticket, `${factor}:${u.username}`)
        const types = factor === 'totp_email' ? 'totp,email' : factor
        return fail(401, 2016, '需要第二因子', 'RETRY_NEVER', { data: [{ name: 'ticket', value: ticket }, { name: 'mfa_types', value: types }] })
      }
      u.failures = 0
      return grant(u.username, true)
    }
    case 'POST /auth/login/mfa': {
      const ticket = str(body['ticket']), code = str(body['code']), emailCode = str(body['email_code'])
      if (ticket === undefined || !/^[0-9a-f]{64}$/.test(ticket) || code === undefined) return badRequest('ticket 或验证码格式不对')
      const [factor, name] = (state.tickets.get(ticket) ?? ':').split(':') as [string, string]
      const u = state.users.get(name)
      // 第二步的任何失败（ticket 不存在、验证码错、被锁定）都是同一个 401/2010；邮箱票据只认邮件里的码
      if (u === undefined || u.locked) return badCredential()
      if (factor === 'totp_email' ? emailCode !== MOCK_CODE || checkTotp(u, code, true) !== null
        : emailCode !== undefined || (factor === 'email' ? code !== MOCK_CODE : checkTotp(u, code, true) !== null)) return badCredential()
      state.tickets.delete(ticket)
      u.failures = 0
      u.newDevice = false
      return grant(u.username, true)
    }
    case 'POST /auth/refresh': {
      const u = state.cookieUser === null ? undefined : state.users.get(state.cookieUser)
      if (u === undefined || u.frozen) return lost()
      if (state.devices.find((d) => d.id === state.cookieDevice)?.revoked === true) { state.cookieUser = null; return lost() } // 会话已被撤销：刷新被拒
      const target = body['account_id']
      if (target === undefined) return grant(u.username, false, u.accountId)
      // 带账户编号的刷新（切换交易账户）：只有交易账户模拟层登记了判定函数才认这个字段；目标不属于本人与不存在是同一个错误
      if (typeof target !== 'string' || switchHook === null) return badRequest('请求体含未知字段')
      // 与网关相同：目标不可用时 data 带 account_id（网页只认它才回到主账户）
      return switchHook(u.username, target, u.accountId) ? grant(u.username, false, target) : fail(422, 1001, '所选交易账户不可用', 'RETRY_NEVER', { data: { account_id: target } })
    }
    case 'POST /auth/logout': {
      const m = /^Bearer (.+)$/.exec(r.headers.get('Authorization') ?? '')
      const name = m?.[1] === undefined ? state.cookieUser : state.sessions.get(m[1])
      if (name === null || name === undefined) return lost()
      const own = state.devices.find((d) => d.id === (m?.[1] === undefined ? state.cookieDevice : state.tokenDevice.get(m[1])))
      if (own !== undefined) own.revoked = true
      if (m?.[1] !== undefined) state.sessions.delete(m[1])
      if (state.cookieUser === name) state.cookieUser = null
      return ok()
    }
    case 'POST /auth/email/verify/send': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      mail(u, 'verify', MOCK_CODE)
      return ok()
    }
    case 'POST /auth/email/verify/confirm': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      if (str(body['code']) !== MOCK_CODE) return badRequest('验证码错误或已过期')
      u.emailVerified = true
      return ok()
    }
    case 'POST /auth/password/change': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['current_password']))
      if (bad !== null) return bad
      if (u.totpEnabled) { const t = checkTotp(u, str(body['totp']), false); if (t !== null) return t }
      const next = str(body['new_password'])
      if (!passwordOk(next) || next === u.password) return badRequest('新密码不合规或与当前密码相同')
      u.password = next
      u.failures = 0
      revokeAll(u)
      return ok()
    }
    case 'POST /auth/logout-all':
    case 'POST /auth/freeze': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (u.totpEnabled) { const t = checkTotp(u, str(body['totp']), false); if (t !== null) return t }
      u.failures = 0
      if (path === '/auth/freeze') { u.frozen = true; u.selfFrozen = true }
      revokeAll(u)
      return ok()
    }
    case 'GET /auth/sessions': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      if (r.query.size > 0) return badRequest('不认识的查询参数')
      const mine = bearerDevice(r)
      const rows = state.devices.filter((d) => d.username === u.username && !d.revoked && Date.parse(d.expiresAt) > Date.now()).sort((a, b) => Date.parse(b.loginAt) - Date.parse(a.loginAt) || state.devices.indexOf(b) - state.devices.indexOf(a))
      return ok({ sessions: rows.map((d) => ({ session_id: d.id, device: d.device, source: d.source, login_at: d.loginAt, expires_at: d.expiresAt, current: d.id === mine })) })
    }
    case 'POST /auth/sessions/revoke-others': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = deviceProof(u, body)
      if (bad !== null) return bad
      const mine = bearerDevice(r)
      for (const d of state.devices) if (d.username === u.username && d.id !== mine) d.revoked = true
      return ok()
    }
    case 'POST /auth/unfreeze/request': {
      const name = str(body['username'])
      if (name === undefined || !USERNAME.test(name)) return badRequest('用户名格式不对')
      // 不论用户是否存在、是否冻结、由谁冻结，应答都一样；只有自己冻结且邮箱已验证的才真的发码
      const u = state.users.get(name.toLowerCase())
      if (u !== undefined && u.frozen && u.selfFrozen && u.emailVerified) { state.unfreezeCodes.add(u.username); mail(u, 'unfreeze', MOCK_CODE) }
      return ok()
    }
    case 'POST /auth/unfreeze/confirm': {
      const name = str(body['username']), emailCode = str(body['email_code']), code = str(body['code'])
      if (name === undefined || !USERNAME.test(name) || !isCode(emailCode) || (code !== undefined && !isCode(code) && !isRecoveryShape(code))) return badRequest('用户名、邮箱验证码或两步验证码格式无效')
      const u = state.users.get(name.toLowerCase())
      // 用户不存在、没被冻结、被运营冻结、口令错、邮箱验证码缺失或错、TOTP 缺失或错：一律同一个 2010
      if (u === undefined || !u.frozen || !u.selfFrozen) return badCredential()
      if (checkPassword(u, str(body['password'])) !== null) return badCredential()
      if (!state.unfreezeCodes.has(u.username) || emailCode !== MOCK_CODE) { strike(u); return badCredential() }
      if (u.totpEnabled && checkTotp(u, code, true) !== null) return badCredential()
      u.frozen = false
      u.selfFrozen = false
      u.failures = 0
      state.unfreezeCodes.delete(u.username)
      return ok() // 不自动登录；冻结时结束的会话与撤销的 API Key 不恢复
    }
    case 'POST /auth/totp/enroll': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (!u.emailVerified) return badRequest('请先验证邮箱')
      const alphabet = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'
      u.pendingSeed = Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => alphabet.charAt(b % 32)).join('')
      return ok({ seed: u.pendingSeed, uri: `otpauth://totp/Exchange:${u.username}?secret=${u.pendingSeed}&issuer=Exchange` })
    }
    case 'POST /auth/totp/confirm': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (u.pendingSeed === null || str(body['email_code']) !== MOCK_CODE || str(body['code']) !== MOCK_CODE) {
        if (u.pendingSeed !== null && str(body['email_code']) === MOCK_CODE) strike(u)
        return u.pendingSeed === null ? badRequest('请先绑定') : badCredential()
      }
      u.totpEnabled = true
      u.pendingSeed = null
      u.recoveryCodes = Array.from({ length: 10 }, recoveryCode)
      return ok({ recovery_codes: [...u.recoveryCodes] })
    }
    case 'POST /auth/totp/disable': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (!u.totpEnabled) return badRequest('没有启用验证器')
      const code = str(body['code'])
      const recovery = code !== undefined && !isCode(code)
      if (recovery && str(body['email_code']) !== MOCK_CODE) return badRequest('丢了设备要加邮箱验证码')
      const t = checkTotp(u, code, true)
      if (t !== null) return t
      u.totpEnabled = false
      u.recoveryCodes = []
      return ok()
    }
    case 'GET /auth/notifications': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      return ok(prefsOf(u))
    }
    case 'PUT /auth/notifications': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const prefs = body['prefs']
      if (typeof prefs !== 'object' || prefs === null || Array.isArray(prefs)) return badRequest('请求不符合要求')
      const entries = Object.entries(prefs as Record<string, unknown>)
      if (entries.length === 0 || entries.some(([k, v]) => !OPTIONAL_NOTICES.includes(k) || typeof v !== 'boolean')) return badRequest('请求不符合要求')
      for (const [k, v] of entries) if (v === true) u.notifyOff.delete(k); else u.notifyOff.add(k)
      return ok(prefsOf(u))
    }
    case 'GET /auth/recovery-codes': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      return u.totpEnabled ? ok({ remaining: u.recoveryCodes.length }) : badRequest('没有启用验证器')
    }
    case 'POST /auth/recovery-codes/regenerate': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (!u.totpEnabled) return badRequest('没有启用验证器')
      const t = checkTotp(u, str(body['code']), false)
      if (t !== null) return t
      u.recoveryCodes = Array.from({ length: 10 }, recoveryCode)
      return ok({ recovery_codes: [...u.recoveryCodes] })
    }
    case 'POST /auth/email/otp/send': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      if (str(body['action']) !== 'email_change') return badRequest('action 不认识')
      mail(u, 'change', MOCK_CODE)
      return ok()
    }
    case 'POST /auth/email/change': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const next = str(body['new_email'])
      if (next === undefined || !EMAIL.test(next)) return badRequest('新邮箱格式不对')
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      if (u.totpEnabled) { const t = checkTotp(u, str(body['totp']), false); if (t !== null) return t }
      if (u.emailVerified && str(body['email_code']) !== MOCK_CODE) return badRequest('需要发到当前邮箱的验证码')
      u.email = next.toLowerCase()
      u.emailVerified = false
      revokeAll(u)
      return ok()
    }
    case 'POST /auth/password/reset/request': {
      const u = state.users.get((str(body['username']) ?? '').toLowerCase())
      if (str(body['username']) === undefined) return badRequest('缺用户名')
      // 不论用户是否存在、有没有已验证邮箱，应答都一样
      if (u !== undefined && u.emailVerified && !u.frozen) {
        const token = hex(16)
        state.resetTokens.set(token, u.username)
        mail(u, 'reset', token)
      }
      return ok()
    }
    case 'POST /auth/password/reset/confirm': {
      const token = str(body['token']), next = str(body['new_password'])
      if (token === undefined || !/^[0-9a-f]{32}$/.test(token)) return badRequest('重置码格式不对')
      if (!passwordOk(next)) return badRequest('新密码不合规')
      const u = state.users.get(state.resetTokens.get(token) ?? '')
      if (u === undefined || u.frozen || u.locked) return badCredential()
      if (u.totpEnabled && checkTotp(u, str(body['code']), true) !== null) return badCredential()
      state.resetTokens.delete(token)
      u.password = next
      u.failures = 0
      u.locked = false
      revokeAll(u)
      return ok()
    }
    case 'POST /api-keys': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const idem = r.headers.get('Idempotency-Key') ?? ''
      if (idem === '') return badRequest('需要 Idempotency-Key')
      const sig = JSON.stringify(body)
      const replay = state.keyReplays.get(idem)
      if (replay !== undefined) return replay.sig === sig ? ok(keyWire(u, replay.key), 201) : fail(409, 6002, '同一个幂等键用于了不同的请求', 'RETRY_AFTER_OWN_ACTION')
      const bad = checkPassword(u, str(body['password']))
      if (bad !== null) return bad
      const publicKey = str(body['public_key'])
      const scope = body['scope']
      if (publicKey === undefined || !/^[A-Za-z0-9+/]{43}=$/.test(publicKey)) return badRequest('公钥不是 44 个字符的 Base64')
      if (!Array.isArray(scope) || scope.length === 0 || !(scope as unknown[]).every((s) => s === 'read' || s === 'trade' || s === 'transfer')) return badRequest('权限范围不合法')
      if ((scope as string[]).includes('transfer') && u.totpEnabled) {
        const t = str(body['totp'])
        if (t === undefined) return badRequest('含划转范围时要带验证码')
        const bad2 = checkTotp(u, t, true)
        if (bad2 !== null) return bad2
      }
      const ips = body['ip_allowlist']
      if (ips !== undefined) {
        // 与服务端一致：必须是「地址/位数」、与掩码对齐、不重复、最多 20 条
        if (!Array.isArray(ips) || ips.length > MAX_ALLOWLIST || !(ips as unknown[]).every((x) => typeof x === 'string' && checkPrefix(x) === null) || new Set(ips as string[]).size !== ips.length) return badRequest('IP 白名单不合格')
      }
      if (u.keys.some((k) => k.publicKey === publicKey) || u.keys.filter((k) => !k.revoked).length >= 30) return fail(409, 6002, '公钥已注册过或数量已达上限', 'RETRY_AFTER_OWN_ACTION')
      const label = str(body['label'])
      const key: MockKey = {
        keyId: hex(12), scope: scope as string[], ipAllowlist: Array.isArray(body['ip_allowlist']) ? (body['ip_allowlist'] as string[]) : [],
        revoked: false, label, createdAt: new Date().toISOString(), fingerprint: hex(16), publicKey,
      }
      u.keys.push(key)
      state.keyReplays.set(idem, { sig, key })
      return ok(keyWire(u, key), 201)
    }
    case 'GET /api-keys': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      return ok({ keys: u.keys.map((k) => keyWire(u, k)) })
    }
    case 'DELETE /api-keys': {
      const u = sessionUser(r)
      if (isReply(u)) return u
      const key = u.keys.find((k) => k.keyId === r.query.get('key_id'))
      if (key === undefined) return badRequest('key_id 不认识')
      if (!key.revoked && key.scope.includes('transfer') && u.totpEnabled) {
        const t = checkTotp(u, str(body['totp']), true)
        if (t !== null) return t
      }
      key.revoked = true
      return ok()
    }
    default:
      return null
  }
}

function keyWire(u: MockUser, k: MockKey): Record<string, unknown> {
  return {
    key_id: k.keyId, account_id: u.accountId, scope: k.scope, ip_allowlist: k.ipAllowlist, revoked: k.revoked,
    ...(k.label === undefined || k.label === '' ? {} : { label: k.label }), created_at: k.createdAt, public_key_fingerprint: k.fingerprint,
  }
}

/** 只截认证与 API Key 管理这两组路径，别的请求放行。 */
function isMocked(path: string): boolean {
  return path.startsWith(`${V1}/auth/`) || path === `${V1}/api-keys`
}

/** 挂上账户模拟后端。重复调用先摘掉上一次的。delayMs：模拟网络耗时（测试传 0）。返回摘除函数。 */
export function installAccountMock(opts: { delayMs?: number } = {}): () => void {
  return registerMockRoute({
    name: 'account',
    match: isMocked,
    delayMs: opts.delayMs ?? 250,
    handle: (r) => handle({ method: r.method, path: r.path.slice(V1.length), query: r.query, headers: r.headers, body: r.body }),
  })
}
