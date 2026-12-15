import {openRows} from './rust/private'
import {rust} from './rust/http'
import * as views from './rust/views'
// 委托与成交的读取：多个包都要读，基座提供（规划 7.1）。
import { V1 } from '../apiPaths'
import { request } from './client'
import { fillsFromWire, ordersFromWire, orderViewFromWire } from './fromWire'
import type { Fill, OrderView } from './types'

/** 一页的条数。服务端有自己的默认值，但客户端显式带上——界面要知道自己拿到的是一页还是全部。 */
export const PAGE_LIMIT = 500

export async function lookupOrder(token: string, clientOrderId: string): Promise<OrderView> {
  if(rust) return views.findOrder(token,{client_order_id:clientOrderId})
  const params = new URLSearchParams({ client_order_id: clientOrderId })
  return orderViewFromWire(await request('GET', `${V1}/order?${params}`, { token }))
}

export async function lookupOrderById(token: string, exchOrderId: bigint, signal?: AbortSignal): Promise<OrderView> {
  if(rust) return views.findOrder(token,{order_id:exchOrderId.toString()},signal)
  const params = new URLSearchParams({ order_id: exchOrderId.toString() })
  return orderViewFromWire(await request('GET', `${V1}/order?${params}`, { token, signal }))
}

export async function listOrders(token: string): Promise<OrderView[]> {
  if(rust) return (await views.orders(token,{})).rows
  return ordersFromWire(await request('GET', `${V1}/orders?limit=${PAGE_LIMIT}`, { token }))
}

export async function listFills(token: string): Promise<Fill[]> {
  if(rust) return views.fills(token,{})
  return fillsFromWire(await request('GET', `${V1}/fills?limit=${PAGE_LIMIT}`, { token }))
}

/** 按条件取委托：status 为 open（未了结）或 closed（已了结）；翻页用上一页最后一行的 exch_order_id 作 beforeId。 */
export interface OrderQuery {
  status?: 'open' | 'closed'
  symbol?: string
  beforeId?: bigint
  limit?: number
}

export async function queryOrders(token: string, q: OrderQuery = {}, signal?: AbortSignal): Promise<OrderView[]> {
  if(rust){
    const rows=(await views.orders(token,{symbol:q.symbol,status:q.status},q.limit,signal)).rows
    return q.status==='open'?openRows(token,rows,q.symbol):rows
  }
  const p = new URLSearchParams()
  if (q.status !== undefined) p.set('status', q.status)
  if (q.symbol !== undefined) p.set('symbol', q.symbol)
  if (q.beforeId !== undefined) p.set('before_id', q.beforeId.toString())
  p.set('limit', String(q.limit ?? PAGE_LIMIT))
  return ordersFromWire(await request('GET', `${V1}/orders?${p.toString()}`, { token, signal }))
}

export async function queryClosedOrdersPage(token: string, symbol: string | undefined, limit: number, cursor: string | null, signal?: AbortSignal): Promise<{ rows: OrderView[]; next: string | null }> {
  if(rust) return views.orders(token,{symbol,status:'history'},limit,signal,cursor,true)
  const params = new URLSearchParams({ status: 'closed', limit: String(limit) })
  if (symbol !== undefined) params.set('symbol', symbol)
  if (cursor !== null) params.set('cursor', cursor)
  let next: string | null = null
  const body = await request('GET', `${V1}/orders?${params}`, {
    token, signal,
    onResponseHeaders: (headers) => { next = headers.get('X-Next-Cursor') || null },
  })
  return { rows: ordersFromWire(body), next }
}

/** 按条件取本账户的成交（页内升序，调用方自己倒过来显示）。 */
export async function queryFills(token: string, q: { symbol?: string; limit?: number; startTime?: string; endTime?: string } = {}, signal?: AbortSignal): Promise<Fill[]> {
  if(rust) return views.fills(token,q,signal)
  const p = new URLSearchParams()
  if (q.symbol !== undefined) p.set('symbol', q.symbol)
  p.set('limit', String(q.limit ?? PAGE_LIMIT))
  if (q.startTime !== undefined) p.set('start_time', q.startTime)
  if (q.endTime !== undefined) p.set('end_time', q.endTime)
  return fillsFromWire(await request('GET', `${V1}/fills?${p.toString()}`, { token, signal }))
}
