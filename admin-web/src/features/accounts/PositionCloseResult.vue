<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { AdminErrorInfo } from '../../api/errors.ts'
import type { PositionCloseResponse } from '../../api/generated/adminApi.ts'
import { Banner } from '../../shared/ui/index.ts'

// 手工平仓结果的具名呈现：已成交量、成交均价、已实现盈亏、剩余量（剩余大于 0 或零成交时另给提示，可再次提交）、
// not_supported（非错误）、各拒绝原因。部分成交是 200，不是错误。9001 结果未知由对话框通用错误条给出（adminErrors.position_unknown）。
const props = defineProps<{ response?: PositionCloseResponse | null; info?: AdminErrorInfo | null }>()
const { t, te } = useI18n()

const reasonText = (r: string): string => (te(`accounts.positions.reasons.${r}`) ? t(`accounts.positions.reasons.${r}`) : t('accounts.positions.reasons.unknown', { reason: r }))
// 十进制字符串里有非零数字就是非零；不转数。
const nonZero = (v: string): boolean => /[1-9]/.test(v)
const d = computed(() => props.info?.closeData ?? {})
</script>

<template>
  <template v-if="response">
    <Banner
      v-if="response.result === 'not_supported'"
      variant="info"
      data-testid="close-not-supported"
    >
      {{ t('accounts.positions.result.notSupported') }}
    </Banner>
    <Banner
      v-else-if="response.outcome"
      variant="warn"
      data-testid="close-applied"
    >
      <template v-if="nonZero(response.outcome.filled_qty)">
        {{ t('accounts.positions.result.applied', { filled: response.outcome.filled_qty, avg: response.outcome.avg_price, pnl: response.outcome.realized_pnl, remaining: response.outcome.remaining_qty }) }}
      </template>
      <template v-else>
        {{ t('accounts.positions.result.zeroFill', { remaining: response.outcome.remaining_qty }) }}
      </template>
    </Banner>
    <Banner
      v-if="response.outcome && nonZero(response.outcome.filled_qty) && nonZero(response.outcome.remaining_qty)"
      variant="warn"
      data-testid="close-remaining"
    >
      {{ t('accounts.positions.result.remaining', { remaining: response.outcome.remaining_qty }) }}
    </Banner>
  </template>
  <template v-else-if="info">
    <Banner
      v-if="info.kind === 'position_refused'"
      variant="error"
      :data-testid="`close-refused-${d['reason'] ?? 'unknown'}`"
    >
      {{ t('accounts.positions.result.refused', { reason: reasonText(d['reason'] ?? '') }) }}
    </Banner>
  </template>
</template>
