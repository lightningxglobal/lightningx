import type { AdminApi } from '../../api/client.ts'
import { ApiError } from '../../api/client.ts'
import { classifyWriteOutcome, mapError, type AdminErrorInfo, type WriteOutcome } from '../../api/errors.ts'
import { writeTimeoutMs } from '../../app/env.ts'
import { sendRequest, type BuiltRequest, type SentResponse } from './actions.ts'
import { rowsFromResults, type OutcomeRow } from './outcome.ts'

// 发一次写请求并把结果归成统一的形状。新请求与「用原键原体重放」共用。不自动重发、不乐观更新。

export type ActionResult =
  | { ok: true; response: SentResponse; outcome: WriteOutcome; rows: OutcomeRow[]; auditDegraded: boolean; replayed: boolean; at: number }
  | { ok: false; info: AdminErrorInfo; error: unknown; rows: OutcomeRow[]; auditDegraded: boolean; at: number }

// 客户端超时（毫秒）见 env.ts 的 writeTimeoutMs：超时按结果未知处理，不自动重发。
export async function execute(api: AdminApi, req: BuiltRequest, key: string, isReplay: boolean, now: () => number = Date.now, timeoutMs: number = writeTimeoutMs(), proof?: string): Promise<ActionResult> {
  const ctrl = new AbortController()
  const timer = setTimeout(() => ctrl.abort(), timeoutMs)
  try {
    const response = await sendRequest(api, req, key, ctrl.signal, proof)
    return {
      ok: true,
      response,
      outcome: classifyWriteOutcome(response),
      rows: rowsFromResults(response.results),
      auditDegraded: response.audit_degraded,
      replayed: response.replayed,
      at: now(),
    }
  } catch (error) {
    const info = mapError(error, { operationId: req.operationId, isReplay })
    // 9001 带 reason=audit_degraded（含批准路由、重放）都算审计降级。
    const auditDegraded = error instanceof ApiError && error.errCode === 9001 && info.reason === 'audit_degraded'
    return { ok: false, info, error, rows: info.groupResults ? rowsFromResults(info.groupResults) : [], auditDegraded, at: now() }
  } finally {
    clearTimeout(timer)
  }
}

// 这条请求是否仍需要核对（要留在未决请求里）。
// 结果未知、待生效、部分生效都要留；全部 applied、或确定的终态（全部 failed／superseded／cancelled）、
// 或确定没发出，才清除。
export function stillOpen(r: ActionResult): boolean {
  if (r.ok) {
    // 还有 pending（或认不得的结果）就继续核对；其余都已是终态。
    return r.outcome.counts.pending > 0 || r.outcome.counts.unknown > 0
  }
  // 带逐组结果的失败（9006／9001）：只要还有 pending 的组就继续核对；全部是终态（如全部 failed）就结束。
  if (r.rows.length > 0) return r.rows.some((x) => x.outcome === 'pending' || x.outcome === 'unknown')
  return r.info.effect === 'unknown' || r.info.effect === 'pending' || r.info.effect === 'partial'
}
