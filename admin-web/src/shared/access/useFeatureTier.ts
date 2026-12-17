import { computed, toValue, type ComputedRef, type MaybeRefOrGetter } from 'vue'
import type { FeatureTier } from '../../api/generated/features.ts'
import { useSessionStore } from '../../stores/session.ts'

// 某功能项在当前会话里的档位。只做显隐：写操作最终由后端判（被拒＝2014，会话 store 会重新拉取 whoami）。
export function useFeatureTier(featureId: MaybeRefOrGetter<string>): {
  tier: ComputedRef<FeatureTier>
  canRead: ComputedRef<boolean>
  canWrite: ComputedRef<boolean>
} {
  const session = useSessionStore()
  const tier = computed(() => session.tierOf(toValue(featureId)))
  return { tier, canRead: computed(() => tier.value !== 'none'), canWrite: computed(() => tier.value === 'write') }
}
