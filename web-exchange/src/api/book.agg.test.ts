import { describe, expect, it } from 'vitest'
import { emptyBook, toAggregatedLadder, type Book } from './book'

const book = (bids: [bigint, bigint][], asks: [bigint, bigint][]): Book => ({ bids: new Map(bids), asks: new Map(asks) })

describe('toAggregatedLadder', () => {
  it('step 1 keeps every level; asks run high to low, bids best first, totals accumulate from the spread', () => {
    const l = toAggregatedLadder(book([[100n, 1n], [99n, 2n], [98n, 4n]], [[101n, 3n], [102n, 5n]]), 1n, 10)
    expect(l.bids).toEqual([{ price: 100n, qty: 1n, total: 1n }, { price: 99n, qty: 2n, total: 3n }, { price: 98n, qty: 4n, total: 7n }])
    expect(l.asks).toEqual([{ price: 102n, qty: 5n, total: 8n }, { price: 101n, qty: 3n, total: 3n }])
    expect(l.maxTotal).toBe(8n)
  })

  it('rounds bids down and asks up so the aggregated book never crosses, and sums quantities', () => {
    const l = toAggregatedLadder(book([[109n, 1n], [101n, 2n], [95n, 4n]], [[111n, 3n], [119n, 5n], [121n, 1n]]), 10n, 10)
    expect(l.bids.map((x) => [x.price, x.qty])).toEqual([[100n, 3n], [90n, 4n]])
    expect(l.asks.map((x) => [x.price, x.qty])).toEqual([[130n, 1n], [120n, 8n]])
    expect(l.bids[0]!.price < l.asks.at(-1)!.price).toBe(true)
  })

  it('keeps the levels nearest the spread when cut to depth', () => {
    const l = toAggregatedLadder(book([[100n, 1n], [99n, 1n], [98n, 1n]], [[101n, 1n], [102n, 1n], [103n, 1n]]), 1n, 2)
    expect(l.bids.map((x) => x.price)).toEqual([100n, 99n])
    expect(l.asks.map((x) => x.price)).toEqual([102n, 101n])
  })

  it('an empty book gives empty sides and zero max', () => {
    expect(toAggregatedLadder(emptyBook(), 5n, 10)).toEqual({ asks: [], bids: [], maxTotal: 0n })
  })

  it('does not lose precision above 2^53', () => {
    const big = 9_007_199_254_740_993n
    const l = toAggregatedLadder(book([[big, 7n]], []), 1n, 5)
    expect(l.bids[0]?.price).toBe(big)
  })
})
