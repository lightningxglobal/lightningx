import type { InstrumentEndpoint, InstrumentEndpointResult } from '../../api/generated/adminApi.ts'
import type { PillStatus } from '../../shared/ui/index.ts'

// 合约更新推送状态（只读）的页面侧整理（纯函数）。状态是后端按心跳算出的事实：Web 不据此下「已全部生效」的结论。

export type PushState = InstrumentEndpoint['state']
// 每个状态固定的图标＋文字（StatusPill），不只靠颜色；认不出的新状态按中性显示、文字写「未知状态」。
export const PUSH_STATES: readonly PushState[] = ['current', 'behind', 'staged', 'lost', 'unknown']
const PILL: Record<PushState, PillStatus> = { current: 'healthy', behind: 'stale', staged: 'neutral', lost: 'unhealthy', unknown: 'parse_error' }
export const isPushState = (s: string): s is PushState => (PUSH_STATES as readonly string[]).includes(s)
export const pushPill = (s: string): PillStatus => (isPushState(s) ? PILL[s] : 'neutral')

// release 与哈希前缀：「12（c0ffee120000）」；没有就返回 null（页面写「—」，不写 0）。
export function releaseText(id: string | undefined, prefix: string | undefined): string | null {
  if (!id) return null
  return prefix ? `${id}（${prefix}）` : id
}

export interface ResultView {
  release: string | null
  outcome: 'adopted' | 'skipped' | 'other'
  reason: string
  at: string
}

export function resultView(r: InstrumentEndpointResult | undefined): ResultView | null {
  if (!r) return null
  const outcome = r.outcome === 'adopted' || r.outcome === 'skipped' ? r.outcome : 'other'
  return { release: releaseText(r.release_id, r.hash_prefix), outcome, reason: r.reason ?? '', at: r.at ?? '' }
}

// 排序：权威端点在前，再按名字，让同一次读出的顺序稳定（后端已按名给，这里只保证权威优先）。
export function sortEndpoints(items: readonly InstrumentEndpoint[]): InstrumentEndpoint[] {
  return [...items].sort((a, b) => (a.role === b.role ? a.name.localeCompare(b.name) : a.role === 'authority' ? -1 : 1))
}

// 后端给的原因词（来自接收方的心跳）只当文本显示；去掉控制字符，避免把终端控制序列带进页面。
export const safeText = (s: string): string => Array.from(s, (c) => (c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127 ? '·' : c)).join('')

// 人工动作（P3）被拒的原因词：封闭集合，与后端 internal/adminapi/instrpush_actions.go 的 Refusal* 及 admin-openapi.json 的说明一致；认不出的词原样带出（refusal.other）。
export const PUSH_REFUSALS = [
  'unknown_endpoint',
  'unknown_group',
  'invalid_request',
  'regression_active',
  'deregistered',
  'nothing_staged',
  'no_release',
  'push_not_running',
  'not_in_regression',
  'still_behind',
] as const
export type PushRefusal = (typeof PUSH_REFUSALS)[number]
export const isPushRefusal = (w: string): w is PushRefusal => (PUSH_REFUSALS as readonly string[]).includes(w)

// 一行上有哪些人工动作可点：已注销的端点没有动作；清除暂存只在报着暂存包时给；重提组只在有集群组时给。
// 权威倒退未裁决时，重发／重新同步／重提组一律停用（后端也会拒绝 regression_active）。
export interface RowActions {
  resend: boolean
  resync: boolean
  clearStaged: boolean
  resubmit: boolean
  deregister: boolean
}
export function rowActions(e: InstrumentEndpoint, halted: boolean): RowActions & { pushDisabled: boolean } {
  if (e.deregistered) return { resend: false, resync: false, clearStaged: false, resubmit: false, deregister: false, pushDisabled: false }
  return { resend: true, resync: true, clearStaged: !!e.staged_release_id, resubmit: !!e.cluster_group, deregister: true, pushDisabled: halted }
}
