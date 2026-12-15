// @vitest-environment jsdom
// 资金费率历史：先 limit=1 取日志范围，再取最近 30 天窗口（多页顺着游标取完），要更早的取前一个窗口；倒序显示；不轮询。
import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { ApiError } from '../../api/client'
import type { FetchFundingHistory, FundingHistoryPage, FundingHistoryQuery, FundingRound } from '../../api/market'
import { resetCapabilitiesForTest } from '../../shared/errors/capability'
import { MAX_PAGES, MIN_WINDOW_NS, useFundingHistory, WINDOW_NS, type FundingHistoryView } from './useFundingHistory'

const DAY = 86_400_000_000_000n
const round = (id: bigint, atNs: bigint): FundingRound => ({ roundId: id, settledRate: { value: 10_000n, scale: 8 }, settledAtNs: atNs, coverage: 1000n, degraded: false, unpriced: false, fallback: false })
const envelope = (code: number, status: number, ms = 0n) => new ApiError(status, { errCode: code, errMsg: 'x', retry: 'RETRY_BACKOFF', retryAfterMs: ms, requestId: 'r' }, String(code))

/** 一个假的后端：每天一轮，从 retained 到 logged；按真接口的语义应答 (from 不含, until 含]、limit、游标。 */
function backend(retainedDay: bigint, loggedDay: bigint, calls: FundingHistoryQuery[], step = DAY): FetchFundingHistory {
  return async (_sym, q = {}) => {
    calls.push(q)
    const limit = BigInt(q.limit ?? 100)
    let from = retainedDay
    let until = loggedDay
    if (q.cursor !== undefined) { const [f, u] = q.cursor.split(':'); from = BigInt(f as string); until = BigInt(u as string) } // 游标带着窗口的终点，和真接口一样
    else {
      if (q.fromNs !== undefined) from = q.fromNs / step + 1n > retainedDay ? q.fromNs / step + 1n : retainedDay
      if (q.untilNs !== undefined) until = q.untilNs / step < loggedDay ? q.untilNs / step : loggedDay
    }
    const rounds: FundingRound[] = []
    let i = from
    for (; i <= until && BigInt(rounds.length) < limit; i++) rounds.push(round(i, i * step))
    const page: FundingHistoryPage = { rounds, nextCursor: i <= until ? `${i}:${until}` : null, retainedFromNs: retainedDay * step, loggedThroughNs: loggedDay * step }
    return page
  }
}

const latest: { v: FundingHistoryView } = { v: undefined as unknown as FundingHistoryView }
function Probe({ symbol = 'BTC_USDT', fetchPage }: { symbol?: string; fetchPage: FetchFundingHistory }) {
  latest.v = useFundingHistory(symbol, fetchPage, true)
  return <p data-testid="o">{`${latest.v.status}|${latest.v.rounds.length}|${latest.v.exhausted}|${latest.v.loadingMore}`}</p>
}
const out = () => screen.getByTestId('o').textContent
beforeEach(() => resetCapabilitiesForTest())
afterEach(cleanup)

describe('useFundingHistory', () => {
  it('probes the log range with limit=1, then loads the latest 30-day window and shows it newest first', async () => {
    const calls: FundingHistoryQuery[] = []
    render(<Probe fetchPage={backend(1000n, 1100n, calls)} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|/))
    expect(calls[0]).toEqual({ limit: 1 })
    expect(calls[1]).toEqual({ fromNs: 1100n * DAY - WINDOW_NS, untilNs: 1100n * DAY, limit: 256 })
    expect(calls).toHaveLength(2)
    expect(latest.v.rounds).toHaveLength(30) // 窗口 (1070, 1100]
    expect(latest.v.rounds[0]?.settledAtNs).toBe(1100n * DAY)
    expect(latest.v.rounds.at(-1)?.settledAtNs).toBe(1071n * DAY)
    expect(latest.v.exhausted).toBe(false)
  })

  it('"load earlier" fetches the adjoining window: no overlap, no gap, no duplicates; stops when the window reaches the oldest round', async () => {
    const calls: FundingHistoryQuery[] = []
    render(<Probe fetchPage={backend(1000n, 1100n, calls)} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|30/))
    for (let i = 0; i < 3 && !latest.v.exhausted; i++) {
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.loadingMore).toBe(false))
    }
    const days = latest.v.rounds.map((r) => r.settledAtNs / DAY)
    expect(days[0]).toBe(1100n)
    expect(days.at(-1)).toBe(1000n)
    expect(days).toHaveLength(101)
    expect(new Set(days).size).toBe(101)
    for (let i = 1; i < days.length; i++) expect(days[i - 1]! - days[i]!).toBe(1n) // 倒序、连续
    expect(latest.v.exhausted).toBe(true)
    const n = calls.length
    act(() => latest.v.loadEarlier())
    expect(calls).toHaveLength(n) // 到头了不再请求
  })

  it('a window with more rounds than one page follows the cursor until the window is complete', async () => {
    const calls: FundingHistoryQuery[] = []
    const inner = backend(0n, 600n, calls)
    // 每页只给 10 轮（接口上限 256 的缩小版），窗口里 30 轮要翻 3 页
    const small: FetchFundingHistory = (s, q) => inner(s, { ...q, limit: 10 })
    render(<Probe fetchPage={small} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|30/))
    expect(calls.filter((c) => c.cursor !== undefined)).toHaveLength(2)
    for (const c of calls.filter((c) => c.cursor !== undefined)) expect(c.fromNs).toBeUndefined() // 用游标时不再带范围
  })

  it('no history yet: ready and empty, exhausted, one request only', async () => {
    const calls: FundingHistoryQuery[] = []
    const none: FetchFundingHistory = async (_s, q = {}) => { calls.push(q); return { rounds: [], nextCursor: null, retainedFromNs: 0n, loggedThroughNs: 0n } }
    render(<Probe fetchPage={none} />)
    await waitFor(() => expect(out()).toBe('ready|0|true|false'))
    expect(calls).toHaveLength(1)
  })

  it('not on this gateway (404/1017): "off", no retry', async () => {
    const f = vi.fn(async () => { throw envelope(1017, 404) })
    render(<Probe fetchPage={f as unknown as FetchFundingHistory} />)
    await waitFor(() => expect(out()).toMatch(/^off\|/))
    await new Promise((r) => setTimeout(r, 300))
    expect(f).toHaveBeenCalledTimes(1)
  })

  it('9001 backs off by retry_after_ms and retries by itself, showing the error meanwhile', async () => {
    const calls: FundingHistoryQuery[] = []
    const real = backend(1000n, 1010n, calls)
    let n = 0
    const flaky: FetchFundingHistory = async (s, q) => { if (++n === 1) throw envelope(9001, 503, 200n); return real(s, q) }
    render(<Probe fetchPage={flaky} />)
    await waitFor(() => expect(out()).toMatch(/^error\|/))
    await waitFor(() => expect(out()).toMatch(/^ready\|11/), { timeout: 3000 })
  })

  it('another error is shown as an error and not retried', async () => {
    const f = vi.fn(async () => { throw envelope(1004, 422) })
    render(<Probe fetchPage={f as unknown as FetchFundingHistory} />)
    await waitFor(() => expect(out()).toMatch(/^error\|/))
    await new Promise((r) => setTimeout(r, 400))
    expect(f).toHaveBeenCalledTimes(1)
  })

  it('a failed "earlier" window is flagged, not treated as the end, and can be tried again', async () => {
    const calls: FundingHistoryQuery[] = []
    const real = backend(1000n, 1100n, calls)
    let fail = false
    const f: FetchFundingHistory = async (s, q) => { if (fail && q?.fromNs !== undefined && q.untilNs === 1070n * DAY) throw envelope(9003, 503); return real(s, q) }
    render(<Probe fetchPage={f} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|30/))
    fail = true
    act(() => latest.v.loadEarlier())
    await waitFor(() => expect(latest.v.moreFailed).toBe(true))
    expect(latest.v.exhausted).toBe(false)
    fail = false
    act(() => latest.v.loadEarlier())
    await waitFor(() => expect(latest.v.rounds).toHaveLength(60))
    expect(latest.v.moreFailed).toBe(false)
  })

  it('a result for the previous contract that arrives after switching is dropped', async () => {
    let release: () => void = () => undefined
    const gate = new Promise<void>((r) => { release = r })
    const calls: FundingHistoryQuery[] = []
    const real = backend(1000n, 1010n, calls)
    const f: FetchFundingHistory = async (s, q) => { if (s === 'BTC_USDT') await gate; return real(s, q) }
    const { rerender } = render(<Probe symbol="BTC_USDT" fetchPage={f} />)
    rerender(<Probe symbol="ETH_USDT" fetchPage={f} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|11/))
    release()
    await new Promise((r) => setTimeout(r, 50))
    expect(out()).toMatch(/^ready\|11/)
  })

  it('does not poll: no further requests while the dialog stays open', async () => {
    const calls: FundingHistoryQuery[] = []
    render(<Probe fetchPage={backend(1000n, 1010n, calls)} />)
    await waitFor(() => expect(out()).toMatch(/^ready\|/))
    const n = calls.length
    await new Promise((r) => setTimeout(r, 1500))
    expect(calls).toHaveLength(n)
  })

  describe('a window with more rounds than MAX_PAGES pages can hold never loses rounds silently', () => {
    const HOUR = DAY / 24n
    /** 每小时一轮、每页只给 25 轮：30 天窗口有 720 轮，远超 MAX_PAGES×25 = 100。 */
    const crowded = (calls: FundingHistoryQuery[], logged = 5000n): FetchFundingHistory => {
      const inner = backend(0n, logged, calls, HOUR)
      return (s, q) => inner(s, { ...q, limit: 25 })
    }

    it('can page through more than one day of per-minute settlements', async () => {
      render(<Probe fetchPage={backend(1n, 3000n, [], HOUR / 60n)} />)
      await waitFor(() => expect(latest.v.status).toBe('ready'))
      const first = latest.v.rounds.length
      expect(first).toBeGreaterThan(0)
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.rounds.length).toBeGreaterThan(first))
      expect(latest.v.rounds.every((r, i) => r.roundId === 3000n - BigInt(i))).toBe(true)
    })

    it('shrinks the window by halves until it fits, keeping every round: contiguous, no gap, no duplicate, newest first', async () => {
      const calls: FundingHistoryQuery[] = []
      render(<Probe fetchPage={crowded(calls)} />)
      await waitFor(() => expect(out()).toMatch(/^ready\|/))
      const hours = latest.v.rounds.map((r) => r.settledAtNs / HOUR)
      expect(hours[0]).toBe(5000n) // 最新一轮在最前，没有被截掉
      for (let i = 1; i < hours.length; i++) expect(hours[i - 1]! - hours[i]!).toBe(1n)
      // 窗口缩到装得下：最多 MAX_PAGES 页 × 25 轮
      expect(hours.length).toBeLessThanOrEqual(MAX_PAGES * 25)
      expect(hours.length).toBeGreaterThan(0)
      // 每次尝试的 from 越来越近（对半缩短），终点不变
      const windows = calls.filter((c) => c.untilNs !== undefined)
      expect(windows.every((c) => c.untilNs === 5000n * HOUR)).toBe(true)
      expect(windows.length).toBeGreaterThan(1)
      expect(windows[0]?.fromNs).toBe(5000n * HOUR - WINDOW_NS)
      expect(windows[1]?.fromNs).toBe(5000n * HOUR - WINDOW_NS / 2n)
    })

    it('"load earlier" continues from where the shrunken window started: the next window adjoins it, so nothing is skipped', async () => {
      const calls: FundingHistoryQuery[] = []
      render(<Probe fetchPage={crowded(calls)} />)
      await waitFor(() => expect(out()).toMatch(/^ready\|/))
      const firstCount = latest.v.rounds.length
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.loadingMore).toBe(false))
      await waitFor(() => expect(latest.v.rounds.length).toBeGreaterThan(firstCount))
      const hours = latest.v.rounds.map((r) => r.settledAtNs / HOUR)
      for (let i = 1; i < hours.length; i++) expect(hours[i - 1]! - hours[i]!).toBe(1n) // 两个窗口之间没有缝
      expect(new Set(hours).size).toBe(hours.length)
    })

    it('when even the shortest window does not fit it is an error (initial load) or a "try again" flag (load earlier) — never a silent cut, and the window does not advance', async () => {
      // 每页 1 轮、每小时一轮：MAX_PAGES 页只装 4 轮，最短窗口（约 11 小时）也装不下
      const calls: FundingHistoryQuery[] = []
      const inner = backend(0n, 5000n, calls, HOUR)
      const tiny: FetchFundingHistory = (s, q) => inner(s, { ...q, limit: 1 })
      render(<Probe fetchPage={tiny} />)
      await waitFor(() => expect(out()).toMatch(/^error\|/))
      expect(latest.v.rounds).toHaveLength(0)
      expect(WINDOW_NS / 2n ** 6n).toBeLessThan(MIN_WINDOW_NS * 2n) // 缩短的下限与常量一致
    })

    it('a "load earlier" whose window cannot fit is flagged "try again": rounds unchanged, the window does not advance (the same end is asked again)', async () => {
      const calls: FundingHistoryQuery[] = []
      // 最近 60 天稀疏（每天一轮），更早的密集（每小时一轮、每页 1 轮：最短窗口也装不下）
      const sparse = backend(0n, 100n, [], DAY)
      const dense = backend(0n, 100n * 24n, calls, HOUR)
      // 游标要回到出它的那个后端：密集后端的游标加 h 前缀
      const mixed: FetchFundingHistory = async (s, q = {}) => {
        if (q.cursor?.startsWith('h') === true) {
          const p = await dense(s, { ...q, cursor: q.cursor.slice(1), limit: 1 })
          return { ...p, nextCursor: p.nextCursor === null ? null : `h${p.nextCursor}` }
        }
        if (q.untilNs !== undefined && q.untilNs < 60n * DAY) {
          const p = await dense(s, { ...q, limit: 1 })
          return { ...p, nextCursor: p.nextCursor === null ? null : `h${p.nextCursor}` }
        }
        return sparse(s, { ...q, limit: 256 })
      }
      render(<Probe fetchPage={mixed} />)
      await waitFor(() => expect(out()).toMatch(/^ready\|30/)) // (70, 100] 天
      act(() => latest.v.loadEarlier()) // (40, 70]：终点 70 天在稀疏区，装得下
      await waitFor(() => expect(latest.v.rounds).toHaveLength(60))
      const n = latest.v.rounds.length
      act(() => latest.v.loadEarlier()) // 终点 40 天在密集区：装不下
      await waitFor(() => expect(latest.v.moreFailed).toBe(true))
      expect(latest.v.rounds).toHaveLength(n)
      expect(latest.v.exhausted).toBe(false)
      const before = calls.length
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(calls.length).toBeGreaterThan(before))
      await waitFor(() => expect(latest.v.moreFailed).toBe(true))
      const untils = new Set(calls.filter((c) => c.untilNs !== undefined).map((c) => c.untilNs))
      expect(untils.size).toBe(1) // 两次都问同一个终点：窗口没有推进
      expect(latest.v.rounds).toHaveLength(n)
    })
  })

  it('9001 that never goes away stops after the retry limit and stays an error', async () => {
    const f = vi.fn(async () => { throw envelope(9001, 503) })
    vi.useFakeTimers({ shouldAdvanceTime: true })
    render(<Probe fetchPage={f as unknown as FetchFundingHistory} />)
    for (let i = 0; i < 30; i++) await act(async () => { await vi.advanceTimersByTimeAsync(1000) })
    expect(out()).toMatch(/^error\|/)
    expect(f).toHaveBeenCalledTimes(6) // 首次 + 5 次重试
    vi.useRealTimers()
  })

  // 合同：from_ns 不含、until_ns 含，retained_from_ns 是日志里最早一轮的结算时刻（这一轮存在）。
  // 窗口 (from, until] 含最早一轮 ⇔ from < retained_from。所以：
  //   起点 <  retained_from：最早一轮已在手里 → 到头；
  //   起点 == retained_from：最早一轮恰好被排除在窗口外（不含）→ 还没到头，还能再取一轮；
  //   起点 >  retained_from：更早的还有 → 没到头。
  describe('the "no earlier records" boundary (window start vs retained_from_ns)', () => {
    const settle = async (logged: bigint) => {
      const calls: FundingHistoryQuery[] = []
      render(<Probe fetchPage={backend(1000n, logged, calls)} />)
      await waitFor(() => expect(out()).toMatch(/^ready\|/))
      return calls
    }

    it('window start BEFORE the earliest round: that round is inside the window, so it is the end', async () => {
      await settle(1029n) // 窗口 (999, 1029]：含第 1000 天那一轮
      expect(latest.v.rounds.at(-1)?.settledAtNs).toBe(1000n * DAY)
      expect(latest.v.rounds).toHaveLength(30)
      expect(latest.v.exhausted).toBe(true)
    })

    it('window start EXACTLY at the earliest round: that round is excluded (from is exclusive), so one more round can still be fetched — not the end yet', async () => {
      const calls = await settle(1030n) // 窗口 (1000, 1030]：第 1000 天那一轮不在里面
      expect(calls[1]?.fromNs).toBe(1000n * DAY)
      expect(latest.v.rounds).toHaveLength(30)
      expect(latest.v.rounds.at(-1)?.settledAtNs).toBe(1001n * DAY)
      expect(latest.v.exhausted).toBe(false) // 按钮还在：最早的那一轮没取到
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.rounds).toHaveLength(31))
      expect(latest.v.rounds.at(-1)?.settledAtNs).toBe(1000n * DAY) // 取到了最早的一轮
      expect(latest.v.exhausted).toBe(true)
      const n = calls.length
      act(() => latest.v.loadEarlier())
      expect(calls).toHaveLength(n)
    })

    it('one nanosecond either side of the earliest round decides it: start = earliest - 1ns is the end, start = earliest is not', async () => {
      const R = 1_793_500_000_000_000_000n
      const only = (logged: bigint): FetchFundingHistory => async (_s, q = {}) => {
        // 探测（limit=1）总给最早一轮；窗口查询只给「结算时刻晚于 from_ns」的轮次（from_ns 不含）
        const rounds = q.limit === 1 || q.fromNs === undefined || R > q.fromNs ? [round(1n, R)] : []
        return { rounds, nextCursor: null, retainedFromNs: R, loggedThroughNs: logged }
      }
      const { unmount } = render(<Probe fetchPage={only(R + WINDOW_NS - 1n)} />) // 起点 = R − 1ns：这一轮在窗口里
      await waitFor(() => expect(out()).toMatch(/^ready\|1\|true/))
      unmount()
      render(<Probe fetchPage={only(R + WINDOW_NS)} />) // 起点 = R：这一轮被排除
      await waitFor(() => expect(out()).toMatch(/^ready\|0\|false/))
    })

    it('window start AFTER the earliest round: more history remains', async () => {
      await settle(1031n) // 窗口 (1001, 1031]
      expect(latest.v.rounds.at(-1)?.settledAtNs).toBe(1002n * DAY)
      expect(latest.v.exhausted).toBe(false)
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.rounds).toHaveLength(32)) // 1000…1031 天全部
      expect(latest.v.exhausted).toBe(true)
    })

    it('the same boundary holds for a later window: ending exactly on the earliest round (loaded via "load earlier") is not the end', async () => {
      await settle(1060n) // 首窗 (1030, 1060]
      expect(latest.v.exhausted).toBe(false)
      act(() => latest.v.loadEarlier()) // 次窗 (1000, 1030]：起点恰好等于最早一轮
      await waitFor(() => expect(latest.v.rounds).toHaveLength(60))
      expect(latest.v.exhausted).toBe(false)
      act(() => latest.v.loadEarlier())
      await waitFor(() => expect(latest.v.rounds).toHaveLength(61))
      expect(latest.v.exhausted).toBe(true)
    })
  })
})
