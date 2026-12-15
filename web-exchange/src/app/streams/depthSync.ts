// 深度同步：快照整个替换，增量必须接得上：depth_seq 单调、可以跳号，所以连续性看增量帧的 prev_depth_seq
// 是否等于本地已见的最后一个 depth_seq（depth_seq 不大于已见值的帧直接丢弃）。接不上就重拉快照，而不是带着洞往下走。
//
// 重拉是异步的，期间活的增量仍在到达。**这些增量不能扔**：快照落在 seq=S 时，
// S+1…S+k 在拉取期间已经来过，扔了的话下一条活增量 S+k+1 又不连续 → 又重拉 → 循环
// （繁忙盘口会一直转，界面只剩几档）。所以这里：
//   1. 发起拉取（syncing）后，到达的增量按序进缓冲；
//   2. 快照落地后，丢掉缓冲里 depth_seq <= S 的，其余按序重放（每条的 prev_depth_seq 必须等于重放到此刻的已见值）；
//   3. 重放发现缓冲本身有洞才再拉；
//   4. 同一时刻只允许一个拉取在飞（fetching）；
//   5. 缓冲有上限，超了就丢弃重来，不无限涨。
import { applyBookDelta, emptyBook, type Book } from '../../api/book'
import type { BookDelta } from '../../api/types'

export const MAX_BUFFER = 512

export interface DepthFrame {
  frameType: 'snapshot' | 'delta'
  depthSeq: bigint
  /** 增量帧：上一帧的 depth_seq；快照帧没有。 */
  prevDepthSeq: bigint | null
  delta: BookDelta
}

export interface DepthState {
  book: Book
  /** null 表示还没有任何快照作底。 */
  seq: bigint | null
  /** 正在对齐（拉快照中，或缓冲有洞等下一个快照）：期间到达的增量进 buffer。 */
  syncing: boolean
  /** 有一个快照拉取在飞。调用方据此保证不并发。 */
  fetching: boolean
  buffer: DepthFrame[]
  /** 缓冲溢出过：丢了增量，快照落地后不能信缓冲，必须再拉。 */
  overflowed: boolean
}

export const initialDepth = (): DepthState => ({
  book: emptyBook(),
  seq: null,
  syncing: false,
  fetching: false,
  buffer: [],
  overflowed: false,
})

export interface Step {
  state: DepthState
  /** 为 true 时调用方必须发起一次快照拉取（状态里已记为 fetching，不会重复要求）。 */
  fetch: boolean
}

function startFetch(state: DepthState): Step {
  if (state.fetching) return { state: { ...state, syncing: true }, fetch: false }
  return { state: { ...state, syncing: true, fetching: true }, fetch: true }
}

/** WS 来的帧（快照或增量）。 */
export function applyDepthFrame(state: DepthState, frame: DepthFrame): Step {
  if (frame.frameType === 'snapshot') return land(state, frame)

  if (state.syncing) {
    if (state.buffer.length >= MAX_BUFFER) {
      return { state: { ...state, buffer: [], overflowed: true }, fetch: false }
    }
    return { state: { ...state, buffer: [...state.buffer, frame] }, fetch: false }
  }
  if (state.seq === null) return startFetch({ ...state, buffer: [frame] })
  if (frame.depthSeq <= state.seq) return { state, fetch: false }
  if (frame.prevDepthSeq === state.seq) {
    return { state: { ...state, book: applyBookDelta(state.book, frame.delta), seq: frame.depthSeq }, fetch: false }
  }
  // 断档：这条增量先存下（它会是重放的一部分），再去拉快照
  return startFetch({ ...state, buffer: [frame] })
}

/** 主动要一次快照（如收到后端提示重同步）；已经有一个在飞就不重复。 */
export function requestDepthFetch(state: DepthState): Step {
  return startFetch(state)
}

/** REST 快照落地。 */
export function applyFetchedSnapshot(state: DepthState, frame: DepthFrame): Step {
  return land({ ...state, fetching: false }, frame)
}

/** 拉取失败：放弃本轮对齐，等下一条增量再触发。 */
export function fetchFailed(state: DepthState): DepthState {
  return { ...state, fetching: false, syncing: false, buffer: [], overflowed: false }
}

function land(state: DepthState, snap: DepthFrame): Step {
  // 比手里更旧的快照（晚到的响应）不能用。若还在对齐中，缺口仍在，再拉一次。
  if (state.seq !== null && snap.depthSeq < state.seq) {
    return state.syncing ? startFetch(state) : { state, fetch: false }
  }
  let book = applyBookDelta(emptyBook(), snap.delta)
  let seq = snap.depthSeq
  let hole = state.overflowed
  if (!hole) {
    const pending = [...state.buffer].sort((a, b) => (a.depthSeq < b.depthSeq ? -1 : a.depthSeq > b.depthSeq ? 1 : 0))
    for (const f of pending) {
      if (f.depthSeq <= seq) continue
      if (f.prevDepthSeq !== seq) {
        hole = true
        break
      }
      book = applyBookDelta(book, f.delta)
      seq = f.depthSeq
    }
  }
  const next: DepthState = { ...state, book, seq, buffer: [], overflowed: false, syncing: hole }
  return hole ? startFetch(next) : { state: next, fetch: false }
}
