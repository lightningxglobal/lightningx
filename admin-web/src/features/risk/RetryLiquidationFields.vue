<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'

// 强平重试对话框的表单项（fields-after 插槽）：账户、组、合约都来自强平清单那一行，这里只读展示目标池；问题码来自页面的 extraCheck。
const props = defineProps<{ action: DangerousAction }>()
const { t } = useI18n()
const form = props.action.form
const cross = computed(() => form.instrument === '0')
const messages = computed(() => props.action.extra.value.map((c) => ({ code: c, text: t(`writeForm.errors.${c}`) })))
</script>

<template>
  <p
    class="note full"
    data-testid="retry-target"
  >
    {{ t('riskFund.liqRetry.target', { account: form.account, group: form.group, pool: cross ? t('riskFund.read.crossPool') : form.instrument }) }}
  </p>
  <Banner
    variant="info"
    class="full"
  >
    {{ t('riskFund.liqRetry.note') }}
  </Banner>
  <ul
    v-if="messages.length > 0"
    class="errs full"
    data-testid="retry-errors"
  >
    <li
      v-for="m in messages"
      :key="m.code"
    >
      {{ m.text }}
    </li>
  </ul>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.note {
  margin: 0;
  color: var(--text-2);
  font-size: 13px;
}
.errs {
  margin: 0;
  padding-left: 18px;
  color: var(--bad);
  font-size: 13px;
}
</style>
