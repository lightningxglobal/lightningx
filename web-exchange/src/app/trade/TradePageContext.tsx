// 交易页上下文（规划 7.1）：行情包与交易包的格子经它传递「当前合约」与「点价带入下单区」，两包不直接互相引用。
import { createContext, useCallback, useContext, useMemo, useState, type ReactNode } from 'react'
import type { Side, SymbolInfo } from '../../api/types'
import { formatFixed } from '../../shared/format/fixed'

/** 手机布局的分区（6.6）。 */
export type MobileTab = 'chart' | 'book' | 'order' | 'positions'

export interface TradePageApi {
  /** 当前合约（来自地址 /trade/:symbol）。 */
  sym: SymbolInfo
  /** 全部合约（行情条的合约切换用）。 */
  symbols: readonly SymbolInfo[]
  /**
   * 盘口点中的价格（已按本合约精度格式化）；没点过是空串。seq 每点一次加一：
   * 连点同一个价位也算一次新的带入。
   */
  picked: { price: string; seq: number }
  /** 行情包的盘口调：把价格带入下单区；手机上顺带切到下单分区。 */
  pickPrice: (price: bigint) => void
  /** 手机底部「买入」「卖出」按钮要的方向；seq 同上。null = 没按过。 */
  sideIntent: { side: Side; seq: number } | null
  requestSide: (side: Side) => void
  mobileTab: MobileTab
  setMobileTab: (tab: MobileTab) => void
}

const TradePageContext = createContext<TradePageApi | null>(null)

export function useTradePage(): TradePageApi {
  const v = useContext(TradePageContext)
  if (v === null) throw new Error('useTradePage must be used inside the trade page')
  return v
}

/** 换合约时由 TradePage 用 key 重建：点中的价格与方向不带到别的合约。 */
export function TradePageProvider({ sym, symbols, children }: { sym: SymbolInfo; symbols: readonly SymbolInfo[]; children: ReactNode }) {
  const [picked, setPicked] = useState({ price: '', seq: 0 })
  const [sideIntent, setSideIntent] = useState<{ side: Side; seq: number } | null>(null)
  const [mobileTab, setMobileTab] = useState<MobileTab>('chart')
  const pickPrice = useCallback((price: bigint) => {
    setPicked((p) => ({ price: formatFixed(price, sym.priceScale), seq: p.seq + 1 }))
    setMobileTab((tab) => (tab === 'book' ? 'order' : tab))
  }, [sym.priceScale])
  const requestSide = useCallback((side: Side) => {
    setSideIntent((p) => ({ side, seq: (p?.seq ?? 0) + 1 }))
    setMobileTab('order')
  }, [])
  const value = useMemo<TradePageApi>(
    () => ({ sym, symbols, picked, pickPrice, sideIntent, requestSide, mobileTab, setMobileTab }),
    [sym, symbols, picked, pickPrice, sideIntent, requestSide, mobileTab],
  )
  return <TradePageContext.Provider value={value}>{children}</TradePageContext.Provider>
}
