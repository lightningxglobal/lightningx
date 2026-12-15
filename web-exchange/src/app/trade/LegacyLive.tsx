// 交易页的盘口、最新价、最优买卖价（useLive 的结果）经这个上下文交给行情包的格子。
import { createContext, useContext } from 'react'
import type { Live } from '../streams/useLive'

export const LegacyLiveContext = createContext<Live | null>(null)

export function useLegacyLive(): Live {
  const v = useContext(LegacyLiveContext)
  if (v === null) throw new Error('useLegacyLive must be used inside the trade page')
  return v
}
