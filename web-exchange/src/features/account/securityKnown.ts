// 安全中心里「这次页面里亲眼见到的结果」（邮箱验证成功、验证器启用／停用、恢复码个数）。今天没有读口告诉页面这些，
// 所以只记见到过的，没见过的就是未知（undefined）；总览页与安全中心共用这一份，免得换个页面就忘。
// 只放内存，不写存储；按用户名隔离——换了用户（退出再登录别人）读到的一律是未知。
import { useSyncExternalStore } from 'react'

export interface SecurityKnown {
  emailVerified?: boolean
  totp?: boolean
  recovery?: number
}

let owner = ''
let known: SecurityKnown = {}
const listeners = new Set<() => void>()
const subscribe = (fn: () => void): (() => void) => {
  listeners.add(fn)
  return () => { listeners.delete(fn) }
}

/** 记下见到的结果；owner 是当前登录的用户名（不同于上次就先清空）。 */
export function recordSecurityKnown(user: string, patch: SecurityKnown): void {
  known = user === owner ? { ...known, ...patch } : { ...patch }
  owner = user
  for (const l of listeners) l()
}

/** 当前用户见到过的结果；别的用户留下的不给。 */
export function useSecurityKnown(user: string): SecurityKnown {
  const snap = useSyncExternalStore(subscribe, () => known, () => known)
  return user === owner ? snap : EMPTY
}
const EMPTY: SecurityKnown = {}

/** 退出或会话丢了：清空（只显示本次登录期间见到的）。切换交易账户不清。 */
export function clearSecurityKnown(): void {
  owner = ''
  known = {}
  for (const l of listeners) l()
}

/** 测试用。 */
export function resetSecurityKnownForTest(): void {
  owner = ''
  known = {}
}
