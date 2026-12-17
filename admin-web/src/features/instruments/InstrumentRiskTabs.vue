<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { Banner, Button, Input, Select, Tabs, type TabItem } from '../../shared/ui/index.ts'
import type { DangerousAction } from '../danger/useDangerousAction.ts'
import type { CatalogItem } from './catalogModel.ts'
import { fundingDiff, fundingExists } from './riskEdit.ts'
import { BRACKET_FIELDS, checkRisk, emptyBracket, emptyRiskInputs, FUNDING_FIELDS, MAX_BRACKETS, needsFunding, productOfPayload, RISK_INT_FIELDS, riskInputsOf, riskOfPayload, scaleOfPayload, type BracketField, type FundingField, type RiskIntField, type RiskSource } from './riskForm.ts'
import { problemCounts, visibleTabs, type RiskTab } from './riskTabs.ts'

// 上币（mode='list'）与修改已上币合约的风险参数（mode='edit'）共用的四页签表单（docs/specs/edit-listed-risk-params.md 第 4.1 节）：
// 基本与可交易参数／费率／风控／资金费（资金费页只有永续显示；目录没给出产品类型时按永续显示，由后端裁决）。每个字段落在且仅落在一页（riskTabs.ts）。
// 各页一直挂在页面上、切换只隐藏，所以在页之间来回切换，已填的值都在；每个页签带这一页的问题数徽标，任一页有问题时提交禁用（对话框的提交条件已含问题码）。
// 只是重排：取值校验、预填、金额换算、请求体都在 riskForm.ts／riskEdit.ts，这里不另写规则。
// 上币：基本页放预填来源，只读显示目录里已登记的可交易参数；其余三页可填。
// 修改：基本页只读并带「修改可交易参数」入口（那是另一个操作，不与本表单原子提交）；费率、风控两页这一轮只读（置灰并说明）；资金费页可改，已有资金费时间隔只读，
// 并列出「当前值 → 新值」的差异。表单内容在 form.payload（见 riskForm.ts／riskEdit.ts）；问题码来自页面的 extraCheck（action.extra，'risk:<字段>:<码>'）：
// 未填的先不报红（提交按钮禁用已说明），键入确认词之后才报。
const props = defineProps<{ action: DangerousAction; disabled: boolean; mode: 'list' | 'edit'; sources: readonly RiskSource[]; item?: CatalogItem; canUpdateParams?: boolean }>()
const emit = defineEmits<{ 'open-update': [] }>()
const { t } = useI18n()
const payload = computed(() => props.action.form.payload)
const str = (k: string): string => (typeof payload.value[k] === 'string' ? (payload.value[k] as string) : '')
const risk = computed(() => riskOfPayload(payload.value))
const scale = computed(() => scaleOfPayload(payload.value))
const product = computed(() => productOfPayload(payload.value))
const source = computed(() => str('risk_source'))
const edit = computed(() => props.mode === 'edit')
// 资金费页：永续显示且必填，交割（FUTURE）不显示
const showFunding = computed(() => needsFunding(product.value))
const exists = computed(() => fundingExists(payload.value))
const diff = computed(() => fundingDiff(payload.value))

// 页签与徽标：问题取自 checkRisk；修改模式只有资金费一节可改，别的页的问题（目录里的老值不合现行规则）不挡提交也不计数。
const problems = computed(() => {
  const all = checkRisk(risk.value, scale.value, product.value)
  return edit.value ? all.filter((p) => p.field.startsWith('funding.')) : all
})
// 徽标与汇总行：还没动过表单、也没键入确认词之前，只有「必填」的空项不计、不显示（提交按钮禁用已经说明）；字段下的行内报错规则不变。
const touched = ref(false)
const shownProblems = computed(() => (touched.value || props.action.typedOk.value ? problems.value : problems.value.filter((p) => p.code !== 'required')))
const counts = computed(() => problemCounts(shownProblems.value, product.value))
const shown = computed(() => visibleTabs(product.value))
const items = computed<TabItem[]>(() => shown.value.map((id) => ({ id, label: t(`instruments.catalog.risk.tabs.${id}`), badge: counts.value[id], badgeLabel: t('instruments.catalog.risk.tabs.badge', { n: counts.value[id] }) })))
const tab = ref<string>(edit.value && showFunding.value ? 'funding' : 'basic')
const summary = computed(() => {
  const bad = shown.value.filter((id) => counts.value[id] > 0)
  if (bad.length === 0) return ''
  const sep = t('instruments.catalog.risk.tabs.sep')
  return t('instruments.catalog.risk.tabs.summary') + bad.map((id: RiskTab) => t('instruments.catalog.risk.tabs.summaryItem', { tab: t(`instruments.catalog.risk.tabs.${id}`), n: counts.value[id] })).join(sep)
})

const sourceOptions = computed(() => [{ value: '', label: t('instruments.catalog.risk.sourceNone') }, ...props.sources.map((s) => ({ value: s.symbol, label: s.symbol }))])
// 换来源：用它的值整个覆盖表单（选「不预填」就清空）
function pickSource(sym: string): void {
  touched.value = true
  const s = props.sources.find((x) => x.symbol === sym)
  payload.value['risk_source'] = s ? s.symbol : ''
  payload.value['risk'] = s ? riskInputsOf(s.risk, s.scale, scale.value) : emptyRiskInputs()
}
const errOf = (field: string): string | undefined => {
  const hit = props.action.extra.value.find((c) => c.startsWith(`risk:${field}:`))
  if (hit === undefined) return undefined
  const code = hit.slice(`risk:${field}:`.length)
  if (code === 'required' && !props.action.typedOk.value) return undefined
  return t(`instruments.catalog.risk.err.${code}`, { scale: scale.value ?? 0 })
}
const setBracket = (n: number, k: BracketField, v: string): void => {
  touched.value = true
  const b = risk.value.brackets[n]
  if (b) b[k] = v
}
const setField = (k: RiskIntField | 'max_order_notional', v: string): void => {
  touched.value = true
  risk.value[k] = v
}
const setFunding = (k: FundingField, v: string): void => {
  touched.value = true
  risk.value.funding[k] = v
}
const addBracket = (): void => {
  touched.value = true
  if (risk.value.brackets.length < MAX_BRACKETS) risk.value.brackets.push(emptyBracket())
}
const removeBracket = (n: number): void => {
  touched.value = true
  if (risk.value.brackets.length > 1) risk.value.brackets.splice(n, 1)
}
// 修改模式下费率、风控两页只读；资金费页的间隔在已有资金费时只读
const roOther = computed(() => props.disabled || edit.value)
const roInterval = (k: FundingField): boolean => props.disabled || (edit.value && exists.value && k === 'interval_ms')

const dash = '—'
const qty = (r: { step: string; min: string; max: string } | undefined): string => (r === undefined ? dash : `${r.step} / ${r.min} / ${r.max}`)
const basicRows = computed(() => {
  const i = props.item
  return [
    ['tick', i?.tick ?? dash],
    ['step', i?.step ?? dash],
    ['priceBand', i?.minPrice !== undefined && i.maxPrice !== undefined ? `${i.minPrice} – ${i.maxPrice}` : dash],
    ['tif', i?.limitTifs !== undefined && i.marketTifs !== undefined ? `${i.limitTifs} / ${i.marketTifs}` : dash],
    ['limitQty', qty(i?.limit)],
    ['marketQty', qty(i?.market)],
  ] as const
})
</script>

<template>
  <div>
    <Tabs
      v-model="tab"
      :items="items"
      :label="t('instruments.catalog.risk.tabs.label')"
      keep-panels
      data-testid="risk-tabs"
    >
      <template #panel-basic>
        <div class="pgrid">
          <template v-if="!edit">
            <div class="full">
              <Select
                :model-value="source"
                :label="t('instruments.catalog.risk.source')"
                :hint="t('instruments.catalog.risk.sourceHint')"
                :options="sourceOptions"
                :disabled="disabled"
                data-testid="risk-source"
                @update:model-value="pickSource"
              />
            </div>
            <Banner
              :variant="source === '' ? 'info' : 'warn'"
              class="full"
              data-testid="risk-notice"
            >
              <strong>{{ source === '' ? t('instruments.catalog.risk.noticeEmpty') : t('instruments.catalog.risk.noticeFrom', { symbol: source }) }}</strong>
            </Banner>
          </template>
          <h3 class="full h3">
            {{ t('instruments.catalog.risk.basic.title') }}
          </h3>
          <p class="full note">
            {{ t('instruments.catalog.risk.basic.note') }}
          </p>
          <dl
            class="full dl"
            data-testid="risk-basic"
          >
            <template
              v-for="[k, v] in basicRows"
              :key="k"
            >
              <dt>{{ t(`instruments.catalog.risk.basic.${k}`) }}</dt>
              <dd :data-testid="`risk-basic-${k}`">
                {{ v }}
              </dd>
            </template>
          </dl>
          <template v-if="edit">
            <p
              class="full note"
              data-testid="risk-edit-basic-note"
            >
              {{ t('instruments.catalog.risk.edit.basicNote') }}
            </p>
            <div class="full">
              <Button
                :disabled="disabled || canUpdateParams !== true"
                :title="t('instruments.catalog.risk.edit.openUpdateHint')"
                data-testid="risk-open-update"
                @click="emit('open-update')"
              >
                {{ t('instruments.catalog.risk.edit.openUpdate') }}
              </Button>
              <p
                class="note"
                data-testid="risk-open-update-hint"
              >
                {{ t('instruments.catalog.risk.edit.openUpdateHint') }}
              </p>
            </div>
          </template>
        </div>
      </template>

      <template #panel-fees>
        <div class="pgrid">
          <p
            v-if="edit"
            class="full note"
            data-testid="risk-readonly-fees"
          >
            {{ t('instruments.catalog.risk.edit.readOnlyNote') }}
          </p>
          <Input
            v-for="k in (['maker_fee_bps', 'taker_fee_bps', 'liquidation_fee_bps'] as const)"
            :key="k"
            :model-value="risk[k]"
            :label="t(`instruments.catalog.risk.fields.${k}`)"
            :hint="t(`instruments.catalog.risk.hint.${k}`)"
            :error="errOf(k)"
            :disabled="roOther"
            autocomplete="off"
            :data-testid="`field-risk-${k}`"
            @update:model-value="setField(k, $event)"
          />
        </div>
      </template>

      <template #panel-risk>
        <div class="pgrid">
          <p
            v-if="edit"
            class="full note"
            data-testid="risk-readonly-risk"
          >
            {{ t('instruments.catalog.risk.edit.readOnlyNote') }}
          </p>
          <p
            class="full note"
            data-testid="risk-amount-unit"
          >
            {{ scale === null ? t('instruments.catalog.risk.amountMinor') : t('instruments.catalog.risk.amountDecimal', { asset: str('risk_asset'), scale }) }}
          </p>
          <div class="full">
            <strong>{{ t('instruments.catalog.risk.brackets') }}</strong>
            <p class="note">
              {{ t('instruments.catalog.risk.bracketsHint') }}
            </p>
            <div
              v-for="(b, n) in risk.brackets"
              :key="n"
              class="brow"
              :data-testid="`risk-bracket-${n}`"
            >
              <Input
                v-for="k in BRACKET_FIELDS"
                :key="k"
                :model-value="b[k]"
                :label="t('instruments.catalog.risk.bracketField', { n: n + 1, field: t(`instruments.catalog.risk.fields.${k}`) })"
                :error="errOf(`brackets.${n}.${k}`)"
                :disabled="roOther"
                autocomplete="off"
                :data-testid="`field-risk-b${n}-${k}`"
                @update:model-value="setBracket(n, k, $event)"
              />
              <Button
                :disabled="roOther || risk.brackets.length <= 1"
                :aria-label="t('instruments.catalog.risk.removeBracketAria', { n: n + 1 })"
                :data-testid="`risk-bracket-remove-${n}`"
                @click="removeBracket(n)"
              >
                {{ t('instruments.catalog.risk.removeBracket') }}
              </Button>
            </div>
            <Button
              :disabled="roOther || risk.brackets.length >= MAX_BRACKETS"
              data-testid="risk-bracket-add"
              @click="addBracket"
            >
              {{ t('instruments.catalog.risk.addBracket') }}
            </Button>
            <span
              v-if="risk.brackets.length >= MAX_BRACKETS"
              class="note gap"
              data-testid="risk-brackets-full"
            >{{ t('instruments.catalog.risk.bracketsFull') }}</span>
          </div>
          <Input
            v-for="k in RISK_INT_FIELDS.filter((x) => !x.endsWith('_fee_bps'))"
            :key="k"
            :model-value="risk[k]"
            :label="t(`instruments.catalog.risk.fields.${k}`)"
            :hint="t(`instruments.catalog.risk.hint.${k}`)"
            :error="errOf(k)"
            :disabled="roOther"
            autocomplete="off"
            :data-testid="`field-risk-${k}`"
            @update:model-value="setField(k, $event)"
          />
          <Input
            :model-value="risk.max_order_notional"
            :label="t('instruments.catalog.risk.fields.max_order_notional')"
            :hint="t('instruments.catalog.risk.hint.max_order_notional')"
            :error="errOf('max_order_notional')"
            :disabled="roOther"
            autocomplete="off"
            data-testid="field-risk-max_order_notional"
            @update:model-value="setField('max_order_notional', $event)"
          />
        </div>
      </template>

      <template #panel-funding>
        <div class="pgrid">
          <h3
            class="full h3"
            data-testid="risk-funding-title"
          >
            {{ t('instruments.catalog.risk.funding.title') }}
          </h3>
          <p
            class="full note"
            data-testid="risk-funding-note"
          >
            {{ t('instruments.catalog.risk.funding.note') }}
          </p>
          <template v-if="edit">
            <Banner
              v-if="!exists"
              variant="info"
              class="full"
              data-testid="risk-edit-no-funding"
            >
              {{ t('instruments.catalog.risk.edit.noFunding') }}
            </Banner>
            <Banner
              v-else
              variant="info"
              class="full"
              data-testid="risk-edit-interval-fixed"
            >
              {{ t('instruments.catalog.risk.edit.intervalFixed') }}
            </Banner>
            <Banner
              v-if="source !== ''"
              variant="warn"
              class="full"
              data-testid="risk-edit-borrowed"
            >
              <strong>{{ t('instruments.catalog.risk.edit.borrowed', { symbol: source }) }}</strong>
            </Banner>
          </template>
          <p class="full note">
            {{ scale === null ? t('instruments.catalog.risk.amountMinor') : t('instruments.catalog.risk.amountDecimal', { asset: str('risk_asset'), scale }) }}
          </p>
          <Input
            v-for="k in FUNDING_FIELDS"
            :key="k"
            :model-value="risk.funding[k]"
            :label="t(`instruments.catalog.risk.funding.fields.${k}`)"
            :hint="t(`instruments.catalog.risk.funding.hint.${k}`)"
            :error="errOf(`funding.${k}`)"
            :disabled="roInterval(k)"
            autocomplete="off"
            :data-testid="`field-risk-funding-${k}`"
            @update:model-value="setFunding(k, $event)"
          />
          <div
            v-if="edit"
            class="full"
            data-testid="risk-diff"
          >
            <strong>{{ t('instruments.catalog.risk.edit.preview') }}</strong>
            <table class="dt">
              <thead>
                <tr>
                  <th scope="col" />
                  <th scope="col">
                    {{ t('instruments.catalog.risk.edit.current') }}
                  </th>
                  <th scope="col">
                    {{ t('instruments.catalog.risk.edit.next') }}
                  </th>
                  <th scope="col" />
                </tr>
              </thead>
              <tbody>
                <tr
                  v-for="r in diff"
                  :key="r.field"
                  :data-testid="`risk-diff-${r.field}`"
                  :data-changed="r.changed ? 'true' : 'false'"
                >
                  <th scope="row">
                    {{ t(`instruments.catalog.risk.funding.fields.${r.field}`) }}
                  </th>
                  <td data-col="from">
                    {{ r.from ?? t('instruments.catalog.risk.edit.unset') }}
                  </td>
                  <td data-col="to">
                    {{ r.to === '' ? dash : r.to }}
                  </td>
                  <td :class="{ chg: r.changed }">
                    {{ r.changed ? t('instruments.catalog.risk.edit.changed') : t('instruments.catalog.risk.edit.unchanged') }}
                  </td>
                </tr>
              </tbody>
            </table>
            <Banner
              v-if="action.extra.value.includes('risk_no_change')"
              variant="warn"
              data-testid="risk-edit-no-change"
            >
              {{ t('instruments.catalog.risk.edit.noChange') }}
            </Banner>
          </div>
        </div>
      </template>
    </Tabs>
    <p
      v-if="summary !== ''"
      class="err"
      role="status"
      data-testid="risk-tab-summary"
    >
      {{ summary }}
    </p>
  </div>
</template>

<style scoped>
.full {
  grid-column: 1 / -1;
}
.pgrid {
  display: grid;
  grid-template-columns: 1fr 1fr;
  gap: 10px 16px;
}
.h3 {
  margin: 0;
  font-size: 15px;
}
.note {
  margin: 0 0 var(--sp-2);
  color: var(--text-2);
  font-size: var(--fs-caption);
}
.gap {
  margin-left: var(--sp-2);
}
.err {
  margin: 0;
  color: var(--bad);
  font-size: var(--fs-caption);
}
.dl {
  display: grid;
  grid-template-columns: max-content 1fr;
  gap: 4px var(--sp-4);
  margin: 0;
}
.dl dt {
  color: var(--text-2);
}
.dl dd {
  margin: 0;
  font-family: var(--font-mono);
}
.brow {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr)) auto;
  gap: var(--sp-2);
  align-items: start;
  margin: 0 0 var(--sp-2);
}
.dt {
  width: 100%;
  margin: var(--sp-2) 0;
  border-collapse: collapse;
  font-size: 13px;
}
.dt th,
.dt td {
  padding: 4px 8px;
  text-align: left;
  border-bottom: 1px solid var(--border);
}
.dt td[data-col] {
  font-family: var(--font-mono);
}
.chg {
  color: var(--warn, var(--text));
  font-weight: 600;
}
@media (max-width: 720px) {
  .pgrid {
    grid-template-columns: 1fr;
  }
  .brow {
    grid-template-columns: 1fr;
  }
}
</style>
