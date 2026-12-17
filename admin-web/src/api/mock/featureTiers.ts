import { FEATURE_IDS, ROLE_FEATURES, type FeatureTier } from '../generated/features.ts'
import type { Whoami } from '../types.ts'

const RANK: Readonly<Record<FeatureTier, number>> = { none: 0, read: 1, write: 2 }

// 与后端 adminapi.FeatureTiers 同一思路：目录里每个功能项都列出（含 none），按目录顺序，
// 档位取各角色声明的最大值（none < read < write）。未知角色不贡献任何档位（mock 在上游已拒绝未知角色）。
export function featureTiers(roleNames: readonly string[]): Whoami['features'] {
  return FEATURE_IDS.map((id) => {
    let best: FeatureTier = 'none'
    for (const r of roleNames) {
      const t = ROLE_FEATURES[r]?.[id] ?? 'none'
      if (RANK[t] > RANK[best]) best = t
    }
    return { id, tier: best }
  })
}
