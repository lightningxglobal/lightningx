import { describe, expect, it } from 'vitest'
import type { ConflictPair, RoleRow } from '../../api/iam.ts'
import { GRANTABLE_ROW_IDS, allowedTiers, conflictsOf, featureLabelKey, isHighRisk, parseSourcesText, permissionsOf, sourcesContain, sourcesProblem } from '../../api/iamRules.ts'
import { describeConflicts, iamChecks, permsOfRoleNames, type CheckCtx } from './iamChecks.ts'

const SRC = '10.0.0.0/24'
const pairs: ConflictPair[] = [{ left: ['trading.halt', 'service.close'], right: ['trading.resume'] }]
const role = (name: string, permissions: string[]): RoleRow => ({ name, kind: 'builtin', status: 'active', features: [], permissions, user_count: '0', created_at: '' })
const ctx: CheckCtx = { operator: 'me', roles: [role('stop', ['trading.halt']), role('res', ['trading.resume']), role('aud', ['audit.read'])], pairs }

describe('iamRules', () => {
  it('permissionsOf：read 授 R，write 授 R∪W，none 不授；未知功能项忽略', () => {
    expect(permissionsOf([{ id: 'user.freeze', tier: 'read' }])).toEqual(['state.read'])
    expect(permissionsOf([{ id: 'user.freeze', tier: 'write' }])).toEqual(['state.read', 'user.freeze', 'user.kyc', 'user.unfreeze'])
    expect(permissionsOf([{ id: 'audit', tier: 'read' }])).toEqual(['audit.read'])
    expect(permissionsOf([{ id: 'user.freeze', tier: 'none' }, { id: 'zzz', tier: 'write' }])).toEqual([])
  })
  it('目录 23 行（去掉 base；iam 与预留项仍列出但只有 none）；档位约束：只读项没有 write、只写项没有 read、预留与仅编译可授项只有 none', () => {
    expect(GRANTABLE_ROW_IDS).toHaveLength(23)
    expect(GRANTABLE_ROW_IDS).not.toContain('base')
    expect(allowedTiers('audit')).toEqual(['none', 'read'])
    expect(allowedTiers('reconcile.view')).toEqual(['none', 'read'])
    expect(allowedTiers('pending.cancel')).toEqual(['none', 'write'])
    expect(allowedTiers('later.read')).toEqual(['none'])
    expect(allowedTiers('mark.override')).toEqual(['none'])
    expect(allowedTiers('tier.pin')).toEqual(['none'])
    expect(allowedTiers('iam')).toEqual(['none'])
    expect(allowedTiers('trade.stop')).toEqual(['none', 'read', 'write'])
  })
  it('conflictsOf／isHighRisk／featureLabelKey', () => {
    expect(conflictsOf(['trading.halt', 'trading.resume'], pairs)).toHaveLength(1)
    expect(conflictsOf(['trading.halt'], pairs)).toHaveLength(0)
    expect(isHighRisk(['state.read'])).toBe(false)
    expect(isHighRisk(['state.read', 'audit.read'])).toBe(true)
    expect(isHighRisk(['iam.write'])).toBe(true)
    expect(isHighRisk(['iam.read'])).toBe(true)
    expect(isHighRisk(['mark.set'])).toBe(true)
    expect(featureLabelKey('trade.stop')).toBe('iam.features.trade_stop')
  })
})

describe('iamChecks：前端先挡', () => {
  it('创建管理员：名称、角色、互斥', () => {
    expect(iamChecks('createAdmin', { name: '', roles: [], sourcesText: SRC }, ctx)).toEqual(['name_required', 'roles_required'])
    expect(iamChecks('createAdmin', { name: 'Bad', roles: ['aud'], sourcesText: SRC }, ctx)).toEqual(['name_invalid'])
    expect(iamChecks('createAdmin', { name: 'ok.name', roles: ['aud'], sourcesText: SRC }, ctx)).toEqual([])
    expect(iamChecks('createAdmin', { name: 'ok.name', roles: ['stop', 'res'], sourcesText: SRC }, ctx)).toEqual(['roles_conflict'])
    expect(iamChecks('createAdmin', { name: 'ok.name', roles: 'x', sourcesText: SRC }, ctx)).toEqual(['roles_required'])
  })
  it('改自己：改角色、停用、启用都挡', () => {
    expect(iamChecks('setAdminRoles', { name: 'me', roles: ['aud'], origRoles: ['stop'], sourcesText: SRC }, ctx)).toEqual(['self_change'])
    // 自己只改来源名单：角色不变就放行
    expect(iamChecks('setAdminRoles', { name: 'me', roles: ['aud'], origRoles: ['aud'], sourcesText: SRC }, ctx)).toEqual([])
    expect(iamChecks('setAdminRoles', { name: 'other', roles: ['aud'], sourcesText: SRC }, ctx)).toEqual([])
    expect(iamChecks('disableAdmin', { name: 'me' }, ctx)).toEqual(['self_change'])
    expect(iamChecks('enableAdmin', { name: 'me' }, ctx)).toEqual(['self_change'])
    expect(iamChecks('disableAdmin', { name: 'x.y' }, ctx)).toEqual([])
  })
  it('角色：名称与档位互斥', () => {
    expect(iamChecks('createRole', { name: '', features: [] }, ctx)).toEqual(['name_required', 'features_required'])
    expect(iamChecks('createRole', { name: 'a b', features: [] }, ctx)).toEqual(['name_invalid', 'features_required'])
    const both = [{ id: 'trade.stop', tier: 'write' }, { id: 'trade.resume', tier: 'write' }]
    expect(iamChecks('createRole', { name: 'ok.role', features: both }, { ...ctx, pairs: [{ left: ['trading.halt'], right: ['trading.resume'] }] })).toEqual(['features_conflict'])
    expect(iamChecks('updateRole', { name: 'ok.role', features: [] }, ctx)).toEqual(['features_required'])
    expect(iamChecks('updateRole', { name: 'ok.role', features: [{ id: 'audit', tier: 'read' }] }, ctx)).toEqual([])
  })
  it('来源名单：必填、格式、/0、主机位、条数', () => {
    const p = (t: string) => sourcesProblem(parseSourcesText(t))
    expect(p('')).toBe('sources_required')
    expect(p('  \n\n')).toBe('sources_required')
    for (const ok of ['10.0.0.1', '10.0.0.0/24', '::1', '2001:db8::/32', '0.0.0.1/32']) expect(p(ok), ok).toBe('')
    for (const bad of ['10.0.0.0/0', '::/0', '10.0.0.1/24', '10.0.0.256', '10.0.0/24', 'abc', '10.0.0.1/33', '10.0.0.1/x', '01.0.0.1', '1:2:3']) expect(p(bad), bad).toBe('sources_invalid')
    expect(p(Array.from({ length: 20 }, (_v, i) => `10.0.${i}.1`).join('\n'))).toBe('')
    expect(p(Array.from({ length: 21 }, (_v, i) => `10.0.${i}.1`).join('\n'))).toBe('sources_invalid')
    expect(sourcesContain(['10.0.0.0/24'], '10.0.0.77')).toBe(true)
    expect(sourcesContain(['10.0.1.0/24'], '10.0.0.77')).toBe(false)
  })
  it('describeConflicts 只列所选里真有的权限', () => {
    expect(describeConflicts(['trading.halt', 'trading.resume'], pairs)).toBe('[trading.halt] ⊥ [trading.resume]')
    expect(permsOfRoleNames(['stop', 'zzz'], ctx.roles)).toEqual(['trading.halt'])
  })
})
