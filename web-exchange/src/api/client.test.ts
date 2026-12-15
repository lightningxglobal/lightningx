import { afterEach, describe, expect, it, vi } from 'vitest'
import * as api from '.'

function stubFetch(status: number, body: unknown, rawText?: string) {
  const fn = vi.fn<typeof fetch>(async () => new Response(rawText ?? JSON.stringify(body), { status }))
  vi.stubGlobal('fetch', fn)
  return fn
}
const lastCall = (fn: ReturnType<typeof stubFetch>) => {
  const [url, init] = fn.mock.calls.at(-1) ?? []
  return { url, init: init as RequestInit }
}

afterEach(() => vi.unstubAllGlobals())

const envelope = (code: number, retry: string, msg = '错误') => ({
  err_code: code, err_msg: msg, retry, retry_after_ms: '0', request_id: 'req-1', data: null,
})

describe('请求形状', () => {
  it('login：POST /api/v1/auth/login，JSON 体，不带 Authorization', async () => {
    const f = stubFetch(200, { token: 'tok', expires_at: '2026-10-08T00:00:00Z', session_expires_at: '2026-10-08T08:00:00Z', expires_in_s: 180 })
    const r = await api.login('alpha', 'password1')
    expect(r).toEqual({ kind: 'granted', token: 'tok', accessExpiresAt: '2026-10-08T00:00:00Z', expiresInS: 180 })
    const { url, init } = lastCall(f)
    expect(url).toBe('/api/v1/auth/login')
    expect(init.method).toBe('POST')
    expect(JSON.parse(init.body as string)).toEqual({ username: 'alpha', password: 'password1' })
    expect(init.headers).not.toHaveProperty('Authorization')
    expect(init.headers).toHaveProperty('Content-Type', 'application/json')
  })

  it('register：account_id 解成 bigint', async () => {
    const f = stubFetch(200, { account_id: '9007199254740993', username: 'alpha' })
    expect(await api.register('alpha', 'password1')).toEqual({ accountId: 9007199254740993n, username: 'alpha' })
    expect(lastCall(f).url).toBe('/api/v1/auth/register')
    expect((lastCall(f).init.headers as Record<string, string>)['Idempotency-Key']).toMatch(/^[0-9a-f-]{36}$/)
  })

  it('register：同一业务重试复用显式幂等键', async () => {
    const f = stubFetch(200, { account_id: '5', username: 'alpha' })
    await api.register('alpha', 'password1', 'retry-key')
    await api.register('alpha', 'password1', 'retry-key')
    expect(f.mock.calls.map(([, init]) => (init?.headers as Record<string, string>)['Idempotency-Key'])).toEqual(['retry-key', 'retry-key'])
  })

  it('register：email 总是发送（缺省为空串，交服务端 422 提示）；手机号只带非空值', async () => {
    const f = stubFetch(200, { account_id: '5', username: 'alpha' })
    await api.register('alpha', 'password1', 'k1')
    expect(JSON.parse(lastCall(f).init.body as string)).toEqual({ username: 'alpha', password: 'password1', email: '' })
    await api.register('alpha', 'password1', 'k2', { email: '', phone: '' })
    expect(JSON.parse(lastCall(f).init.body as string)).toEqual({ username: 'alpha', password: 'password1', email: '' })
    await api.register('alpha', 'password1', 'k3', { email: 'a@x.com' })
    expect(JSON.parse(lastCall(f).init.body as string)).toEqual({ username: 'alpha', password: 'password1', email: 'a@x.com' })
    await api.register('alpha', 'password1', 'k4', { email: 'a@x.com', phone: '+8613800138000' })
    expect(JSON.parse(lastCall(f).init.body as string)).toEqual({ username: 'alpha', password: 'password1', email: 'a@x.com', phone: '+8613800138000' })
  })

  it('placeOrder：Bearer 头；价量以按合约精度补零的十进制字符串发出；限价带 price', async () => {
    const f = stubFetch(202, { exch_order_id: '2', client_order_id: 'c1' })
    const r = await api.placeOrder('tok', {
      clientOrderId: 'c1', symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC', price: 6512550000n, qty: 120000000n, priceScale: 5, qtyScale: 8,
    })
    expect(r).toEqual({ exchOrderId: 2n, clientOrderId: 'c1' })
    const { url, init } = lastCall(f)
    expect(url).toBe('/api/v1/orders')
    expect(init.method).toBe('POST')
    expect(init.headers).toHaveProperty('Authorization', 'Bearer tok')
    expect(JSON.parse(init.body as string)).toEqual({
      client_order_id: 'c1', symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC', price: '65125.50000', qty: '1.20000000',
    })
  })

  it('placeOrder：市价单请求体里没有 price 字段', async () => {
    const f = stubFetch(202, { exch_order_id: '3', client_order_id: 'c2' })
    await api.placeOrder('tok', {
      clientOrderId: 'c2', symbol: 'BTC_USDT', side: 'SIDE_SELL', type: 'ORDER_TYPE_MARKET',
      tif: 'TIME_IN_FORCE_IOC', price: null, qty: 1000000n, priceScale: 5, qtyScale: 8,
    })
    expect(JSON.parse(lastCall(f).init.body as string)).not.toHaveProperty('price')
  })

  it('超过 2^53 的价格按十进制发出，不丢精度', async () => {
    const f = stubFetch(202, { exch_order_id: '3', client_order_id: 'c3' })
    await api.placeOrder('tok', {
      clientOrderId: 'c3', symbol: 'X', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC', price: 9007199254740993n, qty: 1n, priceScale: 5, qtyScale: 8,
    })
    expect(lastCall(f).init.body).toContain('"price":"90071992547.40993"')
  })

  it('cancelOrder：DELETE /api/v1/order?order_id={id}', async () => {
    const f = stubFetch(202, { exch_order_id: '3', client_order_id: 'c3' })
    expect(await api.cancelOrder('tok', 3n)).toEqual({ exchOrderId: 3n, clientOrderId: 'c3' })
    const { url, init } = lastCall(f)
    expect(url).toBe('/api/v1/order?order_id=3')
    expect(init.method).toBe('DELETE')
    expect(init.body).toBeUndefined()
    expect(init.headers).toHaveProperty('Authorization', 'Bearer tok')
  })

  it('getDepth / getKlines / listSymbols 的 URL，且公开接口不带 Authorization', async () => {
    const f = stubFetch(200, {
      channel: 'depth.BTC_USDT', type: 'snapshot', depth_seq: '3',
      data: { seq_no: '8', ts_ns: '1', symbol: 'BTC_USDT', book_delta: { bids: [{ price: '65125.50000', qty: '1.00000000' }], asks: [] } },
    })
    const d = await api.getDepth('BTC_USDT')
    expect(d.depthSeq).toBe(3n)
    expect(d.delta.bids).toEqual([{ price: 6512550000n, qty: 100000000n }])
    expect(lastCall(f).url).toBe('/api/v1/market/depth?symbol=BTC_USDT')
    expect(lastCall(f).init.headers).not.toHaveProperty('Authorization')

    stubFetch(200, [{ open_time_ns: '1791378180000000000', open: '0.00001', high: '0.00003', low: '0.00001', close: '0.00002', volume: '0.00000005', quote_volume: '0.000100', trade_count: '1' }])
    const f2 = vi.mocked(fetch)
    expect(await api.getKlines('BTC_USDT')).toEqual([
      { openTimeNs: 1791378180000000000n, open: 1n, high: 3n, low: 1n, close: 2n, volume: 5n, quoteVolume: 100n, tradeCount: 1n },
    ])
    expect(String(f2.mock.calls.at(-1)?.[0])).toBe('/api/v1/market/klines?symbol=BTC_USDT&interval=1m')

    const f3 = stubFetch(200, [{ symbol: 'BTC_USDT', trading_state: 'TRADING', price_scale: 5, qty_scale: 8, tick_size: '0.01000', step_size: '0.01000000', min_qty: '0.01000000' }])
    expect((await api.listSymbols())[0]?.priceScale).toBe(5)
    expect(lastCall(f3).url).toBe('/api/v1/market/instruments')
  })

  it('listOrders / listFills 解码', async () => {
    stubFetch(200, [{
      exch_order_id: '3', client_order_id: 'zz1', symbol: 'BTC_USDT', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT',
      tif: 'TIME_IN_FORCE_GTC', price: '65000.00000', qty: '1.00000000', filled_qty: '0.00000000', remaining_qty: '1.00000000',
      status: 'ORDER_STATUS_NEW', err_code: 0, err_msg: '', ts_ns: '1791378410146652000',
    }])
    const [o] = await api.listOrders('tok')
    expect(o).toMatchObject({ exchOrderId: 3n, price: 6500000000n, status: 'ORDER_STATUS_NEW', errCode: 0 })
    const f = stubFetch(200, [{ trade_id: '2', exch_order_id: '4', symbol: 'BTC_USDT', side: 'SIDE_SELL', price: '65125.50000', qty: '0.20000000', role: 'LIQUIDITY_TAKER', ts_ns: '1' }])
    expect((await api.listFills('tok'))[0]).toMatchObject({ tradeId: 2n, role: 'LIQUIDITY_TAKER' })
    expect(lastCall(f).url).toBe(`/api/v1/fills?limit=${api.PAGE_LIMIT}`)
  })
})

describe('错误信封', () => {
  it('失败响应被解成 ApiError.envelope（retry 是显式字段，不从 HTTP 状态推）', async () => {
    // 故意用 HTTP 200 以外的、和 retry 不「匹配」的状态码：429 却 RETRY_NEVER
    stubFetch(429, envelope(1013, 'RETRY_NEVER', '价格不符最小变动价位'))
    const err = await api.login('a', 'b').catch((e: unknown) => e)
    expect(err).toBeInstanceOf(api.ApiError)
    const e = err as api.ApiError
    expect(e.status).toBe(429)
    expect(e.envelope).toEqual({ errCode: 1013, errMsg: '价格不符最小变动价位', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: 'req-1' })
    expect(e.message).toBe('1013 价格不符最小变动价位')
  })

  it('错误信封带 data 数组（如 4011 带 exch_order_id）也能解', async () => {
    stubFetch(422, { ...envelope(4011, 'RETRY_AFTER_WAIT', '市价单遇到空的对手盘'), data: [{ name: 'exch_order_id', value: '5' }] })
    const e = (await api.listOrders('tok').catch((x: unknown) => x)) as api.ApiError
    expect(e.envelope?.retry).toBe('RETRY_AFTER_WAIT')
  })

  it('不是信封的失败响应（代理 502）：envelope 为 null，不编造码', async () => {
    stubFetch(502, null, '<html>Bad Gateway</html>')
    const e = (await api.listSymbols().catch((x: unknown) => x)) as api.ApiError
    expect(e).toBeInstanceOf(api.ApiError)
    expect(e.status).toBe(502)
    expect(e.envelope).toBeNull()
    expect(e.message).toBe('HTTP 502')
  })

  it('网络不可达：status 0', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch') }))
    const e = (await api.listSymbols().catch((x: unknown) => x)) as api.ApiError
    expect(e.status).toBe(0)
    expect(e.envelope).toBeNull()
  })

  it('成功响应里价量若是 JSON number 就拒收', async () => {
    stubFetch(200, [{ open_time_ns: '1', open: 1, high: '0.00001', low: '0.00001', close: '0.00001', volume: '0.00000001', trade_count: '1' }])
    await expect(api.getKlines('X')).rejects.toThrow(/应为字符串/)
  })

  it('成功响应不是合法 JSON', async () => {
    stubFetch(200, null, 'not json')
    await expect(api.listSymbols()).rejects.toBeInstanceOf(api.ApiError)
  })
})

describe('令牌续期（G1）', () => {
  const respond = (headers: Record<string, string>) => new Response('[]', { status: 200, headers })
  it('响应头里的续期令牌被记下，之后的请求就带它', async () => {
    const { saveSession, clearSession } = await import('./session')
    saveSession({ token: 'login', username: 'alpha' })
    const fn = vi.fn<typeof fetch>(async () => respond({ 'X-Session-Token': 'renewed', 'X-Session-Expires-At': '2026-10-17T10:15:00Z' }))
    vi.stubGlobal('fetch', fn)
    await api.listOrders('login')
    expect((fn.mock.calls[0]?.[1]?.headers as Record<string, string>)['Authorization']).toBe('Bearer login')
    await api.listOrders('login')
    expect((fn.mock.calls[1]?.[1]?.headers as Record<string, string>)['Authorization']).toBe('Bearer renewed')
    clearSession()
  })
  it('上一次登录的请求迟到带回的续期不记到这一次登录名下', async () => {
    const { saveSession, clearSession, currentToken } = await import('./session')
    saveSession({ token: 'login-b', username: 'bobby' }) // A 已退出，B 登录
    vi.stubGlobal('fetch', vi.fn<typeof fetch>(async () => respond({ 'X-Session-Token': 'renewed-a', 'X-Session-Expires-At': '2026-10-17T10:15:00Z' })))
    await api.listOrders('login-a') // A 的在途请求
    expect(currentToken('login-b')).toBe('login-b')
    clearSession()
  })
  it('两个并发响应乱序带回续期：留到期晚的', async () => {
    const { saveSession, clearSession, currentToken } = await import('./session')
    saveSession({ token: 'login', username: 'alpha' })
    const replies = [
      respond({ 'X-Session-Token': 'late', 'X-Session-Expires-At': '2026-10-17T10:30:00Z' }),
      respond({ 'X-Session-Token': 'early', 'X-Session-Expires-At': '2026-10-17T10:20:00Z' }),
    ]
    vi.stubGlobal('fetch', vi.fn<typeof fetch>(async () => replies.shift()!))
    await Promise.all([api.listOrders('login'), api.listOrders('login')])
    expect(currentToken('login')).toBe('late')
    clearSession()
  })
})

describe('刷新与 2009 重放', () => {
  const granted = (token: string) => ({ token, expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 })
  const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status })

  async function withSession<T>(fn: () => Promise<T>): Promise<T> {
    const session = await import('./session')
    session.saveSession({ token: 'login', username: 'alpha' }, 180)
    try { return await fn() } finally { session.resetSessionForTest() }
  }

  it('POST /api/v1/auth/refresh：没有请求体、没有 Authorization，同源带 cookie；成功换上新令牌', async () => {
    const f = stubFetch(200, granted('fresh'))
    const r = await withSession(async () => {
      const r = await api.refreshNow()
      const s = await import('./session')
      expect(s.currentToken('login')).toBe('fresh')
      return r
    })
    expect(r).toMatchObject({ ok: true, token: 'fresh', expiresInS: 180 })
    const { url, init } = lastCall(f)
    expect(url).toBe(api.REFRESH_PATH)
    expect(init.method).toBe('POST')
    expect(init.body).toBeUndefined()
    expect(init.headers).not.toHaveProperty('Authorization')
    expect(init.credentials).toBe('same-origin')
  })

  it('2009 = 凭据没了（denied）；9003、网络错误、502 = 暂时不可知（不 denied）', async () => {
    stubFetch(401, envelope(2009, 'RETRY_NEVER'))
    expect(await api.refreshNow()).toMatchObject({ ok: false, denied: true })
    stubFetch(503, envelope(9003, 'RETRY_BACKOFF'))
    expect(await api.refreshNow()).toMatchObject({ ok: false, denied: false })
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('offline') }))
    expect(await api.refreshNow()).toMatchObject({ ok: false, denied: false })
    stubFetch(502, null, 'bad gateway')
    expect(await api.refreshNow()).toMatchObject({ ok: false, denied: false })
  })

  it('并发的 5 个 2009 只发 1 次刷新，各自只重放一次', async () => {
    let refreshes = 0
    const calls: { url: string; auth: string | undefined }[] = []
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      const auth = (init?.headers as Record<string, string>)['Authorization']
      calls.push({ url, auth })
      if (url === api.REFRESH_PATH) { refreshes++; await Promise.resolve(); return json(200, granted('fresh')) }
      return auth === 'Bearer fresh' ? json(200, []) : json(401, envelope(2009, 'RETRY_NEVER'))
    }))
    await withSession(async () => {
      await Promise.all([1, 2, 3, 4, 5].map(() => api.listOrders('login')))
    })
    expect(refreshes).toBe(1)
    const orders = calls.filter((c) => c.url.startsWith('/api/v1/orders'))
    expect(orders).toHaveLength(10) // 每个请求：一次被拒，一次重放
    expect(orders.filter((c) => c.auth === 'Bearer fresh')).toHaveLength(5)
  })

  it('刷新也 2009：把 2009 抛给调用方（回登录页），不再重放', async () => {
    const f = vi.fn(async (url: string) => url === api.REFRESH_PATH ? json(401, envelope(2009, 'RETRY_NEVER')) : json(401, envelope(2009, 'RETRY_NEVER')))
    vi.stubGlobal('fetch', f)
    const e = await withSession(() => api.listOrders('login').catch((x: unknown) => x)) as api.ApiError
    expect(e.envelope?.errCode).toBe(2009)
    expect(f.mock.calls.map((c) => c[0])).toEqual(['/api/v1/orders?limit=500', api.REFRESH_PATH])
  })

  it('刷新得 9003：抛 9003，不当成登出', async () => {
    vi.stubGlobal('fetch', vi.fn(async (url: string) => url === api.REFRESH_PATH ? json(503, envelope(9003, 'RETRY_BACKOFF')) : json(401, envelope(2009, 'RETRY_NEVER'))))
    const e = await withSession(() => api.listOrders('login').catch((x: unknown) => x)) as api.ApiError
    expect(e.envelope?.errCode).toBe(9003)
  })

  it('重放后还是 2009：只重放一次，抛出', async () => {
    const f = vi.fn(async (url: string) => url === api.REFRESH_PATH ? json(200, granted('fresh')) : json(401, envelope(2009, 'RETRY_NEVER')))
    vi.stubGlobal('fetch', f)
    const e = await withSession(() => api.listOrders('login').catch((x: unknown) => x)) as api.ApiError
    expect(e.envelope?.errCode).toBe(2009)
    expect(f.mock.calls.map((c) => c[0])).toEqual(['/api/v1/orders?limit=500', api.REFRESH_PATH, '/api/v1/orders?limit=500'])
  })

  const orderInput = { clientOrderId: 'c-1', symbol: 'BTC_USDT', side: 'SIDE_BUY' as const, type: 'ORDER_TYPE_LIMIT' as const, tif: 'TIME_IN_FORCE_GTC' as const, price: 100n, qty: 1n, priceScale: 0, qtyScale: 0 }

  it('带 client_order_id 的下单：刷新后用同一个 client_order_id 重放一次', async () => {
    const bodies: unknown[] = []
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url === api.REFRESH_PATH) return json(200, granted('fresh'))
      bodies.push(init?.body)
      return (init?.headers as Record<string, string>)['Authorization'] === 'Bearer fresh'
        ? json(202, { exch_order_id: '7', client_order_id: 'c-1' })
        : json(401, envelope(2009, 'RETRY_NEVER'))
    }))
    const r = await withSession(() => api.placeOrder('login', orderInput))
    expect(r.exchOrderId).toBe(7n)
    expect(bodies).toHaveLength(2)
    expect(bodies[1]).toBe(bodies[0])
  })

  it('既不是 GET 也没有幂等凭据的写请求不自动重放：刷新后抛「请重试」，不是 2009（不登出）', async () => {
    const f = vi.fn(async (url: string) => url === api.REFRESH_PATH ? json(200, granted('fresh')) : json(401, envelope(2009, 'RETRY_NEVER')))
    vi.stubGlobal('fetch', f)
    const e = await withSession(() => api.cancelOrder('login', 5n).catch((x: unknown) => x)) as api.ApiError
    expect(e).toBeInstanceOf(api.ApiError)
    expect(e.envelope).toBeNull()
    expect(f.mock.calls).toHaveLength(2) // 被拒一次 + 刷新，没有第二次 DELETE
    const s = await import('./session')
    s.saveSession({ token: 'login', username: 'alpha' })
    expect(s.currentToken('login')).toBe('login')
    s.resetSessionForTest()
  })

  it('退出途中的 2009 不触发刷新', async () => {
    const f = vi.fn(async () => json(401, envelope(2009, 'RETRY_NEVER')))
    vi.stubGlobal('fetch', f)
    const s = await import('./session')
    s.saveSession({ token: 'login', username: 'alpha' })
    s.markLogoutPending()
    const e = await api.listOrders('login').catch((x: unknown) => x) as api.ApiError
    expect(e.envelope?.errCode).toBe(2009)
    expect(f).toHaveBeenCalledTimes(1)
    s.resetSessionForTest()
  })

  it('403/2015（权限范围不足）不触发刷新也不重放：只发一次请求，原样抛出', async () => {
    const f = vi.fn<typeof fetch>(async () => json(403, envelope(2015, 'RETRY_NEVER', '当前账户没有此操作的权限')))
    vi.stubGlobal('fetch', f)
    const s = await import('./session')
    s.saveSession({ token: 'login', username: 'alpha' })
    const e = await api.listOrders('login').catch((x: unknown) => x) as api.ApiError
    expect(e.status).toBe(403)
    expect(e.envelope?.errCode).toBe(2015)
    expect(api.isScopeDenied(e)).toBe(true)
    expect(api.isScopeDenied(new api.ApiError(401, e.envelope && { ...e.envelope, errCode: 2009 }, 'x'))).toBe(false)
    expect(f).toHaveBeenCalledTimes(1) // 没有 /api/v1/auth/refresh，也没有重放
    expect(f.mock.calls.some(([url]) => url === api.REFRESH_PATH)).toBe(false)
    expect(s.currentToken('login')).toBe('login') // 会话保持
    s.resetSessionForTest()
  })

  it('认证端点自己的 2009 不触发刷新（登录、退出）', async () => {
    const f = stubFetch(401, envelope(2009, 'RETRY_NEVER'))
    await expect(api.logout('login')).rejects.toBeInstanceOf(api.ApiError)
    expect(f).toHaveBeenCalledTimes(1)
  })

  it('logout 可以不带令牌（刷新页面后只剩 cookie）', async () => {
    const f = stubFetch(200, {})
    await api.logout()
    expect(lastCall(f).init.headers).not.toHaveProperty('Authorization')
    expect(lastCall(f).init.credentials).toBe('same-origin')
  })

  it('tokenForLogin：新鲜就同步返回；快到期先刷新；denied 返回 null；暂时不可知 reject', async () => {
    const s = await import('./session')
    s.saveSession({ token: 'login', username: 'alpha' }, 180)
    expect(api.tokenForLogin('login')).toBe('login')
    vi.useFakeTimers()
    try {
      s.saveSession({ token: 'login', username: 'alpha' }, 180)
      vi.setSystemTime(Date.now() + 160_000)
      stubFetch(200, granted('fresh'))
      expect(await api.tokenForLogin('login')).toBe('fresh')
      s.saveSession({ token: 'login', username: 'alpha' }, 180)
      vi.setSystemTime(Date.now() + 160_000)
      stubFetch(401, envelope(2009, 'RETRY_NEVER'))
      expect(await api.tokenForLogin('login')).toBeNull()
      s.saveSession({ token: 'login', username: 'alpha' }, 180)
      vi.setSystemTime(Date.now() + 160_000)
      stubFetch(503, envelope(9003, 'RETRY_BACKOFF'))
      await expect(api.tokenForLogin('login') as Promise<unknown>).rejects.toBeInstanceOf(api.ApiError)
    } finally {
      vi.useRealTimers()
      s.resetSessionForTest()
    }
  })
})
