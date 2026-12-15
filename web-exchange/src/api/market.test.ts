import { describe, expect, it } from 'vitest'
import { fundingFromWire, fundingHistoryFromWire, indexFromWire, klineFrameFromWire as marketFrame, markFromWire, marketFrameFromWire, tickerFromWire } from './market'

const ticker = { symbol: 'BTC_USDT', available: true, open: '100.00000', high: '105.00000', low: '90.00000', last: '98.75000', change: '-1.25000', change_pct: '-1.250000', volume: '1.50000000', quote_volume: '123.456789', trade_count: '42', bid_price: '98.74900', bid_qty: '1', ask_price: '98.75100', ask_qty: '1', window_start_ns: '1000', window_end_ns: '2000' }
const funding = { symbol: 'BTC_USDT', round_id: '7', settled_rate: '0.00010000', settled_at_ns: '1', coverage: '1000', available: true, predicted_round_id: '8', predicted_rate: '0.00012000', next_settlement_ns: '1793503600000000000', predicted_as_of_ns: '1', predicted_coverage: '1000', predicted_available: true, projection_seq: '1' }

describe('market wire decoders', () => {
  it('keeps every price and quantity as a scaled bigint with its own precision', () => {
    const t = tickerFromWire(ticker)
    expect(t?.last).toEqual({ value: 9875000n, scale: 5 })
    expect(t?.change).toEqual({ value: -125000n, scale: 5 })
    expect(t?.changePct).toEqual({ value: -1250000n, scale: 6 })
    expect(t?.quoteVolume).toEqual({ value: 123456789n, scale: 6 })
  })

  it('does not lose precision above 2^53', () => {
    expect(tickerFromWire({ ...ticker, high: '90071992547409.93' })?.high.value).toBe(9007199254740993n)
  })

  it('available:false means no trustworthy data, not zeros', () => {
    expect(tickerFromWire({ symbol: 'BTC_USDT', available: false })).toBeNull()
    expect(indexFromWire({ symbol: 'X', index_price: '0.00000', available: false })).toBeNull()
    expect(markFromWire({ symbol: 'X', mark_price: '0.00000', index_price: '0.00000', available: false })).toBeNull()
  })

  it('rejects malformed numbers instead of guessing', () => {
    expect(() => tickerFromWire({ ...ticker, last: '1e5' })).toThrow()
    expect(() => tickerFromWire({ ...ticker, last: 98.75 })).toThrow()
    expect(() => tickerFromWire({ available: true })).toThrow()
  })

  it('decodes funding with the settled and predicted halves independent', () => {
    expect(fundingFromWire(funding)).toEqual({ settled: { value: 10000n, scale: 8 }, predicted: { value: 12000n, scale: 8 }, nextSettlementNs: 1793503600000000000n })
    const f = fundingFromWire({ ...funding, available: false, predicted_available: false, next_settlement_ns: '0' })
    expect(f).toEqual({ settled: null, predicted: null, nextSettlementNs: null })
  })

  it('reads market frames by channel; stale marks lose the data; unrelated frames are ignored', () => {
    expect(marketFrameFromWire({ channel: 'ticker.BTC_USDT', type: 'ticker', data: ticker })).toMatchObject({ kind: 'ticker', symbol: 'BTC_USDT', stale: false })
    expect(marketFrameFromWire({ channel: 'funding.BTC_USDT', type: 'stale' })).toEqual({ kind: 'funding', symbol: 'BTC_USDT', stale: true })
    expect(marketFrameFromWire({ channel: 'mark.BTC_USDT', type: 'resumed' })).toBeNull()
    expect(marketFrameFromWire({ channel: 'depth.BTC_USDT', type: 'snapshot' })).toBeNull()
    expect(marketFrameFromWire('x')).toBeNull()
  })
})

describe('kline frames (prev / last keys)', () => {
  const c = { open_time_ns: '1793499960000000000', open: '65000.00000', high: '65100.00000', low: '64900.00000', close: '65050.00000', volume: '1.20000000', quote_volume: '78060.000000', trade_count: '3' }
  const frame = (data: Record<string, unknown>) => ({ channel: 'kline.BTC_USDT.1m', type: 'kline', data: { symbol: 'BTC_USDT', closed: false, ...data } })

  it('a snapshot carries last_kline_* (also when the candle is null); an update carries prev_kline_* and its own key', () => {
    const snap = marketFrame(frame({ snapshot: true, kline_seq: '43', candle: null, last_kline_seq: '43', last_kline_open_time_ns: '1793499960000000000', last_kline_closed: true }))
    expect(snap).toMatchObject({ snapshot: true, candle: null, last: { seq: 43n, openTimeNs: 1793499960000000000n, closed: true } })
    const upd = marketFrame(frame({ snapshot: false, kline_seq: '44', candle: c, prev_kline_seq: '43', prev_kline_open_time_ns: '1793499960000000000', prev_kline_closed: false }))
    expect(upd).toMatchObject({ snapshot: false, key: { seq: 44n, openTimeNs: 1793499960000000000n, closed: false }, prev: { seq: 43n, openTimeNs: 1793499960000000000n, closed: false } })
  })

  it('prev_kline_closed: false must be present as a boolean; any missing, null or ill-typed component makes the previous key null (malformed)', () => {
    const base = { snapshot: false, kline_seq: '44', candle: c, prev_kline_seq: '43', prev_kline_open_time_ns: '1', prev_kline_closed: false }
    expect(marketFrame(frame(base))).toMatchObject({ prev: { closed: false } })
    for (const drop of ['prev_kline_seq', 'prev_kline_open_time_ns', 'prev_kline_closed']) {
      const rest: Record<string, unknown> = { ...base }
      delete rest[drop]
      expect(marketFrame(frame(rest))).toMatchObject({ prev: null })
      expect(marketFrame(frame({ ...base, [drop]: null }))).toMatchObject({ prev: null })
    }
    expect(marketFrame(frame({ ...base, prev_kline_seq: 43 }))).toMatchObject({ prev: null }) // 数字不是整数字符串
    expect(marketFrame(frame({ ...base, prev_kline_closed: 'false' }))).toMatchObject({ prev: null })
    expect(marketFrame(frame({ ...base, prev_kline_seq: 'x' }))).toMatchObject({ prev: null })
    // 序号只收非负整数字符串：小数串、负数、空串、指数写法都不是
    for (const bad of ['1.5', '-1', '', '1e3', ' 1', '+1']) expect(marketFrame(frame({ ...base, prev_kline_seq: bad }))).toMatchObject({ prev: null })
    expect(marketFrame(frame({ ...base, kline_seq: '4.5' }))).toMatchObject({ key: null })
  })

  it('an update without a candle or kline_seq has no own key; a snapshot without last_kline_* has last null', () => {
    expect(marketFrame(frame({ snapshot: false, kline_seq: '44', candle: null, prev_kline_seq: '43', prev_kline_open_time_ns: '1', prev_kline_closed: false }))).toMatchObject({ key: null })
    expect(marketFrame(frame({ snapshot: false, candle: c, prev_kline_seq: '43', prev_kline_open_time_ns: '1', prev_kline_closed: false }))).toMatchObject({ key: null })
    expect(marketFrame(frame({ snapshot: true, kline_seq: '43', candle: null }))).toMatchObject({ last: null })
    expect(marketFrame(frame({ kline_seq: '44', candle: c }))).toMatchObject({ snapshot: false, prev: null }) // 旧实例：没有 snapshot、没有前驱键
  })

  it('sequences and times above 2^53 stay exact (bigint, never number)', () => {
    const f = marketFrame(frame({ snapshot: true, kline_seq: '9007199254740993', candle: null, last_kline_seq: '9007199254740993', last_kline_open_time_ns: '9007199254740995', last_kline_closed: false }))
    expect(f).toMatchObject({ last: { seq: 9007199254740993n, openTimeNs: 9007199254740995n } })
  })

  it('stale marks and other channels', () => {
    expect(marketFrame({ channel: 'kline.BTC_USDT.1m', type: 'stale' })).toEqual({ symbol: 'BTC_USDT', stale: true })
    expect(marketFrame({ channel: 'kline.BTC_USDT.5m', type: 'kline', data: {} })).toBeNull()
  })
})

describe('funding history decoding', () => {
  const page = { symbol: 'BTC_USDT', data: [{ round_id: '7', settled_rate: '-0.00010000', settled_at_ns: '1793500000000000000', coverage: '1000', degraded: false, unpriced: true, fallback: false }], next_cursor: 'abc', retained_from_ns: '10', logged_through_ns: '9007199254740993' }

  it('keeps rates as scaled bigints (8 decimals, signed), times and coverage as bigint, and a cursor only when non-empty', () => {
    const p = fundingHistoryFromWire(page)
    expect(p.rounds[0]).toEqual({ roundId: 7n, settledRate: { value: -10000n, scale: 8 }, settledAtNs: 1793500000000000000n, coverage: 1000n, degraded: false, unpriced: true, fallback: false })
    expect(p.nextCursor).toBe('abc')
    expect(p.loggedThroughNs).toBe(9007199254740993n) // 2^53 以上不丢精度
    expect(fundingHistoryFromWire({ ...page, next_cursor: '' }).nextCursor).toBeNull()
  })

  it.each([
    ['data not an array', { ...page, data: {} }],
    ['next_cursor missing', { ...page, next_cursor: undefined }],
    ['a rate as a number', { ...page, data: [{ ...page.data[0], settled_rate: -0.0001 }] }],
    ['a flag missing', { ...page, data: [{ ...page.data[0], fallback: undefined }] }],
    ['a flag as a string', { ...page, data: [{ ...page.data[0], degraded: 'false' }] }],
    ['logged_through_ns missing', { ...page, logged_through_ns: undefined }],
  ])('rejects %s', (_n, bad) => {
    expect(() => fundingHistoryFromWire(bad)).toThrow()
  })
})
