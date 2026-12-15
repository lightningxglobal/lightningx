// 线路格式（snake_case + 字符串整数 + 枚举名，REST/WS 与 fixture 同形）-> 本地类型（camelCase + bigint）。
// 解析一律严格：缺键、类型不对、未知枚举名都抛错，不做 `?? []` 之类的悄悄兜底——
// fixture 用 EmitUnpopulated 生成，空数组与 "0" 都是显式出现的。
import { parseFixed, parseWireDecimal } from '../shared/format/fixed'
import {
  ORDER_STATUSES,
  ORDER_TYPES,
  RETRIES,
  SIDES,
  TIFS,
  type BookDelta,
  type ErrorEnvelope,
  type EventBody,
  type MatchEvent,
  type OrderNew,
  type OrderRejected,
  type OrderFingerprint,
  type CancelRejected,
  type OrderUpdated,
  type PriceLevel,
  type SymbolInfo,
  type Trade,
  type TopOfBook,
  type Fill,
  type Kline,
  type OrderView,
  type WsFrame,
  LIQUIDITY_ROLES,
} from './types'

type Obj = Record<string, unknown>

function obj(v: unknown, path: string): Obj {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new Error(`${path} 应为对象`)
  return v as Obj
}

function field(o: Obj, key: string, path: string): unknown {
  if (!Object.hasOwn(o, key)) throw new Error(`${path}.${key} 缺失`)
  return o[key]
}

function str(o: Obj, key: string, path: string): string {
  const v = field(o, key, path)
  // 价量若以 JSON number 出现，说明 JSON.parse 可能已经丢过精度——宁可拒收
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串，实际 ${typeof v}`)
  return v
}

function int64(o: Obj, key: string, path: string): bigint {
  return parseFixed(str(o, key, path))
}

/** 价格、数量、成交量：十进制定宽字符串（DEC1）。标识、序号、时间戳、计数仍用 int64。 */
function decimal(o: Obj, key: string, path: string): bigint {
  return parseWireDecimal(str(o, key, path))
}

function smallInt(o: Obj, key: string, path: string): number {
  const v = field(o, key, path)
  if (typeof v !== 'number' || !Number.isSafeInteger(v)) throw new Error(`${path}.${key} 应为整数`)
  return v
}

function enumName<T extends string>(o: Obj, key: string, path: string, allowed: readonly T[]): T {
  const v = str(o, key, path)
  const hit = allowed.find((a) => a === v)
  if (hit === undefined) throw new Error(`${path}.${key} 不是已知枚举名：${v}`)
  return hit
}

function list(o: Obj, key: string, path: string): unknown[] {
  const v = field(o, key, path)
  if (!Array.isArray(v)) throw new Error(`${path}.${key} 应为数组（空列表也要显式给出 []）`)
  return v
}

function level(v: unknown, path: string): PriceLevel {
  const o = obj(v, path)
  return { price: decimal(o, 'price', path), qty: decimal(o, 'qty', path) }
}

export function errorEnvelope(v: unknown, path: string): ErrorEnvelope {
  const o = obj(v, path)
  return {
    errCode: smallInt(o, 'err_code', path),
    errMsg: str(o, 'err_msg', path),
    retry: enumName(o, 'retry', path, RETRIES),
    retryAfterMs: int64(o, 'retry_after_ms', path),
    requestId: str(o, 'request_id', path),
  }
}

function accepted(o: Obj, p: string): OrderNew {
  return {
    exchOrderId: int64(o, 'exch_order_id', p),
    clientOrderId: str(o, 'client_order_id', p),
    accountId: int64(o, 'account_id', p),
    side: enumName(o, 'side', p, SIDES),
    type: enumName(o, 'type', p, ORDER_TYPES),
    tif: enumName(o, 'tif', p, TIFS),
    price: decimal(o, 'price', p),
    qty: decimal(o, 'qty', p),
  }
}

function rejected(o: Obj, p: string): OrderRejected {
  return {
    exchOrderId: int64(o, 'exch_order_id', p),
    clientOrderId: str(o, 'client_order_id', p),
    accountId: int64(o, 'account_id', p),
    error: errorEnvelope(field(o, 'error', p), `${p}.error`),
    duplicateOfExchOrderId: int64(o, 'duplicate_of_exch_order_id', p),
    fingerprint: fingerprint(o, p),
  }
}

/** 被拒单的指纹：枚举为合法零值时没有指纹，未知枚举或缺键仍拒收。 */
function fingerprint(o: Obj, p: string): OrderFingerprint | null {
  const side = enumName(o, 'side', p, [...SIDES, 'SIDE_UNSPECIFIED'] as const)
  const type = enumName(o, 'type', p, [...ORDER_TYPES, 'ORDER_TYPE_UNSPECIFIED'] as const)
  const tif = enumName(o, 'tif', p, [...TIFS, 'TIME_IN_FORCE_UNSPECIFIED'] as const)
  const price = decimal(o, 'price', p)
  const qty = decimal(o, 'qty', p)
  if (side === 'SIDE_UNSPECIFIED' || type === 'ORDER_TYPE_UNSPECIFIED' || tif === 'TIME_IN_FORCE_UNSPECIFIED') return null
  return { side, type, tif, price, qty }
}

function cancelRejected(o: Obj, p: string): CancelRejected {
  return { exchOrderId: int64(o, 'exch_order_id', p), accountId: int64(o, 'account_id', p), error: errorEnvelope(field(o, 'error', p), `${p}.error`) }
}

function updated(o: Obj, p: string): OrderUpdated {
  return {
    exchOrderId: int64(o, 'exch_order_id', p),
    accountId: int64(o, 'account_id', p),
    status: enumName(o, 'status', p, ORDER_STATUSES),
    filledQty: decimal(o, 'filled_qty', p),
    remainingQty: decimal(o, 'remaining_qty', p),
    lastPrice: decimal(o, 'last_price', p),
    lastQty: decimal(o, 'last_qty', p),
    error: field(o, 'error', p) === null ? null : errorEnvelope(field(o, 'error', p), `${p}.error`),
  }
}

function trade(o: Obj, p: string): Trade {
  return {
    tradeId: int64(o, 'trade_id', p),
    price: decimal(o, 'price', p),
    qty: decimal(o, 'qty', p),
    takerSide: enumName(o, 'taker_side', p, SIDES),
  }
}

function bookDelta(o: Obj, p: string): BookDelta {
  return {
    bids: list(o, 'bids', p).map((l, i) => level(l, `${p}.bids[${i}]`)),
    asks: list(o, 'asks', p).map((l, i) => level(l, `${p}.asks[${i}]`)),
  }
}

const BODY_KEYS = [
  ['order_new', 'orderNew'],
  ['order_accepted', 'orderAccepted'],
  ['order_rejected', 'orderRejected'],
  ['order_updated', 'orderUpdated'],
  ['trade', 'trade'],
  ['book_delta', 'bookDelta'],
  ['cancel_rejected', 'cancelRejected'],
] as const

function body(o: Obj, path: string): EventBody {
  const present = BODY_KEYS.filter(([wire]) => Object.hasOwn(o, wire))
  if (present.length !== 1) throw new Error(`${path} 必须恰好带一个事件体，实际 ${present.length} 个`)
  const [wire, kase] = present[0] as (typeof BODY_KEYS)[number]
  const p = `${path}.${wire}`
  const b = obj(o[wire], p)
  switch (kase) {
    case 'orderAccepted':
    case 'orderNew':
      return { case: kase, value: accepted(b, p) }
    case 'orderRejected':
      return { case: kase, value: rejected(b, p) }
    case 'orderUpdated':
      return { case: kase, value: updated(b, p) }
    case 'trade':
      return { case: kase, value: trade(b, p) }
    case 'cancelRejected':
      return { case: kase, value: cancelRejected(b, p) }
    case 'bookDelta':
      return { case: kase, value: bookDelta(b, p) }
  }
}

export function eventFromWire(raw: unknown, path = 'event'): MatchEvent {
  const o = obj(raw, path)
  const event: MatchEvent = {
    seqNo: int64(o, 'seq_no', path),
    tsNs: int64(o, 'ts_ns', path),
    symbol: str(o, 'symbol', path),
    body: body(o, path),
  }
  if (Object.hasOwn(o, 'origin')) {
    const origin = str(o, 'origin', path)
    if ((origin !== 'riskd' && origin !== 'matcher') || (origin === 'riskd') !== (event.seqNo === 0n)) {
      throw new Error(`${path}: origin does not match seq_no`)
    }
    event.streamIdentity = {
      origin, incarnation: int64(o, 'incarnation', path), acctSeq: int64(o, 'acct_seq', path),
      changeIndex: int64(o, 'change_index', path),
    }
  }
  if (event.body.case === 'orderAccepted' && event.streamIdentity?.origin !== 'riskd') {
    throw new Error(`${path}: order_accepted requires a riskd stream identity`)
  }
  return event
}

export function eventsFromWire(raw: unknown): MatchEvent[] {
  if (!Array.isArray(raw)) throw new Error('事件流应为数组')
  return raw.map((e, i) => eventFromWire(e, `events[${i}]`))
}

function symbolDecimal(o: Obj, key: string, path: string, scale: number): bigint {
  const parts = str(o, key, path).split('.')
  const digits = parts.join('')
  if (parts[0] === '' || /[^0-9]/.test(digits) ||
    (scale === 0 ? parts.length !== 1 : parts.length !== 2 || parts[1]?.length !== scale)) {
    throw new Error(`${path}.${key} 应为 ${scale} 位小数的定点字符串`)
  }
  const value = parseFixed(digits)
  if (value <= 0n) throw new Error(`${path}.${key} 必须为正`)
  return value
}

/** 可选的非负定点字符串：键不在是 undefined；键在就必须是按 scale 位小数的合法值，否则抛错。 */
function optionalSymbolDecimal(o: Obj, key: string, path: string, scale: number): bigint | undefined {
  if (!Object.hasOwn(o, key)) return undefined
  const parts = str(o, key, path).split('.')
  const digits = parts.join('')
  if (parts[0] === '' || digits === '' || /[^0-9]/.test(digits) ||
    (scale === 0 ? parts.length !== 1 : parts.length !== 2 || parts[1]?.length !== scale)) {
    throw new Error(`${path}.${key} 应为 ${scale} 位小数的非负定点字符串`)
  }
  return parseFixed(digits)
}

export function symbolFromWire(raw: unknown, path = 'symbol'): SymbolInfo {
  const o = obj(raw, path)
  const scale = (key: string) => {
    const n = smallInt(o, key, path)
    if (n < 0 || n > 18) throw new Error(`${path}.${key} 超出 0..18：${n}`)
    return n
  }
  const priceScale = scale('price_scale')
  const qtyScale = scale('qty_scale')
  return {
    symbol: str(o, 'symbol', path),
    tradingState: str(o, 'trading_state', path),
    priceScale,
    qtyScale,
    tickSize: symbolDecimal(o, 'tick_size', path, priceScale),
    stepSize: symbolDecimal(o, 'step_size', path, qtyScale),
    minQty: symbolDecimal(o, 'min_qty', path, qtyScale),
    // 目录扩展可用时才有（market-data.md）；没有就是 undefined
    ...optionalField('maxQtyLimit', optionalSymbolDecimal(o, 'max_qty_limit', path, qtyScale)),
  }
}

/** 值为 undefined 时整个键不出现（exactOptionalPropertyTypes）。 */
function optionalField<K extends string, V>(key: K, value: V | undefined): { [P in K]?: V } {
  return (value === undefined ? {} : { [key]: value }) as { [P in K]?: V }
}

export function symbolsFromWire(raw: unknown): SymbolInfo[] {
  if (!Array.isArray(raw)) throw new Error('symbols 应为数组')
  return raw.map((s, i) => symbolFromWire(s, `symbols[${i}]`))
}

// ---- 以下是 REST / WS 专有的形状（fixture 里没有）----

/** GET /api/v1/orders 的一行。被拒的行只带 err_code/err_msg，没有 retry——别当成完整信封。 */
export function orderViewFromWire(raw: unknown, path = 'order'): OrderView {
  const o = obj(raw, path)
  const status = enumName(o, 'status', path, ORDER_STATUSES)
  const rejectedEnum = <T extends string>(key: string, allowed: readonly T[], zero: string): T | null => {
    const value = str(o, key, path)
    if (status === 'ORDER_STATUS_REJECTED' && (value === '' || value === zero)) return null
    return enumName(o, key, path, allowed)
  }
  return {
    exchOrderId: int64(o, 'exch_order_id', path),
    clientOrderId: str(o, 'client_order_id', path),
    symbol: str(o, 'symbol', path),
    side: rejectedEnum('side', SIDES, 'SIDE_UNSPECIFIED'),
    type: rejectedEnum('type', ORDER_TYPES, 'ORDER_TYPE_UNSPECIFIED'),
    tif: rejectedEnum('tif', TIFS, 'TIME_IN_FORCE_UNSPECIFIED'),
    price: decimal(o, 'price', path),
    qty: decimal(o, 'qty', path),
    filledQty: decimal(o, 'filled_qty', path),
    remainingQty: decimal(o, 'remaining_qty', path),
    status,
    errCode: smallInt(o, 'err_code', path),
    errMsg: str(o, 'err_msg', path),
    tsNs: int64(o, 'ts_ns', path),
  }
}

export function ordersFromWire(raw: unknown): OrderView[] {
  if (!Array.isArray(raw)) throw new Error('委托列表应为数组')
  return raw.map((o, i) => orderViewFromWire(o, `orders[${i}]`))
}

export function fillFromWire(raw: unknown, path = 'fill'): Fill {
  const o = obj(raw, path)
  return {
    tradeId: int64(o, 'trade_id', path),
    exchOrderId: int64(o, 'exch_order_id', path),
    symbol: str(o, 'symbol', path),
    side: enumName(o, 'side', path, SIDES),
    price: decimal(o, 'price', path),
    qty: decimal(o, 'qty', path),
    role: enumName(o, 'role', path, LIQUIDITY_ROLES),
    tsNs: int64(o, 'ts_ns', path),
  }
}

export function fillsFromWire(raw: unknown): Fill[] {
  if (!Array.isArray(raw)) throw new Error('成交列表应为数组')
  return raw.map((f, i) => fillFromWire(f, `fills[${i}]`))
}

export function klinesFromWire(raw: unknown): Kline[] {
  if (!Array.isArray(raw)) throw new Error('K 线应为数组')
  return raw.map((k, i) => {
    const p = `klines[${i}]`
    const o = obj(k, p)
    return {
      openTimeNs: int64(o, 'open_time_ns', p),
      open: decimal(o, 'open', p),
      high: decimal(o, 'high', p),
      low: decimal(o, 'low', p),
      close: decimal(o, 'close', p),
      volume: decimal(o, 'volume', p),
      quoteVolume: decimal(o, 'quote_volume', p),
      tradeCount: int64(o, 'trade_count', p),
    }
  })
}

export function tobFromWire(raw: unknown, path = 'tob'): TopOfBook {
  const o = obj(raw, path)
  return {
    symbol: str(o, 'symbol', path),
    bidPrice: decimal(o, 'bid_price', path),
    bidQty: decimal(o, 'bid_qty', path),
    askPrice: decimal(o, 'ask_price', path),
    askQty: decimal(o, 'ask_qty', path),
    depthSeq: int64(o, 'depth_seq', path),
    tsNs: int64(o, 'ts_ns', path),
  }
}

const DEPTH_TYPES = ['snapshot', 'delta'] as const

/**
 * WS 帧（以及 GET /api/v1/market/depth 的响应，同一个信封）。
 *
 * 确认帧与数据帧共用 channel 字段，所以**必须同时看 (channel, type)**：
 * 只按 channel 分发，会把 {"type":"subscribed","channel":"depth.X"} 当成深度数据。
 * 没有认得的 (channel, type) 组合就返回 unknown，由调用方丢弃——不抛错，
 * 因为服务端加新帧类型不该让旧前端崩。
 */
export function wsFrameFromWire(raw: unknown): WsFrame {
  const o = obj(raw, 'frame')
  const type = str(o, 'type', 'frame')
  if (type === 'error') {
    const channel = Object.hasOwn(o, 'channel') ? str(o, 'channel', 'frame') : null
    return { kind: 'error', channel, envelope: errorEnvelope(o, 'frame') }
  }
  if (type === 'session') {
    // 私有连接上的续期（G1）：没有 channel
    return { kind: 'session', token: str(o, 'token', 'frame'), expiresAt: str(o, 'expires_at', 'frame'),
      sessionExpiresAt: str(o, 'session_expires_at', 'frame') }
  }
  const channel = str(o, 'channel', 'frame')
  if (type === 'subscribed') return { kind: 'subscribed', channel }
  if (type === 'unsubscribed') return { kind: 'unsubscribed', channel }
  if (type === 'resync_required' && (channel === 'orders' || channel === 'fills')) {
    return { kind: 'resyncRequired', channel, seq: int64(o, 'seq', 'frame') }
  }

  const dot = channel.indexOf('.')
  const head = dot < 0 ? channel : channel.slice(0, dot)
  const symbol = dot < 0 ? '' : channel.slice(dot + 1)
  const data = () => field(o, 'data', 'frame')

  if (head === 'depth' && symbol !== '') {
    const frameType = DEPTH_TYPES.find((t) => t === type)
    if (frameType !== undefined) {
      const event = eventFromWire(data(), 'frame.data')
      if (event.body.case !== 'bookDelta') throw new Error('depth 帧的 data 必须是 book_delta')
      // depth_seq 单调、可以跳号；增量帧另带 prev_depth_seq（上一帧的 depth_seq），快照帧没有。
      const prevDepthSeq = frameType === 'delta' ? int64(o, 'prev_depth_seq', 'frame') : null
      return { kind: 'depth', symbol, frameType, depthSeq: int64(o, 'depth_seq', 'frame'), prevDepthSeq, event, delta: event.body.value }
    }
  } else if (head === 'trades' && symbol !== '' && type === 'trade') {
    const event = eventFromWire(data(), 'frame.data')
    if (event.body.case !== 'trade') throw new Error('trades 帧的 data 必须是 trade')
    return { kind: 'trade', symbol, event, trade: event.body.value }
  } else if (channel === 'orders' && type === 'send_failed') {
    const d = obj(data(), 'frame.data')
    return { kind: 'sendFailed', exchOrderId: int64(d, 'exch_order_id', 'frame.data'),
      clientOrderId: str(d, 'client_order_id', 'frame.data'), envelope: errorEnvelope(d, 'frame.data') }
  } else if (head === 'tob' && symbol !== '' && type === 'tob') {
    const tob = tobFromWire(data(), 'frame.data')
    if (tob.symbol !== symbol) throw new Error('tob frame.data.symbol does not match channel symbol')
    return { kind: 'tob', symbol, tob }
  } else if (channel === 'orders' && type === 'event') {
    return { kind: 'order', event: eventFromWire(data(), 'frame.data') }
  } else if (channel === 'fills' && type === 'fill') {
    return { kind: 'fill', fill: fillFromWire(data(), 'frame.data') }
  }
  return { kind: 'unknown', channel, type }
}
