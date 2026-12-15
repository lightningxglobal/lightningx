import { describe, expect, it } from 'vitest'
import type { KlineFrame, KlineKey } from '../../api/market'
import type { Kline } from '../../api/types'
import { applyKlineFrame, cmpKey, initialKlineSync, type KlineSync } from './klineSync'

type Data = Extract<KlineFrame, { stale: false }>
const k = (seq: bigint, t: bigint, closed = false): KlineKey => ({ seq, openTimeNs: t, closed })
const candle = (t: bigint): Kline => ({ openTimeNs: t, open: 1n, high: 1n, low: 1n, close: 1n, volume: 1n, quoteVolume: 0n, tradeCount: 1n })
const snap = (last: KlineKey | null, c: Kline | null = null): Data => ({ symbol: 'BTC_USDT', stale: false, snapshot: true, candle: c, closed: false, last })
const upd = (key: KlineKey | null, prev: KlineKey | null, c: Kline | null = candle(key?.openTimeNs ?? 0n)): Data =>
  ({ symbol: 'BTC_USDT', stale: false, snapshot: false, candle: c, closed: key?.closed ?? false, key, prev })
const feed = (s: KlineSync, ...frames: Data[]) => frames.reduce((acc, f) => { const r = applyKlineFrame(acc.state, f); return { state: r.state, actions: [...acc.actions, r.action] } }, { state: s, actions: [] as string[] })

const T = 1_793_499_960_000_000_000n
const T1 = T + 60_000_000_000n

describe('applyKlineFrame', () => {
  it('a snapshot is taken as the base: its last_kline_* key, not the frame\'s own sequence', () => {
    // 晚订阅者：快照帧的水位可能大于最后发布帧的 kline_seq；接链只看 last_kline_*
    const r = feed(initialKlineSync(), snap(k(90n, T)))
    expect(r.state.last).toEqual(k(90n, T))
    expect(r.actions).toEqual(['apply'])
    expect(feed(r.state, upd(k(91n, T), k(90n, T))).actions).toEqual(['apply'])
    expect(feed(r.state, upd(k(101n, T), k(100n, T))).actions).toEqual(['resubscribe']) // 在水位 100 上接链会漏掉 91…100
  })

  it('a chain of updates applies one after another, advancing the base each time', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(10n, T)), upd(k(13n, T), k(11n, T)), upd(k(14n, T1), k(13n, T)))
    expect(r.actions).toEqual(['apply', 'apply', 'apply', 'apply']) // 序号可以跳号（11 → 13），只要前驱键对得上
    expect(r.state.last).toEqual(k(14n, T1))
  })

  it('the same kline_seq carries both the update and the closing frame: the closing frame\'s prev is the update frame\'s key', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(10n, T)), upd(k(11n, T, true), k(11n, T)))
    expect(r.actions).toEqual(['apply', 'apply', 'apply'])
    expect(r.state.last).toEqual(k(11n, T, true))
  })

  it('losing the update frame before the close is detected too (only comparing kline_seq would miss it)', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T, true), k(11n, T))) // 漏了 (11, T, false)
    expect(r.actions).toEqual(['apply', 'resubscribe'])
  })

  it('a missed frame (prev does not match the last seen key) discards the state and asks to re-subscribe', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(12n, T), k(11n, T)))
    expect(r.actions).toEqual(['apply', 'resubscribe'])
    expect(r.state).toEqual(initialKlineSync())
  })

  it('a previous key that matches in seq but not in open time or closed is also a gap', () => {
    expect(feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T1), k(10n, T1))).actions).toEqual(['apply', 'resubscribe'])
    expect(feed(initialKlineSync(), snap(k(10n, T, true)), upd(k(11n, T1), k(10n, T, false))).actions).toEqual(['apply', 'resubscribe'])
  })

  it('an update with a missing or null previous key (any component) is malformed: discard and re-subscribe', () => {
    expect(feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), null)).actions).toEqual(['apply', 'resubscribe'])
  })

  it('an update without a candle or without its own sequence is malformed too', () => {
    expect(feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(10n, T), null)).actions).toEqual(['apply', 'resubscribe'])
    expect(feed(initialKlineSync(), snap(k(10n, T)), upd(null, k(10n, T))).actions).toEqual(['apply', 'resubscribe'])
  })

  it('duplicate and out-of-date frames are dropped without a re-subscribe', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(10n, T)), upd(k(11n, T), k(10n, T)), upd(k(9n, T), k(8n, T)))
    expect(r.actions).toEqual(['apply', 'apply', 'ignore', 'ignore'])
    expect(r.state.last).toEqual(k(11n, T))
  })

  it('updates before any snapshot (in flight from the old subscription) are ignored, not treated as a gap', () => {
    expect(feed(initialKlineSync(), upd(k(11n, T), k(10n, T))).actions).toEqual(['ignore'])
  })

  it('a snapshot with no candle still carries the base: zero values mean nothing was published yet, and the first update chains from them', () => {
    const r = feed(initialKlineSync(), snap(k(0n, 0n)), upd(k(1n, T), k(0n, 0n)))
    expect(r.actions).toEqual(['apply', 'apply'])
    // 零值前驱只对「本地也还没有帧」成立；本地已有帧时发送方重启了，按漏帧处理
    expect(feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(0n, 0n))).actions).toEqual(['apply', 'resubscribe'])
  })

  it('a snapshot replaces everything, even in the middle of a chain', () => {
    const r = feed(initialKlineSync(), snap(k(10n, T)), upd(k(11n, T), k(10n, T)), snap(k(50n, T1)), upd(k(51n, T1), k(50n, T1)))
    expect(r.actions).toEqual(['apply', 'apply', 'apply', 'apply'])
  })

  it('a snapshot without the last_kline_* key (an old instance during a rolling upgrade): the first update becomes the base', () => {
    const r = feed(initialKlineSync(), snap(null), upd(k(11n, T), k(10n, T)), upd(k(12n, T), k(11n, T)), upd(k(14n, T), k(13n, T)))
    expect(r.actions).toEqual(['apply', 'apply', 'apply', 'resubscribe'])
  })

  it('keys compare by sequence, then open time, then closed (false before true); sequences above 2^53 stay exact', () => {
    expect(cmpKey(k(2n, T), k(1n, T1))).toBe(1)
    expect(cmpKey(k(1n, T), k(1n, T1))).toBe(-1)
    expect(cmpKey(k(1n, T, true), k(1n, T, false))).toBe(1)
    expect(cmpKey(k(9_007_199_254_740_993n, T), k(9_007_199_254_740_992n, T))).toBe(1)
    expect(cmpKey(k(1n, T), k(1n, T))).toBe(0)
  })
})
