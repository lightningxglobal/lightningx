import { afterEach, describe, expect, it, vi } from 'vitest'
import { BadResponseError } from './client.ts'
import { auditResultOf, createHttpIamApi } from './iam.ts'

afterEach(() => vi.unstubAllGlobals())

function stub(body: unknown) {
  const f = vi.fn(async () => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } }))
  vi.stubGlobal('fetch', f)
  return f
}

const ADMIN = { name: 'a.b', source: 'iam', roles: ['auditor'], allowed_sources: ['10.0.0.1/32'], status: 'enabled', created_at: '2026-11-22T00:00:00.000Z', last_active_at: '', note: '' }
const WRITE = { replayed: false, ref: 'INC-1', audit_degraded: false, high_risk: false, token_issued: true, token_shown_before: false }

describe('IAM 读写（真实 http）', () => {
  it('创建管理员：路径、方法、令牌头、Idempotency-Key、请求体原样；令牌只在响应里', async () => {
    const f = stub({ ...WRITE, password: 'T0KEN', admin: ADMIN })
    const api = createHttpIamApi()
    const body = { name: 'a.b', roles: ['auditor'], allowed_sources: ['10.0.0.1/32'], note: '', ref: 'INC-1', reason: 'r' }
    const r = await api.createAdmin(body, { idempotencyKey: 'k1' })
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pri/v1/admin/iam/admins')
    expect(init.method).toBe('POST')
    const h = init.headers as Record<string, string>
    expect(h['Authorization']).toBeUndefined()
    expect(h['Idempotency-Key']).toBe('k1')
    expect(JSON.parse(init.body as string)).toEqual(body)
    expect(r.password).toBe('T0KEN')
    expect(r.admin?.allowed_sources).toEqual(['10.0.0.1/32'])
    await expect(api.createAdmin(body, { idempotencyKey: '' })).rejects.toBeInstanceOf(RangeError)
  })
  it('改／停用／启用／角色写：路径带转义名、方法对', async () => {
    const f = stub({ ...WRITE, admin: ADMIN })
    const api = createHttpIamApi()
    const base = { ref: 'INC-1', reason: 'r' }
    await api.setAdminRoles('a b', { roles: ['auditor'], ...base }, { idempotencyKey: 'k' })
    await api.disableAdmin('a.b', base, { idempotencyKey: 'k' })
    await api.enableAdmin('a.b', base, { idempotencyKey: 'k' })
    const calls = f.mock.calls.map((c) => [(c as unknown as [string, RequestInit])[1].method, (c as unknown as [string])[0]])
    expect(calls).toEqual([['PUT', '/api/pri/v1/admin/iam/admins/a%20b'], ['POST', '/api/pri/v1/admin/iam/admins/a.b/disable'], ['POST', '/api/pri/v1/admin/iam/admins/a.b/enable']])
    const role = { name: 'r1', kind: 'custom', status: 'active', features: [{ id: 'base', tier: 'read' }], permissions: ['state.read'], user_count: '0', created_at: '2026-11-22T00:00:00.000Z' }
    const g = stub({ ...WRITE, token_issued: false, role })
    const api2 = createHttpIamApi()
    expect((await api2.createRole({ name: 'r1', features: [], ...base }, { idempotencyKey: 'k' })).role?.name).toBe('r1')
    await api2.updateRole('r1', { name: 'r1', features: [], ...base }, { idempotencyKey: 'k' })
    expect(g.mock.calls.map((c) => [(c as unknown as [string, RequestInit])[1].method, (c as unknown as [string])[0]])).toEqual([['POST', '/api/pri/v1/admin/iam/roles'], ['PUT', '/api/pri/v1/admin/iam/roles/r1']])
  })
  it('列表与目录解析；缺 allowed_sources 的管理员行是 BadResponse', async () => {
    stub({ items: [ADMIN] })
    expect((await createHttpIamApi().admins()).items).toHaveLength(1)
    stub({ items: [{ ...ADMIN, allowed_sources: undefined }] })
    await expect(createHttpIamApi().admins()).rejects.toBeInstanceOf(BadResponseError)
    stub({ features: [], conflict_pairs: [{ left: ['a'], right: ['b'] }], compiled_roles: [] })
    expect(await createHttpIamApi().catalog()).toEqual({ conflict_pairs: [{ left: ['a'], right: ['b'] }] })
  })
})

describe('审计读口（真实 http）', () => {
  it('路径、令牌与查询参数；后端字段映射到页面字段', async () => {
    const f = stub({
      items: [{ at: '2026-11-22T10:00:00.000Z', business: 'funds', action: 'ledger.adjust', target: 'account:9001', ref: 'CHG-1', reason: 'r', result: 'applied', high_risk: true, intent_id: 'adm-1-g1', derived_request_id: 'adm-1' }],
      next_cursor: 'MTIw',
      has_more: true,
      truncated: false,
      audit_degraded: false,
    })
    const api = createHttpIamApi()
    const r = await api.myHistory({ business: 'funds', limit: '25', operator: 'ignored-if-empty', from: '' })
    const [url, init] = f.mock.calls[0] as unknown as [string, RequestInit]
    expect(url).toBe('/api/pri/v1/admin/me/history?business=funds&operator=ignored-if-empty&limit=25')
    expect((init.headers as Record<string, string>)['Authorization']).toBeUndefined()
    expect(r).toMatchObject({ has_more: true, next_cursor: 'MTIw', audit_degraded: false })
    expect(r.items[0]).toMatchObject({ operator: '', request_id: 'adm-1', result: 'applied', high_risk: true })
    await api.auditRecords({ cursor: 'MTIw' })
    expect((f.mock.calls[1] as unknown as [string])[0]).toBe('/api/pri/v1/admin/audit/records?cursor=MTIw')
  })
  it('形状不对是 BadResponse（审计与 IAM 读口一样）', async () => {
    stub({ items: 'x' })
    const api = createHttpIamApi()
    await expect(api.myHistory({})).rejects.toBeInstanceOf(BadResponseError)
    await expect(api.admins()).rejects.toBeInstanceOf(BadResponseError)
    await expect(api.roles()).rejects.toBeInstanceOf(BadResponseError)
  })
  it('result 归一：宁可未知也不显示成功', () => {
    expect(auditResultOf('applied')).toBe('applied')
    expect(auditResultOf('applied,superseded')).toBe('applied')
    expect(auditResultOf('failed,applied')).toBe('failed')
    expect(auditResultOf('cancelled')).toBe('failed')
    expect(auditResultOf('pending')).toBe('sent_unconfirmed')
    expect(auditResultOf('已发出未确认')).toBe('sent_unconfirmed')
    expect(auditResultOf('conflict')).toBe('unknown')
    expect(auditResultOf(undefined)).toBe('unknown')
  })
})
