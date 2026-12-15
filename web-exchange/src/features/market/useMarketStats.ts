// 行情快照之后通过 WebSocket 更新；昨收单独读取已收盘的 UTC 日线，跨日或重连时刷新。
// 每一类数据各有四种状态：loading（还没到）、ok、stale（没有可信数据：available:false、陈旧帧、取失败）、
// off（这个环境没开：REST 404/1017 或频道 1004，按 7.4 不当作错误）。stale 与 off 在界面上都是「—」。
import { useEffect, useRef, useState } from 'react'
import { rust } from '../../api/rust/http'
import { getFunding, getPrices, getIndex, getKlines, getTicker, marketFrameFromWire, type Dec, type FundingRates, type MarkPrice, type MarketKind, type Ticker24h } from '../../api/market'
import { usePublicStream, useChannels } from '../../app/streams/Streams'
import { isChannelNotEnabled, isNotEnabled, markCapability, useCapability, withCapability } from '../../shared/errors/capability'
import { backoffAsk, backoffMs } from './backoff'

export type Part<T> = { status: 'loading' } | { status: 'off' } | { status: 'stale' } | { status: 'ok'; value: T }

export interface MarketStats {
  ticker: Part<Ticker24h>
  mark: Part<MarkPrice>
  index: Part<Dec>
  funding: Part<FundingRates>
}

export const LOADING_PART = { status: 'loading' } as const
export const initialStats = (): MarketStats => ({ ticker: LOADING_PART, mark: LOADING_PART, index: LOADING_PART, funding: LOADING_PART })

const part = (value: unknown): Part<never> => (value === null ? { status: 'stale' } : { status: 'ok', value: value as never })

const KINDS: readonly MarketKind[] = ['ticker', 'mark', 'index', 'funding']

const NOT_OK = { stale: { status: 'stale' }, off: { status: 'off' } } as const

/** 第一次得 9001（数据源暂不可订）时按 retry_after_ms 退避后重订一次；至少等这么久。 */
const MIN_RESUBSCRIBE_MS = 200

const DAY_MS = 86_400_000
const utcDayStart = (now: number) => Math.floor(now / DAY_MS) * DAY_MS
const CLOSE_RETRY_MS = 5_000

function usePreviousClose(symbol: string, enabled: boolean, reload: number): bigint | null {
  const [day, setDay] = useState(() => utcDayStart(Date.now()))
  const [previous, setPrevious] = useState<{ symbol: string; day: number; close: bigint | null } | null>(null)

  useEffect(() => {
    if (!enabled) return
    let timer: ReturnType<typeof setTimeout>
    const refreshDay = () => {
      const now = Date.now()
      const current = utcDayStart(now)
      setDay(current)
      clearTimeout(timer)
      timer = setTimeout(refreshDay, current + DAY_MS - now)
    }
    refreshDay()
    document.addEventListener('visibilitychange', refreshDay)
    return () => {
      clearTimeout(timer)
      document.removeEventListener('visibilitychange', refreshDay)
    }
  }, [enabled])

  useEffect(() => {
    if (!enabled) return
    let alive = true
    let retry: ReturnType<typeof setTimeout> | undefined
    const startNs = BigInt(day - DAY_MS) * 1_000_000n
    const load = (allowRetry: boolean) => {
      void getKlines(symbol, '1d', { endMs: BigInt(day), limit: 1 }).then(
        (rows) => {
          if (!alive) return
          const candle = rows.find((row) => row.openTimeNs === startNs && row.tradeCount > 0n && row.close > 0n)
          setPrevious({ symbol, day, close: candle?.close ?? null })
          // 午夜刚过去时，上一根日线可能尚在发布。
          if (candle === undefined && allowRetry) retry = setTimeout(() => load(false), CLOSE_RETRY_MS)
        },
        (error: unknown) => {
          const ask = backoffAsk(error)
          if (alive && allowRetry && ask !== null) retry = setTimeout(() => load(false), backoffMs(ask, 0))
        },
      )
    }
    load(true)
    return () => {
      alive = false
      clearTimeout(retry)
    }
  }, [day, enabled, reload, symbol])

  return enabled && previous?.symbol === symbol && previous.day === day ? previous.close : null
}

/** 真数据。enabled 为 false（模拟行情打开时）什么都不做。换合约时先回到「还没到」，不显示上一个合约的值。 */
export function useRealMarketStats(symbol: string, enabled: boolean): MarketStats & { previousClose: bigint | null } {
  const [held, setHeld] = useState<{ symbol: string; stats: MarketStats }>(() => ({ symbol, stats: initialStats() }))
  const [reload, setReload] = useState(0)
  const previousClose = usePreviousClose(symbol, enabled, reload)
  // 暂时退订（等重订）的频道
  const [paused, setPaused] = useState<readonly MarketKind[]>([])
  // 推送到过的类别：快照比推送晚到时不能把新值盖回旧值
  const pushed = useRef<Record<MarketKind, number>>({ ticker: 0, mark: 0, index: 0, funding: 0 })
  const retried = useRef<Set<MarketKind>>(new Set())
  const timers = useRef<Set<ReturnType<typeof setTimeout>>>(new Set())
  const expiry = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const fundingExpiry = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const armFundingExpiry = () => {
    clearTimeout(fundingExpiry.current)
    fundingExpiry.current = setTimeout(() => put('funding', NOT_OK.stale), 3000)
  }
  const armExpiry = () => {
    clearTimeout(expiry.current)
    expiry.current = setTimeout(() => {
      setHeld(h => h.symbol !== symbol ? h : { symbol, stats: { ...h.stats, index: NOT_OK.stale, mark: NOT_OK.stale } })
    }, 3000)
  }
  useEffect(() => () => {
    clearTimeout(expiry.current)
    clearTimeout(fundingExpiry.current)
  }, [symbol, enabled])
  const stream = usePublicStream()
  const publicMarket = useCapability('public-market')

  const stats = held.symbol === symbol ? held.stats : initialStats()
  const put = (kind: MarketKind, p: Part<never> | Part<unknown>) =>
    setHeld((h) => ({ symbol, stats: { ...(h.symbol === symbol ? h.stats : initialStats()), [kind]: p } as MarketStats }))

  useEffect(() => {
    pushed.current = { ticker: 0, mark: 0, index: 0, funding: 0 }
    retried.current = new Set()
    setPaused([])
    return () => {
      for (const t of timers.current) clearTimeout(t)
      timers.current.clear()
    }
  }, [symbol])

  useEffect(() => {
    if (!enabled) return
    let alive = true
    const seen = { ...pushed.current }
    const fetchOne = (kind: MarketKind, call: () => Promise<unknown>) => {
      const run = kind === 'ticker' ? withCapability('public-market', call) : call()
      const fresh = () => alive && pushed.current[kind] === seen[kind]
      run.then(
        (v) => { if (fresh()) put(kind, part(v)) },
        (e: unknown) => { if (fresh()) put(kind, isNotEnabled(e) ? NOT_OK.off : NOT_OK.stale) },
      )
    }
    fetchOne('ticker', () => getTicker(symbol))
    if (rust) {
      const snapshot = getPrices(symbol).then(pair => {
        if (alive && pushed.current.index === seen.index) armExpiry()
        return pair
      })
      fetchOne('index', () => snapshot.then(pair => pair.index))
      fetchOne('mark', () => snapshot.then(pair => pair.mark))
    } else {
      fetchOne('index', () => getIndex(symbol))
    }
    fetchOne('funding', async () => {
      const quote = await getFunding(symbol)
      if (rust && alive && pushed.current.funding === seen.funding) armFundingExpiry()
      return quote
    })
    return () => { alive = false }
  }, [symbol, enabled, reload])

  // ticker 频道只有公共行情网关有：已知没开就不订阅
  const channels = enabled
    ? KINDS.filter((k) => (k !== 'ticker' || publicMarket !== 'unavailable') && !paused.includes(k)).map((k) => `${k}.${symbol}`)
    : []
  useChannels(stream, channels, {
    onRaw: (v) => {
      let f
      try { f = marketFrameFromWire(v) } catch { return } // 解不开的帧：忽略（下一帧或重连快照会纠正）
      if (f === null || f.symbol !== symbol) return
      if (rust && f.kind === 'index') armExpiry()
      if (rust && f.kind === 'funding') armFundingExpiry()
      pushed.current[f.kind]++
      if (!f.stale) retried.current.delete(f.kind)
      put(f.kind, f.stale ? NOT_OK.stale : part(f.value))
    },
    onFrame: (f) => {
      if (f.kind !== 'error' || f.channel === null) return
      const kind = KINDS.find((k) => f.channel === `${k}.${symbol}`)
      if (kind === undefined) return
      pushed.current[kind]++
      if (isChannelNotEnabled(f, f.channel)) { // 1004：这个环境没有这个频道（7.4）
        if (kind === 'ticker') markCapability('public-market', 'unavailable')
        put(kind, NOT_OK.off)
        return
      }
      // 别的错误（9001 数据源暂不可订、3011、3014…）：没有可信的实时值，不能让行情条停在旧快照上看似实时
      put(kind, NOT_OK.stale)
      if (f.envelope.errCode === 9001 && !retried.current.has(kind)) {
        retried.current.add(kind)
        setPaused((p) => [...p, kind])
        const ask = f.envelope.retryAfterMs
        const wait = ask <= 200n ? MIN_RESUBSCRIBE_MS : ask <= 1000n ? 1000 : 5000 // 档位：不把毫秒数当 number 算
        const t = setTimeout(() => {
          timers.current.delete(t)
          setPaused((p) => p.filter((k) => k !== kind))
        }, wait)
        timers.current.add(t)
      }
    },
    // 断线期间漏掉的推送：重连后用快照对账（首次连上的快照由上面的 effect 取）；重连也会重订被拒的频道
    onOpen: ({ reconnect }) => { if (reconnect) setReload((n) => n + 1) },
  })
  return { ...stats, previousClose }
}
