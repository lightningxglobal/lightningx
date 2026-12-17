import type { StateResponse } from '../../api/types.ts'

// 一个合约在各风控组里是否被暂停：取自管理接口的状态读口（逐组 trading_halt），不是公共合约表——
// 公共表不含风控运行时暂停，被 riskd 暂停的合约在那里仍显示「交易中」。
//   halted  所有组都暂停了它（或整个平台暂停）
//   running 所有组都没有暂停它
//   mixed   只有部分组暂停了它
//   unknown 读不到：任一组读不到、暂停清单溢出而没点名它、或不知道它的合约号——不判断
export type HaltView = 'halted' | 'running' | 'mixed' | 'unknown'

export function haltView(state: StateResponse | null | undefined, instrument: string | undefined): HaltView {
  if (!state || state.groups.length === 0) return 'unknown'
  let halted = 0
  let running = 0
  for (const g of state.groups) {
    if (g.status !== 'ok') return 'unknown'
    const h = g.trading_halt
    if (!h) {
      running++
    } else if (h.platform || (instrument !== undefined && h.instruments.includes(instrument))) {
      halted++
    } else if (h.overflow || instrument === undefined) {
      return 'unknown'
    } else {
      running++
    }
  }
  if (halted === 0) return 'running'
  return running === 0 ? 'halted' : 'mixed'
}
