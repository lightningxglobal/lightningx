import type { SymbolInfo, Kline } from '../types'
import type { KlineRange, PublicTrade, Ticker24h } from '../market'
import { symbolsFromWire } from '../fromWire'
import { parseDecimalInput } from '../../shared/format/fixed'
import { read } from './http'
import { fixed, publicEvent, symbolOf } from './protocol'
import type { WsClientOptions } from '../ws'

const instruments = new Map<string, SymbolInfo>()
export async function catalog() {
  const rows = symbolsFromWire(await read('trading-rules'))
  instruments.clear()
  for (const s of rows) instruments.set(s.symbol, s)
  return rows
}
async function rules(symbol: string) {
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
    quoteVolume: null,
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

export function dispatchMarket(b: ArrayBuffer, sink: WsClientOptions) {
  const v = new DataView(b),
    type = v.getUint8(0)
  if (type < 20 || type > 23) return
  const s = instruments.get(symbolOf(b))
  if (!s) return
  const f = (i: number) => v.getFloat64(i, true)
  const symbol = s.symbol
  if (type === 22) {
    const value = ticker({ symbol, last: f(9), change: f(17), high: f(25), low: f(33), volume: f(41) }, s)
    sink.onRaw?.({ channel: 'ticker.' + symbol, rustTicker: value })
  } else if (type === 23 && v.getUint8(9) === 1) {
    const row = candle({ time: v.getBigUint64(17, true), open: f(25), high: f(33), low: f(41), close: f(49), volume: f(57) }, s)
    sink.onRaw?.({ channel: 'kline.' + symbol + '.1m', rustCandle: row })
  } else {
    const event = publicEvent(b, s, BigInt(Date.now()) * 1000n)
    if (event) sink.onFrame(event)
  }
}
