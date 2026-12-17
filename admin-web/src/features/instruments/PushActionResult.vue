<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AdminErrorInfo } from '../../api/errors.ts'
import type { InstrumentActionResponse } from '../../api/generated/adminApi.ts'
import { Banner } from '../../shared/ui/index.ts'
import { isPushRefusal, safeText } from './pushModel.ts'

// 人工动作结果的具名呈现：成功＝说明做了什么（不下「端点已采用」的结论）；拒绝＝封闭词集合里的原因词（未知词原样带出）。
const props = defineProps<{ response?: InstrumentActionResponse | null; info?: AdminErrorInfo | null }>()
const { t } = useI18n()
const r = computed(() => props.response ?? null)
const word = computed(() => props.info?.closeData?.['reason'] ?? 'unknown')
const refusalText = computed(() =>
  isPushRefusal(word.value)
    ? t(`instruments.push.refusal.${word.value}`, { endpoints: safeText(props.info?.closeData?.['endpoints'] ?? '') })
    : t('instruments.push.refusal.other', { reason: safeText(word.value) }),
)
const inForce = computed(() => (r.value?.required_adopters_in_force === undefined ? '' : r.value.required_adopters_in_force ? t('instruments.push.yes') : t('instruments.push.no')))
</script>

<template>
  <template v-if="r">
    <Banner
      variant="info"
      data-testid="push-act-applied"
    >
      <strong>{{ t('instruments.push.result.applied') }}</strong>
      <ul class="facts">
        <li v-if="r.action === 'resubmit' && r.endpoints">
          {{ t('instruments.push.result.groupEndpoints', { names: r.endpoints.join(', ') }) }}
        </li>
        <li
          v-if="r.skipped_deregistered && r.skipped_deregistered.length > 0"
          data-testid="push-act-skipped"
        >
          {{ t('instruments.push.result.skippedDeregistered', { names: r.skipped_deregistered.join(', ') }) }}
        </li>
        <li
          v-if="r.not_forced && r.not_forced.length > 0"
          data-testid="push-act-not-forced"
        >
          {{ t('instruments.push.result.notForced', { names: r.not_forced.join(', ') }) }}
        </li>
        <li
          v-if="r.staged_cleared === true"
          data-testid="push-act-staged-cleared"
        >
          {{ t('instruments.push.result.stagedCleared', { id: r.staged_release_id ?? '?' }) }}
        </li>
        <li
          v-else-if="r.staged_cleared === false"
          data-testid="push-act-staged-none"
        >
          {{ t('instruments.push.result.stagedNone') }}
        </li>
        <li
          v-if="r.action === 'deregister'"
          data-testid="push-act-deregistered"
        >
          {{ t('instruments.push.result.deregistered', { name: r.endpoint ?? '' }) }}
          <span v-if="r.was_required">{{ t('instruments.push.result.wasRequired') }}</span>
        </li>
        <li
          v-if="inForce"
          data-testid="push-act-in-force"
        >
          {{ t('instruments.push.result.inForceNow', { v: inForce }) }}
        </li>
        <li
          v-if="r.action === 'adjudicate' && r.adjudication"
          data-testid="push-act-adjudicated"
        >
          {{ t(`instruments.push.result.adjudicated.${r.adjudication}`) }}
        </li>
      </ul>
      <small>{{ t('instruments.push.result.noClaim') }}</small>
    </Banner>
    <Banner
      v-if="!r.event_recorded"
      variant="warn"
      data-testid="push-act-event-missing"
    >
      {{ t('instruments.push.result.eventMissing') }}
    </Banner>
  </template>
  <Banner
    v-else-if="info && info.kind === 'push_action_refused'"
    variant="error"
    :data-testid="`push-act-refused-${word}`"
  >
    <strong>{{ t('instruments.push.refusal.title') }}</strong>{{ refusalText }}
  </Banner>
</template>

<style scoped>
.facts {
  margin: var(--sp-2) 0;
  padding-left: var(--sp-4);
}
</style>
