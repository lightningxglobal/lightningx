// 线上契约的 TS 镜像：价量全是 bigint，枚举全是 proto 枚举名（不造短名）。
// 与 protobuf-es 生成的 Event 不同：那边是 camelCase + 数值枚举，fixture 是 snake_case + 枚举名，
// 所以中间隔一层解析（fromWire.ts），而不是把 JSON 硬转成生成类型。

export const SIDES = ['SIDE_BUY', 'SIDE_SELL'] as const
export const ORDER_TYPES = ['ORDER_TYPE_LIMIT', 'ORDER_TYPE_MARKET'] as const
export const TIFS = [
  'TIME_IN_FORCE_GTC',
  'TIME_IN_FORCE_IOC',
  'TIME_IN_FORCE_FOK',
  'TIME_IN_FORCE_POST_ONLY',
] as const
export const ORDER_STATUSES = [
  'ORDER_STATUS_NEW',
  'ORDER_STATUS_PARTIALLY_FILLED',
  'ORDER_STATUS_FILLED',
  'ORDER_STATUS_CANCELED',
  'ORDER_STATUS_REJECTED',
  'ORDER_STATUS_ACCEPTED',
] as const
export const RETRIES = [
  'RETRY_NEVER',
  'RETRY_AFTER_OWN_ACTION',
  'RETRY_AFTER_WAIT',
  'RETRY_BACKOFF',
] as const

export type Side = (typeof SIDES)[number]
export type OrderType = (typeof ORDER_TYPES)[number]
export type TimeInForce = (typeof TIFS)[number]
export type OrderStatus = (typeof ORDER_STATUSES)[number]
export type Retry = (typeof RETRIES)[number]

export interface ErrorEnvelope {
  errCode: number
  errMsg: string
  retry: Retry
  retryAfterMs: bigint
  requestId: string
}

/** An empty side has zero price and quantity. */
export interface TopOfBook {
  symbol: string
  bidPrice: bigint
  bidQty: bigint
  askPrice: bigint
  askQty: bigint
  depthSeq: bigint
  tsNs: bigint
}

export interface PriceLevel {
  price: bigint
  qty: bigint
}

export interface OrderNew {
  exchOrderId: bigint
  clientOrderId: string
  accountId: bigint
  side: Side
  type: OrderType
  tif: TimeInForce
  price: bigint
  qty: bigint
}

export interface OrderRejected {
  exchOrderId: bigint
  clientOrderId: string
  accountId: bigint
  error: ErrorEnvelope
  /** 重复提交（6011）时的原单号；其余为 0n。 */
  duplicateOfExchOrderId: bigint
  /** 指纹字段（B41）；三个枚举任一为 0 时为 null。 */
  fingerprint: OrderFingerprint | null
}

export interface OrderFingerprint {
  side: Side
  type: OrderType
  tif: TimeInForce
  price: bigint
  qty: bigint
}

export interface OrderUpdated {
  exchOrderId: bigint
  accountId: bigint
  status: OrderStatus
  filledQty: bigint
  remainingQty: bigint
  lastPrice: bigint
  lastQty: bigint
  /** 自成交撤销带原因（4006）；其余为 null。 */
  error: ErrorEnvelope | null
}

/** 撤单失败：只推给本账户，不进委托列表。 */
export interface CancelRejected {
  exchOrderId: bigint
  accountId: bigint
  error: ErrorEnvelope
}

export interface Trade {
  tradeId: bigint
  price: bigint
  qty: bigint
  takerSide: Side
}

export interface BookDelta {
  bids: PriceLevel[]
  asks: PriceLevel[]
}

export type EventBody =
  | { case: 'orderNew'; value: OrderNew }
  | { case: 'orderAccepted'; value: OrderNew }
  | { case: 'orderRejected'; value: OrderRejected }
  | { case: 'orderUpdated'; value: OrderUpdated }
  | { case: 'trade'; value: Trade }
  | { case: 'bookDelta'; value: BookDelta }
  | { case: 'cancelRejected'; value: CancelRejected }

export interface MatchEvent {
  seqNo: bigint
  tsNs: bigint
  symbol: string
  body: EventBody
  streamIdentity?: {
    origin: 'riskd' | 'matcher'
    incarnation: bigint
    acctSeq: bigint
    changeIndex: bigint
  }
}

export interface SymbolInfo {
  symbol: string
  tradingState: string
  priceScale: number
  qtyScale: number
  tickSize: bigint
  stepSize: bigint
  minQty: bigint
  /** 限价单单笔数量上限（instruments 的 max_qty_limit，目录扩展可用时才有）；没有是 undefined；0 当作没有上限。 */
  maxQtyLimit?: bigint
}

/** 一笔公开成交连同它所在事件的序号、时间、合约（委托聚合与 K 线聚合共用）。 */
export interface TradeRow extends Trade {
  seqNo: bigint
  tsNs: bigint
  symbol: string
}

export const LIQUIDITY_ROLES = ['LIQUIDITY_TAKER', 'LIQUIDITY_MAKER'] as const
export type LiquidityRole = (typeof LIQUIDITY_ROLES)[number]

/** GET /api/v1/orders 的一行（线路形状，不是事件）。 */
export interface OrderView {
  marginMode?: 'cross' | 'isolated'
  exchOrderId: bigint
  clientOrderId: string
  symbol: string
  side: Side | null
  type: OrderType | null
  tif: TimeInForce | null
  price: bigint
  qty: bigint
  filledQty: bigint
  remainingQty: bigint
  status: OrderStatus
  /** 非 0 表示被拒；这里只有码和文案，没有 retry。 */
  errCode: number
  errMsg: string
  tsNs: bigint
}

export interface Fill {
  tradeId: bigint
  exchOrderId: bigint
  symbol: string
  side: Side
  price: bigint
  qty: bigint
  role: LiquidityRole
  tsNs: bigint
}

export interface Kline {
  openTimeNs: bigint
  open: bigint
  high: bigint
  low: bigint
  close: bigint
  volume: bigint
  quoteVolume: bigint
  tradeCount: bigint
}

export type WsFrame =
  | { kind: 'subscribed'; channel: string }
  | { kind: 'unsubscribed'; channel: string }
  | { kind: 'error'; channel: string | null; envelope: ErrorEnvelope }
  | { kind: 'depth'; symbol: string; frameType: 'snapshot' | 'delta'; depthSeq: bigint; prevDepthSeq: bigint | null; event: MatchEvent; delta: BookDelta }
  | { kind: 'trade'; symbol: string; event: MatchEvent; trade: Trade }
  | { kind: 'resyncRequired'; channel: 'orders' | 'fills'; seq: bigint }
  | { kind: 'sendFailed'; exchOrderId: bigint; clientOrderId: string; envelope: ErrorEnvelope }
  | { kind: 'tob'; symbol: string; tob: TopOfBook }
  | { kind: 'order'; event: MatchEvent }
  | { kind: 'fill'; fill: Fill }
  | { kind: 'session'; token: string; expiresAt: string; sessionExpiresAt: string }
  | { kind: 'unknown'; channel: string; type: string }
