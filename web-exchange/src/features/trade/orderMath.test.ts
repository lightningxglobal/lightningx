import { describe, expect, it } from 'vitest'
import { bracketCap, estimateMargin, orderValue, quickQty, reduceOnlyQty, rescale } from './orderMath'

const dec = (value: bigint, scale: number) => ({ value, scale })

describe('orderValue / estimateMargin', () => {
  it('价格×数量落在价格的小数位上，向下取整；保证金向上取整', () => {
    // 65000.00000 × 0.5 = 32500.00000
    expect(orderValue(6500000000n, 50000000n, 8)).toBe(3250000000n)
    // 向下取整：0.00001 × 0.00000001 不足一个最小单位
    expect(orderValue(1n, 1n, 8)).toBe(0n)
    expect(estimateMargin(3250000000n, 10n)).toBe(325000000n)
    expect(estimateMargin(10n, 3n)).toBe(4n)
  })

  it('不经过 number：超过 2^53 的价值仍然精确', () => {
    const big = 9007199254740993n
    expect(orderValue(big, 100000000n, 8)).toBe(big)
    expect(estimateMargin(big, 1n)).toBe(big)
  })
})

describe('rescale', () => {
  it('补零或向零截断', () => {
    expect(rescale(dec(2490000000n, 6), 5)).toBe(249000000n)
    expect(rescale(dec(249n, 2), 5)).toBe(249000n)
    expect(rescale(dec(-12345n, 3), 1)).toBe(-123n)
  })
})

describe('bracketCap', () => {
  const brackets = [
    { notionalUpTo: dec(50000n, 0), maxLeverage: 200 },
    { notionalUpTo: dec(250000n, 0), maxLeverage: 100 },
    { notionalUpTo: dec(1000000n, 0), maxLeverage: 50 },
  ]
  it('取杠杆不高于该档最高杠杆的各档里名义额上限最大的', () => {
    expect(bracketCap(brackets, 10n)).toEqual(dec(1000000n, 0))
    expect(bracketCap(brackets, 100n)).toEqual(dec(250000n, 0))
    expect(bracketCap(brackets, 200n)).toEqual(dec(50000n, 0))
  })
  it('没有哪一档允许这个杠杆、或没有档位：返回 null（这项上限跳过）', () => {
    expect(bracketCap(brackets, 201n)).toBeNull()
    expect(bracketCap([], 10n)).toBeNull()
  })
})

describe('quickQty', () => {
  const base = { free: dec(249000000n, 6), leverage: 10n, pct: 100n, price: 10000000n, priceScale: 5, qtyScale: 8, step: 1000000n, maxOrderNotional: null, leverageCap: null, maxQty: null }
  it('可用 × 杠杆 × 比例 ÷ 价格，按步长向下取整', () => {
    // 249 × 10 ÷ 100 = 24.9 → 步长 0.01
    expect(quickQty(base)).toBe(2490000000n)
    // 25%：6.225 → 6.22
    expect(quickQty({ ...base, pct: 25n })).toBe(622000000n)
  })
  it('不超过单笔名义额上限与杠杆档位上限，取更严的', () => {
    expect(quickQty({ ...base, maxOrderNotional: dec(1000n, 0) })).toBe(1000000000n)
    expect(quickQty({ ...base, maxOrderNotional: dec(1000n, 0), leverageCap: dec(500n, 0) })).toBe(500000000n)
  })
  it('不超过合约的单笔数量上限（max_qty_limit），0 或没有当作没有上限', () => {
    expect(quickQty({ ...base, maxQty: 500000000n })).toBe(500000000n)
    expect(quickQty({ ...base, maxQty: 5000000000n })).toBe(2490000000n)
    expect(quickQty({ ...base, maxQty: 0n })).toBe(2490000000n)
  })
  it('价格或步长无效、结果不足一步：0', () => {
    expect(quickQty({ ...base, price: 0n })).toBe(0n)
    expect(quickQty({ ...base, price: 6500000000n, pct: 25n })).toBe(0n)
  })
})

describe('reduceOnlyQty', () => {
  it('按持仓绝对值的百分比，空仓也按绝对值算，按步长取整', () => {
    expect(reduceOnlyQty(dec(100000000n, 8), 50n, 8, 1000000n)).toBe(50000000n)
    expect(reduceOnlyQty(dec(-100000000n, 8), 100n, 8, 1000000n)).toBe(100000000n)
    expect(reduceOnlyQty(dec(1999999n, 8), 100n, 8, 1000000n)).toBe(1000000n)
    expect(reduceOnlyQty(dec(0n, 8), 100n, 8, 1000000n)).toBe(0n)
  })
})
