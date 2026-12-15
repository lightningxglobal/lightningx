import type { SymbolInfo, Kline } from '../types'
import type { KlineRange, PublicTrade, Ticker24h } from '../market'
import { symbolsFromWire } from '../fromWire'
import { formatFixed, parseDecimalInput } from '../../shared/format/fixed'
import { read } from './http'
import { fixed, publicEvent, symbolOf } from './protocol'
import type { WsClientOptions } from '../ws'

export const defaultLeverages = new Map<string, number>()
export const instrumentIds = new Map<string, number>()
const instruments = new Map<string, SymbolInfo>()
interface Instrument {
  instrument_id: number
  symbol: string
  price_scale: number
  qty_scale: number
  lifecycle: string
  trading_mode: string
  rules: {
    tick_size: string
    limit_min_qty: string
    limit_max_qty?: string | null
    limit_qty_step: string
    default_leverage?: number | null
  }
}

function decimal(value: string, scale: number) {
  const [whole, fraction = ''] = value.split('.')
  if (!/^\d+(\.\d+)?$/.test(value) || /[1-9]/.test(fraction.slice(scale))) throw new Error('Invalid instrument grid')
  return scale ? whole + '.' + fraction.slice(0, scale).padEnd(scale, '0') : whole
}

export async function catalog() {
  const { instruments: entries } = await read<{ instruments: Instrument[] }>('instruments')
  // Binary market frames carry only eight ASCII bytes. Exclude collisions as well.
  const ambiguous = new Set(entries.filter((i) => i.symbol.length > 8).map((i) => i.symbol.slice(0, 8)))
  const active = entries.filter((i) => i.lifecycle === 'LISTED' && i.symbol.length <= 8 && !ambiguous.has(i.symbol))
  const rows = symbolsFromWire(active.map((i) => ({
    symbol: i.symbol,
    trading_state: i.trading_mode === 'OPEN' ? 'TRADING' : i.trading_mode === 'CLOSE_ONLY' ? 'CLOSE_ONLY' : 'HALTED',
    price_scale: i.price_scale,
    qty_scale: i.qty_scale,
    tick_size: decimal(i.rules.tick_size, i.price_scale),
    step_size: decimal(i.rules.limit_qty_step, i.qty_scale),
    min_qty: decimal(i.rules.limit_min_qty, i.qty_scale),
    ...(i.rules.limit_max_qty ? { max_qty_limit: decimal(i.rules.limit_max_qty, i.qty_scale) } : {}),
  })))
  instrumentIds.clear()
  defaultLeverages.clear()
  for (const i of active) {
    instrumentIds.set(i.symbol, i.instrument_id)
    if (i.rules.default_leverage) defaultLeverages.set(i.symbol, i.rules.default_leverage)
  }
  instruments.clear()
  for (const s of rows) instruments.set(s.symbol, s)
  return rows
}
export async function rules(symbol: string) {
  if (!instruments.has(symbol)) await catalog()
  const s = instruments.get(symbol)
  if (!s) throw new Error('Unknown instrument')
  return s
}
interface Tick {
  symbol: string
  last: number | null
  change: number
  high: number
  low: number
  volume: number
  quote_volume?: number | null
}
function ticker(row: Tick, s: SymbolInfo): Ticker24h | null {
  if (row.last === null) return null
  const dec = (n: number, scale = s.priceScale) => ({ value: fixed(n, scale), scale })
  return {
    last: dec(row.last),
    high: dec(row.high),
    low: dec(row.low),
    volume: dec(row.volume, s.qtyScale),
    changePct: { value: BigInt(Math.round(row.change * 1e6)), scale: 6 },
    quoteVolume: row.quote_volume == null ? null : dec(row.quote_volume, s.priceScale + s.qtyScale),
    open: null,
    change: null,
  }
}
export async function tickers() {
  if (!instruments.size) await catalog()
  const rows = await read<Tick[]>('tickers')
  return rows.flatMap((row) => {
    const s = instruments.get(row.symbol)
    return s ? [{ symbol: s.symbol, ticker: ticker(row, s) }] : []
  })
}
interface Bar {
  time: number | bigint
  open: number
  high: number
  low: number
  close: number
  volume: number
}
function candle(row: Bar, s: SymbolInfo): Kline {
  const price = (p: number) => fixed(p, s.priceScale)
  return {
    openTimeNs: BigInt(row.time) * 1000000000n,
    open: price(row.open),
    high: price(row.high),
    low: price(row.low),
    close: price(row.close),
    volume: fixed(row.volume, s.qtyScale),
    quoteVolume: 0n,
    tradeCount: 0n,
  }
}
export async function candles(symbol: string, interval: string, range: KlineRange) {
  const s = await rules(symbol)
  const query = new URLSearchParams({ symbol, interval, limit: String(range.endMs !== undefined ? 1000 : (range.limit ?? 200)) })
  const rows = await read<Bar[]>('klines?' + query)
  return rows
    .filter((row) => {
      const ms = BigInt(row.time) * 1000n
      return (range.startMs === undefined || ms >= range.startMs) && (range.endMs === undefined || ms < range.endMs)
    })
    .slice(-(range.limit ?? 200))
    .map((r) => candle(r, s))
}
export async function trades(symbol: string, limit: number): Promise<PublicTrade[]> {
  const s = await rules(symbol)
  const rows = await read<{ trade_id: string; side: string; price: string; quantity: string; time: number }[]>(
    'market-trades?' + new URLSearchParams({ symbol, limit: String(limit) }),
  )
  return rows.map((r) => {
    const price = parseDecimalInput(r.price, s.priceScale),
      qty = parseDecimalInput(r.quantity, s.qtyScale)
    if (!price.ok || !qty.ok || !['buy', 'sell'].includes(r.side)) throw new Error('Invalid trade')
    return {
      tradeId: BigInt(r.trade_id),
      price: price.value,
      qty: qty.value,
      takerSide: r.side === 'buy' ? 'SIDE_BUY' : 'SIDE_SELL',
      tsNs: BigInt(r.time) * 1000000n,
    }
  })
}

interface PricePair {
  symbol: string
  index_price: string
  mark_price: string
}

export async function prices(symbol: string) {
  const pair = await read<PricePair>('prices?' + new URLSearchParams({ symbol }))
  if (pair.symbol !== symbol) throw new Error('Unexpected reference price symbol')
  return pair
}

export function priceData(pair: PricePair) {
  const available = /[1-9]/.test(pair.index_price)
  return {
    index: { ...pair, available },
    mark: { ...pair, available: available && /[1-9]/.test(pair.mark_price) },
  }
}

export function dispatchMarket(b: ArrayBuffer, sink: WsClientOptions) {
  const v = new DataView(b),
    type = v.getUint8(0)
  if (type === 26 && b.byteLength === 65) {
    const symbol = new TextDecoder().decode(new Uint8Array(b, 1, 16)).replace(/\0+$/, '')
    const rate = (offset: number) => {
      const n = v.getBigInt64(offset, true)
      return n === -(1n << 63n) ? null : String(n)
    }
    const rustFunding = fundingData({
      predicted_rate_e9: rate(17), last_rate_e9: rate(25),
      next_settlement_at_ms: v.getBigInt64(33, true), settled_at_ms: v.getBigInt64(41, true),
      interval_secs: v.getUint32(57, true), sample_count: v.getUint32(61, true),
    })
    sink.onRaw?.({ channel: 'funding.' + symbol, rustFunding })
    return
  }
  if (type === 25 && b.byteLength === 33) {
    const symbol = new TextDecoder().decode(new Uint8Array(b, 1, 16)).replace(/\0+$/, '')
    const data = priceData({
      symbol,
      index_price: formatFixed(v.getBigInt64(17, true), 8),
      mark_price: formatFixed(v.getBigInt64(25, true), 8),
    })
    for (const kind of ['index', 'mark'] as const) {
      sink.onRaw?.({ channel: kind + '.' + symbol, type: kind, data: data[kind] })
    }
    return
  }
  if (type < 20 || type > 23) return
  const s = instruments.get(symbolOf(b))
  if (!s) return
  const f = (i: number) => v.getFloat64(i, true)
  const symbol = s.symbol
  if (type === 22) {
    if (b.byteLength < 49) return
    const value = ticker({
      symbol, last: f(9), change: f(17), high: f(25), low: f(33), volume: f(41),
      quote_volume: b.byteLength >= 57 ? f(49) : null,
    }, s)
    sink.onRaw?.({ channel: 'ticker.' + symbol, rustTicker: value })
  } else if (type === 23 && v.getUint8(9) === 1) {
    const row = candle({ time: v.getBigUint64(17, true), open: f(25), high: f(33), low: f(41), close: f(49), volume: f(57) }, s)
    sink.onRaw?.({ channel: 'kline.' + symbol + '.1m', rustCandle: row })
  } else {
    const event = publicEvent(b, s, BigInt(Date.now()) * 1000n)
    if (event) sink.onFrame(event)
  }
}

interface FundingQuote {
  last_rate_e9: string | null
  predicted_rate_e9: string | null
  next_settlement_at_ms: number | bigint
  settled_at_ms: number | bigint
  sample_count: number
  interval_secs: number
}

function fundingData(row: FundingQuote) {
  const rate = (n: string | null) => n == null ? null : { value: BigInt(n), scale: 9 }
  return {
    settled: rate(row.last_rate_e9),
    predicted: rate(row.predicted_rate_e9),
    partial: row.predicted_rate_e9 != null && row.sample_count * 60 < row.interval_secs,
    nextSettlementNs: row.next_settlement_at_ms > 0 ? BigInt(row.next_settlement_at_ms) * 1000000n : null,
    settledAtNs: BigInt(row.settled_at_ms) * 1000000n,
  }
}

export async function funding(symbol: string) {
  const data = await read<{ funding: (FundingQuote & { symbol: string })[] }>('funding?' + new URLSearchParams({ symbol }))
  const quote = data.funding.find((r) => r.symbol === symbol)
  if (!quote) throw new Error('Missing funding quote')
  return fundingData(quote)
}

export async function fundingHistory(symbol: string, q: import('../market').FundingHistoryQuery) {
  const params = new URLSearchParams(q.cursor)
  params.set('symbol', symbol)
  if (q.limit !== undefined) params.set('limit', String(q.limit))
  if (q.fromNs !== undefined) params.set('from_ns', String(q.fromNs))
  if (q.untilNs !== undefined) params.set('until_ns', String(q.untilNs))
  const page = await read<{
    first: string
    last: string
    next: number | null
    items: { id: string; rate_e9: string; time_ns: string; sample_count: string | null; interval_secs: string | null }[]
  }>('funding-history?' + params)
  if (page.next !== null) params.set('offset', String(page.next))
  return {
    rounds: page.items.map((r) => ({
      roundId: BigInt(r.id),
      settledAtNs: BigInt(r.time_ns),
      settledRate: { value: BigInt(r.rate_e9), scale: 9 },
      coverage: r.sample_count != null && r.interval_secs && BigInt(r.interval_secs) > 0n
        ? BigInt(r.sample_count) * 60000n / BigInt(r.interval_secs) : null,
      degraded: false,
      unpriced: false,
      fallback: false,
    })),
    retainedFromNs: BigInt(page.first),
    loggedThroughNs: BigInt(page.last),
    nextCursor: page.next === null ? null : params.toString(),
  }
}
