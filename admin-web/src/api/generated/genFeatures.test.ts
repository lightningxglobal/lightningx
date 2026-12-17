import { describe, expect, it } from 'vitest'
import { FEATURES, FEATURE_IDS, ROLE_FEATURES } from './features.ts'
import { ROLES, ROLE_NAMES } from './perms.ts'

describe('生成的功能目录', () => {
  it('25 项、顺序与后端目录一致', () => {
    expect([...FEATURE_IDS]).toEqual([
      'base', 'trade.stop', 'trade.resume', 'settlement', 'mark', 'mark.override', 'account.restrict', 'position.close', 'tier.pin', 'instrument.manage', 'instrument.endpoints', 'user.freeze', 'funds.adjust',
      'funds.release', 'funds.close', 'risk.view', 'reconcile.view', 'sysacct', 'pending.cancel', 'audit', 'iam', 'later.read', 'admission', 'admission.account', 'matcher',
    ])
    expect(Object.keys(FEATURES)).toEqual([...FEATURE_IDS])
  })

  it('17 个编译角色都有声明；声明表编译（read 授 R、write 授 R+W）等于 permissions.json 里该角色的权限', () => {
    expect(Object.keys(ROLE_FEATURES).sort()).toEqual([...ROLE_NAMES].sort())
    expect(ROLE_NAMES).toHaveLength(17)
    for (const r of ROLE_NAMES) {
      const set = new Set<string>()
      for (const [id, tier] of Object.entries(ROLE_FEATURES[r] ?? {})) {
        const f = FEATURES[id as keyof typeof FEATURES]
        if (tier === 'read' || tier === 'write') f.read.forEach((p) => set.add(p))
        if (tier === 'write') f.write.forEach((p) => set.add(p))
      }
      // super-admin 持有全部权限，包含保留项 later.read（NoGrant，没有路由）的权限，功能档位表里不声明它
      const reserved = new Set<string>(Object.values(FEATURES).filter((f) => f.noGrant).flatMap((f) => [...f.read, ...f.write]))
      const want = r === 'super-admin' ? ROLES[r].filter((p) => !reserved.has(p)) : ROLES[r]
      expect([...set].sort(), r).toEqual([...want].sort())
    }
  })
})
