<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import type { StateResponse, SymbolRow } from '../../api/types.ts'
import { haltView } from './haltView.ts'
import { AmountInput, Input, Select } from '../../shared/ui/index.ts'
import type { DangerousAction } from './useDangerousAction.ts'
import { SYSACCT_KINDS, assetScaleOf, knownAssets, priceScaleOf, sysAcctKey } from './writeChecks.ts'
import { sysFields } from './actionsWrite.ts'

// 价格与结算、资金、系统账户三页放进危险操作对话框「fields-after」插槽的表单项。
// 内容都在 form.payload 里（字符串）；问题码来自 action.extra（writeExtra.ts），在下面逐条显示。
// 还没动过的必填项先不报红（提交按钮禁用已经说明问题）。
// state：状态读口的数据（逐组暂停清单）；结算价的「未暂停」提示据此判断（公共表不含风控暂停）。没有就不判断。
const props = defineProps<{ action: DangerousAction; instruments: SymbolRow[]; disabled: boolean; state?: StateResponse | null }>()
const { t } = useI18n()
const form = props.action.form
const id = computed(() => props.action.spec.value?.id)

const pstr = (k: string): string => (typeof form.payload[k] === 'string' ? (form.payload[k] as string) : '')
const set = (k: string, v: string): void => {
  form.payload[k] = v
}

const isPrice = computed(() => id.value === 'overrideMark' || id.value === 'setMark' || id.value === 'setSettlement')
const isMoney = computed(() => id.value === 'adjustLedger' || id.value === 'adjustInsurance' || id.value === 'releaseRestricted')
const signed = computed(() => id.value === 'adjustLedger' || id.value === 'adjustInsurance')

const priceScale = computed(() => priceScaleOf(props.instruments, form.instrument))
const assetScale = computed(() => assetScaleOf(props.instruments, pstr('asset')))
const assets = computed(() => knownAssets(props.instruments))
const assetUnknown = computed(() => assets.value.length > 0 && pstr('asset') !== '' && !assets.value.includes(pstr('asset')))
const pickedInstrument = computed(() => props.instruments.find((i) => i.symbol === form.instrument))
const settleView = computed(() => (id.value === 'setSettlement' && pickedInstrument.value?.instrument !== undefined ? haltView(props.state, String(pickedInstrument.value.instrument)) : 'unknown'))
const settleNotHalted = computed(() => settleView.value === 'running' || settleView.value === 'mixed')

const bucketOptions = [
  { value: '', label: t('writeForm.fields.bucketPick') },
  { value: 'trading', label: t('writeForm.fields.bucketTrading') },
  { value: 'funding', label: t('writeForm.fields.bucketFunding') },
]
const kindOptions = computed(() => [{ value: '', label: t('sysacct.fields.kindPick') }, ...SYSACCT_KINDS.map((k) => ({ value: k, label: `${k} · ${t(`sysacct.kinds.${k}`)}` }))])
const sysKey = computed(() => (id.value === 'openSystemAccount' ? sysAcctKey(sysFields(form)) : ''))

// 必填项没动过就不报红；其余问题立即显示。
const messages = computed(() => props.action.extra.value.filter((c) => !c.endsWith('_required')).map((c) => ({ code: c, text: t(`writeForm.errors.${c}`) })))
</script>

<template>
  <template v-if="isPrice">
    <AmountInput
      :model-value="pstr('price')"
      :label="t('writeForm.fields.price')"
      :hint="priceScale === null ? t('writeForm.fields.priceHintUnknown') : t('writeForm.fields.priceHint', { n: priceScale })"
      :disabled="disabled"
      data-testid="field-price"
      @update:model-value="(v: string) => set('price', v)"
    />
    <p
      v-if="settleNotHalted"
      class="warn full"
      data-testid="settle-not-halted"
    >
      {{ t(settleView === 'mixed' ? 'pricing.settleMixed' : 'pricing.settleNotHalted') }}
    </p>
  </template>

  <template v-if="isMoney">
    <Input
      :model-value="pstr('asset')"
      :label="t('writeForm.fields.asset')"
      :hint="assets.length > 0 ? t('writeForm.fields.assetHint', { assets: assets.join(', ') }) : t('writeForm.fields.assetHintUnknown')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-asset"
      @update:model-value="(v: string) => set('asset', v.trim())"
    />
    <Select
      v-if="id === 'adjustLedger'"
      :model-value="pstr('bucket')"
      :label="t('writeForm.fields.bucket')"
      :options="bucketOptions"
      :disabled="disabled"
      data-testid="field-bucket"
      @update:model-value="(v: string) => set('bucket', v)"
    />
    <Input
      v-if="signed"
      :model-value="pstr('amount')"
      :label="t('writeForm.fields.amountSigned')"
      :hint="assetScale === null ? t('writeForm.fields.amountSignedHintUnknown') : t('writeForm.fields.amountSignedHint', { n: assetScale })"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-amount"
      @update:model-value="(v: string) => set('amount', v.trim())"
    />
    <AmountInput
      v-else
      :model-value="pstr('amount')"
      :label="t('writeForm.fields.amountPositive')"
      :hint="assetScale === null ? t('writeForm.fields.amountPositiveHintUnknown') : t('writeForm.fields.amountPositiveHint', { n: assetScale })"
      :disabled="disabled"
      data-testid="field-amount"
      @update:model-value="(v: string) => set('amount', v)"
    />
    <p
      v-if="assetUnknown"
      class="warn full"
      data-testid="asset-unknown"
    >
      {{ t('writeForm.assetUnknown') }}
    </p>
  </template>

  <template v-if="id === 'closeFundsRequest'">
    <Input
      :model-value="pstr('request_id')"
      :label="t('funds.fields.requestId')"
      :hint="t('funds.fields.requestIdHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-request-id"
      @update:model-value="(v: string) => set('request_id', v.trim())"
    />
    <Input
      :model-value="pstr('account')"
      :label="t('funds.fields.account')"
      :hint="t('funds.fields.accountHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-close-account"
      @update:model-value="(v: string) => set('account', v.trim())"
    />
  </template>

  <template v-if="id === 'openSystemAccount'">
    <Select
      :model-value="pstr('kind')"
      :label="t('sysacct.fields.kind')"
      :options="kindOptions"
      :disabled="disabled"
      data-testid="field-kind"
      @update:model-value="(v: string) => set('kind', v)"
    />
    <Input
      :model-value="pstr('purpose')"
      :label="t('sysacct.fields.purpose')"
      :hint="t('sysacct.fields.purposeHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-purpose"
      @update:model-value="(v: string) => set('purpose', v)"
    />
    <Input
      :model-value="pstr('risk_group')"
      :label="t('sysacct.fields.riskGroup')"
      :hint="t('sysacct.fields.riskGroupHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-risk-group"
      @update:model-value="(v: string) => set('risk_group', v.trim())"
    />
    <Input
      :model-value="pstr('label')"
      :label="t('sysacct.fields.label')"
      :hint="t('sysacct.fields.labelHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-label"
      @update:model-value="(v: string) => set('label', v)"
    />
    <Input
      :model-value="pstr('seq') || '1'"
      :label="t('sysacct.fields.seq')"
      :hint="t('sysacct.fields.seqHint')"
      :disabled="disabled"
      autocomplete="off"
      data-testid="field-seq"
      @update:model-value="(v: string) => set('seq', v.trim())"
    />
    <p
      class="key full"
      data-testid="sysacct-key"
    >
      {{ t('sysacct.fields.keyLabel') }} <code>{{ sysKey }}</code>
    </p>
  </template>

  <ul
    v-if="messages.length > 0"
    class="errs full"
    data-testid="write-errors"
  >
    <li
      v-for="m in messages"
      :key="m.code"
      :data-code="m.code"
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
.warn {
  margin: 0;
  color: var(--warn, var(--text-2));
  font-size: 13px;
}
.key {
  margin: 0;
  color: var(--muted);
  font-size: 12px;
  overflow-wrap: anywhere;
}
</style>
