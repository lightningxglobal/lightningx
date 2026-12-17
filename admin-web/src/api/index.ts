import type { AdminApi } from './client.ts'
import type { MarketApi } from './market.ts'

// 当前使用的 api 实现：应用启动时由 buildApp 设定（http 或 mock），stores 经 useApi 取用。
let current: AdminApi | null = null

export function setApi(api: AdminApi): void {
  current = api
}

export function useApi(): AdminApi {
  if (!current) throw new Error('api not initialised: call setApi first')
  return current
}

// 公共行情接口与管理接口分开：它不需要令牌，也不走 /api/pri/v1/admin。
let currentMarket: MarketApi | null = null

export function setMarketApi(api: MarketApi): void {
  currentMarket = api
}

export function useMarketApi(): MarketApi {
  if (!currentMarket) throw new Error('market api not initialised: call setMarketApi first')
  return currentMarket
}
