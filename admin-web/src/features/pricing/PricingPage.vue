<script setup lang="ts">
import ReadReports from '../ReadReports.vue'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { SymbolRow } from '../../api/types.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Button, Card, EmptyState, Select, Skeleton, Table, type TableColumn } from '../../shared/ui/index.ts'
import ActionSections, { type ActionSection } from '../danger/ActionSections.vue'
import DangerDialog from '../danger/DangerDialog.vue'
import StatusPanel from '../danger/StatusPanel.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import WriteFields from '../danger/WriteFields.vue'
import type { ActionId } from '../danger/actions.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { useQueryPrefill } from '../danger/useQueryPrefill.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { useInstrumentsSource } from '../market/useMarketSources.ts'
import MarkPricesBlock from '../risk/MarkPricesBlock.vue'
import { useSessionStore } from '../../stores/session.ts'
import { useStateSource } from '../overview/useStateSource.ts'

const { t } = useI18n()
const state = useStateSource()
const instruments = useInstrumentsSource()
const rows = computed<SymbolRow[]>(() => instruments.data.value ?? [])
const action = useDangerousAction({ extraCheck: (id, form) => writeExtraCheck(id, form, rows.value) })
const cancel = useDangerousAction()
const mark = useFeatureTier('mark')
const override = useFeatureTier('mark.override')
const settle = useFeatureTier('settlement')
const anyWrite = computed(() => mark.canWrite.value || settle.canWrite.value || override.canWrite.value)
const auditBanner = computed(() => state.data.value?.audit_degraded === true || action.auditDegraded.value || cancel.auditDegraded.value)

const session = useSessionStore()
const groupOptions = computed(() => (state.data.value?.groups ?? []).map(({ group }) => ({
  value: group, label: t('riskFund.groupTitle', { group }),
})))
const markGroup = ref('')
watch(groupOptions, (options) => {
  if (!options.some((g) => g.value === markGroup.value)) markGroup.value = options[0]?.value ?? ''
}, { immediate: true })
const markBlock = ref<InstanceType<typeof MarkPricesBlock> | null>(null)
watch(() => action.result.value, (result) => {
  if (!result || (action.spec.value?.id !== 'setMark' && action.spec.value?.id !== 'overrideMark')) return
  const target = action.form.group
  if (target !== markGroup.value && groupOptions.value.some((g) => g.value === target)) {
    markGroup.value = target
  } else {
    markBlock.value?.reload()
  }
})

const sections = computed<ActionSection[]>(() => [
  { key: 'mark', feature: 'mark', actions: ['setMark'] },
  ...(override.canWrite.value ? [{ key: 'override', feature: 'mark.override', actions: ['overrideMark'], danger: 'overrideMark' } as ActionSection] : []),
  { key: 'settlement', feature: 'settlement', actions: ['setSettlement'], danger: 'setSettlement' },
])

const columns = computed<TableColumn[]>(() => [
  { key: 'symbol', label: t('pricing.table.symbol') },
  { key: 'state', label: t('pricing.table.state') },
  { key: 'scale', label: t('pricing.table.scale'), numeric: true },
  { key: 'tick', label: t('pricing.table.tick'), numeric: true },
  { key: 'actions', label: t('pricing.table.actions') },
])
const tableRows = computed(() => rows.value as unknown as Record<string, unknown>[])
const asRow = (r: Record<string, unknown>) => r as unknown as SymbolRow
const loading = computed(() => instruments.data.value === null && instruments.lastError.value === null)
const failed = computed(() => instruments.data.value === null && instruments.lastError.value !== null)
const stale = computed(() => instruments.data.value !== null && instruments.lastError.value !== null)

function begin(id: ActionId, symbol = ''): void {
  action.begin(id, symbol ? { instrument: symbol } : {})
}
// 下币引导的链接：?open=setSettlement&instrument=<合约> 只打开「摘牌结算价」表单并预填合约，不提交。
useQueryPrefill((open, instrument) => {
  if (open === 'setSettlement' && settle.canWrite.value) begin(open,instrument)
  else if (open === 'setMark' && mark.canWrite.value) begin(open,instrument)
  else if (open === 'overrideMark' && override.canWrite.value) begin(open,instrument)
  else return false
  return true
})
</script>

<template>
  <div
    class="page"
    data-testid="pricing-page"
  >
    <ReadReports
      v-if="session.whoami?.step_up"
      section="pricing"
    />
    <div class="head">
      <h1 class="h1">
        {{ t('pages.pricing') }}
      </h1>
      <RefreshControl :source="state" />
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="pricing-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!anyWrite" />

    <section
      v-if="session.has('risk.read')"
      class="mark-reads"
      data-testid="pricing-mark-reads"
    >
      <div class="btns">
        <Select
          v-model="markGroup"
          :label="t('riskFund.read.group')"
          :options="groupOptions"
          :disabled="groupOptions.length === 0"
          data-testid="pricing-mark-group"
        />
        <Button
          :disabled="!markGroup"
          @click="markBlock?.reload()"
        >
          {{ t('riskFund.read.reload') }}
        </Button>
      </div>
      <MarkPricesBlock
        v-if="markGroup"
        ref="markBlock"
        :group="markGroup"
      />
      <p v-else>
        {{ t('riskFund.read.noGroup') }}
      </p>
    </section>

    <Card pad="lg">
      <StatusPanel :source="state" />
    </Card>

    <ActionSections
      ns="pricing"
      :sections="sections"
      :any-write="anyWrite"
      @begin="(id) => begin(id)"
    />

    <Card
      pad="lg"
      data-testid="pricing-instruments"
    >
      <h2 class="h2">
        {{ t('pricing.table.title') }}
      </h2>
      <Skeleton
        v-if="loading"
        :lines="4"
        height="32px"
        :label="t('pricing.table.loading')"
        data-testid="pricing-loading"
      />
      <EmptyState
        v-else-if="failed"
        :title="t('pricing.table.errorTitle')"
        :description="instruments.lastError.value ? refreshErrorText(t, instruments.lastError.value) : ''"
        data-testid="pricing-error"
      >
        <template #actions>
          <Button @click="instruments.refresh()">
            {{ t('pricing.table.retry') }}
          </Button>
        </template>
      </EmptyState>
      <template v-else>
        <p
          v-if="stale"
          class="note"
          data-testid="pricing-stale"
        >
          {{ t('pricing.table.stale') }}
        </p>
        <EmptyState
          v-if="rows.length === 0"
          :title="t('pricing.table.emptyTitle')"
          :description="t('pricing.table.emptyBody')"
          data-testid="pricing-empty"
        />
        <Table
          v-else
          :columns="columns"
          :rows="tableRows"
          row-key="symbol"
          :caption="t('pricing.table.title')"
          data-testid="pricing-table"
        >
          <template #cell-symbol="{ row }">
            <strong>{{ asRow(row).symbol }}</strong>
          </template>
          <template #cell-state="{ row }">
            {{ asRow(row).trading_state }}
          </template>
          <template #cell-scale="{ row }">
            {{ asRow(row).price_scale }}
          </template>
          <template #cell-tick="{ row }">
            {{ asRow(row).tick_size }}
          </template>
          <template #cell-actions="{ row }">
            <div class="btns">
              <Button
                v-if="mark.canWrite.value"
                :data-testid="`row-mark-${asRow(row).symbol}`"
                @click="begin('setMark', asRow(row).symbol)"
              >
                {{ t('danger.actions.setMark.entry') }}
              </Button>
              <Button
                v-if="settle.canWrite.value"
                :data-testid="`row-settle-${asRow(row).symbol}`"
                @click="begin('setSettlement', asRow(row).symbol)"
              >
                {{ t('danger.actions.setSettlement.entry') }}
              </Button>
            </div>
          </template>
        </Table>
      </template>
    </Card>

    <DangerDialog
      :action="action"
      :state="state"
      :instruments="rows"
      @cancel-intent="(intentId) => cancel.begin('cancelPending', { intentId })"
    >
      <template #fields-after="{ disabled }">
        <WriteFields
          :action="action"
          :instruments="rows"
          :state="state.data.value"
          :disabled="disabled"
        />
      </template>
    </DangerDialog>
    <DangerDialog
      :action="cancel"
      :state="state"
      :instruments="[]"
    />
  </div>
</template>

<style scoped>
.mark-reads {
  display: grid;
  gap: var(--sp-3);
}
.page {
  display: grid;
  gap: var(--sp-4);
}
.head {
  display: flex;
  justify-content: space-between;
  align-items: flex-start;
  gap: var(--sp-4);
  flex-wrap: wrap;
}
.h1 {
  margin: 0;
  font-size: var(--fs-h2);
  line-height: var(--lh-h2);
}
.h2 {
  margin: 0 0 var(--sp-3);
  font-size: 16px;
}
.note {
  margin: 0 0 var(--sp-3);
  color: var(--muted);
  font-size: 13px;
}
.btns {
  display: flex;
  flex-wrap: wrap;
  gap: var(--sp-2);
}
</style>
