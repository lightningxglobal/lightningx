// 账户包的写调用统一走这里：在请求内核之上加一个超时（30 秒），到点中止、按网络错误处理，界面的锁随之解除。
// 结果未知的写操作（超时后服务端可能已经处理）由调用方按幂等键重试或让用户确认。
import { request as rawRequest } from './client'

export const WRITE_TIMEOUT_MS = 30_000

type Options = NonNullable<Parameters<typeof rawRequest>[2]>

export function request(method: string, path: string, opts: Options = {}): Promise<unknown> {
  return rawRequest(method, path, { timeoutMs: WRITE_TIMEOUT_MS, ...opts })
}
