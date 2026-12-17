<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import type { AdminErrorInfo } from '../../api/errors.ts'
import type { TierWriteResponse } from '../../api/generated/adminApi.ts'
import { Banner } from '../../shared/ui/index.ts'

// 等级固定／取消固定结果的具名呈现：成功（新等级与固定状态）、not_supported 的 200（非错误）、账户服务的具名拒绝（reason 原样显示）。
// 9001 tier_unknown（结果未知）由对话框通用错误条给出（adminErrors.tier_unknown）。
defineProps<{ response?: TierWriteResponse | null; info?: AdminErrorInfo | null }>()
const { t } = useI18n()
</script>

<template>
  <template v-if="response">
    <Banner
      v-if="response.result === 'not_supported'"
      variant="info"
      data-testid="tier-not-supported-result"
    >
      {{ t('accounts.tier.result.notSupported') }}
    </Banner>
    <Banner
      v-else
      variant="warn"
      data-testid="tier-applied"
    >
      {{ response.pinned ? t('accounts.tier.result.pinned', { tier: response.tier ?? '?' }) : t('accounts.tier.result.unpinned', { tier: response.tier ?? '?' }) }}
    </Banner>
  </template>
  <Banner
    v-else-if="info && info.kind === 'tier_refused'"
    variant="error"
    :data-testid="`tier-refused-${info.closeData?.['reason'] ?? 'unknown'}`"
  >
    {{ t('accounts.tier.result.refused', { reason: info.closeData?.['reason'] ?? 'rejected' }) }}
    <span
      v-if="info.closeData?.['reason'] === 'unauthorized'"
      data-testid="tier-unauthorized-hint"
    >{{ t('accounts.tier.result.unauthorizedHint') }}</span>
  </Banner>
</template>
