// @vitest-environment jsdom
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { useEffect, useLayoutEffect } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { WsFrame } from '../../api/types'
import type { StreamListener } from '../../app/streams/hub'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { ToastProvider } from '../../shared/ui'
import { sym } from '../../test/fixtures'
import { BTC, balanceWire, orderRow, positionsWire, riskParamsWire } from './fixtures/tradeFixtures'
import { TradeDataProvider, envelopeMessage, useTradeData, type TradeData } from './tradeData'

const getBalance = vi.fn()
const getPositions = vi.fn()
const getRiskParams = vi.fn()
const queryOrders = vi.fn()
vi.mock('../../api/accountRead', async (orig) => ({
  ...(await orig<typeof import('../../api/accountRead')>()),
  getBalance: (...a: unknown[]) => getBalance(...a) as unknown,
  getPositions: (...a: unknown[]) => getPositions(...a) as unknown,
}))
vi.mock('../../api/riskParams', async (orig) => ({ ...(await orig<typeof import('../../api/riskParams')>()), getRiskParams: (...a: unknown[]) => getRiskParams(...a) as unknown }))
vi.mock('../../api/orders', async (orig) => ({ ...(await orig<typeof import('../../api/orders')>()), queryOrders: (...a: unknown[]) => queryOrders(...a) as unknown }))
vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ authLost: vi.fn() }) }))
let token: string | null = 'tok-1'
vi.mock('../../app/account/CurrentAccount', () => ({ useCurrentAccount: () => (token === null ? null : { key: 'login', name: null, token }) }))
// 私有流替身：记下每次订阅的频道与监听器，测试里手动推帧
interface Sub { channels: readonly string[]; listener: StreamListener }
let subs: Sub[] = []
vi.mock('../../app/streams/Streams', async () => {
  const { useRef } = await import('react')
  return {
    usePrivateStream: () => ({ status: 'connected', subscribe: () => ({ close: () => undefined, setChannels: () => undefined }) }),
    useChannels: (_s: unknown, channels: readonly string[], listener: StreamListener) => {
      const ref = useRef<Sub>({ channels, listener })
      ref.current.channels = channels
      ref.current.listener = listener
      if (!subs.includes(ref.current)) subs.push(ref.current)
    },
  }
})
const privateSub = () => subs.find((s) => s.channels.includes('orders'))
const accountSub = () => subs.find((s) => s.channels.includes('account'))

let latest: TradeData | null = null
function Probe() {
  const d = useTradeData()
  useEffect(() => { latest = d })
  return <p data-testid="n">{d.balance.data?.acctSeq.toString() ?? 'none'}</p>
}
const mount = () => render(<ToastProvider><TradeDataProvider sym={sym('BTC_USDT')} symbols={[sym('BTC_USDT'), sym('ETH_USDT')]}><Probe /></TradeDataProvider></ToastProvider>)

const env = (code: number) => ({ errCode: code, errMsg: '原文', retry: 'RETRY_NEVER' as const, retryAfterMs: 0n, requestId: 'r' })
const notEnabled = () => new ApiError(404, env(1017), 'x')
const fillFrame = (symbol = 'BTC_USDT') => ({ kind: 'fill' as const, fill: { tradeId: 1n, exchOrderId: 3n, symbol, side: 'SIDE_BUY' as const, price: 6500000000n, qty: 100000000n, role: 'LIQUIDITY_MAKER' as const, tsNs: 1n } })

beforeEach(async () => {
  subs = []
  latest = null
  token = 'tok-1'
  resetCapabilitiesForTest()
  const { balanceFromWire, positionsFromWire } = await import('../../api/accountRead')
  const { riskParamsFromWire } = await import('../../api/riskParams')
  getBalance.mockResolvedValue(balanceFromWire(balanceWire()))
  getPositions.mockResolvedValue(positionsFromWire(positionsWire()))
  getRiskParams.mockResolvedValue(riskParamsFromWire(riskParamsWire()))
  queryOrders.mockResolvedValue([orderRow(3n)])
})
afterEach(() => {
  cleanup()
  vi.useRealTimers()
})

describe('TradeDataProvider reads', () => {
  it('logged out: nothing is fetched and nothing is subscribed', () => {
    token = null
    mount()
    expect(getBalance).not.toHaveBeenCalled()
    expect(queryOrders).not.toHaveBeenCalled()
    expect(subs.every((s) => s.channels.length === 0)).toBe(true)
  })

  it('logged in: reads the account, the risk parameters for this contract and the open orders for this contract', async () => {
    mount()
    await waitFor(() => expect(screen.getByTestId('n').textContent).toBe('88'))
    expect(getRiskParams).toHaveBeenCalledWith('tok-1', 'BTC_USDT')
    expect(queryOrders).toHaveBeenCalledWith('tok-1', { status: 'open', symbol: 'BTC_USDT' })
    await waitFor(() => expect(latest?.openOrders.data).toHaveLength(1))
  })

  it('does not expose the previous account capability during a switch', async () => {
    const { riskParamsFromWire } = await import('../../api/riskParams')
    const raw = riskParamsWire()
    const item = (raw['items'] as Record<string, unknown>[])[0]
    if (item === undefined) throw new Error('Missing BTC fixture')
    item['market_order'] = { enabled: true, protection_band_bps: 150, min_qty: '0.00500000', max_qty: '0.50000000', qty_step: '0.00500000' }
    getRiskParams.mockResolvedValueOnce(riskParamsFromWire(raw))
    const observations: { token: string | null; market: boolean }[] = []
    function MarketProbe() {
      const context = useTradeData()
      useLayoutEffect(() => {
        observations.push({ token: context.token, market: context.riskParams.data?.items[0]?.marketOrder !== undefined })
      })
      return null
    }
    const view = () => <ToastProvider><TradeDataProvider sym={BTC} symbols={[BTC]}><MarketProbe /></TradeDataProvider></ToastProvider>
    const { rerender } = render(view())
    await waitFor(() => expect(observations).toContainEqual({ token: 'tok-1', market: true }))
    token = 'tok-2'
    rerender(view())
    await waitFor(() => expect(getRiskParams).toHaveBeenCalledWith('tok-2', 'BTC_USDT'))
    expect(observations).toContainEqual({ token: 'tok-2', market: false })
    expect(observations).not.toContainEqual({ token: 'tok-2', market: true })
  })

  it('the account and positions channels are subscribed only once the account endpoints turned out to exist', async () => {
    getBalance.mockRejectedValue(notEnabled())
    getPositions.mockRejectedValue(notEnabled())
    mount()
    await waitFor(() => expect(latest?.balance.state.kind).toBe('unavailable'))
    expect(accountSub()?.channels ?? []).toEqual([])
    cleanup()
    subs = []
    resetCapabilitiesForTest()
    getBalance.mockReset()
    getPositions.mockReset()
    const { balanceFromWire, positionsFromWire } = await import('../../api/accountRead')
    getBalance.mockResolvedValue(balanceFromWire(balanceWire()))
    getPositions.mockResolvedValue(positionsFromWire(positionsWire()))
    mount()
    await waitFor(() => expect(accountSub()?.channels).toEqual(['account', 'positions']))
  })
})

it('keeps the active contract rejection when an earlier contract answers late', async () => {
  const symbols = [sym('BTC_USDT'), sym('ETH_USDT')]
  const view = (symbol: string) => (
    <ToastProvider><TradeDataProvider sym={sym(symbol)} symbols={symbols}><Probe /></TradeDataProvider></ToastProvider>
  )
  const { rerender } = render(view('BTC_USDT'))
  await waitFor(() => expect(latest?.openOrders.data).toHaveLength(1))
  const reportBTC = latest?.reportRejection
  rerender(view('ETH_USDT'))
  await waitFor(() => expect(queryOrders).toHaveBeenCalledWith('tok-1', { status: 'open', symbol: 'ETH_USDT' }))
  act(() => latest?.reportRejection('eth-reject'))
  act(() => reportBTC?.('btc-reject'))
  expect(latest?.latestRejection?.clientOrderId).toBe('eth-reject')
})

describe('TradeDataProvider frames', () => {
  const accountFrame = (acctSeq: string, free: string, extra: Record<string, unknown> = {}) => {
    const data = balanceWire()
    data['acct_seq'] = acctSeq
    ;((data['risk'] as Record<string, unknown>[])[0] as Record<string, unknown>)['free'] = free
    return { channel: 'account', type: 'update', seq: '5', data: { ...data, ...extra } }
  }

  it('account frames replace the view; an older frame is dropped, an equal one (mark price refresh) is taken', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('90', '111.000000')))
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(111000000n)
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('89', '222.000000')))
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(111000000n)
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('90', '333.000000')))
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(333000000n)
  })

  it('a frame without risk (valuation error) keeps the last risk instead of blanking it', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    const f = accountFrame('91', '1.000000')
    delete (f.data as Record<string, unknown>)['risk']
    delete (f.data as Record<string, unknown>)['assets']
    await act(async () => accountSub()?.listener.onRaw?.(f))
    expect(latest?.balance.data?.acctSeq).toBe(91n)
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(249000000n)
  })

  it('a snapshot that arrives after a newer pushed frame does not overwrite it (reconnect re-read in flight)', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    await waitFor(() => expect(latest?.balance.data?.acctSeq).toBe(88n))
    const { balanceFromWire } = await import('../../api/accountRead')
    let release: (v: unknown) => void = () => undefined
    getBalance.mockReturnValueOnce(new Promise((r) => { release = r }))
    act(() => accountSub()?.listener.onOpen?.({ reconnect: true }))
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('95', '555.000000')))
    expect(latest?.balance.data?.acctSeq).toBe(95n)
    await act(async () => release(balanceFromWire(balanceWire()))) // 在途的快照是 acct_seq 88
    expect(latest?.balance.data?.acctSeq).toBe(95n)
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(555000000n)
  })

  it('a newer incarnation wins over a higher acct_seq of the old one; the same for positions', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    await waitFor(() => expect(latest?.balance.data?.acctSeq).toBe(88n))
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('3', '7.000000', { incarnation: '2' })))
    expect(latest?.balance.data?.incarnation).toBe(2n)
    expect(latest?.balance.data?.acctSeq).toBe(3n)
    await act(async () => accountSub()?.listener.onRaw?.(accountFrame('99', '8.000000', { incarnation: '1' })))
    expect(latest?.balance.data?.incarnation).toBe(2n)
    const p = positionsWire()
    p['incarnation'] = '2'
    p['acct_seq'] = '1'
    await act(async () => accountSub()?.listener.onRaw?.({ channel: 'positions', type: 'update', seq: '2', data: p }))
    expect(latest?.positions.data?.incarnation).toBe(2n)
  })

  it('a resync frame replaces unconditionally, even with an older incarnation or a lower acct_seq', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    await waitFor(() => expect(latest?.balance.data?.acctSeq).toBe(88n))
    const resync = accountFrame('2', '9.000000')
    resync.type = 'resync'
    await act(async () => accountSub()?.listener.onRaw?.(resync))
    expect(latest?.balance.data?.acctSeq).toBe(2n)
    expect(latest?.balance.data?.risk[0]?.free.value).toBe(9000000n)
    const p = positionsWire()
    p['acct_seq'] = '1'
    await act(async () => accountSub()?.listener.onRaw?.({ channel: 'positions', type: 'resync', seq: '4', data: p }))
    expect(latest?.positions.data?.acctSeq).toBe(1n)
  })

  it('a positions frame replaces the positions; an undecodable frame falls back to a re-read', async () => {
    mount()
    await waitFor(() => expect(accountSub()).toBeTruthy())
    const p = positionsWire()
    p['acct_seq'] = '20'
    await act(async () => accountSub()?.listener.onRaw?.({ channel: 'positions', type: 'update', seq: '2', data: p }))
    expect(latest?.positions.data?.acctSeq).toBe(20n)
    const calls = getBalance.mock.calls.length
    await act(async () => accountSub()?.listener.onRaw?.({ channel: 'account', type: 'update', seq: '3', data: { nonsense: true } }))
    await waitFor(() => expect(getBalance.mock.calls.length).toBeGreaterThan(calls))
  })

  it('frames on orders and fills only trigger a coalesced re-read; the list is whatever the query says', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    vi.useFakeTimers()
    const before = latest?.activity ?? 0
    for (let i = 0; i < 20; i++) act(() => privateSub()?.listener.onFrame?.(fillFrame()))
    await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    expect(queryOrders).toHaveBeenCalledTimes(2)
    expect(latest?.activity).toBe(before + 1)
  })

  it('frames that never stop still re-read the open orders at least once a second', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    vi.useFakeTimers()
    // a market maker's account: one order frame every 25 ms, never a quiet gap of 150 ms
    for (let i = 0; i < 120; i++) { // 3 s of continuous frames
      act(() => privateSub()?.listener.onFrame?.(fillFrame()))
      await act(async () => { await vi.advanceTimersByTimeAsync(25) })
    }
    expect(queryOrders.mock.calls.length - 1).toBeGreaterThanOrEqual(3)
    expect(queryOrders.mock.calls.length - 1).toBeLessThanOrEqual(5) // coalesced, not one read per frame
  })

  it('refreshes history on the resync marker without waiting for live events to stop', async () => {
    mount()
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    vi.useFakeTimers()
    await act(async () => {
      privateSub()?.listener.onFrame?.({ kind: 'resyncRequired', channel: 'orders', seq: 1n })
      for (let i = 0; i < 10; i++) {
        privateSub()?.listener.onFrame?.(fillFrame())
        await vi.advanceTimersByTimeAsync(25)
      }
    })
    expect(queryOrders).toHaveBeenCalledTimes(2)
  })

  it('a reconnect re-reads everything; the first open does not', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    act(() => privateSub()?.listener.onOpen?.({ reconnect: false }))
    expect(queryOrders).toHaveBeenCalledTimes(1)
    act(() => privateSub()?.listener.onOpen?.({ reconnect: true }))
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(2))
  })
})

describe('TradeDataProvider feedback', () => {
  const envelope = (code: number) => ({ errCode: code, errMsg: '服务端原文', retry: 'RETRY_NEVER' as const, retryAfterMs: 0n, requestId: 'r' })
  const orderEvent = (body: unknown): WsFrame => ({ kind: 'order', event: { seqNo: 1n, tsNs: 1n, symbol: 'BTC_USDT', body: body as Extract<WsFrame, { kind: 'order' }>['event']['body'] } })

  it('a fill is announced with side, quantity, price and contract at the contract\'s precision', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    act(() => privateSub()?.listener.onFrame?.(fillFrame()))
    expect(await screen.findByText('Order filled')).toBeTruthy()
    expect(screen.getByText('Buy 1.00000000 @ 65000.00000 BTC_USDT')).toBeTruthy()
  })

  it('a rejected order, a rejected cancel and a send failure each get a distinct toast in site copy', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    act(() => privateSub()?.listener.onFrame?.(orderEvent({ case: 'orderRejected', value: { exchOrderId: 3n, clientOrderId: 'c', accountId: 5n, error: envelope(1013), duplicateOfExchOrderId: 0n, fingerprint: null } })))
    expect(await screen.findByText('Order rejected')).toBeTruthy()
    expect(screen.getByText(/does not match the minimum price increment/)).toBeTruthy()
    act(() => privateSub()?.listener.onFrame?.(orderEvent({ case: 'cancelRejected', value: { exchOrderId: 3n, accountId: 5n, error: envelope(1017) } })))
    expect(await screen.findByText('Cancel rejected')).toBeTruthy()
    act(() => privateSub()?.listener.onFrame?.({ kind: 'sendFailed', exchOrderId: 4n, clientOrderId: 'c4', envelope: envelope(9003) }))
    expect(await screen.findByText('Order did not reach matching')).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
  })

  it('private-stream error frames are toasts with the site copy, code and channel; 1004 on the optional channels is silent', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    const err = (channel: string | null, code: number): WsFrame => ({ kind: 'error', channel, envelope: envelope(code) })
    for (const ch of ['account', 'positions', 'platform']) act(() => privateSub()?.listener.onFrame?.(err(ch, 1004)))
    expect(screen.queryByText('Live connection error')).toBeNull()
    act(() => privateSub()?.listener.onFrame?.(err('positions', 9001)))
    expect((await screen.findAllByText('Live connection error')).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/\(9001 · positions\)/).length).toBeGreaterThan(0)
    // orders 频道上的 1004 不是可选频道的缺席：照常报
    act(() => privateSub()?.listener.onFrame?.(err('orders', 1004)))
    expect(screen.getAllByText(/\(1004 · orders\)/).length).toBeGreaterThan(0)
    expect(document.body.textContent).not.toContain('服务端原文')
  })

  it('a missing read permission (2015) and an undecodable frame are shown without server or decoder text, the latter triggers a re-read', async () => {
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    act(() => privateSub()?.listener.onScopeDenied?.())
    expect((await screen.findAllByText('No permission to read')).length).toBeGreaterThan(0)
    expect(screen.getAllByText(/not permitted to do that/).length).toBeGreaterThan(0)
    vi.useFakeTimers()
    act(() => privateSub()?.listener.onBadFrame?.(new Error('bid_price 应为字符串')))
    await act(async () => { await vi.advanceTimersByTimeAsync(200) })
    expect(document.body.textContent).not.toContain('bid_price')
    expect(queryOrders).toHaveBeenCalledTimes(2)
  })

  it('once logout has begun nothing is re-read: the token is being revoked and would only get 401', async () => {
    const { markLogoutPending, resetSessionForTest } = await import('../../api/session')
    mount()
    await waitFor(() => expect(privateSub()).toBeTruthy())
    await waitFor(() => expect(queryOrders).toHaveBeenCalledTimes(1))
    markLogoutPending()
    try {
      vi.useFakeTimers()
      act(() => privateSub()?.listener.onFrame?.(fillFrame()))
      act(() => privateSub()?.listener.onOpen?.({ reconnect: true }))
      await act(async () => { await vi.advanceTimersByTimeAsync(300) })
      expect(queryOrders).toHaveBeenCalledTimes(1)
      expect(getBalance).toHaveBeenCalledTimes(1)
    } finally {
      resetSessionForTest()
    }
  })

  it('an unknown code falls back to the generic copy, never the server text', () => {
    expect(envelopeMessage(envelope(7777))).not.toContain('服务端原文')
    expect(envelopeMessage(envelope(7777)).length).toBeGreaterThan(0)
  })
})

describe('TradeDataProvider fill-order intent', () => {
  it('every fillOrder is a new intent, even with identical content', async () => {
    mount()
    await waitFor(() => expect(latest).not.toBeNull())
    const i = { symbol: 'BTC_USDT', side: 'SIDE_SELL' as const, price: '1', qty: '1', reduceOnly: true }
    act(() => latest?.fillOrder(i))
    expect(latest?.intent?.seq).toBe(1)
    act(() => latest?.fillOrder(i))
    expect(latest?.intent?.seq).toBe(2)
    expect(BTC.symbol).toBe('BTC_USDT')
  })
})
