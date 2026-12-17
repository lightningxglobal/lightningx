import { ERR_FORBIDDEN, type AdminApi } from '../client.ts'
import type { SubsystemControlResponse, SubsystemHealth, SubsystemItem } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 子系统暂停／继续的有状态 mock（对应后端 internal/adminapi/subsystems.go 的行为；仅 mock 构建引用）。
// 四个假子系统：交易网关与公共网关支持；行情服务回 501（后端译成 not_supported，不是错误）；
// 账户服务第一次指令「超时」（9001 subsystem_unknown，其实已执行），用同一个键重试即收口。
// 撮合集群（matcherd，两个成员：一个正常、一个降级）与前置风控集群（riskd，单成员，不带 members）只能作为只读项配置（readonly:true）：
// 只有健康，没有暂停／继续（后端回 422「需走定序路径，暂不支持」）。
// 每个子系统都带 health：交易网关正常、公共网关降级（原因＋摘要）、行情服务「暂不支持健康读口」、账户服务探测超时。

type Behaviour = 'ok' | 'not_supported' | 'hang_once'
interface Sub {
  id: string
  name: string
  behaviour: Behaviour
  state: 'running' | 'paused'
  known: boolean
  readonly?: boolean
  health: (checkedAt: string) => SubsystemHealth
}

const SINCE = '2026-11-23T01:00:00Z'

export interface SubsystemMockDeps {
  who: () => { operator: string; permissions: ReadonlySet<string> }
  now?: () => Date
}

type Methods = Pick<AdminApi, 'listSubsystems' | 'pauseSubsystem' | 'resumeSubsystem'>

export function createSubsystemMock(deps: SubsystemMockDeps): Methods {
  const now = deps.now ?? (() => new Date())
  const subs: Sub[] = [
    { id: 'accountd', name: '账户服务', behaviour: 'hang_once', state: 'running', known: false, health: (c) => ({ status: 'unknown', reasons: [], probe_error: 'timeout', checked_at: c }) },
    { id: 'gatewayd', name: '交易网关', behaviour: 'ok', state: 'running', known: true, health: (c) => ({ status: 'ok', since: SINCE, reasons: [], details: { instance: 'gw-1', sessions: '1842' }, checked_at: c }) },
    {
      id: 'matcherd',
      name: '撮合集群',
      behaviour: 'ok',
      state: 'running',
      known: false,
      readonly: true,
      health: (c) => ({
        status: 'degraded',
        reasons: [],
        checked_at: c,
        members: [
          { site: 'East', source: '127.0.0.1:7101', status: 'ok', since: SINCE, reasons: [], details: { role: 'leader' }, checked_at: c },
          { site: 'West', source: '127.0.0.1:7102', status: 'degraded', since: SINCE, reasons: ['跟随者落后 1200 条'], details: { role: 'follower', lag_entries: '1200' }, checked_at: c },
        ],
      }),
    },
    { id: 'mdsd', name: '行情服务', behaviour: 'not_supported', state: 'running', known: false, health: (c) => ({ status: 'unknown', reasons: [], probe_error: 'not_supported', checked_at: c }) },
    {
      id: 'pubgatewayd',
      name: '公共网关',
      behaviour: 'ok',
      state: 'running',
      known: true,
      health: (c) => ({ status: 'degraded', since: SINCE, reasons: ['redis 中继落后 3 秒', '行情订阅重连中'], details: { instance: 'pub-1', relay_lag_ms: '3200' }, details_truncated: true, checked_at: c }),
    },
    {
      id: 'riskd',
      name: '前置风控集群',
      behaviour: 'ok',
      state: 'running',
      known: false,
      readonly: true,
      health: (c) => ({ status: 'ok', since: SINCE, reasons: [], details: { role: 'leader' }, checked_at: c }), // 单成员：后端不带 members
    },
  ]
  const last = new Map<string, NonNullable<SubsystemItem['last']>>()
  // 同操作员＋路径＋幂等键：同体＝原结果（replayed）；异体＝6002。只有最终结果才入表，状态未知的不入。
  const done = new Map<string, { digest: string; out: SubsystemControlResponse }>()
  const hung = new Set<string>()

  function need(perm: string): string {
    const w = deps.who()
    if (!w.permissions.has(perm)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
    return w.operator
  }

  async function control(action: 'pause' | 'resume', id: string, body: { ref: string; reason: string }, key: string): Promise<SubsystemControlResponse> {
    const operator = need(`subsystem.${action}`)
    const sub = subs.find((s) => s.id === id)
    if (!sub) throw err(404, 1017, 'no such subsystem')
    if (sub.readonly) throw err(422, 1001, 'this subsystem is configured read-only (health only): it has no pause or resume')
    const dk = `${operator}|${action}|${id}|${key}`
    const digest = JSON.stringify(body)
    const prior = done.get(dk)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
      return { ...prior.out, replayed: true }
    }
    const at = now().toISOString()
    const want = action === 'pause' ? 'paused' : 'running'
    const base = { id, action, ref: body.ref, derived_request_id: derivedId(dk), replayed: false } as const
    if (sub.behaviour === 'not_supported') {
      last.set(id, { action, result: 'not_supported', at, operator })
      const out: SubsystemControlResponse = { ...base, result: 'not_supported', state: 'not_supported', message: '该子系统暂不支持暂停／继续' }
      done.set(dk, { digest, out })
      return out
    }
    if (sub.behaviour === 'hang_once' && !hung.has(dk)) {
      // 指令其实已执行，但应答没回来：状态未知，同键重试收口
      hung.add(dk)
      sub.state = want
      last.set(id, { action, result: 'unknown', at, operator })
      throw err(503, 9001, 'the subsystem state is unknown after this command; repeat with the same Idempotency-Key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'subsystem_unknown' })
    }
    sub.state = want
    sub.known = true
    last.set(id, { action, result: 'ok', at, operator })
    const out: SubsystemControlResponse = { ...base, result: 'ok', state: want }
    done.set(dk, { digest, out })
    return out
  }

  return {
    async listSubsystems() {
      need('state.read')
      const items: SubsystemItem[] = subs.map((s) => {
        const l = last.get(s.id)
        const state: SubsystemItem['state'] = s.readonly ? 'readonly' : s.known ? s.state : 'unknown'
        return { id: s.id, name: s.name, configured: true, state, ...(s.readonly ? { readonly: true } : {}), health: s.health(now().toISOString()), ...(l ? { last: { ...l } } : {}) }
      })
      return { subsystems: items }
    },
    pauseSubsystem: (id, b, o) => control('pause', id, b, o.idempotencyKey),
    resumeSubsystem: (id, b, o) => control('resume', id, b, o.idempotencyKey),
  }
}
