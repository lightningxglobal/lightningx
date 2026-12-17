import { ApiError, UnreachableError, ERR_AUTH_FAILED, ERR_FORBIDDEN, type AdminApi } from '../client.ts'
import {
  ENUM_VALUES,
  OPERATIONS,
  type GroupResult,
  type IntentItem,
  type IntentState,
  type ListIntentsQuery,
  type OperationId,
  type ReconcileResponse,
  type RiskFundResponse,
  type SystemAccountResult,
  type WriteResponse,
} from '../generated/adminApi.ts'

// 写操作、意图读口、保险基金、对账的 mock。仅 mock 构建引用（见 eslint 的 no-restricted-imports）。
// 场景由 ?scenario=<名字> 选择，读一次；没有选写场景时，写操作全部成功，并带真实的幂等语义
// （同键同体＝replayed:true；同键异体＝6002）。

export const WRITE_SCENARIOS = [
  'write-partial', // 9006：一组 applied、一组 pending
  'write-unreachable-all', // 9001＋逐组数组（全组不可达，待生效）
  'write-failed', // 9006：全部 failed
  'write-mixed', // 9006：一组 applied、一组 failed（无 pending，终局的部分生效）
  'write-late', // 9006：部分 pending；意图读口里带 late_applied
  'write-6002', // 同键异体
  'write-6003', // 双击：上一次仍在处理
  'write-3014', // 写限流，带 retry_after_ms
  'write-6006', // 同码多因，按路由给出对应原因
  'write-freeze-6006', // 冻结路由 6006 stale_version（身份可能已冻结）；其余路由成功
  'write-approve-audit-degraded', // 开通路由 9001 audit_degraded（账户可能已开通）；其余路由成功
  'write-2014', // 无权限
  'write-2013', // 认证失败
  'write-audit-degraded', // 9001 audit_degraded（trading.halt 例外：照常放行，响应带 audit_degraded:true）
  'write-unavailable', // 9001 unavailable（无逐组数组）
  'write-internal', // 9001 internal（无逐组数组）
  'write-freeze-partial', // 冻结：身份已冻结、账户未打标志，9001 无逐组数组
  'write-freeze-failed', // 冻结：9001 freeze_failed（无逐组数组，身份可能已冻结）
  'write-freeze-empty', // 冻结：该用户没有账户，成功但没有逐组结果
  'write-unfreeze-failed', // 解冻：9001 unfreeze_failed（身份状态未知）
  'write-down', // 后端不可达（结果未知）
  'write-timeout', // 超时（结果未知；调用方取消或 5 秒后按不可达）
] as const
export type WriteScenario = (typeof WRITE_SCENARIOS)[number]
export function isWriteScenario(v: string): v is WriteScenario {
  return (WRITE_SCENARIOS as readonly string[]).includes(v)
}

export const WRITE_TIMEOUT_MS = 5000

export function err(status: number, code: number, msg: string, o: { retry?: string; retryAfterMs?: string; reason?: string; data?: unknown[] } = {}): ApiError {
  return new ApiError({
    status,
    errCode: code,
    errMsg: msg,
    retry: o.retry ?? 'RETRY_NEVER',
    retryAfterMs: o.retryAfterMs ?? '0',
    requestId: 'mock-req-1',
    ...(o.reason !== undefined ? { reason: o.reason } : {}),
    ...(o.data !== undefined ? { data: o.data } : {}),
  })
}

// 确定性的假「派生请求号」。
export function hex(s: string, len: number): string {
  let h = 5381
  for (let i = 0; i < s.length; i++) h = ((h * 33) ^ s.charCodeAt(i)) >>> 0
  let out = ''
  for (let i = 0; out.length < len; i++) {
    h = (Math.imul(h, 1103515245) ^ (h >>> 13) ^ (i + 12345)) >>> 0
    out += h.toString(16).padStart(8, '0')
  }
  return out.slice(0, len)
}
export function derivedId(key: string): string {
  return `adm-${hex(key, 6)}`
}

function digitsToInt(s: string, dflt: number): number | null {
  if (s === '') return dflt
  if (!/^\d{1,6}$/.test(s)) return null
  let n = 0
  for (const ch of s) n = n * 10 + (ch.charCodeAt(0) - 48)
  return n
}

const GROUPS = ['1', '2']
function groupsOf(body: unknown): string[] {
  const g = (body as { group?: unknown } | null)?.group
  return typeof g === 'string' && g !== 'all' && g !== '' ? [g] : GROUPS
}
function bodyStr(body: unknown, k: string): string {
  const v = (body as Record<string, unknown> | null)?.[k]
  return typeof v === 'string' ? v : ''
}

const STATIC_INTENTS: IntentItem[] = [
  // 与 state 的 pending 固定数据（fixtures.ts）同一条：取消后 state 里消失、这里变成 cancelled。
  mk('9000000000000000101', 'adm-900101', '2', 'trading_halt', 'trading:platform', 'mock-emergency-stopper', 'trading.halt', 'pending', 'INC-42', 'halt retry', '', '2026-11-22T06:00:00.000Z'),
  mk('adm-5a1c20-g1', 'adm-5a1c20', '1', 'trading_halt', 'trading:platform', 'mock-emergency-stopper', 'trading.halt', 'applied', 'INC-40', 'venue incident', '', '2026-11-22T05:00:00.000Z'),
  mk('adm-5a1c20-g2', 'adm-5a1c20', '2', 'trading_halt', 'trading:platform', 'mock-emergency-stopper', 'trading.halt', 'applied', 'INC-40', 'venue incident', '', '2026-11-22T05:00:00.000Z'),
  mk('adm-7b2d31-g1', 'adm-7b2d31', '1', 'service_close', 'service', 'mock-emergency-stopper', 'service.close', 'applied', 'INC-41', 'maintenance', 'late_applied', '2026-11-22T05:40:00.000Z'),
  mk('adm-9c3e42-g2', 'adm-9c3e42', '2', 'trading_halt', 'trading:platform', 'mock-emergency-stopper', 'trading.halt', 'pending', 'INC-42', 'second halt', '', '2026-11-22T06:00:00.000Z'),
  mk('adm-ad4f53-g1', 'adm-ad4f53', '1', 'mark', 'mark:BTC-PERP', 'mock-mark-operator', 'mark.set', 'failed', 'MK-7', 'bad price', '', '2026-11-22T06:10:00.000Z'),
  mk('adm-be5064-g1', 'adm-be5064', '1', 'status', 'account:9001', 'mock-account-admin', 'account.status.set', 'superseded', 'ST-3', 'replaced', '', '2026-11-22T06:20:00.000Z'),
  mk('adm-cf6175-g2', 'adm-cf6175', '2', 'trading_halt', 'trading:BTC-PERP', 'mock-emergency-stopper', 'trading.halt', 'cancelled', 'INC-43', 'withdrawn', '', '2026-11-22T06:30:00.000Z'),
]

function mk(intent_id: string, derived_request_id: string, group: string, kind: string, resource: string, operator: string, permission: string, state: IntentState, ref: string, reason: string, late: string, created_at: string): IntentItem {
  const final = state === 'pending' ? '' : created_at
  return {
    intent_id,
    derived_request_id,
    group,
    kind,
    resource,
    operator,
    permission,
    state,
    attempts: state === 'pending' ? '3' : '1',
    last_error: state === 'pending' ? 'timeout' : '',
    uncertain: state === 'pending',
    created_at,
    final_at: final,
    late,
    ref,
    reason,
    source: '10.0.0.1',
  }
}

const RISK_FUND: RiskFundResponse = {
  groups: [
    {
      group: '1',
      status: 'ok',
      as_of_seq: '8812001',
      assets: [
        { asset: 'USDT', scale: 6, status: 'ok', equity: '12500000123456' },
        { asset: 'BTC', scale: 8, status: 'unknown' },
      ],
    },
    { group: '2', status: 'unreachable' },
    { group: '3', status: 'not_configured' },
  ],
}

function reconcileFor(user: string, frozenNow: ReadonlySet<string>): ReconcileResponse {
  const r = reconcileBase(user)
  return frozenNow.has(user) ? { ...r, frozen: true } : r
}

function reconcileBase(user: string): ReconcileResponse {
  switch (user) {
    case '4243':
      return { user, frozen: true, consistent: false, accounts: [{ account: '9001', group: '1', status: 'ok', flags: ['no-trade'], version: '5', pending: '0', differences: ['frozen_identity_account_not_stopped'] }] }
    case '4244':
      return { user, frozen: false, consistent: false, accounts: [{ account: '9002', group: '2', status: 'unreachable', pending: '0' }, { account: '9003', group: '3', status: 'not_configured', pending: '0' }] }
    case '4245':
      return { user, frozen: false, consistent: false, accounts: [{ account: '9004', group: '7', status: 'unknown_group', pending: '0' }] }
    default:
      return { user, frozen: false, consistent: true, accounts: [{ account: '9001', group: '1', status: 'ok', version: '5', pending: '0' }] }
  }
}

export interface WriteMockDeps {
  scenario: string
  // 取当前令牌的权限与操作员名；令牌无效时抛认证失败。
  who: () => { operator: string; permissions: ReadonlySet<string> }
  // 已被取消的意图号（与 mock 的 state 共用同一份：取消后 state.pending 不再含它，意图读口里变成 cancelled）。
  cancelled?: Set<string>
}

type WriteMethods = Omit<AdminApi, 'sessionStatus' | 'signIn' | 'signOut' | 'whoami' | 'state' | 'listSubsystems' | 'pauseSubsystem' | 'resumeSubsystem' | 'getPositions' | 'closePosition' | 'getAccountTier' | 'pinAccountTier' | 'unpinAccountTier' | 'riskMarkPrices' | 'riskLiquidations' | 'riskFundingResidual' | 'getCommissionBalances' | 'riskInsuranceLedger' | 'riskStuckReservations' | 'getAccount' | 'getAccountBalances' | 'listFundRequests' | 'listSystemAccounts' | 'retryLiquidation' | 'getOpenInterest' | 'getAnalyticsStatus' | 'getInstrumentCatalog' | 'getInstrumentAssets' | 'registerInstrumentAsset' | 'listInstrumentEndpoints' | 'listInstrumentEndpointAcks' | 'getMatcherInstruments' | 'addMatcherInstrument' | 'bootstrapInstruments' | 'registerInstrument' | 'listInstrument' | 'updateInstrument' | 'updateInstrumentRisk' | 'delistInstrument' | 'resendInstrumentEndpoint' | 'resyncInstrumentEndpoint' | 'clearInstrumentEndpointStaged' | 'resubmitInstrumentGroup' | 'deregisterInstrumentEndpoint' | 'adjudicateAuthorityRegression'>

export function createWriteMock(deps: WriteMockDeps): WriteMethods {
  const created: IntentItem[] = []
  const cancelled = deps.cancelled ?? new Set<string>()
  // 冻结过的用户（解冻后移除），让 reconcile 的身份状态随写操作变化。
  const frozenUsers = new Set<string>()
  const seen = new Map<string, { digest: string; resp?: WriteResponse; fail?: ApiError }>()
  const keys = new Map<string, string>()
  // 系统账户开通：按「操作员＋幂等键」永久去重（同键同体＝同一个账户、没有 replayed 字段；同键异体＝6002）。
  // 标签 conflict＝权威报冲突（409）；标签 unknown＝第一次状态未知（9001 provision_failed，账户其实已开），同键重试即收口。
  const sysOpened = new Map<string, { digest: string; result: SystemAccountResult }>()
  let sysNext = 7000

  function pend(sc: string): GroupResult[] {
    return sc === 'write-unreachable-all'
      ? [res('1', 'pending', 'not_connected'), res('2', 'pending', 'not_sent')]
      : sc === 'write-failed'
        ? [res('1', 'failed', 'risk_rejected_47'), res('2', 'failed', 'risk_rejected_47')]
        : sc === 'write-mixed'
          ? [res('1', 'applied'), res('2', 'failed', 'risk_rejected_47')]
          : [res('1', 'applied'), res('2', 'pending', 'timeout')]
  }
  function res(group: string, outcome: GroupResult['outcome'], reason?: string): GroupResult {
    return { group, intent_id: `adm-xxxxxx-g${group}`, outcome, ...(reason !== undefined ? { reason } : {}), attempts: outcome === 'applied' ? '1' : '3', elapsed_ms: '120' }
  }

  async function forced(op: OperationId, o: { signal?: AbortSignal }): Promise<void> {
    const sc = deps.scenario
    const info = OPERATIONS[op]
    const { permissions } = deps.who()
    if (sc === 'write-2013') throw err(401, ERR_AUTH_FAILED, 'operator authentication failed')
    if (sc === 'write-2014' || (info.permission !== null && !permissions.has(info.permission))) {
      throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
    }
    if (sc === 'write-down') throw new UnreachableError()
    if (sc === 'write-timeout') {
      await new Promise<void>((_resolve, reject) => {
        const t = setTimeout(() => reject(new UnreachableError()), WRITE_TIMEOUT_MS)
        o.signal?.addEventListener('abort', () => {
          clearTimeout(t)
          reject(new DOMException('aborted', 'AbortError'))
        })
      })
    }
    if (sc === 'write-3014') throw err(429, 3014, 'write rate limit exceeded', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '2000' })
    if (sc === 'write-6002') throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
    if (sc === 'write-6003') throw err(409, 6003, 'the previous request with this key is still being processed', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '500', data: [{ name: 'request_id', value: 'adm-9c3e42' }] })
    if (sc === 'write-6006') throw err(409, 6006, sixMsg(op))
    if (sc === 'write-freeze-6006' && op === 'freezeUser') throw err(409, 6006, sixMsg(op))
    if (sc === 'write-approve-audit-degraded' && op === 'openSystemAccount') {
      throw err(503, 9001, 'audit is degraded: the request was refused', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'audit_degraded' })
    }
    if (sc === 'write-audit-degraded' && op !== 'tradingHalt') throw err(503, 9001, 'audit is degraded: the request was refused', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'audit_degraded' })
    if (sc === 'write-unavailable') throw err(503, 9001, 'the account authority is unreachable', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'unavailable' })
    if (sc === 'write-internal') throw err(503, 9001, 'request could not be planned', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'internal' })
    if (sc === 'write-freeze-failed' && op === 'freezeUser') throw err(503, 9001, 'freeze could not be confirmed; repeat the request with the same key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'freeze_failed' })
    if (sc === 'write-unfreeze-failed' && op === 'unfreezeUser') throw err(503, 9001, 'the account authority refused or the unfreeze failed; repeat with the same key', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'unfreeze_failed' })
    if (sc === 'write-freeze-partial' && op === 'freezeUser') {
      throw err(503, 9001, 'the identity is frozen, but an account opened meanwhile is in a risk group adminapid does not serve and got no flag', { reason: 'unknown_group' })
    }
  }
  function sixMsg(op: OperationId): string {
    switch (op) {
      case 'overrideMark':
      case 'setMark':
      case 'setAccountStatus':
      case 'setAccountDisposition':
      case 'freezeUser':
        return 'a newer change for this resource is still pending: send a newer version'
      case 'closeFundsRequest':
        return 'the request cannot be closed: already closed'
      default:
        return 'the intent is already final'
    }
  }

  function record(op: OperationId, body: unknown, results: GroupResult[], derived: string): void {
    const operator = deps.who().operator
    for (const r of results) {
      created.push(
        mk(`${derived}-g${r.group}`, derived, r.group, op, `${op}:${bodyStr(body, 'symbol') || bodyStr(body, 'instrument') || bodyStr(body, 'account') || 'all'}`, operator, OPERATIONS[op].permission ?? '', r.outcome as IntentState, bodyStr(body, 'ref'), bodyStr(body, 'reason'), deps.scenario === 'write-late' && r.outcome === 'applied' ? 'late_applied' : '', '2026-11-22T07:00:00.000Z'),
      )
    }
  }

  // 走幂等库的写（响应体是 WriteResponse）。
  async function writeResp(op: OperationId, pathArgs: Record<string, string>, body: unknown, o: { idempotencyKey: string; signal?: AbortSignal }): Promise<WriteResponse> {
    await forced(op, o)
    const key = o.idempotencyKey
    const derived = derivedId(`${deps.who().operator}|${op}|${JSON.stringify(pathArgs)}|${key}`)
    const digest = JSON.stringify([op, pathArgs, body])
    const prior = seen.get(derived)
    if (prior) {
      if (prior.digest !== digest) throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
      if (prior.fail) throw prior.fail
      return { ...structuredClone(prior.resp as WriteResponse), replayed: true }
    }
    const sc = deps.scenario
    const degraded = sc === 'write-audit-degraded'
    const groups = groupsOf(body)
    const fix = (rs: GroupResult[]) => rs.map((r) => ({ ...r, intent_id: `${derived}-g${r.group}` }))
    if (sc === 'write-unreachable-all' || sc === 'write-failed' || sc === 'write-mixed' || sc === 'write-partial' || sc === 'write-late') {
      const results = fix(pend(sc === 'write-late' ? 'write-partial' : sc))
      record(op, body, results, derived)
      keys.set(derived, key)
      const fail =
        sc === 'write-unreachable-all'
          ? err(503, 9001, 'no group could be reached; the command stays pending and is resent', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'all_unreachable', data: results })
          : err(502, 9006, 'the command was not confirmed by every group', { retry: 'RETRY_AFTER_WAIT', retryAfterMs: '1000', data: results })
      seen.set(derived, { digest, fail })
      throw fail
    }
    const results = fix(op === 'freezeUser' && sc === 'write-freeze-empty' ? [] : groups.map((g) => res(g, 'applied')))
    if (op === 'freezeUser') frozenUsers.add(pathArgs['user'] ?? '')
    const resp: WriteResponse = { replayed: false, derived_request_id: derived, ref: bodyStr(body, 'ref'), audit_degraded: degraded, results }
    seen.set(derived, { digest, resp: structuredClone(resp) })
    keys.set(derived, key)
    record(op, body, results, derived)
    return resp
  }

  // 不走幂等库的写：不会有 replayed。
  async function plain<T>(op: OperationId, o: { idempotencyKey: string; signal?: AbortSignal }, make: () => T): Promise<T> {
    await forced(op, o)
    return make()
  }

  return {
    async riskFund() {
      const { permissions } = deps.who()
      if (!permissions.has('risk.read')) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
      return structuredClone(RISK_FUND)
    },
    async getFinancialReconciliation() {
      if (!deps.who().permissions.has('reconcile.read')) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
      return { status: 'not_configured', latest: null, last_complete: null }
    },
    async listFinancialReconciliationDifferences() {
      if (!deps.who().permissions.has('reconcile.read')) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
      throw err(404, 1017, 'reconciliation report is no longer available')
    },
    async reconcile(user) {
      const { permissions } = deps.who()
      if (!permissions.has('risk.read')) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
      return structuredClone(reconcileFor(user, frozenUsers))
    },
    async intents(query?: ListIntentsQuery) {
      const { permissions } = deps.who()
      if (!permissions.has('audit.read')) throw err(403, ERR_FORBIDDEN, 'operator lacks the permission this endpoint requires')
      const q = query ?? {}
      for (const value of [q.from, q.to]) {
        if (value !== undefined) {
          const date = new Date(value)
          if (Number.isNaN(date.getTime()) || date.toISOString() !== value) throw err(422, 1001, 'invalid registration time')
        }
      }
      if (q.from && q.to && q.from > q.to) throw err(422, 1001, 'from must not be after to')
      const limit = digitsToInt(q.limit ?? '', 50)
      if (limit === null || limit < 1 || limit > 200) throw err(422, 1001, 'limit must be 1-200')
      if (q.state !== undefined && !(ENUM_VALUES['PendingIntent.state'] as readonly string[]).includes(q.state)) throw err(422, 1001, 'bad state')
      let after = ''
      if (q.cursor !== undefined && q.cursor !== '') {
        if (!q.cursor.startsWith('cur:')) throw err(422, 1001, 'bad cursor')
        after = q.cursor.slice(4)
      }
      let all = [...STATIC_INTENTS, ...created].map((i) => (cancelled.has(i.intent_id) ? { ...i, state: 'cancelled' as IntentState, final_at: i.final_at || i.created_at } : i)).sort((a, b) => (a.intent_id < b.intent_id ? -1 : a.intent_id > b.intent_id ? 1 : 0))
      all = all.filter(
        (i) =>
          (!q.from || i.created_at >= q.from) &&
          (!q.to || i.created_at <= q.to) &&
          (!q.intent_id || i.intent_id === q.intent_id) &&
          (!q.derived_request_id || i.derived_request_id === q.derived_request_id) &&
          (!q.idempotency_key || keys.get(i.derived_request_id) === q.idempotency_key) &&
          (!q.operator || i.operator === q.operator) &&
          (!q.resource || i.resource === q.resource) &&
          (!q.state || i.state === q.state) &&
          (after === '' || i.intent_id > after),
      )
      const page = all.slice(0, limit)
      const more = all.length > page.length
      const last = page[page.length - 1]
      return { audit_degraded: deps.scenario === 'write-audit-degraded', items: structuredClone(page), next_cursor: more && last ? `cur:${last.intent_id}` : '' }
    },

    serviceOpen: (b, o) => writeResp('serviceOpen', {}, b, o),
    serviceClose: (b, o) => writeResp('serviceClose', {}, b, o),
    tradingHalt: (b, o) => writeResp('tradingHalt', {}, b, o),
    tradingResume: (b, o) => writeResp('tradingResume', {}, b, o),
    tradingCloseOnly: (b, o) => writeResp('tradingCloseOnly', {}, b, o),
    settlementPrice: (b, o) => writeResp('setSettlementPrice', {}, b, o),
    overrideMark: (b, o) => writeResp('overrideMark', {}, b, o),
    marks: (b, o) => writeResp('setMark', {}, b, o),
    accountStatus: (account, b, o) => writeResp('setAccountStatus', { account }, b, o),
    accountDisposition: (account, b, o) => writeResp('setAccountDisposition', { account }, b, o),
    freezeUser: (user, b, o) => writeResp('freezeUser', { user }, b, o),
    ledgerAdjust: (b, o) => writeResp('adjustAccount', {}, b, o),
    insuranceAdjust: (b, o) => writeResp('adjustInsuranceFund', {}, b, o),
    releaseRestricted: (b, o) => writeResp('releaseRestrictedFunds', {}, b, o),

    unfreezeUser: (user, b, o) =>
      plain('unfreezeUser', o, () => {
        frozenUsers.delete(user)
        return { user, frozen: false, ref: b.ref }
      }),
    closeFundsRequest: (b, o) => plain('closeFundsRequest', o, () => ({ group: b.group, request_id: b.request_id, state: 'closed_not_applied' as const, ref: b.ref })),
    cancelPending: (intentId, _b, o) =>
      plain('cancelPending', o, () => {
        // 已终态（含已取消）再取消＝409/6006 cancel_terminal，与真后端一致。
        const known = [...STATIC_INTENTS, ...created].find((i) => i.intent_id === intentId)
        if (cancelled.has(intentId) || (known !== undefined && known.state !== 'pending')) throw err(409, 6006, 'the intent is already final')
        cancelled.add(intentId)
        return { intent_id: intentId, state: 'cancelled' as const, in_flight: false }
      }),
    systemAccountOpen: async (b, o) => {
      await forced('openSystemAccount', o)
      const id = `${deps.who().operator}|${o.idempotencyKey}`
      const digest = JSON.stringify(b)
      const prior = sysOpened.get(id)
      if (prior) {
        if (prior.digest !== digest) throw err(409, 6002, 'the Idempotency-Key was already used with a different request body', { retry: 'RETRY_AFTER_OWN_ACTION' })
        return { ...prior.result }
      }
      if (!(ENUM_VALUES['SystemAccountOpenRequest.kind'] as readonly string[]).includes(b.kind) || b.purpose.trim() === '' || b.label.trim() === '' || !(b.risk_group >= 1)) {
        throw err(422, 1001, 'kind, purpose, risk_group and label are required')
      }
      if (b.label === 'conflict') throw err(409, 6002, 'the account authority reports a conflict for this idempotency key: check the accounts already opened and the audit')
      sysNext += 1
      const result: SystemAccountResult = { account_group_id: String(sysNext), account_id: String(sysNext + 1000), risk_group: String(b.risk_group), kind: b.kind, purpose: b.purpose, label: b.label }
      sysOpened.set(id, { digest, result })
      if (b.label === 'unknown') {
        throw err(503, 9001, 'the account authority did not answer in time', { retry: 'RETRY_BACKOFF', retryAfterMs: '1000', reason: 'provision_failed' })
      }
      return { ...result }
    },
  }
}
