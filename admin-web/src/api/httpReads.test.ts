import { afterEach, describe, expect, it, vi } from 'vitest'
import { BadResponseError } from './client.ts'
import { createHttpApi } from './http.ts'

afterEach(() => vi.unstubAllGlobals())
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
const stub = (status: number, body: unknown) => {
  const f = vi.fn(async () => json(status, body))
  vi.stubGlobal('fetch', f)
  return f
}
const urlOf = (f: ReturnType<typeof vi.fn>) => (f.mock.calls[0] as unknown as [string, RequestInit])[0]

describe('http：风控与账户服务读口', () => {
  it('风控四口：路径与查询（group、分页）；具名状态原样，不是错误', async () => {
    const f = stub(200, { group: '1', status: 'not_supported' })
    const api = createHttpApi(() => 'T')
    expect((await api.riskMarkPrices('1')).status).toBe('not_supported')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/risk/mark-prices?group=1')
    f.mockClear()
    await api.riskLiquidations('2', { limit: '50', cursor: 'c3' })
    expect(urlOf(f)).toBe('/api/pri/v1/admin/risk/liquidations?group=2&limit=50&cursor=c3')
    f.mockClear()
    await api.riskFundingResidual('1')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/risk/funding-residue?group=1')
    f.mockClear()
    await api.riskStuckReservations('1')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/risk/stuck-reservations?group=1')
  })

  it('账户服务读口：路径；行里的大数字符串原样保留', async () => {
    const f = stub(200, { account: '9004', status: 'ok', balances: [{ asset: 'USDT', available: '9007199254740993123', scale: 6 }] })
    const api = createHttpApi(() => 'T')
    expect((await api.getAccountBalances('9004')).balances?.[0]?.['available']).toBe('9007199254740993123')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/accounts/9004/balances')
    f.mockClear()
    await api.getAccount('9004')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/accounts/9004')
    f.mockClear()
    stub(200, { status: 'ok', items: [] })
    const g = stub(200, { status: 'ok', items: [] })
    await api.listFundRequests({ cursor: 'c3' })
    expect(urlOf(g)).toBe('/api/pri/v1/admin/funds/requests?cursor=c3')
    g.mockClear()
    await api.listSystemAccounts()
    expect(urlOf(g)).toBe('/api/pri/v1/admin/system-accounts')
  })

  it('强平重试：POST 带幂等键与体（instrument 是字符串）', async () => {
    const f = stub(200, { replayed: false, derived_request_id: 'adm-1', ref: 'R', audit_degraded: false, results: [] })
    await createHttpApi(() => 'T').retryLiquidation('9002', { group: '1', instrument: '0', ref: 'R', reason: 'x' }, { idempotencyKey: 'k1' })
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pri/v1/admin/accounts/9002/liquidation/retry')
    expect(init.method).toBe('POST')
    expect((init.headers as Record<string, string>)['Idempotency-Key']).toBe('k1')
    expect(JSON.parse(init.body as string)).toEqual({ group: '1', instrument: '0', ref: 'R', reason: 'x' })
  })

  it('出错：形状不对 → BadResponseError', async () => {
    stub(200, { items: [] })
    await expect(createHttpApi(() => 'T').riskMarkPrices('1')).rejects.toBeInstanceOf(BadResponseError)
    stub(200, { status: 'ok' })
    await expect(createHttpApi(() => 'T').getAccount('9')).rejects.toBeInstanceOf(BadResponseError)
  })

  it('持仓量汇总：路径无查询；long／short 大数字符串原样保留；具名状态不是错误', async () => {
    const body = { status: 'ok', groups: [{ group: '1', status: 'ok', items: [] }], totals: [{ instrument: '7', long: '90071992547409930001', short: '0.50', scale: '7', groups: '1' }], partial: false }
    const f = stub(200, body)
    const api = createHttpApi(() => 'T')
    const r = await api.getOpenInterest()
    expect(urlOf(f)).toBe('/api/pri/v1/admin/stats/open-interest')
    expect(r.totals[0]?.long).toBe('90071992547409930001')
    stub(200, { status: 'not_supported', groups: [], totals: [], partial: true })
    expect((await api.getOpenInterest()).status).toBe('not_supported')
  })

  it('持仓量汇总出错：缺 partial 或 totals 不是数组 → BadResponseError', async () => {
    stub(200, { status: 'ok', groups: [], totals: [] })
    await expect(createHttpApi(() => 'T').getOpenInterest()).rejects.toBeInstanceOf(BadResponseError)
    stub(200, { status: 'ok', groups: [], totals: {}, partial: false })
    await expect(createHttpApi(() => 'T').getOpenInterest()).rejects.toBeInstanceOf(BadResponseError)
  })
})

it('分析状态使用不带查询或请求体的 GET，保留未知原因和十进制行数', async () => {
  const body = {
    reachable: false, registration_state: 'lost', member: '', checked_at: '2026-12-12T06:01:00Z',
    state: 'unavailable', reasons: ['future_reason'], rebuilding: false, has_rebuilding: false, started_at: '', build: '',
    sources: [], table_rows: {
      position_open: '9007199254740993123', position_closed: '0', position_daily: '',
      position_progress: '', position_instrument: '', position_revision: '', extension: { future: true },
    },
  }
  const f = stub(200, body)
  const controller = new AbortController()
  const result = await createHttpApi(() => 'T').getAnalyticsStatus(controller.signal)
  expect(result).toEqual(body)
  expect(urlOf(f)).toBe('/api/pri/v1/admin/analytics/status')
  expect(f.mock.calls[0]).toEqual(['/api/pri/v1/admin/analytics/status', expect.objectContaining({
    method: 'GET', signal: controller.signal,
  })])
  expect((f.mock.calls[0] as unknown as [string, RequestInit])[1].body).toBeUndefined()
  const source = {
    group: '1', state: 'healthy', incarnation: '4', checkpoint_seq: '9007199254740993123',
    rebuild_target_incarnation: '', rebuild_target_seq: '', ledger_head_seq: '', lag_seq: '', checkpoint_event_time: '',
    lag_seconds: '0', last_batch_at: '', last_error: { present: false, reason: '', at: '' },
    fee_cut: '', coverage_from: '', history_reset: { present: false, at: '', old_open_segments: '' },
  }
  const valid = { ...body, sources: [source] }
  stub(200, valid)
  await expect(createHttpApi(() => 'T').getAnalyticsStatus()).resolves.toEqual(valid)
  for (const bad of [
    { sources: {} }, { sources: [null] }, { state: 'future' }, { registration_state: 'future' }, { reasons: [3] },
    { sources: [{ ...source, state: 'future' }] },
    { sources: [{ ...source, group: 1 }] },
    { sources: [{ ...source, lag_seconds: 0 }] },
    { sources: [{ ...source, last_error: null }] },
    { sources: [{ ...source, last_error: { reason: '', at: '' } }] },
    { sources: [{ ...source, history_reset: { present: false, at: 3, old_open_segments: '' } }] },
    { sources: [{ ...source, incarnation: null }] },
    { member: null }, { rebuilding: null }, { has_rebuilding: null }, { started_at: null }, { build: null },
    { table_rows: { ...body.table_rows, position_closed: null } },
  ]) {
    stub(200, { ...body, ...bad })
    await expect(createHttpApi(() => 'T').getAnalyticsStatus()).rejects.toBeInstanceOf(BadResponseError)
  }
})

describe('http：合约更新推送状态读口', () => {
  it('端点列表与确认记录：路径（名字含斜杠按路径段编码）与 limit；形状不对＝BadResponse', async () => {
    const f = stub(200, { status: 'not_configured' })
    const api = createHttpApi(() => 'T')
    expect((await api.listInstrumentEndpoints()).status).toBe('not_configured')
    expect(urlOf(f)).toBe('/api/pri/v1/admin/instrument-endpoints')
    f.mockClear()
    stub(200, { status: 'ok', endpoint: 'riskd/group-1', items: [] })
    const g = stub(200, { status: 'ok', endpoint: 'riskd/group-1', items: [] })
    await api.listInstrumentEndpointAcks('riskd/group-1', 20)
    expect(urlOf(g)).toBe('/api/pri/v1/admin/instrument-endpoints/riskd%2Fgroup-1/acks?limit=20')
    g.mockClear()
    await api.listInstrumentEndpointAcks('riskd/group-1')
    expect(urlOf(g)).toBe('/api/pri/v1/admin/instrument-endpoints/riskd%2Fgroup-1/acks')
    stub(200, { items: [] })
    await expect(api.listInstrumentEndpoints()).rejects.toBeInstanceOf(BadResponseError)
  })
})
