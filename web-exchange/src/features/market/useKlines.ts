// 交易页 K 线的数据（真数据）：REST 取历史快照，之后只听 kline.{symbol}.1m 的推送，不轮询（7.2）。
//  - 1 分钟周期：推送的蜡烛按开盘时间替换或追加。
//  - 其余周期：REST 只有已收盘的；进行中的一根用当前周期内的 1 分钟蜡烛合成（先 REST 取本周期起点以来已收盘的 1 分钟，
//    再叠推送）。周期一滚动，重取已收盘的；行情从 stale 恢复、重连后同样重取。
//  - 4 小时、1 天只有公共行情网关有：得 422/1001 就记下「不支持」，图表禁用这两个周期（7.4）。
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { getKlines, klineFrameFromWire } from '../../api/market'
import { useChannels, usePublicStream } from '../../app/streams/Streams'
import { ApiError } from '../../api/client'
import { isKlineIntervalUnavailable } from '../../shared/errors/capability'
import { usePref, setPref } from '../../shared/prefs/prefs'
import type { Candle } from './candles'
import { aggregate, bucketStart, candleFromKline, INTERVAL_SEC, mergeCandles, upsertCandle, withInProgress, type KlineInterval } from './klineMath'
import { backoffAsk, backoffMs } from './backoff'
import { applyKlineFrame, initialKlineSync } from './klineSync'
import { loadOlderPage, MAX_LOADED } from './klinePaging'

export interface KlineView {
  candles: Candle[]
  /** loading 首份历史还没到；ok；unsupported 这个周期在本环境没有；error 取失败。 */
  status: 'loading' | 'ok' | 'unsupported' | 'error'
  /** 行情陈旧（没有可信的实时数据）：图表照旧画已有的，并提示。 */
  stale: boolean
  /** 正在向左取更早的一页（图表左缘显示轻量指示）。 */
  loadingOlder: boolean
  /** 没有更早的数据了（或已载入到内存上限）：不会再请求。 */
  exhausted: boolean
  /** 图表的可见范围走到左缘附近时调用；同时只有一个在飞，到头后什么都不做。 */
  loadOlder: () => void
}

export const NO_OLDER = (): void => undefined
export const EMPTY_VIEW: KlineView = { candles: [], status: 'loading', stale: false, loadingOlder: false, exhausted: false, loadOlder: NO_OLDER }

// ---- 本环境不支持的周期（只在内存里，一次页面生命周期内部署不会变）----
const unsupported = new Set<KlineInterval>()
let unsupportedSnapshot: readonly KlineInterval[] = []
const listeners = new Set<() => void>()
const subscribeUnsupported = (fn: () => void) => { listeners.add(fn); return () => { listeners.delete(fn) } }

export function markIntervalUnsupported(i: KlineInterval): void {
  if (unsupported.has(i)) return
  unsupported.add(i)
  unsupportedSnapshot = [...unsupported]
  for (const l of listeners) l()
}
export const useUnsupportedIntervals = (): readonly KlineInterval[] => useSyncExternalStore(subscribeUnsupported, () => unsupportedSnapshot, () => unsupportedSnapshot)
export function resetUnsupportedForTest(): void { timeRangeOff = false; unsupported.clear(); unsupportedSnapshot = []; for (const l of listeners) l() }

/** 当前周期：偏好里记着的（白名单），本环境不支持的回退到 1 小时。 */
export function useKlineInterval(): [KlineInterval, (i: KlineInterval) => void] {
  const pref = usePref('klineInterval') ?? '1m'
  const off = useUnsupportedIntervals()
  return [off.includes(pref) ? '1h' : pref, (i) => setPref('klineInterval', i)]
}

/** 没有 K 线历史存储的部署：时间参数得 422/1001。 */
const isTimeRangeUnsupported = (e: unknown): boolean => e instanceof ApiError && e.status === 422 && e.envelope?.errCode === 1001

/** 本环境没有时间范围（向左翻历史要它，422/1001）：一次页面生命周期内不会变，记下来就不再请求。 */
let timeRangeOff = false

/** 首屏载入遇到 9001 最多退避重试几次。 */
const LOAD_RETRIES = 5
/** 向左翻页失败后至少隔多久才许再试（毫秒）。 */
const OLDER_RETRY_MS = 1000
/** 成交帧兜底重取的最小间隔（毫秒）。 */
export const FALLBACK_MIN_GAP_MS = 1000

const nowSec = (): bigint => BigInt(Date.now()) / 1000n
const MINUTE_PAGE = 1000
/** 接不上时 kline 频道退订到再订之间隔多久（毫秒）；连续重订阅的次数上限。 */
export const RESUB_GAP_MS = 60
export const MAX_RESUBS = 3
/** 成交帧之后等多久还没有 K 线推送，就重取 1 分钟快照（毫秒）。 */
export const TRADE_REFETCH_MS = 300

/**
 * 本周期起点以来的 1 分钟蜡烛。优先用时间范围（已收盘的，1 天周期超过单次上限就顺着最后一根往后取，最多 3 页）；
 * 没有 K 线历史存储的部署对时间参数回 422/1001，这时退回「最新 500 根」（含进行中的那一根），按周期起点筛——
 * 周期超过 500 分钟（1 天）时开盘价、最高、最低可能不全，只能这样（见 README-features 已知缺口）。
 * 这一步是尽力而为：失败了就只画已收盘的，进行中的那根等推送补上，不能因此整张图报错。
 */
async function fetchBucketMinutes(symbol: string, startSec: bigint): Promise<Candle[]> {
  try {
    let out: Candle[] = []
    let from = startSec * 1000n
    for (let page = 0; page < 3; page++) {
      const ks = (await getKlines(symbol, '1m', { startMs: from, limit: MINUTE_PAGE })).map(candleFromKline)
      for (const c of ks) out = upsertCandle(out, c, 5000)
      const last = ks.at(-1)
      if (ks.length < MINUTE_PAGE || last === undefined) break
      from = (last.time + 60n) * 1000n
    }
    return out
  } catch (e) {
    if (!isTimeRangeUnsupported(e)) return []
    try {
      return (await getKlines(symbol, '1m')).map(candleFromKline).filter((c) => c.time >= startSec)
    } catch {
      return []
    }
  }
}

export function useRealKlines(symbol: string, interval: KlineInterval, enabled: boolean): KlineView {
  const [view, setView] = useState<KlineView>(EMPTY_VIEW)
  // 向左翻历史：gen 在换合约／周期时加一，晚到的旧页（可能是别的合约的）按它丢掉
  const older = useRef({ busy: false, exhausted: false, gen: 0, notBefore: 0 })
  const loadRetries = useRef(0)
  const [reload, setReload] = useState(0)
  const stream = usePublicStream()
  const sec = INTERVAL_SEC[interval]
  const closed = useRef<Candle[]>([])
  const minutes = useRef<Candle[]>([])
  const live = useRef<Candle[]>([]) // 最近推送到的几根 1 分钟（REST 还没回来时到的推送也不丢）
  const key = useRef('')
  const symbolOfKey = useRef('')
  const stale = useRef(false)
  const bucket = useRef<bigint | null>(null)
  const snapshotSeen = useRef(false) // 本次订阅收到过快照帧
  const sync = useRef(initialKlineSync()) // 推送的接链状态（klineSync.ts）
  const resubs = useRef(0) // 连续重订阅了几次还没收到一条接得上的更新帧
  const [resub, setResub] = useState(false) // true：kline 频道暂时退订，下一拍再订（重新订阅）
  const updateSeen = useRef(false) // 本次订阅收到过非快照的 kline 更新帧：这个后端会推 K 线，成交兜底永久关闭

  const compose = (): Candle[] => (interval === '1m' ? closed.current : withInProgress(closed.current, minutes.current, sec))

  useEffect(() => {
    if (!enabled) return
    let alive = true
    let retryTimer: ReturnType<typeof setTimeout> | null = null
    const k = `${symbol}/${interval}`
    if (key.current !== k) {
      key.current = k
      closed.current = []
      minutes.current = []
      live.current = []
      bucket.current = null
      stale.current = false
      older.current = { busy: false, exhausted: false, gen: older.current.gen + 1, notBefore: 0 }
      loadRetries.current = 0
      snapshotSeen.current = false
      updateSeen.current = false
      // 接链状态属于「这个合约的 kline 频道订阅」：频道名只含合约，换周期时订阅没变、网关不会再发快照，
      // 所以只在换合约时重置（换周期也重置的话，之后的更新帧都被当作「还没有快照」丢掉，而且没有陈旧提示）
      if (symbolOfKey.current !== symbol) {
        symbolOfKey.current = symbol
        sync.current = initialKlineSync()
        resubs.current = 0
      }
      setView(EMPTY_VIEW)
    }
    void (async () => {
      try {
        const hist = (await getKlines(symbol, interval)).map(candleFromKline)
        // 进行中那一根的周期起点：优先用手上最近一根蜡烛的时间（推送来的、已收盘的最后一根的下一个周期），浏览器时钟只在什么都没有时兜底
        const latestLive = live.current.at(-1)?.time
        const anchor = latestLive ?? (hist.at(-1) !== undefined ? (hist.at(-1) as Candle).time + sec : nowSec())
        const start = bucketStart(anchor, sec)
        const mins = interval === '1m' ? [] : await fetchBucketMinutes(symbol, start)
        if (!alive) return
        loadRetries.current = 0
        // 重取（重连、陈旧恢复）时与已载入的更早历史合并，不把翻过的丢掉
        closed.current = live.current.reduce((l, c) => (interval === '1m' ? upsertCandle(l, c) : l), mergeCandles(closed.current, hist))
        if (interval !== '1m') {
          const known = [...mins, ...live.current].reduce<bigint | null>((m, c) => (m === null || c.time > m ? c.time : m), null)
          const cur = known === null ? start : bucketStart(known, sec)
          bucket.current = cur // 载入完成时就定好当前周期：载入后第一帧已在新周期也能发现滚动
          minutes.current = live.current.filter((c) => c.time >= cur).reduce((l, c) => upsertCandle(l, c, 5000), mins.filter((c) => c.time >= cur))
        }
        setView((v) => ({ ...v, candles: compose(), status: 'ok', stale: stale.current }))
      } catch (e) {
        if (!alive) return
        if (isKlineIntervalUnavailable(e, interval)) {
          markIntervalUnsupported(interval)
          setView({ ...EMPTY_VIEW, status: 'unsupported' })
          return
        }
        const ask = backoffAsk(e)
        if (ask !== null && loadRetries.current < LOAD_RETRIES) {
          // 数据源暂时不可用：按 retry_after_ms 退避后重取，不停在错误上
          retryTimer = setTimeout(() => setReload((n) => n + 1), backoffMs(ask, loadRetries.current))
          loadRetries.current++
          return
        }
        setView((v) => ({ ...v, status: 'error' }))
      }
    })()
    return () => {
      alive = false
      if (retryTimer !== null) clearTimeout(retryTimer)
    }
  }, [symbol, interval, enabled, reload])

  /** 一根 1 分钟蜡烛的更新（推送或兜底重取来的）：1 分钟周期按开盘时间替换／追加；其余周期叠进进行中那一根，周期滚动就重取已收盘的。 */
  const applyMinute = (c: Candle) => {
    live.current = upsertCandle(live.current, c, 5)
    if (interval === '1m') {
      closed.current = upsertCandle(closed.current, c)
    } else {
      const cur = bucketStart(c.time, sec)
      const rolled = bucket.current !== null && cur > bucket.current
      if (rolled) {
        // 上一根收盘了：先把旧周期的合成结果当作已收盘的放进去（REST 回来前图上不缺这一根），再重取已收盘的来覆盖
        for (const old of aggregate(minutes.current, sec)) closed.current = upsertCandle(closed.current, old)
        setReload((n) => n + 1)
      }
      bucket.current = cur
      minutes.current = upsertCandle(minutes.current.filter((m) => m.time >= cur), c, 5000)
    }
  }

  // 兜底：有的后端（单进程 matchd）不推 kline.{symbol}.1m。收到成交帧后（真行情网关的 K 线推送比成交晚几十毫秒）等一小会儿，
  // 对 1 分钟做一次快照重取——由成交事件触发、节流（最长约 1 秒一次）、同时只有一个在飞，不是轮询。
  // 本次订阅只要收到过一次非快照的 kline 更新帧，就说明这个后端会推 K 线，兜底从此关闭。
  const fb = useRef<{ timer: ReturnType<typeof setTimeout> | null; busy: boolean; pending: boolean; last: number }>({ timer: null, busy: false, pending: false, last: 0 })
  useEffect(() => () => {
    if (fb.current.timer !== null) clearTimeout(fb.current.timer)
    fb.current = { timer: null, busy: false, pending: false, last: 0 }
  }, [symbol, interval])
  const scheduleFallback = () => {
    const f = fb.current
    if (updateSeen.current) return
    if (f.timer !== null || f.busy) { f.pending = true; return }
    const wait = Math.max(TRADE_REFETCH_MS, f.last + FALLBACK_MIN_GAP_MS - Date.now())
    f.timer = setTimeout(() => {
      f.timer = null
      if (updateSeen.current) return
      f.busy = true
      f.last = Date.now()
      const k = key.current
      getKlines(symbol, '1m').then(
        (ks) => {
          if (key.current !== k) return
          for (const c of ks.slice(-5).map(candleFromKline)) applyMinute(c)
          stale.current = false
          setView((x) => (x.status === 'ok' ? { ...x, candles: compose(), stale: false } : x))
        },
        () => {
          // 兜底也取不到：图可能不是最新的，提示出来（下一笔成交再试）
          if (key.current === k) { stale.current = true; setView((x) => ({ ...x, stale: true })) }
        },
      ).finally(() => {
        f.busy = false
        if (f.pending) { f.pending = false; scheduleFallback() }
      })
    }, wait)
  }

  // 漏帧或格式错误：丢弃本地推送状态，把 kline 频道退订再订一次（拿新的快照）；快照来之前图上的最新一根标为陈旧。
  // 连续重订阅 MAX_RESUBS 次都接不上（比如滚动升级期间的旧实例根本不发前驱键）就不再折腾，保持陈旧提示。
  const resubTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => () => {
    // 合约或周期变了（或卸载）：重订阅的间隔定时器作废，并让频道回到「订着」——否则 resub 会永久为 true、频道永远没有推送
    if (resubTimer.current !== null) clearTimeout(resubTimer.current)
    resubTimer.current = null
    setResub(false)
  }, [symbol, interval])
  const resubscribe = () => {
    sync.current = initialKlineSync()
    live.current = []
    stale.current = true
    setView((x) => ({ ...x, stale: true }))
    if (resubs.current >= MAX_RESUBS || resubTimer.current !== null) return
    resubs.current++
    setResub(true)
    resubTimer.current = setTimeout(() => { resubTimer.current = null; setResub(false) }, RESUB_GAP_MS)
  }

  useChannels(stream, enabled ? [...(resub ? [] : [`kline.${symbol}.1m`]), `trades.${symbol}`] : [], {
    onFrame: (f) => {
      if (f.kind === 'trade' && f.symbol === symbol) scheduleFallback()
    },
    onRaw: (v) => {
      let f
      try { f = klineFrameFromWire(v) } catch { return }
      if (f === null || f.symbol !== symbol) return
      if (f.stale) {
        stale.current = true
        sync.current = initialKlineSync() // 陈旧：直到下一帧快照没有可信数据，期间到的更新帧不理
        setView((x) => ({ ...x, stale: true }))
        return
      }
      const step = applyKlineFrame(sync.current, f)
      sync.current = step.state
      if (step.action === 'ignore') return
      if (step.action === 'resubscribe') { resubscribe(); return }
      const wasStale = stale.current
      stale.current = false
      if (f.candle !== null) applyMinute(candleFromKline(f.candle))
      if (!f.snapshot) {
        updateSeen.current = true
        resubs.current = 0 // 接得上了
      }
      // 每一帧快照都可能跳过期间已收盘的蜡烛（网关内部队列溢出时不发 stale，直接重订阅重发快照）：第一帧快照照常处理，
      // 之后每一帧快照、以及陈旧之后的快照，都重取已收盘的补缺口
      if (f.snapshot && (snapshotSeen.current || wasStale)) setReload((n) => n + 1)
      if (f.snapshot) snapshotSeen.current = true
      setView((x) => (x.status === 'ok' ? { ...x, candles: compose(), stale: false } : { ...x, stale: false }))
    },
    onOpen: ({ reconnect }) => {
      snapshotSeen.current = false // 重连后的第一帧快照又是「第一帧」
      updateSeen.current = false
      sync.current = initialKlineSync()
      if (reconnect) setReload((n) => n + 1)
    },
  })

  const loadOlder = useCallback(() => {
    const o = older.current
    const first = closed.current[0]
    if (!enabled || o.busy || o.exhausted || first === undefined || view.status !== 'ok' || Date.now() < o.notBefore) return
    if (timeRangeOff) { // 本环境不支持时间范围（如单进程 matchd）：向左翻不可用，不再请求
      o.exhausted = true
      setView((x) => ({ ...x, exhausted: true }))
      return
    }
    if (closed.current.length >= MAX_LOADED) {
      o.exhausted = true
      setView((x) => ({ ...x, exhausted: true }))
      return
    }
    o.busy = true
    const gen = o.gen
    setView((x) => ({ ...x, loadingOlder: true }))
    loadOlderPage((endMs, limit) => getKlines(symbol, interval, { endMs, limit }).then((ks) => ks.map(candleFromKline)), first.time, INTERVAL_SEC[interval]).then(
      (page) => {
        if (gen !== older.current.gen) return // 换了合约或周期：旧页丢掉
        o.busy = false
        closed.current = mergeCandles(page.candles, closed.current)
        if (page.done) o.exhausted = true
        setView((x) => ({ ...x, candles: compose(), loadingOlder: false, exhausted: o.exhausted }))
      },
      (e: unknown) => {
        if (gen !== older.current.gen) return
        o.busy = false
        if (isTimeRangeUnsupported(e)) { // 422/1001：没有时间范围支持，判到头，不再请求
          timeRangeOff = true
          o.exhausted = true
          setView((x) => ({ ...x, loadingOlder: false, exhausted: true }))
          return
        }
        // 别的失败不判到头，但要退避：9001 按 retry_after_ms，其余至少隔 OLDER_RETRY_MS，用户贴着左缘拖也不会连续重发
        const ask = backoffAsk(e)
        o.notBefore = Date.now() + (ask === null ? OLDER_RETRY_MS : backoffMs(ask, 0))
        setView((x) => ({ ...x, loadingOlder: false }))
      },
    )
    // compose 只读 ref 与 interval
  }, [enabled, symbol, interval, view.status])
  return key.current === `${symbol}/${interval}` ? { ...view, loadOlder } : EMPTY_VIEW
}
