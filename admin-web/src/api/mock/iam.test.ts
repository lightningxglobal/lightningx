import { describe, expect, it } from 'vitest'
import { ApiError } from '../client.ts'
import { AUDIT_BUSINESSES, ERR_IAM_RULE } from '../iam.ts'
import { createMockIamApi } from './iam.ts'

const SUPER = 'mock:super-admin'
const mk = (token: string, scenario = 'normal') => createMockIamApi(() => token, scenario)
const o = (k: string) => ({ idempotencyKey: k })
async function code(p: Promise<unknown>): Promise<number | string> {
  try {
    await p
    return 'ok'
  } catch (e) {
    return e instanceof ApiError ? e.errCode : 'other'
  }
}
async function reason(p: Promise<unknown>): Promise<string | undefined> {
  try {
    await p
  } catch (e) {
    return e instanceof ApiError ? e.reason : undefined
  }
  return undefined
}
const body = (extra: object = {}) => ({ ref: 'INC-1', reason: 'r', ...extra })

describe('mock IAM：管理员', () => {
  it('列表含 8–12 个管理员（含已停用）；创建后出现在列表，令牌只在回执里一次，再读不到', async () => {
    const api = mk(SUPER)
    const before = (await api.admins()).items
    expect(before.length).toBeGreaterThanOrEqual(8)
    expect(before.length).toBeLessThanOrEqual(12)
    expect(before.some((a) => a.status === 'disabled')).toBe(true)
    const r = await api.createAdmin({ name: 'new.one', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: 'n', ...body() }, o('k1'))
    expect(r.password).toMatch(/^adm_[0-9a-f]{64}$/)
    expect(r.token_issued).toBe(true)
    const after = await api.admins()
    expect(after.items.find((a) => a.name === 'new.one')?.status).toBe('enabled')
    expect(JSON.stringify(after)).not.toContain(r.password as string)
    // 同键重放：不再给令牌
    const again = await api.createAdmin({ name: 'new.one', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: 'n', ...body() }, o('k1'))
    expect(again.replayed).toBe(true)
    expect(again.password).toBeUndefined()
    expect(again.token_shown_before).toBe(true)
    // 审计里也没有令牌
    const log = await api.auditRecords({ business: 'iam', limit: '200' })
    expect(JSON.stringify(log)).not.toContain(r.password as string)
    expect(log.items[0]?.action).toBe('iam.createAdmin')
  })

  it('同键异体 6002；名字重复 6014 name_taken；互斥角色 6014 exclusion_violation；格式错 422', async () => {
    const api = mk(SUPER)
    await api.createAdmin({ name: 'dup.a', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k1'))
    expect(await code(api.createAdmin({ name: 'dup.b', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k1')))).toBe(6002)
    const taken = api.createAdmin({ name: 'dup.a', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k2'))
    expect(await code(taken)).toBe(ERR_IAM_RULE)
    expect(await reason(api.createAdmin({ name: 'dup.a', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k3')))).toBe('name_taken')
    expect(await reason(api.createAdmin({ name: 'mix', roles: ['emergency-stopper', 'resumer'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k4')))).toBe('exclusion_violation')
    expect(await reason(api.createAdmin({ name: 'nosrc', roles: ['auditor'], allowed_sources: [], note: '', ...body() }, o('s1')))).toBe('sources_required')
    for (const [i, bad] of [['10.0.0.0/0'], ['10.0.0.1/24'], ['nope'], Array.from({ length: 21 }, (_v, n) => `10.0.${n}.1`)].entries()) {
      expect(await reason(api.createAdmin({ name: 'badsrc', roles: ['auditor'], allowed_sources: bad ?? [], note: '', ...body() }, o(`s2${i}`))), String(bad)).toBe('sources_invalid')
    }
    expect(await code(api.createAdmin({ name: 'Bad Name', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k5')))).toBe(1001)
    expect(await code(api.createAdmin({ name: 'noroles', roles: [], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k6')))).toBe(1001)
    expect(await code(api.createAdmin({ name: 'ghost', roles: ['nope'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k7')))).toBe(1001)
  })

  it('超管叠加业务写角色不违反互斥（豁免），其余角色仍互斥；静态文件管理员只读（file_managed，含自己）', async () => {
    const api = mk(SUPER)
    const sup2 = await api.createAdmin({ name: 'sup2', roles: ['super-admin', 'adjuster', 'mark-overrider'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('a'))
    expect(sup2.admin?.roles).toContain('adjuster')
    expect(await reason(api.createAdmin({ name: 'adj2', roles: ['adjuster', 'mark-overrider'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('a2')))).toBe('exclusion_violation')
    expect(await reason(api.disableAdmin('mock-super-admin', body(), o('b')))).toBe('file_managed')
    expect(await reason(api.setAdminRoles('mock-super-admin', { roles: ['auditor'], ...body() }, o('c')))).toBe('file_managed')
    expect(await reason(api.disableAdmin('mock-account-admin', body(), o('d')))).toBe('file_managed')
    expect(await code(api.setAdminRoles('alice.ops', body(), o('d2')))).toBe(1001)
    expect(await code(api.disableAdmin('nobody', body(), o('e')))).toBe(1017)
  })

  it('停用／启用／改角色：状态变化并写审计；创建超管记高危', async () => {
    const api = mk(SUPER)
    await api.disableAdmin('alice.ops', body(), o('1'))
    expect((await api.admins()).items.find((a) => a.name === 'alice.ops')?.status).toBe('disabled')
    await api.enableAdmin('alice.ops', body(), o('2'))
    expect((await api.admins()).items.find((a) => a.name === 'alice.ops')?.status).toBe('enabled')
    const r = await api.setAdminRoles('alice.ops', { roles: ['risk-reader'], allowed_sources: ['192.168.1.0/24'], ...body() }, o('3'))
    expect(r.admin?.roles).toEqual(['risk-reader'])
    expect(r.admin?.allowed_sources).toEqual(['192.168.1.0/24'])
    const sup = await api.createAdmin({ name: 'sup.two', roles: ['super-admin'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('4'))
    expect(sup.high_risk).toBe(true)
    const log = await api.auditRecords({ business: 'iam', limit: '200' })
    expect(log.items.slice(0, 5).every((x) => x.high_risk === true || x.high_risk === undefined)).toBe(true)
    expect(log.items.some((x) => x.action === 'iam.disableAdmin' && x.target === 'admin:alice.ops')).toBe(true)
  })

  it('权限：没有 iam.read／iam.write 读写都 2014；令牌无效 2013', async () => {
    const n = mk('mock:account-admin')
    expect(await code(n.admins())).toBe(2014)
    expect(await code(n.createAdmin({ name: 'x.y', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k')))).toBe(2014)
    expect(await code(n.catalog())).toBe(2014)
    expect(await code(mk('mock:nonsense').admins())).toBe(2013)
  })
})

describe('mock IAM：自定义角色', () => {
  it('2 个自定义角色（没有停用角色）；创建后出现；互斥档位被拒；iam 与预留项不可选', async () => {
    const api = mk(SUPER)
    const roles = (await api.roles()).items
    expect(roles.filter((r) => r.kind === 'custom')).toHaveLength(2)
    expect(roles.some((r) => r.name === 'super-admin' && r.kind === 'builtin')).toBe(true)
    const made = await api.createRole({ name: 'my.view', features: [{ id: 'audit', tier: 'read' }, { id: 'user.freeze', tier: 'write' }], ...body() }, o('r1'))
    expect(made.high_risk).toBe(true)
    expect(made.role?.permissions).toEqual(expect.arrayContaining(['audit.read', 'user.freeze', 'user.unfreeze']))
    expect((await api.roles()).items.some((r) => r.name === 'my.view')).toBe(true)
    // 停盘与恢复同角色互斥
    expect(await reason(api.createRole({ name: 'both', features: [{ id: 'trade.stop', tier: 'write' }, { id: 'trade.resume', tier: 'write' }], ...body() }, o('r2')))).toBe('exclusion_violation')
    // 不允许的档位
    expect(await code(api.createRole({ name: 'bad1', features: [{ id: 'audit', tier: 'write' }], ...body() }, o('r3')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad2', features: [{ id: 'later.read', tier: 'read' }], ...body() }, o('r4')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad3', features: [{ id: 'nope', tier: 'read' }], ...body() }, o('r5')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad4', features: [{ id: 'iam', tier: 'read' }], ...body() }, o('r6')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad5', features: [{ id: 'mark.override', tier: 'write' }], ...body() }, o('r7')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad6', features: [{ id: 'audit', tier: 'none' }], ...body() }, o('r9')))).toBe(1001)
    expect(await code(api.createRole({ name: 'bad7', features: [], ...body() }, o('r10')))).toBe(1001)
    expect(await reason(api.createRole({ name: 'auditor', features: [{ id: 'audit', tier: 'read' }], ...body() }, o('r11')))).toBe('name_taken')
    // base 自动可看
    expect(made.role?.features[0]).toEqual({ id: 'base', tier: 'read' })
  })

  it('编辑：保存后对持有者重算，任一互斥整体拒绝；成功则更新', async () => {
    const api = mk(SUPER)
    const ok = await api.updateRole('custom-desk-view', { name: 'custom-desk-view', features: [{ id: 'risk.view', tier: 'read' }], ...body() }, o('u1'))
    expect(ok.role?.features).toEqual([{ id: 'base', tier: 'read' }, { id: 'risk.view', tier: 'read' }])
    // 给 grace.stop 再加一个与 custom-stopper 互斥的角色：直接用改角色触发——custom-stopper 持有者同时持 custom-stopper 一个角色，
    // 改成含 resume 写档的不互斥组合；这里验证「改成互斥自身」被拒
    expect(await reason(api.updateRole('custom-stopper', { name: 'custom-stopper', features: [{ id: 'trade.stop', tier: 'write' }, { id: 'trade.resume', tier: 'write' }], ...body() }, o('u2')))).toBe('exclusion_violation')
    expect(await code(api.updateRole('ghost', { name: 'ghost', features: [{ id: 'audit', tier: 'read' }], ...body() }, o('u3')))).toBe(1017)
  })
})

describe('mock IAM：审计查询', () => {
  it('全部视图 60+ 条，覆盖全部业务与全部结果（含 unknown）', async () => {
    const api = mk(SUPER)
    let cursor = ''
    const all = []
    for (let i = 0; i < 20; i++) {
      const r = await api.auditRecords({ limit: '25', ...(cursor ? { cursor } : {}) })
      all.push(...r.items)
      if (!r.has_more) break
      cursor = r.next_cursor
    }
    expect(all.length).toBeGreaterThanOrEqual(60)
    expect(new Set(all.map((x) => x.request_id)).size).toBe(all.length)
    expect(new Set(all.map((x) => x.business))).toEqual(new Set(AUDIT_BUSINESSES))
    expect(new Set(all.map((x) => x.result))).toEqual(new Set(['applied', 'failed', 'unknown', 'sent_unconfirmed']))
  })

  it('游标分页：没有总数字段；has_more 与 next_cursor 一致；翻页无重复；新写入不进入续翻', async () => {
    const api = mk(SUPER)
    const p1 = await api.auditRecords({ limit: '10' })
    expect(Object.keys(p1).sort()).toEqual(['audit_degraded', 'has_more', 'items', 'next_cursor'])
    expect(p1.has_more).toBe(true)
    expect(p1.next_cursor).not.toBe('')
    await api.createAdmin({ name: 'mid.page', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('x'))
    const p2 = await api.auditRecords({ limit: '10', cursor: p1.next_cursor })
    expect(p2.items.some((x) => p1.items.some((y) => y.request_id === x.request_id))).toBe(false)
    expect(p2.items.some((x) => x.target === 'admin:mid.page')).toBe(false)
    const last = await api.auditRecords({ limit: '200', cursor: p1.next_cursor })
    expect(last.has_more).toBe(false)
    expect(last.next_cursor).toBe('')
  })

  it('筛选：时间（ISO 字符串，左闭右开）、业务、操作员；非法值 422', async () => {
    const api = mk(SUPER)
    const biz = await api.auditRecords({ business: 'funds', limit: '200' })
    expect(biz.items.length).toBeGreaterThan(0)
    expect(biz.items.every((x) => x.business === 'funds')).toBe(true)
    const op = await api.auditRecords({ operator: 'mock-adjuster', limit: '200' })
    expect(op.items.length).toBeGreaterThan(0)
    expect(op.items.every((x) => x.operator === 'mock-adjuster')).toBe(true)
    const all = await api.auditRecords({ limit: '200' })
    const t0 = all.items[10]?.at as string
    const win = await api.auditRecords({ from: t0, to: all.items[0]?.at as string, limit: '200' })
    expect(win.items.every((x) => x.at >= t0 && x.at < (all.items[0]?.at as string))).toBe(true)
    expect(win.items.some((x) => x.at === t0)).toBe(true)
    expect(await code(api.auditRecords({ from: '2026-11-22T10:00:00.000Z', to: '2026-11-22T09:00:00.000Z' }))).toBe(1001)
    expect(await code(api.auditRecords({ from: 'garbage' }))).toBe(1001)
    expect(await code(api.auditRecords({ business: 'nope' }))).toBe(1001)
    expect(await code(api.auditRecords({ limit: '0' }))).toBe(1001)
    expect(await code(api.auditRecords({ limit: '201' }))).toBe(1001)
    expect(await code(api.auditRecords({ limit: 'x' }))).toBe(1001)
    expect(await code(api.auditRecords({ cursor: 'junk' }))).toBe(1001)
  })

  it('我的操作记录只含本人；传 operator 422；全部视图要 audit.read', async () => {
    const mine = mk('mock:emergency-stopper')
    const r = await mine.myHistory({ limit: '200' })
    expect(r.items.length).toBeGreaterThan(0)
    expect(r.items.every((x) => x.operator === 'mock-emergency-stopper')).toBe(true)
    expect(await code(mine.myHistory({ operator: 'mock-adjuster' }))).toBe(1001)
    expect(await code(mine.auditRecords({}))).toBe(2014)
    expect(await code(mk('mock:auditor').auditRecords({}))).toBe('ok')
    expect(await code(mk('mock:nonsense').myHistory({}))).toBe(2013)
  })

  it('超管自己的写出现在自己的操作记录里', async () => {
    const api = mk(SUPER)
    await api.disableAdmin('carol.fund', body({ ref: 'CASE-9' }), o('z'))
    const r = await api.myHistory({ limit: '5' })
    expect(r.items[0]).toMatchObject({ operator: 'mock-super-admin', action: 'iam.disableAdmin', target: 'admin:carol.fund', ref: 'CASE-9', result: 'applied', business: 'iam' })
  })

  it('场景：audit_degraded 带降级标志；empty 无记录；down 不可达', async () => {
    expect((await mk(SUPER, 'audit_degraded').auditRecords({})).audit_degraded).toBe(true)
    expect((await mk(SUPER).auditRecords({})).audit_degraded).toBe(false)
    const e = await mk(SUPER, 'empty').auditRecords({})
    expect(e.items).toEqual([])
    expect(e.has_more).toBe(false)
    expect(await code(mk(SUPER, 'down').auditRecords({}))).toBe('other')
  })
})

describe('mock IAM：写失败场景', () => {
  const create = (sc: string) => mk(SUPER, sc).createAdmin({ name: 'sc.one', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, { idempotencyKey: 'k' })
  it.each([
    ['write-2013', 2013],
    ['write-2014', 2014],
    ['write-3014', 3014],
    ['write-6002', 6002],
    ['write-6003', 6003],
    ['write-audit-degraded', 9001],
    ['write-unavailable', 9001],
    ['write-internal', 9001],
    ['write-down', 'other'],
  ])('%s', async (sc, expected) => {
    expect(await code(create(sc))).toBe(expected)
  })
  it('失败的创建不留下管理员', async () => {
    const api = mk(SUPER, 'write-audit-degraded')
    await code(api.createAdmin({ name: 'ghost.x', roles: ['auditor'], allowed_sources: ['10.0.0.1'], note: '', ...body() }, o('k')))
    expect((await api.admins()).items.some((a) => a.name === 'ghost.x')).toBe(false)
  })
})
