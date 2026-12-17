import type { RestTicker, SymbolRow } from '../../api/types.ts'

// 合约目录行：行＝公共合约表的每个合约，ticker 只补最新价与 24h 数据（没有 ticker 或 available:false 时数值字段为 null，不是 0）。
export interface InstrumentRow {
  symbol: string
  base: string | null
  settle: string | null
  quote: string | null
  state: string
  priceScale: number
  qtyScale: number
  quoteScale: number | null
  tickSize: string
  stepSize: string
  minQty: string
  // 24h 数据
  hasTicker: boolean // ticker 里有这个品种且 available
  last: string | null
  changePct: string | null
  volume: string | null
  quoteVolume: string | null
  tradeCount: string | null
  high: string | null
  low: string | null
}

const s = (v: string | undefined): string | null => (typeof v === 'string' ? v : null)

export function buildInstrumentRows(insts: readonly SymbolRow[], tickers: readonly RestTicker[] | null): InstrumentRow[] {
  const byT = new Map<string, RestTicker>((tickers ?? []).map((t) => [t.symbol, t]))
  return insts
    .map((i): InstrumentRow => {
      const t = byT.get(i.symbol)
      const ok = t?.available === true
      return {
        symbol: i.symbol,
        settle: i.settle_asset || null,
        base: i.base_asset ?? null,
        quote: i.quote_asset ?? null,
        state: i.trading_state,
        priceScale: i.price_scale,
        qtyScale: i.qty_scale,
        quoteScale: i.quote_asset_scale ?? null,
        tickSize: i.tick_size,
        stepSize: i.step_size,
        minQty: i.min_qty,
        hasTicker: ok,
        last: ok ? s(t.last) : null,
        changePct: ok ? s(t.change_pct) : null,
        volume: ok ? s(t.volume) : null,
        quoteVolume: ok ? s(t.quote_volume) : null,
        tradeCount: ok ? s(t.trade_count) : null,
        high: ok ? s(t.high) : null,
        low: ok ? s(t.low) : null,
      }
    })
    .sort((a, b) => (a.symbol < b.symbol ? -1 : a.symbol > b.symbol ? 1 : 0))
}

// 搜索：代码、基础币、计价币任一包含关键字（不区分大小写）。
export function searchInstruments(rows: readonly InstrumentRow[], q: string): InstrumentRow[] {
  const n = q.trim().toLowerCase()
  if (!n) return [...rows]
  return rows.filter((r) => r.symbol.toLowerCase().includes(n) || (r.base ?? '').toLowerCase().includes(n) || (r.quote ?? '').toLowerCase().includes(n))
}
