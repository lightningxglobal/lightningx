import { describe, expect, it } from 'vitest'
import { applyDepthFrame, applyFetchedSnapshot, fetchFailed, initialDepth, MAX_BUFFER, requestDepthFetch, type DepthFrame, type DepthState, type Step } from './depthSync'

const lv = (price: bigint, qty: bigint) => ({ price, qty })
// 增量帧默认 prev_depth_seq = depth_seq - 1（逐条的老序列）；要造跳号或接不上的帧，显式传 prev。
const mk = (frameType: 'snapshot' | 'delta') => (seq: bigint, bids: [bigint, bigint][], asks: [bigint, bigint][] = [], prev?: bigint): DepthFrame => ({
  frameType, depthSeq: seq, prevDepthSeq: frameType === 'snapshot' ? null : (prev ?? seq - 1n),
  delta: { bids: bids.map(([p, q]) => lv(p, q)), asks: asks.map(([p, q]) => lv(p, q)) },
})
const snap = mk('snapshot')
const delta = mk('delta')
const bids = (s: DepthState) => [...s.book.bids].sort((a, b) => (a[0] < b[0] ? -1 : 1))

/** 把一串 WS 帧喂给状态机，累计「要求发起的拉取次数」。 */
function feed(state: DepthState, frames: DepthFrame[]): { state: DepthState; fetches: number } {
  let fetches = 0
  for (const f of frames) {
    const r: Step = applyDepthFrame(state, f)
    state = r.state
    if (r.fetch) fetches++
  }
  return { state, fetches }
}

describe('基本同步', () => {
  it('快照整个替换底图', () => {
    const a = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const b = applyDepthFrame(a, snap(4n, [[200n, 1n]])).state
    expect([...b.book.bids]).toEqual([[200n, 1n]])
    expect(b.seq).toBe(4n)
  })
  it('连续增量按绝对量叠加，qty 0 清空', () => {
    let s = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]], [[110n, 2n]])).state
    s = applyDepthFrame(s, delta(4n, [[100n, 9n]], [[110n, 0n]])).state
    expect(s.book.bids.get(100n)).toBe(9n)
    expect(s.book.asks.has(110n)).toBe(false)
    expect(s.seq).toBe(4n)
  })
  it('重复或过期的增量/快照被丢弃，不触发拉取', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(5n, [[100n, 5n]])).state
    for (const f of [delta(5n, [[100n, 1n]]), delta(4n, [[100n, 1n]]), snap(4n, [[100n, 1n]])]) {
      const r = applyDepthFrame(s0, f)
      expect(r.state).toBe(s0)
      expect(r.fetch).toBe(false)
    }
  })
})

describe('拉快照期间到达的增量不能丢（繁忙盘口的重拉循环）', () => {
  it('跳号 -> 发起一次拉取；拉取期间 3 条增量到达；快照落地后全部重放，盘口与服务端一致', () => {
    // 服务端真实序列：seq 3 快照 {100:5}，之后 4: 100->6，5: 101 新增，6: 100 清空，7: 102 新增，8: 101->9
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    // 客户端漏了 4，先收到 5 -> 断档
    const gap = applyDepthFrame(s0, delta(5n, [[101n, 1n]]))
    expect(gap.fetch).toBe(true)
    expect(gap.state.syncing).toBe(true)
    // 拉取在飞，期间 6、7、8 到达：不再要求新的拉取，且被缓冲
    const during = feed(gap.state, [delta(6n, [[100n, 0n]]), delta(7n, [[102n, 3n]]), delta(8n, [[101n, 9n]])])
    expect(during.fetches).toBe(0)
    expect(during.state.buffer.map((f) => f.depthSeq)).toEqual([5n, 6n, 7n, 8n])
    // 快照到达，S=5（已含 4、5 的结果：100->6, 101:1），缓冲里 <=5 的丢，6、7、8 重放
    const landed = applyFetchedSnapshot(during.state, snap(5n, [[100n, 6n], [101n, 1n]]))
    expect(landed.fetch).toBe(false)
    expect(landed.state.syncing).toBe(false)
    expect(landed.state.fetching).toBe(false)
    expect(landed.state.seq).toBe(8n)
    expect(bids(landed.state)).toEqual([[101n, 9n], [102n, 3n]])
    // 之后的活增量 9 直接接上，不再触发拉取
    const next = applyDepthFrame(landed.state, delta(9n, [[103n, 1n]]))
    expect(next.fetch).toBe(false)
    expect(next.state.seq).toBe(9n)
  })

  it('同一时刻只有一个拉取在飞：连续多条断档增量只要求一次', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const r = feed(s0, [delta(10n, []), delta(11n, []), delta(13n, []), delta(20n, [])])
    expect(r.fetches).toBe(1)
    expect(r.state.fetching).toBe(true)
  })

  it('没有底图（还没收到任何快照）时来的增量：要求一次拉取并缓冲', () => {
    const r = feed(initialDepth(), [delta(1n, [[1n, 1n]]), delta(2n, [[2n, 1n]])])
    expect(r.fetches).toBe(1)
    const landed = applyFetchedSnapshot(r.state, snap(0n, []))
    expect(landed.state.seq).toBe(2n)
    expect(bids(landed.state)).toEqual([[1n, 1n], [2n, 1n]])
  })

  it('缓冲本身有洞：重放到洞前为止，再拉一次（仍只有一个在飞）', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const gap = applyDepthFrame(s0, delta(5n, [[101n, 1n]]))
    const during = feed(gap.state, [delta(6n, [[102n, 1n]]), delta(9n, [[109n, 1n]])]) // 缺 7、8
    const landed = applyFetchedSnapshot(during.state, snap(4n, [[100n, 6n]]))
    expect(landed.fetch).toBe(true)
    expect(landed.state.seq).toBe(6n) // 重放了 5、6，停在洞前
    expect(landed.state.syncing).toBe(true)
    expect(landed.state.fetching).toBe(true)
    // 第二次快照 S=9 覆盖了洞，正常结束
    const done = applyFetchedSnapshot(landed.state, snap(9n, [[100n, 6n], [101n, 1n], [102n, 1n], [109n, 1n]]))
    expect(done.fetch).toBe(false)
    expect(done.state.syncing).toBe(false)
    expect(done.state.seq).toBe(9n)
  })

  it('缓冲有上限：溢出就丢弃重来，快照落地后不信缓冲、再拉一次', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    let st = applyDepthFrame(s0, delta(5n, [])).state
    for (let i = 0; i < MAX_BUFFER + 10; i++) st = applyDepthFrame(st, delta(BigInt(6 + i), [])).state
    expect(st.buffer.length).toBeLessThanOrEqual(MAX_BUFFER)
    expect(st.overflowed).toBe(true)
    const landed = applyFetchedSnapshot(st, snap(5n, [[100n, 5n]]))
    expect(landed.fetch).toBe(true)
    expect(landed.state.buffer).toEqual([])
    expect(landed.state.overflowed).toBe(false)
  })

  it('拉取失败：放弃本轮，下一条断档增量可以重新触发', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const gap = applyDepthFrame(s0, delta(5n, []))
    const failed = fetchFailed(gap.state)
    expect(failed.fetching).toBe(false)
    expect(failed.syncing).toBe(false)
    expect(failed.buffer).toEqual([])
    expect(applyDepthFrame(failed, delta(7n, [])).fetch).toBe(true)
  })

  it('对齐中收到过期快照：缺口还在，要再拉', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(10n, [[100n, 5n]])).state
    const gap = applyDepthFrame(s0, delta(13n, []))
    const stale = applyFetchedSnapshot(gap.state, snap(9n, []))
    expect(stale.fetch).toBe(true)
    expect(stale.state.seq).toBe(10n)
  })

  it('已有拉取在飞时，再次主动要求不会重复发起', () => {
    const first = requestDepthFetch(initialDepth())
    expect(first.fetch).toBe(true)
    expect(requestDepthFetch(first.state).fetch).toBe(false)
  })

  it('拉取在飞时 WS 快照先到并且缓冲有洞：不能再叠一个拉取', () => {
    const s0 = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const gap = applyDepthFrame(s0, delta(5n, [])) // 拉取 A 在飞
    const during = feed(gap.state, [delta(9n, [])]) // 缓冲：5、9（有洞）
    const ws = applyDepthFrame(during.state, snap(6n, [[100n, 6n]])) // WS 快照 S=6 落地，重放 9 发现洞
    expect(ws.fetch).toBe(false) // A 还在飞，由它来补
    expect(ws.state.fetching).toBe(true)
    expect(ws.state.syncing).toBe(true)
    // A 的结果回来（S=9）收尾
    const done = applyFetchedSnapshot(ws.state, snap(9n, [[100n, 6n]]))
    expect(done.fetch).toBe(false)
    expect(done.state.syncing).toBe(false)
    expect(done.state.seq).toBe(9n)
  })
})

describe('depth_seq 单调、可以跳号：连续性看 prev_depth_seq', () => {
  it('跳号但 prev 对得上的增量照常应用', () => {
    const a = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const r = applyDepthFrame(a, delta(9n, [[101n, 1n]], [], 3n))
    expect(r.fetch).toBe(false)
    expect(r.state.seq).toBe(9n)
    expect([...r.state.book.bids].length).toBe(2)
  })

  it('prev 接不上（中间漏了一帧）就重拉快照，不带洞往下走', () => {
    const a = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    const r = applyDepthFrame(a, delta(12n, [[101n, 1n]], [], 9n))
    expect(r.fetch).toBe(true)
    expect(r.state.seq).toBe(3n)
  })

  it('depth_seq 不大于已见值的帧直接丢弃，即使 prev 对得上', () => {
    const a = applyDepthFrame(initialDepth(), snap(7n, [[100n, 5n]])).state
    const r = applyDepthFrame(a, delta(7n, [[999n, 9n]], [], 7n))
    expect(r.fetch).toBe(false)
    expect(r.state.seq).toBe(7n)
    expect(r.state.book.bids.has(999n)).toBe(false)
  })

  it('快照落地后重放缓冲：接得上的（含跳号）重放，接不上的再拉', () => {
    let s = applyDepthFrame(initialDepth(), snap(3n, [[100n, 5n]])).state
    s = applyDepthFrame(s, delta(20n, [[102n, 1n]], [], 11n)).state // 漏了帧：开始拉取，这条进缓冲
    expect(s.fetching).toBe(true)
    s = applyDepthFrame(s, delta(25n, [[103n, 1n]], [], 20n)).state
    const landed = applyFetchedSnapshot(s, snap(11n, [[100n, 7n]]))
    expect(landed.fetch).toBe(false)
    expect(landed.state.seq).toBe(25n) // 20（prev 11 对得上快照）→ 25（prev 20）
    const hole = applyFetchedSnapshot(s, snap(9n, [[100n, 7n]]))
    expect(hole.fetch).toBe(true) // 快照在 9，缓冲的 20 的 prev 是 11：中间还有洞
  })
})
