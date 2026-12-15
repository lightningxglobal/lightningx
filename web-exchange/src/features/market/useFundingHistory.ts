// 资金费率历史（GET market/funding/history）：接口按结算时刻升序、游标向后翻，而用户要先看最近的。
// 做法：先用 limit=1 取一次，只为拿到 logged_through_ns（日志记到的最晚一轮）与 retained_from_ns（最早一轮）；
// 然后取「最近 30 天」这个窗口（from_ns 不含、until_ns 含，窗口首尾相接不重叠），窗口内多于一页就顺着 next_cursor 取完；
// 显示按时间倒序。要更早的就取前一个 30 天窗口，直到窗口起点早于 retained_from_ns（没有更早的了）。
// 不轮询：进弹窗取一次，之后只在用户点「更早」时取。9001 按 retry_after_ms 退避自己重试；404/1017（不在公共行情网关上）= 本环境没有。
import { useCallback, useEffect, useRef, useState } from 'react'
import type { FetchFundingHistory, FundingRound } from '../../api/market'
import { isNotEnabled } from '../../shared/errors/capability'
import { backoffAsk, backoffMs } from './backoff'

/** 一个窗口的跨度：30 天（纳秒）。 */
export const WINDOW_NS = 30n * 86_400n * 1_000_000_000n
/** 一个窗口里最多顺着游标翻几页（每页 256 轮）。 */
export const MAX_PAGES = 4
/** 窗口里的轮次多到 MAX_PAGES 页装不下时，把窗口对半缩短重取，最短这么长（纳秒）；再短还装不下就报错。 */
// Six hours still fits four 256-row pages at one settlement per minute.
export const MIN_WINDOW_NS = 6n * 3600n * 1_000_000_000n

/** 一个窗口翻满 MAX_PAGES 页后还有下一页：装不下，不能静默丢掉余下的轮次。 */
export class WindowTooBig extends Error {}
const LOAD_RETRIES = 5

export interface FundingHistoryView {
  /** loading 首份还没到；ready；off 本环境没有这个接口；error 取失败（9001 会自己退避重试）。 */
  status: 'loading' | 'ready' | 'off' | 'error'
  /** 最近的在前。 */
  rounds: FundingRound[]
  /** 正在取更早的窗口。 */
  loadingMore: boolean
  /** 取更早的窗口失败了（可以再点一次）。 */
  moreFailed: boolean
  /** 没有更早的了。 */
  exhausted: boolean
  loadEarlier: () => void
}

const desc = (a: FundingRound, b: FundingRound): number => (a.settledAtNs < b.settledAtNs ? 1 : a.settledAtNs > b.settledAtNs ? -1 : 0)

function merge(a: readonly FundingRound[], b: readonly FundingRound[]): FundingRound[] {
  const by = new Map<bigint, FundingRound>()
  for (const r of [...a, ...b]) by.set(r.roundId, r)
  return [...by.values()].sort(desc)
}

/** 取 (fromNs, untilNs] 窗口里的全部轮次（多页时顺着游标，最多 MAX_PAGES 页）。 */
async function fetchWindow(fetchPage: FetchFundingHistory, symbol: string, fromNs: bigint, untilNs: bigint): Promise<FundingRound[]> {
  let page = await fetchPage(symbol, { fromNs, untilNs, limit: 256 })
  let out = page.rounds
  for (let i = 1; i < MAX_PAGES && page.nextCursor !== null; i++) {
    page = await fetchPage(symbol, { cursor: page.nextCursor, limit: 256 })
    out = [...out, ...page.rounds]
  }
  if (page.nextCursor !== null) throw new WindowTooBig(`more than ${MAX_PAGES} pages in one window`)
  return out
}

/**
 * 取以 untilNs 为终点的一个窗口：先试 WINDOW_NS；装不下（WindowTooBig）就对半缩短重试，直到 MIN_WINDOW_NS，再装不下就抛出。
 * 窗口 (from, until] 与相邻窗口首尾相接，所以缩短不丢轮次、也不留缝；返回实际取到的窗口起点。
 */
async function fetchWindowFitting(fetchPage: FetchFundingHistory, symbol: string, untilNs: bigint): Promise<{ rounds: FundingRound[]; fromNs: bigint }> {
  for (let span = WINDOW_NS; ; span /= 2n) {
    const fromNs = untilNs > span ? untilNs - span : 0n
    try {
      return { rounds: await fetchWindow(fetchPage, symbol, fromNs, untilNs), fromNs }
    } catch (e) {
      if (!(e instanceof WindowTooBig) || span / 2n < MIN_WINDOW_NS) throw e
    }
  }
}

export function useFundingHistory(symbol: string, fetchPage: FetchFundingHistory, enabled: boolean): FundingHistoryView {
  const [view, setView] = useState<Omit<FundingHistoryView, 'loadEarlier'>>({ status: 'loading', rounds: [], loadingMore: false, moreFailed: false, exhausted: false })
  const [reload, setReload] = useState(0)
  // 已载入窗口的起点（不含）与日志里最早一轮的时刻；gen 在换合约时加一，晚到的旧结果丢掉
  const st = useRef({ windowFrom: 0n, retainedFrom: 0n, busy: false, gen: 0, retries: 0 })
  const symRef = useRef('')

  useEffect(() => {
    if (!enabled) return
    let alive = true
    let timer: ReturnType<typeof setTimeout> | null = null
    if (symRef.current !== symbol) {
      symRef.current = symbol
      st.current = { windowFrom: 0n, retainedFrom: 0n, busy: false, gen: st.current.gen + 1, retries: 0 }
      setView({ status: 'loading', rounds: [], loadingMore: false, moreFailed: false, exhausted: false })
    }
    void (async () => {
      try {
        const probe = await fetchPage(symbol, { limit: 1 })
        if (!alive) return
        if (probe.loggedThroughNs === 0n) { // 还没有任何结算过的轮次
          setView({ status: 'ready', rounds: [], loadingMore: false, moreFailed: false, exhausted: true })
          return
        }
        const { rounds, fromNs: from } = await fetchWindowFitting(fetchPage, symbol, probe.loggedThroughNs)
        if (!alive) return
        st.current.windowFrom = from
        st.current.retainedFrom = probe.retainedFromNs
        st.current.retries = 0
        setView({ status: 'ready', rounds: merge([], rounds), loadingMore: false, moreFailed: false, exhausted: from < probe.retainedFromNs })
      } catch (e) {
        if (!alive) return
        if (isNotEnabled(e)) { setView((v) => ({ ...v, status: 'off' })); return }
        setView((v) => ({ ...v, status: 'error' }))
        const ask = backoffAsk(e)
        if (ask !== null && st.current.retries < LOAD_RETRIES) {
          timer = setTimeout(() => setReload((n) => n + 1), backoffMs(ask, st.current.retries))
          st.current.retries++
        }
      }
    })()
    return () => {
      alive = false
      if (timer !== null) clearTimeout(timer)
    }
  }, [symbol, enabled, fetchPage, reload])

  const loadEarlier = useCallback(() => {
    const s = st.current
    if (!enabled || s.busy || view.status !== 'ready' || view.exhausted) return
    s.busy = true
    const gen = s.gen
    setView((v) => ({ ...v, loadingMore: true, moreFailed: false }))
    fetchWindowFitting(fetchPage, symbol, s.windowFrom).then(
      ({ rounds, fromNs: from }) => {
        if (gen !== st.current.gen) return
        s.busy = false
        s.windowFrom = from
        setView((v) => ({ ...v, rounds: merge(v.rounds, rounds), loadingMore: false, exhausted: from < s.retainedFrom }))
      },
      () => {
        if (gen !== st.current.gen) return
        s.busy = false
        setView((v) => ({ ...v, loadingMore: false, moreFailed: true }))
      },
    )
  }, [enabled, fetchPage, symbol, view.status, view.exhausted])

  return { ...view, loadEarlier }
}
