// 24 小时行情表的数据来源（首页等多处要读，行情包的钩子经这里只读复用；功能包之间不许互相引用，所以放在 app/）。
// 与行情页 features/market/pages.tsx 的选择一致：开发服务器里带 ?mock-market=1 用模拟行情，其余走真数据（首屏 REST 一次、之后听 ticker 推送，不轮询）。
import type { SymbolInfo } from '../../api/types'
import { MOCK_MARKET, useMockTickers } from '../../features/market/marketMock'
import { initialStats, type MarketStats } from '../../features/market/useMarketStats'
import { useRealMarketTable } from '../../features/market/useMarketTable'

export { initialStats }
export type { MarketStats }

const SIMULATED = import.meta.env.DEV && MOCK_MARKET

/** 给定合约的 24 小时行情（只订 ticker：这些页面不显示标记价与资金费率）；没有行情的合约是 off／stale，由调用方显示「—」。 */
export const useTickerTable: (symbols: readonly SymbolInfo[]) => Map<string, MarketStats> = SIMULATED
  ? (symbols) => useMockTickers(symbols, true)
  : (symbols) => useRealMarketTable(symbols, true, false)
