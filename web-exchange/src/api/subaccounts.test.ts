// @vitest-environment jsdom
// 交易账户接口封装的请求形状，与交易账户模拟层的规则（设计 4.2：上限、幂等、归属、同一个错误）。
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { installAccountMock, mockSessionOf, resetAccountMock } from './accountMock'
import { login, type LoginOutcome } from './auth'
import { ApiError, onAccountDropped, refreshNow, registerAccountSwitch, restoreSession } from './client'
import { clearSession, currentToken, resetSessionForTest, saveSession } from './session'
import { createSubaccount, getSelectedAccount, listSubaccounts, MAX_TRADING_ACCOUNTS, setSelectedAccount, subAccountFromWire, switchAccount } from './subaccounts'
import { installTradingAccountsMock } from './tradingAccountsMock'

const codeOf = (e: unknown): number | undefined => (e instanceof ApiError ? e.envelope?.errCode : undefined)
const failsWith = async (p: Promise<unknown>): Promise<number | undefined> => {
  try {
    await p
  } catch (e) {
    return codeOf(e)
  }
  return undefined
}
const granted = (r: LoginOutcome): string => {
  if (r.kind !== 'granted') throw new Error('unexpected mfa')
  return r.token
}

describe('wire shapes', () => {
  let calls: { url: string; method: string; headers: Record<string, string>; body: unknown }[]
  let reply: unknown
  beforeEach(() => {
    calls = []
    reply = {}
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      calls.push({ url, method: init?.method ?? 'GET', headers: (init?.headers ?? {}) as Record<string, string>, body: typeof init?.body === 'string' ? (JSON.parse(init.body) as unknown) : undefined })
      return new Response(JSON.stringify(reply), { status: 200 })
    }))
    sessionStorage.clear()
    resetSessionForTest()
  })
  afterEach(() => vi.unstubAllGlobals())
  const last = () => calls.at(-1) as (typeof calls)[number]

  it('list, create (label only when given, with the idempotency key), switch (account number in the refresh body, no bearer)', async () => {
    reply = { accounts: [{ account_id: '5', is_main: true }, { account_id: '6', label: 'Swing', is_main: false, created_at: '2026-11-05T08:00:00Z' }] }
    const items = await listSubaccounts('tok')
    expect(items).toEqual([{ id: '5', label: null, isMain: true, createdAtNs: null }, { id: '6', label: 'Swing', isMain: false, createdAtNs: 1793865600000n * 1_000_000n }])
    expect(last()).toMatchObject({ url: '/api/v1/subaccounts', method: 'GET' })
    reply = { account_id: '7', is_main: false }
    await createSubaccount('tok', 'Hedge', 'idem-1')
    expect(last()).toMatchObject({ url: '/api/v1/subaccounts', method: 'POST', body: { label: 'Hedge' } })
    expect(last().headers['Idempotency-Key']).toBe('idem-1')
    await createSubaccount('tok', '', 'idem-2')
    expect(last().body).toEqual({})
    reply = { token: 'new', expires_at: 'x', expires_in_s: 180 }
    expect((await switchAccount('6')).token).toBe('new')
    expect(last()).toMatchObject({ url: '/api/v1/auth/refresh', method: 'POST', body: { account_id: '6' } })
    expect(last().headers['Authorization']).toBeUndefined()
    expect(() => subAccountFromWire({ account_id: 'abc' })).toThrow()
  })

  it('the refresh carries the chosen account number only once one is chosen, so the periodic renewal does not slip back to the main account', async () => {
    reply = { token: 'r', expires_at: 'x', expires_in_s: 180 }
    registerAccountSwitch({ enabled: () => true })
    await refreshNow()
    expect(last().body).toBeUndefined() // main account: empty body, as before
    setSelectedAccount('6')
    expect(getSelectedAccount()).toBe('6')
    await refreshNow()
    expect(last().body).toEqual({ account_id: '6' })
    registerAccountSwitch({ enabled: () => false }) // feature off: never sent, even if a stale number is stored
    await refreshNow()
    expect(last().body).toBeUndefined()
    registerAccountSwitch(null)
    await refreshNow()
    expect(last().body).toBeUndefined()
    setSelectedAccount(null)
    expect(getSelectedAccount()).toBeNull()
  })

  it('the selection lives in the session module: digits only, cleared with the session, never a token', () => {
    setSelectedAccount('42')
    expect(Object.keys({ ...sessionStorage })).toEqual(['matching.tradingAccount'])
    expect(sessionStorage.getItem('matching.tradingAccount')).toBe('42')
    expect(Object.keys({ ...localStorage })).toEqual([])
    clearSession()
    expect(getSelectedAccount()).toBeNull()
    expect(Object.keys({ ...sessionStorage })).toEqual([])
  })

  it('a non-numeric stored selection is ignored', () => {
    sessionStorage.setItem('matching.tradingAccount', 'x; drop')
    expect(getSelectedAccount()).toBeNull()
  })
})

describe('trading-account mock rules', () => {
  let removeAccount: () => void
  let removeTrading: () => void
  beforeEach(() => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('{}', { status: 200 })))
    resetAccountMock()
    removeAccount = installAccountMock({ delayMs: 0 })
    removeTrading = installTradingAccountsMock({ delayMs: 0 })
  })
  afterEach(() => {
    removeTrading()
    removeAccount()
    vi.unstubAllGlobals()
  })

  it('every call needs a session (2009); the refresh does not know account_id unless the mock is installed', async () => {
    expect(await failsWith(listSubaccounts('mock-nope'))).toBe(2009)
    removeTrading()
    granted(await login('demo', 'password1'))
    expect(await failsWith(switchAccount('2147483701'))).toBe(1001) // unknown field, like a server before the extension
  })

  it('switching issues a token that belongs to the chosen account; a foreign or unknown account gets the same error', async () => {
    granted(await login('demo', 'password1'))
    const g = await switchAccount('2147483701')
    expect(mockSessionOf(new Headers({ Authorization: `Bearer ${g.token}` }))?.accountId).toBe('2147483701')
    expect(await failsWith(switchAccount('999'))).toBe(1001)
    expect(await failsWith(switchAccount('2147483650'))).toBe(1001) // demo2fa's main account: another user's, same error as "does not exist"
    const main = await refreshNow()
    expect(main.ok).toBe(true)
  })

  it('create is idempotent per key, rejects a reused key with another body, and stops at 20 accounts', async () => {
    const token = granted(await login('demo', 'password1'))
    const a = await createSubaccount(token, 'One', 'k1')
    expect((await createSubaccount(token, 'One', 'k1')).id).toBe(a.id)
    expect(await failsWith(createSubaccount(token, 'Other', 'k1'))).toBe(6002)
    expect(await failsWith(createSubaccount(token, 'x'.repeat(33), 'k2'))).toBe(1001)
    for (let i = 0; i < MAX_TRADING_ACCOUNTS - 4; i++) await createSubaccount(token, `A${i}`, `f${i}`) // 3 seeded + One + 16 = 20
    expect((await listSubaccounts(token))).toHaveLength(MAX_TRADING_ACCOUNTS)
    expect(await failsWith(createSubaccount(token, 'late', 'z'))).toBe(6002)
  })

})

// ---- 切换与刷新的竞态、遗留的所选账户、服务端不认所选账户 ----
describe('refresh versus switching', () => {
  const env = (code: number, data: unknown = null) => ({ err_code: code, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data })
  const rejected = (account: string) => new Response(JSON.stringify(env(1001, { account_id: account })), { status: 422 })
  const grantBody = (token: string) => ({ token, expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 })

  beforeEach(() => {
    sessionStorage.clear()
    resetSessionForTest()
    registerAccountSwitch({ enabled: () => true })
  })
  afterEach(() => {
    registerAccountSwitch(null)
    vi.unstubAllGlobals()
  })

  it('a refresh still in flight when the account is switched cannot overwrite the new token with the old account\'s one', async () => {
    let release: (r: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { release = resolve })))
    saveSession({ token: 'main-login', username: 'demo' }, 180)
    const late = refreshNow() // started on the main account
    saveSession({ token: 'swing-login', username: 'demo' }, 180, { keepAccount: true }) // the switch completes meanwhile
    release(new Response(JSON.stringify(grantBody('stale-main-token')), { status: 200 }))
    const r = await late
    expect(r).toMatchObject({ ok: false, superseded: true, denied: false })
    expect(currentToken('swing-login')).toBe('swing-login') // not replaced by the stale token
  })

  it('a refresh that started before a logout does not resurrect the old user\'s token', async () => {
    let release: (r: Response) => void = () => undefined
    vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((resolve) => { release = resolve })))
    saveSession({ token: 'a-login', username: 'a' }, 180)
    const late = refreshNow()
    clearSession()
    saveSession({ token: 'b-login', username: 'b' }, 180)
    release(new Response(JSON.stringify(grantBody('a-token')), { status: 200 }))
    expect((await late).ok).toBe(false)
    expect(currentToken('b-login')).toBe('b-login')
  })

  it('a new login clears a leftover chosen account; a switch or a page-reload restore keeps it', () => {
    setSelectedAccount('42')
    saveSession({ token: 't1', username: 'demo' }, 180) // a login
    expect(getSelectedAccount()).toBeNull()
    setSelectedAccount('42')
    saveSession({ token: 't2', username: 'demo' }, 180, { keepAccount: true })
    expect(getSelectedAccount()).toBe('42')
  })

  it('at page load, a chosen account the server rejects (422/1001) is dropped: one retry without it lands on the main account, and the UI is told', async () => {
    const bodies: unknown[] = []
    vi.stubGlobal('fetch', vi.fn(async (_url: string, init?: RequestInit) => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as { account_id?: string }) : {}
      bodies.push(body)
      return body.account_id === undefined ? new Response(JSON.stringify(grantBody('main-token')), { status: 200 }) : rejected(body.account_id)
    }))
    setSelectedAccount('999')
    const dropped = vi.fn()
    const off = onAccountDropped(dropped)
    const g = await restoreSession(() => false) // does not hang in the retry loop
    off()
    expect(g?.token).toBe('main-token')
    expect(bodies).toEqual([{ account_id: '999' }, {}])
    expect(getSelectedAccount()).toBeNull()
    expect(dropped).toHaveBeenCalledTimes(1)
    expect(dropped).toHaveBeenCalledWith(null) // no live session yet: the caller takes the main account's token itself
  })

  it('only a 1001 naming account_id is a rejected target: a 400 or a 1001 without it keeps the chosen account and is not a logout', async () => {
    for (const reply of [() => new Response('{}', { status: 400 }), () => new Response(JSON.stringify(env(1001)), { status: 422 })]) {
      const bodies: unknown[] = []
      vi.stubGlobal('fetch', vi.fn(async (_url: string, init?: RequestInit) => { bodies.push(init?.body); return reply() }))
      setSelectedAccount('999')
      const r = await refreshNow()
      expect(r).toMatchObject({ ok: false, denied: false })
      expect(bodies).toHaveLength(1) // no retry without the account
      expect(getSelectedAccount()).toBe('999')
    }
  })

  it('with a live session a rejected chosen account falls back to the main account, not a logout (user 2026-11-17), and hands the UI the main token to re-enter with', async () => {
    const bodies: unknown[] = []
    vi.stubGlobal('fetch', vi.fn(async (_url: string, init?: RequestInit) => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as { account_id?: string }) : {}
      bodies.push(body)
      return body.account_id === undefined ? new Response(JSON.stringify(grantBody('main-token')), { status: 200 }) : rejected(body.account_id)
    }))
    saveSession({ token: 'swing-login', username: 'demo' }, 180, { keepAccount: true })
    setSelectedAccount('6')
    const dropped = vi.fn()
    const off = onAccountDropped(dropped)
    const r = await refreshNow()
    off()
    expect(r).toMatchObject({ ok: true, token: 'main-token' })
    expect(r).not.toMatchObject({ denied: true })
    expect(bodies).toEqual([{ account_id: '6' }, {}])
    expect(getSelectedAccount()).toBeNull()
    expect(currentToken('swing-login')).toBe('main-token') // the live session holds the main account's token
    expect(dropped).toHaveBeenCalledTimes(1)
    expect(dropped.mock.calls[0]?.[0]).toMatchObject({ token: 'main-token' })
  })

  it('with a live session a failed fallback is a transient failure, not a logout', async () => {
    vi.stubGlobal('fetch', vi.fn(async (_url: string, init?: RequestInit) => {
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as { account_id?: string }) : {}
      return body.account_id === undefined ? new Response(JSON.stringify(env(9003)), { status: 503 }) : rejected(body.account_id)
    }))
    saveSession({ token: 'swing-login', username: 'demo' }, 180, { keepAccount: true })
    setSelectedAccount('6')
    const r = await refreshNow()
    expect(r).toMatchObject({ ok: false, denied: false })
  })

  it('a transient failure keeps the chosen account (only target rejection drops it)', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify(env(9003)), { status: 503 })))
    setSelectedAccount('6')
    const r = await refreshNow()
    expect(r).toMatchObject({ ok: false, denied: false })
    expect(getSelectedAccount()).toBe('6')
  })
})
