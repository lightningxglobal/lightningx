import { describe, expect, it } from 'vitest'
import { NAV, accessOf, groupOf, maxTier, type NavItem } from './nav.ts'
import { FEATURE_IDS, type FeatureTier } from '../api/generated/features.ts'
import { whoamiFor } from '../api/mock/fixtures.ts'

function sess(tiers: Record<string, FeatureTier>, perms: string[] = ['state.read', 'risk.read', 'audit.read']) {
  return { tierOf: (id: string): FeatureTier => tiers[id] ?? 'none', hasAny: (p: readonly string[]) => p.length === 0 || p.some((x) => perms.includes(x)) }
}
const item = (over: Partial<NavItem>): NavItem => ({ key: 'k', icon: 'grid', path: '/k', permissions: ['state.read'], features: ['trade.stop'], ...over })

describe('accessOf', () => {
  it('maxTier：取最大档位', () => {
    expect(maxTier([])).toBe('none')
    expect(maxTier(['none', 'read'])).toBe('read')
    expect(maxTier(['read', 'write', 'none'])).toBe('write')
  })

  it('none→hidden，read→read，write→write（多个功能项取最大）', () => {
    expect(accessOf(item({}), sess({}))).toBe('hidden')
    expect(accessOf(item({}), sess({ 'trade.stop': 'read' }))).toBe('read')
    expect(accessOf(item({}), sess({ 'trade.stop': 'write' }))).toBe('write')
    expect(accessOf(item({ features: ['trade.stop', 'trade.resume'] }), sess({ 'trade.resume': 'write' }))).toBe('write')
    expect(accessOf(item({ features: ['trade.stop', 'trade.resume'] }), sess({ 'trade.stop': 'read', 'trade.resume': 'none' }))).toBe('read')
  })

  it('无功能项＝plain（恒可见）；alwaysVisible 在 none 时按 read；缺读权限一律 hidden', () => {
    expect(accessOf(item({ features: [] }), sess({}))).toBe('plain')
    expect(accessOf(item({ alwaysVisible: true }), sess({}))).toBe('read')
    expect(accessOf(item({ alwaysVisible: true }), sess({ 'trade.stop': 'write' }))).toBe('write')
    expect(accessOf(item({ features: [] }), sess({}, []))).toBe('hidden')
  })
})

describe('NAV 声明', () => {
  it('每个导航项引用的功能项都在目录里；key 与路径唯一', () => {
    const ids = new Set<string>(FEATURE_IDS)
    const items = NAV.flatMap((g) => g.items)
    for (const i of items) for (const f of i.features) expect(ids.has(f), `${i.key}:${f}`).toBe(true)
    expect(new Set(items.map((i) => i.key)).size).toBe(items.length)
    expect(new Set(items.map((i) => i.path)).size).toBe(items.length)
  })

  it('分析页分别开放风险读取和对账读取', () => {
    const group = groupOf('analytics')
    expect(group?.key).toBe('platform')
    const analytics = group!.items.find((entry) => entry.key === 'analytics')!
    expect(analytics.features).toEqual(['risk.view', 'reconcile.view'])
    expect(accessOf(analytics, sess({ 'reconcile.view': 'read' }, ['reconcile.read']))).toBe('read')
    expect(accessOf(analytics, sess({ 'reconcile.view': 'read' }, ['state.read']))).toBe('hidden')
    expect(accessOf(analytics, sess({ 'risk.view': 'read' }, ['risk.read']))).toBe('read')
    expect(accessOf(analytics, sess({}, ['risk.read']))).toBe('hidden')
    expect(accessOf(analytics, sess({ 'risk.view': 'read' }, ['state.read']))).toBe('hidden')
  })

  it('可授予的写功能项都至少落在一个页面上（reserved 的 later.read 与 base 除外）', () => {
    const used = new Set(NAV.flatMap((g) => g.items.flatMap((i) => i.features)))
    for (const f of FEATURE_IDS) if (f !== 'base' && f !== 'later.read') expect(used.has(f), f).toBe(true)
  })
})

describe('super-admin 看得到并能操作全部页面', () => {
  it('每个导航项都不是 hidden；有写功能项的页面是 write，只读功能（risk.view／audit）是 read', () => {
    const w = whoamiFor(['super-admin'])
    const tiers = Object.fromEntries(w.features.map((f) => [f.id, f.tier])) as Record<string, FeatureTier>
    const s = sess(tiers, w.permissions)
    for (const i of NAV.flatMap((g) => g.items)) {
      const a = accessOf(i, s)
      expect(a, i.key).not.toBe('hidden')
      if (i.features.length > 0) expect(a, i.key).toBe(['liquidations', 'riskFund', 'audit', 'analytics'].includes(i.key) ? 'read' : 'write')
    }
  })
})
