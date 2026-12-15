// @vitest-environment jsdom
// 模拟后端本身的规格：真实封装（api/auth、security、apikeys）打在它上面，规则按 docs/web-authentication.md。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAccountMock, MOCK_CODE, mockMails, mockRecoveryCodesForTest, resetAccountMock } from './accountMock'
import { createApiKey, listApiKeys, revokeApiKey } from './apikeys'
import { confirmEmailVerify, confirmPasswordReset, confirmUnfreeze, login, loginMfa, register, requestPasswordReset, requestUnfreeze, sendEmailVerifyCode } from './auth'
import { ApiError } from './client'
import { listDeviceSessions, revokeDeviceSession, revokeOtherSessions } from './devices'
import { changePassword, freezeAccount, recoveryCodesRemaining, totpConfirm, totpDisable, totpEnroll } from './security'

const PK = 'AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHyA='
let remove: () => void

const codeOf = (e: unknown): number | undefined => (e instanceof ApiError ? e.envelope?.errCode : undefined)
const failsWith = async (p: Promise<unknown>): Promise<number | undefined> => {
  try {
    await p
  } catch (e) {
    return codeOf(e)
  }
  return undefined
}
async function tokenOf(user: string, password = 'password1'): Promise<string> {
  const r = await login(user, password)
  if (r.kind !== 'granted') throw new Error('unexpected mfa')
  return r.token
}

beforeEach(() => {
  vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 200 })))
  resetAccountMock()
  remove = installAccountMock({ delayMs: 0 })
})
afterEach(() => {
  remove()
  vi.unstubAllGlobals()
})

describe('mock backend: registration and login', () => {
  it('registers, rejects a taken name, and replays the same idempotency key', async () => {
    expect(await register('newbie', 'password1', 'k1', { email: 'newbie@example.com' })).toEqual({ accountId: 2147483651n, username: 'newbie' })
    expect(await register('newbie', 'password1', 'k1', { email: 'newbie@example.com' })).toMatchObject({ username: 'newbie' })
    expect(await failsWith(register('newbie', 'password1', 'k2', { email: 'x@example.com' }))).toBe(6002)
    expect(await failsWith(register('another', 'password1', 'k3', { email: '' }))).toBe(1001)
  })

  it('wrong password is 2010, and five wrong attempts lock even the right password (3014)', async () => {
    expect(await failsWith(login('demo', 'nope-nope'))).toBe(2010)
    for (let i = 0; i < 4; i++) await failsWith(login('demo', 'nope-nope'))
    expect(await failsWith(login('demo', 'password1'))).toBe(3014)
  })

  it('a two-step account answers 2016 with a ticket; every second-step failure is the same 2010', async () => {
    const r = await login('demo2fa', 'password1')
    expect(r.kind).toBe('mfa')
    if (r.kind !== 'mfa') return
    expect(r.ticket).toMatch(/^[0-9a-f]{64}$/)
    expect(await failsWith(loginMfa(r.ticket, '000000'))).toBe(2010)
    expect(await failsWith(loginMfa('f'.repeat(64), MOCK_CODE))).toBe(2010)
    expect((await loginMfa(r.ticket, MOCK_CODE)).token).toMatch(/^mock-/)
  })

  it('a recovery code works once for the second step', async () => {
    const [code] = mockRecoveryCodesForTest('demo2fa')
    const first = await login('demo2fa', 'password1')
    if (first.kind !== 'mfa') throw new Error('expected mfa')
    expect((await loginMfa(first.ticket, `${code?.slice(0, 5)}-${code?.slice(5)}`)).token).toMatch(/^mock-/)
    const second = await login('demo2fa', 'password1')
    if (second.kind !== 'mfa') throw new Error('expected mfa')
    expect(await failsWith(loginMfa(second.ticket, code ?? ''))).toBe(2010)
  })

  it('does not touch other requests', async () => {
    const res = await fetch('/api/v1/market/instruments')
    expect(res.status).toBe(200)
  })
})

describe('mock backend: email and password reset', () => {
  it('verifies the email with the fixed code; a wrong code is 1001', async () => {
    await register('newbie', 'password1', 'k1', { email: 'newbie@example.com' })
    const token = await tokenOf('newbie')
    await sendEmailVerifyCode(token)
    expect(mockMails()[0]).toMatchObject({ kind: 'verify', to: 'newbie@example.com', code: MOCK_CODE })
    expect(await failsWith(confirmEmailVerify(token, '000000'))).toBe(1001)
    await confirmEmailVerify(token, MOCK_CODE)
    await totpEnroll(token, 'password1') // allowed only once the email is verified
  })

  it('reset: the request always succeeds, only a verified account gets a code, and confirming ends old sessions', async () => {
    await requestPasswordReset('nobody-here')
    expect(mockMails()).toHaveLength(0)
    const old = await tokenOf('demo')
    await requestPasswordReset('demo')
    const mail = mockMails()[0]
    expect(mail?.kind).toBe('reset')
    expect(await failsWith(confirmPasswordReset('0'.repeat(32), 'password2'))).toBe(2010)
    await confirmPasswordReset(mail?.code ?? '', 'password2')
    expect(await failsWith(listApiKeys(old))).toBe(2009)
    await tokenOf('demo', 'password2')
  })
})

describe('mock backend: account security', () => {
  it('change password ends the session and revokes the API keys; wrong current password is 2010', async () => {
    const token = await tokenOf('demo')
    expect(await failsWith(changePassword(token, { currentPassword: 'wrong-pass', newPassword: 'password2' }))).toBe(2010)
    await changePassword(token, { currentPassword: 'password1', newPassword: 'password2' })
    expect(await failsWith(listApiKeys(token))).toBe(2009)
    const fresh = await tokenOf('demo', 'password2')
    expect((await listApiKeys(fresh))[0]?.revoked).toBe(true)
  })

  it('freeze disables the account', async () => {
    const token = await tokenOf('demo')
    await freezeAccount(token, { password: 'password1' })
    expect(await failsWith(login('demo', 'password1'))).toBe(2010)
  })

  it('totp: enroll needs a verified email, confirm needs all three, and the codes are shown once', async () => {
    await register('newbie', 'password1', 'k1', { email: 'newbie@example.com' })
    const token = await tokenOf('newbie')
    expect(await failsWith(totpEnroll(token, 'password1'))).toBe(1001) // email not verified yet
    await confirmEmailVerify(token, MOCK_CODE)
    const e = await totpEnroll(token, 'password1')
    expect(e.seed).toMatch(/^[A-Z2-7]{16}$/)
    expect(e.uri.startsWith('otpauth://')).toBe(true)
    expect(await failsWith(totpConfirm(token, { password: 'password1', emailCode: '000000', code: MOCK_CODE }))).toBe(2010)
    const codes = await totpConfirm(token, { password: 'password1', emailCode: MOCK_CODE, code: MOCK_CODE })
    expect(codes).toHaveLength(10)
    expect(await recoveryCodesRemaining(token)).toBe(10)
    await totpDisable(token, { password: 'password1', code: MOCK_CODE })
    expect(await failsWith(recoveryCodesRemaining(token))).toBe(1001)
  })
})

describe('mock backend: API keys', () => {
  it('creates, lists, rejects a duplicate public key, and revokes idempotently', async () => {
    const token = await tokenOf('demo')
    expect(await failsWith(createApiKey(token, { publicKey: PK, scope: ['read'], ipAllowlist: [], label: '', password: 'password1' }, 'k1'))).toBe(6002) // seeded key uses it
    const other = 'A'.repeat(43) + '='
    expect(await failsWith(createApiKey(token, { publicKey: 'short', scope: ['read'], ipAllowlist: [], label: '', password: 'password1' }, 'k2'))).toBe(1001)
    expect(await failsWith(createApiKey(token, { publicKey: other, scope: ['read'], ipAllowlist: [], label: '', password: 'wrong-pass' }, 'k3'))).toBe(2010)
    const key = await createApiKey(token, { publicKey: other, scope: ['read', 'trade'], ipAllowlist: ['203.0.113.0/24'], label: 'bot2', password: 'password1' }, 'k4')
    expect(key).toMatchObject({ label: 'bot2', scope: ['read', 'trade'], revoked: false })
    await revokeApiKey(token, key.keyId)
    await revokeApiKey(token, key.keyId)
    expect((await listApiKeys(token)).find((k) => k.keyId === key.keyId)?.revoked).toBe(true)
  })

  it('a transfer-scope key on a two-step account needs the code', async () => {
    const r = await login('demo2fa', 'password1')
    if (r.kind !== 'mfa') throw new Error('expected mfa')
    const token = (await loginMfa(r.ticket, MOCK_CODE)).token
    const pk = 'B'.repeat(43) + '='
    const base = { publicKey: pk, scope: ['transfer' as const], ipAllowlist: [], label: '', password: 'password1' }
    expect(await failsWith(createApiKey(token, base, 'k1'))).toBe(1001)
    expect((await createApiKey(token, { ...base, totp: MOCK_CODE }, 'k2')).scope).toEqual(['transfer'])
  })

  it('unknown auth routes are 404/1017', async () => {
    const res = await fetch('/api/v1/auth/nope', { method: 'POST', body: '{}' })
    expect(res.status).toBe(404)
  })

  it('rejects unknown request fields with 422, like the server contract', async () => {
    for (const [url, body] of [['/api/v1/auth/login', { username: 'demo', password: 'password1', extra: 1 }], ['/api/v1/auth/password/reset/request', { username: 'demo', oops: true }]] as const) {
      const res = await fetch(url, { method: 'POST', body: JSON.stringify(body) })
      expect(res.status).toBe(422)
    }
  })

  it('replays an idempotent API key creation: same key and body gives the same key, a different body is 409', async () => {
    const token = await tokenOf('demo')
    const input = { publicKey: 'C'.repeat(43) + '=', scope: ['read' as const], ipAllowlist: [], label: '', password: 'password1' }
    const first = await createApiKey(token, input, 'same-key')
    const again = await createApiKey(token, input, 'same-key')
    expect(again.keyId).toBe(first.keyId)
    expect((await listApiKeys(token)).filter((k) => k.keyId === first.keyId)).toHaveLength(1)
    expect(await failsWith(createApiKey(token, { ...input, label: 'other' }, 'same-key'))).toBe(6002)
  })
})

describe('mock backend: devices (login sessions)', () => {
  it('lists the user\'s own active logins newest first and marks only the asking one current', async () => {
    const t1 = await tokenOf('demo')
    const t2 = await tokenOf('demo') // a second login = a second device
    const list = await listDeviceSessions(t2)
    expect(list.filter((d) => d.current)).toHaveLength(1)
    expect(list[0]?.current).toBe(true) // the newest login is the asking one
    expect(list).toHaveLength(4) // two seeded devices + the two logins
    expect((await listDeviceSessions(t1)).find((d) => d.current)?.id).not.toBe(list[0]?.id)
    expect(list.every((d) => /^[0-9a-f]{32}$/.test(d.id))).toBe(true)
  })

  it('revoking one: the target stops working (2009) and leaves the list, the asking login stays; repeating is idempotent; wrong proof, bad totp and unknown id behave', async () => {
    const t1 = await tokenOf('demo')
    const t2 = await tokenOf('demo')
    const mine = (await listDeviceSessions(t2)).find((d) => d.current)?.id ?? ''
    const first = (await listDeviceSessions(t1)).find((d) => d.current)?.id ?? ''
    expect(await failsWith(revokeDeviceSession(t2, first, { password: 'wrong-pass' }))).toBe(2010)
    expect(await failsWith(revokeDeviceSession(t2, 'f'.repeat(32), { password: 'password1' }))).toBe(1017)
    await revokeDeviceSession(t2, first, { password: 'password1' })
    await revokeDeviceSession(t2, first, { password: 'password1' }) // idempotent
    expect(await failsWith(listDeviceSessions(t1))).toBe(2009)
    const after = await listDeviceSessions(t2)
    expect(after.map((d) => d.id)).not.toContain(first)
    expect(after.find((d) => d.current)?.id).toBe(mine)
    expect(await failsWith(revokeDeviceSession(t2, first, { password: 'password1', totp: 'abc' }))).toBe(1001)
  })

  it('a device of another user is "not found", exactly like one that does not exist, and is left untouched', async () => {
    const t = await tokenOf('demo')
    await register('plain', 'password1', 'kp', { email: 'plain@example.com' })
    const p = await tokenOf('plain')
    const plainId = (await listDeviceSessions(p))[0]?.id ?? ''
    expect(await failsWith(revokeDeviceSession(t, plainId, { password: 'password1' }))).toBe(1017)
    expect((await listDeviceSessions(p))[0]?.id).toBe(plainId)
  })

  it('revoke-others keeps the asking login and ends every other; an account with an authenticator needs the code (missing counts as wrong)', async () => {
    const t1 = await tokenOf('demo')
    const t2 = await tokenOf('demo')
    expect(await failsWith(revokeOtherSessions(t2, { password: 'wrong-pass' }))).toBe(2010)
    await revokeOtherSessions(t2, { password: 'password1' })
    expect(await failsWith(listDeviceSessions(t1))).toBe(2009)
    const list = await listDeviceSessions(t2)
    expect(list).toHaveLength(1)
    expect(list[0]?.current).toBe(true)
    const m = await login('demo2fa', 'password1')
    if (m.kind !== 'mfa') throw new Error('expected mfa')
    const t3 = (await loginMfa(m.ticket, MOCK_CODE)).token
    expect(await failsWith(revokeOtherSessions(t3, { password: 'password1' }))).toBe(2010)
    expect(await failsWith(revokeOtherSessions(t3, { password: 'password1', totp: '000000' }))).toBe(2010)
    await revokeOtherSessions(t3, { password: 'password1', totp: MOCK_CODE })
    expect(await listDeviceSessions(t3)).toHaveLength(1)
  })

  it('revoking the current login is a logout; a password change ends every device including the seeded ones', async () => {
    const t = await tokenOf('demo')
    const mine = (await listDeviceSessions(t)).find((d) => d.current)?.id ?? ''
    await revokeDeviceSession(t, mine, { password: 'password1' })
    expect(await failsWith(listDeviceSessions(t))).toBe(2009)
    const t2 = await tokenOf('demo')
    await changePassword(t2, { currentPassword: 'password1', newPassword: 'password2' })
    expect(await failsWith(listDeviceSessions(t2))).toBe(2009)
    const t3 = await tokenOf('demo', 'password2')
    expect(await listDeviceSessions(t3)).toHaveLength(1)
  })
})

describe('mock backend: self-service unfreeze', () => {
  it('only an account the user froze can be unfrozen; every other case is the same 2010; the request is always 200', async () => {
    await requestUnfreeze('nobody_here')
    await requestUnfreeze('opsfrozen')
    expect(mockMails().some((m) => m.kind === 'unfreeze')).toBe(false)
    await requestUnfreeze('frozen1')
    expect(mockMails()[0]).toMatchObject({ kind: 'unfreeze', code: MOCK_CODE })
    expect(await failsWith(confirmUnfreeze({ username: 'opsfrozen', password: 'password1', emailCode: MOCK_CODE }))).toBe(2010)
    expect(await failsWith(confirmUnfreeze({ username: 'demo', password: 'password1', emailCode: MOCK_CODE }))).toBe(2010)
    expect(await failsWith(confirmUnfreeze({ username: 'frozen1', password: 'wrong-pass', emailCode: MOCK_CODE }))).toBe(2010)
    expect(await failsWith(confirmUnfreeze({ username: 'frozen1', password: 'password1', emailCode: '000000' }))).toBe(2010)
    expect(await failsWith(confirmUnfreeze({ username: 'frozen1', password: 'password1', emailCode: 'abc' }))).toBe(1001)
    expect(await failsWith(login('frozen1', 'password1'))).toBe(2010)
    await confirmUnfreeze({ username: 'frozen1', password: 'password1', emailCode: MOCK_CODE })
    expect((await tokenOf('frozen1'))).toMatch(/^mock-/)
  })

  it('an account that froze itself through the security center can unfreeze; the token that ended stays dead', async () => {
    const t = await tokenOf('demo')
    await freezeAccount(t, { password: 'password1' })
    expect(await failsWith(listDeviceSessions(t))).toBe(2009)
    await requestUnfreeze('demo')
    await confirmUnfreeze({ username: 'demo', password: 'password1', emailCode: MOCK_CODE })
    expect(await failsWith(listDeviceSessions(t))).toBe(2009)
    expect((await tokenOf('demo'))).toMatch(/^mock-/)
  })
})
