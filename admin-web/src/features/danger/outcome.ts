import type { GroupOutcome, GroupResult, IntentItem } from '../../api/generated/adminApi.ts'
import { ENUM_VALUES } from '../../api/generated/adminApi.ts'
import type { WriteOutcomeKind } from '../../api/errors.ts'

// 结果模型（docs/specs/admin-web.md §7.1／§7.6）：按「通道」保存每个意图的状态。
// 今天只有 fast（HTTP 快路）；slow（慢路）是预留，恒为 'na'（不适用）并在界面隐藏。
export type ChannelState = GroupOutcome | 'unknown'
export interface Channels {
  fast: ChannelState
  slow: 'na' | GroupOutcome
}

export interface OutcomeRow {
  group: string
  intentId: string
  outcome: ChannelState
  reason: string
  attempts: string
  channels: Channels
  // 只出现在待办／意图读口的行上；写响应的 results[] 没有这个字段。
  late: string
}

function known(o: string): ChannelState {
  return (ENUM_VALUES['GroupResult.outcome'] as readonly string[]).includes(o) ? (o as GroupOutcome) : 'unknown'
}

function row(group: string, intentId: string, outcome: string, reason: string | undefined, attempts: string, late: string): OutcomeRow {
  const fast = known(outcome)
  return { group, intentId, outcome: fast, reason: reason ?? '', attempts, channels: { fast, slow: 'na' }, late }
}

export function rowsFromResults(results: readonly GroupResult[]): OutcomeRow[] {
  return results.map((r) => row(r.group, r.intent_id, r.outcome, r.reason, r.attempts, ''))
}

export function rowsFromIntents(items: readonly IntentItem[]): OutcomeRow[] {
  return items.map((i) => row(i.group, i.intent_id, i.state, i.last_error, i.attempts, i.late))
}

// 综合结论：任一通道 applied＝已生效；今天只有 fast，等同 fast。
export function combineChannels(c: Channels): ChannelState {
  if (c.fast === 'applied' || c.slow === 'applied') return 'applied'
  if (c.slow === 'na') return c.fast
  if (c.fast === 'failed' && c.slow === 'pending') return 'pending'
  if (c.fast === 'failed' && c.slow === 'failed') return 'failed'
  return c.fast
}

export const slowUsed = (rows: readonly OutcomeRow[]): boolean => rows.some((r) => r.channels.slow !== 'na')

// 总结用语的键（danger.headline.<kind>）。只有 all_applied 才是「全部确认」。
export function headlineKey(kind: WriteOutcomeKind): string {
  return `danger.headline.${kind}`
}
