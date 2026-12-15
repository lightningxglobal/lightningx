import { describe, expect, it } from 'vitest'
import type { Candle } from './candles'
import { fillChartGaps } from './chartGaps'
import { MAX_CANDLES } from './klineMath'

const bar = (time: bigint, close: bigint): Candle => ({ time, open: close, high: close, low: close, close, volume: 17n, demo: false })

describe('displaying gaps between observed candles', () => {
  it('carries the 23:00 close through each missing minute before the next day’s 00:40', () => {
    const before = bar(23n * 3600n, 45107n)
    const after = bar(24n * 3600n + 40n * 60n, 46003n)
    const out = fillChartGaps([before, after], 60n)
    expect(out).toHaveLength(101)
    expect(out[0]).toBe(before)
    expect(out[100]).toBe(after)
    for (const [index, slot] of out.slice(1, -1).entries()) {
      expect(slot).toMatchObject({ time: before.time + BigInt(index + 1) * 60n, open: before.close, high: before.close, low: before.close, close: before.close, carried: true })
    }
  })

  it('uses the selected interval and replaces carried slots when a real candle arrives', () => {
    const before = bar(0n, 100n)
    const late = bar(600n, 103n)
    const after = bar(1200n, 107n)
    const out = fillChartGaps([before, late, after], 300n)
    expect(out.map((slot) => [slot.time, slot.close, slot.carried === true])).toEqual([
      [0n, 100n, false], [300n, 100n, true], [600n, 103n, false], [900n, 103n, true], [1200n, 107n, false],
    ])
    expect(fillChartGaps([before], 300n)).toEqual([before])
    expect(fillChartGaps([before, bar(650n, 107n)], 300n)).toHaveLength(2)
  })

  it('does not create slots from off-grid endpoints with the same offset', () => {
    const input = [bar(61n, 100n), bar(241n, 107n)]
    expect(fillChartGaps(input, 60n)).toBe(input)
  })

  it('keeps all real candles and only the newest bounded number of carried slots', () => {
    const before = bar(0n, 100n)
    const after = bar(100_000_000n * 60n, 107n)
    const out = fillChartGaps([before, after], 60n)
    expect(out).toHaveLength(MAX_CANDLES + 2)
    expect(out[0]).toBe(before)
    expect(out[1]?.time).toBe(after.time - BigInt(MAX_CANDLES) * 60n)
    expect(out.at(-2)?.time).toBe(after.time - 60n)
    expect(out.at(-1)).toBe(after)
  })
})
