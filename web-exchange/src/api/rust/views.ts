import { read } from './http'
import { rules, instrumentIds } from './market'
import { decFromWire, type BalanceView, type PositionsView, type Dec } from '../accountRead'
import { startTimeOf, type OrderFilter, type FillFilter, type HistoryOrder, type HistoryFill } from '../history'
import { TIFS, type OrderView, type Fill, type OrderStatus } from '../types'
import type { Order, Position, Funds } from './account'
import { parseDecimalInput } from '../../shared/format/fixed'

interface OrderRow extends Order {
  margin_mode?: 'cross' | 'isolated' | null
  created_at: number
  type: string
  time_in_force: string
}
interface FillRow {
  order_id: string
  trade_id: string
  symbol: string
  price: string
  quantity: string
  side: string
  time: number
  fee: string
  fee_asset: string
  liquidity: string
}
interface Page<T> {
  items: T[]
  total_pages: number
  total_capped: boolean
}
const dec = (value: string) => decFromWire(value, 'Rust decimal')
const scaled = (raw: string, scale: number) => {
  const n = parseDecimalInput(raw, scale)
  if (!n.ok) throw new Error('Invalid instrument precision')
  return n.value
}
const status: Record<string, OrderStatus> = {
  open: 'ORDER_STATUS_NEW',
  pending: 'ORDER_STATUS_ACCEPTED',
  partially_filled: 'ORDER_STATUS_PARTIALLY_FILLED',
  filled: 'ORDER_STATUS_FILLED',
  canceled: 'ORDER_STATUS_CANCELED',
  rejected: 'ORDER_STATUS_REJECTED',
}
function side(s: string) {
  if (s === 'buy') return 'SIDE_BUY'
  if (s === 'sell') return 'SIDE_SELL'
  throw new Error('Invalid side')
}
function historyOrder(o: OrderRow): HistoryOrder {
  const tif = TIFS.find((t) => t === 'TIME_IN_FORCE_' + o.time_in_force.toUpperCase())
  const state = status[o.status]
  if (!tif || !state || !['market', 'limit'].includes(o.type)) throw new Error('Unsupported order terms')
  return {
    exchOrderId: BigInt(o.order_id),
    clientOrderId: o.client_order_id ?? '',
    symbol: o.symbol,
    side: side(o.side),
    type: o.type === 'limit' ? 'ORDER_TYPE_LIMIT' : 'ORDER_TYPE_MARKET',
    tif,
    price: dec(o.price ?? '0'),
    qty: dec(o.quantity),
    filledQty: dec(o.filled_quantity),
    avgPrice: null,
    fee: null,
    feeAsset: null,
    status: state,
    errCode: 0,
    tsNs: BigInt(o.created_at) * 1000000n,
  }
}
export async function orderView(row: OrderRow): Promise<OrderView> {
  const o = historyOrder(row)
  const s = await rules(o.symbol)
  const qty = scaled(row.quantity, s.qtyScale),
    filledQty = scaled(row.filled_quantity, s.qtyScale)
  return { ...o, marginMode: row.margin_mode ?? undefined, price: scaled(row.price ?? '0', s.priceScale), qty, filledQty, remainingQty: qty - filledQty, errMsg: '' }
}
function historyFill(f: FillRow): HistoryFill {
  if (!['maker', 'taker'].includes(f.liquidity)) throw new Error('Invalid liquidity')
  return {
    tradeId: BigInt(f.trade_id),
    exchOrderId: BigInt(f.order_id),
    symbol: f.symbol,
    side: side(f.side),
    price: dec(f.price),
    qty: dec(f.quantity),
    role: f.liquidity === 'maker' ? 'LIQUIDITY_MAKER' : 'LIQUIDITY_TAKER',
    fee: dec(f.fee),
    feeAsset: f.fee_asset,
    tsNs: BigInt(f.time) * 1000000n,
  }
}
type Params = Record<string, string | undefined>
async function page<T>(token: string, name: string, params: Params, cursor: string | null, limit: number, signal?: AbortSignal) {
  const page = cursor ?? '1'
  const q = new URLSearchParams({ page, page_size: String(Math.min(200, limit)) })
  for (const [k, v] of Object.entries(params)) if (v !== undefined && (k === 'client_order_id' || v !== 'all')) q.set(k, v)
  const result = await read<Page<T>>(name + '?' + q, token, undefined, signal)
  const more = BigInt(page) < BigInt(result.total_pages)
  return { items: result.items, next: more ? String(BigInt(page) + 1n) : null, blocked: !more && !!result.total_capped }
}
const statusParam = (s?: string) => (s === 'closed' ? 'history' : s?.replace('ORDER_STATUS_', '').toLowerCase())
const ms = (s?: string | null) => (s ? String(Date.parse(s)) : undefined)
export async function historyOrders(token: string, f: OrderFilter, cursor: string | null) {
  const p = await page<OrderRow>(
    token,
    'orders',
    { symbol: f.symbol, status: statusParam(f.status), start_ms: ms(startTimeOf(f.range)) },
    cursor,
    50,
  )
  return { rows: p.items.map(historyOrder), next: p.next, blocked: p.blocked }
}
export async function historyFills(token: string, f: FillFilter, cursor: string | null) {
  const p = await page<FillRow>(
    token,
    'fills',
    { symbol: f.symbol, side: f.side.replace('SIDE_', '').toLowerCase(), start_ms: ms(startTimeOf(f.range)) },
    cursor,
    50,
  )
  return { rows: p.items.map(historyFill), next: p.next }
}
export async function orders(
  token: string,
  params: Params,
  limit = 500,
  signal?: AbortSignal,
  cursor: string | null = null,
  singlePage = false,
) {
  const rows: OrderView[] = []
  let next = cursor
  do {
    const p = await page<OrderRow>(token, 'orders', { ...params, status: statusParam(params['status']) }, next, limit, signal)
    rows.push(...(await Promise.all(p.items.map(orderView))))
    next = p.next
  } while (!singlePage && next && rows.length < limit)
  return { rows: rows.slice(0, limit), next }
}
export async function findOrder(token: string, params: Params, signal?: AbortSignal) {
  const { items, next } = await page<OrderRow>(token, 'orders', params, null, 2, signal)
  if (items.length > 1 || next) throw new Error('Multiple orders share this client ID. Check order history.')
  const row = items[0]
  if (!row || (params['client_order_id'] && row.client_order_id !== params['client_order_id']))
    throw new Error('Order pending confirmation')
  return orderView(row)
}
export async function fills(
  token: string,
  q: { symbol?: string; limit?: number; startTime?: string; endTime?: string },
  signal?: AbortSignal,
) {
  const rows: Fill[] = []
  let next: string | null = null
  const limit = q.limit ?? 500
  do {
    const p: { items: FillRow[]; next: string | null } = await page<FillRow>(
      token,
      'fills',
      { symbol: q.symbol, start_ms: ms(q.startTime), end_ms: ms(q.endTime) },
      next,
      limit,
      signal,
    )
    rows.push(
      ...(await Promise.all(
        p.items.map(async (f) => {
          const s = await rules(f.symbol)
          return { ...historyFill(f), price: scaled(f.price, s.priceScale), qty: scaled(f.quantity, s.qtyScale) }
        }),
      )),
    )
    next = p.next
  } while (next && rows.length < limit)
  return rows.slice(0, limit).reverse()
}
const money = (value: bigint): Dec => ({ value, scale: 8 })
function atoms(s: string) {
  const d = dec(s)
  if (d.scale > 8) throw new Error('Invalid money precision')
  return d.value * 10n ** BigInt(8 - d.scale)
}
interface Trading extends Funds {
  transferable?: string
  unrealized_pnl: string
  status: string
  mark_available: boolean
}
interface Wallet {
  user_id: number
  asset: string
  balance: string
  available: string
  frozen: string
}
function riskState(t: Trading): import('../accountRead').RiskState {
  if (t.status === 'liquidation_pending' || t.status === 'liquidating') return 'liquidate'
  if (!t.mark_available || t.status !== 'normal') return 'unknown'
  return atoms(t.used_margin) === 0n && atoms(t.order_margin) === 0n ? 'no_exposure' : 'healthy'
}
function head(account: bigint, t: Trading) {
  // Rust does not expose Go replay watermarks. These fields are not displayed or sent back.
  return {
    account,
    incarnation: 0n,
    acctSeq: 0n,
    eventTimeNs: 0n,
    status: [t.status],
    liquidating: riskState(t) === 'liquidate',
    stale: !t.mark_available,
    causes: [],
  }
}
export async function accountBalance(token: string): Promise<BalanceView> {
  const [wallet, t] = await Promise.all([read<Page<Wallet>>('funding-account', token), read<Trading>('trading-account', token)])
  const w = wallet.items.find((a) => a.asset === 'USDT')
  if (!w) throw new Error('Missing funding account')
  const walletBalance = money(atoms(t.equity) - atoms(t.unrealized_pnl))
  const asset = 'USDT',
    assetId = 0,
    available = money(atoms(t.available)),
    reserved = dec(t.order_margin),
    used = dec(t.used_margin)
  const trading = {
    transferable: money(atoms(t.transferable ?? t.available)),
    walletBalance,
    reserved,
    positionMargin: used,
    frozen: reserved,
    available,
    debt: money(0n),
    riskState: riskState(t),
    crossUsed: used,
    unrealizedPnl: t.mark_available ? dec(t.unrealized_pnl) : null,
    fundingAccrued: null,
    marginBalance: t.mark_available ? dec(t.equity) : null,
    crossMarginRatio: null,
  }
  const funding = { available: money(atoms(w.available)), restricted: money(atoms(w.frozen)), total: money(atoms(w.balance)) }
  return {
    ...head(BigInt(w.user_id), t),
    balances: Object.entries({
      funding_available: funding.available,
      funding_restricted: funding.restricted,
      trading_available: available,
      trading_reserved: reserved,
      position_margin: used,
    }).map(([bucket, amount]) => ({ asset, assetId, bucket, amount })),
    risk: [],
    assets: [
      {
        asset,
        assetId,
        funding,
        trading,
        total: money(atoms(w.balance) + walletBalance.value),
        equity: t.mark_available ? money(atoms(w.balance) + atoms(t.equity)) : null,
      },
    ],
  }
}
interface Holding extends Position {
  mark_price: string
  liquidation_price: string
  unrealized_pnl: string
  leverage: number
  cost?: string
  maintenance_margin?: string
  margin_mode?: string
}
export async function positions(token: string, signal?: AbortSignal): Promise<PositionsView> {
  const [rows, t] = await Promise.all([
    read<Holding[]>('positions', token, undefined, signal),
    read<Trading>('trading-account', token, undefined, signal),
  ])
  return {
    ...head(0n, t),
    positions: await Promise.all(
      rows.map(async (p) => {
        await rules(p.symbol)
        const net = dec(p.quantity)
        if (p.side === 'short') net.value = -net.value
        else if (p.side !== 'long') throw new Error('Invalid position side')
        return {
          symbol: p.symbol,
          instrumentId: instrumentIds.get(p.symbol)!,
          settleAsset: 'USDT',
          mode: p.margin_mode ?? 'unknown',
          leverage: p.leverage,
          net,
          cost: p.cost ? dec(p.cost) : money(0n),
          realized: money(0n),
          isolatedMargin: p.margin_mode === 'isolated' ? dec(p.used_margin) : money(0n),
          mark: t.mark_available ? dec(p.mark_price) : null,
          markUpl: t.mark_available ? dec(p.unrealized_pnl) : null,
          funding: null,
          maintenance: p.maintenance_margin ? dec(p.maintenance_margin) : null,
          initial: dec(p.used_margin),
          equity: null,
          riskState: 'unknown' as const,
          liquidationPrice: p.liquidation_price ? dec(p.liquidation_price) : null,
          entryPrice: dec(p.entry_price),
        }
      }),
    ),
  }
}

export async function ledger(token: string, filter: import('../history').LedgerFilter, cursor: string | null) {
  const q = new URLSearchParams({ page: cursor ?? '1', page_size: '50' })
  const start = ms(startTimeOf(filter.range))
  if (start) q.set('start_ms', start)
  const result = await read<{ items: { time: string; type: string; amount: string; seq: string; idx: string }[]; more: boolean }>(
    'ledger?' + q,
    token,
  )
  const rows = result.items.map((r) => ({
    tsNs: BigInt(Date.parse(r.time)) * 1000000n,
    incarnation: 0n,
    seq: BigInt(r.seq),
    idx: BigInt(r.idx),
    asset: 'USDT',
    account: 'trading',
    bucket: 'trading_available',
    type: r.type,
    amount: dec(r.amount),
    balanceAfter: null,
  }))
  return { rows, next: result.more ? String(BigInt(cursor ?? '1') + 1n) : null, complete: false, gapCount: 0, breakCount: 0 }
}
