import { useApi } from '../../api/index.ts'
import type { RiskFundResponse } from '../../api/generated/adminApi.ts'
import { refreshConfig } from '../../app/env.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useDataSource, type DataSource } from '../../shared/refresh/dataSource.ts'

export const RISK_FUND_KEY = 'risk-fund'

// 保险基金权益读口（GET /api/pri/v1/admin/risk/fund，risk.read）：每组限 2 秒，所以单组读不到不影响其他组。
export function useRiskFundSource(): DataSource<RiskFundResponse> {
  const session = useSessionStore()
  const cfg = refreshConfig()
  return useDataSource<RiskFundResponse>({
    key: RISK_FUND_KEY,
    fetch: (signal) => useApi().riskFund(signal),
    defaultIntervalMs: cfg.defaultMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.risk-fund',
    onAuthFailed: (e) => {
      session.handleApiError(e)
    },
  })
}
