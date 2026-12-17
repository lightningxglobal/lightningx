<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Input } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import { UPDATE_FIELDS, statesOfPayload, type FieldState, type UpdateFieldDef } from './updateForm.ts'

// 修改参数对话框的表单项（fields-after 插槽）：高危告警；目标合约、当前修订、当前状态；身份字段不可改；
// 流程「先暂停 → 修改 → 继续」（暂停／继续用合约目录这一行已有的按钮，本对话框不代为执行）与「在途委托与已有持仓没有任何自动处理」的明示；
// 白名单字段逐项「当前值｜新值」并排，实时差异预览（已变的高亮并带「已修改」文字、未变不发送）、本地校验（词与后端拒绝原因词一致）、每项一行提示。
// 表单内容在 form.payload：cur（打开时冻结的当前值与修订）、in（各字段输入，字符串）、trading（公共合约表里的交易状态，可为空）。
const props = defineProps<{ action: DangerousAction; disabled: boolean }>()
const { t } = useI18n()
const payload = computed(() => props.action.form.payload)
const states = computed(() => statesOfPayload(payload.value))
const cur = computed(() => {
  const c = payload.value['cur']
  return typeof c === 'object' && c !== null ? (c as { symbol: string; status: string; revision: string; priceScale: number; qtyScale: number }) : null
})
const symbol = computed(() => cur.value?.symbol ?? '')
const listed = computed(() => cur.value?.status === 'listed')
const trading = computed(() => (typeof payload.value['trading'] === 'string' ? (payload.value['trading'] as string) : ''))
// trading 是打开对话框时的暂停视图（haltView 的大写）：HALTED／RUNNING／MIXED／UNKNOWN；未知不判断。
const TRADING_KNOWN = ['HALTED', 'RUNNING', 'MIXED']
const notHalted = computed(() => listed.value && (trading.value === 'RUNNING' || trading.value === 'MIXED'))
const inputs = computed(() => {
  const i = payload.value['in']
  return typeof i === 'object' && i !== null ? (i as Record<string, string>) : {}
})
const setInput = (key: string, v: string): void => {
  const i = payload.value['in']
  if (typeof i === 'object' && i !== null) (i as Record<string, string>)[key] = v
}
const flat = (key: string): string => key.replace('.', '_')
const stateOf = (def: UpdateFieldDef): FieldState | undefined => states.value.find((s) => s.key === def.key)
const digits = (def: UpdateFieldDef): number => (def.scale === 'price' ? cur.value?.priceScale : cur.value?.qtyScale) ?? 0
function hint(def: UpdateFieldDef, s: FieldState | undefined): string {
  const params = { cur: s?.current ?? '', scale: digits(def) }
  switch (def.rule) {
    case 'minQty':
      return t(cur.value?.status === 'registered' ? 'instruments.catalog.update.hint.minQtyRegistered' : 'instruments.catalog.update.hint.minQtyListed', params)
    case 'tif':
      return t(`instruments.catalog.update.hint.tif_${def.key === 'limit_tifs' ? 'limit' : 'market'}`, params)
    default:
      return t(`instruments.catalog.update.hint.${def.rule}`, params)
  }
}
const errorText = (def: UpdateFieldDef, s: FieldState | undefined): string | undefined => (s?.status === 'invalid' && s.error ? t(`instruments.catalog.update.err.${s.error}`, { scale: digits(def), cur: s.current }) : undefined)
const noChange = computed(() => props.action.extra.value.includes('update_no_change'))
const anyTouched = computed(() => states.value.some((s) => s.status !== 'empty'))
const tifRemoved = computed(() => states.value.some((s) => s.tifRemoved === true))
</script>

<template>
  <Banner
    variant="error"
    class="full"
    data-testid="update-high-risk"
  >
    <strong>{{ t('instruments.catalog.update.warn') }}</strong>
  </Banner>
  <div class="full">
    <span class="k">{{ t('instruments.catalog.update.target') }}</span>
    <code
      class="sym"
      data-testid="update-symbol"
    >{{ symbol }}</code>
    <span class="k gap">{{ t('instruments.catalog.update.revision') }}</span>
    <code
      class="sym"
      data-testid="update-revision"
    >{{ cur?.revision }}</code>
    <span class="k gap">{{ t('instruments.catalog.update.status') }}</span>
    <span data-testid="update-status">{{ t(`instruments.catalog.itemStatus.${cur?.status ?? 'unknown'}`) }}</span>
  </div>
  <Banner
    variant="warn"
    class="full"
    data-testid="update-identity"
  >
    {{ t('instruments.catalog.update.identity') }}
  </Banner>
  <Banner
    variant="warn"
    class="full"
    data-testid="update-flow"
  >
    <strong>{{ t('instruments.catalog.update.flowTitle') }}</strong>
    <p class="body">
      {{ listed ? t('instruments.catalog.update.flowListed') : t('instruments.catalog.update.flowRegistered') }}
    </p>
    <p
      v-if="listed"
      class="body"
      data-testid="update-trading-state"
    >
      {{ t('instruments.catalog.update.tradingNow', { state: TRADING_KNOWN.includes(trading) ? t(`instruments.catalog.update.haltViews.${trading}`) : t('instruments.catalog.update.haltViews.UNKNOWN') }) }}
    </p>
    <p
      v-if="notHalted"
      class="body"
      data-testid="update-not-halted"
    >
      <strong>{{ t('instruments.catalog.update.notHalted') }}</strong>
    </p>
  </Banner>
  <Banner
    variant="error"
    class="full"
    data-testid="update-inflight"
  >
    {{ t('instruments.catalog.update.inflight') }}
  </Banner>
  <p
    class="full lead"
    data-testid="update-lead"
  >
    {{ t('instruments.catalog.update.lead') }}
  </p>
  <div
    v-for="def in UPDATE_FIELDS"
    :key="def.key"
    class="full row"
    :class="{ changed: stateOf(def)?.status === 'changed' }"
    :data-testid="`update-row-${flat(def.key)}`"
    :data-status="stateOf(def)?.status ?? 'empty'"
  >
    <div class="cur">
      <span class="k">{{ t('instruments.catalog.update.current') }}</span>
      <code
        class="nb"
        :data-testid="`update-current-${flat(def.key)}`"
      >{{ stateOf(def)?.current }}</code>
    </div>
    <Input
      :model-value="inputs[def.key] ?? ''"
      :label="t(`instruments.catalog.update.fields.${flat(def.key)}`)"
      :hint="hint(def, stateOf(def))"
      :error="errorText(def, stateOf(def))"
      :disabled="disabled"
      autocomplete="off"
      :data-testid="`field-update-${flat(def.key)}`"
      @update:model-value="setInput(def.key, $event)"
    />
    <p
      v-if="stateOf(def)?.status === 'changed'"
      class="diff"
      :data-testid="`update-diff-${flat(def.key)}`"
    >
      <strong>{{ t('instruments.catalog.update.changedMark') }}</strong>
      <code class="nb">{{ stateOf(def)?.current }} → {{ stateOf(def)?.input }}</code>
    </p>
    <p
      v-else-if="stateOf(def)?.status === 'unchanged'"
      class="same"
      :data-testid="`update-same-${flat(def.key)}`"
    >
      {{ t('instruments.catalog.update.unchanged') }}
    </p>
  </div>
  <Banner
    v-if="tifRemoved"
    variant="warn"
    class="full"
    data-testid="update-tif-removed"
  >
    {{ t('instruments.catalog.update.tifRemoved') }}
  </Banner>
  <p
    v-if="noChange && anyTouched"
    class="full err"
    data-testid="update-no-change"
  >
    {{ t('writeForm.errors.update_no_change') }}
  </p>
  <p
    class="full lead"
    data-testid="update-after"
  >
    {{ t('instruments.catalog.update.after') }}
  </p>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.k {
  color: var(--text-2);
  margin-right: var(--sp-2);
}
.gap {
  margin-left: var(--sp-4);
}
.sym {
  font-family: var(--font-mono);
  font-weight: var(--fw-semibold);
}
.body {
  margin: var(--sp-1) 0;
}
.lead {
  margin: 0;
  color: var(--text-2);
  font-size: 13px;
}
.err {
  margin: 0;
  color: var(--bad);
  font-size: 13px;
}
.row {
  display: grid;
  grid-template-columns: minmax(120px, 0.6fr) minmax(0, 1.4fr);
  gap: var(--sp-2) var(--sp-4);
  align-items: end;
  padding: var(--sp-2) var(--sp-3);
  border: 1px solid var(--border);
  border-radius: var(--radius-lg);
}
.row.changed {
  border-color: var(--primary);
  background: var(--surface-2);
}
.cur {
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.nb {
  font-family: var(--font-mono);
  white-space: nowrap;
}
.diff,
.same {
  grid-column: 1 / -1;
  margin: 0;
  font-size: 13px;
}
.same {
  color: var(--muted);
}
</style>
