import {rust} from './rust/http'
import {feed} from './rust/private'
// 交易包的领域文件（下单、撤单、全撤、杠杆、模式、逐仓保证金）。基座只把现有的下单、撤单原样搬来。
import { V1 } from '../apiPaths'
import { formatFixed, parseFixed } from '../shared/format/fixed'
import { request, strField } from './client'
import type { OrderType, Side, TimeInForce } from './types'

export interface PlaceOrderInput {
  marginMode?: 'cross' | 'isolated'
  clientOrderId: string
  symbol: string
  side: Side
  type: OrderType
  tif: TimeInForce
  /** 市价单没有价格，请求体里不带这个字段。 */
  price: bigint | null
  qty: bigint
  /** 只减仓：只有带前置风控的部署支持；合约只许平仓时必须为真。 */
  reduceOnly?: boolean
  /** 合约精度：请求体里的 price、qty 是按它们补齐的十进制字符串。 */
  priceScale: number
  qtyScale: number
}

export async function placeOrder(token: string, o: PlaceOrderInput, signal?: AbortSignal): Promise<{ exchOrderId: bigint; clientOrderId: string }> {
  if(rust) return feed(token).place(o)
  const body: Record<string, string> = {
    client_order_id: o.clientOrderId,
    symbol: o.symbol,
    side: o.side,
    type: o.type,
    tif: o.tif,
    qty: formatFixed(o.qty, o.qtyScale),
  }
  if (o.price !== null) body['price'] = formatFixed(o.price, o.priceScale)
  // 只在真的只减仓时才带这个字段：没有前置风控的部署对它得 422/1001
  const wire: Record<string, unknown> = o.reduceOnly === true ? { ...body, reduce_only: true } : body
  // client_order_id 是账户内的幂等键（去重窗口 24 小时，去重只在 riskd）：同一次提交的重试必须用同一个
  const r = await request('POST', `${V1}/orders`, { token, body: wire, signal })
  return { exchOrderId: parseFixed(strField(r, 'exch_order_id')), clientOrderId: strField(r, 'client_order_id') }
}

export async function cancelOrder(token: string, exchOrderId: bigint): Promise<{ exchOrderId: bigint; clientOrderId: string }> {
  if(rust) return feed(token).cancel(exchOrderId)
  const r = await request('DELETE', `${V1}/order?order_id=${exchOrderId.toString()}`, { token })
  return { exchOrderId: parseFixed(strField(r, 'exch_order_id')), clientOrderId: strField(r, 'client_order_id') }
}

export interface CancelAllResult {
  accepted: bigint
  skipped: bigint
  failed: bigint
  unconfirmed: bigint[]
  /** 为真表示本次批量处理仍可能有后续委托。 */
  more: boolean
  /** failed 不为 0 时的第一个失败原因（错误码）；没有是 null。 */
  firstErrorCode: number | null
}

/** 全撤：只撤一个合约（symbol）。有上限与时间预算，不保证一次撤完，看 more。 */
export async function cancelAllOrders(token: string, symbol: string): Promise<CancelAllResult> {
  if(rust) return feed(token).cancelAll(symbol)
  const r = await request('DELETE', `${V1}/orders?symbol=${encodeURIComponent(symbol)}`, { token })
  const receipt = r as Record<string, unknown>
  const { more, unconfirmed } = receipt
  if (typeof more !== 'boolean') throw new Error('cancel-all response: more must be a boolean')
  if (unconfirmed !== undefined && (!Array.isArray(unconfirmed) || unconfirmed.some((id: unknown) => typeof id !== 'string'))) {
    throw new Error('cancel-all response: unconfirmed must contain order IDs')
  }
  const orderIDs = Array.isArray(unconfirmed) ? unconfirmed.map((id: string) => parseFixed(id)) : []
  const failed = parseFixed(strField(r, 'failed'))
  if (BigInt(orderIDs.length) > failed) throw new Error('cancel-all response: unconfirmed exceeds failed')
  const fe = receipt['first_error']
  const code = typeof fe === 'object' && fe !== null ? (fe as Record<string, unknown>)['err_code'] : undefined
  return {
    accepted: parseFixed(strField(r, 'accepted')), skipped: parseFixed(strField(r, 'skipped')), failed, more, unconfirmed: orderIDs,
    firstErrorCode: typeof code === 'number' && Number.isSafeInteger(code) ? code : null,
  }
}

/** 调杠杆（能力 user-command）。同一次提交的重试用同一个幂等键。 */
export async function setLeverage(token: string, symbol: string, leverage: string, idempotencyKey: string): Promise<void> {
  // 杠杆是线上的 JSON 整数；界面这边一直是十进制字符串，这里校验后用 JSON.parse 转成线上的整数（不用 Number）
  if (!/^[1-9][0-9]{0,4}$/.test(leverage)) throw new Error('leverage must be a positive integer of at most 5 digits')
  await request('POST', `${V1}/leverage`, { token, body: { symbol, leverage: JSON.parse(leverage) as unknown }, idempotencyKey })
}

/** 切换保证金模式（能力 user-command）：cross 或 isolated；有未了结的持仓或委托时被拒。 */
export async function setMarginMode(token: string, symbol: string, mode: 'cross' | 'isolated', idempotencyKey: string): Promise<void> {
  await request('POST', `${V1}/margin-mode`, { token, body: { symbol, mode }, idempotencyKey })
}

/**
 * 调整逐仓保证金（能力 user-command）。amount 是保证金的**增量**（带符号的十进制字符串）：正数追加，负数取回；
 * 非零，位数不超过结算资产精度；该合约须是逐仓模式且有持仓。结果不确定（9003、没拿到信封）时用同一个幂等键重试，不要换键。
 */
export async function adjustIsolatedMargin(token: string, symbol: string, amount: string, idempotencyKey: string): Promise<{ duplicate: boolean; acctSeq: bigint }> {
  const r = await request('POST', `${V1}/isolated-margin`, { token, body: { symbol, amount }, idempotencyKey })
  const o = typeof r === 'object' && r !== null ? (r as Record<string, unknown>) : {}
  if (typeof o['duplicate'] !== 'boolean') throw new Error('isolated-margin response: duplicate must be a boolean')
  return { duplicate: o['duplicate'], acctSeq: parseFixed(strField(r, 'acct_seq')) }
}
