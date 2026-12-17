import { ApiError, UnreachableError } from '../client.ts'
import type { MarketApi } from '../market.ts'
import type { RestTicker, SymbolRow } from '../types.ts'

// 哨兵：只在 mock 代码里出现，check-dist 据此确认 mock 构建含行情 mock、生产构建不含。
export const MARKET_MOCK_SENTINEL = 'market-mock-sentinel-4c2e'

export const MARKET_SCENARIOS = ['market-empty', 'market-error', 'market-9001', 'market-3014', 'market-flaky', 'market-many', 'market-huge'] as const
export type MarketScenario = (typeof MARKET_SCENARIOS)[number]
export function isMarketScenario(v: unknown): v is MarketScenario {
  return typeof v === 'string' && (MARKET_SCENARIOS as readonly string[]).includes(v)
}

function inst(
  symbol: string,
  base: string,
  quote: string,
  ps: number,
  qs: number,
  quoteScale: number,
  state: string,
): SymbolRow {
  const id = IDS[symbol]
  return {
    symbol,
    ...(id !== undefined ? { instrument: id } : {}),
    trading_state: state,
    price_scale: ps,
    qty_scale: qs,
    tick_size: `0.${'0'.repeat(Math.max(ps - 1, 0))}1`,
    step_size: qs === 0 ? '1' : `0.${'0'.repeat(qs - 1)}1`,
    min_qty: qs === 0 ? '1' : `0.${'0'.repeat(qs - 1)}1`,
    base_asset: base,
    quote_asset: quote,
    quote_asset_scale: quoteScale,
  }
}

// 合约号（与持仓量汇总 mock 一致）；AVAX／BNB／PEPE 刻意没有合约号：对不上的显示「—」。
const IDS: Record<string, number> = { BTC_USDT: 1, BTC_USDC: 2, ETH_USDT: 3, ETH_USDC: 4, ETH_BTC: 5, SOL_USDT: 6, SOL_BTC: 7, DOGE_USDT: 8, XRP_USDT: 9, LINK_USDT: 10, SOL_USDC: 11 }

// 14 个合约：三种计价币、四种交易状态、大数、小数位各不相同。
export const MOCK_INSTRUMENTS: SymbolRow[] = [
  inst('AVAX_USDT', 'AVAX', 'USDT', 3, 2, 6, 'TRADING'),
  inst('BNB_USDT', 'BNB', 'USDT', 2, 4, 6, 'HALTED'),
  inst('BTC_USDC', 'BTC', 'USDC', 2, 6, 6, 'TRADING'),
  inst('BTC_USDT', 'BTC', 'USDT', 2, 6, 6, 'TRADING'),
  inst('DOGE_USDT', 'DOGE', 'USDT', 5, 0, 6, 'TRADING'),
  inst('ETH_BTC', 'ETH', 'BTC', 6, 4, 8, 'TRADING'),
  inst('ETH_USDC', 'ETH', 'USDC', 2, 5, 6, 'TRADING'),
  inst('ETH_USDT', 'ETH', 'USDT', 2, 5, 6, 'TRADING'),
  inst('LINK_USDT', 'LINK', 'USDT', 3, 2, 6, 'NOT_LISTED'),
  inst('PEPE_USDT', 'PEPE', 'USDT', 10, 0, 6, 'TRADING'),
  inst('SOL_BTC', 'SOL', 'BTC', 7, 2, 8, 'TRADING'),
  inst('SOL_USDC', 'SOL', 'USDC', 3, 3, 6, 'TRADING'),
  inst('SOL_USDT', 'SOL', 'USDT', 3, 3, 6, 'TRADING'),
  inst('XRP_USDT', 'XRP', 'USDT', 4, 1, 6, 'CLOSE_ONLY'),
]

const W = { window_start_ns: '1790000000000000000', window_end_ns: '1790082800000000000' }
function t(
  symbol: string,
  o: string,
  h: string,
  l: string,
  last: string,
  change: string,
  pct: string,
  vol: string,
  qvol: string,
  n: string,
  bid: string,
  bq: string,
  ask: string,
  aq: string,
): RestTicker {
  return {
    symbol,
    available: true,
    open: o,
    high: h,
    low: l,
    last,
    change,
    change_pct: pct,
    volume: vol,
    quote_volume: qvol,
    trade_count: n,
    bid_price: bid,
    bid_qty: bq,
    ask_price: ask,
    ask_qty: aq,
    ...W,
  }
}
const none = (symbol: string): RestTicker => ({ symbol, available: false })

// 按品种名排序（与接口一致）。成交额取真实量级、各行小数位不同；超过 2^53 的极端大数留在各测试的专用夹具里，不放默认 mock。
export const MOCK_TICKERS: RestTicker[] = [
  t('AVAX_USDT', '35.120', '38.900', '34.500', '38.250', '3.130', '8.912300', '1250000.50', '48211305.250000', '48211', '38.240', '120.50', '38.260', '98.00'),
  none('BNB_USDT'),
  t('BTC_USDC', '64000.00', '65500.00', '63800.00', '65100.25', '1100.25', '1.719141', '312.450000', '20100123.456789', '9120', '65100.00', '0.500000', '65100.50', '0.250000'),
  t('BTC_USDT', '64010.50', '65620.00', '63790.10', '65123.45', '1112.95', '1.738785', '18211.123456', '1181923457.123456', '1204331', '65123.40', '1.250000', '65123.50', '0.800000'),
  t('DOGE_USDT', '0.12500', '0.12600', '0.11800', '0.12000', '-0.00500', '-4.000000', '980000000', '116400000.000000', '88123', '0.11990', '1500000', '0.12010', '2300000'),
  t('ETH_BTC', '0.052000', '0.053100', '0.051800', '0.052900', '0.000900', '1.730769', '5120.5000', '271.12345678', '3011', '0.052890', '10.0000', '0.052910', '12.5000'),
  t('ETH_USDC', '3400.00', '3480.00', '3390.00', '3470.50', '70.50', '2.073529', '8000.12345', '27650123.100000', '15002', '3470.40', '2.00000', '3470.60', '1.50000'),
  t('ETH_USDT', '3401.20', '3482.10', '3388.00', '3472.75', '71.55', '2.103711', '152001.54321', '523411200.250000', '402118', '3472.70', '5.00000', '3472.80', '4.20000'),
  none('LINK_USDT'),
  t('PEPE_USDT', '0.0000081200', '0.0000085000', '0.0000079900', '0.0000082000', '0.0000000800', '0.985222', '90071992547409930000', '738590337.500000', '9007199254740993', '0.0000081900', '5000000000', '0.0000082100', '7000000000'),
  t('SOL_BTC', '0.0023000', '0.0024100', '0.0022800', '0.0023000', '0.0000000', '0.000000', '1200.00', '2.76000000', '412', '0.0022990', '15.00', '0.0023010', '20.00'),
  none('SOL_USDC'),
  t('SOL_USDT', '148.200', '151.000', '146.500', '147.800', '-0.400', '-0.269906', '2300456.789', '341212345.678900', '221005', '147.790', '300.000', '147.810', '250.000'),
  t('XRP_USDT', '0.5500', '0.5600', '0.5100', '0.5200', '-0.0300', '-5.454545', '41000000.0', '21800000.5', '70112', '0.5190', '90000.0', '0.5210', '88000.0'),
]

// market-many：55 个合约（够翻 3 页），USDT／USDC 交替；用来演示与测试分页。
function manyData(): { tickers: RestTicker[]; instruments: SymbolRow[] } {
  const instruments: SymbolRow[] = []
  const tickers: RestTicker[] = []
  for (let i = 1; i <= 55; i++) {
    const quote = i % 2 === 0 ? 'USDC' : 'USDT'
    const symbol = `T${String(i).padStart(3, '0')}_${quote}`
    instruments.push(inst(symbol, `T${i}`, quote, 2, 3, 6, i % 11 === 0 ? 'HALTED' : 'TRADING'))
    tickers.push(
      i % 13 === 0
        ? none(symbol)
        : t(symbol, '10.00', '12.00', '9.00', `${10 + i}.50`, `${i}.50`, `${i}.250000`, `${i * 1000}.123`, `${i * 12345}.500000`, String(i * 7), `${10 + i}.40`, '1.000', `${10 + i}.60`, '2.000'),
    )
  }
  return { tickers, instruments }
}

function readScenario(): MarketScenario | null {
  try {
    const v = new URLSearchParams(window.location.search).get('scenario')
    return isMarketScenario(v) ? v : null
  } catch {
    return null
  }
}

function envelope(status: number, code: number, msg: string, retryAfterMs: string): ApiError {
  return new ApiError({ status, errCode: code, errMsg: msg, retry: 'RETRY_AFTER_WAIT', retryAfterMs, requestId: MARKET_MOCK_SENTINEL })
}

// 公共行情 mock：不需要令牌。?scenario=market-* 只在创建时读一次。
export function createMockMarketApi(scenario: MarketScenario | null = readScenario()): MarketApi {
  let tickerCalls = 0
  return {
    ticker: async () => {
      tickerCalls += 1
      if (scenario === 'market-error') throw new UnreachableError()
      if (scenario === 'market-flaky' && tickerCalls > 1) throw new UnreachableError()
      if (scenario === 'market-9001') throw envelope(503, 9001, 'ticker statistics not deployed', '0')
      if (scenario === 'market-3014') throw envelope(429, 3014, 'rate limited', '1000')
      if (scenario === 'market-empty') return []
      if (scenario === 'market-many') return manyData().tickers
      if (scenario === 'market-huge') return structuredClone(MOCK_TICKERS).map((x) => (x.symbol === 'AVAX_USDT' ? { ...x, quote_volume: '123456789012345678.123456' } : x)) // 极端大数专用夹具：验证数字不折行
      return structuredClone(MOCK_TICKERS)
    },
    instruments: async () => {
      if (scenario === 'market-empty') return []
      if (scenario === 'market-many') return manyData().instruments
      return structuredClone(MOCK_INSTRUMENTS)
    },
  }
}
