import { read } from './http'
import { formatFixed } from '../../shared/format/fixed'
import type { SymbolInfo } from '../types'

export interface Order {
  order_id: string
  client_order_id: string | null
  symbol: string
  side: string
  price: string | null
  quantity: string
  filled_quantity: string
  status: string
}
export interface Position {
  symbol: string
  side: string
  quantity: string
  entry_price: string
  used_margin: string
}
export interface Fill {
  order_id: string
  trade_id: string
  symbol: string
  side: string
  price: string
  quantity: string
  fee: string
}
export interface Funds {
  available: string
  equity: string
  used_margin: string
  order_margin: string
}
interface Page<T> {
  items: T[]
  total_pages: number
}

export async function snapshot(token: string, signal: AbortSignal) {
  const get = <T>(path: string) => read<T>(path, token, undefined, signal)
  async function all<T>(path: string) {
    const rows: T[] = []
    for (let page = 1; ; page++) {
      const result = await get<Page<T>>(path + '&page_size=200&page=' + page)
      rows.push(...result.items)
      if (page >= result.total_pages) return rows
    }
  }
  const [orders, positions, fills, funds, wallet, history] = await Promise.all([
    all<Order>('orders?status=open'),
    get<Position[]>('positions'),
    get<Page<Fill>>('fills'),
    get<Funds>('trading-account'),
    get<Page<{ asset: string; available: string }>>('funding-account'),
    get<Page<Order>>('orders?status=history'),
  ])
  return {
    orders,
    positions,
    fills: fills.items,
    funds,
    wallet: wallet.items.find((r) => r.asset === 'USDT')?.available,
    history: history.items,
  }
}
export type Snapshot = Awaited<ReturnType<typeof snapshot>>
export function fundsEvent(v: DataView): Funds {
  if (v.byteLength !== 50) throw new Error('Invalid trading account')
  const money = (i: number) => formatFixed(v.getBigInt64(i, true), 8)
  return { equity: money(1), available: money(9), used_margin: money(17), order_margin: money(25) }
}
export function positionEvent(b: ArrayBuffer, symbols: readonly SymbolInfo[]) {
  const v = new DataView(b)
  if (b.byteLength !== 50 || v.getUint8(17) > 1) throw new Error('Invalid position')
  const symbol = new TextDecoder().decode(new Uint8Array(b, 1, 16)).replace(/\0+$/, '')
  const s = symbols.find((item) => item.symbol === symbol)
  if (!s) return null
  const qty = v.getBigInt64(18, true)
  const position: Position = {
    symbol,
    side: v.getUint8(17) === 0 ? 'long' : 'short',
    quantity: formatFixed(qty * s.stepSize, s.qtyScale),
    entry_price: formatFixed(v.getBigInt64(26, true) * s.tickSize, s.priceScale),
    used_margin: formatFixed(v.getBigInt64(34, true), 8),
  }
  return { position, version: v.getBigUint64(42, true), closed: qty === 0n }
}

// Only changes received during the current OMS request supersede its response.
export class AccountUpdates {
  funds: Funds | undefined
  positions = new Map<string, NonNullable<ReturnType<typeof positionEvent>>>()
  begin() {
    this.positions.clear()
    this.funds = undefined
  }
  merge<T extends { positions: Position[]; funds: Funds }>(s: T): T {
    const rows = new Map(s.positions.map((p) => [p.symbol, p]))
    for (const [symbol, event] of this.positions) {
      if (event.closed) rows.delete(symbol)
      else rows.set(symbol, event.position)
    }
    return { ...s, positions: [...rows.values()], funds: this.funds ?? s.funds }
  }
}

export async function transferStatus(token: string, id: string) {
  for (let page = 1; ; page++) {
    const result = await read<Page<{ client_transfer_id: string; status: string }>>('transfers?page=' + page, token)
    const row = result.items.find((t) => t.client_transfer_id === id)
    if (row) return row.status
    if (page >= result.total_pages) return 'pending'
  }
}
