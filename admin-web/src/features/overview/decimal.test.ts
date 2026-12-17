import { describe, expect, it } from 'vitest'
import { addDecimal, compareDecimal, fillPercent, fitScale, formatDecimal, groupDigits, isDecimal, isDecimalString, signOf, subDecimal, trimFrac } from './decimal.ts'

describe('subDecimal', () => {
  it.each([
    ['8812001', '8811990', '11'],
    ['10', '1', '9'],
    ['1000', '1', '999'],
    ['100000', '99999', '1'],
    ['5', '5', '0'],
    ['0', '0', '0'],
    ['123', '0', '123'],
  ])('%s - %s = %s', (a, b, want) => expect(subDecimal(a, b)).toBe(want))

  it('超过 2^53 仍精确（Number 会失真的大数）', () => {
    expect(subDecimal('9007199254740993', '9007199254740992')).toBe('1')
    expect(subDecimal('18446744073709551615', '18446744073709551614')).toBe('1')
    expect(subDecimal('18446744073709551615', '0')).toBe('18446744073709551615')
    expect(subDecimal('9000000000000000101', '8999999999999999999')).toBe('102')
    expect(subDecimal('10000000000000000000', '1')).toBe('9999999999999999999')
  })

  it('与 BigInt 对拍（确定性伪随机，不依赖 Math.random）', () => {
    let x = 12345n
    const next = () => (x = (x * 6364136223846793005n + 1442695040888963407n) % 18446744073709551616n)
    for (let i = 0; i < 500; i++) {
      const [p, q] = [next(), next() >> BigInt(i % 40)]
      const [hi, lo] = p >= q ? [p, q] : [q, p]
      expect(subDecimal(String(hi), String(lo))).toBe(String(hi - lo))
    }
  })

  it('负结果、非规范写法、非字符串都是 null（显示「—」，不编造）', () => {
    for (const [a, b] of [['1', '2'], ['', '1'], ['1', ''], ['01', '1'], ['-1', '0'], ['1.5', '1'], [' 1', '1'], ['1e3', '1'], ['0x10', '1']])
      expect(subDecimal(a, b), `${a}-${b}`).toBeNull()
    expect(subDecimal(undefined, '1')).toBeNull()
    expect(subDecimal('1', undefined)).toBeNull()
    expect(subDecimal(5, 3)).toBeNull()
  })
})

describe('isDecimal', () => {
  it('只认规范非负整数', () => {
    expect(['0', '7', '10', '18446744073709551615'].every(isDecimal)).toBe(true)
    expect(['', '00', '01', '+1', '1 ', 'a'].some(isDecimal)).toBe(false)
  })
})

describe('fillPercent', () => {
  it('不落后是 100；落后按比例且不画满格', () => {
    expect(fillPercent('8812001', '8812001')).toBe('100')
    expect(fillPercent('0', '0')).toBe('100')
    expect(fillPercent('50', '100')).toBe('50.00')
    expect(fillPercent('999999', '1000000')).toBe('99.99')
    expect(fillPercent('99999999', '100000000')).toBe('99.99')
    expect(fillPercent('0', '100')).toBe('0.00')
  })
  it('大数精确', () => {
    expect(fillPercent('9007199254740992', '9007199254740993')).toBe('99.99')
  })
  it('读不到、已应用超过末尾、写法不规范：null', () => {
    expect(fillPercent(undefined, '5')).toBeNull()
    expect(fillPercent('6', '5')).toBeNull()
    expect(fillPercent('x', '5')).toBeNull()
    expect(fillPercent('5', undefined)).toBeNull()
  })
})

describe('小数十进制：加法', () => {
  it('超过 2^53 的大数精确相加', () => {
    expect(addDecimal('9007199254740993', '1')).toBe('9007199254740994')
    expect(addDecimal('123456789012345678.123456', '0.000001')).toBe('123456789012345678.123457')
    expect(addDecimal('99999999999999999999', '1')).toBe('100000000000000000000')
  })
  it('小数位不等：对齐后相加，位数取较大者', () => {
    expect(addDecimal('1.5', '2.25')).toBe('3.75')
    expect(addDecimal('0.1', '0.2')).toBe('0.3')
    expect(addDecimal('1', '0.000001')).toBe('1.000001')
    expect(addDecimal('0', '0')).toBe('0')
    expect(addDecimal('0.000000', '0.000000')).toBe('0.000000')
  })
  it('读不到的一律 null：空、非规范、科学计数、前导零、负数、非字符串', () => {
    for (const bad of ['', '1.', '.5', '01', '1e3', ' 1', '+1', '-1', 'abc', '0x10']) expect(addDecimal(bad, '1'), bad).toBeNull()
    expect(addDecimal(undefined, '1')).toBeNull()
    expect(addDecimal('1', null)).toBeNull()
    expect(addDecimal('1', 5)).toBeNull()
  })
})

describe('小数十进制：比较与符号', () => {
  it('按数值比较，小数位不等也对', () => {
    expect(compareDecimal('1.5', '1.50')).toBe(0)
    expect(compareDecimal('2', '10')).toBe(-1) // 字符串字典序会得 1
    expect(compareDecimal('9007199254740993', '9007199254740992')).toBe(1)
    expect(compareDecimal('0.000001', '0.0000009')).toBe(1)
  })
  it('负数', () => {
    expect(compareDecimal('-1.250000', '-0.5')).toBe(-1)
    expect(compareDecimal('-1', '1')).toBe(-1)
    expect(compareDecimal('-0.000000', '0')).toBe(0)
    expect(compareDecimal('-10', '-9')).toBe(-1)
  })
  it('读不到返回 null', () => {
    expect(compareDecimal('x', '1')).toBeNull()
    expect(compareDecimal('1', undefined)).toBeNull()
  })
  it('signOf', () => {
    expect(signOf('-1.250000')).toBe(-1)
    expect(signOf('0.000000')).toBe(0)
    expect(signOf('-0.000000')).toBe(0)
    expect(signOf('3')).toBe(1)
    expect(signOf('')).toBeNull()
  })
  it('isDecimalString', () => {
    expect(isDecimalString('-1.5')).toBe(true)
    expect(isDecimalString('1e3')).toBe(false)
  })
})

describe('小数十进制：分组与精度', () => {
  it('整数部分三位分组，小数与负号保持', () => {
    expect(groupDigits('0')).toBe('0')
    expect(groupDigits('999')).toBe('999')
    expect(groupDigits('1000')).toBe('1,000')
    expect(groupDigits('1234567.891')).toBe('1,234,567.891')
    expect(groupDigits('-1234567.5')).toBe('-1,234,567.5')
    expect(groupDigits('123456789012345678.123456')).toBe('123,456,789,012,345,678.123456')
    expect(groupDigits('12abc')).toBeNull()
    expect(groupDigits('')).toBeNull()
  })
  it('fitScale：补零、去多余的零、不四舍五入', () => {
    expect(fitScale('1.5', 3)).toBe('1.500')
    expect(fitScale('1.500000', 2)).toBe('1.50')
    expect(fitScale('1.234567', 2)).toBe('1.234567') // 多出的位不是零：原样，不舍入
    expect(fitScale('7', 0)).toBe('7')
    expect(fitScale('7.000', 0)).toBe('7')
    expect(fitScale('7', 2)).toBe('7.00')
    expect(fitScale('x', 2)).toBeNull()
  })
  it('formatDecimal：scale 为 null 时按原字符串分组', () => {
    expect(formatDecimal('1234.5', null)).toBe('1,234.5')
    expect(formatDecimal('1234.5', 3)).toBe('1,234.500')
    expect(formatDecimal('bad', null)).toBeNull()
  })
  it('trimFrac：无损去尾零，至少留 minFrac 位', () => {
    expect(trimFrac('-1.250000', 2)).toBe('-1.25')
    expect(trimFrac('2.100000', 2)).toBe('2.10')
    expect(trimFrac('0.000000', 2)).toBe('0.00')
    expect(trimFrac('1.123456', 2)).toBe('1.123456')
    expect(trimFrac('5', 2)).toBe('5.00')
    expect(trimFrac('q', 2)).toBeNull()
  })
})
