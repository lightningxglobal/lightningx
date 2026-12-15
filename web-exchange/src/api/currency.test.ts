import { describe, expect, it } from 'vitest'
import { currenciesFromWire, scaleOf } from './currency'

const row = { id: 1, code: 'USDT', scale: 6, min_unit: '0.000001', tick_size: '0.000001' }

describe('currency catalog decoding', () => {
  it('reads code, scale and the minimum unit as given (a decimal string, never a number)', () => {
    const list = currenciesFromWire([row, { id: 2, code: 'BTC', scale: 8, min_unit: '0.00000001', tick_size: '0.00000001' }, { id: 3, code: 'JPYX', scale: 0, min_unit: '1', tick_size: '1' }])
    expect(list).toEqual([
      { id: 1n, code: 'USDT', scale: 6, minUnit: '0.000001' },
      { id: 2n, code: 'BTC', scale: 8, minUnit: '0.00000001' },
      { id: 3n, code: 'JPYX', scale: 0, minUnit: '1' },
    ])
    expect(scaleOf(list, 'BTC')).toBe(8)
    expect(scaleOf(list, 'ETH')).toBeNull()
  })

  it.each([
    ['not an array', {}],
    ['a row that is not an object', [1]],
    ['id 0', [{ ...row, id: 0 }]],
    ['id as a string', [{ ...row, id: '1' }]],
    ['empty code', [{ ...row, code: '' }]],
    ['scale above 18', [{ ...row, scale: 19 }]],
    ['fractional scale', [{ ...row, scale: 6.5 }]],
    ['min_unit as a number', [{ ...row, min_unit: 0.000001 }]],
    ['min_unit with an exponent', [{ ...row, min_unit: '1e-6' }]],
  ])('rejects %s', (_n, bad) => {
    expect(() => currenciesFromWire(bad)).toThrow()
  })
})
