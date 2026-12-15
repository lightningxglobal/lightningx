// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { readFileSync } from 'node:fs'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { resetSessionForTest } from '../../api/session'
import { App } from '../../app/App'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { resetCurrenciesForTest } from '../../app/data/useCurrencies'
import { resetPrefsForTest } from '../../shared/prefs/prefs'

vi.mock('./Chart', () => ({ Chart: () => <div data-testid="chart" /> }))
const symbols = readFileSync('testdata/fixtures/symbols.json', 'utf8')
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
const ticker = (symbol: string, last: string, pct: string, vol: string) => ({ symbol, available: true, open: '100.0000', high: '110.0000', low: '90.0000', last, change: '1.0000', change_pct: pct, volume: vol, quote_volume: '5000.00' })
let tickers: () => Response
let urls: string[]

beforeEach(() => {
  Socket.all = []
  sessionStorage.clear()
  localStorage.clear()
  resetPrefsForTest()
  resetSessionForTest()
  resetCapabilitiesForTest()
  resetCurrenciesForTest()
  window.history.pushState({}, '', '/markets')
  vi.stubGlobal('WebSocket', Socket)
  urls = []
  vi.stubGlobal('fetch', vi.fn(async (url: string) => {
    urls.push(url)
    if (url.includes('/market/currency')) return new Response(JSON.stringify([{ id: 1, code: 'USDT', scale: 0, min_unit: '1', tick_size: '1' }]))
    if (url.includes('/market/instruments')) return new Response(symbols)
    if (url.includes('/market/ticker')) return tickers()
    return new Response(JSON.stringify({ err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 404 })
  }))
})
afterEach(() => { cleanup(); vi.unstubAllGlobals() })

describe('/markets', () => {
  it('lists every contract from the instruments table with its 24h figures, and follows ticker pushes', async () => {
    tickers = () => new Response(JSON.stringify([ticker('BTC_USDT', '65000.00000', '1.250000', '12.00000000'), ticker('ETH_USDT', '3200.0000', '-2.500000', '5.00000000')]))
    render(<App />)
    const table = await screen.findByRole('table', { name: 'Contract list' })
    await waitFor(() => expect(within(table).getByText('+1.25%')).toBeTruthy())
    expect(within(table).getByText('-2.50%')).toBeTruthy()
    const rising = screen.getByRole('region', { name: '24h gainers' })
    const falling = screen.getByRole('region', { name: '24h decliners' })
    expect(within(rising).getByRole('link', { name: /BTC\/USDT/ }).getAttribute('href')).toBe('/trade/BTC_USDT')
    expect(within(falling).getByRole('link', { name: /ETH\/USDT/ }).getAttribute('href')).toBe('/trade/ETH_USDT')
    expect(document.title).toBe('Markets · LightningX')
    // 推送：BTC 的涨幅变了
    const ws = Socket.all.find((s) => s.url.endsWith('/api/v1/market/ws'))
    expect(ws).toBeDefined()
    await act(async () => ws?.onmessage?.({ data: JSON.stringify({ channel: 'ticker.BTC_USDT', type: 'ticker', data: ticker('BTC_USDT', '66000.00000', '3.000000', '1.00000000') }) }))
    expect(within(table).getByText('+3.00%')).toBeTruthy()
    expect(within(table).getByText('66000.00000')).toBeTruthy()
    expect(within(rising).getByText('66000.00000')).toBeTruthy()
  })

  it('a click on a row goes to the trade page', async () => {
    tickers = () => new Response(JSON.stringify([]))
    render(<App />)
    const link = await screen.findByRole('link', { name: /Open the BTC\/USDT trade page/ })
    fireEvent.click(link)
    await waitFor(() => expect(window.location.pathname).toBe('/trade/BTC_USDT'))
  })

  it('without the public market gateway the contract list still works, with one calm note and no alert', async () => {
    tickers = () => new Response(JSON.stringify({ err_code: 1017, err_msg: '路由不存在', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 404 })
    render(<App />)
    await screen.findByRole('table', { name: 'Contract list' })
    await screen.findByRole('button', { name: /24-hour statistics are not available in this environment/ })
    expect(screen.queryByRole('alert')).toBeNull()
    expect(document.body.textContent).not.toContain('路由不存在')
    expect(screen.queryByRole('region', { name: '24h gainers' })).toBeNull()
    expect(screen.queryByRole('region', { name: '24h decliners' })).toBeNull()
    expect(screen.getByRole('link', { name: /BTC\/USDT/ })).toBeTruthy()
  })

  it('reads the currency catalog once from the real endpoint (no polling) and shows turnover in the quote asset scale', async () => {
    tickers = () => new Response(JSON.stringify([{ ...ticker('BTC_USDT', '65000.00000', '1.250000', '12.00000000'), quote_volume: '999.99' }]))
    render(<App />)
    const table = await screen.findByRole('table', { name: 'Contract list' })
    await waitFor(() => expect(within(table).getByText('999')).toBeTruthy()) // 目录说 USDT 0 位
    await new Promise((r) => setTimeout(r, 300))
    expect(urls.filter((u) => u.includes('/market/currency'))).toHaveLength(1)
  })

  it('when the catalog is missing the page works and keeps the wire precision', async () => {
    tickers = () => new Response(JSON.stringify([{ ...ticker('BTC_USDT', '65000.00000', '1.250000', '12.00000000'), quote_volume: '999.99' }]))
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (url.includes('/market/instruments')) return new Response(symbols)
      if (url.includes('/market/ticker')) return tickers()
      return new Response(JSON.stringify({ err_code: 1017, err_msg: 'x', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: 'r', data: null }), { status: 404 })
    }))
    render(<App />)
    const table = await screen.findByRole('table', { name: 'Contract list' })
    await waitFor(() => expect(within(table).getByText('999.99')).toBeTruthy())
    expect(screen.queryByRole('alert')).toBeNull()
  })
})
