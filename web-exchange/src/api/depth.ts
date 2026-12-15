// 盘口快照：只用于断档重同步（初始盘口靠订阅后服务端推的快照）。盘口同步归基座的公共行情流。
import { MARKET } from '../apiPaths'
import { request } from './client'
import { wsFrameFromWire } from './fromWire'
import type { WsFrame } from './types'

/** 与 WS 的 depth 帧同一个信封，所以快照和增量走同一个解码路径。 */
export async function getDepth(symbol: string): Promise<Extract<WsFrame, { kind: 'depth' }>> {
  const frame = wsFrameFromWire(await request('GET', `${MARKET}/depth?symbol=${encodeURIComponent(symbol)}`))
  if (frame.kind !== 'depth') throw new Error(`${MARKET}/depth 返回了意外的帧：${frame.kind}`)
  return frame
}
