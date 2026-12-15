import { describe, expect, it } from 'vitest'
import type { Candle } from './candles'
import { aggregate, bucketStart, candleChange, candleFromKline, upsertCandle, withInProgress } from './klineMath'

const c = (time: bigint, o: bigint, h: bigint, l: bigint, cl: bigint, v = 1n): Candle => ({ time, open: o, high: h, low: l, close: cl, volume: v, demo: false })

describe('kline math', () => {
  it('aligns buckets to UTC boundaries', () => {
    expect(bucketStart(3_725n, 3600n)).toBe(3600n)
    expect(bucketStart(86_399n, 86_400n)).toBe(0n)
    expect(bucketStart(86_400n, 86_400n)).toBe(86_400n)
  })

  it('aggregates minutes into open/high/low/close/volume of the bucket', () => {
    const out = aggregate([c(0n, 10n, 12n, 9n, 11n, 2n), c(60n, 11n, 15n, 10n, 14n, 3n), c(300n, 14n, 14n, 13n, 13n, 1n)], 300n)
    expect(out).toEqual([c(0n, 10n, 15n, 9n, 14n, 5n), c(300n, 14n, 14n, 13n, 13n, 1n)])
  })

  it('upsert replaces the same open time, appends newer, and caps the length', () => {
    let l = [c(0n, 1n, 1n, 1n, 1n)]
    l = upsertCandle(l, c(0n, 1n, 2n, 1n, 2n))
    expect(l).toHaveLength(1)
    expect(l[0]?.close).toBe(2n)
    l = upsertCandle(l, c(60n, 2n, 2n, 2n, 2n))
    l = upsertCandle(l, c(120n, 2n, 2n, 2n, 2n), 2)
    expect(l.map((x) => x.time)).toEqual([60n, 120n])
  })

  it('the in-progress candle replaces only its own bucket and leaves closed ones alone', () => {
    const closed = [c(0n, 1n, 5n, 1n, 4n, 10n), c(300n, 4n, 6n, 4n, 5n, 10n)]
    const out = withInProgress(closed, [c(300n, 4n, 7n, 4n, 6n, 1n), c(360n, 6n, 8n, 6n, 8n, 1n)], 300n)
    expect(out).toHaveLength(2)
    expect(out[0]).toEqual(closed[0])
    expect(out[1]).toEqual(c(300n, 4n, 8n, 4n, 8n, 2n))
    expect(withInProgress(closed, [c(600n, 8n, 8n, 8n, 8n)], 300n)).toHaveLength(3)
  })

  it('change and basis points truncate toward zero; zero open has no percentage', () => {
    expect(candleChange(c(0n, 1000n, 1000n, 900n, 990n))).toEqual({ change: -10n, bps: -100n })
    expect(candleChange(c(0n, 0n, 1n, 0n, 1n)).bps).toBeNull()
  })

  it('converts a wire candle to seconds and keeps bigint values', () => {
    const k = { openTimeNs: 1_793_500_000_000_000_000n, open: 1n, high: 2n, low: 1n, close: 2n, volume: 3n, quoteVolume: 0n, tradeCount: 1n }
    expect(candleFromKline(k).time).toBe(1_793_500_000n)
  })
})
