// @vitest-environment jsdom
import { act, cleanup, renderHook, waitFor } from '@testing-library/react'
import { useState } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import * as api from '../../api'
import type { ReactNode } from 'react'
import { i18n } from '../../shared/i18n'
import { StreamsProvider, useChannels, usePrivateStream } from './Streams'
import { describeError, useLive as useMarketLive } from './useLive'

// REST and the socket are transport boundaries; the hook and decoder remain real.
vi.mock('../../api', async (original) => ({
  ...await original<typeof import('../../api')>(),
  getKlines: vi.fn(async () => []),
  checkSession: vi.fn(async () => {}),
  refreshNow: vi.fn(),
}))
// The hook takes its two connections from the stream contexts: every case renders it under the provider,
// with the same token and the same lost-login callback the hook itself gets.
// useLive 只管公共行情；私有连接的生命周期（登录、续期、握手被拒）归 Streams.tsx，这些用例要有一个私有流订阅者才会连上：
// 这里用与交易包同样的订阅（orders、fills），并把 2015 的提示并进 error，和原来 useLive 给出的结果一样。
function useLive(token: string, symbol: string, onAuthLost: () => void) {
  const live = useMarketLive(token, symbol, onAuthLost)
  const [denied, setDenied] = useState(false)
  useChannels(usePrivateStream(), ['orders', 'fills'], { onScopeDenied: () => setDenied(true) })
  return { ...live, error: denied ? i18n.t('live.scopeDenied') : live.error }
}

function renderLive(token: string, symbol: string, onAuthLost: () => void) {
  // rerender() without props keeps the symbol, as a plain re-render did before
  return renderHook((props: { symbol: string } | undefined) => useLive(token, props?.symbol ?? symbol, onAuthLost), {
    initialProps: { symbol },
    wrapper: ({ children }: { children: ReactNode }) => <StreamsProvider token={token} onAuthLost={onAuthLost}>{children}</StreamsProvider>,
  })
}
class Socket {
  static all: Socket[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  sent: unknown[] = []
  url: string
  constructor(url: string) { this.url = url; Socket.all.push(this) }
  send(s: string) { this.sent.push(JSON.parse(s)) }
  close() {}
  push(data: unknown) { this.onmessage?.({ data: JSON.stringify(data) }) }
}
beforeEach(() => {
  Socket.all = []
  vi.stubGlobal('WebSocket', Socket)
  vi.mocked(api.getKlines).mockResolvedValue([])
  vi.mocked(api.checkSession).mockResolvedValue(undefined)
  vi.mocked(api.refreshNow).mockReset()
})
afterEach(() => { cleanup(); vi.unstubAllGlobals(); vi.clearAllMocks() })

describe('TOB live projection', () => {
  it('retains exact quantities, sequence and time and resets the current symbol subscription', async () => {
    const { result, rerender } = renderLive('token', 'BTC_USDT', () => {})
    const ws = Socket.all[0]!
    const data = { symbol: 'BTC_USDT', bid_price: '65123.45000', bid_qty: '90071992.54740993', ask_price: '0.00000', ask_qty: '0.00000000', depth_seq: '9007199254740995', ts_ns: '1760000000000001000' }
    await act(async () => { ws.onopen?.({}); ws.push({ channel: 'tob.BTC_USDT', type: 'tob', data }) })
    expect(result.current.tob).toEqual({ symbol: 'BTC_USDT', bidPrice: 6512345000n, bidQty: 9007199254740993n, askPrice: 0n, askQty: 0n, depthSeq: 9007199254740995n, tsNs: 1760000000000001000n })
    rerender({ symbol: 'ETH_USDT' })
    expect(result.current.tob).toBeNull()
    expect(ws.sent.slice(1)).toEqual([
      { op: 'unsubscribe', channels: ['depth.BTC_USDT', 'trades.BTC_USDT', 'tob.BTC_USDT'] },
      { op: 'subscribe', channels: ['depth.ETH_USDT', 'trades.ETH_USDT', 'tob.ETH_USDT'] },
    ])
    await act(async () => ws.push({ channel: 'tob.BTC_USDT', type: 'tob', data }))
    expect(result.current.tob).toBeNull()
  })
  it('ignores a rejected old REST request after hook cleanup', async () => {
    let reject: (e: Error) => void = () => {}
    vi.mocked(api.getKlines).mockReturnValue(new Promise((_, fail) => { reject = fail }))
    const authLost = vi.fn()
    const { unmount } = renderLive('token', 'BTC_USDT', authLost)
    const ws = Socket.all[0]!
    unmount()
    await act(async () => reject(new api.ApiError(401, { errCode: 2009, errMsg: 'Expired', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' }, 'Expired')))
    expect(authLost).not.toHaveBeenCalled()
    expect([ws.onopen, ws.onmessage, ws.onclose, ws.onerror]).toEqual([null, null, null, null])
  })
  it('discards a late old-symbol kline response while showing the current symbol data', async () => {
    let resolve: (ks: Awaited<ReturnType<typeof api.getKlines>>) => void = () => {}
    const pending = new Promise<Awaited<ReturnType<typeof api.getKlines>>>((done) => { resolve = done })
    vi.mocked(api.getKlines).mockImplementation((symbol) => symbol === 'BTC_USDT' ? pending : Promise.resolve([]))
    const { result, rerender } = renderLive('token', 'BTC_USDT', () => {})
    rerender({ symbol: 'ETH_USDT' })
    await act(async () => resolve([{ openTimeNs: 1000000000n, open: 10n, high: 10n, low: 10n, close: 10n, volume: 1n, quoteVolume: 100n, tradeCount: 1n }]))
    await act(async () => {})
    expect(result.current.lastPrice).toBeNull()
  })
})

describe('last price', () => {
  const tradeFrame = (price: string) => ({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '12', ts_ns: '1', symbol: 'BTC_USDT', trade: { trade_id: '2', price, qty: '0.00000001', taker_side: 'SIDE_BUY' } } })
  const candle = { openTimeNs: 1792737120000000000n, open: 1n, high: 1n, low: 1n, close: 6512450000n, volume: 1n, quoteVolume: 1n, tradeCount: 1n }
  it('starts from the last 1-minute close, then follows trade frames; a trade never triggers another candle fetch', async () => {
    vi.mocked(api.getKlines).mockResolvedValue([candle])
    const { result } = renderLive('token', 'BTC_USDT', () => {})
    const ws = Socket.all[0]!
    await act(async () => { ws.onopen?.({}) })
    await waitFor(() => expect(result.current.lastPrice).toBe(6512450000n))
    expect(api.getKlines).toHaveBeenCalledWith('BTC_USDT', '1m', { limit: 1 })
    vi.mocked(api.getKlines).mockClear()
    await act(async () => { ws.push(tradeFrame('65127.77000')) })
    expect(result.current.lastPrice).toBe(6512777000n)
    await act(async () => { await new Promise((r) => setTimeout(r, 400)) })
    expect(api.getKlines).not.toHaveBeenCalled()
  })
})

describe('two connections (MDS plan M3)', () => {
  it('takes market data from the public gateway path while the private connection (owned by the stream context) is subscribed by its own page code, showing the worse status', async () => {
    const { result } = renderLive('tok en', 'BTC_USDT', () => {})
    const [market, priv] = Socket.all
    expect(Socket.all).toHaveLength(2)
    expect(market!.url).toMatch(/\/api\/v1\/market\/ws$/)
    expect(priv!.url).toMatch(/\/api\/v1\/ws$/)
    await act(async () => { market!.onopen?.({}) })
    expect(market!.sent).toEqual([{ op: 'subscribe', channels: ['depth.BTC_USDT', 'trades.BTC_USDT', 'tob.BTC_USDT'] }])
    expect(result.current.status).toBe('connecting') // the private connection is not up yet
    await act(async () => { priv!.onopen?.({}) })
    expect(priv!.sent).toEqual([{ op: 'login', req_id: 'login', token: 'tok en' }])
    expect(result.current.status).toBe('connecting')
    await act(async () => priv!.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } }))
    expect(priv!.sent[1]).toEqual({ op: 'subscribe', channels: ['orders', 'fills'] })
    expect(result.current.status).toBe('connected')
    vi.useFakeTimers()
    try {
      await act(async () => { market!.onclose?.({}) })
      expect(result.current.status).toBe('reconnecting')
    } finally {
      vi.useRealTimers()
    }
  })
})

describe('private login failure', () => {
  const granted = { ok: true as const, token: 'fresh', accessExpiresAt: '2030-01-01T00:00:00Z', expiresInS: 180 }
  const failure = (code: number) => ({ ok: false as const, denied: code === 2009, error: new api.ApiError(code === 2009 ? 401 : 503, { errCode: code, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' }, String(code)) })
  const rejectLogin = (priv: Socket) => priv.push({ type: 'error', op: 'login', req_id: 'login', err_code: 2009 })

  it('refreshes once; when the refresh is refused too it reports lost authentication once and stops the private connection', async () => {
    vi.mocked(api.refreshNow).mockResolvedValue(failure(2009))
    const lost = vi.fn()
    renderLive('bad-token', 'BTC_USDT', lost)
    const priv = Socket.all[1]!
    await act(async () => priv.onopen?.({}))
    expect(priv.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'bad-token' })
    await act(async () => rejectLogin(priv))
    expect(api.refreshNow).toHaveBeenCalledTimes(1)
    expect(lost).toHaveBeenCalledTimes(1)
    expect(priv.onclose).toBeNull()
  })

  it('reconnects after a successful refresh, and gives up when the new login is refused too', async () => {
    vi.mocked(api.refreshNow).mockResolvedValue(granted)
    const lost = vi.fn()
    renderLive('login', 'BTC_USDT', lost)
    const priv = Socket.all[1]!
    await act(async () => priv.onopen?.({}))
    await act(async () => rejectLogin(priv))
    expect(lost).not.toHaveBeenCalled()
    await waitFor(() => expect(Socket.all).toHaveLength(3))
    const again = Socket.all[2]!
    await act(async () => again.onopen?.({}))
    await act(async () => rejectLogin(again))
    expect(lost).toHaveBeenCalledTimes(1)
    expect(api.refreshNow).toHaveBeenCalledTimes(1)
  })

  it('2015 on the login frame: shows the permission message, does not refresh, does not log out, stops the private connection', async () => {
    const lost = vi.fn()
    const { result } = renderLive('login', 'BTC_USDT', lost)
    const priv = Socket.all[1]!
    await act(async () => priv.onopen?.({}))
    await act(async () => priv.push({ type: 'error', op: 'login', req_id: 'login', err_code: 2015 }))
    expect(api.refreshNow).not.toHaveBeenCalled()
    expect(lost).not.toHaveBeenCalled()
    expect(result.current.error).toContain('not permitted to do that')
    expect(priv.onclose).toBeNull()
    expect(Socket.all).toHaveLength(2)
  })

  it('does not log out while the refresh is only unknowable (9003): it backs off and tries again', async () => {
    vi.mocked(api.refreshNow).mockResolvedValueOnce(failure(9003)).mockResolvedValue(granted)
    const lost = vi.fn()
    renderLive('login', 'BTC_USDT', lost)
    const priv = Socket.all[1]!
    await act(async () => priv.onopen?.({}))
    await act(async () => rejectLogin(priv))
    expect(lost).not.toHaveBeenCalled()
    await waitFor(() => expect(Socket.all).toHaveLength(3), { timeout: 4000 })
    expect(api.refreshNow).toHaveBeenCalledTimes(2)
    expect(lost).not.toHaveBeenCalled()
  })

  it('reconnecting after idle logs in with a refreshed token, and a refresh that cannot be answered is a lost connection, not a logout', async () => {
    const session = await import('../../api/session')
    vi.useFakeTimers()
    try {
      session.saveSession({ token: 'login', username: 'alpha' }, 180)
      const lost = vi.fn()
      renderLive('login', 'BTC_USDT', lost)
      vi.setSystemTime(Date.now() + 600_000) // idle past the access lifetime
      const priv = Socket.all[1]!
      vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ err_code: 9003, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '1000', request_id: 'r', data: null }), { status: 503 })))
      await act(async () => priv.onopen?.({}))
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(priv.sent).toEqual([]) // no login frame with a dead token
      expect(lost).not.toHaveBeenCalled()
      await act(async () => { await vi.advanceTimersByTimeAsync(2000) })
      expect(Socket.all.length).toBeGreaterThan(2) // backed off and reconnected
      vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ token: 'fresh', expires_at: '2030-01-01T00:00:00Z', session_expires_at: '2030-01-01T08:00:00Z', expires_in_s: 180 }), { status: 200 })))
      const next = Socket.all.at(-1)!
      await act(async () => next.onopen?.({}))
      await act(async () => { await vi.advanceTimersByTimeAsync(0) })
      expect(next.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'fresh' })
      expect(lost).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
      session.resetSessionForTest()
    }
  })
})

describe('request error descriptions', () => {
  it('retains plain transport error text for Error and non-Error rejections', () => {
    expect(describeError(new Error('Transport unavailable'))).toBe('Transport unavailable')
    expect(describeError('Transport unavailable')).toBe('Transport unavailable')
  })
})

describe('token renewal on the private connection (G1)', () => {
  it('takes the session frame without reconnecting either socket, and a reconnect uses the renewed token', async () => {
    const { saveSession, clearSession, currentToken } = await import('../../api/session')
    saveSession({ token: 'login', username: 'alpha' })
    const { rerender } = renderLive('login', 'BTC_USDT', () => {})
    const [, priv] = Socket.all
    await act(async () => { priv!.onopen?.({}); priv!.push({ type: 'ack', op: 'login', req_id: 'login', data: { account: '1', expires_at: '2030-01-01T00:00:00Z' } }); priv!.push({ type: 'session', token: 'renewed', expires_at: '2026-10-17T10:15:00Z', session_expires_at: '2026-10-17T18:00:00Z' }) })
    rerender()
    expect(Socket.all).toHaveLength(2)
    expect(currentToken('login')).toBe('renewed')
    expect(JSON.stringify({ ...sessionStorage })).not.toContain('renewed') // 令牌只在内存
    await act(async () => { priv!.onclose?.({}) })
    await waitFor(() => expect(Socket.all.length).toBeGreaterThan(2), { timeout: 5000 })
    const reconnected = Socket.all.at(-1)!
    expect(reconnected.url).toMatch(/\/api\/v1\/ws$/)
    await act(async () => reconnected.onopen?.({}))
    expect(reconnected.sent[0]).toEqual({ op: 'login', req_id: 'login', token: 'renewed' })
    clearSession()
  })
})

// E29: the browser reports a 401 handshake only as a close, the same as a lost network.
describe('private handshake refused (E29)', () => {
  const unauth = () => new api.ApiError(401, { errCode: 2009, errMsg: '未登录或会话已失效', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' }, '2009')
  it('asks REST once; on 2009 it stops reconnecting and reports the lost login', async () => {
    vi.mocked(api.checkSession).mockRejectedValue(unauth())
    const authLost = vi.fn()
    vi.useFakeTimers()
    try {
      renderLive('login', 'BTC_USDT', authLost)
      const [, priv] = Socket.all
      await act(async () => { priv!.onclose?.({}) }) // never opened: refused
      expect(api.checkSession).toHaveBeenCalledWith('login')
      expect(authLost).toHaveBeenCalledTimes(1)
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
      expect(Socket.all, 'no private reconnect after the login is lost').toHaveLength(2)
    } finally {
      vi.useRealTimers()
    }
  })
  it('a handshake probe answered 403/2015 stops reconnecting and shows the permission message without logging out', async () => {
    vi.mocked(api.checkSession).mockRejectedValue(new api.ApiError(403, { errCode: 2015, errMsg: 'x', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' }, '2015'))
    const authLost = vi.fn()
    vi.useFakeTimers()
    try {
      const { result } = renderLive('login', 'BTC_USDT', authLost)
      const [, priv] = Socket.all
      await act(async () => { priv!.onclose?.({}) })
      expect(authLost).not.toHaveBeenCalled()
      expect(result.current.error).toContain('not permitted to do that')
      await act(async () => { await vi.advanceTimersByTimeAsync(30_000) })
      expect(Socket.all).toHaveLength(2)
    } finally {
      vi.useRealTimers()
    }
  })
  it('keeps reconnecting when the check fails for a transient reason (network, gateway restart)', async () => {
    vi.mocked(api.checkSession).mockRejectedValue(new api.ApiError(0, null, '网络不可达：Failed to fetch'))
    const authLost = vi.fn()
    vi.useFakeTimers()
    try {
      const { result } = renderLive('login', 'BTC_USDT', authLost)
      const [, priv] = Socket.all
      await act(async () => { priv!.onclose?.({}) })
      expect(api.checkSession).toHaveBeenCalledTimes(1)
      await act(async () => { await vi.advanceTimersByTimeAsync(600) })
      expect(Socket.all, 'the private connection retries').toHaveLength(3)
      expect(authLost).not.toHaveBeenCalled()
      expect(result.current.status).toBe('reconnecting')
      expect(result.current.error).toBeNull() // the check is silent: no banner per retry
    } finally {
      vi.useRealTimers()
    }
  })
  it('ignores a check that comes back after the hook is gone', async () => {
    let reject: (e: Error) => void = () => {}
    vi.mocked(api.checkSession).mockReturnValue(new Promise((_, fail) => { reject = fail }))
    const authLost = vi.fn()
    vi.useFakeTimers()
    try {
      const { unmount } = renderLive('login', 'BTC_USDT', authLost)
      const [, priv] = Socket.all
      await act(async () => { priv!.onclose?.({}) })
      unmount()
      await act(async () => reject(unauth()))
      expect(authLost).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  })
  it('asks once while a check is still pending, however many handshakes fail', async () => {
    vi.mocked(api.checkSession).mockReturnValue(new Promise(() => {}))
    vi.useFakeTimers()
    try {
      renderLive('login', 'BTC_USDT', () => {})
      const [, priv] = Socket.all
      await act(async () => { priv!.onclose?.({}) })
      await act(async () => { await vi.advanceTimersByTimeAsync(500) })
      expect(Socket.all).toHaveLength(3)
      await act(async () => { Socket.all[2]!.onclose?.({}) })
      expect(api.checkSession).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })
  it('does not ask when an open connection drops (the next refused handshake will)', async () => {
    renderLive('login', 'BTC_USDT', () => {})
    const [, priv] = Socket.all
    vi.useFakeTimers()
    try {
      await act(async () => { priv!.onopen?.({}); priv!.onclose?.({}) })
      expect(api.checkSession).not.toHaveBeenCalled()
    } finally {
      vi.useRealTimers()
    }
  })
})
