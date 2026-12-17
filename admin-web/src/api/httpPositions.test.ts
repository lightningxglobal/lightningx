import { afterEach, describe, expect, it, vi } from 'vitest'
import { BadResponseError } from './client.ts'
import { createHttpApi } from './http.ts'

afterEach(() => vi.unstubAllGlobals())
const json = (status: number, body: unknown) => new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })

describe('http：持仓读口', () => {
  it('GET 路径带账户与 group 查询；响应原样（含具名状态 not_supported，不是错误）', async () => {
    const f = vi.fn(async () => json(200, { group: '1', account: '9002', status: 'not_supported' }))
    vi.stubGlobal('fetch', f)
    const r = await createHttpApi(() => 'T').getPositions('9002', '1')
    expect(r.status).toBe('not_supported')
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pri/v1/admin/accounts/9002/positions?group=1')
    expect(init.method).toBe('GET')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
  })

  it('数值字符串不经数字转换；形状不对 → BadResponseError', async () => {
    const row = { instrument: '1', qty: '9007199254740993.123456', cost_basis: '1', mark_price: '2', mark_age_ms: '3', unrealized_pnl: '-4', maintenance_margin: '5', liquidating: false }
    vi.stubGlobal('fetch', vi.fn(async () => json(200, { group: '1', account: '9002', status: 'ok', positions: [row] })))
    expect((await createHttpApi(() => 'T').getPositions('9002', '1')).positions?.[0]?.qty).toBe('9007199254740993.123456')
    vi.stubGlobal('fetch', vi.fn(async () => json(200, { status: 'ok' })))
    await expect(createHttpApi(() => 'T').getPositions('9002', '1')).rejects.toBeInstanceOf(BadResponseError)
  })
})
