import { useApi, useMarketApi } from '../../api/index.ts'
import type { OpenInterestResponse } from '../../api/generated/adminApi.ts'
import { useSessionStore } from '../../stores/session.ts'
import { ERR_RATE_LIMITED, ERR_STATS_NOT_DEPLOYED } from '../../api/market.ts'
import { ApiError, ERR_AUTH_FAILED, ERR_FORBIDDEN } from '../../api/client.ts'
import type { RestTicker, SymbolRow } from '../../api/types.ts'
import { marketRefreshConfig, refreshConfig } from '../../app/env.ts'
import { retryAfterOf, useDataSource, type DataSource, type RefreshError } from '../../shared/refresh/dataSource.ts'

export const TICKER_KEY = 'market-ticker'
export const INSTRUMENTS_KEY = 'market-instruments'

// 总览成交额卡与市场统计页共用同一个 ticker 数据源（订阅计数共享，只发一个请求）。
// 公共行情不需要令牌，所以没有 onAuthFailed；它与 state 数据源互相独立。
export function useTickerSource(): DataSource<RestTicker[]> {
  const cfg = refreshConfig()
  const mc = marketRefreshConfig()
  return useDataSource<RestTicker[]>({
    key: TICKER_KEY,
    fetch: (signal) => useMarketApi().ticker(signal),
    defaultIntervalMs: mc.tickerMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.market-ticker',
    // 9001 是部署问题：低频固定间隔重试，不做指数退避；与 retry_after_ms 取较大者。
    failureDelay: (e) => (e instanceof ApiError && e.errCode === ERR_STATS_NOT_DEPLOYED ? Math.max(mc.notDeployedMs, retryAfterOf(e)) : null),
  })
}

export function useInstrumentsSource(): DataSource<SymbolRow[]> {
  const cfg = refreshConfig()
  const mc = marketRefreshConfig()
  return useDataSource<SymbolRow[]>({
    key: INSTRUMENTS_KEY,
    fetch: (signal) => useMarketApi().instruments(signal),
    defaultIntervalMs: mc.instrumentsMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.market-instruments',
  })
}

// gateway_unavailable：公共行情读口被中间设备转给了管理接口、得到 401／403（2013／2014）：
// 公共行情读口不要令牌，所以 2013／2014 在这里不是「后台报错」，而是路由或部署问题。
export type MarketProblem = 'not_deployed' | 'rate_limited' | 'gateway_unavailable' | 'other'

// 失败原因的具名分类（页面与成交额卡共用）。
export function marketProblem(e: RefreshError | null): MarketProblem | null {
  if (!e) return null
  if (e.kind === 'api' && e.code === ERR_STATS_NOT_DEPLOYED) return 'not_deployed'
  if (e.kind === 'api' && e.code === ERR_RATE_LIMITED) return 'rate_limited'
  if (e.kind === 'forbidden') return 'gateway_unavailable'
  if (e.kind === 'api' && (e.code === ERR_AUTH_FAILED || e.code === ERR_FORBIDDEN)) return 'gateway_unavailable'
  return 'other'
}

export const OPEN_INTEREST_KEY = 'market-open-interest'

// 持仓量汇总（管理接口 GET /stats/open-interest，state.read）：与行情 ticker 各自刷新，互不拖累；
// 具名状态（not_supported 等）是 200 应答，不进 lastError。
export function useOpenInterestSource(): DataSource<OpenInterestResponse> {
  const session = useSessionStore()
  const cfg = refreshConfig()
  return useDataSource<OpenInterestResponse>({
    key: OPEN_INTEREST_KEY,
    fetch: (signal) => useApi().getOpenInterest(signal),
    defaultIntervalMs: marketRefreshConfig().tickerMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.market-open-interest',
    onAuthFailed: (e) => {
      session.handleApiError(e)
    },
  })
}
