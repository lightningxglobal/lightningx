import { useApi } from '../../api/index.ts'
import type { InstrumentEndpointsResponse } from '../../api/generated/adminApi.ts'
import { refreshConfig } from '../../app/env.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useDataSource, type DataSource } from '../../shared/refresh/dataSource.ts'

// 合约更新推送状态（GET /api/pri/v1/admin/instrument-endpoints，state.read）：按普通读数据源刷新；没有任何写动作走它（P1c 只读）。
export function useInstrumentEndpointsSource(): DataSource<InstrumentEndpointsResponse> {
  const session = useSessionStore()
  const cfg = refreshConfig()
  return useDataSource<InstrumentEndpointsResponse>({
    key: 'instrument-endpoints',
    fetch: (signal) => useApi().listInstrumentEndpoints(signal),
    defaultIntervalMs: cfg.defaultMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.instrument-endpoints',
    onAuthFailed: (e) => {
      session.handleApiError(e)
    },
  })
}
