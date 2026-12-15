import { rust } from './rust/http'
import * as native from './rust/market'
// 行情包的领域文件（本包独有的读取：行情统计、指数、资金费率及历史、最近成交、K 线）。
// 基座只把现有的 K 线读取原样搬来。
import { MARKET } from '../apiPaths'
import { request } from './client'
import { parseFixed, parseWireDecimal } from '../shared/format/fixed'
import { klinesFromWire } from './fromWire'
import type { Kline } from './types'

/** 时间范围（毫秒，UTC）：带它时只返回已收盘的 K 线（见 openapi 的 getKlines）。limit 1–1000。 */
export interface KlineRange {
  startMs?: bigint
  /** 窗口终点（不含），向下取整到周期边界；窗口是 [end − limit×周期, end)，可能少于 limit 根甚至为空。向前翻历史用它。 */
  endMs?: bigint
  limit?: number
}

export async function getKlines(symbol: string, interval = '1m', range: KlineRange = {}): Promise<Kline[]> {
  if (rust) return native.candles(symbol, interval, range)
  let q = `symbol=${encodeURIComponent(symbol)}&interval=${encodeURIComponent(interval)}`
  if (range.startMs !== undefined) q += `&start_time=${range.startMs.toString()}`
  if (range.endMs !== undefined) q += `&end_time=${range.endMs.toString()}`
  if (range.limit !== undefined) q += `&limit=${range.limit.toString()}`
  return klinesFromWire(await request('GET', `${MARKET}/klines?${q}`))
}

// ---- 24 小时行情、标记价、指数价、资金费率（行情条）----
// 线上价量是定宽十进制字符串：小数位数就是它自己的精度，所以解成「缩放整数＋位数」，绝不经过 number。

/** 定宽十进制：value 是去掉小数点后的整数，scale 是小数位数。 */
export interface Dec {
  value: bigint
  scale: number
}

function decFrom(v: unknown, what: string): Dec {
  if (typeof v !== 'string') throw new Error(`${what} is not a string`)
  const dot = v.indexOf('.')
  return { value: parseWireDecimal(v), scale: dot < 0 ? 0 : v.length - dot - 1 }
}

function obj(v: unknown, what: string): Record<string, unknown> {
  if (typeof v !== 'object' || v === null || Array.isArray(v)) throw new Error(`${what} is not an object`)
  return v as Record<string, unknown>
}

function nsFrom(v: unknown, what: string): bigint {
  if (typeof v !== 'string') throw new Error(`${what} is not a string`)
  return parseFixed(v)
}

/** 24 小时统计（GET market/ticker 的一行、ticker.{symbol} 的数据帧）。 */
export interface Ticker24h {
  open: Dec | null
  high: Dec
  low: Dec
  last: Dec
  change: Dec | null
  /** 百分号单位，固定 6 位小数：-1.250000 即 -1.25%。 */
  changePct: Dec
  /** 基础币。 */
  volume: Dec
  /** 计价币。 */
  quoteVolume: Dec | null
}

/** available: false（没有可信数据）返回 null；缺字段、格式不对抛错。 */
export function tickerFromWire(v: unknown): Ticker24h | null {
  const o = obj(v, 'ticker')
  if (o['available'] !== true) return null
  const d = (k: string) => decFrom(o[k], k)
  return { open: d('open'), high: d('high'), low: d('low'), last: d('last'), change: d('change'), changePct: d('change_pct'), volume: d('volume'), quoteVolume: d('quote_volume') }
}

/** 指数价（GET market/index）；available: false 返回 null（此时价格是零，不能显示成价格）。 */
export function indexFromWire(v: unknown): Dec | null {
  const o = obj(v, 'index')
  return o['available'] === true ? decFrom(o['index_price'], 'index_price') : null
}

export interface MarkPrice {
  mark: Dec
  index: Dec
}

/** mark.{symbol} 的数据帧；available: false 返回 null。 */
export function markFromWire(v: unknown): MarkPrice | null {
  const o = obj(v, 'mark')
  return o['available'] === true ? { mark: decFrom(o['mark_price'], 'mark_price'), index: decFrom(o['index_price'], 'index_price') } : null
}

export interface FundingRates {
  settledAtNs?: bigint
  partial?: boolean
  /** 最近一轮已结算的费率（8 位小数，小数形式：0.0001 即 0.01%）；不可用为 null。 */
  settled: Dec | null
  /** 当前一轮的预测费率；不可用为 null。 */
  predicted: Dec | null
  /** 当前一轮预计的结算时刻（UTC 纳秒）；0 或没有为 null。 */
  nextSettlementNs: bigint | null
}

/** GET market/funding 与 funding.{symbol} 的数据。 */
export function fundingFromWire(v: unknown): FundingRates {
  const o = obj(v, 'funding')
  const next = nsFrom(o['next_settlement_ns'], 'next_settlement_ns')
  return {
    settled: o['available'] === true ? decFrom(o['settled_rate'], 'settled_rate') : null,
    predicted: o['predicted_available'] === true ? decFrom(o['predicted_rate'], 'predicted_rate') : null,
    nextSettlementNs: next > 0n ? next : null,
  }
}

export type MarketKind = 'ticker' | 'mark' | 'index' | 'funding'

/** 行情条订阅的四类频道之一的一帧：数据（null = 数据帧但不可用）或 stale 标记。别的帧返回 null（含 resumed、别的频道）。 */
export type MarketFrame =
  | { kind: 'ticker'; symbol: string; stale: false; value: Ticker24h | null }
  | { kind: 'mark'; symbol: string; stale: false; value: MarkPrice | null }
  | { kind: 'index'; symbol: string; stale: false; value: Dec | null }
  | { kind: 'funding'; symbol: string; stale: false; value: FundingRates }
  | { kind: MarketKind; symbol: string; stale: true }

const KINDS: readonly string[] = ['ticker', 'mark', 'index', 'funding']

export function marketFrameFromWire(v: unknown): MarketFrame | null {
  if (typeof v !== 'object' || v === null) return null
  const o = v as Record<string, unknown>
  const channel = o['channel']
  if (typeof channel !== 'string') return null
  const dot = channel.indexOf('.')
  const kind = channel.slice(0, dot)
  if (dot < 0 || !KINDS.includes(kind)) return null
  const symbol = channel.slice(dot + 1)
  const k = kind as MarketKind
  if (rust && kind === 'ticker' && 'rustTicker' in o) return {kind, symbol, stale:false, value:o['rustTicker'] as Ticker24h|null}
  if (rust && kind === 'funding' && 'rustFunding' in o) return { kind, symbol, stale: false, value: o['rustFunding'] as FundingRates }
  if (o['type'] === 'stale') return { kind: k, symbol, stale: true }
  if (o['type'] !== kind) return null
  const data = o['data']
  switch (k) {
    case 'ticker': return { kind: k, symbol, stale: false, value: tickerFromWire(data) }
    case 'mark': return { kind: k, symbol, stale: false, value: markFromWire(data) }
    case 'index': return { kind: k, symbol, stale: false, value: indexFromWire(data) }
    case 'funding': return { kind: k, symbol, stale: false, value: fundingFromWire(data) }
  }
}

const sym = (symbol: string) => `symbol=${encodeURIComponent(symbol)}`

/** 仅公共行情网关有；别处得 404/1017（按 7.4 处理）。 */
export async function getTicker(symbol: string): Promise<Ticker24h | null> {
  if (rust) return (await native.tickers()).find(row => row.symbol === symbol)?.ticker ?? null
  return tickerFromWire(await request('GET', `${MARKET}/ticker?${sym(symbol)}`))
}

export async function getPrices(symbol: string) {
  const data = native.priceData(await native.prices(symbol))
  return { index: indexFromWire(data.index), mark: markFromWire(data.mark) }
}

export async function getIndex(symbol: string): Promise<Dec | null> {
  if (rust) return (await getPrices(symbol)).index
  return indexFromWire(await request('GET', `${MARKET}/index?${sym(symbol)}`))
}

export async function getFunding(symbol: string): Promise<FundingRates> {
  if (rust) return native.funding(symbol)
  return fundingFromWire(await request('GET', `${MARKET}/funding?${sym(symbol)}`))
}

// ---- K 线推送（kline.{symbol}.1m）----

/**
 * K 线帧的「键」：（kline_seq, candle.open_time_ns, closed）。同一个 kline_seq 可以出现在一根蜡烛的更新帧和它的收盘帧上，
 * 所以连续性要看完整的键，不能只看序号（websocket-public.md 的客户端规则 1）。
 */
export interface KlineKey {
  seq: bigint
  openTimeNs: bigint
  closed: boolean
}

/**
 * kline.{symbol}.1m 的一帧：stale 标记，快照帧，或更新帧。
 *  - 快照帧：last 是快照所对应的、发送方最后发布的那一帧的键（candle 为 null 时也在；零值＝还没有发布过帧）；缺字段为 null。
 *  - 更新帧：prev 是前驱键，必须三个分量齐全，缺一就是格式错误（null）；key 是本帧自己的键（序号或蜡烛缺失为 null）。
 * 数字一律是整数字符串／十进制字符串，进 bigint，不经过 number。
 */
export type KlineFrame =
  | { symbol: string; stale: true }
  | { symbol: string; stale: false; snapshot: true; candle: Kline | null; closed: boolean; last: KlineKey | null }
  | { symbol: string; stale: false; snapshot: false; candle: Kline | null; closed: boolean; key: KlineKey | null; prev: KlineKey | null }

/** 整数字符串（非负）；"1.5"、"-1"、数字、空串都是 null。parseFixed 本身只收 /^-?\d+$/ 且在 int64 内。 */
function optInt(v: unknown): bigint | null {
  if (typeof v !== 'string') return null
  try {
    const n = parseFixed(v)
    return n >= 0n ? n : null
  } catch { return null }
}

/** 三个分量（`${prefix}_seq`、`${prefix}_open_time_ns`、`${prefix}_closed`）齐全且类型对才算键；缺一个或是 null 都返回 null。 */
function keyFrom(d: Record<string, unknown>, prefix: string): KlineKey | null {
  const seq = optInt(d[`${prefix}_seq`])
  const openTimeNs = optInt(d[`${prefix}_open_time_ns`])
  const closed = d[`${prefix}_closed`]
  if (seq === null || openTimeNs === null || typeof closed !== 'boolean') return null
  return { seq, openTimeNs, closed }
}

export function klineFrameFromWire(v: unknown): KlineFrame | null {
  if (typeof v !== 'object' || v === null) return null
  const o = v as Record<string, unknown>
  const channel = o['channel']
  if (typeof channel !== 'string') return null
  const m = /^kline\.([^.]+)\.1m$/.exec(channel)
  if (m === null) return null
  const symbol = m[1] as string
  if (o['type'] === 'stale') return { symbol, stale: true }
  if (rust && o['rustCandle']) return {symbol,stale:false,snapshot:true,candle:o['rustCandle'] as Kline,closed:false,last:null}
  if (o['type'] !== 'kline') return null
  const d = obj(o['data'], 'kline.data')
  const raw = d['candle']
  const candle = raw === null || raw === undefined ? null : (klinesFromWire([raw])[0] ?? null)
  const closed = d['closed'] === true
  if (d['snapshot'] === true) return { symbol, stale: false, snapshot: true, candle, closed, last: keyFrom(d, 'last_kline') }
  const seq = optInt(d['kline_seq'])
  const key = seq === null || candle === null ? null : { seq, openTimeNs: candle.openTimeNs, closed }
  return { symbol, stale: false, snapshot: false, candle, closed, key, prev: keyFrom(d, 'prev_kline') }
}

// ---- 最近公开成交 ----

export interface PublicTrade {
  tradeId: bigint
  price: bigint
  qty: bigint
  takerSide: 'SIDE_BUY' | 'SIDE_SELL'
  tsNs: bigint
}

export function publicTradesFromWire(v: unknown): PublicTrade[] {
  if (!Array.isArray(v)) throw new Error('trades is not an array')
  return v.map((row, i) => {
    const o = obj(row, `trades[${i}]`)
    const side = o['taker_side']
    if (side !== 'SIDE_BUY' && side !== 'SIDE_SELL') throw new Error('taker_side is not a side')
    return { tradeId: nsFrom(o['trade_id'], 'trade_id'), price: decFrom(o['price'], 'price').value, qty: decFrom(o['qty'], 'qty').value, takerSide: side, tsNs: nsFrom(o['ts_ns'], 'ts_ns') }
  })
}

/** 仅公共行情网关有；别处得 404/1017（按 7.4 处理）。最新在前。 */
export async function getTrades(symbol: string, limit = 100): Promise<PublicTrade[]> {
  if (rust) return native.trades(symbol,limit)
  return publicTradesFromWire(await request('GET', `${MARKET}/trades?${sym(symbol)}&limit=${limit.toString()}`))
}

/** GET market/ticker 不带 symbol：全部品种的数组；没有可信数据的品种 ticker 为 null。 */
export function tickerListFromWire(v: unknown): { symbol: string; ticker: Ticker24h | null }[] {
  if (!Array.isArray(v)) throw new Error('ticker list is not an array')
  return v.map((row) => {
    const o = obj(row, 'ticker row')
    if (typeof o['symbol'] !== 'string') throw new Error('ticker row has no symbol')
    return { symbol: o['symbol'], ticker: tickerFromWire(o) }
  })
}

export async function getAllTickers(): Promise<{ symbol: string; ticker: Ticker24h | null }[]> {
  if (rust) return native.tickers()
  return tickerListFromWire(await request('GET', `${MARKET}/ticker`))
}

// ---- 资金费率历史（GET market/funding/history，仅公共行情网关）----

/** 一轮已结算的资金费率。费率是 8 位小数的小数形式（0.0001 即 0.01%），带正负。 */
export interface FundingRound {
  roundId: bigint
  settledRate: Dec
  settledAtNs: bigint
  /** 覆盖率，千分比（0–1000，1000 即 100%）。 */
  coverage: bigint | null
  /** 降级轮次：按零溢价结算。 */
  degraded: boolean
  /** 在定价期限内没有等到可用的标记价，没有结算价。 */
  unpriced: boolean
  /** 结算价来自受保护的订单簿回退。 */
  fallback: boolean
}

export interface FundingHistoryPage {
  /** 本页的轮次，按结算时刻升序。 */
  rounds: FundingRound[]
  /** 下一页的游标；null = 没有下一页。原样回传，不解析、不修改。 */
  nextCursor: string | null
  /** 日志里保留的最早一轮的结算时刻（纳秒）；没有历史是 0。 */
  retainedFromNs: bigint
  /** 日志里记录到的最晚一轮的结算时刻（纳秒）；没有历史是 0。 */
  loggedThroughNs: bigint
}

export function fundingHistoryFromWire(v: unknown): FundingHistoryPage {
  const o = obj(v, 'funding history')
  const data = o['data']
  if (!Array.isArray(data)) throw new Error('funding history data is not an array')
  const cursor = o['next_cursor']
  if (typeof cursor !== 'string') throw new Error('next_cursor is not a string')
  const flag = (r: Record<string, unknown>, k: string): boolean => {
    if (typeof r[k] !== 'boolean') throw new Error(`${k} is not a boolean`)
    return r[k]
  }
  return {
    rounds: data.map((row, i) => {
      const r = obj(row, `funding history data[${i}]`)
      return {
        roundId: nsFrom(r['round_id'], 'round_id'),
        settledRate: decFrom(r['settled_rate'], 'settled_rate'),
        settledAtNs: nsFrom(r['settled_at_ns'], 'settled_at_ns'),
        coverage: nsFrom(r['coverage'], 'coverage'),
        degraded: flag(r, 'degraded'),
        unpriced: flag(r, 'unpriced'),
        fallback: flag(r, 'fallback'),
      }
    }),
    nextCursor: cursor === '' ? null : cursor,
    retainedFromNs: nsFrom(o['retained_from_ns'], 'retained_from_ns'),
    loggedThroughNs: nsFrom(o['logged_through_ns'], 'logged_through_ns'),
  }
}

/** 取一页：cursor 与 fromNs／untilNs 不能同用（接口规定）；limit 1–256。 */
export interface FundingHistoryQuery {
  cursor?: string
  /** 下界（不含）。 */
  fromNs?: bigint
  /** 上界（含）。 */
  untilNs?: bigint
  limit?: number
}

export type FetchFundingHistory = (symbol: string, q?: FundingHistoryQuery) => Promise<FundingHistoryPage>

export const getFundingHistory: FetchFundingHistory = async (symbol, q = {}) => {
  if (q.cursor !== undefined && (q.fromNs !== undefined || q.untilNs !== undefined)) throw new Error('cursor cannot be combined with from_ns/until_ns')
  if (rust) return native.fundingHistory(symbol,q)
  let query = sym(symbol)
  if (q.cursor !== undefined) query += `&cursor=${encodeURIComponent(q.cursor)}`
  if (q.fromNs !== undefined) query += `&from_ns=${q.fromNs.toString()}`
  if (q.untilNs !== undefined) query += `&until_ns=${q.untilNs.toString()}`
  if (q.limit !== undefined) query += `&limit=${q.limit.toString()}`
  return fundingHistoryFromWire(await request('GET', `${MARKET}/funding/history?${query}`))
}
