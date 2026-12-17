<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Select } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'

// 固定等级／取消固定对话框的表单项（fields-after 插槽）：高危告警；固定时选目标等级 0..15（十进制整数字符串，放 form.payload.tier）。
// 问题码来自页面的 extraCheck（action.extra）。
const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const form = props.action.form
const pin = computed(() => props.action.spec.value?.id === 'pinTier')
const options = [{ value: '', label: t('accounts.tier.pick') }, ...Array.from({ length: 16 }, (_, i) => ({ value: String(i), label: String(i) }))]
const tier = computed({
  get: () => (typeof form.payload['tier'] === 'string' ? (form.payload['tier'] as string) : ''),
  set: (v: string) => {
    form.payload['tier'] = v
  },
})
const messages = computed(() => props.action.extra.value.filter((c) => !c.endsWith('_required')).map((c) => ({ code: c, text: t(`writeForm.errors.${c}`) })))
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="tier-high-risk"
  >
    <strong>{{ pin ? t('accounts.tier.fields.warnPin') : t('accounts.tier.fields.warnUnpin') }}</strong>
  </Banner>
  <Select
    v-if="pin"
    v-model="tier"
    :label="t('accounts.tier.fields.tier')"
    :options="options"
    :hint="t('accounts.tier.fields.tierHint')"
    :disabled="disabled"
    data-testid="field-tier-value"
  />
  <ul
    v-if="messages.length > 0"
    class="errs full"
    data-testid="tier-errors"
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
.errs {
  margin: 0;
  padding-left: 18px;
  color: var(--bad);
  font-size: 13px;
}
</style>
