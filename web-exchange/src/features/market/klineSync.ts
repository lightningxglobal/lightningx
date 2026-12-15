// K 线推送的接链（websocket-public.md 的 kline 客户端规则 1），照深度（app/streams/depthSync.ts）的样子：
//  - 快照帧＝替换一切；快照落地后，本地「已见的最后一帧」是快照带的 last_kline_*（不是帧自己的 kline_seq——晚订阅者的水位可能大于最后发布帧的，不能在水位上接链）；
//  - 每个更新帧带完整前驱键（prev_kline_seq、prev_kline_open_time_ns、prev_kline_closed），必须等于本地已见的最后一帧的键，不等就是漏了帧（或发送方重启）：
//    丢弃本地状态、重新订阅；三个分量缺一个或是 null 是格式错误，同样处理；
//  - 键按（kline_seq, candle.open_time_ns, closed）字典序比较，同一个 kline_seq 上的更新帧与收盘帧都合法；不比已见的最后一帧新的帧是重复／过期的，直接丢弃；
//  - 还没有快照时到达的更新帧（重新订阅后旧订阅里还在路上的帧）直接丢弃，等快照。
// 零值的前驱键（"0"、0、false）是发送方明示的首帧断点；它不是特例——本地已见的最后一帧也是零值（刚订阅、还没有帧）时才相等，否则按漏帧处理，宁可重订也不带着洞走。
import type { KlineFrame, KlineKey } from '../../api/market'

export interface KlineSync {
  /** 已收到过快照（之后的更新帧才有意义）。 */
  known: boolean
  /** 本地已见的最后一帧的键；null = 快照没带（滚动升级期间的旧实例），第一条更新帧的键当作起点。 */
  last: KlineKey | null
}

export const initialKlineSync = (): KlineSync => ({ known: false, last: null })

export type KlineAction = 'apply' | 'ignore' | 'resubscribe'
export interface KlineStep {
  state: KlineSync
  action: KlineAction
}

/** 键的字典序比较：序号、开盘时间、closed（false < true）。 */
export function cmpKey(a: KlineKey, b: KlineKey): number {
  if (a.seq !== b.seq) return a.seq < b.seq ? -1 : 1
  if (a.openTimeNs !== b.openTimeNs) return a.openTimeNs < b.openTimeNs ? -1 : 1
  return a.closed === b.closed ? 0 : a.closed ? 1 : -1
}

export function applyKlineFrame(state: KlineSync, f: Extract<KlineFrame, { stale: false }>): KlineStep {
  if (f.snapshot) return { state: { known: true, last: f.last }, action: 'apply' }
  if (!state.known) return { state, action: 'ignore' }
  // 更新帧：必须有蜡烛、自己的序号和完整前驱键，缺一就是格式错误
  if (f.key === null || f.prev === null || f.candle === null) return { state: initialKlineSync(), action: 'resubscribe' }
  if (state.last !== null && cmpKey(f.key, state.last) <= 0) return { state, action: 'ignore' } // 重复或过期
  if (state.last !== null && cmpKey(f.prev, state.last) !== 0) return { state: initialKlineSync(), action: 'resubscribe' } // 漏了帧
  return { state: { known: true, last: f.key }, action: 'apply' }
}
