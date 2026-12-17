
// 导航方案 A（docs/specs/admin-web.md §4.1）＋功能档位（docs/specs/admin-iam.md §3／§8）。
// permissions：进入页面所需的「读」权限（任一；空＝无要求），也是路由守卫的兼容检查。
// features：本页对应的功能项 id（目录见 generated/features.ts）。页面可见性与只读／可写由这些功能项的最大档位决定：
// 全 none＝已隐藏；最大 read＝只读；最大 write＝可写。空数组＝没有对应功能项，恒可见（如总览、我的操作记录）。
// alwaysVisible：有对应功能项但页面本身人人可看（待办与意图：读口是 state.read），none 时按只读显示而不隐藏。

import type { FeatureId, FeatureTier } from '../api/generated/features.ts'
import type { IconName } from '../shared/icons/AppIcon.vue'

export interface NavItem {
  key: string // 同时是路由名与 pages.<key> 的 i18n 键
  icon: IconName
  path: string
  permissions: readonly string[]
  features: readonly FeatureId[]
  alwaysVisible?: boolean
}
export interface NavGroup {
  key: string // nav.groups.<key>
  items: readonly NavItem[]
}

export const NAV: readonly NavGroup[] = [
  { key: 'overview', items: [{ key: 'overview', icon: 'grid', path: '/', permissions: ['state.read'], features: [] }] },
  {
    key: 'trading',
    items: [
      { key: 'admission', icon: 'swap', path: '/admission', permissions: ['admission.read', 'admission.account.read'], features: ['admission', 'admission.account'] },
      { key: 'tradingControl', icon: 'swap', path: '/trading', permissions: ['state.read'], features: ['trade.stop', 'trade.resume'] },
      { key: 'instruments', icon: 'scroll', path: '/instruments', permissions: ['state.read'], features: ['instrument.manage', 'instrument.endpoints'], alwaysVisible: true },
      { key: 'marketStats', icon: 'pulse', path: '/market', permissions: ['state.read'], features: [] },
    ],
  },
  {
    key: 'accounts',
    items: [
      { key: 'accounts', icon: 'users', path: '/accounts', permissions: ['state.read'], features: ['account.restrict', 'position.close', 'tier.pin', 'user.freeze'] },
      { key: 'systemAccounts', icon: 'userCog', path: '/system-accounts', permissions: ['state.read'], features: ['sysacct'] },
    ],
  },
  {
    key: 'risk',
    items: [
      { key: 'pricing', icon: 'tag', path: '/pricing', permissions: ['state.read'], features: ['mark', 'mark.override', 'settlement'] },
      { key: 'funds', icon: 'wallet', path: '/funds', permissions: ['state.read'], features: ['funds.adjust', 'funds.release', 'funds.close', 'risk.view'] },
      { key: 'liquidations', icon: 'shield', path: '/liquidations', permissions: ['risk.read'], features: ['risk.view'] },
      { key: 'riskFund', icon: 'shield', path: '/risk', permissions: ['risk.read', 'reconcile.read'], features: ['risk.view', 'reconcile.view'] },
    ],
  },
  {
    key: 'platform',
    items: [
      { key: 'analytics', icon: 'pulse', path: '/analytics', permissions: ['risk.read', 'reconcile.read'], features: ['risk.view', 'reconcile.view'] },
      { key: 'matchers', icon: 'server', path: '/matchers', permissions: ['matcher.read'], features: ['matcher'] },
      { key: 'subsystems', icon: 'server', path: '/subsystems', permissions: ['state.read'], features: [] },
      { key: 'pending', icon: 'list', path: '/pending', permissions: ['state.read'], features: ['pending.cancel'], alwaysVisible: true },
    ],
  },
  {
    key: 'audit',
    items: [
      { key: 'audit', icon: 'scroll', path: '/audit', permissions: ['audit.read'], features: ['audit'] },
      // 我的操作记录：所有角色可见，不受档位影响（admin-iam.md §8）。
      { key: 'history', icon: 'clock', path: '/history', permissions: ['state.read'], features: [] },
    ],
  },
  {
    // 访问控制：超管创建管理员、定义角色（admin-iam.md）；档位 none（没有 iam 功能项）整组隐藏。
    key: 'access',
    items: [
      { key: 'admins', icon: 'userCog', path: '/admins', permissions: ['iam.read'], features: ['iam'] },
      { key: 'roles', icon: 'shield', path: '/roles', permissions: ['iam.read'], features: ['iam'] },
    ],
  },
]

const RANK: Readonly<Record<FeatureTier, number>> = { none: 0, read: 1, write: 2 }

export function maxTier(tiers: readonly FeatureTier[]): FeatureTier {
  let best: FeatureTier = 'none'
  for (const t of tiers) if (RANK[t] > RANK[best]) best = t
  return best
}

// 页面在当前会话里的呈现：hidden＝已隐藏；plain＝无功能项、正常；read＝只读；write＝可写。
export type NavAccess = 'hidden' | 'plain' | 'read' | 'write'

export function accessOf(item: NavItem, s: { tierOf(id: string): FeatureTier; hasAny(p: readonly string[]): boolean }): NavAccess {
  if (!s.hasAny(item.permissions)) return 'hidden'
  if (item.features.length === 0) return 'plain'
  const best = maxTier(item.features.map((f) => s.tierOf(f)))
  if (best === 'none') return item.alwaysVisible ? 'read' : 'hidden'
  return best
}

export function groupOf(itemKey: string): NavGroup | undefined {
  return NAV.find((g) => g.items.some((i) => i.key === itemKey))
}
