import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError, type AdminApi } from './client.ts'
import { OPERATIONS, type OperationId } from './generated/adminApi.ts'
import { createHttpApi, requestJson } from './http.ts'

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}
const writeOk = { replayed: false, derived_request_id: 'adm-1', ref: 'R', audit_degraded: false, results: [] }
const o = { idempotencyKey: 'key-1' }
afterEach(() => vi.unstubAllGlobals())

function stub(res: () => Response | Promise<Response>) {
  const f = vi.fn(async () => res())
  vi.stubGlobal('fetch', f)
  return f
}
const call = (f: ReturnType<typeof vi.fn>, i = 0) => f.mock.calls[i] as unknown as [string, RequestInit]

const pushActionOk = { replayed: false, derived_request_id: 'adm-1', ref: 'r', action: 'resend', result: 'applied', event_recorded: true, endpoint: 'riskd/group-1' }
const instrumentOk = { replayed: false, derived_request_id: 'adm-1', ref: 'r', applied: true, result: 'applied', release_id: 'rel-1', content_hash: 'ab12cd34'.repeat(8), published: true, adopted_by: [] }
// 方法名 → 操作、调用实参、期望的响应体（检验路径、方法、键、体全部来自生成的操作表）
const CASES: Array<[keyof AdminApi, OperationId, (a: AdminApi) => Promise<unknown>, unknown]> = [
  ['serviceOpen', 'serviceOpen', (a) => a.serviceOpen({ ref: 'r', reason: 'x', group: '1' }, o), writeOk],
  ['serviceClose', 'serviceClose', (a) => a.serviceClose({ ref: 'r', reason: 'x', group: '1', confirm: 'CLOSE-SERVICE' }, o), writeOk],
  ['tradingHalt', 'tradingHalt', (a) => a.tradingHalt({ ref: 'r', reason: 'x', group: '1', scope: 'all', confirm: 'HALT-ALL' }, o), writeOk],
  ['tradingResume', 'tradingResume', (a) => a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'all' }, o), writeOk],
  ['tradingCloseOnly', 'tradingCloseOnly', (a) => a.tradingCloseOnly({ ref: 'r', reason: 'x', group: '1', instrument: 'BTC' }, o), writeOk],
  ['settlementPrice', 'setSettlementPrice', (a) => a.settlementPrice({ ref: 'r', reason: 'x', group: '1', symbol: 'BTC', price: '1.5' }, o), writeOk],
  ['marks', 'setMark', (a) => a.marks({ ref: 'r', reason: 'x', group: '1', symbol: 'BTC', price: '1.5' }, o), writeOk],
  ['accountStatus', 'setAccountStatus', (a) => a.accountStatus('9/1', { ref: 'r', reason: 'x', group: '1', flags: ['no-trade'], version: '3' }, o), writeOk],
  ['accountDisposition', 'setAccountDisposition', (a) => a.accountDisposition('9001', { ref: 'r', reason: 'x', group: '1' }, o), writeOk],
  ['freezeUser', 'freezeUser', (a) => a.freezeUser('4242', { ref: 'r', reason: 'x' }, o), writeOk],
  ['unfreezeUser', 'unfreezeUser', (a) => a.unfreezeUser('4242', { ref: 'r', reason: 'x' }, o), { user: '4242', frozen: false, ref: 'r' }],
  ['ledgerAdjust', 'adjustAccount', (a) => a.ledgerAdjust({ ref: 'r', reason: 'x', group: '1', account: '9', asset: 'USDT', bucket: 'trading', amount: '9007199254740993.123' }, o), writeOk],
  ['insuranceAdjust', 'adjustInsuranceFund', (a) => a.insuranceAdjust({ ref: 'r', reason: 'x', group: '1', asset: 'USDT', amount: '1' }, o), writeOk],
  ['releaseRestricted', 'releaseRestrictedFunds', (a) => a.releaseRestricted({ ref: 'r', reason: 'x', group: '1', account: '9', asset: 'USDT', amount: '1' }, o), writeOk],
  ['closeFundsRequest', 'closeFundsRequest', (a) => a.closeFundsRequest({ ref: 'r', reason: 'x', group: '1', request_id: 'q' }, o), { group: '1', request_id: 'q', state: 'closed_not_applied', ref: 'r' }],
  ['cancelPending', 'cancelPending', (a) => a.cancelPending('adm-1-g1', { ref: 'r', reason: 'x' }, o), { intent_id: 'adm-1-g1', state: 'cancelled', in_flight: false }],
  ['systemAccountOpen', 'openSystemAccount', (a) => a.systemAccountOpen({ ref: 'r', reason: 'x', kind: 'system', purpose: 'p', risk_group: 1, label: 'l' }, o), { account_group_id: '1', account_id: '2', risk_group: '1', kind: 'k', purpose: 'p', label: 'l' }],
  ['pauseSubsystem', 'pauseSubsystem', (a) => a.pauseSubsystem('gatewayd', { ref: 'r', reason: 'x' }, o), { id: 'gatewayd', action: 'pause', result: 'ok', state: 'paused', ref: 'r', derived_request_id: 'adm-1', replayed: false }],
  ['resumeSubsystem', 'resumeSubsystem', (a) => a.resumeSubsystem('gatewayd', { ref: 'r', reason: 'x' }, o), { id: 'gatewayd', action: 'resume', result: 'not_supported', state: 'not_supported', message: 'm', ref: 'r', derived_request_id: 'adm-1', replayed: false }],
  ['closePosition', 'closePosition', (a) => a.closePosition('9002', { ref: 'r', reason: 'x', group: '1', instrument: '1', qty: 'all' }, o), { replayed: false, derived_request_id: 'adm-1', ref: 'r', applied: true, result: 'applied', outcome: { filled_qty: '1', remaining_qty: '0', avg_price: '2', realized_pnl: '3' } }],
  ['resendInstrumentEndpoint', 'resendInstrumentEndpoint', (a) => a.resendInstrumentEndpoint('riskd/group-1', { ref: 'r', reason: 'x' }, o), pushActionOk],
  ['resyncInstrumentEndpoint', 'resyncInstrumentEndpoint', (a) => a.resyncInstrumentEndpoint('riskd/group-1', { ref: 'r', reason: 'x' }, o), pushActionOk],
  ['clearInstrumentEndpointStaged', 'clearInstrumentEndpointStaged', (a) => a.clearInstrumentEndpointStaged('riskd/group-1', { ref: 'r', reason: 'x' }, o), pushActionOk],
  ['resubmitInstrumentGroup', 'resubmitInstrumentGroup', (a) => a.resubmitInstrumentGroup('risk-1', { ref: 'r', reason: 'x' }, o), pushActionOk],
  ['deregisterInstrumentEndpoint', 'deregisterInstrumentEndpoint', (a) => a.deregisterInstrumentEndpoint('riskd/group-1', { ref: 'r', reason: 'x', confirm: 'riskd/group-1' }, o), pushActionOk],
  ['adjudicateAuthorityRegression', 'adjudicateAuthorityRegression', (a) => a.adjudicateAuthorityRegression({ ref: 'r', reason: 'x', action: 'false_alarm', confirm: 'ADJUDICATE-REGRESSION' }, o), pushActionOk],
  ['registerInstrument', 'registerInstrument', (a) => a.registerInstrument({ ref: 'r', reason: 'x', instrument: { matcher_instance: 1, symbol: 'NEW_USDT', product: 'PERPETUAL', payoff: 'LINEAR', base_asset: 'NEW', quote_asset: 'USDT', settle_asset: 'USDT', price_scale: 2, qty_scale: 3, qty_unit: 'BASE_ASSET', tick_size: '0.01', step_size: '0.001', min_qty: '0.001', max_qty_limit: '1', max_qty_market: '1' } }, o), instrumentOk],
  ['listInstrument', 'listInstrument', (a) => a.listInstrument('NEW_USDT', { ref: 'r', reason: 'x', risk: { brackets: [{ max_notional: '5000000000', im_bps: 100, mm_bps: 50 }], maker_fee_bps: 2, taker_fee_bps: 5, protection_band_bps: 500, liquidation_fee_bps: 50, limit_band_bps: 0, max_open_orders: 0 } }, o), instrumentOk],
  ['updateInstrument', 'updateInstrument', (a) => a.updateInstrument('NEW_USDT', { ref: 'r', reason: 'x', base_revision: '3', changes: { tick_size: '0.005', limit: { max: '9' } } }, o), instrumentOk],
  ['delistInstrument', 'delistInstrument', (a) => a.delistInstrument('NEW_USDT', { ref: 'r', reason: 'x', mode: 'delist' }, o), instrumentOk],
]

describe('http：写请求', () => {
  it.each(CASES)('%s：方法、路径、头、体都来自操作表；只发一次', async (_n, op, run, resp) => {
    const f = stub(() => json(200, resp))
    await run(createHttpApi(() => 'SECRET'))
    expect(f).toHaveBeenCalledTimes(1)
    const [url, init] = call(f)
    const info = OPERATIONS[op]
    expect(init.method).toBe(info.method)
    expect(url).toMatch(new RegExp(`^${info.path.replace(/\{\w+\}/g, '[^/]+')}$`))
    const h = init.headers as Record<string, string>
    expect(h['Idempotency-Key']).toBe('key-1')
    expect(h['Authorization']).toBeUndefined()
    expect(h['X-Admin-Operator']).toBe('SECRET')
    expect(h['Content-Type']).toBe('application/json')
    expect(init.cache).toBe('no-store')
    expect(init.credentials).toBe('same-origin')
    expect(url).not.toContain('SECRET')
    expect(typeof init.body).toBe('string')
  })

  it('路径参数被编码；金额字符串原样进请求体', async () => {
    const f = stub(() => json(200, writeOk))
    const a = createHttpApi(() => 't')
    await a.accountStatus('9/1', { ref: 'r', reason: 'x', group: '1', flags: [], version: '3' }, o)
    expect(call(f)[0]).toBe('/api/pri/v1/admin/accounts/9%2F1/status')
    await a.ledgerAdjust({ ref: 'r', reason: 'x', group: '1', account: '9', asset: 'USDT', bucket: 'trading', amount: '9007199254740993.123' }, o)
    expect(call(f, 1)[1].body as string).toContain('"amount":"9007199254740993.123"')
  })

  it('普通 resume 不带 confirm；只有传了才出现在请求体', async () => {
    const f = stub(() => json(200, writeOk))
    const a = createHttpApi(() => 't')
    await a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'all' }, o)
    expect(JSON.parse(call(f)[1].body as string)).not.toHaveProperty('confirm')
    await a.tradingResume({ ref: 'r', reason: 'x', group: '1', scope: 'instrument', instrument: 'BTC', to_close_only: true, confirm: 'LOOSEN-HALT' }, o)
    expect(JSON.parse(call(f, 1)[1].body as string)).toMatchObject({ confirm: 'LOOSEN-HALT' })
  })

  it('写请求绝不重试：503、网络失败、非信封体都只发一次', async () => {
    const a = createHttpApi(() => 't')
    const f1 = stub(() => json(503, { err_code: 9001, err_msg: 'x', retry: 'RETRY_BACKOFF', retry_after_ms: '1000', request_id: 'r', reason: 'internal' }))
    await expect(a.tradingHalt({ ref: 'r', reason: 'x', group: '1', scope: 'all', confirm: 'HALT-ALL' }, o)).rejects.toBeInstanceOf(ApiError)
    expect(f1).toHaveBeenCalledTimes(1)
    const f2 = vi.fn(async () => {
      throw new TypeError('down')
    })
    vi.stubGlobal('fetch', f2)
    await expect(a.freezeUser('1', { ref: 'r', reason: 'x' }, o)).rejects.toBeInstanceOf(UnreachableError)
    expect(f2).toHaveBeenCalledTimes(1)
    const f3 = stub(() => new Response('<html>', { status: 502 }))
    await expect(a.freezeUser('1', { ref: 'r', reason: 'x' }, o)).rejects.toBeInstanceOf(BadResponseError)
    expect(f3).toHaveBeenCalledTimes(1)
  })

  it('空的幂等键直接拒绝，不发请求', async () => {
    const f = stub(() => json(200, writeOk))
    await expect(createHttpApi(() => 't').serviceOpen({ ref: 'r', reason: 'x', group: '1' }, { idempotencyKey: '' })).rejects.toThrow(RangeError)
    expect(f).not.toHaveBeenCalled()
  })

  it('响应形状不对 → BadResponseError', async () => {
    stub(() => json(200, { replayed: false }))
    await expect(createHttpApi(() => 't').serviceOpen({ ref: 'r', reason: 'x', group: '1' }, o)).rejects.toBeInstanceOf(BadResponseError)
    stub(() => json(200, []))
    await expect(createHttpApi(() => 't').freezeUser('1', { ref: 'r', reason: 'x' }, o)).rejects.toBeInstanceOf(BadResponseError)
  })

  it('响应体保留 derived_request_id、results、audit_degraded', async () => {
    stub(() => json(200, { ...writeOk, replayed: true, audit_degraded: true, results: [{ group: '1', intent_id: 'i', outcome: 'applied', attempts: '1', elapsed_ms: '2' }] }))
    const r = await createHttpApi(() => 't').tradingHalt({ ref: 'r', reason: 'x', group: '1', scope: 'all', confirm: 'HALT-ALL' }, o)
    expect(r).toMatchObject({ replayed: true, derived_request_id: 'adm-1', audit_degraded: true })
    expect(r.results[0]?.attempts).toBe('1')
  })
})

describe('http：错误信封与取消', () => {
  it('信封带 reason 与 data（原样），retry_after_ms 保持字符串', async () => {
    const data = [{ group: '1', intent_id: 'i', outcome: 'pending', reason: 'not_sent', attempts: '1', elapsed_ms: '1' }]
    stub(() => json(503, { err_code: 9001, err_msg: 'm', retry: 'RETRY_BACKOFF', retry_after_ms: '1000', request_id: 'r', reason: 'all_unreachable', data }))
    const e = await createHttpApi(() => 't').freezeUser('1', { ref: 'r', reason: 'x' }, o).catch((x: unknown) => x)
    expect(e).toBeInstanceOf(ApiError)
    expect(e).toMatchObject({ errCode: 9001, reason: 'all_unreachable', retryAfterMs: '1000', data })
  })
  it('非数组 data、非字符串 reason 被忽略', async () => {
    stub(() => json(409, { err_code: 6003, err_msg: 'm', data: 'x', reason: 5 }))
    const e = (await createHttpApi(() => 't').freezeUser('1', { ref: 'r', reason: 'x' }, o).catch((x: unknown) => x)) as ApiError
    expect(e.data).toBeUndefined()
    expect(e.reason).toBeUndefined()
  })
  it('取消：AbortError 透传，不变成 UnreachableError（请求前与读体时）', async () => {
    const c = new AbortController()
    vi.stubGlobal('fetch', async (_u: string, init: RequestInit) => {
      if (init.signal?.aborted) throw new DOMException('aborted', 'AbortError')
      return json(200, {})
    })
    c.abort()
    const e = await createHttpApi(() => 't').state(c.signal).catch((x: unknown) => x)
    expect(e).not.toBeInstanceOf(UnreachableError)
    expect((e as DOMException).name).toBe('AbortError')
    // 读体时被取消
    const c2 = new AbortController()
    vi.stubGlobal('fetch', async () => ({ ok: true, status: 200, json: async () => { c2.abort(); throw new DOMException('aborted', 'AbortError') } }) as unknown as Response)
    const e2 = await requestJson('GET', '/x', {}, undefined, c2.signal).catch((x: unknown) => x)
    expect((e2 as DOMException).name).toBe('AbortError')
  })
  it('写请求的取消也透传', async () => {
    const c = new AbortController()
    c.abort()
    vi.stubGlobal('fetch', async () => {
      throw new DOMException('aborted', 'AbortError')
    })
    const e = await createHttpApi(() => 't').serviceOpen({ ref: 'r', reason: 'x', group: '1' }, { idempotencyKey: 'k', signal: c.signal }).catch((x: unknown) => x)
    expect((e as DOMException).name).toBe('AbortError')
  })
})

describe('http：读口', () => {
  it('riskFund／reconcile／intents 路径与形状', async () => {
    const f = stub(() => json(200, { groups: [] }))
    const a = createHttpApi(() => 't')
    await a.riskFund()
    expect(call(f)[0]).toBe('/api/pri/v1/admin/risk/fund')
    expect(call(f)[1].method).toBe('GET')
    expect((call(f)[1].headers as Record<string, string>)['Idempotency-Key']).toBeUndefined()
    stub(() => json(200, { user: '4/2', frozen: false, consistent: true, accounts: [] }))
    const f2 = stub(() => json(200, { user: '4/2', frozen: false, consistent: true, accounts: [] }))
    await createHttpApi(() => 't').reconcile('4/2')
    expect(call(f2)[0]).toBe('/api/pri/v1/admin/users/4%2F2/reconcile')
    stub(() => json(200, { nope: 1 }))
    await expect(createHttpApi(() => 't').riskFund()).rejects.toBeInstanceOf(BadResponseError)
  })
  it('intents：只拼非空的已知过滤项；游标与 limit 保持字符串', async () => {
    const f = stub(() => json(200, { audit_degraded: false, items: [], next_cursor: '' }))
    const a = createHttpApi(() => 't')
    await a.intents()
    expect(call(f)[0]).toBe('/api/pri/v1/admin/intents')
    await a.intents({ operator: 'kim', state: 'pending', limit: '25', cursor: 'cur:abc', resource: '' })
    const u = new URL(call(f, 1)[0], 'http://x')
    expect(u.pathname).toBe('/api/pri/v1/admin/intents')
    expect(Object.fromEntries(u.searchParams)).toEqual({ operator: 'kim', state: 'pending', limit: '25', cursor: 'cur:abc' })
    await a.intents({ intent_id: 'i', derived_request_id: 'd', idempotency_key: 'k' })
    expect(Array.from(new URL(call(f, 2)[0], 'http://x').searchParams.keys()).sort()).toEqual(['derived_request_id', 'idempotency_key', 'intent_id'])
    stub(() => json(200, { items: [] }))
    await expect(createHttpApi(() => 't').intents()).rejects.toBeInstanceOf(BadResponseError)
  })
  it('whoami：source 为任意字符串（iam）不打断登录', async () => {
    stub(() => json(200, { operator: 'a', roles: [], permissions: [], source_restricted: false, source: 'iam', features: [] }))
    expect(await createHttpApi(() => 't').whoami()).toMatchObject({ source: 'iam', features: [] })
  })
  it('whoami：features 为 {id, tier}[]，不认识的档位按 none', async () => {
    const body = { operator: 'a', roles: [], permissions: [], source_restricted: false, source: 'file' }
    stub(() => json(200, { ...body, features: [{ id: 'base', tier: 'read' }, { id: 'trade.stop', tier: 'write' }, { id: 'x', tier: 'admin' }] }))
    expect(await createHttpApi(() => 't').whoami()).toMatchObject({
      features: [{ id: 'base', tier: 'read' }, { id: 'trade.stop', tier: 'write' }, { id: 'x', tier: 'none' }],
      source: 'file',
    })
  })
  it('whoami：缺 features、features 形状不对、source 缺失或不是字符串都按异常响应', async () => {
    const body = { operator: 'a', roles: [], permissions: [], source_restricted: false }
    for (const b of [
      { ...body, source: 'file' },
      { ...body, source: 'file', features: { x: 'y' } },
      { ...body, source: 'file', features: [{ id: 1, tier: 'read' }] },
      { ...body, features: [] }, // 缺 source
      { ...body, source: 7, features: [] },
    ]) {
      stub(() => json(200, b))
      await expect(createHttpApi(() => 't').whoami()).rejects.toBeInstanceOf(BadResponseError)
    }
  })
})
