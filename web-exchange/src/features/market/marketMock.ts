import previewSymbols from '../../../testdata/fixtures/symbols.json'
import { registerMockRoute } from '../../api/mockFetch'
import { MARKET } from '../../apiPaths'
// 开发用的「模拟行情」：让交易页（行情条、K 线、盘口、最近成交）和 /markets 在没有公共行情网关的本地后端上也能看到完整效果。
// 打开方式（只在开发服务器里有效，生产构建里整段被摇掉；不写任何存储）：
//   1. 环境变量 VITE_MOCK_MARKET=1 启动 Vite；或者
//   2. 打开任一地址时带 ?mock-market=1（如 /trade/BTC_USDT?mock-market=1、/markets?mock-market=1）；站内跳转一直有效，整页刷新要再带一次。
// 与账户的模拟无关：不依赖登录，不拦任何请求，只替换行情包各区块的数据来源；打开后在顶栏下面的「模拟数据」条登记一项（app/shell）。
//
// 每个合约一个引擎（MockEngine）：一份两天的 1 分钟历史（确定性的伪随机游走，按「现在」对齐、随时间滚动）、
// 每秒一次的价格游走、由它推出的盘口（带深度、每秒重排）、逐笔成交、24 小时统计与标记价。K 线、盘口、成交、行情条、市场列表
// 读的都是同一个引擎，所以彼此一致。伪随机用 bigint 线性同余，全程 bigint，不经过 number。
import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react'
import { emptyBook, type Book } from '../../api/book'
import type { Currency } from '../../api/currency'
import type { FetchFundingHistory, FundingHistoryPage, FundingRound, PublicTrade } from '../../api/market'
import type { SymbolInfo } from '../../api/types'
import { registerMockBadge } from '../../app/shell/mockRegistry'
import { i18n } from '../../shared/i18n'
import type { Candle } from './candles'
import { aggregate, bucketStart, INTERVAL_SEC, mergeCandles, type KlineInterval } from './klineMath'
import { loadOlderPage, MAX_LOADED, PAGE_LIMIT } from './klinePaging'
import { EMPTY_VIEW, type KlineView } from './useKlines'
import { initialStats, type MarketStats } from './useMarketStats'
import type { TradesView } from './useTrades'

function requested(): boolean {
  if (import.meta.env['VITE_BACKEND'] !== 'reference') return false
  if (!import.meta.env.DEV || typeof window === 'undefined') return false
  return import.meta.env['VITE_MOCK_MARKET'] === '1' || new URLSearchParams(window.location.search).get('mock-market') === '1'
}

/** 模拟行情是否打开（页面加载时定下，不变）。 */
export const MOCK_MARKET: boolean = import.meta.env.DEV && requested()

if (import.meta.env.DEV && MOCK_MARKET) {
  registerMockRoute({
    name: 'preview-instruments',
    delayMs: 0,
    match: (path, method) => method === 'GET' && path === MARKET + '/instruments',
    handle: () => ({ status: 200, body: previewSymbols }),
  })
  registerMockBadge({ id: 'market', title: () => i18n.t('market:mock.badge'), info: () => i18n.t('market:mock.short') })
}

const BASE_PRICE: Record<string, bigint> = { BTC_USDT: 65_000n, ETH_USDT: 3_200n }
const HISTORY_MINUTES = 2880
const DAY_MINUTES = 1440
const BOOK_LEVELS = 40
const TRADES_KEPT = 100
const FUNDING_INTERVAL_SEC = 8n * 3600n

const pow10 = (n: number): bigint => 10n ** BigInt(n)
const MASK = (1n << 64n) - 1n

/** 确定性的 bigint 伪随机（线性同余）：range(n) 给 0..n-1。 */
class Rng {
  private s: bigint
  constructor(seed: bigint) { this.s = (seed ^ 0x9e3779b97f4a7c15n) & MASK }
  range(n: bigint): bigint {
    this.s = (this.s * 6364136223846793005n + 1442695040888963407n) & MASK
    return (this.s >> 33n) % n
  }
  /** -k..k */
  signed(k: bigint): bigint { return this.range(2n * k + 1n) - k }
}

const seedOf = (symbol: string): bigint => [...symbol].reduce((h, ch) => (h * 131n + BigInt(ch.charCodeAt(0))) & MASK, 7n)


// ---- 确定性的价格函数：任何一分钟的价格只由（合约、绝对分钟号）决定 ----
// 引擎的两天历史、向左翻页取到的更早历史（1 分钟往回五万根、更大周期往回三年）都来自它，所以接缝处对得上、刷新后图形不变。
// 几个不同周期的三角波叠加（周、日、几小时、一小时），再加每分钟的小噪声；全程 bigint。
const hash = (x: bigint, salt: bigint): bigint => {
  let h = (x * 0x9e3779b97f4a7c15n + salt) & MASK
  h ^= h >> 29n
  h = (h * 0xbf58476d1ce4e5b9n) & MASK
  return h ^ (h >> 32n)
}
/** -amp..amp 的三角波（周期 period）。 */
const tri = (t: bigint, period: bigint, amp: bigint): bigint => {
  const r = ((t % period) + period) % period
  const v = r < period / 2n ? r : period - r
  return ((4n * v - period) * amp) / period
}

interface Shape {
  sym: SymbolInfo
  base: bigint
  unit: bigint
  seed: bigint
}

const shapeOf = (sym: SymbolInfo): Shape => {
  const base = (BASE_PRICE[sym.symbol] ?? 100n + (seedOf(sym.symbol) % 900n)) * pow10(sym.priceScale)
  return { sym, base, unit: (base / sym.tickSize / 20_000n + 1n) * sym.tickSize, seed: seedOf(sym.symbol) }
}

const snapTo = (sym: SymbolInfo, p: bigint): bigint => {
  const v = p - (p % sym.tickSize)
  return v > sym.tickSize ? v : sym.tickSize
}

/** 第 minute 分钟（Unix 分钟号）的价格。 */
function priceAt(sh: Shape, minute: bigint): bigint {
  const ppm = tri(minute, 20_160n, 4000n) + tri(minute + 3000n, 4320n, 2000n) + tri(minute + 77n, 540n, 800n) + tri(minute + 9n, 61n, 250n) + (hash(minute, sh.seed) % 25n - 12n)
  return snapTo(sh.sym, sh.base + (sh.base * ppm) / 100_000n)
}

/** 以 start 秒开盘、周期 periodSec 的历史蜡烛（start 必须按周期对齐）。 */
function candleAt(sh: Shape, start: bigint, periodSec: bigint): Candle {
  const m0 = start / 60n
  const minutes = periodSec / 60n
  const open = priceAt(sh, m0)
  const close = priceAt(sh, m0 + minutes)
  const samples = minutes < 16n ? minutes : 16n
  let hi = open > close ? open : close
  let lo = open < close ? open : close
  for (let i = 1n; i < samples; i++) {
    const p = priceAt(sh, m0 + (minutes * i) / samples)
    if (p > hi) hi = p
    if (p < lo) lo = p
  }
  const wick = sh.unit * (1n + (hash(m0, sh.seed + periodSec) % 3n))
  hi += wick
  lo = lo - wick > sh.sym.tickSize ? lo - wick : sh.sym.tickSize
  const unitQty = pow10(sh.sym.qtyScale) / 20n
  const volume = (1n + (hash(m0, sh.seed + 1n) % 40n)) * (unitQty > 0n ? unitQty : 1n) * minutes
  return { time: start, open, high: hi, low: lo, close, volume, demo: false }
}

/** 向左翻页能翻多远：1 分钟往回五万根，更大周期往回三年（秒）。 */
const historySpanSec = (periodSec: bigint): bigint => (periodSec === 60n ? 50_000n * 60n : 3n * 365n * 86_400n)

/**
 * 模拟的 getKlines（带 end_time）：窗口 [end − limit×周期, end)，end 向下取整到周期边界；
 * 只返回已收盘的、升序；早于历史下限的没有，所以翻到头得空页（与真接口「可能少于 limit 根甚至为空」一致）。
 */
export function mockKlinePage(sym: SymbolInfo, interval: KlineInterval, endMs: bigint, limit: number, nowSec: bigint): Candle[] {
  const sh = shapeOf(sym)
  const p = INTERVAL_SEC[interval]
  const end = bucketStart(endMs / 1000n, p)
  const floor = bucketStart(nowSec, p) - historySpanSec(p)
  const lo = end - BigInt(limit) * p
  const out: Candle[] = []
  for (let t = lo > floor ? lo : floor; t < end; t += p) {
    if (t >= 0n) out.push(candleAt(sh, t, p))
  }
  return out
}

export class MockEngine {
  readonly sym: SymbolInfo
  /** 1 分钟蜡烛，时间升序，最后一根是进行中的。 */
  minutes: Candle[] = []
  price: bigint
  book: Book = emptyBook()
  /** 最新在前。 */
  trades: PublicTrade[] = []
  version = 0
  private readonly rng: Rng
  private readonly base: bigint
  private readonly unit: bigint
  private nextTradeId = 1000n
  private readonly listeners = new Set<() => void>()

  constructor(sym: SymbolInfo, nowSec: bigint) {
    this.sym = sym
    this.rng = new Rng(seedOf(sym.symbol))
    const sh = shapeOf(sym)
    this.base = sh.base
    this.unit = sh.unit
    this.price = priceAt(sh, bucketStart(nowSec, 60n) / 60n)
    const cur = bucketStart(nowSec, 60n)
    for (let i = HISTORY_MINUTES - 1; i >= 1; i--) this.minutes.push(candleAt(sh, cur - BigInt(i) * 60n, 60n))
    // 进行中的这一分钟：从当前价起步，随后由 step 推进
    this.minutes.push({ time: cur, open: this.price, high: this.price, low: this.price, close: this.price, volume: this.qty(10n), demo: false })
    this.rebuildBook()
  }

  private snap(p: bigint): bigint {
    const t = this.sym.tickSize
    const v = p - (p % t)
    return v > t ? v : t
  }

  private qty(maxUnits: bigint): bigint {
    const unit = pow10(this.sym.qtyScale) / 20n
    const q = (1n + this.rng.range(maxUnits)) * (unit > 0n ? unit : 1n)
    return q - (q % this.sym.stepSize) || this.sym.stepSize
  }

  private move(): bigint {
    // 小幅随机游走，外加向基准价的缓慢回归，免得几天后价格漂得离谱
    const pull = (this.base - this.price) / 400n
    return this.snap(this.price + this.rng.signed(3n) * this.unit + pull)
  }

  /** 24 小时统计：取最近 1440 根 1 分钟。 */
  stats(): MarketStats {
    const w = this.minutes.slice(-DAY_MINUTES)
    const first = w[0]
    const ps = this.sym.priceScale
    if (first === undefined) return initialStats()
    let high = first.high
    let low = first.low
    let volume = 0n
    let quote = 0n
    for (const c of w) {
      if (c.high > high) high = c.high
      if (c.low < low) low = c.low
      volume += c.volume
      quote += (c.volume * c.close) / pow10(this.sym.qtyScale + ps - 2) // 计价额固定 2 位小数
    }
    const price = (value: bigint) => ({ value, scale: ps })
    const last = this.price
    const change = last - first.open
    const tick = this.sym.tickSize
    const nowNext = ((this.minutes.at(-1)?.time ?? 0n) / FUNDING_INTERVAL_SEC + 1n) * FUNDING_INTERVAL_SEC * 1_000_000_000n
    return {
      ticker: {
        status: 'ok',
        value: {
          open: price(first.open), high: price(high), low: price(low), last: price(last), change: price(change),
          changePct: { value: first.open === 0n ? 0n : (change * 100_000_000n) / first.open, scale: 6 },
          volume: { value: volume, scale: this.sym.qtyScale },
          quoteVolume: { value: quote, scale: 2 },
        },
      },
      mark: { status: 'ok', value: { mark: price(last - tick), index: price(last - 2n * tick) } },
      index: { status: 'ok', value: price(last - 2n * tick) },
      funding: { status: 'ok', value: { settled: { value: 10_000n, scale: 8 }, predicted: { value: 12_000n, scale: 8 }, nextSettlementNs: nowNext } },
    }
  }

  private rebuildBook(): void {
    const tick = this.sym.tickSize
    const bestBid = this.snap(this.price - tick)
    const gap = tick * (1n + this.unit / tick / 3n) // 档间距
    const book = emptyBook()
    for (let i = 0; i < BOOK_LEVELS; i++) {
      const n = BigInt(i)
      // 离价差越远量越大一些（像真的挂单分布），再加随机起伏
      const scale = 2n + n / 3n
      if (bestBid - n * gap > 0n) book.bids.set(bestBid - n * gap, this.qty(10n) * scale)
      book.asks.set(bestBid + 2n * tick + n * gap, this.qty(10n) * scale)
    }
    this.book = book
  }

  /** 推进到 nowSec：补齐滚过的分钟、游走一步价格、出 1–3 笔成交、重排盘口。 */
  step(nowSec: bigint): void {
    const cur = bucketStart(nowSec, 60n)
    let last = this.minutes.at(-1)
    while (last !== undefined && cur > last.time) {
      const next: Candle = { time: last.time + 60n, open: this.price, high: this.price, low: this.price, close: this.price, volume: 0n, demo: false }
      this.minutes.push(next)
      last = next
    }
    if (this.minutes.length > HISTORY_MINUTES + 60) this.minutes.splice(0, this.minutes.length - HISTORY_MINUTES)
    const before = this.price
    this.price = this.move()
    const n = 1n + this.rng.range(3n)
    for (let i = 0n; i < n; i++) {
      const q = this.qty(20n)
      const side = this.price >= before ? 'SIDE_BUY' : 'SIDE_SELL'
      this.trades.unshift({ tradeId: this.nextTradeId++, price: this.price, qty: q, takerSide: this.rng.range(4n) === 0n ? (side === 'SIDE_BUY' ? 'SIDE_SELL' : 'SIDE_BUY') : side, tsNs: nowSec * 1_000_000_000n + i * 1_000_000n })
      if (last !== undefined) last.volume += q
    }
    if (this.trades.length > TRADES_KEPT) this.trades.length = TRADES_KEPT
    if (last !== undefined) {
      if (this.price > last.high) last.high = this.price
      if (this.price < last.low) last.low = this.price
      last.close = this.price
    }
    this.rebuildBook()
    this.version++
    for (const l of this.listeners) l()
  }

  subscribe(fn: () => void): () => void {
    this.listeners.add(fn)
    registerTimer()
    return () => {
      this.listeners.delete(fn)
      if (this.listeners.size === 0) unregisterTimerIfIdle()
    }
  }

  hasListeners(): boolean { return this.listeners.size > 0 }
}

// ---- 引擎登记与共用的 1 秒定时器（有人在看才走）----
const engines = new Map<string, MockEngine>()
let timer: ReturnType<typeof setInterval> | null = null
const nowSec = (): bigint => BigInt(Date.now()) / 1000n

function registerTimer(): void {
  if (timer !== null) return
  timer = setInterval(() => {
    const t = nowSec()
    for (const e of engines.values()) if (e.hasListeners()) e.step(t)
  }, 1000)
}
function unregisterTimerIfIdle(): void {
  if (timer === null || [...engines.values()].some((e) => e.hasListeners())) return
  clearInterval(timer)
  timer = null
}

export function engineFor(sym: SymbolInfo): MockEngine {
  const key = `${sym.symbol}/${sym.priceScale}/${sym.qtyScale}/${sym.tickSize.toString()}/${sym.stepSize.toString()}`
  let e = engines.get(key)
  if (e === undefined) {
    e = new MockEngine(sym, nowSec())
    engines.set(key, e)
  }
  return e
}

/** 测试用。 */
export function resetMockEnginesForTest(): void {
  engines.clear()
  if (timer !== null) clearInterval(timer)
  timer = null
}

function useEngineVersion(e: MockEngine, enabled: boolean): void {
  useSyncExternalStore(
    (fn) => (enabled ? e.subscribe(fn) : () => undefined),
    () => e.version,
    () => 0,
  )
}

// ---- 各区块读引擎的钩子（enabled 为 false 时什么都不做）----

/** 行情条：同一份统计。 */
export function useMockMarketStats(sym: SymbolInfo, enabled: boolean): MarketStats {
  const e = engineFor(sym)
  useEngineVersion(e, enabled)
  return enabled ? e.stats() : initialStats()
}

/** 市场列表：全部合约的统计。 */
export function useMockTickers(symbols: readonly SymbolInfo[], enabled: boolean): Map<string, MarketStats> {
  const engs = symbols.map(engineFor)
  const key = symbols.map((s) => s.symbol).join(',')
  const version = useSyncExternalStore(
    (fn) => {
      if (!enabled) return () => undefined
      const offs = engs.map((e) => e.subscribe(fn))
      return () => offs.forEach((o) => o())
    },
    () => engs.reduce((v, e) => v + e.version, 0),
    () => 0,
  )
  return useMemo(() => new Map(enabled ? engs.map((e) => [e.sym.symbol, e.stats()] as const) : []), [enabled, key, version])
}

/** 模拟「请求」要多久（毫秒）：让左缘的加载指示看得见。 */
const PAGE_DELAY_MS = 150

/**
 * K 线：近处的来自引擎（1 分钟是它的历史加进行中的；更大周期是最近一页已收盘的加引擎合成的进行中一根），
 * 更早的由 loadOlder 按 end_time 语义向前取页（mockKlinePage），合并去重。切周期或合约就丢掉翻过的页。
 */
export function useMockKlines(sym: SymbolInfo, interval: KlineInterval, enabled: boolean): KlineView {
  const e = engineFor(sym)
  useEngineVersion(e, enabled)
  const v = e.version
  const key = `${sym.symbol}/${interval}`
  const [olderState, setOlderState] = useState<{ key: string; candles: Candle[]; busy: boolean; exhausted: boolean }>({ key, candles: [], busy: false, exhausted: false })
  const cur = olderState.key === key ? olderState : { key, candles: [] as Candle[], busy: false, exhausted: false }
  // 当前的合约＋周期（渲染时就更新，不等 effect）：在飞的那一页回来时与它不符就作废，换周期那一刻的竞态也不会误杀新的请求
  const keyRef = useRef(key)
  keyRef.current = key
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => () => { if (timer.current !== null) clearTimeout(timer.current) }, [key])

  const sec = INTERVAL_SEC[interval]
  // 当前周期的起点：滚动之后，「最近一页已收盘的」要刷新（上一根这时才收盘）
  const curBucket = interval === '1m' ? 0n : bucketStart(e.minutes.at(-1)?.time ?? 0n, sec)
  const closed = useMemo(
    () => (enabled && interval !== '1m' ? mockKlinePage(sym, interval, curBucket * 1000n, PAGE_LIMIT, nowSec()) : []),
    [enabled, key, curBucket],
  )
  const recent = useMemo(() => {
    if (!enabled) return []
    if (interval === '1m') return e.minutes.slice()
    const start = bucketStart(e.minutes.at(-1)?.time ?? 0n, sec)
    return mergeCandles(closed, aggregate(e.minutes.filter((c) => c.time >= start), sec))
  }, [enabled, interval, e, v, closed, sec])
  const candles = useMemo(() => mergeCandles(cur.candles, recent), [cur.candles, recent])

  const loadOlder = useCallback(() => {
    const first = candles[0]
    if (!enabled || cur.busy || cur.exhausted || first === undefined) return
    if (candles.length >= MAX_LOADED) { setOlderState({ ...cur, exhausted: true }); return }
    setOlderState({ ...cur, busy: true })
    timer.current = setTimeout(() => {
      void loadOlderPage((endMs, limit) => Promise.resolve(mockKlinePage(sym, interval, endMs, limit, nowSec())), first.time, sec).then((page) => {
        if (keyRef.current !== key) return
        setOlderState((s) => ({ key, candles: mergeCandles(page.candles, s.key === key ? s.candles : []), busy: false, exhausted: page.done }))
      })
    }, PAGE_DELAY_MS)
  }, [enabled, candles, cur, sym, interval, sec, key])

  return useMemo<KlineView>(
    () => (enabled ? { candles, status: 'ok', stale: false, loadingOlder: cur.busy, exhausted: cur.exhausted, loadOlder } : EMPTY_VIEW),
    [enabled, candles, cur.busy, cur.exhausted, loadOlder],
  )
}

export function useMockBook(sym: SymbolInfo, enabled: boolean): Book {
  const e = engineFor(sym)
  useEngineVersion(e, enabled)
  return enabled ? e.book : emptyBook()
}

export function useMockTrades(sym: SymbolInfo, enabled: boolean): TradesView {
  const e = engineFor(sym)
  useEngineVersion(e, enabled)
  const v = e.version
  return useMemo<TradesView>(
    () => ({ trades: enabled ? e.trades.slice(0, 50) : [], history: 'ok', stale: false }),
    [enabled, e, v],
  )
}

/** 最新价（模拟）。 */
export function useMockLastPrice(sym: SymbolInfo, enabled: boolean): bigint | null {
  const e = engineFor(sym)
  useEngineVersion(e, enabled)
  return enabled ? e.price : null
}



// ---- 资金费率历史（模拟）：每 8 小时一轮，往回 120 天，费率由（合约名、轮次号）决定；按真接口的语义应答 ----
const FUNDING_ROUND_NS = FUNDING_INTERVAL_SEC * 1_000_000_000n
const FUNDING_RETAINED_ROUNDS = 360n // 120 天

function mockRound(symbol: string, index: bigint): FundingRound {
  const h = hash(index, seedOf(symbol))
  const rate = (h % 41n - 20n) * 1000n + 10_000n // 约 -0.01% … +0.03%，8 位小数
  return {
    roundId: index + 1n,
    settledRate: { value: h % 23n === 0n ? 0n : rate, scale: 8 },
    settledAtNs: index * FUNDING_ROUND_NS,
    coverage: h % 19n === 0n ? 640n + (h % 300n) : 1000n,
    degraded: h % 23n === 0n,
    unpriced: h % 53n === 0n,
    fallback: h % 29n === 0n,
  }
}

/**
 * 模拟的 getFundingHistory：升序、(fromNs 不含, untilNs 含]、limit（默认 100，最大 256）、不透明游标（这里就是下一个轮次号）；
 * 与真接口一样，limit=1 且不给范围时给出 logged_through_ns 与 retained_from_ns。
 */
export const mockFundingHistory: FetchFundingHistory = (symbol, q = {}) => {
  const last = BigInt(Date.now()) * 1_000_000n / FUNDING_ROUND_NS // 最近一个已结算的轮次号
  const first = last - FUNDING_RETAINED_ROUNDS
  const limit = BigInt(Math.max(1, Math.min(256, q.limit ?? 100)))
  let from = first
  let until = last
  if (q.cursor !== undefined) {
    from = BigInt(q.cursor)
    until = last
  } else {
    if (q.fromNs !== undefined) { const f = q.fromNs / FUNDING_ROUND_NS + 1n; from = f > first ? f : first } // 不含：晚于 fromNs 的第一轮
    if (q.untilNs !== undefined) { const u = q.untilNs / FUNDING_ROUND_NS; until = u < last ? u : last } // 含
  }
  const rounds: FundingRound[] = []
  let i = from
  for (; i <= until && BigInt(rounds.length) < limit; i++) rounds.push(mockRound(symbol, i))
  const page: FundingHistoryPage = {
    rounds,
    nextCursor: i <= until ? i.toString() : null,
    retainedFromNs: first * FUNDING_ROUND_NS,
    loggedThroughNs: last * FUNDING_ROUND_NS,
  }
  return new Promise((resolve) => setTimeout(() => resolve(page), 120)) // 模拟网络耗时
}

/** 模拟的币种目录（与账户包模拟里的资产一致：USDT 6 位、BTC 与 ETH 8 位）。 */
export const mockCurrencies = (): Promise<Currency[]> => Promise.resolve([
  { id: 1n, code: 'USDT', scale: 6, minUnit: '0.000001' },
  { id: 2n, code: 'BTC', scale: 8, minUnit: '0.00000001' },
  { id: 3n, code: 'ETH', scale: 8, minUnit: '0.00000001' },
])
