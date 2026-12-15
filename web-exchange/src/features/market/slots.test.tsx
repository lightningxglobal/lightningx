// @vitest-environment jsdom
// 交易页里行情包的三格：K 线（周期切换、禁用与提示）、盘口（聚合步长、点价）、最近成交页签。数据层各有自己的规格，这里验证拼装。
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { MemoryRouter } from 'react-router'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { emptyBook, type Book } from '../../api/book'
import type { SymbolInfo } from '../../api/types'
import { StreamsProvider } from '../../app/streams/Streams'
import { LegacyLiveContext } from '../../app/trade/LegacyLive'
import { TradePageProvider, useTradePage } from '../../app/trade/TradePageContext'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetPrefsForTest } from '../../shared/prefs/prefs'
import { TooltipProvider } from '../../shared/ui'
import { initialDepth } from '../../app/streams/depthSync'
import type { Live } from '../../app/streams/useLive'
import { markIntervalUnsupported, resetUnsupportedForTest } from './useKlines'

vi.mock('../../app/session/SessionProvider', () => ({ useSession: () => ({ authLost: vi.fn() }) }))

const chartProps = vi.hoisted(() => ({ last: null as null | Record<string, unknown> }))
vi.mock('./Chart', () => ({ Chart: (p: Record<string, unknown>) => { chartProps.last = p; return <div data-testid="chart" data-key={String(p['datasetKey'])} data-count={(p['candles'] as unknown[]).length} /> } }))

import { BookSlot, ChartSlot, TickerSlot } from './slots'

class Socket {
  static all: Socket[] = []
  onopen: ((e: unknown) => void) | null = null
  onmessage: ((e: { data: unknown }) => void) | null = null
  onclose: ((e: unknown) => void) | null = null
  onerror: ((e: unknown) => void) | null = null
  constructor(readonly url: string) { Socket.all.push(this) }
  send() {}
  close() {}
}
const sym: SymbolInfo = { symbol: 'BTC_USDT', tradingState: 'TRADING', priceScale: 2, qtyScale: 3, tickSize: 1n, stepSize: 1n, minQty: 1n }
const wireK = (t: string) => ({ open_time_ns: `${t}000000000`, open: '1.00', high: '1.00', low: '1.00', close: '1.00', volume: '1.000', quote_volume: '0.00', trade_count: '1' })
let urls: string[]
let klineReply: (url: string) => Response

beforeEach(() => {
  Socket.all = []
  urls = []
  localStorage.clear()
  resetPrefsForTest()
  resetCapabilitiesForTest()
  resetUnsupportedForTest()
  chartProps.last = null
  klineReply = () => new Response(JSON.stringify([wireK('60'), wireK('120')]))
  vi.stubGlobal('WebSocket', Socket)
  vi.stubGlobal('fetch', vi.fn(async (url: string) => { urls.push(url); return klineReply(url) }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

const book = (): Book => ({ bids: new Map([[10_000n, 1_000n], [9_950n, 2_000n], [9_900n, 4_000n]]), asks: new Map([[10_010n, 3_000n], [10_090n, 5_000n]]) })
const live = (b: Book): Live => ({ status: 'connected', depth: { ...initialDepth(), book: b }, lastPrice: 10_005n, tob: null, error: null })
function Picked() { return <p data-testid="picked">{useTradePage().picked.price}</p> }

function page(ui: React.ReactNode, b: Book = book()) {
  return render(
    <StreamsProvider token={null} onAuthLost={() => undefined}>
      <TooltipProvider>
        <MemoryRouter>
          <LegacyLiveContext.Provider value={live(b)}>
            <TradePageProvider sym={sym} symbols={[sym]}>{ui}<Picked /></TradePageProvider>
          </LegacyLiveContext.Provider>
        </MemoryRouter>
      </TooltipProvider>
    </StreamsProvider>,
  )
}

describe('ChartSlot', () => {
  it('only requests chart executions while enabled and signed in, then hides a previous account result', async () => {
    klineReply = (url) => url.includes('/fills?')
      ? new Response(JSON.stringify([{ symbol: 'BTC_USDT', side: 'SIDE_BUY', trade_id: '2', exch_order_id: '3', price: '1.00', qty: '1.000', role: 'LIQUIDITY_MAKER', ts_ns: '1796860810000000000' }]))
      : new Response(JSON.stringify([wireK('1796860800'), wireK('1796860860')]))
    const { unmount } = page(<ChartSlot accountFills={{ token: 'first-account', activity: 0 }} />)
    await waitFor(() => expect(screen.getByTestId('chart').getAttribute('data-count')).toBe('2'))
    const toggle = screen.getByRole('switch', { name: 'My trades (B/S)' })
    expect(toggle.getAttribute('aria-checked')).toBe('false')
    expect(urls.some((url) => url.includes('/fills?'))).toBe(false)
    fireEvent.click(toggle)
    await waitFor(() => expect(chartProps.last?.['fills']).toMatchObject([{ exchOrderId: 3n }]))
    const requestUrl = new URL(urls.find((url) => url.includes('/fills?'))!, 'https://example.test')
    expect(requestUrl.searchParams.get('symbol')).toBe('BTC_USDT')
    expect(requestUrl.searchParams.get('start_time')).toBe('2026-12-10T00:00:00.000Z')
    expect(requestUrl.searchParams.get('end_time')).toBe('2026-12-10T00:02:00.000Z')
    fireEvent.click(toggle)
    expect(chartProps.last?.['fills']).toBeUndefined()
    fireEvent.click(toggle)
    await waitFor(() => expect(chartProps.last?.['fills']).toMatchObject([{ exchOrderId: 3n }]))
    unmount()
    page(<ChartSlot accountFills={{ token: null, activity: 0 }} />)
    expect((screen.getByRole('switch', { name: 'My trades (B/S)' }) as HTMLButtonElement).disabled).toBe(true)
    expect(chartProps.last?.['fills']).toBeUndefined()
  })

  it('validates indicator edits, applies enabled settings to the chart, and remembers them', async () => {
    const first = page(<ChartSlot />)
    fireEvent.click(screen.getByRole('button', { name: 'Indicators' }))
    fireEvent.click(screen.getByRole('checkbox', { name: 'MA' }))
    fireEvent.click(screen.getByRole('checkbox', { name: 'MACD' }))
    fireEvent.change(screen.getByLabelText('MA periods'), { target: { value: '5, 13, 21' } })
    fireEvent.change(screen.getByLabelText('MACD fast, slow, signal'), { target: { value: '26, 12, 9' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    expect(screen.getByText('Enter three periods with fast shorter than slow.')).toBeTruthy()
    expect(chartProps.last?.['indicatorSettings']).toMatchObject({ ma: { enabled: false } })
    fireEvent.change(screen.getByLabelText('MACD fast, slow, signal'), { target: { value: '8, 17, 6' } })
    fireEvent.click(screen.getByRole('button', { name: 'Apply' }))
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
    expect(chartProps.last?.['indicatorSettings']).toMatchObject({ ma: { enabled: true, periods: [5, 13, 21] }, macd: { enabled: true, periods: [8, 17, 6] } })
    first.unmount()
    resetPrefsForTest()
    page(<ChartSlot />)
    expect(chartProps.last?.['indicatorSettings']).toMatchObject({ ma: { enabled: true, periods: [5, 13, 21] } })
    fireEvent.click(screen.getByRole('button', { name: 'Indicators' }))
    fireEvent.change(screen.getByLabelText('MA periods'), { target: { value: '99' } })
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }))
    expect(chartProps.last?.['indicatorSettings']).toMatchObject({ ma: { enabled: true, periods: [5, 13, 21] } })
  })

  it('shows the six intervals, 1m selected by default, and feeds the chart the fetched candles', async () => {
    page(<ChartSlot />)
    expect(screen.getAllByRole('tab').map((t) => t.textContent)).toEqual(['1m', '5m', '15m', '1h', '4h', '1d'])
    expect(screen.getByRole('tab', { name: '1m' }).getAttribute('data-state')).toBe('active')
    await waitFor(() => expect(screen.getByTestId('chart').getAttribute('data-count')).toBe('2'))
    expect(screen.getByTestId('chart').getAttribute('data-key')).toBe('BTC_USDT/1m')
    expect(chartProps.last).toMatchObject({ priceScale: 2, qtyScale: 3, tickSize: 1n, loadingOlder: false })
    expect(typeof chartProps.last?.['onNeedOlder']).toBe('function') // 向左翻历史的入口接到了图表上
  })

  it('switching the interval fetches that interval, remembers it, and re-keys the chart dataset', async () => {
    page(<ChartSlot />)
    await waitFor(() => expect(screen.getByTestId('chart').getAttribute('data-count')).toBe('2'))
    fireEvent.mouseDown(screen.getByRole('tab', { name: '15m' }), { button: 0 })
    await waitFor(() => expect(urls.some((u) => u.includes('interval=15m'))).toBe(true))
    expect(screen.getByTestId('chart').getAttribute('data-key')).toBe('BTC_USDT/15m')
    expect(localStorage.getItem('matching.pref.klineInterval')).toBe('"15m"')
  })

  it('a deployment without 4h/1d: the two tabs are disabled with a calm note, the others still work, and nothing alerts', async () => {
    klineReply = (u) => (u.includes('interval=4h') ? new Response(JSON.stringify({ err_code: 1001, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 422 }) : new Response('[]'))
    localStorage.setItem('matching.pref.klineInterval', '"4h"')
    page(<ChartSlot />)
    await waitFor(() => expect(screen.getByRole('tab', { name: '4h' }).hasAttribute('disabled')).toBe(true))
    expect(screen.getByRole('tab', { name: '1h' }).getAttribute('data-state')).toBe('active') // 回退到 1h
    expect(screen.getByRole('tab', { name: '1d' }).hasAttribute('disabled')).toBe(false) // 只有被拒的那个被禁用
    expect(screen.getByRole('button', { name: /4-hour and 1-day candles are not available/ })).toBeTruthy()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('both public-only tabs are disabled once both are known to be unavailable', () => {
    markIntervalUnsupported('4h')
    markIntervalUnsupported('1d')
    page(<ChartSlot />)
    expect(screen.getByRole('tab', { name: '4h' }).hasAttribute('disabled')).toBe(true)
    expect(screen.getByRole('tab', { name: '1d' }).hasAttribute('disabled')).toBe(true)
  })

  it('an empty history says the contract has no trades yet; a failure says so without server text', async () => {
    klineReply = () => new Response('[]')
    const { unmount } = page(<ChartSlot />)
    expect(await screen.findByText('This contract has no trades yet, so there are no candles.')).toBeTruthy()
    unmount()
    klineReply = () => new Response(JSON.stringify({ err_code: 9003, err_msg: '服务端原文', retry: 'RETRY_BACKOFF', retry_after_ms: '200', request_id: 'r', data: null }), { status: 503 })
    page(<ChartSlot />)
    expect(await screen.findByText('Could not load candles; try again shortly')).toBeTruthy()
    expect(document.body.textContent).not.toContain('服务端原文')
  })
})

describe('TickerSlot daily change', () => {
  const dayMs = 86_400_000
  const ticker = { symbol: 'BTC_USDT', available: true, open: '47500.00', high: '51000.00', low: '47000.00', last: '50087.00',
    change: '2587.00', change_pct: '5.446315', volume: '3.000', quote_volume: '150261.00' }
  const dailyRequest = (today: number) => `interval=1d&end_time=${today}&limit=1`
  const closeAt = (ms: number, close: string, trade_count = '1') =>
    ({ ...wireK(String(ms / 1000)), close, trade_count })

  it('uses the previous UTC close and keeps the rolling high and low', async () => {
    const today = Math.floor(Date.now() / dayMs) * dayMs
    klineReply = (url) => new Response(JSON.stringify(
      url.includes(dailyRequest(today)) ? [closeAt(today - dayMs, '50427.21')]
        : url.includes('/ticker?') ? ticker : [],
    ))
    page(<TickerSlot />)
    expect(await screen.findByText('-0.67%')).toBeTruthy()
    expect(screen.getByText('Daily change (UTC)')).toBeTruthy()
    expect(screen.getByText('-340.21')).toBeTruthy()
    expect(screen.queryByText('+5.44%')).toBeNull()
    expect(screen.getByText('24h high')).toBeTruthy()
    expect(screen.getByText('51000.00')).toBeTruthy()
  })

  it('shows an unavailable daily change when yesterday has no observed close', async () => {
    const today = Math.floor(Date.now() / dayMs) * dayMs
    klineReply = (url) => new Response(JSON.stringify(
      url.includes(dailyRequest(today)) ? [closeAt(today - dayMs, '50427.21', '0')]
        : url.includes('/ticker?') ? ticker : [],
    ))
    page(<TickerSlot />)
    expect(await screen.findByText('50087.00')).toBeTruthy()
    await waitFor(() => expect(urls.some((url) => url.includes(dailyRequest(today)))).toBe(true))
    expect(screen.getByText('Daily change (UTC)').closest('.tk-chg')?.textContent).toBe('Daily change (UTC)—')
    expect(screen.queryByText('+5.44%')).toBeNull()
  })
})

describe('BookSlot', () => {
  it('shows asks above bids with running totals and the spread; clicking a price carries it to the order form', () => {
    page(<BookSlot />)
    const prices = [...document.querySelectorAll('.book-row .px')].map((e) => e.textContent)
    expect(prices).toEqual(['100.90', '100.10', '100.00', '99.50', '99.00'])
    expect(screen.getByText('Spread 0.10')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /99\.50/ }))
    expect(screen.getByTestId('picked').textContent).toBe('99.50')
  })

  it('the grouping selector offers multiples of the tick and regroups the book (bids round down, asks round up)', async () => {
    page(<BookSlot />)
    fireEvent.keyDown(screen.getByRole('combobox', { name: 'Price grouping step' }), { key: 'Enter' })
    expect((await screen.findAllByRole('option')).map((o) => o.textContent)).toEqual(['0.01', '0.10', '1.00', '10.00'])
    fireEvent.click(screen.getByRole('option', { name: '1.00' }))
    await waitFor(() => expect([...document.querySelectorAll('.book-row .px')].map((e) => e.textContent)).toEqual(['101.00', '100.00', '99.00']))
    // 99.50 与 99.00 合并成 99.00：量 2.000+4.000
    expect(document.querySelectorAll('.book-row.bid .qty')[1]?.textContent).toBe('6.000')
  })

  it('an empty book shows the empty state', () => {
    page(<BookSlot />, emptyBook())
    expect(screen.getByText('The order book is empty')).toBeTruthy()
  })

  it('subscribes to liquidations only on its tab and starts a fresh list when returning', async () => {
    page(<BookSlot />)
    expect(Socket.all).toHaveLength(0)
    const switchTab = (name: string) => fireEvent.mouseDown(screen.getByRole('tab', { name }), { button: 0 })
    switchTab('Liquidations')
    const channel = 'liquidations.BTC_USDT'
    const push = async (frame: unknown) => act(async () => Socket.all[0]?.onmessage?.({ data: JSON.stringify(frame) }))
    await push({ channel, type: 'resumed' })
    expect(screen.getByText('No liquidations since subscribing')).toBeTruthy()
    await push({ channel, type: 'liquidation', data: { symbol: 'BTC_USDT', event_id: 'fill-1', side: 'SIDE_SELL', price: '48100.10', qty: '0.010', ts_ns: '1796809872123456789' } })
    expect(screen.getByText('48100.10')).toBeTruthy()
    expect(screen.getByRole('img', { name: 'Liquidation sell' })).toBeTruthy()
    switchTab('Order book')
    switchTab('Liquidations')
    expect(screen.queryByText('48100.10')).toBeNull()
    expect(screen.getByText('Connecting to the liquidation feed')).toBeTruthy()
  })

  it('the recent-trades tab lists pushed trades (colour by taker side) and the order book tab comes back', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 404 })))
    page(<BookSlot />)
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Recent trades' }), { button: 0 })
    await screen.findByText('No new trades since this page was opened')
    await waitFor(() => expect(Socket.all[0]).toBeDefined())
    await act(async () => Socket.all[0]?.onmessage?.({ data: JSON.stringify({ channel: 'trades.BTC_USDT', type: 'trade', data: { seq_no: '9', ts_ns: '1793500001000000000', symbol: 'BTC_USDT', trade: { trade_id: '7', price: '100.05', qty: '0.250', taker_side: 'SIDE_BUY' } } }) }))
    expect(screen.getByText('100.05').className).toContain('buy-t')
    fireEvent.mouseDown(screen.getByRole('tab', { name: 'Order book' }), { button: 0 })
    expect(await screen.findByText('Spread 0.10')).toBeTruthy()
  })
})
