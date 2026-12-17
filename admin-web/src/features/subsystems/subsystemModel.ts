import type { SubsystemItem, SubsystemRegistration, SubsystemRegistrationMember } from '../../api/generated/adminApi.ts'
import type { GroupState } from '../../api/types.ts'
import type { PillStatus } from '../../shared/ui/index.ts'
import { cleanText } from './health.ts'

export type Health = 'ready' | 'notReady' | 'unreachable' | 'unknown' | 'notWired' | 'replicated'
export const FILTERS = ['all', 'ready', 'notReady', 'unreachable', 'notWired'] as const
export type Filter = (typeof FILTERS)[number]

export type SectionKey = 'risk' | 'market' | 'other'

export interface Subsystem {
  id: string
  section: SectionKey
  health: Health
  group?: GroupState // 风控组才有
  note?: string // i18n 键（不含命名空间）；具名降级原因
  name?: string // 后端给的名称（表外子系统没有 i18n 名称）
  ctl?: SubsystemItem // 进程控制状态（GET /api/pri/v1/admin/subsystems 里配置了的子系统）
}

export function groupHealth(g: GroupState): Health {
  if (g.status === 'unreachable') return 'unreachable'
  return g.ready === true ? 'ready' : 'notReady'
}

export function matches(s: Subsystem, f: Filter): boolean {
  // 需走定序路径的（撮合集群）按「未接入」类过滤：它今天没有任何可用的控制入口。
  return f === 'all' || s.health === f || (f === 'notWired' && s.health === 'replicated')
}

// Services with fixed cards, including deployments that omit their entries.
export const FIXED_SERVICE_IDS = ['matcher', 'gateway', 'publicGateway', 'account', 'relay'] as const

// Fixed cards map to service IDs in the adminapid subsystem configuration.
export const CTL_ID: Record<string, string> = { matcher: 'matcherd', market: 'mdsd', gateway: 'gatewayd', publicGateway: 'pubgatewayd', account: 'accountd', relay: 'redisrelayd' }
export const REPLICATED_IDS: readonly string[] = ['matcher'] // 表里没配 matcherd（只读项）时才走这条

// 进程控制状态 → 卡片健康度（过滤用）。只读项（readonly）没有控制状态，按探测到的健康取：正常＝就绪、降级＝未就绪、不可用＝不可达。
export function ctlHealth(state: SubsystemItem['state'], health?: SubsystemItem['health']): Health {
  switch (state) {
    case 'readonly':
      return health?.status === 'ok' ? 'ready' : health?.status === 'degraded' ? 'notReady' : health?.status === 'down' ? 'unreachable' : 'unknown'
    case 'running':
      return 'ready'
    case 'paused':
      return 'notReady'
    case 'unsupported_replicated':
      return 'replicated'
    default:
      return 'unknown'
  }
}

export const isReadonly = (c: SubsystemItem) => c.readonly === true || c.state === 'readonly'

export function ctlPill(state: SubsystemItem['state']): 'healthy' | 'unhealthy' | 'neutral' | 'not_wired' {
  return state === 'running' ? 'healthy' : state === 'paused' ? 'unhealthy' : state === 'unsupported_replicated' ? 'not_wired' : 'neutral'
}

// ---- Registration (GET /api/pri/v1/admin/subsystems → registration; only rows whose members register themselves have it) ----
// The state only says whether the member re-registered within the lease; the health verdict still comes from probing.
export type RegState = SubsystemRegistration['state']
export const REG_STATES: readonly RegState[] = ['registered', 'awaiting', 'lost', 'unregistered']
export const REG_PILL: Record<RegState, PillStatus> = { registered: 'healthy', awaiting: 'neutral', lost: 'unreachable', unregistered: 'not_wired' }

export interface RegMember {
  member: string
  state: SubsystemRegistrationMember['state']
  base: string // the registered health base, as reported by the member
  source: string // host:port of base: the key health.members[].source uses
  last: string
}
export interface RegistrationView {
  state: RegState
  members: RegMember[]
}

// host:port of a base URL; a value that does not parse is returned without its scheme.
export function sourceOf(base: string): string {
  try {
    return new URL(base).host
  } catch {
    return base.replace(/^[a-z]+:\/\//i, '')
  }
}

// Static rows (addresses written in the table, e.g. the matcher members) have no registration: null.
// Member names and addresses are self-reported text, so they go through cleanText like every other subsystem text.
export function registrationView(it: SubsystemItem): RegistrationView | null {
  const r = it.registration
  if (!r) return null
  const state: RegState = REG_STATES.includes(r.state) ? r.state : 'unregistered'
  const members = (Array.isArray(r.members) ? r.members : []).map((m) => ({
    member: cleanText(m.member),
    state: m.state,
    base: cleanText(m.health_base),
    source: cleanText(sourceOf(m.health_base)),
    last: m.last_registered_at,
  }))
  return { state, members }
}

// Health members are matched to registration members by address (source), never by position.
export function regBySource(v: RegistrationView | null): Record<string, RegMember> {
  const out: Record<string, RegMember> = {}
  for (const m of v?.members ?? []) out[m.source] = m
  return out
}
