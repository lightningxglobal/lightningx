// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { MemoryRouter, Route, Routes, useLocation } from 'react-router'
import { afterEach, describe, expect, it } from 'vitest'
import type { Dec } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { TooltipProvider } from '../../shared/ui'
import { cmpDec, MarketMovers, MarketsTable, sortRows, type MarketRow } from './MarketsTable'
import { initialStats, type MarketStats } from './useMarketStats'

const mk = (symbol: string, priceScale = 2): SymbolInfo => ({ symbol, tradingState: 'TRADING', priceScale, qtyScale: 3, tickSize: 1n, stepSize: 1n, minQty: 1n })
const d = (value: bigint, scale: number): Dec => ({ value, scale })
const ok = <T,>(value: T) => ({ status: 'ok', value }) as const
const stats = (last: bigint, pct: bigint, vol: bigint, over: Partial<MarketStats> = {}): MarketStats => ({
  ...initialStats(),
  ticker: ok({ open: d(last, 2), high: d(last, 2), low: d(last, 2), last: d(last, 2), change: d(pct, 2), changePct: d(pct * 10_000n, 6), volume: d(vol, 3), quoteVolume: d(vol * 1000n, 2) }),
  ...over,
})
const rows: MarketRow[] = [
  { sym: mk('BTC_USDT'), stats: stats(6_500_000n, 125n, 1_500_000n) },
  { sym: mk('ETH_USDT'), stats: stats(320_000n, -250n, 9_000_000n) },
  { sym: mk('SOL_USDT'), stats: initialStats() },
]
afterEach(cleanup)

function Where() { return <p data-testid="where">{useLocation().pathname}</p> }
function show(r: readonly MarketRow[], assetScale?: (code: string) => number | null) {
  return render(
    <TooltipProvider>
      <MemoryRouter initialEntries={['/markets']}>
        <Routes><Route path="/markets" element={<MarketsTable rows={r} assetScale={assetScale} />} /><Route path="/trade/:symbol" element={<Where />} /></Routes>
      </MemoryRouter>
    </TooltipProvider>,
  )
}
const order = () => screen.getAllByRole('link').map((a) => a.textContent)

describe('comparison and sorting', () => {
  it('compares values with different precision correctly, and missing values always go last', () => {
    expect(cmpDec(d(150n, 2), d(1_499n, 3))).toBe(1) // 1.50 > 1.499
    expect(cmpDec(d(15n, 1), d(150n, 2))).toBe(0)
    expect(cmpDec(null, d(1n, 0))).toBe(1)
    const asc = sortRows(rows, 'last', 'asc').map((r) => r.sym.symbol)
    const desc = sortRows(rows, 'last', 'desc').map((r) => r.sym.symbol)
    expect(asc).toEqual(['ETH_USDT', 'BTC_USDT', 'SOL_USDT'])
    expect(desc).toEqual(['BTC_USDT', 'ETH_USDT', 'SOL_USDT']) // 缺值不随方向翻到前面
  })
})

it('market movers show the three largest available moves per direction and preserve very small changes', () => {
  const tiny = stats(1n, 0n, 1n)
  if (tiny.ticker.status !== 'ok') throw new Error('ticker fixture is unavailable')
  const ranked = [
    { sym: mk('TINY_USDT'), stats: { ...tiny, ticker: ok({ ...tiny.ticker.value, changePct: d(1n, 6) }) } },
    { sym: mk('HIGH_USDT'), stats: stats(1n, 500n, 1n) },
    { sym: mk('LOW_USDT'), stats: stats(1n, -200n, 1n) },
    { sym: mk('MID_USDT'), stats: stats(1n, 300n, 1n) },
    { sym: mk('SMALL_USDT'), stats: stats(1n, 50n, 1n) },
    { sym: mk('FLAT_USDT'), stats: stats(1n, 0n, 1n) },
    { sym: mk('STALE_USDT'), stats: stats(1n, 0n, 1n, { ticker: { status: 'stale' } }) },
  ]
  const { rerender } = render(<MemoryRouter><MarketMovers rows={ranked} /></MemoryRouter>)
  expect(within(screen.getByRole('region', { name: '24h gainers' })).getAllByRole('link').map((link) => link.getAttribute('href'))).toEqual(['/trade/HIGH_USDT', '/trade/MID_USDT', '/trade/SMALL_USDT'])
  expect(within(screen.getByRole('region', { name: '24h decliners' })).getByRole('link', { name: /LOW\/USDT/ })).toBeTruthy()
  rerender(<MemoryRouter><MarketMovers rows={[ranked[0]!, ...ranked.slice(-2)]} /></MemoryRouter>)
  const gainers = screen.getByRole('region', { name: '24h gainers' })
  expect(within(gainers).getByText('+0.000001%')).toBeTruthy()
  expect(within(gainers).getAllByRole('link')).toHaveLength(1)
  expect(screen.queryByRole('region', { name: '24h decliners' })).toBeNull()
})

describe('MarketsTable', () => {
  it('lists contracts with last price, signed coloured change, compact volume and turnover', () => {
    show(rows)
    const btc = screen.getByRole('link', { name: /BTC\/USDT/ }).closest('tr') as HTMLElement
    expect(within(btc).getByText('65000.00')).toBeTruthy()
    expect(within(btc).getByText('+1.25%').className).toContain('up')
    expect(within(btc).getByText('1.50K')).toBeTruthy()
    const eth = screen.getByRole('link', { name: /ETH\/USDT/ }).closest('tr') as HTMLElement
    expect(within(eth).getByText('-2.50%').className).toContain('down')
    const sol = screen.getByRole('link', { name: /SOL\/USDT/ }).closest('tr') as HTMLElement
    expect(within(sol).getAllByText('—').length).toBeGreaterThanOrEqual(4)
  })

  it('clicking a column header sorts by it and toggles the direction (aria-sort follows)', () => {
    show(rows)
    expect(order()).toEqual(['BTC/USDT', 'ETH/USDT', 'SOL/USDT'])
    fireEvent.click(screen.getByRole('button', { name: 'Sort by Last price' }))
    expect(order()).toEqual(['BTC/USDT', 'ETH/USDT', 'SOL/USDT']) // 降序：最大在前
    expect(screen.getByRole('columnheader', { name: /Last price/ }).getAttribute('aria-sort')).toBe('descending')
    fireEvent.click(screen.getByRole('button', { name: 'Sort by Last price' }))
    expect(order()).toEqual(['ETH/USDT', 'BTC/USDT', 'SOL/USDT'])
    fireEvent.click(screen.getByRole('button', { name: 'Sort by 24h volume' }))
    expect(order()).toEqual(['ETH/USDT', 'BTC/USDT', 'SOL/USDT'])
    fireEvent.click(screen.getByRole('button', { name: 'Sort by Contract' }))
    expect(order()).toEqual(['BTC/USDT', 'ETH/USDT', 'SOL/USDT'])
  })

  it('search filters by contract name, with or without the slash, case-insensitively; no match says so', () => {
    show(rows)
    fireEvent.change(screen.getByLabelText('Search contracts'), { target: { value: 'eth/us' } })
    expect(order()).toEqual(['ETH/USDT'])
    fireEvent.change(screen.getByLabelText('Search contracts'), { target: { value: 'sol_' } })
    expect(order()).toEqual(['SOL/USDT'])
    fireEvent.change(screen.getByLabelText('Search contracts'), { target: { value: 'zzz' } })
    expect(screen.getByText('No matching contracts')).toBeTruthy()
  })

  it('clicking a row, or its link, opens that contract\'s trade page', () => {
    show(rows)
    fireEvent.click(screen.getByRole('link', { name: /ETH\/USDT/ }).closest('tr') as HTMLElement)
    expect(screen.getByTestId('where').textContent).toBe('/trade/ETH_USDT')
    cleanup()
    show(rows)
    fireEvent.click(screen.getByRole('link', { name: /BTC\/USDT/ }))
    expect(screen.getByTestId('where').textContent).toBe('/trade/BTC_USDT')
  })

  it('mark price and funding rate columns appear only when some contract has data', () => {
    const { unmount } = show(rows)
    expect(screen.queryByRole('columnheader', { name: 'Mark price' })).toBeNull()
    expect(screen.queryByRole('columnheader', { name: 'Funding rate' })).toBeNull()
    unmount()
    show([{ ...rows[0]!, stats: stats(6_500_000n, 125n, 1n, { mark: ok({ mark: d(6_499_900n, 2), index: d(6_499_800n, 2) }), funding: ok({ settled: d(10_000n, 8), predicted: null, nextSettlementNs: null }) }) }, rows[1]!])
    expect(screen.getByRole('columnheader', { name: 'Mark price' })).toBeTruthy()
    expect(screen.getByText('64999.00')).toBeTruthy()
    expect(screen.getByText('0.0100%')).toBeTruthy()
  })

  it('an environment without 24h statistics still lists contracts, with one calm note and no alert', () => {
    const off = rows.map((r) => ({ ...r, stats: { ...initialStats(), ticker: { status: 'off' } as const } }))
    show(off)
    expect(order()).toHaveLength(3)
    expect(screen.getByRole('button', { name: /not available in this environment/ })).toBeTruthy()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('some contracts without trustworthy data get the other note', () => {
    show(rows.map((r, i) => (i === 2 ? { ...r, stats: { ...initialStats(), ticker: { status: 'stale' } as const } } : r)))
    expect(screen.getByRole('button', { name: /no trustworthy data/ })).toBeTruthy()
  })

  it('turnover follows the quote asset scale from the currency catalog; without the catalog the wire scale is kept', () => {
    // 成交额 999.99（2 位）：目录说计价币 0 位 → 显示 999；没有目录 → 999.99
    const small = [{ sym: mk('BTC_USDT'), stats: stats(6_500_000n, 125n, 1n) }].map((r) => ({ ...r, stats: { ...r.stats, ticker: ok({ ...(r.stats.ticker as { value: object }).value, quoteVolume: d(99_999n, 2) } as never) } }))
    const { unmount } = show(small as MarketRow[], (code) => (code === 'USDT' ? 0 : null))
    expect(screen.getByText('999')).toBeTruthy()
    unmount()
    show(small as MarketRow[], () => null)
    expect(screen.getByText('999.99')).toBeTruthy()
  })
})
