import type { OpenInterestResponse } from '../../api/generated/adminApi.ts'
import type { RestTicker, StateResponse, SymbolRow } from '../../api/types.ts'
import { haltView } from '../danger/haltView.ts'
import { addDecimal, compareDecimal, isDecimalString } from '../overview/decimal.ts'

// 市场统计的纯数据逻辑（行合并、汇总、排序、分页）。价量金额全程是字符串，不经 Number。

export type MarketRow = {
  symbol: string
  instrumentId: string | null // 合约号：合约表没给就是 null，持仓量对不上
  quote: string | null // 计价币：只取合约表的 quote_asset，不从交易对名猜
  base: string | null
  state: string | null // 市场页叠加风控暂停状态；没有合约表时为 null
  available: boolean
  priceScale: number | null
  qtyScale: number | null
  quoteScale: number | null
  last: string | null
  changePct: string | null
  volume: string | null
  quoteVolume: string | null
  tradeCount: string | null
  bidPrice: string | null
  askPrice: string | null
  bidQty: string | null
  askQty: string | null
}

const s = (v: string | undefined): string | null => (typeof v === 'string' ? v : null)

// 行＝ticker 的每个品种（省略 symbol 时它列出全部品种），合约表只补精度、计价币与交易状态。
// available 为 false 的行，数值字段一律 null（不是 0）：即使后端多给了字段也不采信。
export function buildRows(tickers: readonly RestTicker[], instruments: readonly SymbolRow[] | null): MarketRow[] {
  const byInst = new Map<string, SymbolRow>((instruments ?? []).map((i) => [i.symbol, i]))
  const rows: MarketRow[] = []
  const make = (symbol: string, t: RestTicker): MarketRow => {
    const i = byInst.get(symbol)
    const ok = t.available === true
    return {
      symbol,
      instrumentId: i?.instrument !== undefined ? String(i.instrument) : null,
      quote: i?.quote_asset ?? null,
      base: i?.base_asset ?? null,
      state: i?.trading_state ?? null,
      available: ok,
      priceScale: i ? i.price_scale : null,
      qtyScale: i ? i.qty_scale : null,
      quoteScale: i?.quote_asset_scale ?? null,
      last: ok ? s(t.last) : null,
      changePct: ok ? s(t.change_pct) : null,
      volume: ok ? s(t.volume) : null,
      quoteVolume: ok ? s(t.quote_volume) : null,
      tradeCount: ok ? s(t.trade_count) : null,
      bidPrice: ok ? s(t.bid_price) : null,
      askPrice: ok ? s(t.ask_price) : null,
      bidQty: ok ? s(t.bid_qty) : null,
      askQty: ok ? s(t.ask_qty) : null,
    }
  }
  for (const t of tickers) {
    rows.push(make(t.symbol, t))
  }
  return rows.sort((a, b) => (a.symbol < b.symbol ? -1 : a.symbol > b.symbol ? 1 : 0))
}

// 交易状态取自各风控组。实时暂停的合约即使没有行情行，也要保留在市场表里。
export function buildMarketRows(tickers: readonly RestTicker[], instruments: readonly SymbolRow[] | null, risk: StateResponse | null): MarketRow[] {
  const confirmedRisk = risk?.groups.every((group) => group.status === 'ok' && group.ready === true) ? risk : null
  const quoted = new Set(tickers.map(({ symbol }) => symbol))
  const missing = (instruments ?? []).flatMap((i) => {
    if (quoted.has(i.symbol) || i.trading_state === 'NOT_LISTED') return []
    if (i.trading_state === 'HALTED') return [{ symbol: i.symbol, available: false }]
    const halt = haltView(confirmedRisk, i.instrument === undefined ? undefined : String(i.instrument))
    return halt === 'halted' || halt === 'mixed' ? [{ symbol: i.symbol, available: false }] : []
  })
  return buildRows([...tickers, ...missing], instruments).map((row) => {
    if (row.state !== 'TRADING' && row.state !== 'CLOSE_ONLY') return row
    const halt = haltView(confirmedRisk, row.instrumentId ?? undefined)
    if (halt === 'running') return row
    const state = halt === 'halted' ? 'HALTED' : halt === 'mixed' ? 'MIXED' : 'UNKNOWN'
    return { ...row, state }
  })
}

export interface QuoteTotal {
  quote: string
  total: string | null // 任一成交额读不到时为 null，显示「—」而不是近似
  scale: number | null
  count: number // 计入的品种数
}

export interface Summary {
  byQuote: QuoteTotal[]
  tradeCount: string | null
  active: number // 有 24 小时数据的品种数
  total: number
  noQuote: number // 有数据但不知道计价币（合约表缺失或缺字段），没有计入任何分栏
}

// 按计价币分栏的成交额合计；不同计价币绝不相加。
export function summarizeRows(rows: readonly MarketRow[]): Summary {
  const groups = new Map<string, { total: string | null; scale: number | null; count: number }>()
  let tradeCount: string | null = '0'
  let active = 0
  let noQuote = 0
  for (const r of rows) {
    if (!r.available) continue
    active += 1
    tradeCount = tradeCount === null ? null : addDecimal(tradeCount, r.tradeCount)
    if (r.quote === null) {
      noQuote += 1
      continue
    }
    const g = groups.get(r.quote) ?? { total: '0', scale: r.quoteScale, count: 0 }
    g.total = g.total === null ? null : addDecimal(g.total, r.quoteVolume)
    g.count += 1
    groups.set(r.quote, g)
  }
  const byQuote = [...groups.entries()]
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
    .map(([quote, g]) => ({ quote, ...g }))
  // 一个有数据的品种都没有时，笔数合计不是 0 而是读不到。
  return { byQuote, tradeCount: active === 0 ? null : tradeCount, active, total: rows.length, noQuote }
}

// ---- 排序 ----
export const SORT_KEYS = ['symbol', 'quote', 'last', 'change_pct', 'volume', 'quote_volume', 'trade_count', 'bid_price', 'state'] as const
export type SortKey = (typeof SORT_KEYS)[number]
export type SortDir = 'asc' | 'desc'

export function isSortKey(v: unknown): v is SortKey {
  return typeof v === 'string' && (SORT_KEYS as readonly string[]).includes(v)
}

const NUMERIC_FIELD: Partial<Record<SortKey, keyof MarketRow>> = {
  last: 'last',
  change_pct: 'changePct',
  volume: 'volume',
  quote_volume: 'quoteVolume',
  trade_count: 'tradeCount',
  bid_price: 'bidPrice',
}
const TEXT_FIELD: Partial<Record<SortKey, 'symbol' | 'quote' | 'state'>> = { symbol: 'symbol', quote: 'quote', state: 'state' }

const cmpText = (a: string, b: string): number => (a < b ? -1 : a > b ? 1 : 0)

// 排序：数值列按十进制字符串比较（不经 Number）。读不到的值（暂无数据、字段缺失、不是规范小数）
// 无论升降序都排在最后；同值按交易对名升序，保证稳定。
export function sortRows(rows: readonly MarketRow[], key: SortKey, dir: SortDir): MarketRow[] {
  const sign = dir === 'asc' ? 1 : -1
  const numField = NUMERIC_FIELD[key]
  const textField = TEXT_FIELD[key]
  return [...rows].sort((a, b) => {
    let c: number | null = 0
    if (numField) {
      const va = a[numField] as string | null
      const vb = b[numField] as string | null
      const oka = va !== null && isDecimalString(va)
      const okb = vb !== null && isDecimalString(vb)
      if (!oka || !okb) {
        if (oka !== okb) return oka ? -1 : 1 // 读不到的固定排最后，不受方向影响
        c = 0
      } else {
        c = compareDecimal(va, vb)
      }
    } else if (textField) {
      const va = a[textField]
      const vb = b[textField]
      if (va === null || vb === null) {
        if (va !== vb) return va === null ? 1 : -1
        c = 0
      } else {
        c = cmpText(va, vb)
      }
    }
    if (c) return c * sign
    return cmpText(a.symbol, b.symbol)
  })
}

export function filterRows(rows: readonly MarketRow[], q: string): MarketRow[] {
  const needle = q.trim().toLowerCase()
  if (!needle) return [...rows]
  return rows.filter((r) => r.symbol.toLowerCase().includes(needle))
}

// ---- 分页（客户端）----
export const PAGE_SIZES = [20, 50, 100] as const
export const DEFAULT_PAGE_SIZE = 20

export interface Paged<T> {
  items: T[]
  page: number // 实际生效的页码（越界已回到最后一页）
  pages: number
  total: number
  from: number // 本页第一条的序号（1 起；没有数据为 0）
  to: number
}

export function paginate<T>(all: readonly T[], page: number, size: number): Paged<T> {
  const total = all.length
  const pages = Math.max(1, Math.ceil(total / size))
  const p = Math.min(Math.max(1, page), pages)
  const start = (p - 1) * size
  const items = all.slice(start, start + size)
  return { items, page: p, pages, total, from: total === 0 ? 0 : start + 1, to: start + items.length }
}

// ---- 持仓量（后台汇总，数值全程是字符串，这里不做任何运算）----
export interface OiGroupLine {
  group: string
  asOf: string | null
  follower: boolean
  long: string
  short: string
  scale: string
  accounts: string
}
export interface OiEntry {
  mismatch: boolean
  long: string | null
  short: string | null
  groups: string
  lines: OiGroupLine[]
}

// 按合约号索引：totals 给总计（或精度不一致标记），groups[].items 给分组明细。
export function indexOpenInterest(r: OpenInterestResponse): Map<string, OiEntry> {
  const out = new Map<string, OiEntry>()
  for (const t of r.totals) {
    const ok = t.scale_mismatch !== true && typeof t.long === 'string' && typeof t.short === 'string'
    out.set(t.instrument, { mismatch: !ok, long: ok ? (t.long as string) : null, short: ok ? (t.short as string) : null, groups: t.groups, lines: [] })
  }
  for (const g of r.groups) {
    if (g.status !== 'ok') continue
    for (const it of g.items ?? []) {
      out.get(it.instrument)?.lines.push({ group: g.group, asOf: g.as_of ?? null, follower: g.follower === true, long: it.long, short: it.short, scale: it.scale, accounts: it.accounts })
    }
  }
  return out
}
