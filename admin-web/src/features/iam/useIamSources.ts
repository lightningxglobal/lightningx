import { useIamApi, type AdminsResponse, type IamCatalog, type RolesResponse } from '../../api/iam.ts'
import { refreshConfig } from '../../app/env.ts'
import { useDataSource, type DataSource } from '../../shared/refresh/dataSource.ts'
import { useSessionStore } from '../../stores/session.ts'

// 管理员、角色、目录三个只读数据源（刷新框架）。写后由页面手动 refresh()，写请求不进刷新框架。
function base(key: string) {
  const cfg = refreshConfig()
  const session = useSessionStore()
  return {
    key,
    defaultIntervalMs: cfg.defaultMs * 3,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: `admin-web.refresh.${key}`,
    onAuthFailed: (e: unknown) => {
      session.handleApiError(e)
    },
  }
}

export function useAdminsSource(): DataSource<AdminsResponse> {
  return useDataSource<AdminsResponse>({ ...base('iam.admins'), fetch: (s) => useIamApi().admins(s) })
}
export function useRolesSource(): DataSource<RolesResponse> {
  return useDataSource<RolesResponse>({ ...base('iam.roles'), fetch: (s) => useIamApi().roles(s) })
}
export function useCatalogSource(): DataSource<IamCatalog> {
  return useDataSource<IamCatalog>({ ...base('iam.catalog'), fetch: (s) => useIamApi().catalog(s) })
}
