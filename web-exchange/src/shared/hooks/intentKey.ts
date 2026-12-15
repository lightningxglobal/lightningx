// 「意图」与幂等键的对应：同一个意图（账户＋做什么＋什么内容）在结果不确定时，下次提交必须用同一把键——
// 即使中间关过弹窗、重开过页面内的组件。键放在模块级（内存，不写任何存储），不放在会随弹窗卸载的组件状态里，
// 否则「9003 之后关窗再开、再填一样的内容」会发出新键，命令可能已生效的那一次就被重复执行（24 小时同键重放保护失效）。
// 用法：提交时 intentKey(意图) 取键；成功、或有了明确答复（被拒）就 settleIntent(意图)；结果不确定（isUncertain）就什么都不做。
// 内容变了意图就不同，自然是新键；回到原来的内容且上次没落定，仍是原来的键。
import { codeOf, envelopeOf, newIdempotencyKey } from '../errors/errors'

/** 服务端对同一个键保留 24 小时；留一小时余量，过期的键不再沿用（沿用只会得到「新请求」的待遇，没有保护价值）。 */
const KEEP_MS = 23 * 3_600_000

const keys = new Map<string, { key: string; at: number }>()

/** 意图的键：没有就新建。意图字符串由调用方拼（要含账户标识、操作与全部内容）。 */
export function intentKey(intent: string): string {
  const now = Date.now()
  const hit = keys.get(intent)
  if (hit !== undefined && now - hit.at < KEEP_MS) return hit.key
  const key = newIdempotencyKey()
  keys.set(intent, { key, at: now })
  return key
}

/** 这个意图落定了（成功，或有了明确答复）：下一次同样内容是新的一次，换新键。 */
export function settleIntent(intent: string): void {
  keys.delete(intent)
}

/** 结果不确定：命令可能已经生效，重试必须用同一个幂等键（没有信封＝网络层失败，同样不确定；9001 合同也要求同键退避重试）。 */
export function isUncertain(e: unknown): boolean {
  const c = codeOf(e)
  return envelopeOf(e) === null || c === 9003 || c === 9001
}

/** 测试用。 */
export function resetIntentKeysForTest(): void {
  keys.clear()
}
