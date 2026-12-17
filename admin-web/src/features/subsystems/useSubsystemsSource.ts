import { useApi } from '../../api/index.ts'
import type { SubsystemsResponse } from '../../api/generated/adminApi.ts'
import { refreshConfig } from '../../app/env.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useDataSource, type DataSource } from '../../shared/refresh/dataSource.ts'

// 子系统列表（GET /api/pri/v1/admin/subsystems，state.read）：各子系统的进程控制状态与最近一次指令。
// 后端对各子系统并发探测、各自限时，所以这里按普通读数据源刷新；写指令绝不走它。
export function useSubsystemsSource(): DataSource<SubsystemsResponse> {
  const session = useSessionStore()
  const cfg = refreshConfig()
  return useDataSource<SubsystemsResponse>({
    key: 'subsystems',
    fetch: (signal) => useApi().listSubsystems(signal),
    defaultIntervalMs: cfg.defaultMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.subsystems',
    onAuthFailed: (e) => {
      session.handleApiError(e)
    },
  })
}
