<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { FeatureTier } from '../../api/generated/features.ts'
import AppIcon, { type IconName } from '../icons/AppIcon.vue'

defineOptions({ name: 'TierBadge' })

// 档位标记：图标＋文字，不只靠颜色。
defineProps<{ tier: FeatureTier }>()
const { t } = useI18n()
const ICON: Record<FeatureTier, IconName> = { none: 'lock', read: 'eye', write: 'swap' }
</script>

<template>
  <span
    class="tier"
    :class="`t-${tier}`"
    :data-tier="tier"
  >
    <AppIcon
      :name="ICON[tier]"
      :size="12"
    />{{ t(`tier.${tier}`) }}
  </span>
</template>

<style scoped>
.tier {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 0 6px;
  height: 20px;
  font-size: var(--fs-caption);
  border-radius: 10px;
  border: 1px solid var(--border-strong);
  color: var(--text-2);
  white-space: nowrap;
}
.t-write {
  background: var(--soft);
  color: var(--soft-text);
  border-color: transparent;
}
</style>
