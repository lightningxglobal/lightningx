import type { ActionId } from '../danger/actions.ts'
import type { ConflictPair, RoleRow } from '../../api/iam.ts'
import { IAM_NAME_RE, conflictsOf, parseSourcesText, permissionsOf, sourcesProblem } from '../../api/iamRules.ts'

// 访问控制页的前端先挡：问题代码（i18n 键 iam.errors.<code>）。后端对同样的规则也会拒绝（6014），两处都有。
export type IamCheckCode = 'name_required' | 'name_invalid' | 'roles_required' | 'roles_conflict' | 'self_change' | 'features_conflict' | 'sources_required' | 'sources_invalid' | 'features_required'

export const NAME_RE = IAM_NAME_RE

export interface CheckCtx {
  // 当前登录者（whoami.operator）：自己不能停用自己、不能改自己的角色
  operator: string
  roles: readonly RoleRow[]
  pairs: readonly ConflictPair[]
}

const strings = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [])

export function permsOfRoleNames(names: readonly string[], roles: readonly RoleRow[]): string[] {
  return [...new Set(names.flatMap((n) => roles.find((r) => r.name === n)?.permissions ?? []))]
}

// 命中的互斥对写成「[a, b] ⊥ [c]」，只列所选权限里真有的那几个。
export function describeConflicts(perms: Iterable<string>, pairs: readonly ConflictPair[]): string {
  const have = new Set(perms)
  return conflictsOf(have, pairs)
    .map((p) => `[${p.left.filter((x) => have.has(x)).join(', ')}] ⊥ [${p.right.filter((x) => have.has(x)).join(', ')}]`)
    .join('；')
}

export function iamChecks(id: ActionId, payload: Record<string, unknown>, ctx: CheckCtx): IamCheckCode[] {
  const out: IamCheckCode[] = []
  const name = typeof payload['name'] === 'string' ? payload['name'] : ''
  switch (id) {
    case 'createAdmin':
    case 'setAdminRoles': {
      if (id === 'createAdmin') {
        if (name === '') out.push('name_required')
        else if (!NAME_RE.test(name)) out.push('name_invalid')
      }
      const roles = strings(payload['roles'])
      // 自己：只能改来源名单，角色须与原来一致（后端 6014 self_change）
      if (id === 'setAdminRoles' && name === ctx.operator) {
        const orig = strings(payload['origRoles'])
        if (orig.length !== roles.length || !roles.every((r) => orig.includes(r))) out.push('self_change')
      }
      const sp = sourcesProblem(parseSourcesText(typeof payload['sourcesText'] === 'string' ? payload['sourcesText'] : ''))
      if (sp !== '') out.push(sp)
      if (roles.length === 0) out.push('roles_required')
      else if (conflictsOf(permsOfRoleNames(roles, ctx.roles), ctx.pairs).length > 0) out.push('roles_conflict')
      return out
    }
    case 'disableAdmin':
    case 'enableAdmin':
      return name === ctx.operator ? ['self_change'] : []
    case 'createRole':
    case 'updateRole': {
      if (id === 'createRole') {
        if (name === '') out.push('name_required')
        else if (!NAME_RE.test(name)) out.push('name_invalid')
      }
      const feats = Array.isArray(payload['features']) ? (payload['features'] as { id: string; tier: 'none' | 'read' | 'write' }[]) : []
      if (!feats.some((f) => f.tier !== 'none' && f.id !== 'base')) out.push('features_required')
      if (conflictsOf(permissionsOf(feats), ctx.pairs).length > 0) out.push('features_conflict')
      return out
    }
    default:
      return out
  }
}
