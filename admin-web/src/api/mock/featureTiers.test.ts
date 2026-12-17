import { describe, expect, it } from 'vitest'
import { whoamiFor } from './fixtures.ts'
import { featureTiers } from './featureTiers.ts'
import { ROLE_NAMES } from '../generated/perms.ts'
import type { FeatureTier } from '../generated/features.ts'

// 后端 FeatureTiers 的前端 mock：目录顺序全列（含 none），多角色取最大档位（none < read < write）。
// 期望值全部按 features.go 的 roleFeatures 声明表手算，不从生成物推导。
const ORDER = [
  'base', 'trade.stop', 'trade.resume', 'settlement', 'mark', 'mark.override', 'account.restrict', 'position.close', 'tier.pin', 'instrument.manage', 'instrument.endpoints', 'user.freeze', 'funds.adjust',
  'funds.release', 'funds.close', 'risk.view', 'reconcile.view', 'sysacct', 'pending.cancel', 'audit', 'iam', 'later.read', 'admission', 'admission.account', 'matcher',
]

// 手算期望：只写非 none 的项（base 全员 read）。
function expected(nonNone: Record<string, FeatureTier>) {
  const all: Record<string, FeatureTier> = { base: 'read', ...nonNone }
  return ORDER.map((id) => ({ id, tier: all[id] ?? 'none' }))
}

describe('mock whoami.features', () => {
  const single: [string, Record<string, FeatureTier>][] = [
    ['emergency-stopper', { 'trade.stop': 'write', 'pending.cancel': 'write' }],
    ['resumer', { 'trade.resume': 'write', 'pending.cancel': 'write' }],
    ['adjuster', { 'funds.adjust': 'write', 'pending.cancel': 'write' }],
    ['account-admin', { 'account.restrict': 'write', 'user.freeze': 'write', 'pending.cancel': 'write' }],
    ['restricted-releaser', { 'funds.release': 'write', 'pending.cancel': 'write' }],
    ['funds-closer', { 'funds.close': 'write' }], // 没有 pending.cancel
    ['mark-operator', { mark: 'write', 'pending.cancel': 'write' }],
    ['settler', { settlement: 'write', 'pending.cancel': 'write' }],
    ['mark-overrider', { 'mark.override': 'write' }],
    ['risk-reader', { 'risk.view': 'read' }], // read 档：只有 risk.view
    ['auditor', { audit: 'read' }],
    ['system-account-operator', { sysacct: 'write' }],
    ['iam-reader', { iam: 'read' }],
    ['tier-pinner', { 'tier.pin': 'write', 'risk.view': 'read', 'pending.cancel': 'write' }],
    ['instrument-admin', { 'instrument.manage': 'write', 'instrument.endpoints': 'write', 'pending.cancel': 'write' }],
    ['position-closer', { 'position.close': 'write', 'risk.view': 'read', 'pending.cancel': 'write' }],
    ['super-admin', {
      admission: 'write', 'admission.account': 'write', matcher: 'write',
      'trade.stop': 'write', 'trade.resume': 'write', settlement: 'write', mark: 'write', 'mark.override': 'write',
      'account.restrict': 'write', 'position.close': 'write', 'tier.pin': 'write', 'instrument.manage': 'write', 'instrument.endpoints': 'write', 'user.freeze': 'write', 'funds.adjust': 'write', 'funds.release': 'write', 'funds.close': 'write',
      'risk.view': 'read', 'reconcile.view': 'read', sysacct: 'write', 'pending.cancel': 'write', audit: 'read', iam: 'write',
    }], // 全部功能项取最高档；risk.view／audit 只能 read
  ]
  it('17 个编译角色逐个与手算期望一致', () => {
    expect(single).toHaveLength(17)
    expect(single.map(([r]) => r).sort()).toEqual([...ROLE_NAMES].sort())
    for (const [role, want] of single) expect(featureTiers([role]), role).toEqual(expected(want))
  })

  it('多角色叠加取最大档位', () => {
    // 停盘＋恢复：两个 write 并列，pending.cancel 两边都 write
    expect(featureTiers(['emergency-stopper', 'resumer'])).toEqual(expected({ 'trade.stop': 'write', 'trade.resume': 'write', 'pending.cancel': 'write' }))
    // 只读 risk-reader＋写角色 emergency-stopper：pending.cancel 是 write（取最大，不是最小的 none）
    expect(featureTiers(['risk-reader', 'emergency-stopper'])).toEqual(expected({ 'risk.view': 'read', 'trade.stop': 'write', 'pending.cancel': 'write' }))
    // 两个 read 角色
    expect(featureTiers(['risk-reader', 'auditor'])).toEqual(expected({ 'risk.view': 'read', audit: 'read' }))
    // 三个角色，其中 funds-closer 没有 pending.cancel、settler 有
    expect(featureTiers(['auditor', 'funds-closer', 'settler'])).toEqual(
      expected({ audit: 'read', 'funds.close': 'write', settlement: 'write', 'pending.cancel': 'write' }),
    )
  })

  it('与角色顺序无关；未知角色不贡献档位；总是 25 项含 none', () => {
    expect(featureTiers(['resumer', 'risk-reader'])).toEqual(featureTiers(['risk-reader', 'resumer']))
    expect(featureTiers(['nope'])).toEqual(ORDER.map((id) => ({ id, tier: 'none' })))
    expect(featureTiers([])).toHaveLength(25)
    expect(featureTiers(['risk-reader']).filter((f) => f.tier === 'none')).toHaveLength(ORDER.length - 2)
  })

  it('whoamiFor：features 随角色走、source 恒为 file；权限仍保留', () => {
    const w = whoamiFor(['emergency-stopper', 'risk-reader'])
    expect(w.features).toEqual(featureTiers(['emergency-stopper', 'risk-reader']))
    expect(w.source).toBe('file')
    expect(w.permissions).toContain('risk.read')
    expect(w.permissions).toContain('trading.halt')
  })
})
