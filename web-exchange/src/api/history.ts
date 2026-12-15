import {rust} from './rust/http'
import * as views from './rust/views'
// 记录页的读取：历史委托、历史成交、账本流水（契约：docs/web-api/openapi.yaml 的 listOrders／listFills／listLedger）。
// 与基座的 api/orders.ts 分开：那边是「一次取最近 500 条」给交易页用，这里要带筛选与游标，成交与委托还要带手续费、均价。
// 价格、数量、金额一律解成 Dec（缩放整数 + 线上的小数位数），不经过 number；显示按 Dec 自带的位数，不需要合约表。
import { V1 } from '../apiPaths'
import { decFromWire, type Dec } from './accountRead'
import { request } from './client'
import { LIQUIDITY_ROLES, ORDER_STATUSES, ORDER_TYPES, SIDES, TIFS, type LiquidityRole, type OrderStatus, type OrderType, type Side, type TimeInForce } from './types'
import { parseFixed } from '../shared/format/fixed'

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
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串，实际 ${typeof v}`)
  return v
}
function strOrNull(o: Obj, key: string, path: string): string | null {
  const v = field(o, key, path)
  if (v === null) return null
  if (typeof v !== 'string') throw new Error(`${path}.${key} 应为字符串或 null，实际 ${typeof v}`)
  return v
}
function int(o: Obj, key: string, path: string): bigint {
  return parseFixed(str(o, key, path))
}
function dec(o: Obj, key: string, path: string): Dec {
  return decFromWire(str(o, key, path), `${path}.${key}`)
}
function decOrNull(o: Obj, key: string, path: string): Dec | null {
  const v = strOrNull(o, key, path)
  return v === null ? null : decFromWire(v, `${path}.${key}`)
}
function oneOf<T extends string>(o: Obj, key: string, path: string, allowed: readonly T[]): T {
  const v = str(o, key, path)
  const hit = allowed.find((a) => a === v)
  if (hit === undefined) throw new Error(`${path}.${key} 不是已知枚举名：${v}`)
  return hit
}

// ---- 类型 ----

export interface HistoryOrder {
  exchOrderId: bigint
  clientOrderId: string
  symbol: string
  side: Side
  type: OrderType
  tif: TimeInForce
  price: Dec
  qty: Dec
  filledQty: Dec
  /** 没有成交时服务端给 null。 */
  avgPrice: Dec | null
  /** 风控还没入账手续费时为 null（不是 0）。 */
  fee: Dec | null
  feeAsset: string | null
  status: OrderStatus
  /** 非 0 表示被拒；只有码，文案由本站按码给。 */
  errCode: number
  /** 创建时间（纳秒）。 */
  tsNs: bigint
}

export interface HistoryFill {
  tradeId: bigint
  exchOrderId: bigint
  symbol: string
  side: Side
  price: Dec
  qty: Dec
  role: LiquidityRole
  fee: Dec | null
  feeAsset: string | null
  tsNs: bigint
}

export const LEDGER_TYPES = ['deposit', 'withdraw', 'transfer', 'order', 'trade', 'funding', 'liquidation', 'adl', 'adjustment', 'other'] as const
export type LedgerType = (typeof LEDGER_TYPES)[number]

export interface LedgerEntry {
  /** 业务时间（纳秒）；盖章异常的行是 null。 */
  tsNs: bigint | null
  incarnation: bigint
  seq: bigint
  idx: bigint
  asset: string
  account: string
  bucket: string
  /** 开放集合：不认识的类别原样保留，显示成「其他」。 */
  type: string
  amount: Dec
  /** 写入时账本投影不可靠的行是 null：不得用它校验余额链。 */
  balanceAfter: Dec | null
}

export interface LedgerPage {
  complete: boolean
  gapCount: number
  breakCount: number
  nextCursor: string | null
  entries: LedgerEntry[]
}

// ---- 解码 ----

/** 公历日期 → 自 1970-01-01 起的天数（Howard Hinnant 的 days_from_civil，全程 bigint）。 */
function daysFromCivil(y0: bigint, m: bigint, d: bigint): bigint {
  const y = m <= 2n ? y0 - 1n : y0
  const era = (y >= 0n ? y : y - 399n) / 400n
  const yoe = y - era * 400n
  const doy = (153n * (m > 2n ? m - 3n : m + 9n) + 2n) / 5n + d - 1n
  const doe = yoe * 365n + yoe / 4n - yoe / 100n + doy
  return era * 146097n + doe - 719468n
}

/** RFC 3339（UTC、以 Z 结尾，小数最多 9 位）→ 纪元纳秒；只做字符串与 bigint 运算。 */
export function rfc3339ToNs(s: string): bigint {
  const m = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?Z$/.exec(s)
  if (m === null) throw new Error(`不是合法的 UTC 时间：${JSON.stringify(s)}`)
  const [y, mo, d, h, mi, sec] = m.slice(1, 7).map((x) => BigInt(x))
  const days = daysFromCivil(y ?? 0n, mo ?? 1n, d ?? 1n)
  const secs = days * 86400n + (h ?? 0n) * 3600n + (mi ?? 0n) * 60n + (sec ?? 0n)
  return secs * 1_000_000_000n + BigInt((m[7] ?? '').padEnd(9, '0'))
}

export function orderFromWire(raw: unknown, path = 'order'): HistoryOrder {
  const o = obj(raw, path)
  const errCode = field(o, 'err_code', path)
  if (typeof errCode !== 'number' || !Number.isSafeInteger(errCode)) throw new Error(`${path}.err_code 应为整数`)
  return {
    exchOrderId: int(o, 'exch_order_id', path),
    clientOrderId: str(o, 'client_order_id', path),
    symbol: str(o, 'symbol', path),
    side: oneOf(o, 'side', path, SIDES),
    type: oneOf(o, 'type', path, ORDER_TYPES),
    tif: oneOf(o, 'tif', path, TIFS),
    price: dec(o, 'price', path),
    qty: dec(o, 'qty', path),
    filledQty: dec(o, 'filled_qty', path),
    avgPrice: decOrNull(o, 'avg_price', path),
    fee: decOrNull(o, 'fee', path),
    feeAsset: strOrNull(o, 'fee_asset', path),
    status: oneOf(o, 'status', path, ORDER_STATUSES),
    errCode,
    tsNs: int(o, 'ts_ns', path),
  }
}

export function fillFromWire(raw: unknown, path = 'fill'): HistoryFill {
  const o = obj(raw, path)
  return {
    tradeId: int(o, 'trade_id', path),
    exchOrderId: int(o, 'exch_order_id', path),
    symbol: str(o, 'symbol', path),
    side: oneOf(o, 'side', path, SIDES),
    price: dec(o, 'price', path),
    qty: dec(o, 'qty', path),
    role: oneOf(o, 'role', path, LIQUIDITY_ROLES),
    fee: decOrNull(o, 'fee', path),
    feeAsset: strOrNull(o, 'fee_asset', path),
    tsNs: int(o, 'ts_ns', path),
  }
}

function array(raw: unknown, path: string): unknown[] {
  if (!Array.isArray(raw)) throw new Error(`${path} 应为数组`)
  return raw
}

export function ledgerPageFromWire(raw: unknown): LedgerPage {
  const o = obj(raw, 'ledger')
  const gaps = array(field(o, 'gaps', 'ledger'), 'ledger.gaps')
  const breaks = array(field(o, 'breaks', 'ledger'), 'ledger.breaks')
  const complete = field(o, 'complete', 'ledger')
  if (typeof complete !== 'boolean') throw new Error('ledger.complete 应为布尔值')
  return {
    complete,
    gapCount: gaps.length,
    breakCount: breaks.length,
    nextCursor: strOrNull(o, 'next_cursor', 'ledger'),
    entries: array(field(o, 'entries', 'ledger'), 'ledger.entries').map((e, i) => {
      const p = `ledger.entries[${i}]`
      const r = obj(e, p)
      const ts = strOrNull(r, 'ts', p)
      return {
        tsNs: ts === null ? null : rfc3339ToNs(ts),
        incarnation: int(r, 'incarnation', p),
        seq: int(r, 'seq', p),
        idx: int(r, 'idx', p),
        asset: str(r, 'asset', p),
        account: str(r, 'account', p),
        bucket: str(r, 'bucket', p),
        type: str(r, 'type', p),
        amount: dec(r, 'amount', p),
        balanceAfter: decOrNull(r, 'balance_after', p),
      }
    }),
  }
}

// ---- 筛选与读取 ----

export const TIME_RANGES = ['all', '24h', '7d', '30d', '90d'] as const
export type TimeRange = (typeof TIME_RANGES)[number]
const RANGE_MS: Record<Exclude<TimeRange, 'all'>, number> = { '24h': 86_400_000, '7d': 7 * 86_400_000, '30d': 30 * 86_400_000, '90d': 90 * 86_400_000 }

/** 时间范围 → start_time 查询值（UTC、以 Z 结尾）；all 不带。now 可注入（测试）。 */
export function startTimeOf(range: TimeRange, now: number = Date.now()): string | null {
  return range === 'all' ? null : new Date(now - RANGE_MS[range]).toISOString()
}

export interface Paged<R> {
  rows: R[]
  /** 下一页游标；null = 到底了。 */
  next: string | null
}

/** 一页的条数。多取一条，用来判断后面还有没有（服务端不给总数）。 */
export const HISTORY_PAGE = 50

function query(params: Record<string, string | null | undefined>): string {
  const q = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) if (v !== null && v !== undefined && v !== '') q.set(k, v)
  return q.toString()
}

/** status：all／open／closed，或某个 ORDER_STATUS_*（服务端原样接受）。 */
export interface OrderFilter { symbol: string; status: string; range: TimeRange }

/** 历史委托：新的在前；游标是上一页最后一行的 exch_order_id（编号为 0 的行没法这样续翻，到那里就当到底）。 */
export async function listOrderHistory(token: string, f: OrderFilter, cursor: string | null): Promise<Paged<HistoryOrder> & { blocked: boolean }> {
  if(rust) return views.historyOrders(token,f,cursor)
  const qs = query({ limit: String(HISTORY_PAGE + 1), status: f.status === 'all' ? null : f.status, symbol: f.symbol === 'all' ? null : f.symbol, start_time: startTimeOf(f.range), before_id: cursor })
  const all = array(await request('GET', `${V1}/orders?${qs}`, { token }), 'orders').map((o, i) => orderFromWire(o, `orders[${i}]`))
  const rows = all.slice(0, HISTORY_PAGE)
  if (all.length <= HISTORY_PAGE) return { rows, next: null, blocked: false }
  // 后面还有：页尾连续的 0 号行（风控直接拒绝、没有编号）没法当游标，顺延到下一页——用最后一个非 0 的号做 before_id，
  // 下一页会把它们连同更早的行一起再给出来。整页都是 0 号行就续翻不了，交给页面提示。
  let end = rows.length
  while (end > 0 && rows[end - 1]?.exchOrderId === 0n) end--
  if (end === 0) return { rows, next: null, blocked: true }
  const kept = rows.slice(0, end)
  return { rows: kept, next: (kept[end - 1] as HistoryOrder).exchOrderId.toString(), blocked: false }
}

export interface FillFilter { symbol: string; side: 'all' | Side; range: TimeRange }

/** 历史成交：接口页内升序、游标是上一页第一行的 trade_id；这里翻成新的在前。方向在服务端没有筛选，只筛已取到的这一页。 */
export async function listFillHistory(token: string, f: FillFilter, cursor: string | null): Promise<Paged<HistoryFill>> {
  if(rust) return views.historyFills(token,f,cursor)
  const qs = query({ limit: String(HISTORY_PAGE + 1), symbol: f.symbol === 'all' ? null : f.symbol, start_time: startTimeOf(f.range), before_id: cursor })
  const asc = array(await request('GET', `${V1}/fills?${qs}`, { token }), 'fills').map((o, i) => fillFromWire(o, `fills[${i}]`))
  const more = asc.length > HISTORY_PAGE
  const kept = more ? asc.slice(1) : asc
  const first = kept[0]
  const rows = kept.reverse().filter((r) => f.side === 'all' || r.side === f.side)
  return { rows, next: more && first !== undefined ? first.tradeId.toString() : null }
}

export interface LedgerFilter { asset: string; range: TimeRange }

export async function listLedger(token: string, f: LedgerFilter, cursor: string | null): Promise<Paged<LedgerEntry> & { complete: boolean; gapCount: number; breakCount: number }> {
  if(rust)return views.ledger(token,f,cursor)
  const qs = query({ limit: String(HISTORY_PAGE), asset: f.asset === 'all' ? null : f.asset, start_time: startTimeOf(f.range), cursor })
  const p = ledgerPageFromWire(await request('GET', `${V1}/ledger?${qs}`, { token }))
  return { rows: p.entries, next: p.nextCursor, complete: p.complete, gapCount: p.gapCount, breakCount: p.breakCount }
}
