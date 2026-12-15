// 数据源暂时不可用（9001，RETRY_BACKOFF）时的退避：按应答里的 retry_after_ms 取档，再随重试次数拉长。
import { ApiError } from '../../api/client'

/** 9001（数据源暂时不可用）之类要退避的错误；返回应答里的 retry_after_ms，不是就返回 null。 */
export const backoffAsk = (e: unknown): bigint | null => (e instanceof ApiError && e.envelope?.errCode === 9001 ? e.envelope.retryAfterMs : null)

/** 退避时长（毫秒）：按应答给的 retry_after_ms 取档，再随重试次数拉长，封顶 5 秒；不把毫秒数当 number 算。 */
const BACKOFF_STEPS = [200, 1000, 2000, 5000] as const
export function backoffMs(ask: bigint, attempt: number): number {
  const byAsk = ask <= 200n ? 0 : ask <= 1000n ? 1 : ask <= 2000n ? 2 : 3
  return BACKOFF_STEPS[Math.max(byAsk, Math.min(attempt, 3))] as number
}
