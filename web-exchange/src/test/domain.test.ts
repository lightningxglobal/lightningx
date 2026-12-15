import { describe, expect, it } from 'vitest'
import { applyBookDelta, buildBook, depthBasisPoints, emptyBook, toLadder } from '../api/book'
import { aggregateCandles, demoHistory, minVisibleRange, type Candle } from '../features/market/candles'
import { demoBaseBook } from '../features/market/demo'
import { formatFixed } from '../shared/format/fixed'
import { formatTimeUtc } from '../shared/format/time'
import { validateOrder, type OrderForm } from '../features/trade/validate'
import { bookDeltaEvent, events, sym } from './fixtures'

describe('盘口', () => {
  it('qty "0" 清空该档，非零是新的绝对量', () => {
    const b0 = { bids: new Map([[100n, 5n]]), asks: new Map([[200n, 7n], [210n, 1n]]) }
    const b1 = applyBookDelta(b0, { bids: [{ price: 100n, qty: 9n }], asks: [{ price: 200n, qty: 0n }] })
    expect(b1.bids.get(100n)).toBe(9n)
    expect(b1.asks.has(200n)).toBe(false)
    expect(b1.asks.get(210n)).toBe(1n)
    expect(b0.asks.has(200n)).toBe(true) // 不改入参
  })
  it('fixture 的 delta 叠到演示底图上：买价改量、卖价被清空，且 seq_no=6 不重复应用', () => {
    const btc = sym('BTC_USDT')
    const base = demoBaseBook(btc)
    expect(base.asks.has(6513000000n)).toBe(true)
    const once = buildBook(base, events, 'BTC_USDT')
    const twice = buildBook(base, [...events, bookDeltaEvent], 'BTC_USDT')
    expect(twice).toEqual(once)
    expect(once.bids.get(6512345000n)).toBe(100000000n)
    expect(once.asks.has(6513000000n)).toBe(false)
  })
  it('只叠加本合约的 delta', () => {
    const base = demoBaseBook(sym('ETH_USDT'))
    expect(buildBook(base, events, 'ETH_USDT')).toEqual(base)
  })
  it('档位按价排序、最优价贴近价差', () => {
    const book = buildBook(emptyBook(), [], 'X')
    expect(toLadder(book, 5)).toEqual({ asks: [], bids: [], maxQty: 0n })
    const l = toLadder({ bids: new Map([[1n, 1n], [3n, 2n], [2n, 3n]]), asks: new Map([[9n, 4n], [7n, 1n], [8n, 1n]]) }, 2)
    expect(l.bids.map((x) => x.price)).toEqual([3n, 2n])
    expect(l.asks.map((x) => x.price)).toEqual([8n, 7n])
    expect(l.maxQty).toBe(3n)
  })
  it('深度条是 bigint 比例', () => {
    expect(depthBasisPoints(1n, 4n)).toBe(2500n)
    expect(depthBasisPoints(1n, 0n)).toBe(0n)
  })
  it('演示底图的价量都落在各自合约的 tick/step 上', () => {
    for (const s of [sym('BTC_USDT'), sym('ETH_USDT')]) {
      const b = demoBaseBook(s)
      for (const [p, q] of [...b.bids, ...b.asks]) {
        expect(p % s.tickSize).toBe(0n)
        expect(q % s.stepSize).toBe(0n)
      }
    }
  })
})

describe('成交与 K 线', () => {
  const trades = events.flatMap((e) => (e.body.case === 'trade' ? [{ ...e.body.value, seqNo: e.seqNo, tsNs: e.tsNs, symbol: e.symbol }] : []))
  it('trade 事件', () => {
    expect(trades).toHaveLength(1)
    expect(trades[0]).toMatchObject({ tradeId: 5001n, price: 6512345000n, qty: 50000000n, takerSide: 'SIDE_SELL' })
  })
  it('聚合成 1 分钟 K 线', () => {
    const c = aggregateCandles(trades)
    expect(c).toHaveLength(1)
    expect(c[0]).toMatchObject({ time: 1759999980n, open: 6512345000n, close: 6512345000n, volume: 50000000n, demo: false })
  })
  it('同一分钟多笔：OHLC 与成交量', () => {
    const t = (seq: bigint, price: bigint, ns: bigint) => ({ ...trades[0]!, seqNo: seq, tsNs: ns, price, qty: 1n })
    const c = aggregateCandles([t(1n, 10n, 60_000_000_000n), t(2n, 15n, 61_000_000_000n), t(3n, 7n, 62_000_000_000n), t(4n, 9n, 120_000_000_000n)])
    expect(c.map((x) => [x.time, x.open, x.high, x.low, x.close, x.volume])).toEqual([
      [60n, 10n, 15n, 7n, 7n, 3n],
      [120n, 9n, 9n, 9n, 9n, 1n],
    ])
  })
  it('演示历史：确定性、标注为 demo、连续、落在 tick 上', () => {
    const tick = sym('BTC_USDT').tickSize
    const a = demoHistory(6512345000n, tick, 1759999980n, 90)
    expect(demoHistory(6512345000n, tick, 1759999980n, 90)).toEqual(a)
    expect(a).toHaveLength(90)
    expect(a.every((c) => c.demo)).toBe(true)
    expect(a.at(-1)?.close).toBe(6512345000n)
    expect(a.at(-1)?.time).toBe(1759999980n - 60n)
    for (let i = 1; i < a.length; i++) expect(a[i]?.open).toBe(a[i - 1]?.close)
    expect(a.every((c) => c.high >= c.low && c.low > 0n && c.open % tick === 0n)).toBe(true)
  })
  it('时间格式化', () => {
    expect(formatTimeUtc(1760000000000001000n)).toBe('08:53:20.000001')
  })
})

describe('下单校验：按各合约自己的 tick / step / min_qty', () => {
  const form = (patch: Partial<OrderForm>): OrderForm => ({
    side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '65123.45', qty: '1', ...patch,
  })
  const btc = sym('BTC_USDT')
  const eth = sym('ETH_USDT')

  it('合法输入给出线上整数值', () => {
    const r = validateOrder(form({}), btc)
    expect(r).toEqual({ ok: true, spec: { side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: 6512345000n, qty: 100000000n } })
  })
  it('价格不是 tick 整数倍', () => {
    // BTC tick=1000 / scale 5 即 0.01；65123.455 超出 5 位里的最后两位？5 位小数下 65123.45500 不是 0.01 的整数倍
    const r = validateOrder(form({ price: '65123.455' }), btc)
    expect(r).toMatchObject({ ok: false, errors: { price: { key: 'validate.priceTick', tick: '0.01000' } } })
  })
  it('小数位超过合约精度', () => {
    expect(validateOrder(form({ price: '1.123456' }), btc)).toMatchObject({ ok: false, errors: { price: { key: 'validate.priceDecimals', scale: '5' } } })
  })
  it('数量：低于 min_qty、不是 step 整数倍', () => {
    expect(validateOrder(form({ qty: '0.001' }), btc)).toMatchObject({ ok: false, errors: { qty: { key: 'validate.qtyMin' } } })
    // step=0.01，min=0.01
    expect(validateOrder(form({ qty: '0.015' }), btc)).toMatchObject({ ok: false, errors: { qty: { key: 'validate.qtyStep' } } })
    expect(validateOrder(form({ qty: '0.01' }), btc).ok).toBe(true)
  })
  it('同一输入在两个合约上结果不同——规则来自合约，不是写死的', () => {
    // 65123.45：BTC tick=0.01 合法；ETH price_scale=4，tick=0.001，合法但整数值不同
    const b = validateOrder(form({}), btc)
    const e = validateOrder(form({}), eth)
    if (!b.ok || !e.ok) throw new Error('两边都应合法')
    expect(b.spec.price).toBe(6512345000n)
    expect(e.spec.price).toBe(651234500n)
    // 0.0005 对 ETH 的 tick(0.001) 非法，对 BTC 则超出精度
    expect(validateOrder(form({ price: '3000.0005', qty: '0.001' }), eth)).toMatchObject({ ok: false, errors: { price: { key: 'validate.priceTick' } } })
    expect(validateOrder(form({ price: '3000.0005' }), btc).ok).toBe(false)
  })
  it('数量精度：ETH qty_scale=6，BTC qty_scale=8', () => {
    expect(validateOrder(form({ qty: '0.0000001', price: '3000' }), eth)).toMatchObject({ ok: false, errors: { qty: { key: 'validate.qtyDecimals', scale: '6' } } })
  })
  it('空值、非数字、负数', () => {
    expect(validateOrder(form({ price: '', qty: '' }), btc)).toMatchObject({ ok: false, errors: { price: { key: 'validate.priceEmpty' }, qty: { key: 'validate.qtyEmpty' } } })
    expect(validateOrder(form({ price: 'abc', qty: '-1' }), btc)).toMatchObject({ ok: false })
    expect(validateOrder(form({ price: '0' }), btc)).toMatchObject({ ok: false, errors: { price: { key: 'validate.pricePositive' } } })
  })
  it('市价单按市价数量规则校验并固定为无价格的 IOC', () => {
    const draft = form({ type: 'ORDER_TYPE_MARKET', price: '' })
    const quantity = (value: bigint) => ({ value, scale: btc.qtyScale })
    const rules = {
      protectionBandBps: 150,
      minQty: quantity(1000000n), maxQty: quantity(100000000n), qtyStep: quantity(1000000n),
    }
    expect(validateOrder(draft, btc, rules)).toMatchObject({
      ok: true, spec: { type: 'ORDER_TYPE_MARKET', tif: 'TIME_IN_FORCE_IOC', price: null, qty: 100000000n },
    })
    expect(validateOrder(draft, btc)).toEqual({ ok: false, errors: { qty: { key: 'validate.marketUnavailable' } } })
  })
  it('超过 2^53 的价格不丢精度', () => {
    // 90000000.00000001 USDT，scale 8 的合约才会有；这里直接验证整数域比较
    const big = { ...btc, priceScale: 8, tickSize: 1n }
    const r = validateOrder(form({ price: '90071992.54740993' }), big)
    expect(r.ok && r.spec.price).toBe(9007199254740993n)
    expect(formatFixed(9007199254740993n, 8)).toBe('90071992.54740993')
  })
})

describe('价格轴最小可见区间（只改缩放，不造数据）', () => {
  const c = (low: bigint, high: bigint): Candle => ({ time: 0n, open: low, high, low, close: high, volume: 1n, demo: false })
  const tick = 1000n
  it('没有 K 线：没有区间，空就是空', () => {
    expect(minVisibleRange([], tick)).toBeNull()
  })
  it('一根开=高=低=收的 K 线：以它为中心给出可见区间', () => {
    const p = 6512450000n
    const r = minVisibleRange([c(p, p)], tick)
    expect(r).toEqual({ low: p - 6512450n, high: p + 6512450n }) // 0.1% 比 10 个 tick 大
    expect(r && r.high - r.low).toBeGreaterThan(0n)
  })
  it('价格很低时取 10 个 tick', () => {
    const r = minVisibleRange([c(5000n, 5000n)], tick)
    expect(r).toEqual({ low: 5000n - 10000n, high: 5000n + 10000n })
  })
  it('数据本身已经够宽：不干预', () => {
    expect(minVisibleRange([c(6500000000n, 6530000000n)], tick)).toBeNull()
  })
  it('多根但全在一个价位：同样给区间；不修改入参', () => {
    const cs = [c(100000n, 100000n), c(100000n, 100000n)]
    expect(minVisibleRange(cs, tick)).not.toBeNull()
    expect(cs).toHaveLength(2)
  })
})
