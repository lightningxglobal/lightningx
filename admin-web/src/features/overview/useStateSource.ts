import { useApi } from '../../api/index.ts'
import type { StateResponse } from '../../api/types.ts'
import { refreshConfig } from '../../app/env.ts'
import { useSessionStore } from '../../stores/session.ts'
import { useDataSource, type DataSource } from '../../shared/refresh/dataSource.ts'

export const STATE_KEY = 'state'

// 总览页与全局状态条共用同一个 state 数据源（订阅计数共享，只发一个请求）。
export function useStateSource(): DataSource<StateResponse> {
  const session = useSessionStore()
  const cfg = refreshConfig()
  return useDataSource<StateResponse>({
    key: STATE_KEY,
    fetch: (signal) => useApi().state(signal),
    defaultIntervalMs: cfg.defaultMs,
    minIntervalMs: cfg.minMs,
    backoffMaxMs: cfg.backoffMaxMs,
    storageKey: 'admin-web.refresh.state',
    onAuthFailed: (e) => {
      session.handleApiError(e)
    },
  })
}

// 汇总：由同一份 state 数据推出，不推断任何后端没给的东西。
export interface StateSummary {
  total: number
  ready: number
  unreachable: number
  platformHalt: boolean
  anyHalt: boolean // 任一组带 trading_halt（含只停个别合约）
  haltUnknown: number // 读不到或未就绪的组数：这些组可能漏报停止，不能据此说「未停止」
  late: number
  auditDegraded: boolean
}

export function summarize(s: StateResponse): StateSummary {
  return {
    total: s.groups.length,
    ready: s.groups.filter((g) => g.status === 'ok' && g.ready === true).length,
    unreachable: s.groups.filter((g) => g.status === 'unreachable').length,
    platformHalt: s.groups.some((g) => g.trading_halt?.platform === true),
    anyHalt: s.groups.some((g) => g.trading_halt !== undefined),
    haltUnknown: s.groups.filter((g) => !(g.status === 'ok' && g.ready === true)).length,
    late: s.pending.filter((p) => p.late !== undefined && p.late !== '').length,
    auditDegraded: s.audit_degraded,
  }
}
