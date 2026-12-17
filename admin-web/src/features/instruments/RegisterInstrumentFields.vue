<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Input, Select } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import { ASSET_FIELDS, DECIMAL_FIELDS, PAYOFFS, PRODUCTS, QTY_UNITS, scaleOf } from './listForm.ts'

// 登记合约对话框的表单项（fields-after 插槽）：高危告警；字段与 POST /api/pri/v1/admin/instruments/register 的 instrument 一一对应（值都放 form.payload，字符串）。
// 价量字段是十进制字符串、小数位受对应 scale 限制，校验在 listForm.ts（不经 Number／parseFloat／parseInt／一元 +）。
// 问题码来自页面的 extraCheck（action.extra）：未填（_required）的先不报红，提交按钮禁用已经说明问题。
const props = defineProps<{ action: DangerousAction; disabled: boolean; instances?: readonly number[]; assetCodes: readonly string[] }>()
const { t } = useI18n()
const payload = props.action.form.payload
const text = (k: string): string => (typeof payload[k] === 'string' ? (payload[k] as string) : '')
const set = (k: string, v: string): void => {
  payload[k] = v
}
// 确认词键入后仍有空的必填项：字段本身也要报（按钮旁只写「见上方提示」，字段上没有提示就找不到是哪一项）。
const fieldErr = (k: string): string | undefined => {
  if (text(k) === '') return props.action.typedOk.value && props.action.extra.value.includes(`${k}_required`) ? t(`writeForm.errors.${k}_required`) : undefined
  return err(k)
}
const err = (k: string): string | undefined => {
  const c = props.action.extra.value.find((x) => x.startsWith(`${k}_`) && !x.endsWith('_required'))
  return c ? t(`writeForm.errors.${c}`) : undefined
}
const opts = (vs: readonly string[]) => vs.map((v) => ({ value: v, label: v }))
const assetOptions = computed(() => [{ value: '', label: t('instruments.catalog.fields.assetPick') }, ...opts(props.assetCodes)])
const hintOf = (name: (typeof DECIMAL_FIELDS)[number]['name'] | 'contract_size'): string => {
  const which = name === 'contract_size' ? 18 : scaleOf(text(name === 'tick_size' ? 'price_scale' : 'qty_scale'))
  if (which !== null) return t('instruments.catalog.fields.decimalHint', { scale: which })
  return t('instruments.catalog.fields.decimalHintUnknown', { which: t(name === 'tick_size' ? 'instruments.catalog.fields.decimalHintPrice' : 'instruments.catalog.fields.decimalHintQty') })
}
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="register-high-risk"
  >
    <strong>{{ t('instruments.catalog.warnRegister') }}</strong>
  </Banner>
  <Select
    v-if="(instances?.length ?? 0) > 0"
    :model-value="text('matcher_instance')"
    :label="t('instruments.catalog.fields.matcher_instance')"
    :hint="t('instruments.catalog.fields.matcherInstanceHint')"
    :options="[{ value: '', label: '' }, ...(instances ?? []).map((n) => ({ value: String(n), label: String(n) }))]"
    :error="fieldErr('matcher_instance')"
    :disabled="disabled"
    data-testid="field-inst-matcher_instance"
    @update:model-value="set('matcher_instance', $event)"
  />
  <Input
    v-else
    :model-value="text('matcher_instance')"
    :label="t('instruments.catalog.fields.matcher_instance')"
    :hint="t('instruments.catalog.fields.matcherInstanceHint')"
    :error="fieldErr('matcher_instance')"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-inst-matcher_instance"
    @update:model-value="set('matcher_instance', $event)"
  />
  <Input
    :model-value="text('symbol')"
    :label="t('instruments.catalog.fields.symbol')"
    :hint="t('instruments.catalog.fields.symbolHint')"
    :error="fieldErr('symbol')"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-inst-symbol"
    @update:model-value="set('symbol', $event)"
  />
  <Select
    :model-value="text('product')"
    :label="t('instruments.catalog.fields.product')"
    :options="opts(PRODUCTS)"
    :disabled="disabled"
    data-testid="field-inst-product"
    @update:model-value="set('product', $event)"
  />
  <Select
    :model-value="text('payoff')"
    :label="t('instruments.catalog.fields.payoff')"
    :options="opts(PAYOFFS)"
    :disabled="disabled"
    data-testid="field-inst-payoff"
    @update:model-value="set('payoff', $event)"
  />
  <Banner
    v-if="assetCodes.length === 0"
    variant="warn"
    class="full"
    data-testid="instrument-assets-unavailable"
  >
    {{ t('instruments.catalog.fields.assetOptionsUnavailable') }}
  </Banner>
  <Select
    v-for="k in ASSET_FIELDS"
    :key="k"
    :model-value="text(k)"
    :label="t(`instruments.catalog.fields.${k}`)"
    :options="assetOptions"
    :error="fieldErr(k)"
    :disabled="disabled || assetCodes.length === 0"
    :data-testid="`field-inst-${k}`"
    @update:model-value="set(k, $event)"
  />
  <Input
    v-for="k in ['price_scale', 'qty_scale']"
    :key="k"
    :model-value="text(k)"
    :label="t(`instruments.catalog.fields.${k}`)"
    :hint="t('instruments.catalog.fields.scaleHint')"
    :error="fieldErr(k)"
    :disabled="disabled"
    autocomplete="off"
    :data-testid="`field-inst-${k}`"
    @update:model-value="set(k, $event)"
  />
  <Select
    :model-value="text('qty_unit')"
    :label="t('instruments.catalog.fields.qty_unit')"
    :options="opts(QTY_UNITS)"
    :disabled="disabled"
    data-testid="field-inst-qty_unit"
    @update:model-value="set('qty_unit', $event)"
  />
  <Input
    v-for="f in DECIMAL_FIELDS"
    :key="f.name"
    :model-value="text(f.name)"
    :label="t(`instruments.catalog.fields.${f.name}`)"
    :hint="hintOf(f.name)"
    :error="fieldErr(f.name)"
    :disabled="disabled"
    autocomplete="off"
    :data-testid="`field-inst-${f.name}`"
    @update:model-value="set(f.name, $event)"
  />
  <Input
    v-if="text('qty_unit') === 'CONTRACT'"
    :model-value="text('contract_size')"
    :label="t('instruments.catalog.fields.contract_size')"
    :hint="`${t('instruments.catalog.fields.contractSizeHint')}；${hintOf('contract_size')}`"
    :error="fieldErr('contract_size')"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-inst-contract_size"
    @update:model-value="set('contract_size', $event)"
  />
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
</style>
