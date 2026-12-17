import { ROLES, ROLE_NAMES, type RoleName } from '../generated/perms.ts'
import { featureTiers } from './featureTiers.ts'
import { ANALYTICS_SCENARIOS, type AnalyticsScenario } from './analytics.ts'
import { POSITION_SCENARIOS, type PositionScenario } from './positions.ts'
import { TIER_SCENARIOS, type TierScenario } from './tiers.ts'
import { CATALOG_SCENARIOS, type CatalogScenario } from './catalog.ts'
import { PUSH_SCENARIOS, type PushScenario } from './instrpush.ts'
import { READ_SCENARIOS, type ReadScenario } from './reads.ts'
import { WRITE_SCENARIOS, type WriteScenario } from './writes.ts'
import type { GroupState, PendingIntent, StateResponse, Whoami } from '../types.ts'

// 令牌约定（只用于 mock）：mock:<角色>[,<角色>…] 登录成功；mock:2013 认证失败；mock:down 后台不可达；
// mock:bad 回非信封体。其余令牌一律按认证失败。
export function whoamiFor(roleList: string[]): Whoami {
  const perms = new Set<string>()
  for (const r of roleList) for (const p of ROLES[r as RoleName] ?? []) perms.add(p)
  // 功能项档位来自生成物（含 iam 与 super-admin，与后端一致）。
  const features = featureTiers(roleList)
  return {
    operator: `mock-${roleList.join('+')}`,
    roles: roleList,
    permissions: [...perms].sort(),
    features,
    source_restricted: false,
    source: 'file',
  }
}

export function isRole(r: string): boolean {
  return (ROLE_NAMES as readonly string[]).includes(r)
}

// state fixture 场景（mock 构建用 URL 参数 ?scenario=<name> 选择，读一次）。
export const stateNormal: StateResponse = {
  audit_degraded: false,
  groups: [
    { group: '1', status: 'ok', ready: true, state: 'open', service_open: true, applied_seq: '8812001', journal_end: '8812001' },
    { group: '2', status: 'ok', ready: true, state: 'open', service_open: true, applied_seq: '8811990', journal_end: '8811990' },
  ],
  pending: [],
}

const pendingIntent: PendingIntent = {
  intent_id: '9000000000000000101',
  group: '2',
  kind: 'trading_halt',
  resource: 'trading:platform',
  operator: 'mock-emergency-stopper',
  ref: 'INC-42',
  state: 'pending',
  attempts: '3',
  last_error: 'timeout',
  next_attempt_at: '2026-11-22T06:03:30.000Z',
  created_at: '2026-11-22T06:00:00.000Z',
}

const lateIntent: PendingIntent = {
  intent_id: '9000000000000000099',
  group: '1',
  kind: 'service_close',
  resource: 'service',
  operator: 'mock-emergency-stopper',
  ref: 'INC-41',
  state: 'applied',
  attempts: '5',
  created_at: '2026-11-22T05:40:00.000Z',
  late: 'late_applied',
}

export const stateWithPending: StateResponse = { ...stateNormal, pending: [pendingIntent] }
export const stateWithLate: StateResponse = { ...stateNormal, pending: [lateIntent, pendingIntent] }
export const stateAuditDegraded: StateResponse = { ...stateNormal, audit_degraded: true }
export const stateGroupUnreachable: StateResponse = {
  ...stateNormal,
  groups: [stateNormal.groups[0] as GroupState, { group: '2', status: 'unreachable' }],
}
export const statePlatformHalt: StateResponse = {
  audit_degraded: false,
  groups: [
    {
      group: '1',
      status: 'ok',
      ready: true,
      state: 'halted',
      reason: 'operator_halt',
      service_open: true,
      applied_seq: '8812001',
      journal_end: '8812001',
      trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '7', by: 'mock-emergency-stopper', ref: 'INC-40', scope: 'all' },
    },
    {
      group: '2',
      status: 'ok',
      ready: true,
      state: 'halted',
      reason: 'operator_halt',
      service_open: true,
      trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '7', scope: 'all' },
      liquidation_paused: { pools: '2', instruments: ['1', '2'] },
    },
  ],
  pending: [],
}

// 后端按调用者过滤（无 audit.read 且无 pending.cancel）：非本人的开启人／停止人／引用号是哨兵 <other>，待办只含本人行。
export const OTHER_SENTINEL = '<other>'
export const stateOther: StateResponse = {
  audit_degraded: false,
  groups: [
    {
      group: '1',
      status: 'ok',
      ready: true,
      state: 'halted',
      reason: 'operator_halt',
      opened_by: OTHER_SENTINEL,
      service_open: true,
      applied_seq: '8812001',
      journal_end: '8812001',
      trading_halt: { platform: true, count: '0', instruments: [], overflow: false, gen: '7', by: OTHER_SENTINEL, ref: OTHER_SENTINEL, scope: 'all' },
    },
    { group: '2', status: 'ok', ready: true, state: 'open', service_open: true, applied_seq: '8811990', journal_end: '8811990' },
  ],
  pending: [{ ...pendingIntent, operator: 'mock-emergency-stopper' }],
}
// 持 pending.cancel 的调用者：能看到他人待办行（operator 是他人名）。
export const stateVisible: StateResponse = {
  ...stateNormal,
  pending: [{ ...pendingIntent, intent_id: '9000000000000000102', operator: 'mock-other-admin', ref: 'INC-43' }, pendingIntent],
}

// 全部异常：迟到、审计降级、有组读不到（未就绪）、平台停止同时出现（顶栏状态条最坏情形）。
export const stateAllBad: StateResponse = {
  audit_degraded: true,
  groups: [(statePlatformHalt.groups[0] as GroupState), { group: '2', status: 'unreachable' }],
  pending: [lateIntent, pendingIntent],
}

export type Scenario = AnalyticsScenario | WriteScenario | PositionScenario | TierScenario | CatalogScenario | PushScenario | ReadScenario | 'all' | 'normal' | 'pending' | 'late' | 'audit_degraded' | 'unreachable' | 'halt' | 'down' | '2013' | 'slow' | 'empty' | 'flaky' | 'state-other' | 'state-visible'
export const SCENARIOS: readonly Scenario[] = ['all', 'normal', 'pending', 'late', 'audit_degraded', 'unreachable', 'halt', 'down', '2013', 'slow', 'empty', 'flaky', 'state-other', 'state-visible', ...WRITE_SCENARIOS, ...POSITION_SCENARIOS, ...TIER_SCENARIOS, ...CATALOG_SCENARIOS, ...PUSH_SCENARIOS, ...READ_SCENARIOS, ...ANALYTICS_SCENARIOS]

export function isScenario(v: string | null | undefined): v is Scenario {
  return (SCENARIOS as readonly string[]).includes(v ?? '')
}

// down / 2013 / slow 是行为而非数据，由 mock api 实现处理；其余是固定数据。
export const SCENARIO_DATA: Partial<Record<Scenario, StateResponse>> = {
  all: stateAllBad,
  normal: stateNormal,
  pending: stateWithPending,
  late: stateWithLate,
  audit_degraded: stateAuditDegraded,
  unreachable: stateGroupUnreachable,
  halt: statePlatformHalt,
  'state-other': stateOther,
  'state-visible': stateVisible,
  slow: stateNormal,
  flaky: stateNormal, // 第 1 次成功，第 2 次起不可达（mock api 里计数）
  empty: { audit_degraded: false, groups: [], pending: [] },
}
