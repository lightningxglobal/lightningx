// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { Dec, FetchFundingHistory } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { TooltipProvider } from '../../shared/ui'
import { Countdown, formatCountdown, formatRate, TickerBar, type TickerBarProps } from './TickerBar'
import { initialStats, type MarketStats } from './useMarketStats'

const sym: SymbolInfo = { symbol: 'BTC_USDT', tradingState: 'TRADING', priceScale: 5, qtyScale: 8, tickSize: 1n, stepSize: 1n, minQty: 1n }
const d = (value: bigint, scale: number) => ({ value, scale })
const ok = <T,>(value: T) => ({ status: 'ok', value }) as const

const full: MarketStats = {
  ticker: ok({ open: d(10000000n, 5), high: d(10500000n, 5), low: d(9000000n, 5), last: d(9875000n, 5), change: d(-125000n, 5), changePct: d(-1250000n, 6), volume: d(1234500000000n, 8), quoteVolume: d(123456789012n, 2) }),
  mark: ok({ mark: d(9876000n, 5), index: d(9877000n, 5) }),
  index: ok(d(9877000n, 5)),
  funding: ok({ settled: d(10000n, 8), predicted: d(-12000n, 8), nextSettlementNs: 4_000_000_000_000n }),
}

function bar(over: Partial<TickerBarProps> = {}) {
  return render(
    <TooltipProvider>
      <TickerBar sym={sym} symbols={[sym]} onSelect={() => undefined} livePrice={null} tob={null} stats={initialStats()} {...over} />
    </TooltipProvider>,
  )
}
const stat = (label: string) => within(screen.getByText(label).closest('.tk-stat') as HTMLElement)

afterEach(() => { cleanup(); vi.useRealTimers() })

describe('formatting', () => {
  it('shows funding as a percentage and the countdown as HH:MM:SS', () => {
    expect(formatRate(d(10000n, 8))).toBe('0.0100%')
    expect(formatRate(d(-12000n, 8))).toBe('-0.0120%')
    expect(formatRate(d(-1n, 9))).toBe('0.0000%')
    expect(formatRate(d(88265n, 9))).toBe('0.0088%')
    expect(formatRate(d(88500n, 9))).toBe('0.0089%')
    expect(formatRate(d(-88500n, 9))).toBe('-0.0089%')
    expect(formatRate(d(120000n, 9))).toBe('0.0120%')
    expect(formatCountdown(3_725_000n)).toBe('01:02:05')
    expect(formatCountdown(-5n)).toBe('00:00:00')
  })

  it('Countdown counts down from the local clock without fetching anything', () => {
    vi.useFakeTimers()
    let now = 0n
    render(<Countdown targetNs={3_600_000_000_000n} nowMs={() => now} />)
    expect(screen.getByText('01:00:00')).toBeTruthy()
    now = 1000n
    act(() => { vi.advanceTimersByTime(1000) })
    expect(screen.getByText('00:59:59')).toBeTruthy()
  })
})

describe('TickerBar with full data', () => {
  it('shows every field, colours by daily change and signs the numbers', () => {
    bar({ stats: full, previousClose: 10000000n })
    expect(screen.getByText('98.75000', { selector: 'strong' }).className).toContain('down')
    expect(screen.getByText('-1.25000').className).toContain('down')
    expect(screen.getByText('-1.25%').className).toContain('down')
    expect(stat('24h high').getByText('105.00000')).toBeTruthy()
    expect(stat('24h low').getByText('90.00000')).toBeTruthy()
    expect(stat('24h vol (BTC)').getByText('12.34K')).toBeTruthy()
    expect(stat('24h turnover (USDT)').getByText('1.23B')).toBeTruthy()
    expect(stat('Mark price').getByText('98.76000')).toBeTruthy()
    expect(stat('Index price').getByText('98.77000')).toBeTruthy()
    expect(stat('Funding / predicted').getByText('0.0100% / -0.0120%')).toBeTruthy()
    expect(document.querySelector('.tk-notes')).toBeNull()
  })

  it('shows an up arrow when the last price rises and a down arrow when it falls', () => {
    const up = (last: bigint): MarketStats => ({ ...full, ticker: ok({ ...(full.ticker.status === 'ok' ? full.ticker.value : (null as never)), last: d(last, 5) }) })
    const { rerender } = bar({ stats: up(100n) })
    expect(screen.queryByRole('img')).toBeNull()
    const again = (last: bigint) => rerender(
      <TooltipProvider><TickerBar sym={sym} symbols={[sym]} onSelect={() => undefined} livePrice={null} tob={null} stats={up(last)} /></TooltipProvider>,
    )
    again(200n)
    expect(screen.getByRole('img', { name: 'Up from the previous trade' })).toBeTruthy()
    again(150n)
    expect(screen.getByRole('img', { name: 'Down from the previous trade' })).toBeTruthy()
  })
})

describe('TickerBar on contract switch', () => {
  it('forgets the previous price direction instead of comparing across contracts', () => {
    const eth = { ...sym, symbol: 'ETH_USDT' }
    const at = (s: SymbolInfo, last: bigint) => (
      <TooltipProvider><TickerBar sym={s} symbols={[sym, eth]} onSelect={() => undefined} livePrice={last} tob={null} stats={initialStats()} /></TooltipProvider>
    )
    const { rerender } = render(at(sym, 100n))
    rerender(at(sym, 200n))
    expect(screen.getByRole('img', { name: 'Up from the previous trade' })).toBeTruthy()
    rerender(at(eth, 1n)) // 换成价格小得多的合约：不能显示成「下跌」
    expect(screen.queryByRole('img')).toBeNull()
  })
})

describe('TickerBar when data is missing', () => {
  it('without 24h stats it still shows the live last price and best bid/ask, with dashes elsewhere and a calm note', () => {
    const off: MarketStats = { ...initialStats(), ticker: { status: 'off' }, index: { status: 'stale' } }
    bar({ stats: off, livePrice: 6512450000n, tob: { bidPrice: 100n, askPrice: 0n } as never })
    expect(screen.getByText('65124.50000', { selector: 'strong' })).toBeTruthy()
    expect(screen.getByLabelText('Best bid and ask').textContent).toBe('Bid 0.00100 · Ask —')
    expect(stat('24h high').getByText('—')).toBeTruthy()
    expect(stat('Mark price').getByText('—')).toBeTruthy()
    expect(stat('Next funding in').getByText('—')).toBeTruthy()
    expect(screen.getByRole('button', { name: '24-hour statistics are not available in this environment' })).toBeTruthy()
    expect(screen.queryByRole('alert')).toBeNull()
  })

  it('stale data (not "off") gets the other note, and nothing is shown as zero', () => {
    bar({ stats: { ...initialStats(), ticker: { status: 'stale' } } })
    expect(screen.getByRole('button', { name: /not trustworthy/ })).toBeTruthy()
    expect(stat('24h vol (BTC)').getByText('—')).toBeTruthy()
  })

  it('a funding rate that is only partly available shows a dash for the missing half', () => {
    bar({ stats: { ...initialStats(), funding: ok({ settled: d(10000n, 8), predicted: null, nextSettlementNs: null }) } })
    expect(stat('Funding / predicted').getByText('0.0100% / —')).toBeTruthy()
  })

  it('a predicted rate of zero is shown as 0, only an unavailable one is a dash', () => {
    bar({ stats: { ...initialStats(), funding: ok({ settled: null, predicted: d(0n, 8), nextSettlementNs: null }) } })
    expect(stat('Funding / predicted').getByText('— / 0.0000%')).toBeTruthy()
  })
})

describe('funding history entry', () => {
  const history = async () => ({ rounds: [], nextCursor: null, retainedFromNs: 0n, loggedThroughNs: 0n })
  it('shows both rates as text when history is unavailable', () => {
    bar({ stats: full })
    expect(screen.queryByRole('button', { name: /funding rate history/i })).toBeNull()
    expect(stat('Funding / predicted').getByText('0.0100% / -0.0120%')).toBeTruthy()
  })

  it.each([[10000n, '0.0100%'], [0n, '0.0000%']])('opens contract history from the current rate %s', async (settled, label) => {
    const fetch = vi.fn<FetchFundingHistory>(history)
    bar({ stats: { ...full, funding: ok({ settled: d(settled, 8), predicted: d(-12000n, 8), nextSettlementNs: null }) }, fundingHistory: fetch })
    const cell = stat('Funding / predicted')
    const rate = cell.getByRole('button', { name: /funding rate history/i })
    expect(rate.textContent).toBe(label)
    expect(rate.getAttribute('aria-label')).toContain(label)
    expect(cell.queryByText('History')).toBeNull()
    expect(rate.parentElement?.textContent).toBe(`${label} / -0.0120%`)
    expect(screen.queryByRole('dialog')).toBeNull()
    fireEvent.click(rate)
    expect((await screen.findByRole('dialog')).textContent).toContain('BTC/USDT funding rate history')
    expect(fetch.mock.calls[0]?.[0]).toBe('BTC_USDT')
  })

  it('keeps History as a fallback when only the predicted rate is available', async () => {
    bar({ stats: { ...full, funding: ok({ settled: null, predicted: d(0n, 8), nextSettlementNs: null }) }, fundingHistory: history })
    const btn = screen.getByRole('button', { name: 'View the funding rate history of BTC/USDT' })
    expect(btn.textContent).toBe('History')
    expect(stat('Funding / predicted').getByText('— / 0.0000%')).toBeTruthy()
    expect(screen.queryByRole('dialog')).toBeNull()
    fireEvent.click(btn)
    expect((await screen.findByRole('dialog')).textContent).toContain('BTC/USDT funding rate history')
  })
})

describe('turnover and the currency catalog', () => {
  const withQuote = (q: Dec): MarketStats => ({ ...full, ticker: ok({ ...(full.ticker.status === 'ok' ? full.ticker.value : (null as never)), quoteVolume: q }) })
  it('uses the quote asset scale from the catalog when it is smaller than the wire scale; otherwise the wire scale', () => {
    const { unmount } = bar({ stats: withQuote(d(99_999n, 2)), quoteScale: 0 })
    expect(stat('24h turnover (USDT)').getByText('999')).toBeTruthy()
    unmount()
    bar({ stats: withQuote(d(99_999n, 2)), quoteScale: null })
    expect(stat('24h turnover (USDT)').getByText('999.99')).toBeTruthy()
  })
})

describe('window volume-weighted average price', () => {
  const ticker = full.ticker.status === 'ok' ? full.ticker.value : (null as never)
  const withVolumes = (volume: Dec, quoteVolume: Dec): MarketStats => ({
    ...full, ticker: ok({ ...ticker, volume, quoteVolume }),
  })

  it.each([
    [d(300_000_000n, 8), d(30_001n, 2), '≈100.00333'],
    [d(3n, 0), d(30_001_999_999n, 8), '≈100.00666'],
    [d(1n, 0), d(9007199254740993456n, 2), '≈90071992547409934.56000'],
    [d(1n, 0), d(0n, 2), '≈0.00000'],
  ])('uses wire precision before truncating the displayed price', (volume, quote, expected) => {
    bar({ stats: withVolumes(volume, quote), quoteScale: 0 })
    expect(stat('24h VWAP (USDT)').getByText(expected)).toBeTruthy()
  })

  it('shows a dash for no volume or an unavailable ticker', () => {
    const { unmount } = bar({ stats: withVolumes(d(0n, 8), d(0n, 2)) })
    expect(stat('24h VWAP (USDT)').getByText('—')).toBeTruthy()
    unmount()
    bar({ stats: { ...full, ticker: { status: 'stale' } } })
    expect(stat('24h VWAP (USDT)').getByText('—')).toBeTruthy()
  })
})

it('rounds eight-decimal reference prices to the instrument display scale', () => {
  const index = d(4542522750000n, 8)
  bar({ sym: { ...sym, priceScale: 2 }, stats: {
    ...initialStats(), mark: ok({ mark: d(4540626000000n, 8), index }), index: ok(index),
  } })
  expect(screen.getByText('45406.26')).toBeTruthy()
  expect(screen.getByText('45425.23')).toBeTruthy()
})
