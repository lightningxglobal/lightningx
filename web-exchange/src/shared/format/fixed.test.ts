import { describe, expect, it } from 'vitest'
import { formatFixed, parseDecimalInput, parseFixed, parseWireDecimal } from './fixed'

describe('parseFixed', () => {
  it('接受整数字符串', () => {
    expect(parseFixed('6512345000')).toBe(6512345000n)
    expect(parseFixed('0')).toBe(0n)
    expect(parseFixed('-5')).toBe(-5n)
  })
  it('int64 上限 2^63-1 仍可解析（这是 int64 的上限钉子，不是委托号的上限）', () => {
    expect(parseFixed('9223372036854775807')).toBe(9223372036854775807n)
  })
  it('委托号 = 发号者 8 位 + 计数 55 位：发号者 254 的最大号精确往返', () => {
    const maxCounter = (1n << 55n) - 1n
    expect(maxCounter).toBe(36028797018963967n)
    const maxID = (254n << 55n) | maxCounter
    expect(maxID).toBe(9187343239835811839n)
    expect(parseFixed('9187343239835811839')).toBe(maxID)
    expect(parseFixed(maxID.toString())).toBe(maxID)
    expect(parseFixed('36028797018963967')).toBe(maxCounter) // 发号者 0、计数 2^55-1
    // 回拆：高位 8 位是发号者，低 55 位是计数
    expect(parseFixed('9187343239835811839') >> 55n).toBe(254n)
    expect(parseFixed('9187343239835811839') & maxCounter).toBe(maxCounter)
  })
  it('委托号的最高位恒为 0：发号者最大 254 时仍小于 2^63', () => {
    expect((254n << 55n) | ((1n << 55n) - 1n)).toBeLessThan(1n << 63n)
  })
  it.each(['1.5', '', ' 1', '1 ', '+1', '1e3', '0x10', '-', 'abc', '1_000'])('拒绝 %j', (s) => {
    expect(() => parseFixed(s)).toThrow()
  })
  it('拒绝非字符串（JSON number 可能已经丢过精度）', () => {
    expect(() => parseFixed(1 as unknown as string)).toThrow()
  })
  it('超过 2^53 不丢精度——这正是不能用 number 的原因', () => {
    expect(parseFixed('9007199254740993')).toBe(9007199254740993n)
    expect(parseFixed('9223372036854775807')).toBe(9223372036854775807n)
  })
  it('拒绝超出 int64', () => {
    expect(() => parseFixed('9223372036854775808')).toThrow()
    expect(() => parseFixed('-9223372036854775809')).toThrow()
  })
})

describe('parseWireDecimal', () => {
  it('去掉小数点即得缩放整数，保留 int64 精度', () => {
    expect(parseWireDecimal('65123.45000')).toBe(6512345000n)
    expect(parseWireDecimal('0.00000000')).toBe(0n)
    expect(parseWireDecimal('-92233720368.54775808')).toBe(-9223372036854775808n)
    expect(parseWireDecimal('90071992547.40993')).toBe(9007199254740993n)
    expect(parseWireDecimal('42')).toBe(42n)
  })
  it.each(['', '1.', '.5', '+1.0', ' 1.0', '1.0 ', '1e5', '1.5E0', '01.5', '00', '-', '--1', '1.2.3', '9223372036854775808', '92233720368547758.08'])('拒绝 %j', (s) => {
    expect(() => parseWireDecimal(s)).toThrow()
  })
  it('拒绝非字符串', () => {
    expect(() => parseWireDecimal(1.5 as unknown as string)).toThrow()
  })
  it('与 formatFixed 往返', () => {
    for (const [v, scale] of [[6512345000n, 5], [0n, 8], [-5n, 3], [1n, 18]] as const) {
      expect(parseWireDecimal(formatFixed(v, scale))).toBe(v)
    }
  })
})

describe('formatFixed', () => {
  it('按 scale 插小数点并保留末尾零', () => {
    expect(formatFixed(6512345000n, 5)).toBe('65123.45000')
    expect(formatFixed(100000000n, 8)).toBe('1.00000000')
    expect(formatFixed(5n, 8)).toBe('0.00000005')
    expect(formatFixed(0n, 4)).toBe('0.0000')
    expect(formatFixed(12n, 0)).toBe('12')
    expect(formatFixed(-150n, 2)).toBe('-1.50')
  })
  it('同一个整数，不同 scale 显示不同——精度来自合约，不是全局常量', () => {
    expect(formatFixed(6512345000n, 5)).not.toBe(formatFixed(6512345000n, 4))
  })
  it('大数不丢精度', () => {
    expect(formatFixed(9007199254740993n, 8)).toBe('90071992.54740993')
  })
})

describe('parseDecimalInput', () => {
  it('按 scale 转线上整数', () => {
    expect(parseDecimalInput('65123.45', 5)).toEqual({ ok: true, value: 6512345000n })
    expect(parseDecimalInput('1', 8)).toEqual({ ok: true, value: 100000000n })
    expect(parseDecimalInput(' 0.5 ', 2)).toEqual({ ok: true, value: 50n })
  })
  it('错误分类', () => {
    expect(parseDecimalInput('', 2)).toEqual({ ok: false, error: 'EMPTY' })
    expect(parseDecimalInput('abc', 2)).toEqual({ ok: false, error: 'FORMAT' })
    expect(parseDecimalInput('-1', 2)).toEqual({ ok: false, error: 'FORMAT' })
    expect(parseDecimalInput('1.', 2)).toEqual({ ok: false, error: 'FORMAT' })
    expect(parseDecimalInput('1.234', 2)).toEqual({ ok: false, error: 'TOO_MANY_DECIMALS' })
    expect(parseDecimalInput('99999999999', 8)).toEqual({ ok: false, error: 'TOO_LARGE' })
  })
  it('不经过浮点：0.1+0.2 一类的值精确', () => {
    expect(parseDecimalInput('90071992.54740993', 8)).toEqual({ ok: true, value: 9007199254740993n })
  })
})
