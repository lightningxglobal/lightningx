<script setup lang="ts">
import { useI18n } from 'vue-i18n'
import { Banner, Textarea } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'

// 初始化合约目录对话框的表单项（fields-after 插槽）：高危告警＋一份 JSON（资产与首批合约，编号都显式，外加账户级限制 account_limits；模板是常驻栈的 BTC_USDT 10、ETH_USDT 20 与 1000／16）。
// 内容放在 form.payload.content（字符串）；形状问题码来自页面的 extraCheck（action.extra），其余由目录判断、拒绝词原样展示。
const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const payload = props.action.form.payload
const text = (): string => (typeof payload['content'] === 'string' ? (payload['content'] as string) : '')
const set = (v: string): void => {
  payload['content'] = v
}
const err = (): string | undefined => {
  const c = props.action.extra.value.find((x) => x.startsWith('bootstrap_content_') && !x.endsWith('_required'))
  return c ? t(`writeForm.errors.${c}`) : undefined
}
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="bootstrap-high-risk"
  >
    <strong>{{ t('instruments.catalog.warnBootstrap') }}</strong>
  </Banner>
  <div class="full">
    <Textarea
      :model-value="text()"
      :label="t('instruments.catalog.fields.bootstrapContent')"
      :hint="t('instruments.catalog.fields.bootstrapContentHint')"
      :error="text() === '' ? undefined : err()"
      :disabled="disabled"
      :rows="14"
      data-testid="field-bootstrap-content"
      @update:model-value="set"
    />
  </div>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
</style>
