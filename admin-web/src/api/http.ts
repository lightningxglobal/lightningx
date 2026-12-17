import type { InstrumentAssetRegisterResponse, InstrumentAssetsResponse } from './generated/adminApi.ts'
import { ApiError, BadResponseError, UnreachableError, type AdminApi, type ApiFactory, type PageQuery, type WriteOpts } from './client.ts'
import {
  ENUM_VALUES,
  OPERATIONS,
  type AccountPositionsResponse,
  type AnalyticsStatusResponse,
  type AccountReadResponse,
  type OpenInterestResponse,
  type ReadListResponse,
  type PositionCloseResponse,
  type AccountTierResponse,
  type InstrumentActionResponse,
  type InstrumentEndpointAcksResponse,
  type MatcherAddResponse,
  type MatcherInstrumentsResponse,
  type InstrumentEndpointsResponse,
  type InstrumentWriteResponse,
  type InstrumentsResponse,
  type TierWriteResponse,
  type CancelResponse,
  type CloseFundsRequestResponse,
  type IntentsResponse,
  type OperationId,
  type ReconcileResponse,
  type RiskFundResponse,
  type FinancialReconciliationResponse,
  type FinancialReconciliationDifferences,
  type SubsystemControlResponse,
  type SubsystemsResponse,
  type SystemAccountResult,
  type UnfreezeUserResponse,
  type WriteResponse,
} from './generated/adminApi.ts'
import { ANALYTICS_TABLES, type StateResponse, type Whoami } from './types.ts'

export const ADMIN_BASE = '/api/pri/v1/admin'

function isObj(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v)
}

function strArray(v: unknown): v is string[] {
  return Array.isArray(v) && v.every((x) => typeof x === 'string')
}

// 档位只认 none／read／write；不认识的档位按 none（已隐藏）处理，宁可少显示。
function parseFeatures(v: unknown): Whoami['features'] | null {
  if (!Array.isArray(v)) return null
  const out: Whoami['features'] = []
  for (const e of v) {
    if (!isObj(e) || typeof e['id'] !== 'string' || typeof e['tier'] !== 'string') return null
    const tier = e['tier']
    out.push({ id: e['id'], tier: tier === 'read' || tier === 'write' ? tier : 'none' })
  }
  return out
}

function parseEnvelope(status: number, body: unknown): ApiError | null {
  if (!isObj(body)) return null
  const { err_code, err_msg, retry, retry_after_ms, request_id, reason, data } = body
  if (typeof err_code !== 'number' || typeof err_msg !== 'string') return null
  return new ApiError({
    status,
    errCode: err_code,
    errMsg: err_msg,
    retry: typeof retry === 'string' ? retry : '',
    retryAfterMs: typeof retry_after_ms === 'string' ? retry_after_ms : '0',
    requestId: typeof request_id === 'string' ? request_id : '',
    ...(typeof reason === 'string' ? { reason } : {}),
    ...(Array.isArray(data) ? { data } : {}),
  })
}

function isAbort(e: unknown, signal?: AbortSignal): boolean {
  return (signal?.aborted ?? false) || (e instanceof DOMException && e.name === 'AbortError') || (e instanceof Error && e.name === 'AbortError')
}

// 发一次请求，不重试：网络失败＝UnreachableError；取消＝AbortError 原样透传；
// 非 2xx 解析成错误信封，解析不了＝BadResponseError。
// 令牌（如有）只由调用方放进 headers：不写任何存储、不进 URL、不进日志。公共行情读口不传令牌。
export async function requestJson(method: string, url: string, headers: Record<string, string>, body?: unknown, signal?: AbortSignal): Promise<unknown> {
  const csrf = method !== 'GET' && url.startsWith(ADMIN_BASE + '/')
    ? document.cookie.split('; ').find((s) => s.startsWith('__Host-admin-csrf='))?.split('=')[1] : undefined
  const h = body === undefined ? headers : { ...headers, ...(csrf ? { 'X-CSRF-Token': csrf } : {}), 'Content-Type': 'application/json' }
  let res: Response
  try {
    res = await fetch(url, {
      method,
      headers: h,
      cache: 'no-store',
      credentials: url.startsWith(ADMIN_BASE + '/') ? 'same-origin' : 'omit',
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
      ...(signal ? { signal } : {}),
    })
  } catch (e) {
    if (isAbort(e, signal)) throw e
    throw new UnreachableError()
  }
  let parsed: unknown
  let ok = true
  try {
    parsed = await res.json()
  } catch (e) {
    if (isAbort(e, signal)) throw e
    ok = false
  }
  if (!res.ok) {
    const env = ok ? parseEnvelope(res.status, parsed) : null
    if (env) throw env
    throw new BadResponseError(res.status, ok ? 'not an error envelope' : 'not JSON')
  }
  if (!ok) throw new BadResponseError(res.status, 'not JSON')
  return parsed
}

export function getJson(url: string, headers: Record<string, string>, signal?: AbortSignal): Promise<unknown> {
  return requestJson('GET', url, headers, undefined, signal)
}

type Kind = 'string' | 'boolean' | 'array' | 'object'
// 最小形状核对：必需字段类型对，才算后台的正常应答。
function shaped<T>(b: unknown, what: string, fields: Record<string, Kind>): T {
  if (!isObj(b)) throw new BadResponseError(200, `${what} shape`)
  for (const [k, kind] of Object.entries(fields)) {
    const v = b[k]
    const good = kind === 'array' ? Array.isArray(v) : kind === 'object' ? isObj(v) : typeof v === kind
    if (!good) throw new BadResponseError(200, `${what} shape`)
  }
  return b as T
}

function hasEnum(allowed: readonly string[], value: unknown): boolean {
  return typeof value === 'string' && allowed.includes(value)
}

const ANALYTICS_SOURCE_TEXT = [
  'incarnation', 'checkpoint_seq', 'rebuild_target_incarnation', 'rebuild_target_seq',
  'ledger_head_seq', 'lag_seq', 'checkpoint_event_time', 'last_batch_at', 'fee_cut', 'coverage_from',
] as const

function validAnalyticsSource(value: unknown): boolean {
  if (!isObj(value) || !hasEnum(ENUM_VALUES['AnalyticsStatusSource.state'], value['state'])) return false
  const { group, lag_seconds: lag, last_error: failure, history_reset: reset } = value
  return typeof group === 'string' && /^[1-9]\d*$/.test(group)
    && typeof lag === 'string' && /^(?:0|[1-9]\d*)?$/.test(lag)
    && ANALYTICS_SOURCE_TEXT.every((field) => typeof value[field] === 'string')
    && isObj(failure) && typeof failure['present'] === 'boolean'
    && typeof failure['reason'] === 'string' && typeof failure['at'] === 'string'
    && isObj(reset) && typeof reset['present'] === 'boolean'
    && typeof reset['at'] === 'string' && typeof reset['old_open_segments'] === 'string'
}

function analyticsStatus(b: unknown): AnalyticsStatusResponse {
  const status = shaped<AnalyticsStatusResponse>(b, 'analytics status', {
    reachable: 'boolean', registration_state: 'string', checked_at: 'string', state: 'string', reasons: 'array',
    member: 'string', started_at: 'string', build: 'string', has_rebuilding: 'boolean', rebuilding: 'boolean',
    sources: 'array', table_rows: 'object',
  })
  const { state, registration_state, reasons, sources, table_rows } = status
  if (!hasEnum(ENUM_VALUES['AnalyticsStatusResponse.state'], state)
      || !hasEnum(ENUM_VALUES['AnalyticsStatusResponse.registration_state'], registration_state)
      || !strArray(reasons) || !sources.every(validAnalyticsSource)
      || !ANALYTICS_TABLES.every((field) => typeof table_rows[field] === 'string')) {
    throw new BadResponseError(200, 'analytics status shape')
  }
  return status
}

const subsystemResp = (b: unknown) =>
  shaped<SubsystemControlResponse>(b, 'subsystem control', { id: 'string', action: 'string', result: 'string', state: 'string', ref: 'string', derived_request_id: 'string', replayed: 'boolean' })

const PREFIX = '/api/pri/v1/admin'
function opPath(id: OperationId, args: Record<string, string> = {}): string {
  const raw: string = OPERATIONS[id].path
  return raw.slice(PREFIX.length).replace(/\{(\w+)\}/g, (_m, name: string) => encodeURIComponent(args[name] ?? ''))
}

// 真实实现。令牌只由调用方经 getToken 注入。读请求不在这里重试（退避由刷新核心负责），写请求绝不重试。
export const createHttpApi: ApiFactory = (getOperator, base: string = ADMIN_BASE): AdminApi => {
  function headers(extra?: Record<string, string>): Record<string, string> {
    const actor = extra?.['Idempotency-Key'] ? getOperator() : null
    return { Accept: 'application/json', ...extra, ...(actor ? { 'X-Admin-Operator': actor } : {}) }
  }
  async function read(id: OperationId, args?: Record<string, string>, query?: string, signal?: AbortSignal): Promise<unknown> {
    const v = await requestJson('GET', `${base}${opPath(id, args)}${query ?? ''}`, headers(), undefined, signal)
    if (!isObj(v) || 'status' in v) return v
    if (id === 'getAccount' && v['account_id']) {
      return { ...v, status: 'ok', account: v['account_id'], user_id: v['owner_id'] ?? undefined, group: String(v['oms_shard']), balances: v['wallet'] ?? [] }
    }
    if (id === 'getAccountTier' && v['owner_id']) {
      return { ...v, account: args?.['account'], status: 'ok', tier: v['effective_tier'] == null ? undefined : String(v['effective_tier']),
        computed_tier: v['computed_tier'] == null ? undefined : String(v['computed_tier']) }
    }
    if (id === 'listSystemAccounts' && Array.isArray(v['accounts'])) {
      return { status: 'ok', items: v['accounts'].filter(isObj).map(r => ({ ...r, risk_group: String(r['risk_group']) })) }
    }
    return v
  }
  async function write(id: OperationId, args: Record<string, string>, body: unknown, o: WriteOpts): Promise<unknown> {
    if (o.idempotencyKey.length === 0) throw new RangeError('idempotencyKey is required')
    const extra: Record<string, string> = o.proof ? { 'X-Admin-TOTP': o.proof } : {}
    const v = await requestJson(OPERATIONS[id].method, `${base}${opPath(id, args)}`, headers({ 'Idempotency-Key': o.idempotencyKey, ...extra }), body, o.signal)
    if (!isObj(v) || !('operation_id' in v)) return v
    const receipt = v['receipt']
    if (v['result'] !== 'applied' || !isObj(receipt)) throw new BadResponseError(202, 'pending operation')
    const common = { replayed: v['replayed'], derived_request_id: v['operation_id'], ref: isObj(body) ? body['ref'] : '' }
    if (id === 'freezeUser') return { ...common, audit_degraded: false, results: [
      { group: 'account-service', intent_id: v['operation_id'], outcome: 'applied', attempts: '', elapsed_ms: '' },
    ] }
    if (id === 'unfreezeUser') return { ...common, user: receipt['user_id'], frozen: receipt['frozen'] }
    if (id === 'openSystemAccount') return { ...receipt, account_group_id: '', risk_group: String(receipt['risk_group']) }
    return { ...common, applied: true, result: v['result'], pinned: receipt['pinned'], tier: receipt['tier'] == null ? undefined : String(receipt['tier']) }
  }
  const readList = async (id: OperationId, args: Record<string, string>, query: Record<string, string | undefined>, signal?: AbortSignal): Promise<ReadListResponse> => {
    const qs = new URLSearchParams()
    for (const name of OPERATIONS[id].queryParams as readonly string[]) {
      const v = query[name]
      if (v !== undefined && v !== '') qs.set(name, v)
    }
    const q = qs.toString()
    return shaped<ReadListResponse>(await read(id, args, q ? `?${q}` : '', signal), 'read list', { status: 'string' })
  }
  const readAccount = async (id: OperationId, account: string, signal?: AbortSignal): Promise<AccountReadResponse> =>
    shaped<AccountReadResponse>(await read(id, { account }, undefined, signal), 'account read', { account: 'string', status: 'string' })
  const writeResp = (b: unknown) =>
    shaped<WriteResponse>(b, 'write response', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', audit_degraded: 'boolean', results: 'array' })

  const pushAction = (b: unknown) =>
    shaped<InstrumentActionResponse>(b, 'instrument endpoint action', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', action: 'string', result: 'string', event_recorded: 'boolean' })

  const instrumentWrite = (b: unknown) =>
    shaped<InstrumentWriteResponse>(b, 'instrument write', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', applied: 'boolean', result: 'string' })

  return {
    async sessionStatus() {
      return shaped<{ bootstrap_required: boolean }>(await getJson(base + '/session/status', headers()), 'session status', { bootstrap_required: 'boolean' })
    },
    async signIn(name, password, bootstrap, code) {
      await requestJson('POST', base + (bootstrap ? '/session/bootstrap' : '/session/login'), headers(), { name, password, code })
      return name
    },
    async signOut() {
      await requestJson('POST', base + '/session/logout', headers(), {})
    },
    async whoami(): Promise<Whoami> {
      const b = await read('getWhoami')
      if (!isObj(b) || typeof b['operator'] !== 'string' || !strArray(b['roles']) || !strArray(b['permissions'])) {
        throw new BadResponseError(200, 'whoami shape')
      }
      const features = parseFeatures(b['features'])
      // source 只用于展示，不认识的取值（如第②片的 iam）原样放行；缺失或不是字符串才算异常。
      const source = b['source']
      if (features === null || typeof source !== 'string') throw new BadResponseError(200, 'whoami features/source')
      return {
        operator: b['operator'],
        roles: b['roles'],
        permissions: b['permissions'],
        features,
        ...(b['step_up'] === true ? { step_up: true } : {}),
        source_restricted: b['source_restricted'] === true,
        source,
      }
    },
    async state(signal?: AbortSignal): Promise<StateResponse> {
      const b = await read('getState', undefined, undefined, signal)
      if (!isObj(b) || typeof b['audit_degraded'] !== 'boolean' || !Array.isArray(b['groups']) || !Array.isArray(b['pending'])) {
        throw new BadResponseError(200, 'state shape')
      }
      return b as unknown as StateResponse
    },
    async getAnalyticsStatus(signal) {
      return analyticsStatus(await read('getAnalyticsStatus', undefined, undefined, signal))
    },
    async riskFund(signal) {
      return shaped<RiskFundResponse>(await read('getRiskFund', undefined, undefined, signal), 'risk fund', { groups: 'array' })
    },
    async getFinancialReconciliation(signal) {
      const response = await read('getFinancialReconciliation', undefined, undefined, signal)
      return shaped<FinancialReconciliationResponse>(response, 'financial reconciliation', { status: 'string' })
    },
    async listFinancialReconciliationDifferences(report, query, signal) {
      const params = new URLSearchParams()
      for (const name of OPERATIONS.listFinancialReconciliationDifferences.queryParams) {
        const value = query?.[name]
        if (value) params.set(name, value)
      }
      const suffix = params.size ? '?' + params.toString() : undefined
      const response = await read('listFinancialReconciliationDifferences', { report }, suffix, signal)
      return shaped<FinancialReconciliationDifferences>(response, 'financial reconciliation differences', { report: 'string', rows: 'array' })
    },
    async reconcile(user, signal) {
      return shaped<ReconcileResponse>(await read('reconcileUser', { user }, undefined, signal), 'reconcile', { user: 'string', frozen: 'boolean', consistent: 'boolean', accounts: 'array' })
    },
    async intents(query, signal) {
      const qs = new URLSearchParams()
      for (const name of OPERATIONS.listIntents.queryParams) {
        const v = (query as Record<string, string | undefined> | undefined)?.[name]
        if (v !== undefined && v !== '') qs.set(name, v)
      }
      const q = qs.toString()
      return shaped<IntentsResponse>(await read('listIntents', undefined, q ? `?${q}` : '', signal), 'intents', { audit_degraded: 'boolean', items: 'array', next_cursor: 'string' })
    },

    async getPositions(account, group, signal) {
      return shaped<AccountPositionsResponse>(await read('getAccountPositions', { account }, `?group=${encodeURIComponent(group)}`, signal), 'positions', { group: 'string', account: 'string', status: 'string' })
    },
    closePosition: async (account, b, o) =>
      shaped<PositionCloseResponse>(await write('closePosition', { account }, b, o), 'position close', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', applied: 'boolean', result: 'string' }),

    async getAccountTier(account, signal) {
      return shaped<AccountTierResponse>(await read('getAccountTier', { account }, undefined, signal), 'account tier', { account: 'string', status: 'string' })
    },
    pinAccountTier: async (account, b, o) =>
      shaped<TierWriteResponse>(await write('pinAccountTier', { account }, b, o), 'tier write', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', applied: 'boolean', result: 'string' }),
    unpinAccountTier: async (account, b, o) =>
      shaped<TierWriteResponse>(await write('unpinAccountTier', { account }, b, o), 'tier write', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', applied: 'boolean', result: 'string' }),

    async getInstrumentAssets(signal) {
      return shaped<InstrumentAssetsResponse>(await read('getInstrumentAssets', undefined, undefined, signal), 'asset catalog', { status: 'string' })
    },
    registerInstrumentAsset: async (b, o) => shaped<InstrumentAssetRegisterResponse>(
      await write('registerInstrumentAsset', {}, b, o), 'asset registration',
      { result: 'string', applied: 'boolean', replayed: 'boolean', derived_request_id: 'string', ref: 'string' },
    ),
    async getInstrumentCatalog(signal) {
      return shaped<InstrumentsResponse>(await read('getInstruments', undefined, undefined, signal), 'instrument catalog', { status: 'string' })
    },
    async listInstrumentEndpoints(signal) {
      return shaped<InstrumentEndpointsResponse>(await read('listInstrumentEndpoints', undefined, undefined, signal), 'instrument endpoints', { status: 'string' })
    },
    async listInstrumentEndpointAcks(name, limit, signal) {
      const q = limit === undefined ? '' : `?limit=${encodeURIComponent(String(limit))}`
      return shaped<InstrumentEndpointAcksResponse>(await read('listInstrumentEndpointAcks', { name }, q, signal), 'instrument endpoint acks', { status: 'string' })
    },
    async getMatcherInstruments(instance, id, signal) {
      return shaped<MatcherInstrumentsResponse>(await read('getMatcherInstruments', { instance, id }, undefined, signal), 'matcher instruments', { instance: 'string', instrument_id: 'string', send: 'object', members_reachable: 'boolean', members: 'array', digests_agree: 'boolean' })
    },
    async addMatcherInstrument(b, o) {
      const r = shaped<MatcherAddResponse>(await write('addMatcherInstrument', {}, b, o), 'matcher add', { replayed: 'boolean', derived_request_id: 'string', ref: 'string', action: 'string', result: 'string', event_recorded: 'boolean', matcher: 'object' })
      const m = shaped<MatcherAddResponse['matcher']>(r.matcher, 'matcher receipt', { instance: 'string', instrument_id: 'string', outcome: 'string', message: 'string' })
      if (r.action !== 'matcher_add' || r.result !== 'applied' || !r.derived_request_id.trim() || r.ref !== b.ref
        || m.instance !== String(b.instance) || m.instrument_id !== String(b.instrument_id) || (m.outcome !== 'queued' && m.outcome !== 'queue_full')) {
        throw new BadResponseError(200, 'invalid matcher add receipt')
      }
      return r
    },
    resendInstrumentEndpoint: async (name, b, o) => pushAction(await write('resendInstrumentEndpoint', { name }, b, o)),
    resyncInstrumentEndpoint: async (name, b, o) => pushAction(await write('resyncInstrumentEndpoint', { name }, b, o)),
    clearInstrumentEndpointStaged: async (name, b, o) => pushAction(await write('clearInstrumentEndpointStaged', { name }, b, o)),
    resubmitInstrumentGroup: async (group, b, o) => pushAction(await write('resubmitInstrumentGroup', { group }, b, o)),
    deregisterInstrumentEndpoint: async (name, b, o) => pushAction(await write('deregisterInstrumentEndpoint', { name }, b, o)),
    adjudicateAuthorityRegression: async (b, o) => pushAction(await write('adjudicateAuthorityRegression', {}, b, o)),
    bootstrapInstruments: async (b, o) => instrumentWrite(await write('bootstrapInstruments', {}, b, o)),
    registerInstrument: async (b, o) => instrumentWrite(await write('registerInstrument', {}, b, o)),
    listInstrument: async (symbol, b, o) => instrumentWrite(await write('listInstrument', { symbol }, b, o)),
    updateInstrument: async (symbol, b, o) => instrumentWrite(await write('updateInstrument', { symbol }, b, o)),
    updateInstrumentRisk: async (symbol, b, o) => instrumentWrite(await write('updateInstrumentRisk', { symbol }, b, o)),
    delistInstrument: async (symbol, b, o) => instrumentWrite(await write('delistInstrument', { symbol }, b, o)),

    riskMarkPrices: (group, signal) => readList('getRiskMarkPrices', {}, { group }, signal),
    riskLiquidations: (group, page: PageQuery = {}, signal) => readList('getRiskLiquidations', {}, { group, ...page }, signal),
    riskFundingResidual: (group, signal) => readList('getRiskFundingResidual', {}, { group }, signal),
    getCommissionBalances: (group, signal) => readList('getCommissionBalances', {}, { group }, signal),
    riskInsuranceLedger: (group, page: PageQuery = {}, signal) => readList('getInsuranceLedger', {}, { group, ...page }, signal),
    riskStuckReservations: (group, page: PageQuery = {}, signal) => readList('getRiskStuckReservations', {}, { group, ...page }, signal),
    getAccount: (account, signal) => readAccount('getAccount', account, signal),
    getAccountBalances: (account, signal) => readAccount('getAccountBalances', account, signal),
    listFundRequests: (page: PageQuery = {}, signal) => readList('listFundRequests', {}, { ...page }, signal),
    listSystemAccounts: (signal) => readList('listSystemAccounts', {}, {}, signal),
    retryLiquidation: async (account, b, o) => writeResp(await write('retryLiquidation', { account }, b, o)),
    getOpenInterest: async (signal) => shaped<OpenInterestResponse>(await read('getOpenInterest', undefined, undefined, signal), 'open interest', { status: 'string', groups: 'array', totals: 'array', partial: 'boolean' }),

    async listSubsystems(signal) {
      return shaped<SubsystemsResponse>(await read('listSubsystems', undefined, undefined, signal), 'subsystems', { subsystems: 'array' })
    },
    pauseSubsystem: async (id, b, o) => subsystemResp(await write('pauseSubsystem', { id }, b, o)),
    resumeSubsystem: async (id, b, o) => subsystemResp(await write('resumeSubsystem', { id }, b, o)),
    serviceOpen: async (b, o) => writeResp(await write('serviceOpen', {}, b, o)),
    serviceClose: async (b, o) => writeResp(await write('serviceClose', {}, b, o)),
    tradingHalt: async (b, o) => writeResp(await write('tradingHalt', {}, b, o)),
    tradingResume: async (b, o) => writeResp(await write('tradingResume', {}, b, o)),
    tradingCloseOnly: async (b, o) => writeResp(await write('tradingCloseOnly', {}, b, o)),
    settlementPrice: async (b, o) => writeResp(await write('setSettlementPrice', {}, b, o)),
    overrideMark: async (b, o) => writeResp(await write('overrideMark', {}, b, o)),
    marks: async (b, o) => writeResp(await write('setMark', {}, b, o)),
    accountStatus: async (account, b, o) => writeResp(await write('setAccountStatus', { account }, b, o)),
    accountDisposition: async (account, b, o) => writeResp(await write('setAccountDisposition', { account }, b, o)),
    freezeUser: async (user, b, o) => writeResp(await write('freezeUser', { user }, b, o)),
    unfreezeUser: async (user, b, o) => shaped<UnfreezeUserResponse>(await write('unfreezeUser', { user }, b, o), 'unfreeze', { user: 'string', frozen: 'boolean', ref: 'string' }),
    ledgerAdjust: async (b, o) => writeResp(await write('adjustAccount', {}, b, o)),
    insuranceAdjust: async (b, o) => writeResp(await write('adjustInsuranceFund', {}, b, o)),
    releaseRestricted: async (b, o) => writeResp(await write('releaseRestrictedFunds', {}, b, o)),
    closeFundsRequest: async (b, o) => shaped<CloseFundsRequestResponse>(await write('closeFundsRequest', {}, b, o), 'funds close', { group: 'string', request_id: 'string', state: 'string', ref: 'string' }),
    cancelPending: async (intentId, b, o) => shaped<CancelResponse>(await write('cancelPending', { intent_id: intentId }, b, o), 'cancel', { intent_id: 'string', state: 'string', in_flight: 'boolean' }),
    systemAccountOpen: async (b, o) => shaped<SystemAccountResult>(await write('openSystemAccount', {}, b, o), 'system account', { account_group_id: 'string', account_id: 'string', risk_group: 'string', kind: 'string', purpose: 'string', label: 'string' }),
  }
}
