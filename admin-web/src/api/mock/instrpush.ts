import { ERR_FORBIDDEN, UnreachableError, type ApiError, type AdminApi } from '../client.ts'
import type { InstrumentActionRequest, InstrumentActionResponse, InstrumentAdjudicateRequest, InstrumentDeregisterRequest, InstrumentEndpoint, InstrumentEndpointResult, InstrumentEndpointsResponse, InstrumentRegression, MatcherInstrumentsResponse } from '../generated/adminApi.ts'
import { derivedId, err } from './writes.ts'

// 合约更新推送状态读口的 mock（对应后端 internal/adminapi/instrpush_http.go 的两个只读口；仅 mock 构建引用）。
// 默认场景把五种状态各放一个端点：riskd 已采用最新（current）、网关落后（behind，其中一个对最新 release 报了 skipped）、
// 行情服务已暂存（staged）、行情采集服务心跳过期（lost）、用户数据服务重启后还没有心跳（unknown，只有库里的上一次确认 last_known）。
// 人工动作（P3，instrument.endpoints）：有状态——注销、清除暂存、权威倒退标志都记在 mock 里，读口随之变化；同键重放返回原结果，同键异体 6002。
// 被拒与后端一致：404 unknown_endpoint／unknown_group；409/6006 的 reason 是 regression_active／deregistered／nothing_staged／not_in_regression／still_behind。
// 场景：?scenario=push-not-configured｜push-empty｜push-down｜push-in-force｜push-restart｜push-no-release｜push-acks-unknown｜push-regression｜push-regression-fixed
//   push-regression：端点报告的 release（14）高于目录最新（12），所有推送已停，「宣告已处理」被拒（still_behind）；push-regression-fixed：目录最新已补到 15，「宣告已处理」被接受。
//   push-not-configured：后端没配 -instrument-endpoints（200，status=not_configured）；push-empty：期望集合为空；
//   push-down：读口不可达；push-in-force：所有必需采用方都已采用最新；push-restart：adminapid 刚重启，全部 unknown；
//   push-no-release：目录还没有 release（不给 latest_release_id 与 required_adopters_in_force）；push-acks-unknown：确认记录读不到（status=unknown）。

export const PUSH_SCENARIOS = ['push-not-configured', 'push-empty', 'push-down', 'push-in-force', 'push-restart', 'push-no-release', 'push-acks-unknown', 'push-regression', 'push-regression-fixed'] as const
export type PushScenario = (typeof PUSH_SCENARIOS)[number]

export interface PushMockDeps {
  scenario: string
  who: () => { operator: string; permissions: ReadonlySet<string> }
}

type Methods = Pick<AdminApi, 'listInstrumentEndpoints' | 'listInstrumentEndpointAcks' | 'getMatcherInstruments' | 'resendInstrumentEndpoint' | 'resyncInstrumentEndpoint' | 'clearInstrumentEndpointStaged' | 'resubmitInstrumentGroup' | 'deregisterInstrumentEndpoint' | 'adjudicateAuthorityRegression'>

const LATEST = { id: '12', prefix: 'c0ffee120000' }
const OLD = { id: '11', prefix: 'beef11110000' }
const AS_OF = '2026-11-25T08:00:30Z'
const res = (r: { id: string; prefix: string }, outcome: 'adopted' | 'skipped', extra: Partial<InstrumentEndpointResult> = {}): InstrumentEndpointResult => ({
  release_id: r.id,
  hash_prefix: r.prefix,
  outcome,
  ...extra,
})

type Base = Omit<InstrumentEndpoint, 'deregistered'>

function endpoints(restart: boolean): Base[] {
  const base: Base[] = [
    {
      name: 'riskd/group-1',
      kind: 'riskd',
      role: 'authority',
      required: true,
      cluster_group: 'risk-1',
      state: 'current',
      adopted_release_id: LATEST.id,
      adopted_hash_prefix: LATEST.prefix,
      last_result: res(LATEST, 'adopted', { log_pos: '1048576' }),
      ack_pending: false,
      last_seen: '2026-11-25T08:00:28Z',
      log_pos: '1048576',
      start_mode: 'adminapid',
      members: ['10.0.1.11:9101', '10.0.1.12:9101', '10.0.1.13:9101'],
      members_alive: ['10.0.1.11:9101', '10.0.1.12:9101', '10.0.1.13:9101'],
    },
    {
      name: 'gatewayd/gw-1',
      kind: 'gatewayd',
      role: 'follower',
      required: true,
      state: 'behind',
      adopted_release_id: OLD.id,
      adopted_hash_prefix: OLD.prefix,
      last_result: res(OLD, 'adopted'),
      ack_pending: false,
      last_seen: '2026-11-25T08:00:27Z',
      start_mode: 'local-cache',
      members: ['10.0.2.21:9201'],
      members_alive: ['10.0.2.21:9201'],
    },
    {
      name: 'mdsd/mds-1',
      kind: 'mdsd',
      role: 'follower',
      required: false,
      state: 'staged',
      adopted_release_id: OLD.id,
      adopted_hash_prefix: OLD.prefix,
      staged_release_id: LATEST.id,
      staged_hash_prefix: LATEST.prefix,
      last_result: res(OLD, 'adopted'),
      ack_pending: true,
      last_seen: '2026-11-25T08:00:29Z',
      start_mode: 'adminapid',
      members: ['10.0.3.31:9301', '10.0.3.32:9301'],
      members_alive: ['10.0.3.31:9301'],
    },
    {
      name: 'pubgatewayd/pgw-1',
      kind: 'pubgatewayd',
      role: 'follower',
      required: false,
      state: 'behind',
      adopted_release_id: OLD.id,
      adopted_hash_prefix: OLD.prefix,
      last_result: res(LATEST, 'skipped', { reason: 'creation_not_supported' }),
      ack_pending: false,
      last_seen: '2026-11-25T08:00:26Z',
      start_mode: 'adminapid',
      members: ['10.0.4.41:9401'],
      members_alive: ['10.0.4.41:9401'],
    },
    {
      name: 'riskfeedd/rf-1',
      kind: 'riskfeedd',
      role: 'follower',
      required: false,
      state: 'lost',
      adopted_release_id: OLD.id,
      adopted_hash_prefix: OLD.prefix,
      last_result: res(OLD, 'adopted'),
      ack_pending: false,
      last_seen: '2026-11-25T07:52:03Z',
      members: ['10.0.5.51:9501'],
      members_alive: [],
    },
    {
      name: 'userdatad/ud-1',
      kind: 'userdatad',
      role: 'follower',
      required: false,
      state: 'unknown',
      last_known: res(OLD, 'adopted', { at: '2026-11-25T06:10:00Z' }),
      ack_pending: false,
      members: [],
      members_alive: [],
    },
  ]
  if (!restart) return base
  // adminapid 刚重启：本进程没收到过心跳，已采用／已暂存／最近心跳都为空，只剩库里的上一次确认
  return base.map((e): Base => {
    const known = e.last_result ?? e.last_known
    return {
      name: e.name,
      kind: e.kind,
      role: e.role,
      required: e.required,
      ...(e.cluster_group ? { cluster_group: e.cluster_group } : {}),
      state: 'unknown',
      ...(known ? { last_known: { ...known, at: '2026-11-25T07:59:00Z' } } : {}),
      ack_pending: false,
      members: e.members,
      members_alive: [],
    }
  })
}

const REGRESSION: InstrumentRegression = {
  active: true,
  kind: 'higher_release',
  endpoint: 'riskd/group-1',
  reported_release_id: '14',
  reported_hash_prefix: 'dead14140000',
  catalog_head_release_id: LATEST.id,
  catalog_head_hash_prefix: LATEST.prefix,
  since: '2026-11-25T08:00:10Z',
}

interface Stored {
  digest: string
  resp: InstrumentActionResponse | null
  error: ApiError | null
}

export function createPushMock(deps: PushMockDeps): Methods {
  const need = (p = 'state.read'): void => {
    if (!deps.who().permissions.has(p)) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
  }
  const deregistered = new Set<string>()
  const stagedCleared = new Set<string>()
  let regression: InstrumentRegression | null = deps.scenario === 'push-regression' || deps.scenario === 'push-regression-fixed' ? { ...REGRESSION } : null
  // 目录最新 release：push-regression-fixed 里运维已用 instrumentctl 补发到 15（不低于任何端点报告的 14）。
  const head = (): bigint => (deps.scenario === 'push-regression-fixed' ? 15n : BigInt(LATEST.id))
  const seen = new Map<string, Stored>()
  const refused = (reason: string): ApiError => err(409, 6006, `the action was refused, nothing was changed: ${reason}`, { data: [{ name: 'reason', value: reason }] })
  const notFound = (word: string): ApiError => err(404, 1017, 'no such endpoint', { data: [{ name: 'reason', value: word }] })
  const view = (): InstrumentEndpoint[] => {
    let items = endpoints(deps.scenario === 'push-restart')
    if (deps.scenario === 'push-in-force') {
      items = items.map((e) =>
        e.required && e.state !== 'current'
          ? { ...e, state: 'current', adopted_release_id: LATEST.id, adopted_hash_prefix: LATEST.prefix, last_result: res(LATEST, 'adopted'), last_seen: '2026-11-25T08:00:29Z' }
          : e,
      )
    }
    return items.map((e): InstrumentEndpoint => {
      let o: InstrumentEndpoint = { ...e, deregistered: deregistered.has(e.name) }
      if (stagedCleared.has(e.name) && o.staged_release_id) {
        const { staged_release_id: _a, staged_hash_prefix: _b, ...rest } = o
        void _a
        void _b
        o = { ...rest, state: 'behind' }
      }
      return o
    })
  }

  // 同键同体重放返回原结果（replayed:true）；同键异体 6002；被拒的也按键存下，重放得同一个拒绝。
  async function act(op: string, target: string, body: { ref: string }, o: { idempotencyKey: string }, run: () => Omit<InstrumentActionResponse, 'replayed' | 'derived_request_id' | 'ref' | 'result' | 'event_recorded'>): Promise<InstrumentActionResponse> {
    need('instrument.endpoints')
    if (deps.scenario === 'write-down') throw new UnreachableError()
    const digest = JSON.stringify([op, target, body])
    const derived = derivedId(`${deps.who().operator}|${op}|${target}|${o.idempotencyKey}`)
    const prior = seen.get(derived)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'this Idempotency-Key was used with a different request', { retry: 'RETRY_AFTER_OWN_ACTION' })
      if (prior.error) throw prior.error
      return { ...(prior.resp as InstrumentActionResponse), replayed: true }
    }
    try {
      const r = run()
      const resp: InstrumentActionResponse = { replayed: false, derived_request_id: derived, ref: body.ref, result: 'applied', event_recorded: true, ...r }
      seen.set(derived, { digest, resp, error: null })
      return resp
    } catch (e) {
      seen.set(derived, { digest, resp: null, error: e as ApiError })
      throw e
    }
  }
  const known = (name: string): Base => {
    const e = endpoints(false).find((x) => x.name === name)
    if (!e) throw notFound('unknown_endpoint')
    return e
  }
  const pushable = (name: string): void => {
    if (deregistered.has(name)) throw refused('deregistered')
    if (regression) throw refused('regression_active')
  }
  const inForce = (): boolean => view().filter((e) => e.required && !e.deregistered).every((e) => e.state === 'current')

  return {
    async listInstrumentEndpoints(): Promise<InstrumentEndpointsResponse> {
      need()
      switch (deps.scenario) {
        case 'push-down':
          throw new UnreachableError()
        case 'push-not-configured':
          return { status: 'not_configured' }
        case 'push-empty':
          return { status: 'ok', as_of: AS_OF, latest_release_id: LATEST.id, latest_hash_prefix: LATEST.prefix, required_adopters_in_force: true, items: [], regression: regression ?? { active: false } }
        case 'push-no-release':
          return { status: 'ok', as_of: AS_OF, items: view(), regression: { active: false } }
      }
      return { status: 'ok', as_of: AS_OF, latest_release_id: LATEST.id, latest_hash_prefix: LATEST.prefix, required_adopters_in_force: inForce(), items: view(), regression: regression ?? { active: false } }
    },
    async listInstrumentEndpointAcks(name, limit = 50) {
      need()
      if (deps.scenario === 'push-down') throw new UnreachableError()
      if (deps.scenario === 'push-not-configured') return { status: 'not_configured' }
      if (!endpoints(false).some((e) => e.name === name)) throw err(404, 1017, 'no such endpoint')
      if (deps.scenario === 'push-acks-unknown') return { status: 'unknown', endpoint: name }
      const ep = endpoints(false).find((e) => e.name === name)
      const rows: InstrumentEndpointResult[] = []
      if (ep?.last_result) rows.push({ ...ep.last_result, at: ep.last_seen ?? AS_OF })
      if (ep?.adopted_release_id === OLD.id) rows.push(res({ id: '10', prefix: 'dead10100000' }, 'adopted', { at: '2026-11-24T09:30:00Z' }))
      return { status: 'ok', endpoint: name, items: rows.slice(0, limit) }
    },
    async getMatcherInstruments(instance, id) {
      need()
      if (deps.scenario === 'push-down') throw new UnreachableError()
      if (instance !== '1') throw err(404, 1017, 'unknown_matcher_instance')
      const digest = 'ab'.repeat(32)
      const r: MatcherInstrumentsResponse = {
        instance,
        instrument_id: id,
        send: { queued: '1', sent: '1', send_failed: '0', dropped: '0', answered: '1', answer_timeouts: '0', unrouted: '0', recent_answers: [{ instrument_id: id, word: 'added', seq: '1048', at_ms: '1795600000000' }] },
        members_reachable: true,
        members: [
          { member: '0', result: 'added', seq: '1048', known_digest: digest },
          { member: '1', result: 'added', seq: '1048', known_digest: digest },
        ],
        digests_agree: true,
      }
      return r
    },
    async resendInstrumentEndpoint(name: string, b: InstrumentActionRequest, o) {
      need('instrument.endpoints')
      known(name)
      return act('resend', name, b, o, () => {
        pushable(name)
        return { action: 'resend', endpoint: name, message: 'the current release is being pushed to the endpoint now; its adoption is known only from its next heartbeat' }
      })
    },
    async resyncInstrumentEndpoint(name: string, b: InstrumentActionRequest, o) {
      need('instrument.endpoints')
      const e = known(name)
      return act('resync', name, b, o, () => {
        pushable(name)
        const had = !!e.staged_release_id && !stagedCleared.has(name)
        if (had) stagedCleared.add(name)
        return { action: 'resync', endpoint: name, staged_cleared: had, ...(had ? { staged_release_id: e.staged_release_id } : {}), message: 'the endpoint is being pushed to now with an empty prev_release_id (a full re-baseline); its adoption is known only from its next heartbeat' }
      })
    },
    async clearInstrumentEndpointStaged(name: string, b: InstrumentActionRequest, o) {
      need('instrument.endpoints')
      const e = known(name)
      return act('clear_staged', name, b, o, () => {
        if (!e.staged_release_id || stagedCleared.has(name)) throw refused('nothing_staged')
        stagedCleared.add(name)
        return { action: 'clear_staged', endpoint: name, staged_cleared: true, staged_release_id: e.staged_release_id, message: 'adminapid forgot the staged release; the subsystem was not touched, and a different staged package it reports later is shown again' }
      })
    },
    async resubmitInstrumentGroup(group: string, b: InstrumentActionRequest, o) {
      need('instrument.endpoints')
      const names = endpoints(false).filter((e) => e.cluster_group === group).map((e) => e.name)
      if (names.length === 0) throw notFound('unknown_group')
      return act('resubmit', group, b, o, () => {
        if (regression) throw refused('regression_active')
        const skipped = names.filter((n) => deregistered.has(n))
        const todo = names.filter((n) => !deregistered.has(n))
        if (todo.length === 0) throw refused('deregistered')
        return { action: 'resubmit', endpoint: todo[0] ?? '', endpoints: todo, ...(skipped.length > 0 ? { skipped_deregistered: skipped } : {}), message: 'the current release is being pushed to every endpoint of the group now (adminapid pushes the full package; the receiver derives its own increments)' }
      })
    },
    async deregisterInstrumentEndpoint(name: string, b: InstrumentDeregisterRequest, o) {
      need('instrument.endpoints')
      const e = known(name)
      if (b.confirm !== name) throw err(422, 1001, 'confirm is missing or wrong: type the endpoint name')
      return act('deregister', name, b, o, () => {
        const already = deregistered.has(name)
        deregistered.add(name)
        const base = 'the endpoint is outside the expected set until adminapid restarts: it is no longer pushed to, no longer waited for and no longer counted among the required adopters'
        return {
          action: 'deregister',
          endpoint: name,
          was_required: e.required,
          already_deregistered: already,
          required_adopters_in_force: inForce(),
          message: `${base}${e.required ? '; it WAS a required adopter, so required_adopters_in_force is now decided without it' : ''}; to make it permanent remove it from the endpoints file`,
        }
      })
    },
    async adjudicateAuthorityRegression(b: InstrumentAdjudicateRequest, o) {
      need('instrument.endpoints')
      if (b.confirm !== 'ADJUDICATE-REGRESSION' || (b.action !== 'handled' && b.action !== 'false_alarm')) throw err(422, 1001, 'confirm is missing or wrong, or action is not handled or false_alarm')
      return act('adjudicate', 'authority-regression', b, o, () => {
        if (!regression) throw refused('not_in_regression')
        if (b.action === 'handled' && head() < BigInt(regression.reported_release_id ?? '0')) {
          throw err(409, 6006, 'the action was refused, nothing was changed: still_behind', { data: [{ name: 'reason', value: 'still_behind' }, { name: 'endpoints', value: regression.endpoint ?? '' }] })
        }
        const cleared = regression
        regression = null
        return {
          action: 'adjudicate',
          adjudication: b.action,
          regression: cleared,
          message: b.action === 'handled' ? 'pushing resumes: the catalog head is at or above every release the endpoints reported' : 'pushing resumes: the report was called a false alarm and the same report does not raise the flag again until adminapid restarts',
        }
      })
    },
  }
}
