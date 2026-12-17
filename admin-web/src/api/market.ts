import { BadResponseError } from './client.ts'
import { getJson } from './http.ts'
import type { RestTicker, SymbolRow } from './types.ts'

// 公共行情只读接口（pub-gateway 提供）。
// 路径相对同源，由代理转发；不带 Authorization 头，令牌与这里无关。
export const MARKET_BASE = '/api/pub/v1'

// 同一来源地址每秒的公共读取超限；所有行情读口共用一个额度。
export const ERR_RATE_LIMITED = 3014
// ticker：行情副本尚未提供 24 小时统计（部署问题）。
export const ERR_STATS_NOT_DEPLOYED = 9001

export interface MarketApi {
  // 一次取全部品种：必须省略 symbol。
  ticker(signal?: AbortSignal): Promise<RestTicker[]>
  instruments(signal?: AbortSignal): Promise<SymbolRow[]>
}

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

export function createHttpMarketApi(base: string = MARKET_BASE): MarketApi {
  const headers = { Accept: 'application/json' }
  return {
    async ticker(signal) {
      const b = await getJson(`${base}/tickers`, headers, signal)
      if (!Array.isArray(b)) throw new BadResponseError(200, 'ticker shape')
      return b.map((r: unknown) => {
        if (!isObj(r) || typeof r['symbol'] !== 'string') throw new BadResponseError(200, 'ticker symbol')
        const symbol = r['symbol']
        if (r['last'] === null) return { symbol, available: false }
        if (!Number.isFinite(r['last'])) throw new BadResponseError(200, 'ticker last')
        const ticker: RestTicker = { symbol, available: true, last: String(r['last']) }
        for (const key of ['high', 'low', 'volume', 'quote_volume', 'change'] as const) {
          const value = r[key]
          if (value == null) continue
          if (!Number.isFinite(value)) throw new BadResponseError(200, 'ticker value')
          ticker[key === 'change' ? 'change_pct' : key] = String(value)
        }
        return ticker
      })
    },
    async instruments(signal) {
      const b = await getJson(`${base}/instruments`, headers, signal)
      if (!isObj(b) || !Array.isArray(b['instruments'])) throw new BadResponseError(200, 'catalog shape')
      return b['instruments'].map((r: unknown) => {
        if (!isObj(r)) throw new BadResponseError(200, 'instrument shape')
        const { symbol, instrument_id, lifecycle, trading_mode, price_scale, qty_scale, rules } = r
        if (typeof symbol !== 'string' || typeof instrument_id !== 'number' || !Number.isInteger(instrument_id) ||
          instrument_id <= 0 || typeof price_scale !== 'number' || typeof qty_scale !== 'number' ||
          typeof lifecycle !== 'string' || typeof trading_mode !== 'string' || !isObj(rules) ||
          typeof rules['tick_size'] !== 'string' || typeof rules['limit_min_qty'] !== 'string' ||
          typeof rules['limit_qty_step'] !== 'string') throw new BadResponseError(200, 'instrument fields')
        const state = trading_mode === 'OPEN' ? 'TRADING' : trading_mode === 'CLOSE_ONLY' ? 'CLOSE_ONLY' : 'HALTED'
        return {
          symbol, instrument: instrument_id, price_scale, qty_scale,
          trading_state: lifecycle === 'LISTED' ? state : 'NOT_LISTED',
          tick_size: rules['tick_size'], step_size: rules['limit_qty_step'], min_qty: rules['limit_min_qty'],
        }
      })
    },
  }
}
