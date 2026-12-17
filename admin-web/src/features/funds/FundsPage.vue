<script setup lang="ts">
import ReadReports from '../ReadReports.vue'
import { computed, ref, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import type { FundGroup } from '../../api/generated/adminApi.ts'
import type { SymbolRow } from '../../api/types.ts'
import { useFeatureTier } from '../../shared/access/useFeatureTier.ts'
import ReadOnlyNotice from '../../shared/access/ReadOnlyNotice.vue'
import RefreshControl from '../../shared/refresh/RefreshControl.vue'
import { refreshErrorText } from '../../shared/refresh/errorText.ts'
import { Banner, Card, Skeleton } from '../../shared/ui/index.ts'
import { useSessionStore } from '../../stores/session.ts'
import ActionSections, { type ActionSection } from '../danger/ActionSections.vue'
import DangerDialog from '../danger/DangerDialog.vue'
import StatusPanel from '../danger/StatusPanel.vue'
import UnresolvedBanner from '../danger/UnresolvedBanner.vue'
import WriteFields from '../danger/WriteFields.vue'
import CommissionBalancesBlock from './CommissionBalancesBlock.vue'
import TransferForm from './TransferForm.vue'
import FundsReads from './FundsReads.vue'
import type { ActionId } from '../danger/actions.ts'
import { useDangerousAction } from '../danger/useDangerousAction.ts'
import { writeExtraCheck } from '../danger/writeExtra.ts'
import { useInstrumentsSource } from '../market/useMarketSources.ts'
import { groupDigits } from '../overview/decimal.ts'
import { useStateSource } from '../overview/useStateSource.ts'
import { rawToDecimal } from '../risk/riskModel.ts'
import { useRiskFundSource } from '../risk/useRiskFundSource.ts'

// 资金（funds.adjust／funds.release／funds.close）：调账、保险基金增减、释放受限资金、资金请求结案。
// 读口：保险基金权益（risk.read）、账户余额与受限资金、待结案资金请求（账户服务读口，risk.read）；下游没提供时区块明示具名状态。
// 调账与保险基金的 ref 一次性：结果未知时先重放原键核对，不要换键重提（admin-web.md §7.2⑤）。
const { t } = useI18n()
const session = useSessionStore()
const state = useStateSource()
const instruments = useInstrumentsSource()
const rows = computed<SymbolRow[]>(() => instruments.data.value ?? [])
const action = useDangerousAction({ extraCheck: (id, form) => writeExtraCheck(id, form, rows.value) })
const cancel = useDangerousAction()
const adjust = useFeatureTier('funds.adjust')
const release = useFeatureTier('funds.release')
const close = useFeatureTier('funds.close')
const anyWrite = computed(() => adjust.canWrite.value || release.canWrite.value || close.canWrite.value)
const auditBanner = computed(() => state.data.value?.audit_degraded === true || action.auditDegraded.value || cancel.auditDegraded.value)

const SECTIONS: ActionSection[] = [
  { key: 'adjust', feature: 'funds.adjust', actions: ['adjustLedger', 'adjustInsurance'] },
  { key: 'release', feature: 'funds.release', actions: ['releaseRestricted'] },
  { key: 'close', feature: 'funds.close', actions: ['closeFundsRequest'] },
]

// 保险基金权益（读口要 risk.read）；没有这项权限就不发请求。
const fund = session.has('risk.read') ? useRiskFundSource() : null
const canReadFund = fund !== null
const fundGroups = computed<FundGroup[]>(() => fund?.data.value?.groups ?? [])
const fundLoading = computed(() => fund !== null && fund.data.value === null && fund.lastError.value === null)
const fundFailed = computed(() => fund !== null && fund.lastError.value !== null)
function equity(a: { equity?: string; scale: number; status: string }): string {
  if (a.status !== 'ok') return t(`funds.fund.assetStatus.${a.status}`)
  const d = rawToDecimal(a.equity, a.scale)
  return (d === null ? null : groupDigits(d)) ?? '—'
}

// 结案有了结果就重读待结案清单
const reads = ref<InstanceType<typeof FundsReads> | null>(null)
watch(
  () => action.result.value,
  (r) => {
    if (r !== null && action.spec.value?.id === 'closeFundsRequest') void reads.value?.reload()
  },
)

function begin(id: ActionId): void {
  action.begin(id)
}
// 回执：结案响应体里只有 state，不是逐组结果
const closed = computed(() => {
  const r = action.result.value
  return r?.ok === true ? (r.response.fundsClose ?? null) : null
})
</script>

<template>
  <div
    class="page"
    data-testid="funds-page"
  >
    <ReadReports
      v-if="session.whoami?.step_up && session.has('risk.read')"
      section="funds"
    />
    <div class="head">
      <h1 class="h1">
        {{ t('pages.funds') }}
      </h1>
      <RefreshControl :source="state" />
    </div>

    <UnresolvedBanner />

    <Banner
      v-if="auditBanner"
      variant="error"
      data-testid="funds-audit-banner"
    >
      <strong>{{ t('danger.audit.title') }}</strong>
      {{ t('danger.audit.body') }}
    </Banner>

    <ReadOnlyNotice v-if="!anyWrite" />

    <Banner
      variant="info"
      data-testid="funds-gap"
    >
      {{ t('funds.gap') }}
    </Banner>

    <Card pad="lg">
      <StatusPanel :source="state" />
    </Card>

    <ActionSections
      ns="funds"
      :sections="SECTIONS"
      :any-write="anyWrite"
      @begin="begin"
    />

    <Card
      pad="lg"
      data-testid="funds-fund"
    >
      <h2 class="h2">
        {{ t('funds.fund.title') }}
      </h2>
      <p
        v-if="!canReadFund"
        class="note"
        data-testid="funds-fund-noperm"
      >
        {{ t('funds.fund.noPerm') }}
      </p>
      <Skeleton
        v-else-if="fundLoading"
        :lines="3"
        height="28px"
        :label="t('funds.fund.loading')"
        data-testid="funds-fund-loading"
      />
      <Banner
        v-else-if="fundFailed && fundGroups.length === 0 && fund?.data.value === null"
        variant="warn"
        data-testid="funds-fund-error"
      >
        {{ t('funds.fund.error') }}
        {{ fund?.lastError.value ? refreshErrorText(t, fund.lastError.value) : '' }}
      </Banner>
      <template v-else>
        <p
          v-if="fundFailed"
          class="note"
          data-testid="funds-fund-stale"
        >
          {{ t('funds.fund.stale') }}
        </p>
        <p
          v-if="fundGroups.length === 0"
          class="note"
          data-testid="funds-fund-empty"
        >
          {{ t('funds.fund.empty') }}
        </p>
        <ul
          v-else
          class="fund"
          data-testid="funds-fund-list"
        >
          <li
            v-for="g in fundGroups"
            :key="g.group"
          >
            <strong>{{ t('funds.fund.group', { group: g.group }) }}</strong>
            <span v-if="g.status !== 'ok'"> — {{ t(`funds.fund.groupStatus.${g.status}`) }}</span>
            <span
              v-for="a in g.assets ?? []"
              :key="a.asset"
              class="asset"
              :data-testid="`fund-${g.group}-${a.asset}`"
            ><code>{{ a.asset }}</code> {{ equity(a) }}</span>
          </li>
        </ul>
      </template>
    </Card>

    <CommissionBalancesBlock :groups="state.data.value?.groups.map((g) => g.group) ?? []" />

    <TransferForm v-if="adjust.canWrite.value" />
    <FundsReads
      ref="reads"
      :can-close="close.canWrite.value"
      @close="(r) => action.begin('closeFundsRequest', { group: r.group, payload: { request_id: r.requestId, account: r.account } })"
    />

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
          :disabled="disabled"
        />
      </template>
      <template #receipt>
        <p
          v-if="closed"
          class="note"
          data-testid="close-receipt"
        >
          {{ t('funds.closeReceipt', { id: closed.request_id, group: closed.group }) }}
        </p>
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
  margin: 0 0 var(--sp-2);
  color: var(--muted);
  font-size: 13px;
}
.fund {
  margin: 0;
  padding: 0;
  list-style: none;
  display: grid;
  gap: var(--sp-2);
}
.asset {
  margin-left: var(--sp-3);
  font-variant-numeric: tabular-nums;
}
</style>
