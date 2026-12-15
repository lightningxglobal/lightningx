// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { AggLadder } from '../../api/book'
import type { SymbolInfo } from '../../api/types'
import { OrderBook } from './OrderBook'

const sym: SymbolInfo = { symbol: 'BTC_USDT', tradingState: 'TRADING', priceScale: 2, qtyScale: 3, tickSize: 1n, stepSize: 1n, minQty: 1n }
const ladder: AggLadder = {
  asks: [{ price: 10_300n, qty: 2_000n, total: 5_000n }, { price: 10_100n, qty: 3_000n, total: 3_000n }],
  bids: [{ price: 10_000n, qty: 1_000n, total: 1_000n }, { price: 9_900n, qty: 4_000n, total: 5_000n }],
  maxTotal: 5_000n,
}
const empty: AggLadder = { asks: [], bids: [], maxTotal: 0n }
afterEach(cleanup)

describe('OrderBook', () => {
  it('shows price, quantity and running total per level, asks above bids, best prices next to the spread', () => {
    render(<OrderBook ladder={ladder} sym={sym} lastPrice={10_050n} onPick={() => undefined} />)
    const rows = screen.getAllByRole('button').map((b) => b.textContent)
    expect(rows).toEqual(['103.002.0005.000', '101.003.0003.000', '100.001.0001.000', '99.004.0005.000'])
    expect(screen.getByText('Spread 1.00')).toBeTruthy()
    expect(screen.getByText('100.50')).toBeTruthy()
  })

  it('labels the cumulative column with the base asset and explains it', () => {
    render(<OrderBook ladder={ladder} sym={sym} lastPrice={null} onPick={() => undefined} />)
    expect(screen.getByText('Total (BTC)').getAttribute('title')).toBe('Cumulative quantity from the best price outward')
  })

  it('draws the depth bars from the running total, widest where the total is the maximum', () => {
    const { container } = render(<OrderBook ladder={ladder} sym={sym} lastPrice={null} onPick={() => undefined} />)
    const widths = [...container.querySelectorAll<HTMLElement>('.depth')].map((d) => d.style.width)
    expect(widths).toEqual(['100%', '60%', '20%', '100%'])
  })

  it('clicking a level hands its price to the order form (as a bigint)', () => {
    const pick = vi.fn()
    render(<OrderBook ladder={ladder} sym={sym} lastPrice={null} onPick={pick} />)
    fireEvent.click(screen.getByRole('button', { name: /99\.00/ }))
    expect(pick).toHaveBeenCalledWith(9_900n)
  })

  it('an empty book says so, with dashes in the middle row', () => {
    render(<OrderBook ladder={empty} sym={sym} lastPrice={null} onPick={() => undefined} />)
    expect(screen.getByText('The order book is empty')).toBeTruthy()
    expect(screen.getByText('Spread —')).toBeTruthy()
  })

  it('colours the last price and shows an arrow by its move from the previous one', () => {
    const { rerender } = render(<OrderBook ladder={ladder} sym={sym} lastPrice={10_050n} onPick={() => undefined} />)
    const mid = () => within(document.querySelector('.book-mid') as HTMLElement).getByText(/^\d/, { selector: 'strong' })
    expect(mid().className).not.toMatch(/up|down/)
    rerender(<OrderBook ladder={ladder} sym={sym} lastPrice={10_060n} onPick={() => undefined} />)
    expect(mid().className).toContain('up')
    expect(mid().textContent).toContain('▲')
    rerender(<OrderBook ladder={ladder} sym={sym} lastPrice={10_040n} onPick={() => undefined} />)
    expect(mid().className).toContain('down')
  })

  it('the two sides are named groups for screen readers', () => {
    render(<OrderBook ladder={ladder} sym={sym} lastPrice={null} onPick={() => undefined} />)
    expect(within(screen.getByRole('group', { name: 'Asks' })).getAllByRole('button')).toHaveLength(2)
    expect(within(screen.getByRole('group', { name: 'Bids' })).getAllByRole('button')).toHaveLength(2)
  })

  it('the price column header names the contract\'s own quote asset (not a hard-coded USDT)', () => {
    render(<OrderBook ladder={ladder} sym={{ ...sym, symbol: 'BTC_USD' }} lastPrice={null} onPick={() => undefined} />)
    expect(screen.getByText('Price (USD)')).toBeTruthy()
  })
})
