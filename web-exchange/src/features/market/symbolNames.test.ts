import { describe, expect, it } from 'vitest'
import { baseOf, inAssetScale, quoteOf } from './symbolNames'

describe('symbolNames', () => {
  it('splits a contract name into base and quote codes', () => {
    expect(baseOf({ symbol: 'BTC_USDT' })).toBe('BTC')
    expect(quoteOf({ symbol: 'BTC_USDT' })).toBe('USDT')
    expect(quoteOf({ symbol: 'ODD' })).toBe('')
  })

  it('shows an amount in the asset scale from the catalog: only ever truncates toward zero; no catalog or a larger scale leaves it as is', () => {
    expect(inAssetScale({ value: 123_456n, scale: 4 }, 2)).toEqual({ value: 1_234n, scale: 2 })
    expect(inAssetScale({ value: -123_456n, scale: 4 }, 2)).toEqual({ value: -1_234n, scale: 2 })
    expect(inAssetScale({ value: 123_456n, scale: 4 }, 0)).toEqual({ value: 12n, scale: 0 })
    expect(inAssetScale({ value: 123_456n, scale: 4 }, 6)).toEqual({ value: 123_456n, scale: 4 })
    expect(inAssetScale({ value: 123_456n, scale: 4 }, null)).toEqual({ value: 123_456n, scale: 4 })
    expect(inAssetScale({ value: 123_456n, scale: 4 }, undefined)).toEqual({ value: 123_456n, scale: 4 })
    expect(inAssetScale({ value: 9_007_199_254_740_993n, scale: 2 }, 0)).toEqual({ value: 90_071_992_547_409n, scale: 0 }) // 2^53 以上不丢精度
  })
})
