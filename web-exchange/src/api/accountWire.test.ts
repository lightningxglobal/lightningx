// @vitest-environment jsdom
// 账户包写调用的请求形状：不经模拟层，用 fetch 替身钉住每个接口的路径、方法、字段名与头（字段名错了模拟层看不出来）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { apiKeyFromWire, checkPrefix, createApiKey, listApiKeys, normalizeAllowlist, revokeApiKey } from './apikeys'
import { confirmEmailVerify, confirmPasswordReset, confirmUnfreeze, login, loginMfa, requestPasswordReset, requestUnfreeze, sendEmailVerifyCode } from './auth'
import { listDeviceSessions, revokeDeviceSession, revokeOtherSessions } from './devices'
import { ApiError } from './client'
import { changeEmail, changePassword, freezeAccount, getNotificationPrefs, logoutAll, setNotificationPrefs, recoveryCodesRemaining, regenerateRecoveryCodes, sendEmailChangeCode, totpConfirm, totpDisable, totpEnroll } from './security'

interface Call { url: string; method: string; headers: Record<string, string>; body: unknown }
let calls: Call[]
let reply: unknown

beforeEach(() => {
  calls = []
  reply = {}
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    calls.push({ url, method: init?.method ?? 'GET', headers: (init?.headers ?? {}) as Record<string, string>, body: typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined })
    return new Response(JSON.stringify(reply), { status: 200 })
  }))
})
afterEach(() => vi.unstubAllGlobals())

const last = (): Call => calls.at(-1) as Call
const T = 'tok'

describe('auth wrappers send the documented fields', () => {
  it('login second step, email verification, password reset', async () => {
    reply = { token: 'a', expires_at: 'x', expires_in_s: 180 }
    await loginMfa('f'.repeat(64), '123456')
    expect(last()).toMatchObject({ url: '/api/v1/auth/login/mfa', method: 'POST' })
    expect(last().body).toEqual({ ticket: 'f'.repeat(64), code: '123456' }) // no email_code unless asked for
    await loginMfa('f'.repeat(64), '123456', '654321')
    expect(last().body).toEqual({ ticket: 'f'.repeat(64), code: '123456', email_code: '654321' })
    await sendEmailVerifyCode(T)
    expect(last()).toMatchObject({ url: '/api/v1/auth/email/verify/send', body: {} })
    expect(last().headers['Authorization']).toBe('Bearer tok')
    await confirmEmailVerify(T, '123456')
    expect(last()).toMatchObject({ url: '/api/v1/auth/email/verify/confirm', body: { code: '123456' } })
    await requestPasswordReset('alice')
    expect(last()).toMatchObject({ url: '/api/v1/auth/password/reset/request', body: { username: 'alice' } })
    await confirmPasswordReset('0'.repeat(32), 'newpass12')
    expect(last().body).toEqual({ token: '0'.repeat(32), new_password: 'newpass12' }) // no code field when empty
    await confirmPasswordReset('0'.repeat(32), 'newpass12', '123456')
    expect(last().body).toEqual({ token: '0'.repeat(32), new_password: 'newpass12', code: '123456' })
  })
})

describe('the two-step login names the factor (10.7.7)', () => {
  const challenge = (types: string) => new Response(JSON.stringify({ err_code: 2016, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r',
    data: [{ name: 'ticket', value: 'a'.repeat(64) }, { name: 'mfa_types', value: types }] }), { status: 401 })
  it('mfa_types email is the mailed code of a new device; totp,email is both (option b); totp (or anything else) is the authenticator', async () => {
    for (const [types, factor] of [['email', 'email'], ['totp', 'totp'], ['totp,email', 'totp_email'], ['email,totp', 'totp_email'], ['', 'totp']] as const) {
      vi.stubGlobal('fetch', vi.fn(async () => challenge(types)))
      expect(await login('alice', 'password1')).toEqual({ kind: 'mfa', ticket: 'a'.repeat(64), factor })
    }
  })
})

describe('notification preferences (10.7.7)', () => {
  it('reads and switches with the documented fields, and refuses a malformed answer', async () => {
    reply = { prefs: [{ kind: 'login_new_address', enabled: false, can_disable: true }, { kind: 'password_changed', enabled: true, can_disable: false }] }
    expect(await getNotificationPrefs(T)).toEqual([{ kind: 'login_new_address', enabled: false, canDisable: true }, { kind: 'password_changed', enabled: true, canDisable: false }])
    expect(last()).toMatchObject({ url: '/api/v1/auth/notifications', method: 'GET' })
    expect(last().headers['Authorization']).toBe('Bearer tok')
    await setNotificationPrefs(T, { login_new_address: false })
    expect(last()).toMatchObject({ url: '/api/v1/auth/notifications', method: 'PUT', body: { prefs: { login_new_address: false } } })
    reply = { prefs: [{ kind: 'x', enabled: 'yes', can_disable: true }] }
    await expect(getNotificationPrefs(T)).rejects.toThrow()
  })
})

describe('security wrappers send the documented fields', () => {
  it('change password, log out everywhere, freeze: totp only when given', async () => {
    await changePassword(T, { currentPassword: 'old-pass1', newPassword: 'new-pass1' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/password/change', method: 'POST', body: { current_password: 'old-pass1', new_password: 'new-pass1' } })
    await changePassword(T, { currentPassword: 'old-pass1', newPassword: 'new-pass1', totp: '123456' })
    expect(last().body).toEqual({ current_password: 'old-pass1', new_password: 'new-pass1', totp: '123456' })
    await logoutAll(T, { password: 'pw-12345', totp: '123456' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/logout-all', body: { password: 'pw-12345', totp: '123456' } })
    await freezeAccount(T, { password: 'pw-12345' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/freeze', body: { password: 'pw-12345' } })
  })

  it('totp enroll, confirm, disable and recovery codes', async () => {
    reply = { seed: 'S', uri: 'otpauth://x' }
    expect(await totpEnroll(T, 'pw-12345')).toEqual({ seed: 'S', uri: 'otpauth://x' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/totp/enroll', body: { password: 'pw-12345' } })
    reply = { recovery_codes: ['A', 'B'] }
    expect(await totpConfirm(T, { password: 'pw-12345', emailCode: '111111', code: '222222' })).toEqual(['A', 'B'])
    expect(last()).toMatchObject({ url: '/api/v1/auth/totp/confirm', body: { password: 'pw-12345', email_code: '111111', code: '222222' } })
    reply = {}
    await totpDisable(T, { password: 'pw-12345', code: 'ABCDE12345', emailCode: '111111' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/totp/disable', body: { password: 'pw-12345', code: 'ABCDE12345', email_code: '111111' } })
    await totpDisable(T, { password: 'pw-12345', code: '222222' })
    expect(last().body).toEqual({ password: 'pw-12345', code: '222222' })
    reply = { remaining: 9 }
    expect(await recoveryCodesRemaining(T)).toBe(9)
    expect(last()).toMatchObject({ url: '/api/v1/auth/recovery-codes', method: 'GET' })
    reply = { recovery_codes: ['C'] }
    await regenerateRecoveryCodes(T, { password: 'pw-12345', code: '222222' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/recovery-codes/regenerate', body: { password: 'pw-12345', code: '222222' } })
  })

  it('email change: the code request names the action; the change carries new_email, email_code, totp', async () => {
    await sendEmailChangeCode(T)
    expect(last()).toMatchObject({ url: '/api/v1/auth/email/otp/send', body: { action: 'email_change' } })
    await changeEmail(T, { newEmail: 'n@example.com', password: 'pw-12345', totp: '123456', emailCode: '111111' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/email/change', body: { new_email: 'n@example.com', password: 'pw-12345', totp: '123456', email_code: '111111' } })
    await changeEmail(T, { newEmail: 'n@example.com', password: 'pw-12345' })
    expect(last().body).toEqual({ new_email: 'n@example.com', password: 'pw-12345' })
  })
})

describe('API key wrappers', () => {
  const key = { key_id: 'a'.repeat(24), scope: ['read'], revoked: false }

  it('create sends public_key, scope, ip_allowlist, label, password, totp and the idempotency key; never a private key', async () => {
    reply = key
    await createApiKey(T, { publicKey: 'A'.repeat(43) + '=', scope: ['read', 'transfer'], ipAllowlist: ['203.0.113.0/24'], label: 'bot', password: 'pw-12345', totp: '123456' }, 'idem-1')
    expect(last()).toMatchObject({ url: '/api/v1/api-keys', method: 'POST', body: { public_key: 'A'.repeat(43) + '=', scope: ['read', 'transfer'], ip_allowlist: ['203.0.113.0/24'], label: 'bot', password: 'pw-12345', totp: '123456' } })
    expect(last().headers['Idempotency-Key']).toBe('idem-1')
    expect(JSON.stringify(last().body)).not.toMatch(/PRIVATE|private/)
    await createApiKey(T, { publicKey: 'A'.repeat(43) + '=', scope: ['read'], ipAllowlist: [], label: '', password: 'pw-12345' }, 'idem-2')
    expect(Object.keys(last().body as object).sort()).toEqual(['password', 'public_key', 'scope'])
  })

  it('create succeeds even if the response lacks every optional field, or is not the expected shape', async () => {
    reply = { key_id: 'a'.repeat(24), scope: ['read'] } // no created_at, fingerprint, revoked, label
    const a = await createApiKey(T, { publicKey: 'A'.repeat(43) + '=', scope: ['read'], ipAllowlist: [], label: '', password: 'pw-12345' }, 'i1')
    expect(a).toMatchObject({ keyId: 'a'.repeat(24), createdAtNs: null, fingerprint: null, revoked: false })
    reply = { surprise: true }
    const b = await createApiKey(T, { publicKey: 'A'.repeat(43) + '=', scope: ['trade'], ipAllowlist: [], label: 'x', password: 'pw-12345' }, 'i2')
    expect(b).toMatchObject({ keyId: '', scope: ['trade'], label: 'x' })
  })

  it('list tolerates keys without created_at and public_key_fingerprint', async () => {
    reply = { keys: [key, { ...key, created_at: '2026-11-05T08:00:00Z', public_key_fingerprint: 'f' }] }
    const keys = await listApiKeys(T)
    expect(keys[0]).toMatchObject({ createdAtNs: null, fingerprint: null })
    expect(keys[1]?.createdAtNs).toBe(1793865600000n * 1_000_000n)
    expect(() => apiKeyFromWire({ scope: ['read'] })).toThrow()
  })

  it('revoke puts the key id in the query and totp (only when given) in the body', async () => {
    await revokeApiKey(T, 'b'.repeat(24))
    expect(last()).toMatchObject({ url: `/api/v1/api-keys?key_id=${'b'.repeat(24)}`, method: 'DELETE', body: undefined })
    await revokeApiKey(T, 'b'.repeat(24), '123456')
    expect(last().body).toEqual({ totp: '123456' })
  })
})

describe('IP allowlist, like the server (netip.ParsePrefix, IPv4, aligned, unique, at most 20)', () => {
  it('a single address becomes /32; ranges must match their mask; duplicates and too many are refused', () => {
    expect(normalizeAllowlist('203.0.113.7, 10.0.0.0/8')).toEqual({ ok: true, list: ['203.0.113.7/32', '10.0.0.0/8'] })
    expect(normalizeAllowlist('')).toEqual({ ok: true, list: [] })
    expect(normalizeAllowlist('10.0.0.1/24')).toEqual({ ok: false, error: 'aligned' })
    expect(normalizeAllowlist('10.0.0.0/24 10.0.0.0/24')).toEqual({ ok: false, error: 'duplicate' })
    expect(normalizeAllowlist('10.0.0.1 10.0.0.1/32')).toEqual({ ok: false, error: 'duplicate' })
    expect(normalizeAllowlist('999.0.0.1')).toEqual({ ok: false, error: 'format' })
    expect(normalizeAllowlist('2001:db8::1')).toEqual({ ok: false, error: 'format' })
    expect(normalizeAllowlist('10.0.0.0/33')).toEqual({ ok: false, error: 'format' })
    const many = Array.from({ length: 21 }, (_, i) => `10.0.${i}.0/24`).join(',')
    expect(normalizeAllowlist(many)).toEqual({ ok: false, error: 'tooMany' })
    expect(normalizeAllowlist(many.split(',').slice(0, 20).join(','))).toMatchObject({ ok: true })
    expect(checkPrefix('0.0.0.0/0')).toBeNull()
    expect(checkPrefix('10.0.0.7')).toBe('format') // the wire form needs the prefix length
  })
})

describe('write calls: timeout and unreadable recovery codes', () => {
  it('every write carries an abort signal, and an abort is a network error (the UI lock is released)', async () => {
    const fetchSpy = vi.fn(async (_url: string, init?: RequestInit) => {
      if (init?.signal?.aborted === true) throw new DOMException('aborted', 'AbortError')
      return new Response('{}', { status: 200 })
    })
    vi.stubGlobal('fetch', fetchSpy)
    vi.spyOn(AbortSignal, 'timeout').mockReturnValue(AbortSignal.abort())
    await expect(changePassword(T, { currentPassword: 'a-pass-1', newPassword: 'b-pass-2' })).rejects.toMatchObject({ kind: 'network' })
    await expect(changePassword(T, { currentPassword: 'a-pass-1', newPassword: 'b-pass-2' })).rejects.toBeInstanceOf(ApiError)
    vi.restoreAllMocks()
    await changePassword(T, { currentPassword: 'a-pass-1', newPassword: 'b-pass-2' })
    expect(fetchSpy.mock.calls.at(-1)?.[1]?.signal).toBeInstanceOf(AbortSignal)
  })

  it('a successful confirm or regenerate whose response has no codes returns null instead of throwing', async () => {
    reply = { surprise: 1 }
    expect(await totpConfirm(T, { password: 'pw-12345', emailCode: '111111', code: '222222' })).toBeNull()
    expect(await regenerateRecoveryCodes(T, { password: 'pw-12345', code: '222222' })).toBeNull()
    reply = { recovery_codes: ['A'] }
    expect(await regenerateRecoveryCodes(T, { password: 'pw-12345', code: '222222' })).toEqual(['A'])
  })
})

describe('device sessions and unfreeze: wire shapes', () => {
  const sid = 'a'.repeat(32)
  it('list decodes the sessions (no token in them); revoke puts the id in the path and totp only when given; a bad id never reaches the wire', async () => {
    reply = { sessions: [{ session_id: sid, device: 'Chrome · macOS · Desktop', source: '203.0.113.7/32', login_at: '2026-11-18T09:12:03Z', expires_at: '2026-11-18T17:12:03Z', current: true }, { session_id: 'b'.repeat(32), device: '', source: '', login_at: 'x', expires_at: 'y', current: false }] }
    const list = await listDeviceSessions(T)
    expect(last()).toMatchObject({ url: '/api/v1/auth/sessions', method: 'GET' })
    expect(list[0]).toMatchObject({ id: sid, current: true, device: 'Chrome · macOS · Desktop' })
    expect(list[1]).toMatchObject({ loginAtNs: null, expiresAtNs: null, current: false })
    reply = {}
    await revokeDeviceSession(T, sid, { password: 'pw-12345' })
    expect(last()).toMatchObject({ url: `/api/v1/auth/sessions/${sid}/revoke`, method: 'POST', body: { password: 'pw-12345' } })
    await revokeDeviceSession(T, sid, { password: 'pw-12345', totp: '123456' })
    expect(last().body).toEqual({ password: 'pw-12345', totp: '123456' })
    const before = calls.length
    await expect(revokeDeviceSession(T, '../logout', { password: 'x' })).rejects.toThrow()
    expect(calls).toHaveLength(before)
    await revokeOtherSessions(T, { password: 'pw-12345' })
    expect(last()).toMatchObject({ url: '/api/v1/auth/sessions/revoke-others', method: 'POST', body: { password: 'pw-12345' } })
  })

  it('unfreeze: request carries the user name only; confirm carries password, email_code and code only when given', async () => {
    await requestUnfreeze('alice')
    expect(last()).toMatchObject({ url: '/api/v1/auth/unfreeze/request', method: 'POST', body: { username: 'alice' } })
    await confirmUnfreeze({ username: 'alice', password: 'pw-12345', emailCode: '123456' })
    expect(last().body).toEqual({ username: 'alice', password: 'pw-12345', email_code: '123456' })
    await confirmUnfreeze({ username: 'alice', password: 'pw-12345', emailCode: '123456', code: '654321' })
    expect(last().body).toEqual({ username: 'alice', password: 'pw-12345', email_code: '123456', code: '654321' })
  })
})
