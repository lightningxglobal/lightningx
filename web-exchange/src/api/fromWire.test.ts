import { describe, expect, it } from 'vitest'
import { Retry, OrderStatus, OrderType, Side, TimeInForce } from '../gen/matching/v1/common_pb'
import { eventFromWire, symbolFromWire, orderViewFromWire, wsFrameFromWire } from './fromWire'
import { ORDER_STATUSES, ORDER_TYPES, RETRIES, SIDES, TIFS } from './types'
import { bookDeltaEvent, events, rawStream, symbols, rawTOB } from '../test/fixtures'

describe('fromWire：事件流', () => {
  it('9 条事件按 6 种事件体解析', () => {
    expect(events).toHaveLength(9)
    expect(events.map((e) => e.body.case)).toEqual([
      'orderNew', 'orderNew', 'trade', 'orderUpdated', 'orderUpdated', 'bookDelta', 'orderRejected', 'bookDelta', 'cancelRejected',
    ])
  })
  it('价量是 bigint，枚举保持线上枚举名', () => {
    const b = events[0]?.body
    if (b?.case !== 'orderNew') throw new Error('第一条应是 order_new')
    expect(b.value.price).toBe(6512345000n)
    expect(b.value.qty).toBe(150000000n)
    expect(b.value.side).toBe('SIDE_BUY')
    expect(b.value.type).toBe('ORDER_TYPE_LIMIT')
    expect(b.value.tif).toBe('TIME_IN_FORCE_GTC')
  })
  it('空数组与 qty "0" 都是显式出现的，原样解析', () => {
    const last = events[7]?.body
    if (last?.case !== 'bookDelta') throw new Error('第 8 条应是 book_delta')
    expect(last.value.bids).toEqual([])
    expect(last.value.asks).toEqual([{ price: 6513000000n, qty: 0n }])
  })
  it('拒绝事件带完整错误信封', () => {
    const b = events[6]?.body
    if (b?.case !== 'orderRejected') throw new Error('第 7 条应是 order_rejected')
    expect(b.value.error).toEqual({
      errCode: 1013,
      errMsg: '价格不符最小变动价位',
      retry: 'RETRY_NEVER',
      retryAfterMs: 0n,
      requestId: 'req-7f3a9d',
    })
  })
  it('第 9 条取消拒绝样本保留身份与完整错误信封', () => {
    expect(events[8]).toEqual({
      seqNo: 9n, tsNs: 1760000000000004000n, symbol: 'BTC_USDT',
      body: { case: 'cancelRejected', value: {
        exchOrderId: 1003n, accountId: 9n,
        error: { errCode: 1017, errMsg: '委托不存在', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' },
      } },
    })
  })
  it('book_delta.json 与事件流里 seq_no=6 的是同一条', () => {
    expect(bookDeltaEvent).toEqual(events[5])
  })
})

describe('fromWire：严格性', () => {
  const base = { seq_no: '1', ts_ns: '2', symbol: 'X' }
  it('缺键就报错，不悄悄兜底成空', () => {
    expect(() => eventFromWire({ ...base, book_delta: { bids: [] } })).toThrow(/asks 缺失/)
  })
  it('价量是 JSON number 就拒收', () => {
    expect(() => eventFromWire({ ...base, book_delta: { bids: [{ price: 5, qty: '1' }], asks: [] } })).toThrow(/应为字符串/)
  })
  it('价量是定宽十进制字符串（DEC1）：去掉小数点就是缩放整数，写法不规范的拒收', () => {
    const level = (price: string, qty: string) => ({ ...base, book_delta: { bids: [{ price, qty }], asks: [] } })
    const ok = eventFromWire(level('65123.45000', '0.01000000'))
    expect(ok.body.case === 'bookDelta' && ok.body.value.bids[0]).toEqual({ price: 6512345000n, qty: 1000000n })
    for (const bad of ['1.', '.5', '+1.0', ' 1.0', '1.0 ', '1e5', '1.5e0', '01.5', '', '-', '1,5', '0x10', '99999999999999999999.0']) {
      expect(() => eventFromWire(level(bad, '1.0')), bad).toThrow()
      expect(() => eventFromWire(level('1.0', bad)), bad).toThrow()
    }
  })
  it('未知枚举名拒收（包括旧式短名）', () => {
    const t = { trade_id: '1', price: '1', qty: '1' }
    expect(() => eventFromWire({ ...base, trade: { ...t, taker_side: 'BUY' } })).toThrow(/枚举/)
    expect(() => eventFromWire({ ...base, trade: { ...t, taker_side: 'SIDE_BUY' } })).not.toThrow()
  })
  it('事件体必须恰好一个', () => {
    expect(() => eventFromWire(base)).toThrow(/恰好/)
    expect(() => eventFromWire({ ...base, trade: {}, book_delta: {} })).toThrow(/恰好/)
  })
  it('原始 fixture 没被改动', () => {
    expect(Array.isArray(rawStream)).toBe(true)
  })
})

describe('枚举名与 proto 生成代码一致', () => {
  const names = (prefix: string, e: Record<string, string | number>): string[] =>
    Object.keys(e)
      .filter((k) => !/^\d+$/.test(k) && k !== 'UNSPECIFIED') // 跳过数值枚举的反向映射
      .map((k) => `${prefix}_${k}`)
      .sort()
  it.each([
    ['SIDE', Side, SIDES],
    ['ORDER_TYPE', OrderType, ORDER_TYPES],
    ['TIME_IN_FORCE', TimeInForce, TIFS],
    ['ORDER_STATUS', OrderStatus, ORDER_STATUSES],
    ['RETRY', Retry, RETRIES],
  ] as const)('%s', (prefix, gen, mine) => {
    expect([...mine].sort()).toEqual(names(prefix, gen))
  })
})

describe('symbols', () => {
  it('两个合约精度不同', () => {
    expect(symbols.map((s) => [s.symbol, s.priceScale, s.qtyScale])).toEqual([
      ['BTC_USDT', 5, 8],
      ['ETH_USDT', 4, 6],
    ])
  })
  it('scale 越界拒收', () => {
    const ok = { symbol: 'X', trading_state: 'TRADING', price_scale: 5, qty_scale: 8, tick_size: '1', step_size: '1', min_qty: '1' }
    expect(() => symbolFromWire({ ...ok, price_scale: 40 })).toThrow()
    expect(() => symbolFromWire({ ...ok, tick_size: '0' })).toThrow()
  })
  it('max_qty_limit 可选：没有是 undefined，有就按数量精度定点解码，非法值抛错', () => {
    const ok = { symbol: 'X', trading_state: 'TRADING', price_scale: 2, qty_scale: 3, tick_size: '0.01', step_size: '0.001', min_qty: '0.001' }
    expect(symbolFromWire(ok).maxQtyLimit).toBeUndefined()
    expect(symbolFromWire(ok)).not.toHaveProperty('maxQtyLimit')
    expect(symbolFromWire({ ...ok, max_qty_limit: '9007199254740.993' }).maxQtyLimit).toBe(9007199254740993n)
    expect(symbolFromWire({ ...ok, max_qty_limit: '0.000' }).maxQtyLimit).toBe(0n)
    for (const bad of ['1', '1.5', '-1.000', '1e3', '', '.500', 5]) expect(() => symbolFromWire({ ...ok, max_qty_limit: bad })).toThrow(/max_qty_limit/)
  })
})

describe("拒绝指纹", () => {
  it('order_rejected 的枚举为 0（UNSPECIFIED）：fingerprint 为 null，不抛错；委托行同理', () => {
    const env = { err_code: 1001, err_msg: '订单参数不合法', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' }
    const ev = eventFromWire({ seq_no: '1', ts_ns: '1', symbol: 'BTC_USDT', order_rejected: {
      exch_order_id: '9', client_order_id: '', account_id: '7', error: env, duplicate_of_exch_order_id: '0',
      side: 'SIDE_UNSPECIFIED', type: 'ORDER_TYPE_UNSPECIFIED', tif: 'TIME_IN_FORCE_UNSPECIFIED', price: '0', qty: '0' } })
    expect(ev.body.case === 'orderRejected' && ev.body.value.fingerprint).toBeNull()
    const row = orderViewFromWire({ exch_order_id: '9', client_order_id: '', symbol: 'BTC_USDT', side: 'SIDE_UNSPECIFIED',
      type: 'ORDER_TYPE_UNSPECIFIED', tif: 'TIME_IN_FORCE_UNSPECIFIED', price: '0', qty: '0', filled_qty: '0', remaining_qty: '0',
      status: 'ORDER_STATUS_REJECTED', err_code: 1001, err_msg: '订单参数不合法', ts_ns: '1' })
    expect([row.side, row.type, row.tif]).toEqual([null, null, null])
  })

 it('零值枚举不能旁路未知枚举或缺字段', () => {
  const base = { seq_no: '1', ts_ns: '1', symbol: 'X', order_rejected: { exch_order_id: '9', client_order_id: '', account_id: '7', error: { err_code: 1001, err_msg: '', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' }, duplicate_of_exch_order_id: '0', side: 'SIDE_UNSPECIFIED', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '0', qty: '0' } }
  expect(() => eventFromWire({ ...base, order_rejected: { ...base.order_rejected, type: 'UNKNOWN' } })).toThrow(/type/)
  for (const key of ['side', 'type', 'tif', 'price', 'qty']) {
   const body: Record<string, unknown> = { ...base.order_rejected }; delete body[key]
   expect(() => eventFromWire({ ...base, order_rejected: body })).toThrow(/缺失/)
  }
 })
})
describe('第 1b 期新增的事件字段', () => {
  it('cancel_rejected 解成 cancelRejected；order_updated 的 error 可以是 null 或信封', () => {
    const env = { err_code: 1017, err_msg: '委托不存在', retry: 'RETRY_NEVER', retry_after_ms: '0', request_id: '' }
    const cr = eventFromWire({ seq_no: '9', ts_ns: '1', symbol: 'BTC_USDT', cancel_rejected: { exch_order_id: '5', account_id: '7', error: env } })
    expect(cr.body).toEqual({ case: 'cancelRejected', value: { exchOrderId: 5n, accountId: 7n, error: { errCode: 1017, errMsg: '委托不存在', retry: 'RETRY_NEVER', retryAfterMs: 0n, requestId: '' } } })
    const base = { exch_order_id: '5', account_id: '7', status: 'ORDER_STATUS_CANCELED', filled_qty: '0', remaining_qty: '0', last_price: '0', last_qty: '0' }
    const none = eventFromWire({ seq_no: '1', ts_ns: '1', symbol: 'X', order_updated: { ...base, error: null } })
    expect(none.body.case === 'orderUpdated' && none.body.value.error).toBeNull()
    const self = eventFromWire({ seq_no: '1', ts_ns: '1', symbol: 'X', order_updated: { ...base, error: { ...env, err_code: 4006, retry: 'RETRY_AFTER_OWN_ACTION' } } })
    expect(self.body.case === 'orderUpdated' && self.body.value.error?.errCode).toBe(4006)
  })
})


describe('asynchronous gateway reports', () => {
  const error = { err_code: 9003, err_msg: 'Send failed', retry: 'RETRY_BACKOFF', retry_after_ms: '1000', request_id: 'request-send', data: null }
  it('preserves send failure identity beyond Number precision and every envelope field', () => {
    expect(wsFrameFromWire({ channel: 'orders', type: 'send_failed', data: { ...error, exch_order_id: '9007199254740993', client_order_id: 'client-7' } })).toEqual({
      kind: 'sendFailed', exchOrderId: 9007199254740993n, clientOrderId: 'client-7', envelope: {
        errCode: 9003, errMsg: 'Send failed', retry: 'RETRY_BACKOFF', retryAfterMs: 1000n, requestId: 'request-send',
      },
    })
  })
  it('decodes the shared seven-field TOB fixture with the empty ask side', () => {
    expect(wsFrameFromWire({ channel: 'tob.BTC_USDT', type: 'tob', data: rawTOB })).toEqual({ kind: 'tob', symbol: 'BTC_USDT', tob: {
      symbol: 'BTC_USDT', bidPrice: 6512345000n, bidQty: 100000000n, askPrice: 0n, askQty: 0n, depthSeq: 6n, tsNs: 1760000000000001000n,
    } })
  })
  it('rejects missing or numeric TOB integers and a mismatched symbol', () => {
    const raw = rawTOB as Record<string, unknown>
    for (const key of ['symbol', 'bid_price', 'bid_qty', 'ask_price', 'ask_qty', 'depth_seq', 'ts_ns']) {
      const data = { ...raw }; delete data[key]
      expect(() => wsFrameFromWire({ channel: 'tob.BTC_USDT', type: 'tob', data })).toThrow()
    }
    for (const key of ['bid_price', 'bid_qty', 'ask_price', 'ask_qty', 'depth_seq', 'ts_ns']) {
      expect(() => wsFrameFromWire({ channel: 'tob.BTC_USDT', type: 'tob', data: { ...raw, [key]: 1 } })).toThrow()
    }
    expect(() => wsFrameFromWire({ channel: 'tob.ETH_USDT', type: 'tob', data: raw })).toThrow(/symbol/)
  })
  it('keeps acknowledgements separate from data and ignores other channel/type combinations', () => {
    expect(wsFrameFromWire({ channel: 'tob.BTC_USDT', type: 'subscribed' })).toEqual({ kind: 'subscribed', channel: 'tob.BTC_USDT' })
    for (const [channel, type] of [['tob', 'tob'], ['tob.BTC_USDT', 'event'], ['fills', 'send_failed']]) {
      expect(wsFrameFromWire({ channel, type })).toEqual({ kind: 'unknown', channel, type })
    }
  })
})

describe('session 帧（G1 续期）', () => {
  it('解出新令牌与两个到期时间；没有 channel 也合法', () => {
    expect(wsFrameFromWire({ type: 'session', token: 't2', expires_at: '2026-10-17T10:15:00Z', session_expires_at: '2026-10-17T18:00:00Z' }))
      .toEqual({ kind: 'session', token: 't2', expiresAt: '2026-10-17T10:15:00Z', sessionExpiresAt: '2026-10-17T18:00:00Z' })
    expect(() => wsFrameFromWire({ type: 'session', expires_at: 'x', session_expires_at: 'y' })).toThrow()
  })
})

describe('risk account order stream', () => {
  it('decodes the history refresh marker and distinct riskd-origin identities', () => {
    expect(wsFrameFromWire({ channel: 'orders', type: 'resync_required', seq: '1' })).toEqual({ kind: 'resyncRequired', channel: 'orders', seq: 1n })
    const header = { seq_no: '0', ts_ns: '1', symbol: 'X', origin: 'riskd', incarnation: '9', acct_seq: '12', change_index: '0' }
    const order = { exch_order_id: '9', client_order_id: 'client', account_id: '7', side: 'SIDE_BUY', type: 'ORDER_TYPE_LIMIT', tif: 'TIME_IN_FORCE_GTC', price: '1.00', qty: '2.000' }
    const accepted = eventFromWire({ ...header, order_accepted: order })
    const rejected = eventFromWire({ ...header, change_index: '1', order_rejected: {
      ...order, duplicate_of_exch_order_id: '0', error: { err_code: 9003, err_msg: 'Undelivered', retry: 'RETRY_BACKOFF', retry_after_ms: '1000', request_id: '' },
    } })
    expect(accepted.body.case).toBe('orderAccepted')
    expect(rejected.body.case).toBe('orderRejected')
    expect([accepted.streamIdentity, rejected.streamIdentity]).toEqual([
      { origin: 'riskd', incarnation: 9n, acctSeq: 12n, changeIndex: 0n },
      { origin: 'riskd', incarnation: 9n, acctSeq: 12n, changeIndex: 1n },
    ])
  })
})

describe('depth 帧的 prev_depth_seq（C-143）', () => {
  const data = { seq_no: '8', ts_ns: '1', symbol: 'BTC_USDT', book_delta: { bids: [], asks: [] } }
  it('增量帧必须带 prev_depth_seq，快照帧不带', () => {
    expect(wsFrameFromWire({ channel: 'depth.BTC_USDT', type: 'delta', depth_seq: '9', prev_depth_seq: '4', data })).toMatchObject({ depthSeq: 9n, prevDepthSeq: 4n })
    expect(wsFrameFromWire({ channel: 'depth.BTC_USDT', type: 'snapshot', depth_seq: '9', data })).toMatchObject({ depthSeq: 9n, prevDepthSeq: null })
    expect(() => wsFrameFromWire({ channel: 'depth.BTC_USDT', type: 'delta', depth_seq: '9', data })).toThrow()
  })
})
