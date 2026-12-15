import { describe, expect, it } from 'vitest'
import { DEFAULT_INDICATORS, parseIndicatorPeriods, type IndicatorSettings } from '../../shared/prefs/chartIndicators'
import type { Candle } from './candles'
import { calculateIndicators } from './indicatorMath'

const candles = (closes: bigint[], shift = 0n): Candle[] => closes.map((v, index) => ({
  time: BigInt(index + 1) * 60n, open: v + shift, close: v + shift, high: v + shift + 1n, low: v + shift - 1n, volume: 1n, demo: false,
}))

const settings: IndicatorSettings = {
  ma: { enabled: true, periods: [2] }, ema: { enabled: true, periods: [2] },
  macd: { enabled: true, periods: [2, 3, 2] }, kdj: { enabled: true, periods: [2, 3, 3] },
}

describe('chart indicator calculations', () => {
  const values = (input: Candle[], id: string, config = settings) => calculateIndicators(input, config, 0, 60n).find((s) => s.id === id)?.values

  it('omits warmup and seeds EMA with the average of its first window', () => {
    const input = candles([1n, 2n, 3n, 8n])
    expect(values(input, 'ma-2')).toEqual([null, 1.5, 2.5, 5.5])
    expect(values(input, 'ema-2')?.slice(0, 3)).toEqual([null, 1.5, 2.5])
    expect(values(input, 'ema-2')?.[3]).toBeCloseTo(6 + 1 / 6)
    expect(calculateIndicators(input, DEFAULT_INDICATORS, 0, 60n)).toEqual([])
  })

  it('calculates MACD, its signal and the doubled histogram independently', () => {
    const input = candles([1n, 2n, 3n, 8n])
    expect(values(input, 'macd')?.slice(0, 3)).toEqual([null, null, 0.5])
    expect(values(input, 'signal')?.slice(0, 3)).toEqual([null, null, null])
    expect(values(input, 'macd')?.[3]).toBeCloseTo(7 / 6)
    expect(values(input, 'signal')?.[3]).toBeCloseTo(5 / 6)
    expect(values(input, 'histogram')?.[3]).toBeCloseTo(2 / 3)
  })

  it('seeds K and D at 50, computes an unclipped J, and keeps flat candles neutral', () => {
    const input = candles([10n, 11n])
    expect(values(input, 'k')?.[0]).toBeNull()
    expect(values(input, 'k')?.[1]).toBeCloseTo(55.55556)
    expect(values(input, 'd')?.[1]).toBeCloseTo(51.85185)
    expect(values(input, 'j')?.[1]).toBeCloseTo(62.96296)
    const flat = input.map((c) => ({ ...c, close: 10n, high: 10n, low: 10n }))
    expect(values(flat, 'j')).toEqual([null, 50])
    const rising = candles([1n, 10n]).map((c) => ({ ...c, high: c.close }))
    expect(values(rising, 'j', { ...settings, kdj: { enabled: true, periods: [2, 1, 3] } })?.[1]).toBeCloseTo(500 / 3)
  })

  it('preserves oscillator values when all prices are translated above 2^53', () => {
    const input = [1n, 2n, 3n, 8n]
    for (const id of ['macd', 'signal', 'histogram', 'k', 'd', 'j']) {
      expect(values(candles(input, 1n << 55n), id)).toEqual(values(candles(input), id))
    }
  })

  it('starts a new warmup after a historical gap', () => {
    const input = candles([1n, 2n, 3n, 8n])
    input[2]!.time += 60n
    input[3]!.time += 60n
    expect(values(input, 'ma-2')).toEqual([null, 1.5, null, 5.5])
    expect(values(input, 'ema-2')).toEqual([null, 1.5, null, 5.5])
    expect(values(input, 'j')?.[2]).toBeNull()
  })
})

it('validates period lists and the MACD ordering', () => {
  expect(parseIndicatorPeriods('ma', '7, 25,99')).toEqual([7, 25, 99])
  expect(parseIndicatorPeriods('ema', '7,7')).toBeNull()
  expect(parseIndicatorPeriods('ma', '0,501')).toBeNull()
  expect(parseIndicatorPeriods('macd', '26,12,9')).toBeNull()
  expect(parseIndicatorPeriods('kdj', '9,3')).toBeNull()
  expect(parseIndicatorPeriods('kdj', '9,3,3')).toEqual([9, 3, 3])
})
