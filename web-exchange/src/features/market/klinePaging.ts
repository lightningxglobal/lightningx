// 向左翻 K 线历史（规划 5.1、market-data.md 的 getKlines）：用 end_time 向前取一页。
// 窗口是 [end − limit×周期, end)，**可能少于 limit 根甚至为空**（数据有缺口），所以空页不等于到头：
// 空了就把终点移到这个窗口的下沿再试，连续空 MAX_EMPTY 页才判定到头。终点是「已载入最早一根的开盘时间」，不依赖应答头（等价）。
// 已载入的根数有上限 MAX_LOADED：到了就不再往前取（不丢弃最新的——那里有实时更新）。
import type { Candle } from './candles'

/** 每页根数（接口上限 1000，默认 500）。 */
export const PAGE_LIMIT = 500
/** 已载入的蜡烛到这个数就不再向左翻（内存上限）。 */
export const MAX_LOADED = 5000
/** 连续这么多页都是空的，就当作没有更早的数据了。 */
export const MAX_EMPTY = 3

export interface OlderPage {
  candles: Candle[]
  /** 没有更早的数据了：别再请求。 */
  done: boolean
}

/**
 * 取比 earliestSec（已载入最早一根的开盘时间，秒）更早的一页。
 * fetchPage(endMs, limit)：按 end_time 取的已收盘蜡烛，升序，可能为空。
 */
export async function loadOlderPage(fetchPage: (endMs: bigint, limit: number) => Promise<Candle[]>, earliestSec: bigint, intervalSec: bigint): Promise<OlderPage> {
  let end = earliestSec
  for (let empty = 0; empty < MAX_EMPTY; empty++) {
    if (end < intervalSec) return { candles: [], done: true } // end_time 向下取整到 0：没有更早的了
    const page = await fetchPage(end * 1000n, PAGE_LIMIT)
    if (page.length > 0) return { candles: page, done: false }
    end -= intervalSec * BigInt(PAGE_LIMIT) // 窗口下沿
  }
  return { candles: [], done: true }
}
