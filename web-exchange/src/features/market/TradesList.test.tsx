// @vitest-environment jsdom
import { cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'
import type { PublicTrade } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { timeOfDay, TradesList } from './TradesList'
import type { TradesView } from './useTrades'

const sym: SymbolInfo = { symbol: 'BTC_USDT', tradingState: 'TRADING', priceScale: 2, qtyScale: 3, tickSize: 1n, stepSize: 1n, minQty: 1n }
const row = (id: bigint, price: bigint, side: PublicTrade['takerSide']): PublicTrade => ({ tradeId: id, price, qty: 1_500n, takerSide: side, tsNs: 1_793_500_000_000_000_000n })
const view = (over: Partial<TradesView> = {}): TradesView => ({ trades: [], history: 'ok', stale: false, ...over })
afterEach(cleanup)

describe('TradesList', () => {
  it('colours the price by the taker side and keeps the order given (newest first)', () => {
    render(<TradesList view={view({ trades: [row(3n, 10_100n, 'SIDE_BUY'), row(2n, 10_000n, 'SIDE_SELL')] })} sym={sym} />)
    expect(screen.getByText('101.00').className).toContain('buy-t')
    expect(screen.getByText('100.00').className).toContain('sell-t')
    expect(screen.getAllByText('1.500')).toHaveLength(2)
    expect(screen.getAllByText(timeOfDay(1_793_500_000_000_000_000n))).toHaveLength(2)
    const prices = screen.getAllByRole('listitem').map((li) => li.querySelector('.px')?.textContent)
    expect(prices).toEqual(['101.00', '100.00'])
  })

  it('time of day is HH:MM:SS.mmm in the local zone, truncating below the millisecond', () => {
    expect(timeOfDay(0n)).toMatch(/^\d{2}:\d{2}:\d{2}\.000$/)
    expect(timeOfDay(1_795_495_796_870_000_000n)).toMatch(/^\d{2}:\d{2}:\d{2}\.870$/)
    expect(timeOfDay(1_795_495_796_870_999_999n)).toMatch(/\.870$/)
  })

  it('shows the empty state; without a history endpoint it says new trades only', () => {
    const { rerender } = render(<TradesList view={view()} sym={sym} />)
    expect(screen.getByText('No trades yet')).toBeTruthy()
    rerender(<TradesList view={view({ history: 'off' })} sym={sym} />)
    expect(screen.getByText('No new trades since this page was opened')).toBeTruthy()
  })

  it('notes that history is missing when there are rows but no history, and warns when the feed paused', () => {
    render(<TradesList view={view({ history: 'off', stale: true, trades: [row(1n, 10_000n, 'SIDE_BUY')] })} sym={sym} />)
    expect(screen.getByText(/Trade history is not available here/)).toBeTruthy()
    expect(screen.getByRole('status').textContent).toMatch(/trades in the meantime may be missing/)
  })

  it('a failed history shows an error state (site copy), never "No trades yet"', () => {
    render(<TradesList view={view({ history: 'error' })} sym={sym} />)
    expect(screen.getByText('Could not load recent trades; retrying shortly')).toBeTruthy()
    expect(screen.queryByText('No trades yet')).toBeNull()
  })

  it('the taker side is not only a colour: each row has an arrow and a screen-reader label', () => {
    render(<TradesList view={view({ trades: [row(3n, 10_100n, 'SIDE_BUY'), row(2n, 10_000n, 'SIDE_SELL')] })} sym={sym} />)
    expect(screen.getByRole('img', { name: 'Taker buy' }).textContent).toBe('▲')
    expect(screen.getByRole('img', { name: 'Taker sell' }).textContent).toBe('▼')
  })

  it('the price column header names the contract\'s own quote asset', () => {
    render(<TradesList view={view()} sym={{ ...sym, symbol: 'ETH_BTC' }} />)
    expect(screen.getByText('Price (BTC)')).toBeTruthy()
  })
})
