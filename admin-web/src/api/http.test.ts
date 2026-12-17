import { afterEach, describe, expect, it, vi } from 'vitest'
import { ApiError, BadResponseError, UnreachableError } from './client.ts'
import { createHttpApi } from './http.ts'

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })
}
const env = { err_code: 2013, err_msg: 'authentication failed', retry: 'RETRY_NEVER', retry_after_ms: '250', request_id: 'rq' }

afterEach(() => vi.unstubAllGlobals())

describe('http api', () => {
  it('使用已发布的撮合新增路由，拒绝不匹配或未知的排队回执', async () => {
    const payload = { instance: 7, instrument_id: 12, confirm: 'AVAX_USDT:12', ref: 'INC-42', reason: '核对撮合' }
    const receipt = { replayed: false, action: 'matcher_add', result: 'applied', derived_request_id: 'adm-1', ref: payload.ref, event_recorded: false, matcher: { instance: '7', instrument_id: '12', outcome: 'queued', message: 'queued' } }
    const fetch = vi.fn()
      .mockResolvedValueOnce(json(200, receipt))
      .mockResolvedValueOnce(json(200, { ...receipt, matcher: { ...receipt.matcher, instrument_id: '1' } }))
      .mockResolvedValueOnce(json(200, { ...receipt, matcher: { ...receipt.matcher, outcome: 'done' } }))
      .mockResolvedValueOnce(json(200, { ...receipt, derived_request_id: '' }))
      .mockResolvedValueOnce(json(200, { ...receipt, ref: 'another-ticket' }))
    vi.stubGlobal('fetch', fetch)
    const api = createHttpApi(() => 'ops')
    const opts = { idempotencyKey: 'resend-key' }
    await expect(api.addMatcherInstrument(payload, opts)).resolves.toEqual(receipt)
    expect(fetch).toHaveBeenNthCalledWith(1, '/api/pri/v1/admin/matcher/instruments', expect.objectContaining({
      body: JSON.stringify(payload), method: 'POST', headers: expect.objectContaining({ 'Idempotency-Key': 'resend-key' }),
    }))
    await expect(api.addMatcherInstrument(payload, opts)).rejects.toBeInstanceOf(BadResponseError)
    await expect(api.addMatcherInstrument(payload, opts)).rejects.toBeInstanceOf(BadResponseError)
    await expect(api.addMatcherInstrument(payload, opts)).rejects.toBeInstanceOf(BadResponseError)
    await expect(api.addMatcherInstrument(payload, opts)).rejects.toBeInstanceOf(BadResponseError)
  })

  it('带 Bearer、基路径 /api/pri/v1/admin、no-store、不带 cookie；令牌不进 URL', async () => {
    const f = vi.fn(async () => json(200, { operator: 'a', roles: ['r'], permissions: ['state.read'], features: [{ id: 'base', tier: 'read' }], source_restricted: true, source: 'file' }))
    vi.stubGlobal('fetch', f)
    const w = await createHttpApi(() => 'SECRET').whoami()
    expect(w).toEqual({ operator: 'a', roles: ['r'], permissions: ['state.read'], features: [{ id: 'base', tier: 'read' }], source_restricted: true, source: 'file' })
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pri/v1/admin/whoami')
    expect(url).not.toContain('SECRET')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
    expect(init.cache).toBe('no-store')
    expect(init.credentials).toBe('same-origin')
  })

  it('无令牌时不带 Authorization；source_restricted 缺省为 false', async () => {
    const f = vi.fn(async () => json(200, { operator: 'a', roles: [], permissions: [], features: [], source: 'file' }))
    vi.stubGlobal('fetch', f)
    const w = await createHttpApi(() => null, '/x').whoami()
    expect(w.source_restricted).toBe(false)
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/x/whoami')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
  })

  it('非 2xx 的错误信封解析为 ApiError，retry_after_ms 保持字符串', async () => {
    vi.stubGlobal('fetch', async () => json(401, env))
    const e = await createHttpApi(() => 't').whoami().catch((x: unknown) => x)
    expect(e).toBeInstanceOf(ApiError)
    expect(e).toMatchObject({ status: 401, errCode: 2013, errMsg: 'authentication failed', retry: 'RETRY_NEVER', retryAfterMs: '250', requestId: 'rq' })
  })

  it('信封缺可选字段时给默认值', async () => {
    vi.stubGlobal('fetch', async () => json(500, { err_code: 9, err_msg: 'x' }))
    const e = await createHttpApi(() => 't').state().catch((x: unknown) => x)
    expect(e).toMatchObject({ retry: '', retryAfterMs: '0', requestId: '' })
  })

  it.each([
    ['HTML 体', () => new Response('<html>502</html>', { status: 502 })],
    ['JSON 但不是信封', () => json(500, { oops: true })],
    ['数组体', () => json(500, [])],
  ])('非信封错误体：%s → BadResponseError', async (_n, mk) => {
    vi.stubGlobal('fetch', async () => mk())
    const e = await createHttpApi(() => 't').whoami().catch((x: unknown) => x)
    expect(e).toBeInstanceOf(BadResponseError)
    expect((e as BadResponseError).status).toBeGreaterThanOrEqual(500)
  })

  it('2xx 但不是 JSON 或形状不对 → BadResponseError', async () => {
    vi.stubGlobal('fetch', async () => new Response('ok', { status: 200 }))
    await expect(createHttpApi(() => 't').whoami()).rejects.toBeInstanceOf(BadResponseError)
    vi.stubGlobal('fetch', async () => json(200, { operator: 1 }))
    await expect(createHttpApi(() => 't').whoami()).rejects.toBeInstanceOf(BadResponseError)
    vi.stubGlobal('fetch', async () => json(200, { audit_degraded: 'no' }))
    await expect(createHttpApi(() => 't').state()).rejects.toBeInstanceOf(BadResponseError)
  })

  it('网络失败 → UnreachableError', async () => {
    vi.stubGlobal('fetch', async () => {
      throw new TypeError('failed')
    })
    await expect(createHttpApi(() => 't').state()).rejects.toBeInstanceOf(UnreachableError)
  })

  it('state 原样返回字符串字段', async () => {
    const body = { audit_degraded: false, groups: [{ group: '1', status: 'ok', applied_seq: '9007199254740993' }], pending: [] }
    vi.stubGlobal('fetch', async () => json(200, body))
    const s = await createHttpApi(() => 't').state()
    expect(s.groups[0]?.applied_seq).toBe('9007199254740993')
  })
})

it('提交管理员动态码并为退出携带当前会话的 CSRF 令牌', async () => {
  const f = vi.fn().mockResolvedValueOnce(json(200, {})).mockResolvedValueOnce(json(200, {}))
  vi.stubGlobal('fetch', f)
  const api = createHttpApi(() => null)
  await api.signIn('ops', 'test-password', false, '654321')
  expect(JSON.parse(f.mock.calls[0]![1].body).code).toBe('654321')
  vi.spyOn(document, 'cookie', 'get').mockReturnValue('__Host-admin-csrf=abc')
  try {
    await api.signOut()
    expect(f.mock.calls[1]![1].headers['X-CSRF-Token']).toBe('abc')
  } finally {
    vi.restoreAllMocks()
  }
})
