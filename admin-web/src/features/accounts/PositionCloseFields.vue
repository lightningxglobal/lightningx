<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { AmountInput, Banner, Input } from '../../shared/ui/index.ts'
import { positionMagnitude } from '../danger/writeChecks.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import type { PositionsSource } from './usePositions.ts'

// 手工平仓对话框的表单项（放进危险操作对话框的 fields-after 插槽）：高危红色告警、合约号、数量（全部／指定）、持仓预览。
// 数量放 form.payload.qty（"all" 或十进制字符串），合约号放 form.instrument；问题码来自页面的 extraCheck（action.extra）。
const props = defineProps<{ action: DangerousAction; positions: PositionsSource; disabled: boolean }>()
const { t } = useI18n()
const form = props.action.form

const qty = computed(() => (typeof form.payload['qty'] === 'string' ? (form.payload['qty'] as string) : ''))
const all = computed(() => qty.value === 'all')
const held = computed(() => props.positions.heldFor(form.account, form.group, form.instrument))
const heldScale = computed(() => {
  const q = held.value?.qty
  return q === undefined ? null : q.includes('.') ? q.length - q.indexOf('.') - 1 : 0
})
const setQty = (v: string): void => {
  form.payload['qty'] = v
}
const messages = computed(() => props.action.extra.value.filter((c) => !c.endsWith('_required')).map((c) => ({ code: c, text: t(`writeForm.errors.${c}`) })))
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="close-high-risk"
  >
    <strong>{{ t('accounts.positions.fields.warn') }}</strong>
  </Banner>
  <Input
    v-model="form.instrument"
    :label="t('accounts.positions.fields.instrument')"
    :hint="t('accounts.positions.fields.instrumentHint')"
    :disabled="disabled"
    autocomplete="off"
    data-testid="field-close-instrument"
  />
  <fieldset
    class="full qty"
    :disabled="disabled"
    data-testid="field-close-qtymode"
  >
    <legend>{{ t('accounts.positions.fields.qtyMode') }}</legend>
    <label class="chk">
      <input
        type="radio"
        name="close-qty-mode"
        :checked="all"
        data-testid="close-qty-all"
        @change="setQty('all')"
      >
      <span>{{ t('accounts.positions.fields.qtyAll') }}</span>
    </label>
    <label class="chk">
      <input
        type="radio"
        name="close-qty-mode"
        :checked="!all"
        data-testid="close-qty-part"
        @change="setQty('')"
      >
      <span>{{ t('accounts.positions.fields.qtyPart') }}</span>
    </label>
  </fieldset>
  <AmountInput
    v-if="!all"
    :model-value="qty"
    :label="t('accounts.positions.fields.qty')"
    :hint="heldScale === null || held === undefined ? t('accounts.positions.fields.qtyHintUnknown') : t('accounts.positions.fields.qtyHintScale', { n: heldScale, held: positionMagnitude(held.qty) })"
    :disabled="disabled"
    data-testid="field-close-qty"
    @update:model-value="setQty"
  />
  <p
    v-if="held"
    class="note full"
    data-testid="close-held"
  >
    {{ t('accounts.positions.fields.held', { qty: held.qty, mark: held.mark_price, upl: held.unrealized_pnl }) }}
  </p>
  <p
    v-else
    class="note full"
    data-testid="close-no-held"
  >
    {{ t('accounts.positions.fields.noHeld') }}
  </p>
  <ul
    v-if="messages.length > 0"
    class="errs full"
    data-testid="close-errors"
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
.qty {
  margin: 0;
  padding: 8px 12px;
  border: 1px solid var(--border);
  border-radius: 12px;
  display: flex;
  gap: 16px;
  min-width: 0;
}
.qty legend {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted);
}
.chk {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 14px;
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
