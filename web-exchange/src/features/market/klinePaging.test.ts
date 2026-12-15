import { describe, expect, it, vi } from 'vitest'
import type { Candle } from './candles'
import { mergeCandles } from './klineMath'
import { loadOlderPage, MAX_EMPTY, PAGE_LIMIT } from './klinePaging'

const c = (time: bigint): Candle => ({ time, open: 1n, high: 1n, low: 1n, close: 1n, volume: 1n, demo: false })

describe('mergeCandles', () => {
  it('dedupes by open time (the second list wins) and sorts ascending', () => {
    const a = [{ ...c(120n), close: 5n }, c(60n)]
    const b = [c(180n), { ...c(120n), close: 9n }]
    const m = mergeCandles(a, b)
    expect(m.map((x) => x.time)).toEqual([60n, 120n, 180n])
    expect(m[1]?.close).toBe(9n)
  })
})

describe('loadOlderPage', () => {
  it('asks for the page ending (exclusive) at the earliest loaded candle, in milliseconds', async () => {
    const fetchPage = vi.fn(async () => [c(60n), c(120n)])
    const r = await loadOlderPage(fetchPage, 1_000n, 60n)
    expect(fetchPage).toHaveBeenCalledWith(1_000_000n, PAGE_LIMIT)
    expect(r).toEqual({ candles: [c(60n), c(120n)], done: false })
  })

  it('an empty page is not the end: the end moves down by one window and it tries again', async () => {
    const calls: bigint[] = []
    const fetchPage = async (endMs: bigint) => { calls.push(endMs); return calls.length === 2 ? [c(1n)] : [] }
    const r = await loadOlderPage(fetchPage, 1_000_000n, 60n)
    expect(calls).toEqual([1_000_000_000n, (1_000_000n - 60n * 500n) * 1000n])
    expect(r.done).toBe(false)
  })

  it('consecutive empty pages mean there is nothing earlier: done, after exactly MAX_EMPTY requests', async () => {
    const fetchPage = vi.fn(async () => [])
    const r = await loadOlderPage(fetchPage, 10_000_000n, 60n)
    expect(r).toEqual({ candles: [], done: true })
    expect(fetchPage).toHaveBeenCalledTimes(MAX_EMPTY)
  })

  it('an end time below one interval (rounds down to 0) is the end without asking', async () => {
    const fetchPage = vi.fn(async () => [c(0n)])
    expect(await loadOlderPage(fetchPage, 30n, 60n)).toEqual({ candles: [], done: true })
    expect(fetchPage).not.toHaveBeenCalled()
  })

  it('a failed request is thrown (the caller allows a retry), not treated as the end', async () => {
    await expect(loadOlderPage(async () => { throw new Error('boom') }, 10_000n, 60n)).rejects.toThrow('boom')
  })
})
