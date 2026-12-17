<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner } from '../ui/index.ts'
import type { ReadList } from './useReadList.ts'

// 读口状态条：具名降级（不支持、无权、未知、未就绪、未配置…）与「仅显示前 N 条」；ok 时给数据时点与来源。
// who 决定「谁不支持」写风控还是账户服务；下游没提供读口时页面如实写出，不当 0、不当空。
const props = defineProps<{ list: ReadList; who: 'risk' | 'account'; testid: string }>()
const { t } = useI18n()
const s = computed(() => props.list.status.value)
const m = computed(() => props.list.meta.value)
</script>

<template>
  <p
    v-if="s === 'idle' || s === 'loading'"
    class="note"
    :data-testid="`${testid}-loading`"
  >
    {{ t('reads.loading') }}
  </p>
  <Banner
    v-else-if="s === 'forbidden' || s === 'error'"
    variant="warn"
    :data-testid="`${testid}-${s}`"
  >
    {{ t(`reads.${s}`) }}
  </Banner>
  <Banner
    v-else-if="s !== 'ok'"
    variant="warn"
    :data-testid="`${testid}-${s}`"
  >
    {{ t(`reads.${who}.${s}`, { reason: list.reason.value }) }}
  </Banner>
  <template v-else>
    <p
      class="note"
      :data-testid="`${testid}-asof`"
    >
      {{ t('reads.asOf', { asOf: m?.as_of ?? '—', source: m?.source ?? '—' }) }}
      <span v-if="m?.follower">▲ {{ t('reads.follower') }}</span>
    </p>
    <Banner
      v-if="m?.truncated"
      variant="warn"
      :data-testid="`${testid}-truncated`"
    >
      {{ t('reads.truncated', { n: m?.limit_max ?? list.rows.value.length }) }}
    </Banner>
  </template>
</template>

<style scoped>
.note {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: 13px;
}
</style>
